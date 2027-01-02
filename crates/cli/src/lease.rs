//! CLI 经 daemon 写入时使用的短期写权租约。
//!
//! CLI 只申请，不接管。每个操作都先拿一个服务端令牌，再把令牌放进后续
//! RPC 的 `x-openape-lease` 元数据。无论操作成功还是失败，拿到令牌后都会
//! 尝试归还，避免把写权留到租约自然超时。

use std::future::Future;

use openape_diag::{
    Cause, DetailLevel, Diagnostic, Domain, Fault, FaultCode, ObjectKind, Severity, Target,
};
use openape_proto::write_lease_client::WriteLeaseClient;
use openape_proto::{ActorRequest, Empty};
use tonic::metadata::{MetadataMap, MetadataValue};
use tonic::transport::Channel;
use tonic::{Request, Status};

const LEASE_HEADER: &str = "x-openape-lease";
const REASON_HEADER: &str = "x-openape-reason";
const ACTION_HEADER: &str = "x-openape-action";
/// 在 [`Fault`] 上下文中携带完整诊断 JSON 的内部键。
pub(crate) const DIAGNOSTIC_CONTEXT_KEY: &str = "__openape_diagnostic";

pub(crate) trait LeaseRpc {
    fn acquire_cli(&mut self, name: &str) -> impl Future<Output = Result<String, Fault>> + Send;

    fn release_lease(&mut self, token: &str) -> impl Future<Output = Result<(), Fault>> + Send;
}

impl LeaseRpc for WriteLeaseClient<Channel> {
    fn acquire_cli(&mut self, name: &str) -> impl Future<Output = Result<String, Fault>> + Send {
        let name = actor_name(name).to_owned();
        async move {
            let grant = self
                .acquire(ActorRequest {
                    kind: "cli".to_owned(),
                    name,
                })
                .await
                .map_err(status_fault)?
                .into_inner();
            if grant.token.is_empty() {
                return Err(daemon_fault("daemon 返回了空写权令牌"));
            }
            Ok(grant.token)
        }
    }

    fn release_lease(&mut self, token: &str) -> impl Future<Output = Result<(), Fault>> + Send {
        let request = with_lease_metadata(Empty {}, token);
        async move {
            let request = request?;
            self.release(request).await.map_err(status_fault)?;
            Ok(())
        }
    }
}

/// 在 `operation` 外层自动申请、携带并释放 CLI 写权。
pub(crate) async fn with_cli_lease<R, T, F, Fut>(
    rpc: &mut R,
    actor: &str,
    operation: F,
) -> Result<T, Fault>
where
    R: LeaseRpc,
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<T, Fault>>,
{
    let token = rpc.acquire_cli(actor).await?;
    let operation_result = operation(token.clone()).await;
    let release_result = rpc.release_lease(&token).await;

    match (operation_result, release_result) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(release)) => {
            let diagnostic = Diagnostic::new(
                release.code(),
                release.severity(),
                "主操作已完成，释放写权未确认",
            )
            .with_target(Target::session("lease").with_field("release"))
            .with_execution(openape_diag::ExecutionState::Succeeded)
            .with_recovery(openape_diag::RecoveryState::Unknown)
            .with_detail(DetailLevel::Summary, "operation", || "completed".into())
            .with_unconfirmed_release();
            Err(attach_diagnostic_fields(
                Fault::new(
                    diagnostic.code(),
                    diagnostic.severity(),
                    diagnostic.message(),
                ),
                &diagnostic,
            ))
        }
        (Err(operation), Ok(())) => Err(operation),
        (Err(operation), Err(release)) => {
            let diagnostic = carried_diagnostic(&operation)
                .unwrap_or_else(|| Diagnostic::from_fault(&operation))
                .with_cause(Cause::new("释放写权未确认").with_code(release.code()))
                .with_unconfirmed_release();
            Err(attach_diagnostic_fields(operation, &diagnostic))
        }
    }
}

