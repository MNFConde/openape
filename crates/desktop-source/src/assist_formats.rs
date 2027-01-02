//! 工程格式的无路径协作入口。
//!
//! 本模块只消费调用方提供的内联 DBC/CDF 文本、已有 IR 快照或有界 ELF 字节，
//! 不读取文件系统路径。A2L 导出复用 `format-a2l`，DBC/CDF 导入分别复用
//! `format-dbc` 与 `format-cdf`；结果使用版本化 JSON 信封并受固定大小上限约束。

use openape_cal_core::{AxisBinding, BindingSpec, NoticeSeverity, Role, VariableTree};
use openape_format_cdf::{Category, Scalar};
use openape_format_dbc::{ByteOrder as DbcByteOrder, Signal};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

/// 能力清单中的 A2L 导出标识。
pub const A2L_EXPORT_CAPABILITY: &str = "project.a2l_export";
/// 能力清单中的 DBC 导入标识。
pub const DBC_IMPORT_CAPABILITY: &str = "project.dbc_import";
/// 能力清单中的 CDF 导入标识。
pub const CDF_IMPORT_CAPABILITY: &str = "project.cdf_import";
/// 格式协作结果信封版本。
pub const SCHEMA_VERSION: u32 = 1;
/// 单份内联 DBC 或 CDF 文本的最大 UTF-8 字节数。
pub const MAX_INLINE_TEXT_BYTES: usize = 64 * 1024;
/// 单份 ELF 内存快照的最大字节数。
pub const MAX_A2L_ELF_BYTES: usize = crate::portable::MAX_ELF_BYTES as usize;
/// 单个格式协作结果的最大 UTF-8 字节数。
pub const MAX_RESULT_BYTES: usize = 480 * 1024;
/// A2L 导出接受的最大变量数。
pub const MAX_A2L_VARIABLES: usize = 2048;
/// A2L 导出结果中最多列出的未绑定表数量。
pub const MAX_A2L_UNBOUND_TABLES: usize = 64;

const MAX_A2L_AXES: usize = 512;
const MAX_A2L_VALUES: usize = 512;
const MAX_ROLE_NAME_BYTES: usize = 256;
const MAX_DBC_MESSAGES: usize = 64;
const MAX_DBC_SIGNALS: usize = 512;
const MAX_DBC_SKIPPED: usize = 32;
const MAX_CDF_ENTRIES: usize = 64;
const MAX_CDF_VALUES: usize = 256;
const MAX_CDF_NOTES: usize = 32;
const MAX_CDF_NAMES: usize = 256;
const MAX_NAME_BYTES: usize = 128;

const ERR_INPUT: &str = "MCP_ARGUMENT: ";
const ERR_TOO_LARGE: &str = "MCP_READ_TOO_LARGE: 格式协作结果超过固定上限";
const ERR_FAILED: &str = "MCP_READ_FAILED: 格式协作结果无法编码";

#[derive(Serialize)]
struct Envelope<T> {
    schema_version: u32,
    capability: &'static str,
    truncated: bool,
    redacted: bool,
    data: T,
}

fn encode<T: Serialize>(
    capability: &'static str,
    truncated: bool,
    data: T,
) -> Result<String, String> {
    let result = serde_json::to_string(&Envelope {
        schema_version: SCHEMA_VERSION,
        capability,
        truncated,
        redacted: false,
        data,
    })
    .map_err(|_| ERR_FAILED.to_owned())?;
    if result.len() > MAX_RESULT_BYTES {
        return Err(ERR_TOO_LARGE.to_owned());
    }
    Ok(result)
}

fn validate_inline_text(text: &str, format: &str) -> Result<(), String> {
    if text.is_empty() {
        return Err(format!("{ERR_INPUT}{format} 内联文本为空"));
    }
    if text.len() > MAX_INLINE_TEXT_BYTES {
        return Err(format!(
            "{ERR_INPUT}{format} 内联文本超过 {MAX_INLINE_TEXT_BYTES} 字节上限"
        ));
    }
    Ok(())
}

fn bounded_detail(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(256)
        .collect()
}

#[derive(Serialize)]
struct UnboundTable {
    symbol: String,
    dims: Vec<u32>,
}

#[derive(Serialize)]
struct A2lExportData {
    bytes: usize,
    variables: usize,
    axes: usize,
    values: usize,
    unbound_table_count: usize,
    unbound_tables: Vec<UnboundTable>,
    text: String,
}

