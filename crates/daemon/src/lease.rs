//! 写权只验证服务端签发的凭据。署名用于审计，网关独立授权接管方法。
use crate::service::OpenApeService;
use openape_diag::{Diagnostic, ExecutionState, RetryCondition, Target};
use openape_proto as p;
use openape_session::{
    Actor, ActorKind, LeaseError, LeaseErrorCode, LeaseState, LeaseToken, LeaseView, WriteLeaseBook,
};
use std::time::Instant;
use tonic::{Code, Request, Response, Status};

fn denied(code: Code, message: &str, reason: &'static str, action: &'static str) -> Status {
    let mut status = Status::new(code, message);
    status.metadata_mut().insert(
        "x-openape-reason",
        tonic::metadata::MetadataValue::from_static(reason),
    );
    status.metadata_mut().insert(
        "x-openape-action",
        tonic::metadata::MetadataValue::from_static(action),
    );
    status
}

pub(crate) fn error(e: LeaseError) -> Status {
    let code = match e.code() {
        LeaseErrorCode::Held => Code::AlreadyExists,
        LeaseErrorCode::InvalidActor => Code::InvalidArgument,
        LeaseErrorCode::EntropyUnavailable => Code::Unavailable,
        _ => Code::PermissionDenied,
    };
    let mut status = denied(
        code,
        e.message(),
        e.code().as_str(),
        e.next_action().as_str(),
    );
    // 交互与写权共用租约簿。只携带公开原因，不回传凭据或原始请求。
    let fault = e.to_fault();
    let field = match e.code() {
        LeaseErrorCode::InvalidActor => "actor",
        LeaseErrorCode::InvalidTtl => "ttl",
        LeaseErrorCode::EntropyUnavailable | LeaseErrorCode::Held => "lease",
        _ => "token",
    };
    let diagnostic = if e.code() == LeaseErrorCode::Expired {
        Diagnostic::lease_expired(
            fault.code(),
            fault.severity(),
            fault.message(),
            Target::session("lease").with_field("token"),
            e.code().as_str(),
        )
    } else {
        Diagnostic::new(fault.code(), fault.severity(), fault.message())
            .with_target(Target::session("lease").with_field(field))
            .with_actual(e.code().as_str())
            .with_execution(ExecutionState::Rejected)
            .with_suggestion(fault.hint().unwrap_or(e.next_action().as_str()))
            .with_retry(RetryCondition::after_condition(e.next_action().as_str()))
    };
    crate::service::attach_diagnostic_metadata(&mut status, &diagnostic, true);
    status
}

pub(crate) fn token<T>(request: &Request<T>) -> Result<LeaseToken, Status> {
    let raw = request
        .metadata()
        .get("x-openape-lease")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            denied(
                Code::PermissionDenied,
                "请先申请写权",
                "lease_required",
                "acquire_lease",
            )
        })?;
    LeaseToken::parse_wire(raw).map_err(error)
}

pub(crate) fn holder(view: &LeaseView) -> p::LeaseHolder {
    p::LeaseHolder {
        actor: view.audit_label(),
        remaining_ms: u64::try_from(
            view.expires_at()
                .saturating_duration_since(Instant::now())
                .as_millis(),
        )
        .unwrap_or(u64::MAX),
    }
}

/// 只有持有服务端租约簿锁并通过令牌校验的事务才可生成写入上下文。
#[derive(Debug)]
pub(crate) struct AuthorizedWrite<'a> {
    book: tokio::sync::MutexGuard<'a, WriteLeaseBook>,
    token: LeaseToken,
    view: LeaseView,
}

// 只在首次可能改变设备时挂起。任务被取消也必须先闭锁，再释放持有的写权锁。
pub(crate) struct PendingWrite<'a> {
    gate: &'a crate::interaction::InteractionState,
    origin: &'static str,
    dispatched: bool,
}

impl<'a> PendingWrite<'a> {
    pub(crate) fn page(gate: &'a crate::interaction::InteractionState) -> Self {
        Self {
            gate,
            origin: "set_cal_page",
            dispatched: true,
        }
    }

    pub(crate) fn verified(mut self) {
        self.dispatched = false;
    }
}

impl Drop for PendingWrite<'_> {
    fn drop(&mut self) {
        if self.dispatched {
            self.gate.quarantine_single(self.origin);
        }
    }
}

impl AuthorizedWrite<'_> {
    pub(crate) async fn write_one(
        &self,
        gate: &crate::interaction::InteractionState,
        session: &mut openape_session::Session,
        target: &openape_cal_core::Variable,
        bytes: &[u8],
        context: &openape_session::WriteContext,
        origin: &'static str,
    ) -> Result<openape_session::write::Written, openape_diag::Fault> {
        let mut pending = PendingWrite {
            gate,
            origin,
            dispatched: false,
        };
        let receipt = session
            .write_one_observed(target, bytes, &self.context(context), || {
                pending.dispatched = true;
            })
            .await?;
        pending.verified();
        Ok(receipt)
    }

    pub(crate) fn context(
        &self,
        base: &openape_session::WriteContext,
    ) -> openape_session::WriteContext {
        base.with_lease(&self.view)
    }

    pub(crate) fn actor(&self) -> String {
        self.view.audit_label()
    }

    pub(crate) fn recheck(&mut self) -> Result<(), Status> {
        self.book
            .authorize(&self.token, Instant::now())
            .map_err(error)?;
        Ok(())
    }
}

