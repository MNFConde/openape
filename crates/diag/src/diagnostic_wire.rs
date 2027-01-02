//! 跨入口诊断传输，不依赖具体 RPC 框架。
//!
//! 发送端用 [`encode_diagnostic`] 从同一份 [`Diagnostic`] 生成摘要头和可选 JSON
//! 载荷，再逐项写入实际传输层。接收端用 [`decode_diagnostic`] 校验完整载荷与
//! 摘要。完整载荷缺失、损坏或与摘要矛盾时，只重建摘要能够独立证明的字段。

use crate::{
    DetailLevel, Diagnostic, ExecutionState, FaultCode, RecoveryState, RetryCondition, Severity,
};

/// 稳定错误码摘要头。
pub const DIAGNOSTIC_CODE_HEADER: &str = "x-openape-code";
/// 严重度摘要头。
pub const DIAGNOSTIC_SEVERITY_HEADER: &str = "x-openape-severity";
/// 执行状态摘要头。
pub const DIAGNOSTIC_EXECUTION_HEADER: &str = "x-openape-execution";
/// 恢复状态摘要头。
pub const DIAGNOSTIC_RECOVERY_HEADER: &str = "x-openape-recovery";
/// 重试条件类别摘要头。
pub const DIAGNOSTIC_RETRY_HEADER: &str = "x-openape-retry";
/// 详情档位摘要头。
pub const DIAGNOSTIC_DETAIL_LEVEL_HEADER: &str = "x-openape-detail-level";
/// 完整结构化诊断载荷头，值为 UTF-8 JSON 字节。
pub const DIAGNOSTIC_PAYLOAD_HEADER: &str = "x-openape-diagnostic-bin";

/// 默认允许写入完整诊断载荷的最大字节数。
///
/// 超过该值仍可发送摘要头，高频路径不因大段详情扩大 RPC 元数据。
pub const MAX_DIAGNOSTIC_WIRE_BYTES: usize = 2_048;
/// 解码端接受完整诊断载荷的硬上限。
pub const MAX_DIAGNOSTIC_METADATA_BYTES: usize = 64 * 1024;

/// 来自同一份 [`Diagnostic`] 的摘要头和可选完整载荷。
///
/// 该类型只描述传输形态，错误语义仍由 [`Diagnostic`] 唯一承载。发送端应把
/// [`Self::headers`] 全部写入元数据，并在 [`Self::payload`] 存在时写入
/// [`DIAGNOSTIC_PAYLOAD_HEADER`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedDiagnostic {
    code: String,
    severity: &'static str,
    execution: &'static str,
    recovery: &'static str,
    retry: &'static str,
    detail_level: &'static str,
    payload: Option<Vec<u8>>,
}

