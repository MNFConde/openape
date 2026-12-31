//! 脚本工具的对外入口（M9-03.15）：能力探测、快速校验、样例与 MCP 服务。
//!
//! 这一层只做"给人（或用户的 AI）看"的翻译：诊断的四个字段（阶段、稳定码、
//! 源位置、期望/实测/下一步）已经在 `openape-script` 里成形，这里负责把结果
//! 打成终端可读或 `--json`，并让 MCP 客户端按工具名调用同一套实现——一份
//! 实现、三个出口，不写第二份判定逻辑。

use openape_diag::{
    Diagnostic, Domain, ExecutionState, Fault, FaultCode, RecoveryState, RetryCondition, Severity,
    Target,
};
use openape_script::host::{HostConfig, IntentGate, StepOutcome};
use openape_script::{
    ABI_VERSION, BatchIn, Capability, Code, DtoIn, Limits, LoadOptions, RawFrameIn, ScriptError,
    ScriptHost, SignalIn, engine, vectors,
};

/// 供人工审批/MCP 接入层调用的本机 Lua 协作执行 API。
pub mod collaboration;

mod mcp;

const MAX_LOCAL_PROBE_SOURCE_CHARS: usize = 262_144;

/// 校验一份脚本：编译、初始化、跑一拍合成输入，返回诊断文案。
///
/// `Err` 里的 [`ScriptError`] 已经带全四个字段，调用方直接显示或转故障。
pub fn check(source: &str) -> Result<String, ScriptError> {
    let mut host = ScriptHost::new(
        engine::default_engine(),
        HostConfig::default(),
        IntentGate::new(vectors::allowed_intents()),
    );
    let meta = host.load(source, &LoadOptions::default())?;
    host.init("check-digest", 0, 4)?;
    let batch = synthetic_batch();
    host.submit(batch)?;
    let outcomes = host.service();
    match outcomes.first() {
        Some(StepOutcome::Committed {
            out, latency_us, ..
        }) => Ok(format!(
            "通过：编译 {} 字节制品，一拍耗时 {latency_us} 微秒，输出 {} 条、状态 {} 项、意图 {} 条",
            meta.artifact_bytes,
            out.outputs.len(),
            out.state.len(),
            out.intents.len()
        )),
        Some(StepOutcome::Rejected { error, .. }) => Err(error.clone()),
        Some(other) => Err(ScriptError::new(
            openape_script::Phase::Host,
            openape_script::Code::Busy,
            format!("校验拍未提交：{other:?}"),
        )),
        None => Err(ScriptError::new(
            openape_script::Phase::Host,
            openape_script::Code::Busy,
            "校验拍没有产出结果",
        )),
    }
}

/// 本机 dry-run 探测：能力、限额、引擎与一次沙箱校验。
///
/// CLI 从文件读取后调用本函数；MCP 只接收有界源码并调用同一实现，结果不带
/// 宿主路径、部署动作或设备访问。
pub fn probe(source: &str) -> String {
    let mut report = format!(
        "{{\"capabilities\":{},\"limits\":{},\"engine\":\"{}\"",
        capabilities(),
        limits_json(),
        engine::lua::VERSION
    );
    match check(source) {
        Ok(message) => report.push_str(&format!(",\"ok\":true,\"detail\":{}}}", escape(&message))),
        Err(error) => report.push_str(&format!(",\"ok\":false,\"error\":{}}}", error.to_json())),
    }
    report
}

/// 合成一拍：一帧、一条 DTO、两个逻辑信号。字段取值与向量同源。
fn synthetic_batch() -> BatchIn {
    BatchIn {
        batch_no: 1,
        generation: 0,
        epoch: 1,
        time_us: 1_000,
        seq: 1,
        frames: vec![RawFrameIn {
            id: 0x123,
            extended: false,
            data: vec![0x34, 0x12],
        }],
        dtos: vec![DtoIn {
            odt: 3,
            data: vec![0xE8, 0x03],
        }],
        signals: vec![
            SignalIn {
                key: "rpm".to_owned(),
                raw: 4660,
                physical: 2333.0,
            },
            SignalIn {
                key: "mode".to_owned(),
                raw: 2,
                physical: 2.0,
            },
        ],
    }
}

