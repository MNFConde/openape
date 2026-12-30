//! 输出结构与双模渲染。
//!
//! 结构来自 `openape_proto`：同一份类型既走 gRPC 也走 `--json`，两边不会
//! 各写一遍再漂移（M2-11 之前这里是本地 serde 结构，已下线）。

use openape_diag::{DetailLevel, Diagnostic, Fault};
use openape_proto::{BusCapabilities, ChannelProbe, ConnectInfo, ProtocolVersion, ReadResponse};
use openape_session::ChannelProbe as SessionProbe;
use serde::Serialize;

use crate::lease::{DIAGNOSTIC_CONTEXT_KEY, carried_diagnostic, diagnostic_without_carry};

/// 把会话层的探测结果转成契约类型。
pub fn probe_report(probe: SessionProbe) -> ChannelProbe {
    ChannelProbe {
        channel: probe.channel,
        backend: probe.backend.to_owned(),
        capabilities: Some(BusCapabilities {
            classic_can: probe.capabilities.classic_can(),
            can_fd: probe.capabilities.can_fd(),
            hardware_timestamp: probe.capabilities.hardware_timestamp,
        }),
    }
}

/// 把建链结果转成契约类型。协议版本缺省时留 `None`，不补 0.0。
pub fn connect_info(
    resource: u8,
    comm_mode_basic: u8,
    max_cto: u16,
    max_dto: u16,
    protocol_version: Option<(u8, u8)>,
    transport_version: Option<(u8, u8)>,
) -> ConnectInfo {
    ConnectInfo {
        resource: u32::from(resource),
        comm_mode_basic: u32::from(comm_mode_basic),
        max_cto: u32::from(max_cto),
        max_dto: u32::from(max_dto),
        protocol_version: protocol_version.map(version),
        transport_version: transport_version.map(version),
    }
}

fn version((major, minor): (u8, u8)) -> ProtocolVersion {
    ProtocolVersion {
        major: u32::from(major),
        minor: u32::from(minor),
    }
}

/// 读结果。数据以十六进制串呈现而不是 `bytes`：JSON 里的 base64 没人看得懂。
pub fn read_report(channel: String, address: String, len: u16, data: &[u8]) -> ReadResponse {
    ReadResponse {
        channel,
        address,
        len: u32::from(len),
        data_hex: data
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// 按 `--json` 选结构化或人类可读，两者共用同一份值，不会漂移。
pub fn render<T: Serialize>(
    json: bool,
    value: &T,
    human: impl FnOnce() -> String,
) -> Result<String, Fault> {
    if json {
        serde_json::to_string_pretty(value)
            .map_err(|err| crate::usage_fault(format!("结构化输出失败：{err}")))
    } else {
        Ok(human())
    }
}

/// 渲染 CLI 的故障输出。
///
/// JSON 模式保留既有 [`Fault`] 字段（`code`、`severity`、`message`、`context`、
/// `hint`、`cause`），再合并 [`Diagnostic`] 的结构化字段，旧消费者不必改解析
/// 路径；人读模式直接使用 [`Diagnostic`] 的稳定展示，两端来自同一份诊断值。
pub fn render_fault(fault: &Fault, json: bool) -> String {
    let diagnostic = fault_diagnostic(fault);
    if !json {
        return diagnostic.to_string();
    }
    fault_report_value(fault, &diagnostic)
        .and_then(|value| serde_json::to_string_pretty(&value))
        .unwrap_or_else(|_| fault.to_string())
}

fn fault_diagnostic(fault: &Fault) -> Diagnostic {
    if let Some(diagnostic) = carried_diagnostic(fault) {
        if fault.message() != diagnostic.message() {
            return diagnostic_with_message(&diagnostic, fault.message());
        }
        return diagnostic;
    }
    if fault.context(DIAGNOSTIC_CONTEXT_KEY).is_some() {
        return diagnostic_without_carry(fault);
    }
    Diagnostic::from_fault(fault)
}

fn diagnostic_with_message(diagnostic: &Diagnostic, message: &str) -> Diagnostic {
    let mut rebuilt = Diagnostic::new(diagnostic.code(), diagnostic.severity(), message.to_owned());
    if let Some(target) = diagnostic.target() {
        rebuilt = rebuilt.with_target(target.clone());
    }
    if let Some(expected) = diagnostic.expected() {
        rebuilt = rebuilt.with_expected(expected.clone());
    }
    if let Some(actual) = diagnostic.actual() {
        rebuilt = rebuilt.with_actual(actual.clone());
    }
    if !diagnostic.causes().is_empty() {
        rebuilt = rebuilt.with_causes(diagnostic.causes().iter().cloned());
    }
    rebuilt = rebuilt
        .with_execution(diagnostic.execution())
        .with_recovery(diagnostic.recovery())
        .with_retry(diagnostic.retry().clone())
        .with_detail_level(diagnostic.detail_level());
    for suggestion in diagnostic.suggestions() {
        rebuilt = rebuilt.with_suggestion(suggestion.clone());
    }
    for (key, value) in diagnostic.details() {
        rebuilt = rebuilt.with_detail(DetailLevel::Summary, key.clone(), || value.clone());
    }
    rebuilt
}

fn fault_report_value(
    fault: &Fault,
    diagnostic: &Diagnostic,
) -> Result<serde_json::Value, serde_json::Error> {
    let mut value = serde_json::to_value(fault)?;
    strip_diagnostic_context(&mut value);
    let diagnostic_value = serde_json::to_value(diagnostic)?;
    if let (Some(target), Some(extra)) = (value.as_object_mut(), diagnostic_value.as_object()) {
        for (key, field) in extra {
            target.entry(key.clone()).or_insert_with(|| field.clone());
        }
    }
    Ok(value)
}

fn strip_diagnostic_context(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            let empty_context = match object
                .get_mut("context")
                .and_then(serde_json::Value::as_object_mut)
            {
                Some(context) => {
                    context.remove(DIAGNOSTIC_CONTEXT_KEY);
                    context.is_empty()
                }
                None => false,
            };
            if empty_context {
                object.remove("context");
            }
            for child in object.values_mut() {
                strip_diagnostic_context(child);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                strip_diagnostic_context(item);
            }
        }
        _ => {}
    }
}