/// 为写类 RPC 构造带服务端令牌的请求。
pub(crate) fn with_lease_metadata<T>(message: T, token: &str) -> Result<Request<T>, Fault> {
    let mut value = MetadataValue::try_from(token)
        .map_err(|_| daemon_fault("daemon 返回的写权令牌不是合法的 gRPC 元数据"))?;
    value.set_sensitive(true);
    let mut request = Request::new(message);
    request.metadata_mut().insert(LEASE_HEADER, value);
    Ok(request)
}

/// 将 daemon 的结构化错误元数据保留到 CLI 的 [`Fault`]。
pub(crate) fn status_fault(status: Status) -> Fault {
    let metadata = status.metadata();
    let diagnostic = metadata_diagnostic(metadata, status.message());
    let reason = metadata_text(metadata, REASON_HEADER);
    let action = metadata_text(metadata, ACTION_HEADER);
    fault_from_metadata(diagnostic, status.to_string(), reason, action)
}

/// 将成功响应元数据里的共享诊断转换成 CLI 故障。
///
/// daemon 的批量回滚失败走成功 gRPC 响应，不能经过 [`status_fault`]。
/// 没有诊断元数据时不伪造结构化状态，让调用方按旧响应语义处理。
pub(crate) fn response_fault(metadata: &MetadataMap, fallback_message: &str) -> Option<Fault> {
    let diagnostic = metadata_diagnostic(metadata, fallback_message)?;
    let reason = metadata_text(metadata, REASON_HEADER);
    let action = metadata_text(metadata, ACTION_HEADER);
    Some(fault_from_metadata(
        Some(diagnostic),
        fallback_message.to_owned(),
        reason,
        action,
    ))
}

fn fault_from_metadata(
    diagnostic: Option<Diagnostic>,
    fallback_message: String,
    reason: Option<String>,
    action: Option<String>,
) -> Fault {
    let mut message = diagnostic
        .as_ref()
        .map(|diagnostic| diagnostic.message().to_owned())
        .filter(|message| !message.is_empty())
        .unwrap_or(fallback_message);
    if reason.is_some() || action.is_some() {
        let mut fields = Vec::new();
        if let Some(reason) = reason.as_deref() {
            fields.push(format!("{REASON_HEADER}={reason}"));
        }
        if let Some(action) = action.as_deref() {
            fields.push(format!("{ACTION_HEADER}={action}"));
        }
        message.push_str(&format!("（{}）", fields.join("，")));
    }

    let mut fault = match &diagnostic {
        Some(diagnostic) => Fault::new(diagnostic.code(), diagnostic.severity(), message),
        None => daemon_fault(message),
    };
    if let Some(diagnostic) = &diagnostic {
        fault = attach_diagnostic_fields(fault, diagnostic);
    }
    if let Some(reason) = reason {
        fault = fault.with_context(REASON_HEADER, reason);
    }
    if let Some(action) = action {
        fault = fault
            .with_context(ACTION_HEADER, action.clone())
            .with_hint(action);
    }
    fault
}

fn metadata_diagnostic(metadata: &MetadataMap, message: &str) -> Option<Diagnostic> {
    let payload = metadata
        .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
        .and_then(|value| value.to_bytes().ok());
    openape_diag::decode_diagnostic(message, payload.as_deref(), |key| {
        metadata.get(key)?.to_str().ok()
    })
}