/// JSON 字符串转义（只在本模块内部拼样例用）。
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 能力探测（一行 JSON）。
pub fn capabilities() -> String {
    Capability::probe().to_json()
}

/// 字段映射与端序/缩放/复用样例：一段能直接抄走的脚本加说明。
pub fn samples() -> String {
    let script = vectors::VECTOR_SCRIPT.trim();
    format!(
        concat!(
            "{{\"abi\":{},\"engine\":{},\"samples\":[",
            "{{\"topic\":\"endian_scale\",\"how\":\"小端按字节低位起算，大端锯齿序从最高位往低位走；先取原始位，再符号扩展，最后乘比例加偏置\"}},",
            "{{\"topic\":\"mux\",\"how\":\"先解选择器（无条件），按**未缩放原值**比对 mux_value——选择器带 scale/offset 时也不是比物理值；选择器缺失或未命中时复用字段不出值，选择器本身照出\"}},",
            "{{\"topic\":\"dto\",\"how\":\"DTO 用绝对 ODT 号匹配，私有布局自己定起始位；一个批次可以带多个 ODT\"}},",
            "{{\"topic\":\"timeout\",\"how\":\"用 batch.time_us 做有限状态超时，状态放 state 表并声明 state_version\"}}",
            "],\"vector_script\":{},\"cases\":[{}]}}"
        ),
        ABI_VERSION,
        escape(&Capability::probe().engine),
        escape(script),
        vector_case_entries(),
    )
}

/// MCP（Model Context Protocol）服务端：标准输入输出，按行 JSON-RPC 2.0。
///
/// 暴露工具、本机离线资源与常用流程提示。Resources 和 Prompts 只返回
/// 编译进二进制的静态内容，不读取宿主路径或运行记录，也不触发工具、写权或设备操作。
pub fn mcp_server() -> i32 {
    mcp::serve()
}

fn tool_list() -> Vec<serde_json::Value> {
    let mut list = vec![
        serde_json::json!({
            "name": "script_capabilities",
            "description": "查询脚本运行能力：后端、版本、ABI、资源上限与被禁用的逃逸接口",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        }),
        serde_json::json!({
            "name": "script_check",
            "description": "快速校验一份转移脚本源码：编译 + 初始化 + 跑一拍合成输入，返回分阶段诊断（稳定码、源位置、期望/实测、下一步）",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": {"type": "string", "description": "完整的 Lua 脚本源码"},
                    "path": {"type": "string", "description": "或给出脚本文件路径"}
                }
            },
        }),
        serde_json::json!({
            "name": "script_samples",
            "description": "字段映射样例：端序/缩放、复用选择、私有 DTO、有限状态超时，附一份可运行的完整向量脚本",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        }),
        serde_json::json!({
            "name": "script_verify",
            "description": "把一份脚本放到共用适配向量上跑：端序/缩放、复用、私有 DTO、多 ODT、超时、畸形包。返回偏差的用例名与期望/实测",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": {"type": "string", "description": "完整的 Lua 脚本源码"},
                    "path": {"type": "string", "description": "或给出脚本文件路径"}
                }
            },
        }),
        serde_json::json!({
            "name": "script_probe",
            "description": "只读探测 Lua 脚本：复用能力、限额、引擎和离线沙箱校验；只接收有界源码，不接受路径、不部署、不访问设备",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": {"type": "string", "minLength": 1, "maxLength": 262144}
                },
                "required": ["source"],
                "additionalProperties": false
            },
        }),
        serde_json::json!({
            "name": "diagnostics_doctor",
            "description": "执行默认无硬件本机自检：只枚举本机适配器并给出固定跳过项，不打开通道、不读取描述文件、不连接 daemon 或 ECU",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        }),
        serde_json::json!({
            "name": "adapter_vector_cases",
            "description": "列出共用适配向量用例与手算期望，便于对照自己要写的脚本",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        }),
    ];
    list.extend(crate::assisted::tools());
    list
}