/// 信息源探测报告。
///
/// 目前只在 CLI 用：daemon 还没有 source 接口，等有了再上提到 `openape_proto`，
/// 免得先在契约里留一个没人消费的类型。
#[derive(Debug, Clone, Serialize)]
pub struct SourceReport {
    /// 变量清单，按符号名排序。
    pub variables: Vec<SourceVariable>,
    /// 交叉校验的结论（只有同时给了 ELF 与 A2L 时才有）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cross_check: Option<CrossCheckReport>,
    /// 加载期提示。
    pub notes: Vec<String>,
}

/// 一个变量在探测报告里的样子。
#[derive(Debug, Clone, Serialize)]
pub struct SourceVariable {
    /// 符号名。
    pub symbol: String,
    /// 首地址。
    pub address: u32,
    /// 元素类型。
    pub elem: String,
    /// 维度，空表示标量。
    pub dims: Vec<u32>,
    /// 角色。仅 ELF 档没有角色，留给用户指定。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// 语义是否缺失。`true` 表示这一条只有裸值，界面要标 `[raw]`。
    pub raw: bool,
}

/// 交叉校验结论。
#[derive(Debug, Clone, Serialize)]
pub struct CrossCheckReport {
    /// 字段不一致的清单，每条一句话。
    pub conflicts: Vec<String>,
    /// 只在 ELF 里出现的符号。
    pub only_in_elf: Vec<String>,
    /// 只在 A2L 里出现的符号。
    pub only_in_a2l: Vec<String>,
}

impl SourceReport {
    /// 人类可读的多行报告。
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("变量 {} 条\n", self.variables.len()));
        for variable in &self.variables {
            out.push_str(&format!("  {}\n", variable.render()));
        }
        if let Some(cross) = &self.cross_check {
            out.push_str(&format!("交叉校验：{} 条冲突\n", cross.conflicts.len()));
            for conflict in &cross.conflicts {
                out.push_str(&format!("  {conflict}\n"));
            }
            out.push_str(&format!(
                "仅 ELF 有 {} 条，仅 A2L 有 {} 条\n",
                cross.only_in_elf.len(),
                cross.only_in_a2l.len()
            ));
        }
        for note in &self.notes {
            out.push_str(&format!("注意：{note}\n"));
        }
        out
    }
}

impl SourceVariable {
    /// 单行：`cal_kp @0x00002090 f32 [raw]`。
    ///
    /// `[raw]` 是给用户的信号：这一条没有单位与换算，界面上看到的就是内存
    /// 里那几个字节。缺字段就标出来，不填默认值假装知道。
    pub fn render(&self) -> String {
        let dims = if self.dims.is_empty() {
            String::new()
        } else {
            let parts: Vec<String> = self.dims.iter().map(u32::to_string).collect();
            format!("[{}] ", parts.join("]["))
        };
        let role = match &self.role {
            Some(role) => role.as_str(),
            None => "未指定",
        };
        let raw = if self.raw { " [raw]" } else { "" };
        format!(
            "{} @{:#010X} {}{dims} 角色={role}{raw}",
            self.symbol, self.address, self.elem
        )
    }
}

#[cfg(test)]
mod tests {
    use openape_diag::{Domain, FaultCode, Severity};

    use super::*;

    fn fault_with_diagnostics() -> Fault {
        let inner = Fault::new(
            FaultCode::from_const(Domain::Bus, 1),
            Severity::Error,
            "socket 已关闭",
        )
        .with_context("channel", "vcan0");
        Fault::new(
            FaultCode::from_const(Domain::Session, 15),
            Severity::Error,
            "写入值超出量程",
        )
        .with_context("symbol", "engine.speed_limit")
        .with_context("field", "map[2][3]")
        .with_context("expected", "0..=100")
        .with_context("actual", "150")
        .with_context("location", "12:4")
        .with_context("batch_no", "7")
        .with_hint("按 A2L 的 min/max 调整写入值")
        .with_cause(inner)
    }