pub(crate) fn attach_diagnostic_fields(mut fault: Fault, diagnostic: &Diagnostic) -> Fault {
    if let Some(target) = diagnostic.target() {
        fault = attach_target_context(fault, target);
    }
    if let Some(expected) = diagnostic.expected() {
        fault = fault.with_context("expected", expected.to_string());
    }
    if let Some(actual) = diagnostic.actual() {
        fault = fault.with_context("actual", actual.to_string());
    }
    if let Some(suggestion) = diagnostic.suggestions().first() {
        fault = fault.with_hint(suggestion.clone());
    }
    for (key, value) in diagnostic.details() {
        let mapped: Option<&'static str> = match key.as_str() {
            "symbol" => Some("symbol"),
            "channel" => Some("channel"),
            "path" => Some("path"),
            "field" => Some("field"),
            "location" => Some("location"),
            "expected" => Some("expected"),
            "actual" => Some("actual"),
            "batch_no" => Some("batch_no"),
            "unrestored" => Some("unrestored"),
            "backend" => Some("backend"),
            "capture" => Some("capture"),
            "daq_list" => Some("daq_list"),
            "script_code" => Some("script_code"),
            "topic" => Some("topic"),
            "target" => Some("target"),
            "source" => Some("source"),
            "physical" => Some("physical"),
            "phase" => Some("phase"),
            "operation" => Some("operation"),
            "holder" => Some("holder"),
            "flag" => Some("flag"),
            "command" => Some("command"),
            "cases" => Some("cases"),
            "capability" => Some("capability"),
            _ => None,
        };
        if let Some(mapped) = mapped
            && fault.context(mapped).is_none()
        {
            fault = fault.with_context(mapped, value.as_str());
        }
    }
    if let Some(cause) = cause_chain(diagnostic.causes(), diagnostic.severity()) {
        fault = fault.with_cause(cause);
    }
    if let Ok(payload) = serde_json::to_string(diagnostic) {
        fault = fault.with_context(DIAGNOSTIC_CONTEXT_KEY, payload);
    }
    fault
}

fn attach_target_context(fault: Fault, target: &Target) -> Fault {
    let mut fault = match target.kind() {
        ObjectKind::Variable => fault.with_context("symbol", target.id()),
        ObjectKind::Channel => fault.with_context("channel", target.id()),
        ObjectKind::File => fault.with_context("path", target.id()),
        kind => fault.with_context("target", format!("{} {}", kind.as_str(), target.id())),
    };
    if let Some(field) = target.field() {
        fault = fault.with_context("field", field);
    }
    if let Some(source) = target.source() {
        fault = fault.with_context("location", source.to_string());
    }
    fault
}

fn cause_chain(causes: &[Cause], severity: Severity) -> Option<Fault> {
    let mut chain: Option<Fault> = None;
    for cause in causes.iter().rev() {
        let code = cause
            .code()
            .unwrap_or_else(|| FaultCode::from_const(Domain::Internal, 1));
        let mut inner = Fault::new(code, severity, cause.message());
        if let Some(target) = cause.target() {
            inner = attach_target_context(inner, target);
        }
        if let Some(next) = chain {
            inner = inner.with_cause(next);
        }
        chain = Some(inner);
    }
    chain
}

/// 取出随 [`Fault`] 传递的结构化诊断。
pub(crate) fn carried_diagnostic(fault: &Fault) -> Option<Diagnostic> {
    let payload = fault.context(DIAGNOSTIC_CONTEXT_KEY)?;
    let diagnostic: Diagnostic = serde_json::from_str(payload).ok()?;
    (diagnostic.code() == fault.code() && diagnostic.severity() == fault.severity())
        .then_some(diagnostic)
}

/// 在内部携带值损坏时重建不含该键的结构化诊断。
pub(crate) fn diagnostic_without_carry(fault: &Fault) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(fault.code(), fault.severity(), fault.message());
    if let Some(target) = fault_target(fault) {
        diagnostic = diagnostic.with_target(target);
    }
    if let Some(expected) = fault.context("expected") {
        diagnostic = diagnostic.with_expected(expected);
    }
    if let Some(actual) = fault.context("actual") {
        diagnostic = diagnostic.with_actual(actual);
    }
    if let Some(hint) = fault.hint() {
        diagnostic = diagnostic.with_suggestion(hint.to_owned());
    }
    for cause in fault.chain().skip(1) {
        let mut mapped = Cause::new(cause.message()).with_code(cause.code());
        if let Some(target) = fault_target(cause) {
            mapped = mapped.with_target(target);
        }
        diagnostic = diagnostic.with_cause(mapped);
    }
    for (key, value) in fault.context_entries() {
        if key != DIAGNOSTIC_CONTEXT_KEY {
            diagnostic = diagnostic.with_detail(DetailLevel::Summary, key, || value.to_owned());
        }
    }
    diagnostic
}