fn mcp_code(text: &str) -> &'static str {
    for code in [
        "MCP_READ_ARGUMENT",
        "MCP_READ_TIMEOUT",
        "MCP_READ_UNAVAILABLE",
        "MCP_READ_REJECTED",
        "MCP_READ_TOO_LARGE",
        "MCP_READ_FAILED",
        "MCP_ARGUMENT",
        "MCP_DENIED",
        "MCP_OFFLINE",
        "MCP_EXPIRED",
        "MCP_STOP",
        "MCP_CONFLICT",
        "MCP_NON_SCALAR",
        "MCP_UNKNOWN",
        "MCP_DISCONNECTED",
    ] {
        if text == code
            || text
                .strip_prefix(code)
                .is_some_and(|rest| rest.starts_with(':'))
        {
            return code;
        }
    }
    "MCP_UNKNOWN"
}

struct ToolFailure {
    text: String,
    mcp_code: &'static str,
    diagnostic: Box<Diagnostic>,
}

impl ToolFailure {
    fn from_assisted(failure: crate::assisted::Failure) -> Self {
        use crate::assisted::Failure;
        match failure {
            Failure::Text(text) => Self::from_text(text),
            Failure::Diagnostic(diagnostic) => {
                let mcp_code = match (diagnostic.execution(), diagnostic.recovery()) {
                    (ExecutionState::Rejected, RecoveryState::NotRequired) => "MCP_REJECTED",
                    (ExecutionState::Partial, RecoveryState::Failed) => "MCP_RECOVERY_FAILED",
                    _ => "MCP_UNKNOWN",
                };
                Self {
                    text: format!("{mcp_code}: {diagnostic}"),
                    mcp_code,
                    diagnostic,
                }
            }
        }
    }

    fn from_text(text: String) -> Self {
        let mcp_code = mcp_code(&text);
        let (fault_code, retry) = match mcp_code {
            "MCP_READ_ARGUMENT"
            | "MCP_READ_TIMEOUT"
            | "MCP_READ_UNAVAILABLE"
            | "MCP_READ_REJECTED"
            | "MCP_READ_TOO_LARGE"
            | "MCP_READ_FAILED" => (
                FaultCode::from_const(Domain::Session, 53),
                RetryCondition::manual("核对只读查询条件并重新取得人工批准"),
            ),
            "MCP_ARGUMENT" => (
                FaultCode::from_const(Domain::Internal, 1),
                RetryCondition::after_condition("修正 MCP 工具参数后重试"),
            ),
            "MCP_DENIED" => (
                FaultCode::from_const(Domain::Session, 48),
                RetryCondition::manual("需人工重新批准"),
            ),
            "MCP_OFFLINE" => (
                FaultCode::from_const(Domain::Session, 4),
                RetryCondition::after_condition("确认桌面协作可用后重试"),
            ),
            "MCP_EXPIRED" => (
                FaultCode::from_const(Domain::Session, 49),
                RetryCondition::manual("需人工重新确认"),
            ),
            "MCP_STOP" => (
                FaultCode::from_const(Domain::Session, 50),
                RetryCondition::manual("已取消或接管，需人工确认"),
            ),
            "MCP_CONFLICT" => (
                FaultCode::from_const(Domain::Session, 51),
                RetryCondition::after_condition("重新读取确认后重试"),
            ),
            "MCP_NON_SCALAR" => (
                FaultCode::from_const(Domain::Session, 52),
                RetryCondition::after_condition("改选单个标量后重试"),
            ),
            "MCP_DISCONNECTED" => (
                FaultCode::from_const(Domain::Session, 54),
                RetryCondition::after_verification("回执未送达，先核对设备与审计"),
            ),
            _ => (
                FaultCode::from_const(Domain::Session, 53),
                RetryCondition::never("结果未知或未识别，禁止重试"),
            ),
        };
        let (execution, recovery) = if matches!(mcp_code, "MCP_UNKNOWN" | "MCP_DISCONNECTED") {
            (ExecutionState::Unknown, RecoveryState::Unknown)
        } else {
            (ExecutionState::Rejected, RecoveryState::NotRequired)
        };
        let diagnostic = Diagnostic::new(fault_code, Severity::Error, text.clone())
            .with_execution(execution)
            .with_recovery(recovery)
            .with_retry(retry);
        Self {
            text,
            mcp_code,
            diagnostic: Box::new(diagnostic),
        }
    }

    fn with_target(mut self, target: Target) -> Self {
        self.diagnostic = Box::new((*self.diagnostic).clone().with_target(target));
        self
    }

