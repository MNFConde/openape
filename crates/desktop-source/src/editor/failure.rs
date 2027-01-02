//! 编辑器故障边界的共享诊断编解码。
//!
//! 所有本地预检、RPC 状态和写批响应都先在这里转成 [`Diagnostic`]，旧接口再
//! 从同一错误的兼容文本取值，避免 GUI、CLI 与 MCP 各自从字符串猜语义。

use openape_diag::{
    DetailLevel, Diagnostic, DiagnosticValue, Domain, ExecutionState, FaultCode, RecoveryState,
    RetryCondition, Severity, Target,
};
use openape_proto as p;

const MAX_PUBLIC_ID_BYTES: usize = 160;
const MAX_BATCH_ID_BYTES: usize = 96;
const PUBLIC_UNRESTORED_PLACEHOLDER: &str = "未报告可公开的未恢复项";

pub(super) const SESSION_RANGE_CODE: FaultCode = FaultCode::from_const(Domain::Session, 15);
pub(super) const SESSION_RESTORE_CODE: FaultCode = FaultCode::from_const(Domain::Session, 13);
pub(super) const SESSION_LEASE_CODE: FaultCode = FaultCode::from_const(Domain::Session, 21);
pub(super) const XCP_TIMEOUT_CODE: FaultCode = FaultCode::from_const(Domain::Xcp, 1);

/// 编辑器动作的失败结果，同时保留旧的兼容文本与可跨入口传输的结构化诊断。
///
/// 普通本地输入错误可能只有文本；共享诊断可确认的故障会携带完整
/// [`Diagnostic`]。调用方应把 `diagnostic()` 作为结构化字段传给 CLI/MCP，
/// 而不应再从 `text()` 反推错误码、执行状态或重试条件。
#[derive(Debug, Clone, PartialEq)]
pub struct EditorError {
    text: String,
    diagnostic: Option<Box<Diagnostic>>,
}

impl EditorError {
    /// 兼容展示文本。该文本不保证可逆解析。
    pub fn text(&self) -> &str {
        &self.text
    }

    /// 可跨入口传输的共享诊断；旧错误或无法可靠分类的本地错误为 `None`。
    pub fn diagnostic(&self) -> Option<&Diagnostic> {
        self.diagnostic.as_deref()
    }

    /// 同时取走兼容文本与共享诊断。
    pub fn into_parts(self) -> (String, Option<Diagnostic>) {
        (self.text, self.diagnostic.map(|d| *d))
    }

    /// 在核查码、审计和恢复明细之后展示同一诊断，已有完整文本时不重复。
    pub fn report(&self) -> String {
        if let Some(detail) = self.diagnostic() {
            let detail = detail.to_string();
            if !self.text.contains(&detail) {
                return format!("{}\n{detail}", self.text);
            }
        }
        self.text.clone()
    }

    /// 消费错误并生成人读报告。
    pub fn into_report(self) -> String {
        if self.diagnostic.is_none() {
            return self.text;
        }
        self.report()
    }

    /// 仅在人工请求复制时序列化，避免把兼容文本中的审计明细混入共享诊断。
    pub fn diagnostic_json(&self) -> Option<String> {
        serde_json::to_string_pretty(self.diagnostic()?).ok()
    }

    /// 仅取走兼容文本，供旧字符串接口使用。
    pub fn into_text(self) -> String {
        self.text
    }

    pub(super) fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            diagnostic: None,
        }
    }

    pub(super) fn new(text: impl Into<String>, diagnostic: Option<Diagnostic>) -> Self {
        Self {
            text: text.into(),
            diagnostic: diagnostic.map(Box::new),
        }
    }

    pub(super) fn from_diagnostic(text: impl Into<String>, diagnostic: Diagnostic) -> Self {
        Self {
            text: text.into(),
            diagnostic: Some(Box::new(diagnostic)),
        }
    }

    pub(super) fn from_status(
        status: &tonic::Status,
        decoded: Option<Diagnostic>,
        lease_expired: bool,
    ) -> Self {
        let diagnostic = match decoded {
            Some(diagnostic) => Some(diagnostic),
            None if lease_expired => Some(lease_expired_diagnostic()),
            None => None,
        };
        let text = match &diagnostic {
            Some(diagnostic) => status_text_with_diagnostic(status, diagnostic),
            None => status.to_string(),
        };
        Self::new(text, diagnostic)
    }
}