fn validate_a2l_snapshot(tree: &VariableTree, binding: &AxisBinding) -> Result<(), String> {
    if tree.is_empty() {
        return Err(format!("{ERR_INPUT}A2L 导出要求至少一个变量"));
    }
    if tree.len() > MAX_A2L_VARIABLES {
        return Err(format!(
            "{ERR_INPUT}A2L 导出变量数超过 {MAX_A2L_VARIABLES} 上限"
        ));
    }
    if binding.axes().len() > MAX_A2L_AXES || binding.values().len() > MAX_A2L_VALUES {
        return Err(format!("{ERR_INPUT}A2L 轴绑定数量超过固定上限"));
    }
    for variable in tree.iter() {
        match variable.role() {
            Some(Role::Measurement | Role::Characteristic) => {}
            Some(_) | None => {
                return Err(format!(
                    "{ERR_INPUT}A2L 导出要求变量指定观测或标定角色：{}",
                    bounded_detail(variable.symbol().as_str())
                ));
            }
        }
    }
    for value in binding.values() {
        let Some(variable) = tree.get(value.symbol()) else {
            return Err(format!(
                "{ERR_INPUT}A2L 绑定值不在变量树中：{}",
                bounded_detail(value.symbol().as_str())
            ));
        };
        if variable.role() != Some(Role::Characteristic) {
            return Err(format!(
                "{ERR_INPUT}A2L 绑定值须指定为标定角色：{}",
                bounded_detail(value.symbol().as_str())
            ));
        }
    }
    for axis in binding.axes() {
        let Some(variable) = tree.get(axis.symbol()) else {
            return Err(format!(
                "{ERR_INPUT}A2L 绑定轴不在变量树中：{}",
                bounded_detail(axis.symbol().as_str())
            ));
        };
        if variable.role() != Some(Role::Characteristic) {
            return Err(format!(
                "{ERR_INPUT}A2L 绑定轴须指定为标定角色：{}",
                bounded_detail(axis.symbol().as_str())
            ));
        }
    }
    Ok(())
}

fn unbound_tables(tree: &VariableTree, binding: &AxisBinding) -> (usize, Vec<UnboundTable>, bool) {
    let mut bound: HashSet<&str> = binding
        .values()
        .iter()
        .map(|value| value.symbol().as_str())
        .collect();
    bound.extend(binding.axes().iter().map(|axis| axis.symbol().as_str()));
    let mut total = 0usize;
    let mut listed = Vec::new();
    for variable in tree.iter() {
        if variable.role() != Some(Role::Characteristic)
            || variable.dims().is_empty()
            || variable.semantics().is_ascii()
            || bound.contains(variable.symbol().as_str())
        {
            continue;
        }
        total = total.saturating_add(1);
        if listed.len() < MAX_A2L_UNBOUND_TABLES {
            listed.push(UnboundTable {
                symbol: variable.symbol().as_str().to_owned(),
                dims: variable.dims().to_vec(),
            });
        }
    }
    let truncated = total > listed.len();
    (total, listed, truncated)
}

/// 从已有 IR 快照导出 A2L，并在返回前完成回读解析校验。
///
/// 树中的每个变量都必须已有用户指定的观测或标定角色；绑定轴和绑定值还必须是
/// 标定角色。返回的 `data.text` 是完整 A2L 文本，`data.unbound_tables` 列出
/// 会按 `VAL_BLK` 导出的未绑轴标定量。完整结果超过
/// [`MAX_RESULT_BYTES`] 时返回固定错误，不截断 A2L 文本。
pub fn export_a2l(tree: &VariableTree, binding: &AxisBinding) -> Result<String, String> {
    validate_a2l_snapshot(tree, binding)?;
    let (unbound_table_count, unbound_tables, report_truncated) = unbound_tables(tree, binding);
    let text = openape_format_a2l::write_a2l(tree, binding).map_err(|error| {
        format!(
            "{ERR_INPUT}A2L 导出条件不满足：{}",
            bounded_detail(&error.to_string())
        )
    })?;
    openape_format_a2l::load_str(&text, None)
        .map_err(|_| "MCP_READ_FAILED: 生成的 A2L 未通过回读校验".to_owned())?;
    encode(
        A2L_EXPORT_CAPABILITY,
        report_truncated,
        A2lExportData {
            bytes: text.len(),
            variables: tree.len(),
            axes: binding.axes().len(),
            values: binding.values().len(),
            unbound_table_count,
            unbound_tables,
            text,
        },
    )
}

