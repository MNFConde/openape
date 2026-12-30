//! 跨入口诊断解码，不依赖传输框架。
use crate::{
    DetailLevel, Diagnostic, ExecutionState, FaultCode, RecoveryState, RetryCondition, Severity,
};
const DIAGNOSTIC_CODE_HEADER: &str = "x-openape-code";
const DIAGNOSTIC_SEVERITY_HEADER: &str = "x-openape-severity";
const DIAGNOSTIC_EXECUTION_HEADER: &str = "x-openape-execution";
const DIAGNOSTIC_RECOVERY_HEADER: &str = "x-openape-recovery";
const DIAGNOSTIC_RETRY_HEADER: &str = "x-openape-retry";
const DIAGNOSTIC_DETAIL_LEVEL_HEADER: &str = "x-openape-detail-level";
const MAX_DIAGNOSTIC_METADATA_BYTES: usize = 64 * 1024;

/// 解析完整诊断并核对摘要。缺失、损坏或相互矛盾时只使用可独立解释的摘要。
pub fn decode_diagnostic<'a>(
    message: &str,
    payload: Option<&[u8]>,
    header: impl Fn(&'static str) -> Option<&'a str>,
) -> Option<Diagnostic> {
    let headers = diagnostic_headers(header);
    if let Some(bytes) = payload.filter(|bytes| bytes.len() <= MAX_DIAGNOSTIC_METADATA_BYTES)
        && let Ok(diagnostic) = serde_json::from_slice(bytes)
        && headers.matches(&diagnostic)
    {
        return Some(diagnostic);
    }

    let code = headers.code?;
    let severity = headers.severity?;
    let mut diagnostic = Diagnostic::new(
        code,
        severity,
        message
            .strip_prefix(&format!("[{code}] "))
            .unwrap_or(message),
    );
    if let Some(execution) = headers.execution {
        diagnostic = diagnostic.with_execution(execution);
    }
    if let Some(recovery) = headers.recovery {
        diagnostic = diagnostic.with_recovery(recovery);
    }
    if let Some(retry) = headers.retry {
        diagnostic = diagnostic.with_retry(retry);
    }
    if let Some(detail_level) = headers.detail_level {
        diagnostic = diagnostic.with_detail_level(detail_level);
    }
    Some(diagnostic)
}

#[derive(Default)]
struct DiagnosticHeaders {
    code: Option<FaultCode>,
    severity: Option<Severity>,
    execution: Option<ExecutionState>,
    recovery: Option<RecoveryState>,
    retry: Option<RetryCondition>,
    detail_level: Option<DetailLevel>,
}

impl DiagnosticHeaders {
    fn matches(&self, diagnostic: &Diagnostic) -> bool {
        self.code.is_none_or(|value| value == diagnostic.code())
            && self
                .severity
                .is_none_or(|value| value == diagnostic.severity())
            && self
                .execution
                .is_none_or(|value| value == diagnostic.execution())
            && self
                .recovery
                .is_none_or(|value| value == diagnostic.recovery())
            && self
                .retry
                .as_ref()
                .is_none_or(|value| value.kind() == diagnostic.retry().kind())
            && self
                .detail_level
                .is_none_or(|value| value == diagnostic.detail_level())
    }
}

fn diagnostic_headers<'a>(header: impl Fn(&'static str) -> Option<&'a str>) -> DiagnosticHeaders {
    DiagnosticHeaders {
        code: header(DIAGNOSTIC_CODE_HEADER).and_then(|text| {
            text.trim()
                .parse::<u32>()
                .ok()
                .and_then(FaultCode::from_raw)
        }),
        severity: header(DIAGNOSTIC_SEVERITY_HEADER).and_then(parse_severity),
        execution: header(DIAGNOSTIC_EXECUTION_HEADER).and_then(parse_execution),
        recovery: header(DIAGNOSTIC_RECOVERY_HEADER).and_then(parse_recovery),
        retry: header(DIAGNOSTIC_RETRY_HEADER).and_then(parse_retry),
        detail_level: header(DIAGNOSTIC_DETAIL_LEVEL_HEADER).and_then(parse_detail_level),
    }
}

fn parse_severity(text: &str) -> Option<Severity> {
    match text.trim() {
        "info" => Some(Severity::Info),
        "warning" => Some(Severity::Warning),
        "error" => Some(Severity::Error),
        "fatal" => Some(Severity::Fatal),
        _ => None,
    }
}

fn parse_execution(text: &str) -> Option<ExecutionState> {
    let text = text.trim();
    [
        ExecutionState::Rejected,
        ExecutionState::Failed,
        ExecutionState::Partial,
        ExecutionState::Succeeded,
        ExecutionState::Unknown,
    ]
    .into_iter()
    .find(|state| state.as_str() == text)
}

fn parse_recovery(text: &str) -> Option<RecoveryState> {
    let text = text.trim();
    [
        RecoveryState::NotRequired,
        RecoveryState::Pending,
        RecoveryState::InProgress,
        RecoveryState::Completed,
        RecoveryState::Partial,
        RecoveryState::Failed,
        RecoveryState::Unknown,
    ]
    .into_iter()
    .find(|state| state.as_str() == text)
}

fn parse_retry(text: &str) -> Option<RetryCondition> {
    match text.trim() {
        "immediate" => Some(RetryCondition::immediate()),
        "after_condition" => Some(RetryCondition::after_condition(
            "满足服务端返回的前置条件后重试",
        )),
        "after_verification" => Some(RetryCondition::after_verification(
            "先核对实际状态，禁止自动重试",
        )),
        "manual" => Some(RetryCondition::manual("需人工确认或接管后重试")),
        "never" => Some(RetryCondition::never("服务端禁止自动重试")),
        _ => None,
    }
}

fn parse_detail_level(text: &str) -> Option<DetailLevel> {
    match text.trim() {
        "summary" => Some(DetailLevel::Summary),
        "full" => Some(DetailLevel::Full),
        _ => None,
    }
}
