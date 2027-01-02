//! 用能力登记中的独立契约核对 MCP 实际公布的桌面工具参数。
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn desktop_tool_inputs_match_registered_contracts() -> Result<(), Box<dyn std::error::Error>> {
    let registry: Value = serde_json::from_str(include_str!("../../../script/capabilities.json"))?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .env_remove("OPENAPE_ASSIST_PORT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let request = json!({"jsonrpc":"2.0", "id":1, "method":"tools/list"});
    writeln!(child.stdin.take().ok_or("MCP stdin")?, "{request}")?;
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    let tools = reply["result"]["tools"].as_array().ok_or("缺少工具列表")?;

    let mut checked = 0;
    for entry in registry["capabilities"].as_array().ok_or("缺少能力清单")? {
        if !matches!(
            entry["operation_events"]["route"].as_str(),
            Some("desktop_approval" | "desktop_query")
        ) {
            continue;
        }
        let mcp = &entry["mcp"];
        let name = mcp["tool"].as_str().ok_or("缺少桌面工具名")?;
        let mut matches = tools.iter().filter(|tool| tool["name"] == name);
        let tool = matches.next().ok_or_else(|| format!("缺少工具 {name}"))?;
        assert!(matches.next().is_none(), "重复工具 {name}");
        check_input(name, &tool["inputSchema"], &mcp["contract"]["input_schema"]);
        checked += 1;
    }
    assert!(checked > 0, "未找到桌面工具契约");
    Ok(())
}

fn check_input(path: &str, actual: &Value, expected: &Value) {
    assert_eq!(actual["type"], expected["type"], "{path}.type");
    for key in [
        "oneOf",
        "not",
        "minimum",
        "maximum",
        "maxLength",
        "maxItems",
        "pattern",
    ] {
        assert_eq!(actual.get(key), expected.get(key), "{path}.{key}");
    }
    for (key, default) in [
        ("minLength", json!(0)),
        ("minItems", json!(0)),
        ("uniqueItems", json!(false)),
        ("additionalProperties", json!(true)),
    ] {
        assert_eq!(
            actual.get(key).unwrap_or(&default),
            expected.get(key).unwrap_or(&default),
            "{path}.{key}"
        );
    }
    for key in ["required", "enum"] {
        // 必填列表默认可空，枚举一旦声明就必须列出可选值。
        let members = |schema: &Value| {
            let empty = json!([]);
            let values = schema.get(key).unwrap_or(&empty);
            let Some(list) = values.as_array() else {
                panic!("{path}.{key} 必须是数组");
            };
            assert!(
                key != "enum" || schema.get(key).is_none() || !list.is_empty(),
                "{path}.enum 为空"
            );
            let set = list.iter().map(Value::to_string).collect::<BTreeSet<_>>();
            assert_eq!(set.len(), list.len(), "{path}.{key} 存在重复项");
            set
        };
        assert_eq!(members(actual), members(expected), "{path}.{key}");
    }
    if let Some(fields) = expected["properties"].as_object() {
        let Some(advertised) = actual["properties"].as_object() else {
            panic!("{path} 缺少 properties");
        };
        assert_eq!(
            advertised.keys().collect::<BTreeSet<_>>(),
            fields.keys().collect::<BTreeSet<_>>(),
            "{path} 字段不符"
        );
        for (name, field) in fields {
            check_input(
                &format!("{path}.{name}"),
                &actual["properties"][name],
                field,
            );
        }
    }
    if let Some(items) = expected.get("items") {
        check_input(&format!("{path}[]"), &actual["items"], items);
    }
}
