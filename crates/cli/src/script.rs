//! 脚本工具的对外入口（M9-03.15）：能力探测、快速校验、样例与 MCP 服务。
//!
//! 这一层只做"给人（或用户的 AI）看"的翻译：诊断的四个字段（阶段、稳定码、
//! 源位置、期望/实测/下一步）已经在 `openape-script` 里成形，这里负责把结果
//! 打成终端可读或 `--json`，并让 MCP 客户端按工具名调用同一套实现——一份
//! 实现、三个出口，不写第二份判定逻辑。

use std::io::{BufRead, Write};

use openape_diag::{Domain, Fault, FaultCode, Severity};
use openape_script::host::{HostConfig, IntentGate, StepOutcome};
use openape_script::{
    ABI_VERSION, BatchIn, Capability, DtoIn, Limits, LoadOptions, RawFrameIn, ScriptError,
    ScriptHost, SignalIn, engine, vectors,
};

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
            "],\"vector_script\":{}}}"
        ),
        ABI_VERSION,
        escape(&Capability::probe().engine),
        escape(script),
    )
}

/// MCP（Model Context Protocol）服务端：标准输入输出，按行 JSON-RPC 2.0。
///
/// 只实现工具发现与调用两件事：`initialize`、`tools/list`、`tools/call`、
/// `ping`。工具与 CLI 走同一套实现——AI 侧拿到的是同一份诊断，不另造话术。
pub fn mcp_server() -> i32 {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { return 1 };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(request) = serde_json::from_str::<serde_json::Value>(line) else {
            let _ = writeln!(
                stdout,
                "{}",
                serde_json::json!({"jsonrpc": "2.0", "id": null,
                    "error": {"code": -32700, "message": "解析 JSON 失败"}})
            );
            continue;
        };
        let id = request.get("id").cloned();
        let method = request.get("method").and_then(|m| m.as_str()).unwrap_or("");
        // 通知（没有 id）不需要响应。
        if id.is_none()
            || id
                .as_ref()
                .is_some_and(|id| !id.is_string() && !id.is_number())
        {
            continue;
        }
        let response = match method {
            "initialize" => serde_json::json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "openape", "version": env!("CARGO_PKG_VERSION")},
            }),
            "ping" => serde_json::json!({}),
            "tools/list" => serde_json::json!({"tools": tool_list()}),
            "tools/call" => match call_tool(&request) {
                Ok(text) => serde_json::json!({
                    "content": [{"type": "text", "text": text}],
                    "isError": false,
                }),
                Err(text) => serde_json::json!({
                    "content": [{"type": "text", "text": text}],
                    "isError": true,
                }),
            },
            other => {
                let _ = writeln!(
                    stdout,
                    "{}",
                    serde_json::json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": -32601, "message": format!("未知方法 {other}")}})
                );
                continue;
            }
        };
        let envelope = serde_json::json!({"jsonrpc": "2.0", "id": id, "result": response});
        if writeln!(stdout, "{envelope}").is_err() || stdout.flush().is_err() {
            return 0;
        }
    }
    0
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
            "name": "adapter_vector_cases",
            "description": "列出共用适配向量用例与手算期望，便于对照自己要写的脚本",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        }),
    ];
    list.extend(crate::assisted::tools());
    list
}

fn call_tool(request: &serde_json::Value) -> Result<String, String> {
    let name = request
        .pointer("/params/name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "缺少工具名".to_owned())?;
    let arguments = request
        .pointer("/params/arguments")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    match name {
        "workbench_group"
        | "project_publish"
        | "replay_report"
        | "session_status"
        | "calibration_write"
        | "calibration_selection" => crate::assisted::call(name, arguments),
        "script_capabilities" => Ok(capabilities()),
        "script_samples" => Ok(samples()),
        "adapter_vector_cases" => Ok(vector_cases_json()),
        "script_verify" => {
            let source = script_source(&arguments)?;
            match vectors::verify_script(&source) {
                Ok(report) => Ok(report.to_json()),
                Err(error) => Err(error.to_json()),
            }
        }
        "script_check" => {
            let source = script_source(&arguments)?;
            match check(&source) {
                Ok(message) => Ok(message),
                Err(error) => Err(error.to_json()),
            }
        }
        other => Err(format!("未知工具 {other}")),
    }
}

/// 从工具参数里取脚本源码：给 source 用 source，否则读 path。
fn script_source(arguments: &serde_json::Value) -> Result<String, String> {
    if let Some(source) = arguments.get("source").and_then(|v| v.as_str()) {
        return Ok(source.to_owned());
    }
    let path = arguments
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "缺少 source 或 path".to_owned())?;
    std::fs::read_to_string(path).map_err(|e| format!("读不了 {path}：{e}"))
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

fn vector_cases_json() -> String {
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
    format!("{{\"cases\":[{}]}}", cases.join(","))
}

/// 把脚本诊断转成 diag 故障（CLI 退出码按故障域分段）。
pub fn to_fault(error: &ScriptError) -> Fault {
    error.fault()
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