impl std::fmt::Display for EditorError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl std::error::Error for EditorError {}

impl From<String> for EditorError {
    fn from(text: String) -> Self {
        Self::plain(text)
    }
}

impl From<&str> for EditorError {
    fn from(text: &str) -> Self {
        Self::plain(text)
    }
}

pub(super) fn decode_status_diagnostic(status: &tonic::Status) -> Option<Diagnostic> {
    decode_metadata_diagnostic(status.metadata(), status.message())
}

pub(super) fn decode_metadata_diagnostic(
    metadata: &tonic::metadata::MetadataMap,
    message: &str,
) -> Option<Diagnostic> {
    use openape_diag as diag;
    if [
        diag::DIAGNOSTIC_CODE_HEADER,
        diag::DIAGNOSTIC_SEVERITY_HEADER,
        diag::DIAGNOSTIC_EXECUTION_HEADER,
        diag::DIAGNOSTIC_RECOVERY_HEADER,
        diag::DIAGNOSTIC_RETRY_HEADER,
        diag::DIAGNOSTIC_DETAIL_LEVEL_HEADER,
    ]
    .iter()
    .any(|&key| metadata.get_all(key).iter().nth(1).is_some())
        || metadata
            .get_all_bin(diag::DIAGNOSTIC_PAYLOAD_HEADER)
            .iter()
            .nth(1)
            .is_some()
    {
        return None;
    }
    let payload = metadata
        .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
        .and_then(|value| value.to_bytes().ok());
    openape_diag::decode_diagnostic(message, payload.as_deref(), |key| {
        metadata.get(key)?.to_str().ok()
    })
}

pub(super) fn is_lease_expired(status: &tonic::Status, diagnostic: Option<&Diagnostic>) -> bool {
    if let Some(diagnostic) = diagnostic {
        return diagnostic.code() == SESSION_LEASE_CODE
            && diagnostic.execution() == ExecutionState::Rejected;
    }
    status.code() == tonic::Code::PermissionDenied
        && ![
            openape_diag::DIAGNOSTIC_CODE_HEADER,
            openape_diag::DIAGNOSTIC_SEVERITY_HEADER,
            openape_diag::DIAGNOSTIC_EXECUTION_HEADER,
            openape_diag::DIAGNOSTIC_RECOVERY_HEADER,
            openape_diag::DIAGNOSTIC_RETRY_HEADER,
            openape_diag::DIAGNOSTIC_DETAIL_LEVEL_HEADER,
            openape_proto::READBACK_US_HEADER,
        ]
        .into_iter()
        .any(|key| status.metadata().contains_key(key))
        && status
            .metadata()
            .get_bin(openape_proto::RECOVERY_HEADER)
            .is_none()
        && status
            .metadata()
            .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
            .is_none()
        && super::bound_batch::single(status.metadata(), "x-openape-reason")
            == Some("lease_expired")
}

fn status_text_with_diagnostic(status: &tonic::Status, diagnostic: &Diagnostic) -> String {
    let rendered = diagnostic.to_string();
    let original = status.to_string();
    if !diagnostic.message().is_empty() && original.contains(diagnostic.message()) {
        rendered
    } else {
        format!("{original}；{rendered}")
    }
}

fn lease_expired_diagnostic() -> Diagnostic {
    Diagnostic::lease_expired(
        SESSION_LEASE_CODE,
        Severity::Error,
        "写权租约已过期",
        Target::session("lease").with_field("token"),
        "lease_expired",
    )
}