impl EncodedDiagnostic {
    /// 按固定顺序返回全部摘要头。
    pub fn headers(&self) -> [(&'static str, &str); 6] {
        [
            (DIAGNOSTIC_CODE_HEADER, self.code.as_str()),
            (DIAGNOSTIC_SEVERITY_HEADER, self.severity),
            (DIAGNOSTIC_EXECUTION_HEADER, self.execution),
            (DIAGNOSTIC_RECOVERY_HEADER, self.recovery),
            (DIAGNOSTIC_RETRY_HEADER, self.retry),
            (DIAGNOSTIC_DETAIL_LEVEL_HEADER, self.detail_level),
        ]
    }

    /// 完整结构化诊断的 JSON 字节。受限额或无可用载荷时为空。
    pub fn payload(&self) -> Option<&[u8]> {
        self.payload.as_deref()
    }
}

/// 按默认载荷上限编码一份诊断。
///
/// 调用方若从旧 [`crate::Fault`] 映射诊断，应先通过
/// [`Diagnostic::wire_view`] 按公开详情键完成投影，再把投影结果交给本函数。
/// 稳定字段来自同一份值，摘要与完整载荷不会各自生成。
pub fn encode_diagnostic(diagnostic: &Diagnostic) -> EncodedDiagnostic {
    encode_diagnostic_with_limit(diagnostic, MAX_DIAGNOSTIC_WIRE_BYTES)
}

/// 按指定载荷上限编码一份诊断。
///
/// 上限会被收敛到 [`MAX_DIAGNOSTIC_METADATA_BYTES`]，确保本函数产出的载荷一定
/// 在解码硬上限内。JSON 序列化失败或超过上限时只发送摘要头。
pub fn encode_diagnostic_with_limit(
    diagnostic: &Diagnostic,
    max_payload_bytes: usize,
) -> EncodedDiagnostic {
    let limit = max_payload_bytes.min(MAX_DIAGNOSTIC_METADATA_BYTES);
    let payload = serde_json::to_vec(diagnostic)
        .ok()
        .filter(|payload| payload.len() <= limit);
    EncodedDiagnostic {
        code: diagnostic.code().to_string(),
        severity: diagnostic.severity().as_str(),
        execution: diagnostic.execution().as_str(),
        recovery: diagnostic.recovery().as_str(),
        retry: diagnostic.retry().kind(),
        detail_level: diagnostic.detail_level().as_str(),
        payload,
    }
}

/// 解析完整诊断并核对摘要。缺失、损坏或相互矛盾时只使用可独立解释的摘要。
///
/// 摘要字段不存在时允许使用完整载荷。字段一旦出现却无法解析，或与完整载荷的
/// 同名字段不一致，完整载荷即被拒绝；摘要中仍可独立解析的字段继续生效。
/// 任意摘要头损坏时，退回摘要也不得因此放行立即自动重试。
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
        let retry = if headers.invalid && retry.allows_automatic() {
            RetryCondition::after_verification("摘要头损坏，先核对实际状态，禁止自动重试")
        } else {
            retry
        };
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
    invalid: bool,
}

impl DiagnosticHeaders {
    fn matches(&self, diagnostic: &Diagnostic) -> bool {
        !self.invalid
            && self.code.is_none_or(|value| value == diagnostic.code())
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

/// 控制事件专用投影，不读取诊断载荷、详情、目标名或重试说明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionSummary {
    /// 只接受已知域段的有效编号。
    pub code: Option<FaultCode>,
    /// 缺失时仍需检查传输和业务结果。
    pub execution: Option<ExecutionState>,
    /// 摘要头存在却无法解析，不能据此宣称成功。
    pub invalid: bool,
}

/// 从公开头中提取可用于日志和历史的执行信息。
pub fn execution_summary<'a>(header: impl Fn(&'static str) -> Option<&'a str>) -> ExecutionSummary {
    let mut invalid = false;
    let code = parse_optional(
        header(DIAGNOSTIC_CODE_HEADER),
        |text| {
            text.trim()
                .parse::<u32>()
                .ok()
                .and_then(FaultCode::from_raw)
        },
        &mut invalid,
    );
    let execution = parse_optional(
        header(DIAGNOSTIC_EXECUTION_HEADER),
        parse_execution,
        &mut invalid,
    );
    ExecutionSummary {
        code,
        execution,
        invalid,
    }
}

fn diagnostic_headers<'a>(header: impl Fn(&'static str) -> Option<&'a str>) -> DiagnosticHeaders {
    let ExecutionSummary {
        code,
        execution,
        mut invalid,
    } = execution_summary(&header);
    let severity = parse_optional(
        header(DIAGNOSTIC_SEVERITY_HEADER),
        parse_severity,
        &mut invalid,
    );
    let recovery = parse_optional(
        header(DIAGNOSTIC_RECOVERY_HEADER),
        parse_recovery,
        &mut invalid,
    );
    let retry = parse_optional(header(DIAGNOSTIC_RETRY_HEADER), parse_retry, &mut invalid);
    let detail_level = parse_optional(
        header(DIAGNOSTIC_DETAIL_LEVEL_HEADER),
        parse_detail_level,
        &mut invalid,
    );
    DiagnosticHeaders {
        code,
        severity,
        execution,
        recovery,
        retry,
        detail_level,
        invalid,
    }
}