    fn from_script(error: &ScriptError) -> Self {
        let diagnostic = script_diagnostic(error, &error.fault());
        Self {
            text: error.to_json(),
            mcp_code: error.code().as_str(),
            diagnostic: Box::new(diagnostic),
        }
    }

    fn response(self) -> serde_json::Value {
        let mut structured = match serde_json::to_value(&self.diagnostic) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        structured.insert("ok".to_owned(), serde_json::Value::Bool(false));
        structured.insert(
            "mcp_code".to_owned(),
            serde_json::Value::String(self.mcp_code.to_owned()),
        );
        structured.insert(
            "auto_retry_allowed".to_owned(),
            serde_json::Value::Bool(
                self.mcp_code != "MCP_UNKNOWN" && self.diagnostic.auto_retry_allowed(),
            ),
        );
        serde_json::json!({
            "content": [{"type": "text", "text": self.text}],
            "isError": true,
            "structuredContent": serde_json::Value::Object(structured),
        })
    }
}

fn call_tool(request: &serde_json::Value) -> Result<String, ToolFailure> {
    let name = request
        .pointer("/params/name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolFailure::from_text("MCP_ARGUMENT: 缺少工具名".to_owned()))?;
    let arguments = request
        .pointer("/params/arguments")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    match name {
        "marker_preview"
        | "workbench_group"
        | "experiment_publish"
        | "project_publish"
        | "project_binding_preview"
        | "project_descriptor_probe"
        | "replay_report"
        | "replay_analysis"
        | "session_channels_list"
        | "session_report"
        | "memory_read"
        | "calibration_audit_list"
        | "calibration_page_get"
        | "adapter_capabilities"
        | "configuration_read"
        | "adapter_config_effective"
        | "adapter_config_transactions"
        | "adapter_config_check"
        | "recording_live_continuous"
        | "recording_save_window"
        | "recording_multi_track"
        | "recording_playback_open"
        | "session_channel_probe"
        | "adapter_config_probe"
        | "adapter_config_export"
        | "session_connect"
        | "session_disconnect"
        | "project_load"
        | "configuration_replace"
        | "capture_set"
        | "daq_events_switch"
        | "project_a2l_export"
        | "project_dbc_import"
        | "project_cdf_import"
        | "adapter_config_apply"
        | "adapter_config_rollback"
        | "workbench_calibration_panels"
        | "workbench_portable_package"
        | "session_interactive_lease"
        | "session_write_lease"
        | "session_dual_channel"
        | "session_ecu_unlock"
        | "calibration_page_set"
        | "script_host_runtime"
        | "calibration_raw_write"
        | "calibration_dataset_restore"
        | "script_intent_write"
        | "session_health"
        | "recording_sample_stream"
        | "adapter_versioned_subscription"
        | "telemetry_stream_values"
        | "observation_stream_mixed"
        | "diagnostics_metrics"
        | "diagnostics_faults"
        | "project_catalog"
        | "daq_events_query"
        | "operation_history"
        | "session_status"
        | "calibration_batch_write"
        | "calibration_write"
        | "calibration_selection"
        | "calibration_read_values"
        | "calibration_prepare"
        | "calibration_stage_preview"
        | "calibration_page_diff"
        | "calibration_dataset_diff"
        | "workbench_pages"
        | "workbench_selection"
        | "workbench_timeline_cursors"
        | "workbench_layout_export" => crate::assisted::call(
            name,
            arguments,
            request
                .pointer("/params/_meta/progressToken")
                .filter(|v| v.is_number() || v.as_str().is_some_and(|s| s.len() <= 256))
                .cloned(),
        )
        .map_err(ToolFailure::from_assisted),
        "script_capabilities"
        | "script_samples"
        | "adapter_vector_cases"
        | "diagnostics_doctor" => {
            if !arguments
                .as_object()
                .is_some_and(|object| object.is_empty())
            {
                return Err(ToolFailure::from_text(format!(
                    "MCP_ARGUMENT: {name} 不接受参数"
                )));
            }
            Ok(match name {
                "script_capabilities" => capabilities(),
                "script_samples" => samples(),
                "adapter_vector_cases" => format!("{{\"cases\":[{}]}}", vector_case_entries()),
                _ => doctor_snapshot(),
            })
        }
        "script_probe" => {
            let source = probe_source_argument(&arguments)?;
            Ok(probe(&source))
        }
        "script_verify" => {
            let source = script_source(&arguments)?;
            match vectors::verify_script(&source) {
                Ok(report) if report.is_ok() => Ok(report.to_json()),
                Ok(report) => Err(ToolFailure {
                    text: report.to_json(),
                    mcp_code: "vector_mismatch",
                    diagnostic: Box::new(verify_diagnostic(&vector_fault(&report))),
                }),
                Err(error) => Err(ToolFailure::from_script(&error)),
            }
        }
        "script_check" => {
            let source = script_source(&arguments)?;
            match check(&source) {
                Ok(message) => Ok(message),
                Err(error) => Err(ToolFailure::from_script(&error)),
            }
        }
        other => Err(ToolFailure::from_text(format!(
            "MCP_ARGUMENT: 未知工具 {other}"
        ))),
    }
}

/// 只允许一种输入，避免忽略额外的路径或授权参数。
fn script_source(arguments: &serde_json::Value) -> Result<String, ToolFailure> {
    if !arguments
        .as_object()
        .is_some_and(|object| object.len() == 1)
    {
        return Err(ToolFailure::from_text(
            "MCP_ARGUMENT: 仅接受 source 或 path 之一".to_owned(),
        ));
    }
    if let Some(source) = arguments.get("source").and_then(|v| v.as_str()) {
        return Ok(source.to_owned());
    }
    let path = arguments
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolFailure::from_text("MCP_ARGUMENT: 缺少 source 或 path".to_owned()))?;
    std::fs::read_to_string(path).map_err(|e| {
        ToolFailure::from_text(format!("MCP_ARGUMENT: 无法读取脚本文件 {path}：{e}"))
            .with_target(Target::file(path))
    })
}