fn checked_roles(roles: &[(String, Role)]) -> Result<BTreeMap<&str, Role>, String> {
    if roles.is_empty() || roles.len() > MAX_A2L_VARIABLES {
        return Err(format!(
            "{ERR_INPUT}角色清单须含 1 至 {MAX_A2L_VARIABLES} 项"
        ));
    }
    let mut selected = BTreeMap::new();
    for (symbol, role) in roles {
        if symbol.is_empty()
            || symbol.len() > MAX_ROLE_NAME_BYTES
            || symbol.trim() != symbol
            || symbol.chars().any(char::is_control)
        {
            return Err(format!("{ERR_INPUT}角色清单包含无效符号"));
        }
        match role {
            Role::Measurement | Role::Characteristic => {}
            _ => return Err(format!("{ERR_INPUT}角色清单包含不支持的变量角色")),
        }
        if selected.insert(symbol.as_str(), *role).is_some() {
            return Err(format!("{ERR_INPUT}角色清单包含重复符号"));
        }
    }
    Ok(selected)
}

/// 从有界 ELF 字节与显式角色选择导出 A2L。
///
/// `roles` 必须恰好覆盖 ELF 进 IR 后的全部变量，不推测角色。`binding` 为
/// `None` 时按无轴绑定处理，数组以 `VAL_BLK` 导出；提供绑定时先在内存中按
/// R1–R7 解析。函数只解析 `elf` 字节，不接受路径或重新读盘。
pub fn export_a2l_from_elf(
    elf: &[u8],
    roles: &[(String, Role)],
    binding: Option<&BindingSpec>,
) -> Result<String, String> {
    if elf.is_empty() {
        return Err(format!("{ERR_INPUT}ELF 内存数据为空"));
    }
    if elf.len() > MAX_A2L_ELF_BYTES {
        return Err(format!(
            "{ERR_INPUT}ELF 内存数据超过 {MAX_A2L_ELF_BYTES} 字节上限"
        ));
    }
    let selected = checked_roles(roles)?;
    if let Some(spec) = binding
        && (spec.axes().len() > MAX_A2L_AXES || spec.values().len() > MAX_A2L_VALUES)
    {
        return Err(format!("{ERR_INPUT}轴绑定数量超过固定上限"));
    }

    let source = openape_format_elf::load_bytes(elf)
        .map_err(|_| format!("{ERR_INPUT}ELF 无法解析或缺少可用调试信息"))?;
    if source.project_variables().len() > MAX_A2L_VARIABLES {
        return Err(format!(
            "{ERR_INPUT}ELF 变量数超过 {MAX_A2L_VARIABLES} 上限"
        ));
    }
    let (raw_tree, _) = source
        .to_ir()
        .map_err(|_| format!("{ERR_INPUT}ELF 变量无法进入 IR"))?;
    if raw_tree.len() > MAX_A2L_VARIABLES {
        return Err(format!(
            "{ERR_INPUT}ELF 变量数超过 {MAX_A2L_VARIABLES} 上限"
        ));
    }
    let known: HashSet<&str> = raw_tree
        .iter()
        .map(|variable| variable.symbol().as_str())
        .collect();
    if selected.keys().any(|symbol| !known.contains(*symbol)) {
        return Err(format!("{ERR_INPUT}角色清单包含 ELF 中不存在的符号"));
    }

    let mut assigned = Vec::with_capacity(raw_tree.len());
    for variable in raw_tree.iter() {
        let role = selected
            .get(variable.symbol().as_str())
            .copied()
            .ok_or_else(|| format!("{ERR_INPUT}ELF 变量缺少显式角色"))?;
        assigned.push(variable.clone().with_role(role));
    }
    let tree =
        VariableTree::new(assigned).map_err(|_| format!("{ERR_INPUT}ELF 展开后的变量符号重复"))?;
    let resolved = match binding {
        Some(spec) => AxisBinding::resolve(&tree, spec).map_err(|error| {
            format!(
                "{ERR_INPUT}轴绑定与 ELF 变量不匹配：{}",
                bounded_detail(&error.to_string())
            )
        })?,
        None => AxisBinding::default(),
    };
    export_a2l(&tree, &resolved)
}

#[derive(Serialize)]
struct DbcSignalData {
    name: String,
    start_bit: u32,
    len: u32,
    byte_order: &'static str,
    signed: bool,
    factor: f64,
    offset: f64,
    min: f64,
    max: f64,
    unit: String,
}

#[derive(Serialize)]
struct DbcMessageData {
    id: u32,
    dbc_id: u32,
    extended: bool,
    dlc: usize,
    name: String,
    signal_count: usize,
    signals: Vec<DbcSignalData>,
}

#[derive(Serialize)]
struct DbcImportData {
    input_bytes: usize,
    message_count: usize,
    signal_count: usize,
    skipped_count: usize,
    messages: Vec<DbcMessageData>,
    skipped: Vec<String>,
}