pub(super) fn local_range_diagnostic(
    symbol: &str,
    index: usize,
    value: f64,
    min: Option<f64>,
    max: Option<f64>,
    range: &str,
) -> Diagnostic {
    let target_symbol = public_symbol(symbol).unwrap_or("标定量");
    let message = format!(
        "{target_symbol} 第 {} 个值 {value} 超出量程 {range}",
        index + 1
    );
    let expected = match (min, max) {
        (Some(min), Some(max)) => DiagnosticValue::range(min, max),
        _ => DiagnosticValue::text(range.to_owned()),
    };
    let mut diagnostic = Diagnostic::out_of_range(
        SESSION_RANGE_CODE,
        Severity::Error,
        message,
        Target::variable(target_symbol).with_field(format!("values[{index}]")),
        expected,
        DiagnosticValue::Number(value),
    )
    .with_detail(DetailLevel::Summary, "element_index", || {
        (index + 1).to_string()
    });
    if let Some(min) = min {
        diagnostic = diagnostic.with_detail(DetailLevel::Summary, "min", || min.to_string());
    }
    if let Some(max) = max {
        diagnostic = diagnostic.with_detail(DetailLevel::Summary, "max", || max.to_string());
    }
    diagnostic
}

pub(super) fn unknown_write_diagnostic(reference: &str) -> Diagnostic {
    Diagnostic::timeout(
        XCP_TIMEOUT_CODE,
        Severity::Error,
        "写入响应超时或丢失，结果未确认",
        Some(Target::session(reference).with_field("write_batch")),
        "写入请求可能已生效，未收到确定回执",
    )
    .with_detail(DetailLevel::Summary, "batch_no", || reference.to_owned())
}

pub(super) fn unknown_write_error(reference: &str) -> EditorError {
    let text = format!(
        "写入结果未知：旧草稿已作废；禁止直接重试，请重新读取并核对设备状态与审计。核查码：{reference}"
    );
    EditorError::from_diagnostic(text, unknown_write_diagnostic(reference))
}

pub(super) fn authorization_elapsed() -> EditorError {
    let text = "批写授权有效期不足，批次未发出，请重新申请并核对审批";
    EditorError::from_diagnostic(
        text,
        Diagnostic::new(SESSION_LEASE_CODE, Severity::Error, text)
            .with_target(Target::session("write_batch"))
            .with_execution(ExecutionState::Rejected)
            .with_recovery(RecoveryState::NotRequired)
            .with_retry(RetryCondition::manual("重新核对授权与审批原值")),
    )
}

pub(super) fn before_send_timeout_error() -> EditorError {
    let text = "提交前检查超时，批次未发出；本地草稿已保留，请核对状态后再提交";
    let diagnostic = Diagnostic::new(XCP_TIMEOUT_CODE, Severity::Error, text)
        .with_target(Target::session("write_batch").with_field("preflight"))
        .with_execution(ExecutionState::Rejected)
        .with_recovery(RecoveryState::NotRequired)
        .with_retry(RetryCondition::after_condition("重新完成提交前检查"));
    EditorError::from_diagnostic(text, diagnostic)
}

pub(super) fn operation_timeout_error() -> EditorError {
    let text = "daemon 操作超时，请核对状态后再决定是否重试";
    EditorError::from_diagnostic(
        text,
        Diagnostic::timeout(
            XCP_TIMEOUT_CODE,
            Severity::Error,
            text,
            Some(Target::session("daemon_operation")),
            "请求是否生效尚未确认",
        ),
    )
}

pub(super) fn rollback_failure_diagnostic(
    metadata: &tonic::metadata::MetadataMap,
    values: &[p::CalibrationValues],
    unrestored: &[String],
) -> Diagnostic {
    let transaction = public_batch_reference(metadata);
    let public_unrestored = public_unrestored_items(unrestored, values);
    let mut diagnostic = Diagnostic::rollback_failed(
        SESSION_RESTORE_CODE,
        Severity::Error,
        "批量写入失败，回滚未完成",
        Some(Target::session(transaction.as_str())),
        public_unrestored,
        std::iter::empty::<openape_diag::Cause>(),
    );
    if transaction != "write_batch" {
        diagnostic =
            diagnostic.with_detail(DetailLevel::Summary, "batch_no", || transaction.clone());
    }
    diagnostic
}

