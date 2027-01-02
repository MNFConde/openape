//! 边界故障映射与公开诊断。
use super::*;
pub(super) const SESSION_RANGE_CODE: FaultCode =
    FaultCode::from_const(Domain::Session, openape_session::seq::RANGE);
pub(super) const SESSION_RESTORE_CODE: FaultCode =
    FaultCode::from_const(Domain::Session, openape_session::seq::RESTORE);
pub(super) const SESSION_WRITE_PREFLIGHT_CODE: FaultCode =
    FaultCode::from_const(Domain::Session, openape_session::seq::WRITE_PREFLIGHT);
pub(super) const XCP_TIMEOUT_CODE: FaultCode =
    FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::TIMEOUT);
const PUBLIC_FAULT_CONTEXT_KEYS: &[&str] = &[
    "symbol", "field", "channel", "location", "expected", "actual", "physical", "command",
];

pub(super) fn write_preflight_rejected(mut status: Status) -> Status {
    let diagnostic = Diagnostic::new(
        SESSION_WRITE_PREFLIGHT_CODE,
        Severity::Error,
        status.message().to_owned(),
    )
    .with_target(Target::session("write_batch"))
    .with_execution(ExecutionState::Rejected)
    .with_recovery(RecoveryState::NotRequired)
    .with_suggestion("修正批次请求后重新提交；本次未写入设备")
    .with_retry(RetryCondition::after_condition("修正批次请求后重新提交"));
    attach_diagnostic_metadata(&mut status, &diagnostic, true);
    status
}

/// 把域故障翻成 gRPC 状态。消息带上原始提示，客户端不必再查表。
pub(crate) fn to_status(fault: Fault) -> Status {
    let fault = public_fault(&fault);
    let diagnostic = wire_diagnostic(&fault);
    // Fault 的 Display 已包含提示。限制 UTF-8 字节数，给 gRPC 百分号编码留余量。
    let mut message = fault.to_string();
    if message.len() > 1024 {
        message.truncate(message.floor_char_boundary(1024));
        message.push('…');
    }
    let mut status = Status::failed_precondition(message);
    attach_diagnostic_metadata(&mut status, &diagnostic, true);
    status
}

fn public_context_key(key: &str) -> Option<&'static str> {
    match key {
        "symbol" => Some("symbol"),
        "field" => Some("field"),
        "channel" => Some("channel"),
        "location" => Some("location"),
        "expected" => Some("expected"),
        "actual" => Some("actual"),
        "physical" => Some("physical"),
        "command" => Some("command"),
        _ => None,
    }
}