fn parse_optional<T>(
    text: Option<&str>,
    parse: impl FnOnce(&str) -> Option<T>,
    invalid: &mut bool,
) -> Option<T> {
    match text {
        None => None,
        Some(text) => match parse(text) {
            Some(value) => Some(value),
            None => {
                *invalid = true;
                None
            }
        },
    }
}

fn parse_severity(text: &str) -> Option<Severity> {
    let text = text.trim();
    [
        Severity::Info,
        Severity::Warning,
        Severity::Error,
        Severity::Fatal,
    ]
    .into_iter()
    .find(|severity| severity.as_str() == text)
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{Cause, DiagnosticValue, Domain, Target};

    fn code(domain: Domain, sequence: u32) -> FaultCode {
        FaultCode::new(domain, sequence).expect("测试序号合法")
    }

    fn summary_for(encoded: &EncodedDiagnostic) -> BTreeMap<&'static str, &str> {
        encoded.headers().into_iter().collect()
    }

    fn diagnostics() -> Vec<Diagnostic> {
        vec![
            Diagnostic::out_of_range(
                code(Domain::Session, 15),
                Severity::Error,
                "写入值超出量程",
                Target::variable("engine.speed_limit").with_field("map[2][3]"),
                DiagnosticValue::range(0.0, 100.0),
                DiagnosticValue::Number(150.0),
            ),
            Diagnostic::lease_expired(
                code(Domain::Session, 21),
                Severity::Error,
                "写权租约已超时",
                Target::session("lease").with_field("token"),
                "lease_expired",
            ),
            Diagnostic::timeout(
                code(Domain::Xcp, 1),
                Severity::Error,
                "写入响应超时，结果未确认",
                Some(Target::variable("engine.speed_limit")),
                200.0_f64,
            ),
            Diagnostic::rollback_failed(
                code(Domain::Session, 13),
                Severity::Error,
                "批量写入失败，回滚未完成",
                Some(Target::session("batch-7")),
                ["engine.speed_limit"],
                [Cause::new("回滚后读回不符").with_code(code(Domain::Session, 13))],
            ),
        ]
    }

    fn decode_encoded(encoded: &EncodedDiagnostic, message: &str) -> Option<Diagnostic> {
        let summary = summary_for(encoded);
        decode_diagnostic(message, encoded.payload(), |key| summary.get(key).copied())
    }

    #[test]
    fn execution_projection_reads_only_stable_fields() {
        for diagnostic in diagnostics() {
            let encoded = encode_diagnostic(&diagnostic);
            let headers = summary_for(&encoded);
            let observed = execution_summary(|name| {
                assert!(matches!(
                    name,
                    DIAGNOSTIC_CODE_HEADER | DIAGNOSTIC_EXECUTION_HEADER
                ));
                headers.get(name).copied()
            });
            assert_eq!(observed.code, Some(diagnostic.code()));
            assert_eq!(observed.execution, Some(diagnostic.execution()));
            assert!(!observed.invalid);
        }
        let invalid = execution_summary(|name| {
            Some(if name == DIAGNOSTIC_CODE_HEADER {
                "5000"
            } else {
                "private"
            })
        });
        assert!(invalid.invalid);
        assert_eq!(invalid.code, None);
        assert_eq!(invalid.execution, None);
        assert!(!execution_summary(|_| None).invalid);
    }

    #[test]
    fn four_shared_diagnostics_round_trip_without_field_loss() {
        for diagnostic in diagnostics() {
            let encoded = encode_diagnostic(&diagnostic);
            assert_eq!(encoded.headers().len(), 6);
            assert!(encoded.payload().is_some());
            assert_eq!(
                decode_encoded(&encoded, &diagnostic.to_string()),
                Some(diagnostic)
            );
        }
    }

    #[test]
    fn payload_without_summary_remains_decodable() {
        let diagnostic = diagnostics().remove(0);
        let encoded = encode_diagnostic(&diagnostic);
        assert_eq!(
            decode_diagnostic(&diagnostic.to_string(), encoded.payload(), |_| None),
            Some(diagnostic)
        );
    }

    #[test]
    fn conflicting_payload_falls_back_without_mixing_fields() {
        let diagnostic = diagnostics().remove(0);
        let encoded = encode_diagnostic(&diagnostic);
        let mut summary = summary_for(&encoded);
        summary.insert(DIAGNOSTIC_CODE_HEADER, "4021");

        let decoded = decode_diagnostic("[4021] 摘要回退", encoded.payload(), |key| {
            summary.get(key).copied()
        })
        .expect("摘要可独立解释");

        assert_eq!(decoded.code().get(), 4021);
        assert_eq!(decoded.message(), "摘要回退");
        assert!(decoded.target().is_none());
        assert!(decoded.expected().is_none());
        assert_eq!(decoded.execution(), ExecutionState::Rejected);
        assert_eq!(decoded.recovery(), RecoveryState::NotRequired);
        assert_eq!(decoded.retry().kind(), "after_condition");
    }

    #[test]
    fn malformed_optional_header_rejects_full_payload() {
        let diagnostic = diagnostics().remove(0);
        let encoded = encode_diagnostic(&diagnostic);
        let mut summary = summary_for(&encoded);
        summary.insert(DIAGNOSTIC_EXECUTION_HEADER, "not-a-state");

        let decoded = decode_diagnostic("[4015] 摘要回退", encoded.payload(), |key| {
            summary.get(key).copied()
        })
        .expect("其余有效摘要仍可解释");

        assert_eq!(decoded.code().get(), 4015);
        assert_eq!(decoded.message(), "摘要回退");
        assert!(decoded.target().is_none());
        assert_eq!(decoded.execution(), ExecutionState::Failed);
        assert_eq!(decoded.recovery(), RecoveryState::NotRequired);
    }

    #[test]
    fn malformed_state_header_cannot_unlock_immediate_retry() {
        let summary = [
            (DIAGNOSTIC_CODE_HEADER, "4015"),
            (DIAGNOSTIC_SEVERITY_HEADER, "error"),
            (DIAGNOSTIC_EXECUTION_HEADER, "not-a-state"),
            (DIAGNOSTIC_RECOVERY_HEADER, "not_required"),
            (DIAGNOSTIC_RETRY_HEADER, "immediate"),
            (DIAGNOSTIC_DETAIL_LEVEL_HEADER, "summary"),
        ]
        .into_iter()
        .collect::<BTreeMap<_, _>>();

        let decoded = decode_diagnostic("[4015] 摘要状态损坏", None, |key| {
            summary.get(key).copied()
        })
        .expect("摘要仍可解释");

        assert_eq!(decoded.execution(), ExecutionState::Failed);
        assert_eq!(decoded.retry().kind(), "after_verification");
        assert!(!decoded.auto_retry_allowed());
    }

    #[test]
    fn invalid_identity_header_is_rejected() {
        let diagnostic = diagnostics().remove(0);
        let encoded = encode_diagnostic(&diagnostic);
        let mut summary = summary_for(&encoded);
        summary.insert(DIAGNOSTIC_CODE_HEADER, "5000");

        assert!(
            decode_diagnostic("[5000] 非法编码", encoded.payload(), |key| summary
                .get(key)
                .copied())
            .is_none()
        );
    }

    #[test]
    fn malformed_payload_uses_summary_only() {
        let diagnostic = diagnostics().remove(0);
        let encoded = encode_diagnostic(&diagnostic);
        let summary = summary_for(&encoded);

        let decoded = decode_diagnostic(
            "[4015] 摘要回退",
            Some(br#"{"code":"broken"}"#.as_slice()),
            |key| summary.get(key).copied(),
        )
        .expect("摘要可独立解释");

        assert_eq!(decoded.code().get(), 4015);
        assert_eq!(decoded.message(), "摘要回退");
        assert!(decoded.target().is_none());
        assert!(decoded.expected().is_none());
        assert_eq!(decoded.execution(), ExecutionState::Rejected);
        assert_eq!(decoded.recovery(), RecoveryState::NotRequired);
    }

    #[test]
    fn oversized_payload_uses_summary_only() {
        let diagnostic = diagnostics().remove(0);
        let encoded = encode_diagnostic(&diagnostic);
        let mut oversized = encoded.payload().expect("默认载荷").to_vec();
        oversized.resize(MAX_DIAGNOSTIC_METADATA_BYTES + 1, b' ');
        let summary = summary_for(&encoded);

        let decoded = decode_diagnostic("[4015] 摘要回退", Some(&oversized), |key| {
            summary.get(key).copied()
        })
        .expect("摘要可独立解释");

        assert_eq!(decoded.code().get(), 4015);
        assert_eq!(decoded.message(), "摘要回退");
        assert!(decoded.target().is_none());
    }

    #[test]
    fn encoder_clamps_explicit_limit_to_decoder_hard_limit() {
        let diagnostic = Diagnostic::new(code(Domain::Session, 15), Severity::Error, "载荷超限")
            .with_detail_level(DetailLevel::Full)
            .with_detail(DetailLevel::Full, "blob", || {
                "x".repeat(MAX_DIAGNOSTIC_METADATA_BYTES)
            });

        let encoded = encode_diagnostic_with_limit(&diagnostic, usize::MAX);
        assert!(encoded.payload().is_none());
        assert_eq!(encoded.headers().len(), 6);
    }

    #[test]
    fn unknown_summary_with_immediate_retry_is_closed() {
        let summary = [
            (DIAGNOSTIC_CODE_HEADER, "4016"),
            (DIAGNOSTIC_SEVERITY_HEADER, "error"),
            (DIAGNOSTIC_EXECUTION_HEADER, "unknown"),
            (DIAGNOSTIC_RECOVERY_HEADER, "unknown"),
            (DIAGNOSTIC_RETRY_HEADER, "immediate"),
            (DIAGNOSTIC_DETAIL_LEVEL_HEADER, "summary"),
        ]
        .into_iter()
        .collect::<BTreeMap<_, _>>();

        let decoded = decode_diagnostic("[4016] 写入结果未知", None, |key| {
            summary.get(key).copied()
        })
        .expect("摘要可解释");

        assert_eq!(decoded.execution(), ExecutionState::Unknown);
        assert_eq!(decoded.recovery(), RecoveryState::Unknown);
        assert_eq!(decoded.retry().kind(), "after_verification");
        assert!(!decoded.auto_retry_allowed());
    }

    #[test]
    fn wire_view_drops_unlisted_details_before_encoding() {
        let diagnostic = Diagnostic::timeout(
            code(Domain::Xcp, 1),
            Severity::Error,
            "响应超时",
            Some(Target::variable("target")),
            10.0_f64,
        )
        .with_detail(DetailLevel::Summary, "command", || "DOWNLOAD".to_owned())
        .with_detail(DetailLevel::Summary, "token", || "secret".to_owned());
        let projected = diagnostic.wire_view(&["command"]);
        assert_eq!(projected.detail("command"), Some("DOWNLOAD"));
        assert!(projected.detail("token").is_none());
        assert!(diagnostic.detail("token").is_some());

        let encoded = encode_diagnostic(&projected);
        let decoded = decode_encoded(&encoded, "响应超时").expect("往返成功");
        assert_eq!(decoded, projected);
    }

    #[test]
    fn zero_payload_limit_keeps_headers_and_reconstructs_summary() {
        let diagnostic = diagnostics().remove(0);
        let encoded = encode_diagnostic_with_limit(&diagnostic, 0);
        assert!(encoded.payload().is_none());
        let decoded = decode_encoded(&encoded, "[4015] 写入值超出量程").expect("摘要可解释");
        assert_eq!(decoded.code(), diagnostic.code());
        assert_eq!(decoded.execution(), diagnostic.execution());
        assert_eq!(decoded.recovery(), diagnostic.recovery());
        assert!(decoded.target().is_none());
    }
}