fn public_batch_reference(metadata: &tonic::metadata::MetadataMap) -> String {
    metadata
        .get(p::TRANSACTION_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| {
            !value.is_empty()
                && value.len() <= MAX_BATCH_ID_BYTES
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        .unwrap_or("write_batch")
        .to_owned()
}

fn public_unrestored_items(entries: &[String], values: &[p::CalibrationValues]) -> Vec<String> {
    let known = values
        .iter()
        .filter_map(|value| public_symbol(&value.symbol))
        .collect::<Vec<_>>();
    entries
        .iter()
        .map(|entry| {
            known
                .iter()
                .copied()
                .find(|symbol| unrestored_matches(entry, symbol))
                .unwrap_or(PUBLIC_UNRESTORED_PLACEHOLDER)
                .to_owned()
        })
        .collect()
}

fn public_symbol(symbol: &str) -> Option<&str> {
    (!symbol.is_empty()
        && symbol.len() <= MAX_PUBLIC_ID_BYTES
        && symbol
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-[]".contains(&byte)))
    .then_some(symbol)
}

fn unrestored_matches(entry: &str, symbol: &str) -> bool {
    entry == symbol
        || entry
            .strip_prefix(symbol)
            .is_some_and(|rest| rest.starts_with(" @ ") || rest.starts_with(": "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_diag::{ExecutionState, RecoveryState};

    fn values(symbol: &str) -> p::CalibrationValues {
        p::CalibrationValues {
            symbol: symbol.to_owned(),
            shape: vec![1],
            values: vec![1.0],
        }
    }

    #[test]
    fn editor_report_and_json_keep_the_same_four_faults_as_assisted_batch() {
        let diagnostics = [
            local_range_diagnostic("gain", 0, 2.0, Some(0.0), Some(1.0), "0..=1"),
            lease_expired_diagnostic(),
            unknown_write_diagnostic("abc-7"),
            rollback_failure_diagnostic(&Default::default(), &[values("gain")], &["gain".into()]),
        ];
        for diagnostic in diagnostics {
            let error = EditorError::from_diagnostic("本地审计明细", diagnostic.clone());
            let report = error.report();
            assert!(report.contains(&diagnostic.to_string()));
            assert_eq!(report, error.clone().into_report());
            let json = error.diagnostic_json().expect("复制结构化诊断");
            assert!(!json.contains("本地审计明细"));
            let restored: Diagnostic = serde_json::from_str(&json).expect("还原");
            assert_eq!(restored, diagnostic);
            let public = restored.for_assisted_batch(&["gain"]);
            assert_eq!(public.code(), diagnostic.code());
            assert_eq!(public.execution(), diagnostic.execution());
            assert_eq!(public.recovery(), diagnostic.recovery());
            assert_eq!(public.retry().kind(), diagnostic.retry().kind());
            assert!(!public.auto_retry_allowed());
            assert!(!restored.auto_retry_allowed());
            if diagnostic.code() == SESSION_RANGE_CODE || diagnostic.code() == SESSION_LEASE_CODE {
                assert_eq!(public.target(), diagnostic.target());
                assert_eq!(public.expected(), diagnostic.expected());
                assert_eq!(public.actual(), diagnostic.actual());
            }
            if diagnostic.code() == SESSION_RESTORE_CODE {
                assert_eq!(public.detail("unrestored"), Some("gain"));
            }
        }
        assert!(
            EditorError::plain("本地输入错误")
                .diagnostic_json()
                .is_none()
        );
    }

    #[test]
    fn local_range_sets_shared_rejection_bounds_and_index() {
        let diagnostic =
            local_range_diagnostic("gain", 2, 126.0, Some(-40.0), Some(125.0), "[-40, 125]");
        assert_eq!(diagnostic.code().get(), 4015);
        assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
        assert_eq!(diagnostic.recovery(), RecoveryState::NotRequired);
        assert_eq!(diagnostic.retry().kind(), "after_condition");
        assert!(!diagnostic.auto_retry_allowed());
        assert_eq!(diagnostic.target().map(Target::id), Some("gain"));
        assert_eq!(
            diagnostic.target().and_then(Target::field),
            Some("values[2]")
        );
        assert_eq!(
            diagnostic.expected().map(ToString::to_string).as_deref(),
            Some("-40..=125")
        );
        assert_eq!(
            diagnostic.actual().map(ToString::to_string).as_deref(),
            Some("126")
        );
        assert_eq!(diagnostic.detail("element_index"), Some("3"));
        assert_eq!(diagnostic.detail("min"), Some("-40"));
        assert_eq!(diagnostic.detail("max"), Some("125"));
    }

    #[test]
    fn unknown_write_timeout_keeps_reference_but_forbids_automatic_retry() {
        let error = unknown_write_error("abc-7");
        assert!(error.text().contains("结果未知"));
        assert!(error.text().contains("核查码：abc-7"));
        let diagnostic = error.diagnostic().expect("未知结果应携带共享诊断");
        assert_eq!(diagnostic.code().get(), 2001);
        assert_eq!(diagnostic.execution(), ExecutionState::Unknown);
        assert_eq!(diagnostic.recovery(), RecoveryState::Unknown);
        assert_eq!(diagnostic.retry().kind(), "after_verification");
        assert!(!diagnostic.auto_retry_allowed());
        assert_eq!(diagnostic.target().map(Target::id), Some("abc-7"));
        assert_eq!(diagnostic.detail("batch_no"), Some("abc-7"));
    }

    #[test]
    fn before_send_timeout_is_structured_as_rejected_and_safe_to_recheck() {
        let error = before_send_timeout_error();
        let diagnostic = error.diagnostic().expect("提交前超时应带结构化诊断");
        assert_eq!(diagnostic.code().get(), 2001);
        assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
        assert_eq!(diagnostic.recovery(), RecoveryState::NotRequired);
        assert_eq!(diagnostic.retry().kind(), "after_condition");
        assert!(!diagnostic.auto_retry_allowed());
        assert_eq!(
            diagnostic.target().and_then(Target::field),
            Some("preflight")
        );
        assert!(error.text().contains("批次未发出"));
    }

    #[test]
    fn daemon_operation_timeout_is_unknown_and_requires_verification() {
        let error = operation_timeout_error();
        let diagnostic = error.diagnostic().expect("daemon 超时应带结构化诊断");
        assert_eq!(diagnostic.code().get(), 2001);
        assert_eq!(diagnostic.execution(), ExecutionState::Unknown);
        assert_eq!(diagnostic.recovery(), RecoveryState::Unknown);
        assert_eq!(diagnostic.retry().kind(), "after_verification");
        assert!(!diagnostic.auto_retry_allowed());
        assert_eq!(
            diagnostic.target().map(Target::id),
            Some("daemon_operation")
        );
    }

    #[test]
    fn lease_status_without_payload_gets_shared_diagnostic_from_header() {
        let mut status = tonic::Status::permission_denied("写权租约已超时");
        status.metadata_mut().insert(
            "x-openape-reason",
            tonic::metadata::MetadataValue::from_static("lease_expired"),
        );
        let decoded = decode_status_diagnostic(&status);
        assert!(decoded.is_none());
        let lease_expired = is_lease_expired(&status, decoded.as_ref());
        assert!(lease_expired);
        let error = EditorError::from_status(&status, decoded, lease_expired);
        let diagnostic = error.diagnostic().expect("旧服务端也应补齐租约诊断");
        assert_eq!(diagnostic.code().get(), 4021);
        assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
        assert_eq!(diagnostic.recovery(), RecoveryState::NotRequired);
        assert_eq!(diagnostic.retry().kind(), "after_condition");
        assert!(!diagnostic.auto_retry_allowed());
        assert!(error.text().contains("写权租约已超时"));
        assert!(error.text().contains("[4021]"));
        assert!(error.text().contains("lease_expired"));
        status.metadata_mut().insert(
            openape_diag::DIAGNOSTIC_EXECUTION_HEADER,
            "unknown".parse().unwrap(),
        );
        let (expired, ambiguous) = super::super::parse_status(&status);
        assert!(!expired);
        assert!(ambiguous.diagnostic().is_none());
    }

    #[test]
    fn ambiguous_rejection_and_unknown_lease_result_do_not_prove_no_write() {
        let mut status = tonic::Status::permission_denied("denied");
        let diagnostic = lease_expired_diagnostic();
        let unknown = diagnostic.clone().with_execution(ExecutionState::Unknown);
        assert!(!is_lease_expired(&status, Some(&unknown)));
        for (key, value) in openape_diag::encode_diagnostic(&diagnostic).headers() {
            status.metadata_mut().insert(
                key,
                tonic::metadata::MetadataValue::try_from(value).unwrap(),
            );
        }
        assert!(super::super::parse_status(&status).0);
        status.metadata_mut().append(
            openape_diag::DIAGNOSTIC_EXECUTION_HEADER,
            "unknown".parse().unwrap(),
        );
        let (expired, error) = super::super::parse_status(&status);
        assert!(!expired && error.diagnostic().is_none());
        let timeout = authorization_elapsed();
        assert_eq!(
            timeout.diagnostic().unwrap().execution(),
            ExecutionState::Rejected
        );
    }

    #[test]
    fn response_decoder_rejects_conflicting_payload_and_keeps_summary() {
        let payload_diagnostic = Diagnostic::rollback_failed(
            SESSION_RESTORE_CODE,
            Severity::Error,
            "批量写入失败，回滚未完成",
            Some(Target::session("tx-1")),
            ["gain"],
            std::iter::empty::<openape_diag::Cause>(),
        );
        let summary_diagnostic = Diagnostic::out_of_range(
            SESSION_RANGE_CODE,
            Severity::Error,
            "写入值超出量程",
            Target::variable("gain"),
            DiagnosticValue::range(0.0, 100.0),
            DiagnosticValue::Number(150.0),
        );
        let mut metadata = tonic::metadata::MetadataMap::new();
        for (key, value) in openape_diag::encode_diagnostic(&summary_diagnostic).headers() {
            metadata.insert(
                key,
                tonic::metadata::MetadataValue::try_from(value).expect("摘要头"),
            );
        }
        let payload = openape_diag::encode_diagnostic(&payload_diagnostic)
            .payload()
            .expect("载荷")
            .to_vec();
        metadata.insert_bin(
            openape_diag::DIAGNOSTIC_PAYLOAD_HEADER,
            tonic::metadata::MetadataValue::from_bytes(&payload),
        );

        let decoded = decode_metadata_diagnostic(&metadata, "批量写入失败，回滚状态需核对")
            .expect("摘要仍可严格解码");
        assert_eq!(decoded.code().get(), 4015);
        assert_eq!(decoded.execution(), ExecutionState::Rejected);
        assert_eq!(decoded.recovery(), RecoveryState::NotRequired);
        assert_eq!(decoded.retry().kind(), "after_condition");
        assert!(decoded.target().is_none(), "损坏载荷中的对象不得混入摘要");
    }

    #[test]
    fn rollback_fallback_uses_only_validated_public_identifiers() {
        let mut metadata = tonic::metadata::MetadataMap::new();
        metadata.insert(
            p::TRANSACTION_HEADER,
            tonic::metadata::MetadataValue::from_static("tx-7"),
        );
        let values = [values("engine.speed_limit"), values("engine.limit")];
        let raw = [
            "engine.speed_limit @ 0x1000: /home/private/snapshot denied".to_owned(),
            "engine.limit: token=private-token".to_owned(),
            "/home/private/arbitrary path".to_owned(),
        ];
        let diagnostic = rollback_failure_diagnostic(&metadata, &values, &raw);
        assert_eq!(diagnostic.code().get(), 4013);
        assert_eq!(diagnostic.execution(), ExecutionState::Partial);
        assert_eq!(diagnostic.recovery(), RecoveryState::Failed);
        assert_eq!(diagnostic.retry().kind(), "manual");
        assert_eq!(diagnostic.target().map(Target::id), Some("tx-7"));
        assert_eq!(
            diagnostic.detail("unrestored"),
            Some("engine.speed_limit, engine.limit, 未报告可公开的未恢复项")
        );
        let rendered = diagnostic.to_string();
        assert!(!rendered.contains("/home/private"));
        assert!(!rendered.contains("private-token"));
    }
}

#[cfg(test)]
mod disclosure;