fn probe_source_argument(arguments: &serde_json::Value) -> Result<String, ToolFailure> {
    let Some(object) = arguments.as_object() else {
        return Err(ToolFailure::from_text(
            "MCP_ARGUMENT: script_probe 参数必须是对象".to_owned(),
        ));
    };
    if object.len() != 1 {
        return Err(ToolFailure::from_text(
            "MCP_ARGUMENT: script_probe 只接受 source".to_owned(),
        ));
    }
    let Some(source) = object.get("source").and_then(|value| value.as_str()) else {
        return Err(ToolFailure::from_text(
            "MCP_ARGUMENT: script_probe 缺少 source 字符串".to_owned(),
        ));
    };
    if source.is_empty()
        || source.len() > MAX_LOCAL_PROBE_SOURCE_CHARS
        || source.chars().count() > MAX_LOCAL_PROBE_SOURCE_CHARS
    {
        return Err(ToolFailure::from_text(
            "MCP_ARGUMENT: script_probe 源码为空或超过固定上限".to_owned(),
        ));
    }
    Ok(source.to_owned())
}

fn doctor_snapshot() -> String {
    let checks = crate::commands::doctor_local()
        .into_iter()
        .map(|check| {
            serde_json::json!({
                "name": check.name,
                "outcome": check.outcome,
                "detail": doctor_public_detail(check.name, check.outcome),
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "schema_version": 1,
        "kind": "diagnostics_doctor",
        "read_only": true,
        "checks": checks,
    })
    .to_string()
}

fn doctor_public_detail(name: &str, outcome: &str) -> &'static str {
    match (name, outcome) {
        ("channels", "pass") => "本机适配器枚举完成",
        ("channels", "skip") => "本机适配器不支持自动枚举",
        ("channels", "fail") => "本机适配器枚举失败",
        ("channel", "skip") => "未指定通道",
        ("xcp", "skip") => "默认不连接 ECU",
        ("source", "skip") => "未指定描述文件",
        ("daemon", "skip") => "未指定 daemon",
        _ => "未完成",
    }
}

/// 向量核对（一行 JSON）。
pub fn verify(source: &str) -> Result<String, ScriptError> {
    verify_report(source).map(|report| report.to_json())
}

/// 向量核对（结构化报告，CLI 拿去拼可操作的诊断）。
pub fn verify_report(source: &str) -> Result<vectors::VerifyReport, ScriptError> {
    vectors::verify_script(source)
}

/// 向量核对的故障：把偏差用例名与下一步说清楚。
///
/// 原来这里走的是通用用法故障，提示"用 `openape <命令> --help` 查看参数"——对
/// "某个用例的输出对不上"是误导：参数没写错，是脚本语义错了。所以单开一条，
/// 直接点名到用例，并把下一步指到 SKILL.md 的字段映射 / 复用 / 端序三节。
pub fn verify_fault(report: &vectors::VerifyReport) -> Fault {
    let fault = vector_fault(report);
    let diagnostic = verify_diagnostic(&fault);
    crate::lease::attach_diagnostic_fields(fault, &diagnostic)
}

fn verify_diagnostic(fault: &Fault) -> Diagnostic {
    Diagnostic::from_fault(fault)
        .with_execution(ExecutionState::Rejected)
        .with_recovery(RecoveryState::NotRequired)
        .with_retry(RetryCondition::never("修正脚本后重新核对"))
}

fn vector_fault(report: &vectors::VerifyReport) -> Fault {
    let names: Vec<&str> = report
        .divergences
        .iter()
        .map(|item| item.case.as_str())
        .collect();
    let details: Vec<String> = report
        .divergences
        .iter()
        .take(3)
        .map(|item| format!("{}：{}", item.case, item.detail))
        .collect();
    let topic = if names.iter().any(|name| name.contains("mux")) {
        "复用选择（SKILL.md「字段映射与复用」节）"
    } else if names
        .iter()
        .any(|name| name.contains("_be") || name.contains("big_"))
    {
        "端序（SKILL.md「字段映射与端序/缩放」节）"
    } else if names.iter().any(|name| name.contains("timeout")) {
        "有限状态超时（SKILL.md「状态与超时」节）"
    } else {
        "字段映射（SKILL.md「字段映射与端序/缩放」节）"
    };
    Fault::new(
        FaultCode::from_const(Domain::Session, 40),
        Severity::Error,
        format!(
            "向量核对未通过：{} / {} 个用例有偏差（{}）",
            report.divergences.len(),
            report.cases,
            details.join("；")
        ),
    )
    .with_context("cases", names.join(","))
    .with_context("topic", topic)
    .with_hint(format!(
        "先按用例名对上 {topic}：`openape script samples` 给出该布局的参考写法，\
         完整报告已打到标准输出；改完再跑 `openape script verify <脚本>`。\
         端序/复用这两处最容易写成「按物理值比选择器」或「未命中仍出值」。"
    ))
}

fn vector_case_entries() -> String {
    let cases: Vec<String> = vectors::cases()
        .iter()
        .map(|case| {
            let outputs: Vec<String> = case
                .expected_outputs
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect();
            serde_json::json!({
                "name": case.name,
                "time_us": case.time_us,
                "frames": case.frames.iter().map(|(id, data)| serde_json::json!({
                    "id": format!("{id:#x}"),
                    "data": data.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                })).collect::<Vec<_>>(),
                "dtos": case.dtos.iter().map(|(odt, data)| serde_json::json!({
                    "odt": odt,
                    "data": data.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                })).collect::<Vec<_>>(),
                "expected_outputs": outputs,
                "expect_error": case.expect_error,
            })
            .to_string()
        })
        .collect();
    cases.join(",")
}

fn script_diagnostic(error: &ScriptError, fault: &Fault) -> Diagnostic {
    let (execution, retry) = match error.code() {
        Code::Timeout
        | Code::WorkerCrash
        | Code::WorkerUnavailable
        | Code::DeadlineMissed
        | Code::Busy
        | Code::CacheCorrupt
        | Code::NotCompiled => (
            ExecutionState::Failed,
            RetryCondition::after_condition("确认脚本宿主与制品可用后重试"),
        ),
        _ => (
            ExecutionState::Rejected,
            RetryCondition::never("修正脚本后重新校验"),
        ),
    };
    Diagnostic::from_fault(fault)
        .with_execution(execution)
        .with_recovery(RecoveryState::NotRequired)
        .with_retry(retry)
}

/// 把脚本诊断转成 diag 故障（CLI 退出码按故障域分段）。
pub fn to_fault(error: &ScriptError) -> Fault {
    let fault = error.fault();
    let diagnostic = script_diagnostic(error, &fault);
    crate::lease::attach_diagnostic_fields(fault, &diagnostic)
}

/// 供诊断打印的域与稳定码组合（测试与文档引用同一处）。
pub fn domain() -> Domain {
    Domain::Session
}

/// 兜底故障：读不了脚本文件。
pub fn unreadable(path: &str, message: &str) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Session, 40),
        Severity::Error,
        format!("读不了脚本 {path}：{message}"),
    )
    .with_context("path", path.to_owned())
    .with_hint("检查路径与权限；脚本必须是 UTF-8 文本")
}

