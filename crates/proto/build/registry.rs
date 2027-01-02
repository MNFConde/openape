//! 从工作区能力清单生成只读静态表。校验发生在构建期间，运行时无路径或外部配置覆盖。
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt::Write,
    fs,
    path::Path,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("能力登记缺少 {key}").into())
}

fn flag(value: &Value, key: &str) -> Result<bool> {
    value[key]
        .as_bool()
        .ok_or_else(|| format!("权限须为布尔值 {key}").into())
}

fn variant(name: &str) -> Result<String> {
    let mut output = String::new();
    for word in name.split('_') {
        let mut bytes = word.bytes();
        let first = bytes.next().ok_or("空工具名片段")?;
        if !first.is_ascii_lowercase()
            || !bytes.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        {
            return Err(format!("工具名不合法 {name}").into());
        }
        output.push(char::from(first.to_ascii_uppercase()));
        output.push_str(&word[1..]);
    }
    Ok(output)
}

// json! 中无后缀整数默认按 i32 推断。保留清单的整数宽度，例如流程修订号的 u32 上限。
fn schema_tokens(value: &Value) -> String {
    match value {
        Value::Number(n) if n.is_u64() => format!("{n}u64"),
        Value::Number(n) if n.is_i64() => format!("{n}i64"),
        Value::String(text) => format!("{text:?}"),
        Value::Array(items) => {
            let entries = items.iter().map(schema_tokens).collect::<Vec<_>>();
            format!("[{}]", entries.join(","))
        }
        Value::Object(fields) => {
            let entries = fields
                .iter()
                .map(|(key, value)| format!("{key:?}:{}", schema_tokens(value)))
                .collect::<Vec<_>>();
            format!("{{{}}}", entries.join(","))
        }
        _ => value.to_string(),
    }
}

#[derive(Default)]
struct Catalog {
    ids: BTreeSet<String>,
    names: BTreeSet<String>,
    entries: String,
    arms: String,
    locals: String,
    tools: BTreeMap<u64, String>,
    buttons: BTreeMap<u64, String>,
}

fn ordered(items: &mut BTreeMap<u64, String>, record: &Value, code: String) -> Result<()> {
    let order = record["order"].as_u64().ok_or("缺少顺序")?;
    if items.insert(order, code).is_some() {
        return Err(format!("重复序号 {order}").into());
    }
    Ok(())
}

struct Binding<'a> {
    tool: Option<&'a str>,
    route: &'static str,
    effect: &'static str,
    local_tool: String,
}

#[derive(Clone, Copy)]
struct Permissions {
    interaction: bool,
    write: bool,
    confirm: bool,
}

fn tool_policy(
    cap: &Value,
    name: &str,
    permissions: Permissions,
) -> Result<(&'static str, &'static str)> {
    let Permissions {
        interaction,
        write,
        confirm,
    } = permissions;
    let route = match required(&cap["operation_events"], "route")? {
        "desktop_approval" if confirm => "Approval",
        "desktop_query" if confirm => "Query",
        "session_log" if !confirm && !interaction && !write => "Session",
        _ => return Err(format!("工具路由或审批条件不匹配 {name}").into()),
    };
    let effect = tool_effect(&cap["mcp"], name)?;
    if route != "Approval" && effect != "Read" {
        return Err(format!("只读路由禁止状态变更 {name}").into());
    }
    if effect == "Write" && !(write && confirm) {
        return Err(format!("写入操作必须申请写权并确认 {name}").into());
    }
    Ok((route, effect))
}

fn tool_effect(mcp: &Value, name: &str) -> Result<&'static str> {
    let effect = match required(mcp, "effect")? {
        "read" => "Read",
        "write" => "Write",
        "page_switch" => "PageSwitch",
        "control" => "Control",
        "local" => "Local",
        _ => return Err(format!("未知操作类型 {name}").into()),
    };
    Ok(effect)
}