fn dbc_byte_order(order: DbcByteOrder) -> &'static str {
    match order {
        DbcByteOrder::Intel => "intel",
        DbcByteOrder::Motorola => "motorola",
    }
}

fn dbc_signal(signal: &Signal) -> DbcSignalData {
    DbcSignalData {
        name: signal.name().to_owned(),
        start_bit: signal.start_bit(),
        len: signal.len(),
        byte_order: dbc_byte_order(signal.byte_order()),
        signed: signal.is_signed(),
        factor: signal.factor(),
        offset: signal.offset(),
        min: signal.min(),
        max: signal.max(),
        unit: signal.unit().to_owned(),
    }
}

fn dbc_signal_is_finite(signal: &Signal) -> bool {
    signal.factor().is_finite()
        && signal.offset().is_finite()
        && signal.min().is_finite()
        && signal.max().is_finite()
}

/// 解析内联 DBC 文本并返回有界的消息、信号与跳过类别摘要。
///
/// 输入上限为 [`MAX_INLINE_TEXT_BYTES`]。消息最多返回 64 条、信号最多返回
/// 512 个、跳过类别最多返回 32 项；总计数始终完整，发生截断时信封的
/// `truncated` 为 `true`。非有限换算参数会被拒绝，避免输出不稳定的 JSON。
pub fn import_dbc(text: &str) -> Result<String, String> {
    validate_inline_text(text, "DBC")?;
    let database = openape_format_dbc::load_str(text)
        .map_err(|_| format!("{ERR_INPUT}DBC 解析失败，请检查内联文本"))?;

    let mut message_count = 0usize;
    let mut signal_count = 0usize;
    let mut shown_signals = 0usize;
    let mut messages = Vec::new();
    let mut truncated = false;
    for message in database.messages() {
        message_count = message_count.saturating_add(1);
        let signals = message.signals();
        signal_count = signal_count.saturating_add(signals.len());
        if signals.iter().any(|signal| !dbc_signal_is_finite(signal)) {
            return Err(format!("{ERR_INPUT}DBC 包含非有限的信号换算参数"));
        }
        if messages.len() >= MAX_DBC_MESSAGES {
            truncated = true;
            continue;
        }
        let mut shown = Vec::new();
        for signal in signals {
            if shown_signals < MAX_DBC_SIGNALS {
                shown.push(dbc_signal(signal));
                shown_signals = shown_signals.saturating_add(1);
            } else {
                truncated = true;
            }
        }
        messages.push(DbcMessageData {
            id: message.id(),
            dbc_id: message.dbc_id(),
            extended: message.is_extended(),
            dlc: message.dlc(),
            name: message.name().to_owned(),
            signal_count: signals.len(),
            signals: shown,
        });
    }
    let skipped = database.skipped();
    let skipped_count = skipped.len();
    let shown_skipped = skipped
        .iter()
        .take(MAX_DBC_SKIPPED)
        .cloned()
        .collect::<Vec<_>>();
    if skipped_count > shown_skipped.len() {
        truncated = true;
    }
    encode(
        DBC_IMPORT_CAPABILITY,
        truncated,
        DbcImportData {
            input_bytes: text.len(),
            message_count,
            signal_count,
            skipped_count,
            messages,
            skipped: shown_skipped,
        },
    )
}

#[derive(Serialize)]
#[serde(untagged)]
enum CdfValueData {
    Number(f64),
    Text(String),
}

#[derive(Serialize)]
struct CdfEntryData {
    system: String,
    path: String,
    category: Option<&'static str>,
    unit: Option<String>,
    dims: Vec<usize>,
    shape_matches: bool,
    value_count: usize,
    values: Vec<CdfValueData>,
}

#[derive(Serialize)]
struct CdfNoteData {
    severity: &'static str,
    subject: String,
    message: String,
}

#[derive(Serialize)]
struct CdfMatchedData {
    name: String,
    path: String,
}

#[derive(Serialize)]
struct CdfAssignmentData {
    matched_count: usize,
    cdf_only_count: usize,
    name_only_count: usize,
    complete: bool,
    matched: Vec<CdfMatchedData>,
    cdf_only: Vec<String>,
    name_only: Vec<String>,
}

#[derive(Serialize)]
struct CdfImportData {
    input_bytes: usize,
    entry_count: usize,
    value_count: usize,
    note_count: usize,
    shape_mismatch_count: usize,
    entries: Vec<CdfEntryData>,
    notes: Vec<CdfNoteData>,
    assignment: CdfAssignmentData,
}