/// 供 `script probe` 展示的资源上限。
pub fn limits_json() -> String {
    let limits = Limits::default();
    serde_json::json!({
        "step_instructions": limits.step_instructions,
        "load_instructions": limits.load_instructions,
        "memory_bytes": limits.memory_bytes,
        "state_bytes": limits.state_bytes,
        "batch_frames": openape_script::abi::limits::BATCH_FRAMES,
        "batch_dtos": openape_script::abi::limits::BATCH_DTOS,
        "batch_signals": openape_script::abi::limits::BATCH_SIGNALS,
        "intents": openape_script::abi::limits::INTENTS,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assisted_failures_keep_typed_diagnostics_and_legacy_text() {
        let code = FaultCode::from_const(Domain::Session, 53);
        let target = Target::session("main").with_field("value");
        let diagnostics = [
            Diagnostic::out_of_range(
                code,
                Severity::Error,
                "越界",
                target.clone(),
                "0..1".into(),
                "2".into(),
            ),
            Diagnostic::lease_expired(code, Severity::Error, "写权到期", target.clone(), "expired"),
            Diagnostic::timeout(
                code,
                Severity::Error,
                "超时",
                Some(target.clone()),
                "未收到回执",
            ),
            Diagnostic::rollback_failed(code, Severity::Error, "恢复失败", Some(target), ["x"], []),
        ];
        for diagnostic in diagnostics {
            let json = serde_json::to_value(&diagnostic).unwrap();
            let failure = ToolFailure::from_assisted(serde_json::from_value(json.clone()).unwrap());
            let response = failure.response();
            let fields = &response["structuredContent"];
            assert_eq!(fields["auto_retry_allowed"], false);
            for (key, value) in json.as_object().unwrap() {
                assert_eq!(&fields[key], value);
            }
            assert!(
                response["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains(diagnostic.message())
            );
        }
        for code in ["MCP_DENIED", "MCP_READ_TIMEOUT", "MCP_READ_REJECTED"] {
            let failure = ToolFailure::from_assisted(
                serde_json::from_value(serde_json::json!(code)).unwrap(),
            );
            assert_eq!(failure.mcp_code, code);
        }
    }

    fn error_fields(failure: ToolFailure) -> serde_json::Value {
        let response = failure.response();
        assert_eq!(response["isError"], true);
        response["structuredContent"].clone()
    }

    #[test]
    fn mcp_prefixes_and_unknown_use_conservative_retry() {
        let argument = error_fields(ToolFailure::from_text("MCP_ARGUMENT: bad".into()));
        assert_eq!(argument["mcp_code"], "MCP_ARGUMENT");
        assert_eq!(argument["code"], 9001);
        assert_eq!(argument["execution"], "rejected");
        assert_eq!(argument["retry"]["kind"], "after_condition");
        assert_eq!(argument["auto_retry_allowed"], false);

        let invalid = error_fields(ToolFailure::from_text("MCP_DENIED_EXTRA: bad".into()));
        assert_eq!(invalid["mcp_code"], "MCP_UNKNOWN");
        let unknown = error_fields(ToolFailure::from_text("plain error".into()));
        assert_eq!(unknown["mcp_code"], "MCP_UNKNOWN");
        assert_eq!(unknown["code"], 4053);
        assert_eq!(unknown["execution"], "unknown");
        assert_eq!(unknown["recovery"], "unknown");
        assert_eq!(unknown["retry"]["kind"], "never");
        assert_eq!(unknown["auto_retry_allowed"], false);

        let disconnected = error_fields(ToolFailure::from_text("MCP_DISCONNECTED: gone".into()));
        assert_eq!(disconnected["mcp_code"], "MCP_DISCONNECTED");
        assert_eq!(disconnected["code"], 4054);
        assert_eq!(disconnected["execution"], "unknown");
        assert_eq!(disconnected["retry"]["kind"], "after_verification");
        assert_eq!(disconnected["auto_retry_allowed"], false);
    }

    #[test]
    fn script_errors_use_code_enum_and_keep_legacy_text() {
        let syntax = ScriptError::new(
            openape_script::Phase::Compile,
            openape_script::Code::SyntaxError,
            "bad script",
        );
        let failure = ToolFailure::from_script(&syntax);
        let legacy = failure.text.clone();
        let response = failure.response();
        assert_eq!(response["content"][0]["text"], legacy);
        let structured = &response["structuredContent"];
        assert_eq!(structured["mcp_code"], "syntax_error");
        assert_eq!(structured["code"], 4040);
        assert_eq!(structured["execution"], "rejected");
        assert_eq!(structured["retry"]["kind"], "never");
        assert_eq!(structured["auto_retry_allowed"], false);
        assert_eq!(structured["details"]["phase"], "compile");
        assert_eq!(structured["details"]["script_code"], "syntax_error");

        let timeout = ScriptError::new(
            openape_script::Phase::Host,
            openape_script::Code::Timeout,
            "slow",
        );
        let structured = error_fields(ToolFailure::from_script(&timeout));
        assert_eq!(structured["mcp_code"], "timeout");
        assert_eq!(structured["code"], 4043);
        assert_eq!(structured["execution"], "failed");
        assert_eq!(structured["retry"]["kind"], "after_condition");
        assert_eq!(structured["auto_retry_allowed"], false);
    }

    #[test]
    fn unreadable_script_keeps_file_target() {
        let fault = unreadable("/tmp/demo.lua", "权限不足");
        let diagnostic = Diagnostic::from_fault(&fault);
        let target = diagnostic.target().expect("path 应提升为文件对象");
        assert_eq!(target.kind(), openape_diag::ObjectKind::File);
        assert_eq!(target.id(), "/tmp/demo.lua");
    }

    #[test]
    fn mcp_script_file_error_keeps_file_target() {
        let response = error_fields(
            ToolFailure::from_text("MCP_ARGUMENT: 无法读取脚本文件 demo.lua".into())
                .with_target(Target::file("demo.lua")),
        );
        assert_eq!(response["mcp_code"], "MCP_ARGUMENT");
        assert_eq!(response["target"]["kind"], "file");
        assert_eq!(response["target"]["id"], "demo.lua");
    }

    #[test]
    fn script_probe_keeps_check_diagnostics_without_host_paths() {
        let ok: serde_json::Value =
            serde_json::from_str(&probe(vectors::VECTOR_SCRIPT)).expect("probe JSON");
        assert_eq!(ok["ok"], true);
        assert!(ok["capabilities"].is_object());
        assert!(ok["limits"].is_object());
        assert!(ok["engine"].as_str().is_some_and(|value| !value.is_empty()));
        assert!(ok["detail"].is_string());

        let bad: serde_json::Value =
            serde_json::from_str(&probe("local x = ")).expect("probe error JSON");
        assert_eq!(bad["ok"], false);
        assert_eq!(bad["error"]["phase"], "compile");
        assert!(bad["error"]["code"].is_string());
        assert!(!bad.to_string().contains("/tmp/"));
    }

    #[test]
    fn local_probe_arguments_reject_paths_without_echo() {
        let error = probe_source_argument(&serde_json::json!({
            "path": "/tmp/private-script.lua"
        }))
        .expect_err("path 必须拒绝");
        assert!(error.text.starts_with("MCP_ARGUMENT"));
        assert!(!error.text.contains("private-script"));
        assert!(!error.text.contains("/tmp"));

        let doctor: serde_json::Value =
            serde_json::from_str(&doctor_snapshot()).expect("doctor JSON");
        assert_eq!(doctor["schema_version"], 1);
        assert_eq!(doctor["kind"], "diagnostics_doctor");
        assert_eq!(doctor["read_only"], true);
        let checks = doctor["checks"].as_array().expect("checks");
        assert_eq!(checks.len(), 5);
        for check in checks {
            let name = check["name"].as_str().expect("name");
            let outcome = check["outcome"].as_str().expect("outcome");
            let detail = check["detail"].as_str().expect("detail");
            assert_eq!(doctor_public_detail(name, outcome), detail);
            assert!(!detail.contains('/'));
            assert!(!detail.contains("://"));
        }
    }
}