impl OpenApeService {
    pub(crate) async fn authorize(&self, token: LeaseToken) -> Result<AuthorizedWrite<'_>, Status> {
        let mut book = self.state.leases.lock().await;
        self.state.interaction.check_write()?;
        let view = book.authorize(&token, Instant::now()).map_err(error)?;
        Ok(AuthorizedWrite { book, token, view })
    }
    async fn grant(
        &self,
        request: Request<p::ActorRequest>,
        take_over: bool,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        let interaction = request
            .metadata()
            .get("x-openape-interaction")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let req = request.into_inner();
        let actor = Actor::parse(&req.kind, req.name).map_err(error)?;
        if take_over && actor.kind() != ActorKind::Human {
            return Err(denied(
                Code::PermissionDenied,
                "自动客户端不能强制接管",
                "manual_takeover_only",
                "wait_for_release",
            ));
        }
        let link = self.state.link().await;
        if link.info().is_none() {
            return Err(denied(
                Code::FailedPrecondition,
                "请先连接 ECU",
                "not_connected",
                "connect",
            ));
        }
        let mut book = self.state.leases.lock().await;
        self.state.interaction.check_write()?;
        let session = self
            .state
            .interaction
            .write_session(interaction.as_deref(), &actor)
            .await?;
        let now = Instant::now();
        let mut grant = if take_over {
            book.take_over(actor, now)
        } else {
            book.acquire(actor, now)
        }
        .map_err(error)?;
        if let Some(session) = session {
            book.bind_interaction(&mut grant, &session).map_err(error)?;
        }
        Ok(Response::new(p::LeaseGrant {
            token: grant.token().to_wire(),
            holder: Some(holder(grant.view())),
        }))
    }
}

#[tonic::async_trait]
impl p::write_lease_server::WriteLease for OpenApeService {
    async fn acquire(
        &self,
        request: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        self.grant(request, false).await
    }
    async fn take_over(
        &self,
        request: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        self.grant(request, true).await
    }
    async fn release(&self, request: Request<p::Empty>) -> Result<Response<p::Empty>, Status> {
        let token = token(&request)?;
        self.state
            .leases
            .lock()
            .await
            .release(&token, Instant::now())
            .map_err(error)?;
        Ok(Response::new(p::Empty {}))
    }
    async fn get_holder(&self, _: Request<p::Empty>) -> Result<Response<p::LeaseHolder>, Status> {
        let book = self.state.leases.lock().await;
        Ok(Response::new(match book.status(Instant::now()) {
            LeaseState::Free => p::LeaseHolder::default(),
            LeaseState::Held(view) => holder(&view),
        }))
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use openape_diag::{Diagnostic, ExecutionState};

    use super::*;

    fn status_diagnostic(status: &Status) -> Diagnostic {
        let metadata = status.metadata();
        let payload = metadata
            .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
            .and_then(|value| value.to_bytes().ok());
        openape_diag::decode_diagnostic(status.message(), payload.as_deref(), |key| {
            metadata.get(key)?.to_str().ok()
        })
        .expect("租约诊断应可严格解码")
    }

    #[test]
    fn expired_token_requires_a_new_grant_without_automatic_retry() {
        let mut book = WriteLeaseBook::default();
        let actor = Actor::new(ActorKind::Human, "desktop").unwrap();
        let grant = book.acquire(actor, Instant::now()).unwrap();
        let expired = book
            .authorize(grant.token(), grant.expires_at())
            .unwrap_err();
        assert_eq!(expired.code(), LeaseErrorCode::Expired);
        let diagnostic = status_diagnostic(&error(expired));
        assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
        assert_eq!(diagnostic.actual().unwrap().to_string(), "lease_expired");
        assert!(diagnostic.expected().is_some());
        assert!(!diagnostic.auto_retry_allowed());
    }

    #[test]
    fn malformed_token_is_rejected_without_claiming_lease_expiry() {
        let lease_error = LeaseToken::parse_wire("bad").expect_err("非法令牌应被拒绝");
        assert_eq!(lease_error.code(), LeaseErrorCode::MalformedToken);
        let status = error(lease_error);
        assert_eq!(status.code(), Code::PermissionDenied);
        assert_eq!(
            status
                .metadata()
                .get("x-openape-reason")
                .and_then(|value| value.to_str().ok()),
            Some("lease_malformed_token")
        );
        let diagnostic = status_diagnostic(&status);
        assert_eq!(diagnostic.code().get(), 4023);
        assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
        assert_eq!(
            diagnostic.actual().map(ToString::to_string).as_deref(),
            Some("lease_malformed_token")
        );
        assert_eq!(diagnostic.retry().kind(), "after_condition");
        assert!(!diagnostic.auto_retry_allowed());
    }
}