pub(super) fn contains_private_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    contains_unix_path(text)
        || [
            "token=",
            "password=",
            "secret=",
            "bearer ",
            "://",
            ":\\",
            "\\\\",
            "/home/",
            "/root/",
            "/tmp/",
            "/mnt/",
            "/users/",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn contains_unix_path(text: &str) -> bool {
    let chars = text.chars().collect::<Vec<_>>();
    chars.iter().enumerate().any(|(index, character)| {
        if *character != '/' {
            return false;
        }
        let boundary = index == 0
            || chars[index - 1].is_whitespace()
            || matches!(
                chars[index - 1],
                ':' | '=' | '(' | '[' | '{' | '"' | '\'' | '<' | '>' | '：' | '（' | '，'
            );
        boundary
            && chars
                .get(index + 1)
                .is_some_and(|value| value.is_alphanumeric() || matches!(*value, '.' | '~'))
    })
}

/// 只重建可公开的旧故障链。非白名单上下文不进入完整载荷，也不参与对象提升。
pub(super) fn public_fault(fault: &Fault) -> Fault {
    let chain = fault.chain().collect::<Vec<_>>();
    let private: Vec<_> = chain
        .iter()
        .flat_map(|node| node.context_entries())
        .filter_map(|(key, value)| {
            (public_context_key(key).is_none() && !value.is_empty()).then_some(value)
        })
        .collect();
    let sensitive = |text: &str| {
        private.iter().any(|value| text.contains(value)) || contains_private_text(text)
    };
    let mut rebuilt = None;
    for (index, node) in chain.iter().enumerate().rev() {
        let private_context = node
            .context_entries()
            .any(|(key, _)| public_context_key(key).is_none());
        let message = if index == 0 && sensitive(node.message()) {
            "故障含非公开信息，详情已省略"
        } else if index > 0 && (private_context || sensitive(node.message())) {
            "底层原因包含非公开上下文，详情已省略"
        } else {
            node.message()
        };
        let mut safe = Fault::new(node.code(), node.severity(), message);
        for (key, value) in node.context_entries() {
            if let Some(key) = public_context_key(key)
                && !sensitive(value)
            {
                safe = safe.with_context(key, value);
            }
        }
        if let Some(hint) = node.hint().filter(|value| !sensitive(value)) {
            safe = safe.with_hint(hint);
        }
        if let Some(cause) = rebuilt {
            safe = safe.with_cause(cause);
        }
        rebuilt = Some(safe);
    }
    rebuilt.unwrap_or_else(|| Fault::new(fault.code(), fault.severity(), fault.message()))
}

pub(super) fn wire_diagnostic(fault: &Fault) -> Diagnostic {
    let diagnostic = Diagnostic::from_fault(fault).wire_view(PUBLIC_FAULT_CONTEXT_KEYS);
    with_shared_fault_semantics(fault, diagnostic)
}

fn with_shared_fault_semantics(fault: &Fault, diagnostic: Diagnostic) -> Diagnostic {
    if fault.code() == SESSION_RANGE_CODE {
        let actual = diagnostic
            .actual()
            .cloned()
            .or_else(|| diagnostic.detail("physical").map(DiagnosticValue::text));
        if let (Some(target), Some(actual)) = (diagnostic.target().cloned(), actual) {
            let expected = diagnostic
                .expected()
                .cloned()
                .unwrap_or_else(|| DiagnosticValue::text("对象定义的有效范围"));
            let preset = Diagnostic::out_of_range(
                fault.code(),
                fault.severity(),
                fault.message(),
                target,
                expected,
                actual,
            );
            return preserve_preset_context(preset, &diagnostic);
        }
        return diagnostic
            .with_execution(ExecutionState::Rejected)
            .with_recovery(RecoveryState::NotRequired)
            .with_suggestion("按对象定义的有效范围修正值后重新提交")
            .with_retry(RetryCondition::after_condition(
                "将值调整到允许范围后重新提交",
            ));
    }

    if fault.code() == XCP_TIMEOUT_CODE {
        let target = diagnostic.target().cloned().or_else(|| {
            diagnostic
                .detail("command")
                .map(|command| Target::session("xcp").with_field(command))
        });
        let actual = diagnostic
            .actual()
            .cloned()
            .unwrap_or_else(|| DiagnosticValue::text("等待响应超时，未收到确定回执"));
        let preset = Diagnostic::timeout(
            fault.code(),
            fault.severity(),
            fault.message(),
            target,
            actual,
        );
        return preserve_preset_context(preset, &diagnostic);
    }

    diagnostic
}

fn preserve_preset_context(mut preset: Diagnostic, source: &Diagnostic) -> Diagnostic {
    for suggestion in source.suggestions() {
        preset = preset.with_suggestion(suggestion.clone());
    }
    for cause in source.causes() {
        preset = preset.with_cause(cause.clone());
    }
    for (key, value) in source.details() {
        preset = preset.with_detail(DetailLevel::Summary, key.clone(), || value.clone());
    }
    preset
}

pub(crate) fn attach_diagnostic_metadata(
    status: &mut Status,
    diagnostic: &Diagnostic,
    public_context: bool,
) {
    let encoded = if public_context {
        encode_diagnostic(diagnostic)
    } else {
        encode_diagnostic_with_limit(diagnostic, 0)
    };
    insert_encoded_diagnostic(status.metadata_mut(), &encoded);
}

pub(super) fn insert_encoded_diagnostic(
    metadata: &mut tonic::metadata::MetadataMap,
    encoded: &EncodedDiagnostic,
) {
    for (key, value) in encoded.headers() {
        if let Ok(value) = tonic::metadata::MetadataValue::try_from(value.to_owned()) {
            metadata.insert(key, value);
        }
    }
    if let Some(payload) = encoded.payload() {
        metadata.insert_bin(
            openape_diag::DIAGNOSTIC_PAYLOAD_HEADER,
            tonic::metadata::MetadataValue::from_bytes(payload),
        );
    }
}

/// 把 `openape_diag::Fault` 映射成契约里的形状。
///
/// 映射而不是另造：界面上的故障要能和日志里的同一条对上，字段偏离一点
/// 就查不下去了。
pub fn fault_event(fault: &openape_diag::Fault) -> proto::FaultEvent {
    proto::FaultEvent {
        code: fault.code().to_string(),
        severity: format!("{:?}", fault.severity()),
        message: fault.message().to_owned(),
        hint: fault.hint().unwrap_or_default().to_owned(),
        occurred_at_us: now_us(),
    }
}

pub(super) fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_micros() as u64)
        .unwrap_or(0)
}