fn validate_expected_names(names: &[String]) -> Result<(), String> {
    if names.len() > MAX_CDF_NAMES {
        return Err(format!("{ERR_INPUT}变量名快照超过 {MAX_CDF_NAMES} 项上限"));
    }
    let mut seen = HashSet::new();
    for name in names {
        if name.is_empty()
            || name.len() > MAX_NAME_BYTES
            || name.trim() != name
            || name.chars().any(char::is_control)
        {
            return Err(format!("{ERR_INPUT}变量名快照包含无效名称"));
        }
        if !seen.insert(name.as_str()) {
            return Err(format!("{ERR_INPUT}变量名快照包含重复名称"));
        }
    }
    Ok(())
}

fn cdf_value(value: &Scalar) -> CdfValueData {
    match value {
        Scalar::Number(number) => CdfValueData::Number(*number),
        Scalar::Text(text) => CdfValueData::Text(text.clone()),
    }
}

/// 解析内联 CDF 文本，并按本地变量名快照拆分精确匹配结果。
///
/// 输入文本与 `names` 均受固定上限约束，不接受路径。最多返回 64 条条目、
/// 256 个值和 32 条告警；`assignment` 的每个清单最多 256 项。总计数与
/// `shape_matches` 覆盖完整解析结果，任何列表截断都会把信封的 `truncated`
/// 置为 `true`。`names` 为空时仍返回 `assignment`，所有 CDF 条目归入
/// `cdf_only`。
pub fn import_cdf(text: &str, names: &[String]) -> Result<String, String> {
    validate_inline_text(text, "CDF")?;
    validate_expected_names(names)?;
    let document = openape_format_cdf::parse_str(text)
        .map_err(|_| format!("{ERR_INPUT}CDF 解析失败，请检查内联文本"))?;

    let assignment = document.assign(names.iter().map(String::as_str));
    let matched_count = assignment.matched().len();
    let cdf_only_count = assignment.cdf_only().len();
    let name_only_count = assignment.name_only().len();
    let complete = assignment.is_complete();
    let mut truncated = matched_count > MAX_CDF_NAMES
        || cdf_only_count > MAX_CDF_NAMES
        || name_only_count > MAX_CDF_NAMES;
    let matched = assignment
        .matched()
        .iter()
        .take(MAX_CDF_NAMES)
        .map(|(name, entry)| CdfMatchedData {
            name: (*name).to_owned(),
            path: entry.path().to_owned(),
        })
        .collect();
    let cdf_only = assignment
        .cdf_only()
        .iter()
        .take(MAX_CDF_NAMES)
        .map(|entry| entry.path().to_owned())
        .collect();
    let name_only = assignment
        .name_only()
        .iter()
        .take(MAX_CDF_NAMES)
        .map(|name| (*name).to_owned())
        .collect();

    let mut entry_count = 0usize;
    let mut value_count = 0usize;
    let mut shape_mismatch_count = 0usize;
    let mut shown_values = 0usize;
    let mut entries = Vec::new();
    for entry in document.entries() {
        entry_count = entry_count.saturating_add(1);
        value_count = value_count.saturating_add(entry.values().len());
        if !entry.shape_matches() {
            shape_mismatch_count = shape_mismatch_count.saturating_add(1);
        }
        for value in entry.values() {
            if value.as_number().is_some_and(|number| !number.is_finite()) {
                return Err(format!("{ERR_INPUT}CDF 包含非有限数值"));
            }
        }
        if entries.len() >= MAX_CDF_ENTRIES {
            truncated = true;
            continue;
        }
        let mut values = Vec::new();
        for value in entry.values() {
            if shown_values < MAX_CDF_VALUES {
                values.push(cdf_value(value));
                shown_values = shown_values.saturating_add(1);
            } else {
                truncated = true;
            }
        }
        entries.push(CdfEntryData {
            system: entry.system().to_owned(),
            path: entry.path().to_owned(),
            category: entry.category().map(Category::as_str),
            unit: entry.unit().map(str::to_owned),
            dims: entry.dims().to_vec(),
            shape_matches: entry.shape_matches(),
            value_count: entry.values().len(),
            values,
        });
    }
    if value_count > shown_values {
        truncated = true;
    }

    let notes = document.notes();
    let note_count = notes.len();
    let shown_notes = notes
        .iter()
        .take(MAX_CDF_NOTES)
        .map(|note| CdfNoteData {
            severity: match note.severity() {
                NoticeSeverity::Info => "info",
                NoticeSeverity::Warning => "warning",
            },
            subject: note.subject().to_owned(),
            message: note.message().to_owned(),
        })
        .collect::<Vec<_>>();
    if note_count > shown_notes.len() {
        truncated = true;
    }

    encode(
        CDF_IMPORT_CAPABILITY,
        truncated,
        CdfImportData {
            input_bytes: text.len(),
            entry_count,
            value_count,
            note_count,
            shape_mismatch_count,
            entries,
            notes: shown_notes,
            assignment: CdfAssignmentData {
                matched_count,
                cdf_only_count,
                name_only_count,
                complete,
                matched,
                cdf_only,
                name_only,
            },
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const GOLDEN_A2L: &str = include_str!("../../../fixtures/a2l/axis-binding-golden.a2l");
    const GOLDEN_ELF: &[u8] = include_bytes!("../../../fixtures/elf/test.elf");
    const GOLDEN_BINDING: &str = include_str!("../../../fixtures/config/axis-binding-golden.toml");
    const TYPICAL_DBC: &str = include_str!("../../../fixtures/dbc/typical.dbc");
    const MINIMAL_CDF: &str = include_str!("../../../fixtures/cdf/minimal.cdf");

    fn json(text: &str) -> Value {
        serde_json::from_str(text).expect("结果必须是 JSON")
    }

    #[test]
    fn a2l_export_generates_reparseable_text_from_an_ir_snapshot() {
        let source = openape_format_a2l::load_str(GOLDEN_A2L, None).expect("golden A2L 必须能读");
        let result = export_a2l(source.tree(), source.binding()).expect("snapshot 导出");
        let value = json(&result);
        assert_eq!(value["capability"], A2L_EXPORT_CAPABILITY);
        assert_eq!(value["truncated"], false);
        assert_eq!(value["data"]["variables"], 3);
        assert_eq!(value["data"]["axes"], 2);
        assert_eq!(value["data"]["values"], 1);
        assert_eq!(value["data"]["unbound_table_count"], 0);
        let text = value["data"]["text"].as_str().expect("A2L 文本");
        assert_eq!(
            text.len(),
            value["data"]["bytes"].as_u64().expect("字节数") as usize
        );
        let reparsed = openape_format_a2l::load_str(text, None).expect("导出件可回读");
        assert_eq!(reparsed.tree(), source.tree());
        assert_eq!(reparsed.binding(), source.binding());
        assert!(reparsed.notes().is_empty());
    }

    #[test]
    fn a2l_export_from_bounded_elf_uses_explicit_roles_and_binding() {
        let source = openape_format_elf::load_bytes(GOLDEN_ELF).expect("golden ELF");
        let (raw_tree, _) = source.to_ir().expect("ELF 进 IR");
        let roles = raw_tree
            .iter()
            .map(|variable| {
                let role = if matches!(
                    variable.symbol().as_str(),
                    "cal_map" | "cal_axis_x" | "cal_axis_y"
                ) {
                    Role::Characteristic
                } else {
                    Role::Measurement
                };
                (variable.symbol().as_str().to_owned(), role)
            })
            .collect::<Vec<_>>();
        let config =
            openape_cal_core::ProjectConfig::from_toml(GOLDEN_BINDING).expect("golden 绑定配置");
        let result =
            export_a2l_from_elf(GOLDEN_ELF, &roles, Some(config.binding())).expect("ELF 导出");
        let value = json(&result);
        let text = value["data"]["text"].as_str().expect("A2L 文本");
        assert!(text.contains("MAP"));
        assert!(text.contains("MATRIX_DIM 3 4"));
        assert!(text.contains("AXIS_PTS_REF x_speed"));
        openape_format_a2l::load_str(text, None).expect("ELF 导出件必须可回读");

        let unbound_roles = raw_tree
            .iter()
            .map(|variable| {
                let role = if variable.symbol().as_str() == "cal_map" {
                    Role::Characteristic
                } else {
                    Role::Measurement
                };
                (variable.symbol().as_str().to_owned(), role)
            })
            .collect::<Vec<_>>();
        let value = json(&export_a2l_from_elf(GOLDEN_ELF, &unbound_roles, None).expect("无轴导出"));
        assert_eq!(value["data"]["unbound_table_count"], 1);
        assert_eq!(value["data"]["unbound_tables"][0]["symbol"], "cal_map");
        assert_eq!(
            value["data"]["unbound_tables"][0]["dims"],
            serde_json::json!([4, 3])
        );
    }

    #[test]
    fn a2l_export_rejects_missing_roles_and_noncharacteristic_bindings() {
        let source = openape_format_elf::load_bytes(GOLDEN_ELF).expect("golden ELF");
        let (tree, _) = source.to_ir().expect("ELF 进 IR");
        let error = export_a2l(&tree, &AxisBinding::default()).expect_err("缺角色必须拒绝");
        assert!(error.starts_with(ERR_INPUT));

        let roles = tree
            .iter()
            .map(|variable| (variable.symbol().as_str().to_owned(), Role::Measurement))
            .collect::<Vec<_>>();
        let config =
            openape_cal_core::ProjectConfig::from_toml(GOLDEN_BINDING).expect("golden 绑定配置");
        let error = export_a2l_from_elf(GOLDEN_ELF, &roles, Some(config.binding()))
            .expect_err("绑定值必须是标定角色");
        assert!(error.contains("标定角色"));
    }

    #[test]
    fn dbc_import_parses_messages_and_signals_into_bounded_json() {
        let result = import_dbc(TYPICAL_DBC).expect("DBC 导入");
        let value = json(&result);
        assert_eq!(value["capability"], DBC_IMPORT_CAPABILITY);
        assert_eq!(value["truncated"], false);
        assert_eq!(value["data"]["message_count"], 2);
        assert_eq!(value["data"]["signal_count"], 6);
        assert_eq!(value["data"]["skipped_count"], 0);
        let messages = value["data"]["messages"].as_array().expect("消息");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["id"], 256);
        assert_eq!(messages[0]["name"], "EngineData");
        assert_eq!(messages[0]["signals"][0]["name"], "EngineSpeed");
        assert_eq!(messages[0]["signals"][0]["byte_order"], "intel");
        assert_eq!(messages[0]["signals"][0]["factor"], 0.25);
        assert_eq!(messages[0]["signals"][3]["byte_order"], "motorola");
    }

    #[test]
    fn dbc_import_enforces_input_and_output_bounds() {
        let oversized = "x".repeat(MAX_INLINE_TEXT_BYTES + 1);
        assert!(
            import_dbc(&oversized)
                .expect_err("输入过大")
                .starts_with(ERR_INPUT)
        );
        assert!(
            import_dbc("VERSION \"only\"")
                .expect_err("无消息")
                .starts_with(ERR_INPUT)
        );

        let mut text = String::from("VERSION \"many\"\n");
        for index in 0..(MAX_DBC_MESSAGES + 1) {
            text.push_str(&format!("BO_ {index} M{index}: 1 ECU\n"));
        }
        let value = json(&import_dbc(&text).expect("消息超过输出上限仍应成功"));
        assert_eq!(value["truncated"], true);
        assert_eq!(value["data"]["message_count"], MAX_DBC_MESSAGES + 1);
        assert_eq!(
            value["data"]["messages"].as_array().expect("消息").len(),
            MAX_DBC_MESSAGES
        );

        let mut text = String::from("VERSION \"signals\"\nBO_ 1 Many: 8 ECU\n");
        for index in 0..(MAX_DBC_SIGNALS + 1) {
            text.push_str(&format!(" SG_ S{index} : 0|1@1+ (1,0) [0|1] \"\" ECU\n"));
        }
        let value = json(&import_dbc(&text).expect("信号超过输出上限仍应成功"));
        assert_eq!(value["truncated"], true);
        assert_eq!(value["data"]["signal_count"], MAX_DBC_SIGNALS + 1);
        assert_eq!(
            value["data"]["messages"][0]["signals"]
                .as_array()
                .expect("信号")
                .len(),
            MAX_DBC_SIGNALS
        );
    }

    #[test]
    fn cdf_import_projects_entries_shape_notes_and_exact_assignments() {
        let names = vec![
            "n_max".to_owned(),
            "kf_curve".to_owned(),
            "ctrl.gain".to_owned(),
            "not_in_cdf".to_owned(),
        ];
        let result = import_cdf(MINIMAL_CDF, &names).expect("CDF 导入");
        let value = json(&result);
        assert_eq!(value["capability"], CDF_IMPORT_CAPABILITY);
        assert_eq!(value["truncated"], false);
        assert_eq!(value["data"]["entry_count"], 6);
        assert_eq!(value["data"]["value_count"], 11);
        assert_eq!(value["data"]["note_count"], 1);
        assert_eq!(value["data"]["shape_mismatch_count"], 0);
        assert_eq!(value["data"]["assignment"]["matched_count"], 3);
        assert_eq!(value["data"]["assignment"]["cdf_only_count"], 3);
        assert_eq!(value["data"]["assignment"]["name_only_count"], 1);
        assert_eq!(value["data"]["assignment"]["complete"], false);
        assert_eq!(value["data"]["entries"][0]["path"], "n_max");
        assert_eq!(value["data"]["entries"][4]["category"], "ASCII");
        assert_eq!(value["data"]["entries"][4]["values"][0], "OpenAPE");
        assert_eq!(value["data"]["entries"][5]["path"], "ctrl.gain");
        assert_eq!(value["data"]["notes"][0]["severity"], "info");
    }

    #[test]
    fn cdf_import_reports_shape_mismatch_and_bounds_output() {
        let mismatch = r#"<MSRSW><SW-SYSTEMS><SW-SYSTEM><SHORT-NAME>S</SHORT-NAME>
<SW-INSTANCE-SPEC><SW-INSTANCE-TREE><SHORT-NAME>T</SHORT-NAME>
<SW-INSTANCE><SHORT-NAME>bad</SHORT-NAME><CATEGORY>VALUE_ARRAY</CATEGORY>
<SW-VALUE-CONT><SW-ARRAYSIZE><V>2</V></SW-ARRAYSIZE>
<SW-VALUES-PHYS><V>1</V></SW-VALUES-PHYS></SW-VALUE-CONT></SW-INSTANCE>
</SW-INSTANCE-TREE></SW-INSTANCE-SPEC></SW-SYSTEM></SW-SYSTEMS></MSRSW>"#;
        let value = json(&import_cdf(mismatch, &[]).expect("形状不一致只提示不拒绝"));
        assert_eq!(value["data"]["shape_mismatch_count"], 1);
        assert_eq!(value["data"]["entries"][0]["shape_matches"], false);

        let mut text = String::from(
            "<MSRSW><SW-SYSTEMS><SW-SYSTEM><SHORT-NAME>S</SHORT-NAME>\
             <SW-INSTANCE-SPEC><SW-INSTANCE-TREE><SHORT-NAME>T</SHORT-NAME>",
        );
        for index in 0..(MAX_CDF_ENTRIES + 1) {
            text.push_str(&format!(
                "<SW-INSTANCE><SHORT-NAME>x{index}</SHORT-NAME><CATEGORY>VALUE</CATEGORY>\
                 <SW-VALUE-CONT><SW-VALUES-PHYS><V>{index}</V></SW-VALUES-PHYS></SW-VALUE-CONT>\
                 </SW-INSTANCE>"
            ));
        }
        text.push_str("</SW-INSTANCE-TREE></SW-INSTANCE-SPEC></SW-SYSTEM></SW-SYSTEMS></MSRSW>");
        let value = json(&import_cdf(&text, &[]).expect("条目超过输出上限仍应成功"));
        assert_eq!(value["truncated"], true);
        assert_eq!(value["data"]["entry_count"], MAX_CDF_ENTRIES + 1);
        assert_eq!(
            value["data"]["entries"].as_array().expect("条目").len(),
            MAX_CDF_ENTRIES
        );

        let values = (0..=MAX_CDF_VALUES)
            .map(|value| format!("<V>{value}</V>"))
            .collect::<String>();
        let oversized_values = format!(
            "<MSRSW><SW-SYSTEMS><SW-SYSTEM><SHORT-NAME>S</SHORT-NAME>\
             <SW-INSTANCE-SPEC><SW-INSTANCE-TREE><SHORT-NAME>T</SHORT-NAME>\
             <SW-INSTANCE><SHORT-NAME>many</SHORT-NAME><CATEGORY>VALUE_ARRAY</CATEGORY>\
             <SW-VALUE-CONT><SW-ARRAYSIZE><V>{}</V></SW-ARRAYSIZE>\
             <SW-VALUES-PHYS>{values}</SW-VALUES-PHYS></SW-VALUE-CONT></SW-INSTANCE>\
             </SW-INSTANCE-TREE></SW-INSTANCE-SPEC></SW-SYSTEM></SW-SYSTEMS></MSRSW>",
            MAX_CDF_VALUES + 1
        );
        let value = json(&import_cdf(&oversized_values, &[]).expect("值超过输出上限仍应成功"));
        assert_eq!(value["truncated"], true);
        assert_eq!(value["data"]["value_count"], MAX_CDF_VALUES + 1);
        assert_eq!(
            value["data"]["entries"][0]["values"]
                .as_array()
                .expect("值")
                .len(),
            MAX_CDF_VALUES
        );
    }

    #[test]
    fn cdf_import_rejects_invalid_text_and_invalid_name_snapshots() {
        assert!(
            import_cdf("<MSRSW>", &[])
                .expect_err("截断 XML")
                .starts_with(ERR_INPUT)
        );
        let duplicate = vec!["same".to_owned(), "same".to_owned()];
        assert!(
            import_cdf(MINIMAL_CDF, &duplicate)
                .expect_err("重复名称")
                .starts_with(ERR_INPUT)
        );
        let oversized = "x".repeat(MAX_INLINE_TEXT_BYTES + 1);
        assert!(
            import_cdf(&oversized, &[])
                .expect_err("输入过大")
                .starts_with(ERR_INPUT)
        );
    }
}