fn fault_target(fault: &Fault) -> Option<Target> {
    let symbol = fault.context("symbol");
    let channel = fault.context("channel");
    let path = fault.context("path");
    let field = fault.context("field");
    let source = fault.context("location").and_then(parse_source_location);
    let (kind, id) = if let Some(id) = symbol {
        (ObjectKind::Variable, id)
    } else if let Some(id) = channel {
        (ObjectKind::Channel, id)
    } else {
        (ObjectKind::File, path?)
    };
    let mut target = Target::new(kind, id);
    if let Some(field) = field {
        target = target.with_field(field);
    }
    if let Some(source) = source {
        target = target.with_source(source);
    }
    Some(target)
}

fn parse_source_location(text: &str) -> Option<openape_diag::SourceLocation> {
    let (line, column) = match text.split_once(':') {
        Some((line, column)) => (line.parse().ok()?, column.parse().ok()?),
        None => (text.parse().ok()?, 0),
    };
    if line == 0 {
        return None;
    }
    Some(openape_diag::SourceLocation::new(line, column, 0))
}

fn metadata_text(metadata: &MetadataMap, key: &str) -> Option<String> {
    metadata
        .get(key)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn actor_name(name: &str) -> &str {
    let trimmed = name.trim();
    if trimmed.is_empty() { "cli" } else { trimmed }
}

fn daemon_fault(message: impl ToString) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Session, 4),
        Severity::Error,
        message.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use openape_diag::{ExecutionState, RecoveryState};
    const DIAGNOSTIC_BIN_HEADER: &str = "x-openape-diagnostic-bin";
    const DIAGNOSTIC_CODE_HEADER: &str = "x-openape-code";
    const DIAGNOSTIC_SEVERITY_HEADER: &str = "x-openape-severity";
    const DIAGNOSTIC_EXECUTION_HEADER: &str = "x-openape-execution";
    const DIAGNOSTIC_RECOVERY_HEADER: &str = "x-openape-recovery";
    const DIAGNOSTIC_RETRY_HEADER: &str = "x-openape-retry";
    const DIAGNOSTIC_DETAIL_LEVEL_HEADER: &str = "x-openape-detail-level";
    const MAX_DIAGNOSTIC_METADATA_BYTES: usize = 64 * 1024;

    use std::sync::{Arc, Mutex};

    use tonic::Code;
    use tonic::metadata::{MetadataMap, MetadataValue};

    use super::*;

    #[derive(Default)]
    struct FakeLease {
        calls: Arc<Mutex<Vec<String>>>,
        acquire_error: bool,
        release_error: bool,
    }

    impl LeaseRpc for FakeLease {
        fn acquire_cli(
            &mut self,
            name: &str,
        ) -> impl Future<Output = Result<String, Fault>> + Send {
            let calls = Arc::clone(&self.calls);
            let name = name.to_owned();
            let acquire_error = self.acquire_error;
            async move {
                calls.lock().unwrap().push(format!("acquire:{name}"));
                if acquire_error {
                    Err(daemon_fault("写权已被占用"))
                } else {
                    Ok("lease-token".to_owned())
                }
            }
        }

        fn release_lease(&mut self, token: &str) -> impl Future<Output = Result<(), Fault>> + Send {
            let calls = Arc::clone(&self.calls);
            let token = token.to_owned();
            let release_error = self.release_error;
            async move {
                calls.lock().unwrap().push(format!("release:{token}"));
                if release_error {
                    return Err(daemon_fault("private-release-error"));
                }
                Ok(())
            }
        }
    }

    #[tokio::test]
    async fn releases_the_lease_after_success() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut lease = FakeLease {
            calls: Arc::clone(&calls),
            acquire_error: false,
            release_error: false,
        };

        let value = with_cli_lease(&mut lease, "writer", |token| async move {
            assert_eq!(token, "lease-token");
            Ok::<_, Fault>(42)
        })
        .await
        .expect("成功操作");

        assert_eq!(value, 42);
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "acquire:writer".to_owned(),
                "release:lease-token".to_owned()
            ]
        );
    }

    #[tokio::test]
    async fn releases_the_lease_and_keeps_the_operation_error_after_failure() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut lease = FakeLease {
            calls: Arc::clone(&calls),
            acquire_error: false,
            release_error: false,
        };

        let fault = with_cli_lease(&mut lease, "writer", |_| async {
            Err::<(), _>(daemon_fault("写入失败"))
        })
        .await
        .expect_err("操作失败应原样返回");

        assert_eq!(fault.message(), "写入失败");
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "acquire:writer".to_owned(),
                "release:lease-token".to_owned()
            ]
        );
    }

    #[tokio::test]
    async fn release_failure_preserves_primary_result_and_disables_retry() {
        for completed in [false, true] {
            let mut lease = FakeLease {
                release_error: true,
                ..Default::default()
            };
            let fault = with_cli_lease(&mut lease, "writer", |_| async {
                if completed {
                    return Ok(());
                }
                let diagnostic = Diagnostic::lease_expired(
                    FaultCode::from_const(Domain::Session, 21),
                    Severity::Error,
                    "写权到期",
                    Target::session("lease").with_field("token"),
                    "lease_expired",
                );
                Err(attach_diagnostic_fields(
                    Fault::new(
                        diagnostic.code(),
                        diagnostic.severity(),
                        diagnostic.message(),
                    ),
                    &diagnostic,
                ))
            })
            .await
            .expect_err("未确认释放");
            let diagnostic = carried_diagnostic(&fault).expect("共享诊断");
            assert_eq!(diagnostic.detail("lease_release"), Some("unconfirmed"));
            assert!(!diagnostic.auto_retry_allowed());
            assert!(!crate::output::render_fault(&fault, true).contains("private-release-error"));
            if completed {
                assert_eq!(diagnostic.execution(), ExecutionState::Succeeded);
                assert_eq!(diagnostic.detail("operation"), Some("completed"));
            } else {
                assert_eq!(diagnostic.code().get(), 4021);
                assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
                assert_eq!(diagnostic.recovery(), RecoveryState::NotRequired);
                assert_eq!(diagnostic.causes().len(), 1);
            }
        }
    }

    #[tokio::test]
    async fn acquisition_failure_never_calls_release() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut lease = FakeLease {
            calls: Arc::clone(&calls),
            acquire_error: true,
            release_error: false,
        };

        let fault = with_cli_lease(&mut lease, "writer", |_| async { Ok::<_, Fault>(()) })
            .await
            .expect_err("申请失败");

        assert!(fault.message().contains("占用"));
        assert_eq!(*calls.lock().unwrap(), vec!["acquire:writer".to_owned()]);
    }

    #[test]
    fn lease_request_carries_the_token_in_metadata() {
        let request = with_lease_metadata(Empty {}, "server-token").expect("合法令牌");
        assert!(
            request
                .metadata()
                .get(LEASE_HEADER)
                .expect("令牌")
                .is_sensitive()
        );
        assert!(!format!("{request:?}").contains("server-token"));
        assert_eq!(
            request
                .metadata()
                .get(LEASE_HEADER)
                .and_then(|value| value.to_str().ok()),
            Some("server-token")
        );
    }

    #[test]
    fn structured_status_keeps_location_without_leaking_transport_fields() {
        let diagnostic = Diagnostic::from_fault(
            &Fault::new(
                FaultCode::from_const(Domain::Session, 15),
                Severity::Error,
                "量程错误",
            )
            .with_context("symbol", "gain")
            .with_context("field", "map[1]")
            .with_context("expected", "0..100")
            .with_context("actual", "105")
            .with_hint("检查单位"),
        );
        let mut status = Status::failed_precondition("量程错误");
        status.metadata_mut().insert_bin(
            DIAGNOSTIC_BIN_HEADER,
            MetadataValue::from_bytes(&serde_json::to_vec(&diagnostic).expect("序列化")),
        );
        let fault = status_fault(status);
        assert_eq!(carried_diagnostic(&fault), Some(diagnostic));
        let json = crate::output::render_fault(&fault, true);
        assert!(!json.contains(DIAGNOSTIC_CONTEXT_KEY));
        assert!(json.contains("map[1]") && json.contains("gain"));
        for payload in [
            b"private-broken".to_vec(),
            vec![0; MAX_DIAGNOSTIC_METADATA_BYTES + 1],
        ] {
            let mut status = Status::failed_precondition("原始错误");
            status
                .metadata_mut()
                .insert_bin(DIAGNOSTIC_BIN_HEADER, MetadataValue::from_bytes(&payload));
            let fault = status_fault(status);
            assert!(fault.message().contains("原始错误"));
            assert!(!fault.message().contains("private-broken"));
            assert!(carried_diagnostic(&fault).is_none());
        }
    }

    #[test]
    fn diagnostic_headers_preserve_summary_without_binary_payload() {
        let mut status = Status::failed_precondition("[4016] 写入结果未知（先读回核对）");
        let metadata = status.metadata_mut();
        metadata.insert(DIAGNOSTIC_CODE_HEADER, MetadataValue::from_static("4016"));
        metadata.insert(
            DIAGNOSTIC_SEVERITY_HEADER,
            MetadataValue::from_static("fatal"),
        );
        metadata.insert(
            DIAGNOSTIC_EXECUTION_HEADER,
            MetadataValue::from_static("unknown"),
        );
        metadata.insert(
            DIAGNOSTIC_RECOVERY_HEADER,
            MetadataValue::from_static("unknown"),
        );
        metadata.insert(
            DIAGNOSTIC_RETRY_HEADER,
            MetadataValue::from_static("after_verification"),
        );
        metadata.insert(
            DIAGNOSTIC_DETAIL_LEVEL_HEADER,
            MetadataValue::from_static("full"),
        );

        let fault = status_fault(status);
        assert_eq!(fault.code().get(), 4016);
        assert_eq!(fault.severity(), Severity::Fatal);
        assert_eq!(fault.message(), "写入结果未知（先读回核对）");

        let diagnostic = carried_diagnostic(&fault).expect("应从摘要头重建结构化诊断");
        assert_eq!(diagnostic.code().get(), 4016);
        assert_eq!(diagnostic.severity(), Severity::Fatal);
        assert_eq!(diagnostic.execution(), ExecutionState::Unknown);
        assert_eq!(diagnostic.recovery(), RecoveryState::Unknown);
        assert_eq!(diagnostic.retry().kind(), "after_verification");
        assert_eq!(diagnostic.detail_level(), DetailLevel::Full);
        assert!(!diagnostic.auto_retry_allowed());

        let rendered = crate::output::render_fault(&fault, true);
        let json: serde_json::Value = serde_json::from_str(&rendered).expect("合法 JSON");
        assert_eq!(json["code"], 4016);
        assert_eq!(json["severity"], "fatal");
        assert_eq!(json["execution"], "unknown");
        assert_eq!(json["recovery"], "unknown");
        assert_eq!(json["retry"]["kind"], "after_verification");
        assert!(!rendered.contains(DIAGNOSTIC_CONTEXT_KEY));
    }

    #[test]
    fn conflicting_diagnostic_payload_falls_back_to_headers() {
        let payload = Diagnostic::new(
            FaultCode::from_const(Domain::Session, 16),
            Severity::Error,
            "错误载荷",
        );
        let mut status = Status::failed_precondition("[4015] 量程错误");
        status.metadata_mut().insert_bin(
            DIAGNOSTIC_BIN_HEADER,
            MetadataValue::from_bytes(&serde_json::to_vec(&payload).expect("序列化")),
        );
        let metadata = status.metadata_mut();
        metadata.insert(DIAGNOSTIC_CODE_HEADER, MetadataValue::from_static("4015"));
        metadata.insert(
            DIAGNOSTIC_SEVERITY_HEADER,
            MetadataValue::from_static("error"),
        );
        metadata.insert(
            DIAGNOSTIC_EXECUTION_HEADER,
            MetadataValue::from_static("rejected"),
        );
        metadata.insert(
            DIAGNOSTIC_RECOVERY_HEADER,
            MetadataValue::from_static("not_required"),
        );
        metadata.insert(DIAGNOSTIC_RETRY_HEADER, MetadataValue::from_static("never"));

        let fault = status_fault(status);
        assert_eq!(fault.code().get(), 4015);
        assert_eq!(fault.message(), "量程错误");
        let diagnostic = carried_diagnostic(&fault).expect("应使用一致的摘要头诊断");
        assert_eq!(diagnostic.code().get(), 4015);
        assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
        assert_eq!(diagnostic.retry().kind(), "never");
        assert_ne!(diagnostic.message(), "错误载荷");
    }

    #[test]
    fn carried_diagnostic_must_match_outer_fault_identity() {
        let payload = Diagnostic::new(
            FaultCode::from_const(Domain::Session, 16),
            Severity::Error,
            "内部诊断",
        );
        let fault = Fault::new(
            FaultCode::from_const(Domain::Session, 15),
            Severity::Fatal,
            "外层故障",
        )
        .with_context(
            DIAGNOSTIC_CONTEXT_KEY,
            serde_json::to_string(&payload).expect("序列化"),
        );

        assert!(carried_diagnostic(&fault).is_none());
    }

    #[test]
    fn partial_lease_metadata_keeps_the_only_available_detail() {
        for (key, value) in [(REASON_HEADER, "lease_held"), (ACTION_HEADER, "wait")] {
            let mut status = Status::failed_precondition("写权忙");
            status
                .metadata_mut()
                .insert(key, MetadataValue::from_static(value));
            let fault = status_fault(status);
            assert!(fault.message().contains(&format!("{key}={value}")));
        }
    }

    #[test]
    fn diagnostic_reconstruction_does_not_repeat_the_outer_fault() {
        let fault = daemon_fault("写入失败").with_cause(daemon_fault("写权过期"));
        let diagnostic = diagnostic_without_carry(&fault);
        assert_eq!(diagnostic.causes().len(), 1);
        assert_eq!(diagnostic.causes()[0].message(), "写权过期");
    }

    #[test]
    fn daemon_error_metadata_becomes_reason_and_action() {
        let mut metadata = MetadataMap::new();
        metadata.insert(REASON_HEADER, MetadataValue::from_static("lease_held"));
        metadata.insert(
            ACTION_HEADER,
            MetadataValue::from_static("wait_or_take_over"),
        );
        let status = Status::with_metadata(Code::FailedPrecondition, "写权忙", metadata);

        let fault = status_fault(status);

        assert!(fault.message().contains("x-openape-reason=lease_held"));
        assert!(
            fault
                .message()
                .contains("x-openape-action=wait_or_take_over")
        );
        assert_eq!(fault.hint(), Some("wait_or_take_over"));
    }
}