impl Catalog {
    fn register(&mut self, cap: &Value) -> Result<()> {
        let index = self.ids.len();
        let id = required(cap, "id")?;
        let title = required(cap, "title")?;
        if !self.ids.insert(id.to_owned()) {
            return Err(format!("能力重复 {id}").into());
        }
        let permissions = &cap["permissions"];
        let interaction = flag(permissions, "interaction_lease")?;
        let write = flag(permissions, "write_lease")?;
        let confirm = flag(permissions, "human_confirmation")?;
        let mcp = &cap["mcp"];
        let Binding {
            tool,
            route,
            effect,
            local_tool,
        } = match required(mcp, "status")? {
            "implemented" => self.register_tool(
                index,
                cap,
                Permissions {
                    interaction,
                    write,
                    confirm,
                },
            )?,
            "exempt" if mcp["exemption"] == "pure_visual" => Binding {
                tool: None,
                route: "Visual",
                effect: "Local",
                local_tool: "None".into(),
            },
            _ => return Err(format!("能力缺少可用入口 {id}").into()),
        };
        let private = match mcp.get("private_arguments") {
            None => false,
            Some(v) => v.as_bool().ok_or("private_arguments 须为布尔值")?,
        };
        let step = mcp["step"].as_str();
        writeln!(
            self.entries,
            "Capability {{ id:{id:?}, title:{title:?}, tool:{tool:?}, route:Route::{route}, local_tool:{local_tool}, effect:Effect::{effect}, step:{step:?}, private_arguments:{private}, permissions: Permissions {{ interaction:{interaction}, write:{write}, confirm:{confirm} }} }},"
        )?;
        Ok(())
    }

    fn register_tool<'a>(
        &mut self,
        index: usize,
        cap: &'a Value,
        permissions: Permissions,
    ) -> Result<Binding<'a>> {
        let mcp = &cap["mcp"];
        let name = required(mcp, "tool")?;
        if !self.names.insert(name.to_owned()) {
            return Err(format!("工具重复 {name}").into());
        }
        let variant = variant(name)?;
        let (route, effect) = tool_policy(cap, name, permissions)?;
        if permissions.confirm {
            writeln!(self.arms, "Self::{variant} {{ .. }} => &ALL[{index}],")?;
        }
        if route == "Query" {
            let button = &mcp["button"];
            let label = required(button, "label")?;
            ordered(
                &mut self.buttons,
                button,
                format!("(AssistedAction::{variant} {{}}, {label:?})"),
            )?;
        }
        let description = required(mcp, "description")?;
        let schema = &mcp["contract"]["input_schema"];
        if schema["type"] != "object" {
            return Err(format!("工具参数须为对象 {name}").into());
        }
        // 对外只发布精简的工具定义，不把本机路径、测试与证据带入二进制。
        let tool = serde_json::json!({"name":name,"description":description,"inputSchema":schema});
        let tokens = schema_tokens(&tool);
        ordered(&mut self.tools, mcp, format!("serde_json::json!({tokens})"))?;
        let local_tool = if route == "Session" {
            writeln!(self.locals, "#[doc = {name:?}] {variant},")?;
            format!("Some(LocalTool::{variant})")
        } else {
            "None".to_owned()
        };
        Ok(Binding {
            tool: Some(name),
            route,
            effect,
            local_tool,
        })
    }

    fn source(self) -> String {
        let entries = self.entries;
        let arms = self.arms;
        let locals = self.locals;
        let tools = self.tools.into_values().collect::<Vec<_>>().join(",\n");
        let buttons = self.buttons.into_values().collect::<Vec<_>>().join(",\n");
        format!(
            r#"
/// 只为 session_log 路由生成变体。新增工具时 CLI 必须穷尽处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalTool {{ {locals} }}
/// 全部业务能力，包含逐项登记的纯视觉操作。
pub static ALL: &[Capability] = &[{entries}];
impl AssistedAction {{
    /// 穷尽匹配已解析的协议动作，遗漏新变体会使编译失败。
    pub const fn definition(&self) -> &'static Capability {{
        match self {{ {arms} }}
    }}
}}
/// 只读按钮与其审批动作使用相同定义，无参要求由编译器验证。
pub static QUERIES: &[(AssistedAction, &str)] = &[{buttons}];
/// 工具顺序固定为既有 MCP 发布顺序。
pub fn tools() -> Vec<serde_json::Value> {{ vec![{tools}] }}
"#
        )
    }
}

pub fn generate(out: &Path) -> Result<()> {
    const SOURCE: &str = "../../script/capabilities.json";
    println!("cargo:rerun-if-changed={SOURCE}");
    let manifest: Value = serde_json::from_slice(&fs::read(SOURCE)?)?;
    let entries = manifest["capabilities"].as_array().ok_or("缺少能力清单")?;
    let mut catalog = Catalog::default();
    for cap in entries {
        catalog.register(cap)?;
    }
    fs::write(out.join("capabilities.rs"), catalog.source())?;
    Ok(())
}