    #[test]
    fn fault_json_keeps_legacy_fields_and_adds_diagnostic_fields() {
        let fault = fault_with_diagnostics();
        let rendered = render_fault(&fault, true);
        let json: serde_json::Value = serde_json::from_str(&rendered).expect("合法 JSON");

        assert_eq!(json["code"], 4015);
        assert_eq!(json["severity"], "error");
        assert_eq!(json["message"], "写入值超出量程");
        assert_eq!(json["context"]["batch_no"], "7");
        assert_eq!(json["hint"], "按 A2L 的 min/max 调整写入值");
        assert_eq!(json["cause"]["code"], 1001);

        assert_eq!(json["target"]["kind"], "variable");
        assert_eq!(json["target"]["id"], "engine.speed_limit");
        assert_eq!(json["target"]["field"], "map[2][3]");
        assert_eq!(json["target"]["source"]["line"], 12);
        assert_eq!(json["target"]["source"]["column"], 4);
        assert_eq!(json["expected"]["kind"], "text");
        assert_eq!(json["expected"]["value"], "0..=100");
        assert_eq!(json["actual"]["value"], "150");
        assert_eq!(json["causes"][0]["code"], 1001);
        assert_eq!(json["causes"][0]["message"], "socket 已关闭");
        assert_eq!(json["execution"], "failed");
        assert_eq!(json["recovery"], "not_required");
        assert_eq!(json["retry"]["kind"], "never");
        assert_eq!(json["detail_level"], "summary");
        assert_eq!(json["suggestions"][0], "按 A2L 的 min/max 调整写入值");
        assert_eq!(json["details"]["batch_no"], "7");
    }

    #[test]
    fn fault_human_uses_the_same_diagnostic_value() {
        let human = render_fault(&fault_with_diagnostics(), false);
        assert!(human.starts_with("[4015] 写入值超出量程"), "{human}");
        assert!(
            human.contains("对象：变量 engine.speed_limit 字段 map[2][3]"),
            "{human}"
        );
        assert!(human.contains("期望 0..=100，实测 150"), "{human}");
        assert!(human.contains("执行：失败"), "{human}");
        assert!(human.contains("恢复：无需恢复"), "{human}");
        assert!(
            human.contains("建议：按 A2L 的 min/max 调整写入值"),
            "{human}"
        );
        assert!(
            human.contains("重试：禁止重试：未声明重试条件，禁止自动重试"),
            "{human}"
        );
    }

    #[test]
    fn minimal_fault_json_preserves_existing_shape() {
        let fault = Fault::new(
            FaultCode::from_const(Domain::Internal, 1),
            Severity::Error,
            "参数无效",
        );
        let rendered = render_fault(&fault, true);
        let json: serde_json::Value = serde_json::from_str(&rendered).expect("合法 JSON");
        assert_eq!(json["code"], 9001);
        assert_eq!(json["severity"], "error");
        assert_eq!(json["message"], "参数无效");
        assert!(json.get("context").is_none());
        assert!(json.get("hint").is_none());
        assert!(json.get("cause").is_none());
        assert!(json.get("target").is_none());
        assert_eq!(json["execution"], "failed");
        assert_eq!(json["recovery"], "not_required");
        assert_eq!(json["retry"]["kind"], "never");
        assert_eq!(json["detail_level"], "summary");
    }

    #[test]
    fn mismatched_carried_diagnostic_falls_back_to_outer_fault() {
        let outer_code = FaultCode::from_const(Domain::Session, 15);
        let outer = Fault::new(outer_code, Severity::Fatal, "外层故障");
        for carried in [
            Diagnostic::new(
                FaultCode::from_const(Domain::Session, 16),
                Severity::Error,
                "内部诊断",
            ),
            Diagnostic::new(outer_code, Severity::Error, "内部诊断"),
        ] {
            let fault = outer.clone().with_context(
                DIAGNOSTIC_CONTEXT_KEY,
                serde_json::to_string(
                    &carried.with_target(openape_diag::Target::variable("wrong")),
                )
                .expect("序列化"),
            );

            let human = render_fault(&fault, false);
            assert!(human.starts_with("[4015] 外层故障"), "{human}");
            assert!(!human.contains("wrong"), "{human}");

            let rendered = render_fault(&fault, true);
            let json: serde_json::Value = serde_json::from_str(&rendered).expect("合法 JSON");
            assert_eq!(json["code"], 4015);
            assert_eq!(json["severity"], "fatal");
            assert_eq!(json["message"], "外层故障");
            assert!(json.get("target").is_none());
            assert!(!rendered.contains(DIAGNOSTIC_CONTEXT_KEY));
        }
    }
}
