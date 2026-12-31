//! 交互租约覆盖整个 daemon，独立于写权和设备进程锁。
use crate::{
    lease::{error, holder},
    service::{AppState, OpenApeService},
};
use axum::{
    extract::{Request as HttpRequest, State},
    middleware::Next,
    response::Response as HttpResponse,
};
use openape_proto as p;
use openape_session::{
    Actor, ActorKind, DEFAULT_LEASE_TTL, LeaseState, LeaseToken, WriteLeaseBook,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use tokio::sync::{Mutex, RwLock};
use tonic::{Request, Response, Status};

mod receipts;
#[cfg(test)]
mod tests;
const HEADER: &str = "x-openape-interaction";

#[derive(Debug, Default)]
pub(crate) struct InteractionState {
    // 仅在权属切换时排空已准入的请求。心跳、状态不排队等待设备。
    flight: Arc<RwLock<()>>,
    active: Active,
    serial: std::sync::atomic::AtomicU64,
    book: Mutex<WriteLeaseBook>,
    receipts: Mutex<receipts::Receipts>,
    blocked: AtomicBool,
    // 接管登记创建与在途快照之间，失败操作可能已退出。独立记住需要人工核查的故障。
    quarantine_reason: std::sync::OnceLock<&'static str>,
    dir: Option<PathBuf>,
    journal: std::sync::Mutex<()>,
    expiry: std::sync::Mutex<Option<(String, tokio::task::AbortHandle)>>,
}

const BATCH_PATH: &str = "/openape.v1.Calibration/WriteBatch";
const CHECKED_BATCH_PATH: &str = "/openape.v1.CheckedCalibration/WriteBatch";

type Active = Arc<std::sync::Mutex<std::collections::BTreeMap<u64, Operation>>>;

#[derive(Clone, Debug)]
struct Operation {
    method: String,
    batch: Option<Arc<std::sync::Mutex<BatchState>>>,
}

#[derive(Debug, Default)]
struct BatchState {
    transaction: Option<String>,
    outcome: BatchOutcome,
}

#[derive(Debug, Default, Clone, Copy)]
enum BatchOutcome {
    #[default]
    NotDispatched,
    Unknown,
    Committed,
    FailedNoUnrestored,
    Unrestored,
}

impl BatchOutcome {
    fn label(self) -> &'static str {
        match self {
            Self::NotDispatched => "not_dispatched",
            Self::Unknown => "unknown",
            Self::Committed => "committed",
            Self::FailedNoUnrestored => "failed_no_unrestored",
            Self::Unrestored => "unrestored",
        }
    }
}

impl Operation {
    fn snapshot(&self) -> (serde_json::Value, bool) {
        let Some(batch) = &self.batch else {
            return (serde_json::Value::String(self.method.clone()), false);
        };
        let batch = batch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            serde_json::json!({"method": self.method, "transaction": batch.transaction, "outcome": batch.outcome.label()}),
            matches!(
                batch.outcome,
                BatchOutcome::Unknown | BatchOutcome::Unrestored
            ),
        )
    }
}

impl Permit {
    // 与接管快照共用短锁。设备下发前必须先能在快照中定位事务。
    pub(crate) fn begin_batch(
        &self,
        gate: &InteractionState,
        transaction: Option<&str>,
    ) -> Result<(), Status> {
        let active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        gate.check()?;
        let batch = active
            .get(&self.id)
            .and_then(|op| op.batch.as_ref())
            .ok_or_else(|| Status::internal("缺少批次准入登记"))?;
        *batch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = BatchState {
            transaction: transaction.map(str::to_owned),
            outcome: BatchOutcome::Unknown,
        };
        Ok(())
    }

    pub(crate) fn finish_batch(&self, committed: bool, unrestored: bool) {
        let active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(batch) = active.get(&self.id).and_then(|op| op.batch.as_ref()) {
            let mut state = batch
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.outcome = if unrestored {
                BatchOutcome::Unrestored
            } else if committed {
                BatchOutcome::Committed
            } else {
                BatchOutcome::FailedNoUnrestored
            };
        }
    }
}

pub(crate) struct Permit {
    _guard: tokio::sync::OwnedRwLockReadGuard<()>,
    active: Active,
    id: u64,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

impl InteractionState {
    pub(crate) fn bind(&mut self, dir: &Path) {
        self.blocked.store(
            dir.join("takeover.pending").try_exists().unwrap_or(true),
            Ordering::Release,
        );
        self.dir = Some(dir.to_owned());
    }
    /// 结果未持久化时，不能依赖仅在请求存活期间可见的在途表。
    pub(crate) fn quarantine_batch(&self, transaction: &str) {
        self.quarantine("batch_journal_failure", transaction);
    }

    pub(crate) fn quarantine_page(&self) {
        self.quarantine("page_restore_unconfirmed", "diff_pages");
    }

    fn quarantine(&self, reason: &'static str, transaction: &str) {
        use std::io::Write;
        let _ = self.quarantine_reason.set(reason);
        self.blocked.store(true, Ordering::Release);
        let Some(dir) = &self.dir else { return };
        let record = serde_json::json!({
            "reason": reason,
            "transaction": transaction,
            "outcome": "unknown",
            "requires_review": true,
        });
        // 并发接管已登记时保留原文。它持有同一批次的快照，排空后也会拒绝授予。
        let result =
            std::fs::File::create_new(dir.join("takeover.pending")).and_then(|mut file| {
                writeln!(file, "{record}")?;
                file.sync_all()
            });
        if let Err(error) = result
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            tracing::error!(%transaction, %error, "操作隔离登记未落盘，重启前须人工核查");
        }
    }

    fn cancel_expiry(&self) {
        if let Some((_, task)) = self
            .expiry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            task.abort();
        }
    }

    // 调用者持有 book 锁且已确认空闲。新申请可能比到期任务先被调度。
    fn record_expiry(&self) -> Result<(), Status> {
        let mut watch = self
            .expiry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((actor, task)) = watch.as_ref() {
            self.record("expired", actor, "", None)?;
            task.abort();
            *watch = None;
        }
        Ok(())
    }

    // 授权仍由单调时钟裁决。定时任务只负责在客户端消失后记录过期，不续租。
    fn watch_expiry(state: &Arc<AppState>, view: &openape_session::LeaseView) {
        let weak = Arc::downgrade(state);
        let actor = view.audit_label();
        let mut deadline = view.expires_at();
        state.interaction.cancel_expiry();
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep_until(deadline.into()).await;
                let Some(state) = weak.upgrade() else { break };
                let gate = &state.interaction;
                let book = gate.book.lock().await;
                match book.status(Instant::now()) {
                    LeaseState::Held(current) if current.audit_label() == actor => {
                        deadline = current.expires_at();
                    }
                    LeaseState::Free => {
                        if let Err(error) = gate.record_expiry() {
                            tracing::error!(%error, "交互到期审计未写入");
                        }
                        break;
                    }
                    LeaseState::Held(_) => break,
                }
            }
        });
        *state
            .interaction
            .expiry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((view.audit_label(), task.abort_handle()));
    }

    pub(crate) fn record(
        &self,
        action: &str,
        actor: &str,
        method: &str,
        request_id: Option<u64>,
    ) -> Result<(), Status> {
        self.record_entry(action, actor, method, request_id, None)
    }

    fn record_replay(
        &self,
        actor: &str,
        method: &str,
        request_id: u64,
        in_flight: bool,
    ) -> Result<(), Status> {
        self.record_entry(
            "replay_hit",
            actor,
            method,
            Some(request_id),
            Some(in_flight),
        )
    }

    fn record_entry(
        &self,
        action: &str,
        actor: &str,
        method: &str,
        request_id: Option<u64>,
        in_flight: Option<bool>,
    ) -> Result<(), Status> {
        use std::io::Write;
        let Some(dir) = &self.dir else { return Ok(()) };
        let _writer = self
            .journal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut entry = serde_json::json!({
            "time_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis(),
            "action": action, "actor": actor, "method": method, "request_id": request_id
        });
        if let Some(in_flight) = in_flight {
            entry["in_flight"] = serde_json::Value::Bool(in_flight);
        }
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(dir.join("interaction.jsonl"))
            .and_then(|mut file| {
                writeln!(file, "{entry}")?;
                file.sync_data()
            })
            .map_err(|_| Status::internal("无法同步交互审计，请核对状态目录"))
    }

    pub(crate) async fn actor_label<T>(
        &self,
        request: &Request<T>,
    ) -> Result<Option<String>, Status> {
        let Some(raw) = request.metadata().get(HEADER) else {
            return Ok(None);
        };
        let text = raw
            .to_str()
            .map_err(|_| Status::permission_denied("交互凭据无效"))?;
        self.check()?;
        let mut book = self.book.lock().await;
        let view = book
            .authorize(
                &LeaseToken::parse_wire(text).map_err(error)?,
                Instant::now(),
            )
            .map_err(error)?;
        Ok(Some(view.audit_label()))
    }

    pub(crate) fn check(&self) -> Result<(), Status> {
        if self.blocked.load(Ordering::Acquire) {
            return Err(Status::failed_precondition(
                "人工接管待核查，已暂停设备操作",
            ));
        }
        Ok(())
    }
    async fn admit(&self, token: Option<&str>, method: &str) -> Result<Permit, Status> {
        self.check()?;
        let permit = self.flight.clone().read_owned().await;
        self.check()?;
        let mut book = self.book.lock().await;
        let now = Instant::now();
        match token {
            Some(raw) => {
                book.authorize(&LeaseToken::parse_wire(raw).map_err(error)?, now)
                    .map_err(error)?;
            }
            None => {
                if let LeaseState::Held(view) = book.status(now) {
                    let info = holder(&view);
                    return Err(Status::permission_denied(format!(
                        "{} 正在独占操作，剩余 {} ms，请等待释放或由人工接管",
                        info.actor, info.remaining_ms
                    )));
                }
            }
        }
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.check()?;
        let id = self.serial.fetch_add(1, Ordering::Relaxed);
        active.insert(
            id,
            Operation {
                method: method.to_owned(),
                batch: (matches!(method, BATCH_PATH | CHECKED_BATCH_PATH)
                    || method == "/openape.v1.Write/DiffPages")
                    .then(Default::default),
            },
        );
        Ok(Permit {
            _guard: permit,
            active: self.active.clone(),
            id,
        })
    }
    pub(crate) async fn write_session(
        &self,
        raw: Option<&str>,
        actor: &Actor,
    ) -> Result<Option<openape_session::LeaseView>, Status> {
        self.check()?;
        let mut book = self.book.lock().await;
        self.check()?;
        let now = Instant::now();
        match raw {
            Some(raw) => {
                let view = book
                    .authorize(&LeaseToken::parse_wire(raw).map_err(error)?, now)
                    .map_err(error)?;
                if view.owner().actor() != actor {
                    return Err(Status::permission_denied("写权署名与已验证的交互会话不符"));
                }
                Ok(Some(view))
            }
            None if matches!(book.status(now), LeaseState::Free) => Ok(None),
            None => Err(Status::permission_denied("当前交互会话独占写权申请")),
        }
    }
    pub(crate) async fn script_permit(&self) -> Result<Permit, Status> {
        self.admit(None, "script").await
    }
}

fn credential(req: &Request<p::Empty>) -> Result<LeaseToken, Status> {
    let raw = req
        .metadata()
        .get(HEADER)
        .and_then(|x| x.to_str().ok())
        .ok_or_else(|| Status::permission_denied("缺少交互令牌"))?;
    LeaseToken::parse_wire(raw).map_err(error)
}

// 所有新方法默认拒绝。列出完整服务名，避免同名方法继承只读权限。
fn active(path: &str) -> Option<bool> {
    Some(match path.strip_prefix("/openape.v1.")? {
        "Session/Health"
        | "Session/GetSession"
        | "Write/ListAudit"
        | "Recording/StreamSamples"
        | "Project/ListVariables"
        | "Project/ListFaults"
        | "Metrics/GetMetrics"
        | "Catalog/ListMeasurements"
        | "Catalog/ListCharacteristics"
        | "Configuration/GetConfig"
        | "WriteLease/GetHolder"
        | "Observation/StreamMixed"
        | "Adapter/QueryCapabilities"
        | "ScriptRuntime/Inspect"
        | "Adapter/SubscribeVersioned"
        | "Telemetry/StreamValues"
        | "AdapterConfig/Check"
        | "AdapterConfig/Effective"
        | "AdapterConfig/Export"
        | "AdapterConfig/Transactions"
        | "Interaction/Acquire"
        | "Interaction/Heartbeat"
        | "Interaction/Release"
        | "Interaction/GetHolder"
        | "Interaction/TakeOver" => false,
        "Session/ListChannels"
        | "Session/ProbeChannel"
        | "Session/ReadMemory"
        | "Write/WriteMemory"
        | "Write/GetCalPage"
        | "Write/SetCalPage"
        | "Write/DiffPages"
        | "Write/Unlock"
        | "ScriptRuntime/Change"
        | "Recording/OpenRecording"
        | "ProjectLoader/LoadProject"
        | "Configuration/SetConfig"
        | "Control/ConnectEcu"
        | "Control/Disconnect"
        | "Control/SetCapture"
        | "DaqEvents/Query"
        | "DaqEvents/Switch"
        | "WriteLease/Acquire"
        | "WriteLease/TakeOver"
        | "WriteLease/Release"
        | "Calibration/WriteBatch"
        | "CheckedCalibration/WriteBatch"
        | "CalibrationView/ReadValues"
        | "CalibrationView/Prepare"
        | "AdapterConfig/Apply"
        | "AdapterConfig/Rollback"
        | "AdapterConfig/Probe" => true,
        _ => return None,
    })
}

pub(crate) async fn guard(
    State(state): State<Arc<AppState>>,
    mut req: HttpRequest,
    next: Next,
) -> HttpResponse {
    let path = req.uri().path();
    if path == "/healthz" {
        return next.run(req).await;
    }
    match active(path) {
        Some(false) => return next.run(req).await,
        None => return Status::unimplemented("未登记的方法").into_http(),
        Some(true) => {}
    }
    let raw = match req.headers().get(HEADER).map(|v| v.to_str()).transpose() {
        Ok(value) => value,
        Err(_) => return Status::permission_denied("交互凭据无效").into_http(),
    };
    let permit = match state.interaction.admit(raw, path).await {
        Ok(p) => p,
        Err(err) => {
            if let Err(error) = state.interaction.record("denied", "unverified", path, None) {
                return error.into_http();
            }
            return err.into_http();
        }
    };
    let permit = Arc::new(permit);
    if matches!(path, BATCH_PATH | CHECKED_BATCH_PATH) {
        req.extensions_mut().insert(Arc::clone(&permit));
    }
    // 客户端取消等待不应让接管与在途命令重叠。
    tokio::spawn(async move {
        let _permit = permit;
        next.run(req).await
    })
    .await
    .unwrap_or_else(|_| Status::internal("交互任务异常").into_http())
}

// gRPC 超时字段是最多八位十进制数，后接区分大小写的单位。
fn wait_budget(raw: &str) -> Result<std::time::Duration, Status> {
    use std::time::Duration;
    let invalid = || Status::invalid_argument("无效的 grpc-timeout");
    let (unit, digits) = raw.as_bytes().split_last().ok_or_else(invalid)?;
    if !(1..=8).contains(&digits.len()) || !digits.iter().all(u8::is_ascii_digit) {
        return Err(invalid());
    }
    let value = digits
        .iter()
        .fold(0u64, |n, d| n * 10 + u64::from(d - b'0'));
    let duration = match unit {
        b'H' => Duration::from_secs(value * 3600),
        b'M' => Duration::from_secs(value * 60),
        b'S' => Duration::from_secs(value),
        b'm' => Duration::from_millis(value),
        b'u' => Duration::from_micros(value),
        b'n' => Duration::from_nanos(value),
        _ => return Err(invalid()),
    };
    Ok(duration.min(DEFAULT_LEASE_TTL))
}

#[test]
fn takeover_wait_never_exceeds_rpc_or_lease() {
    use std::time::Duration;
    for (raw, duration) in [
        ("1M", DEFAULT_LEASE_TTL),
        ("99999999H", DEFAULT_LEASE_TTL),
        ("1S", Duration::from_secs(1)),
        ("3m", Duration::from_millis(3)),
        ("4u", Duration::from_micros(4)),
        ("0n", Duration::ZERO),
    ] {
        assert_eq!(wait_budget(raw).ok(), Some(duration));
    }
    for raw in ["", "n", "-1S", "123456789m", "3s", "1秒"] {
        assert!(wait_budget(raw).is_err());
    }
}

impl OpenApeService {
    async fn interaction_grant(
        &self,
        req: Request<p::ActorRequest>,
        force: bool,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        let start = tokio::time::Instant::now();
        let budget = req
            .metadata()
            .get("grpc-timeout")
            .map(|v| {
                wait_budget(
                    v.to_str()
                        .map_err(|_| Status::invalid_argument("无效的 grpc-timeout"))?,
                )
            })
            .transpose()?
            .unwrap_or(DEFAULT_LEASE_TTL);
        let deadline = start + budget;
        let expected = req
            .metadata()
            .get("x-openape-expected-session")
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()
            .map_err(|_| Status::invalid_argument("接管会话标识无效"))?;
        let req = req.into_inner();
        let actor = Actor::parse(&req.kind, req.name).map_err(error)?;
        let gate = &self.state.interaction;
        let expired = || Status::deadline_exceeded("等待在途操作超时");
        gate.check()?;
        let pending = if force {
            if actor.kind() != ActorKind::Human {
                return Err(Status::permission_denied("仅人工可接管"));
            }
            // 与发放、释放和心跳共用权属锁，不能抢占确认之后的新会话。
            let book = tokio::time::timeout_at(deadline, gate.book.lock())
                .await
                .map_err(|_| expired())?;
            if tokio::time::Instant::now() >= deadline {
                return Err(expired());
            }
            gate.check()?;
            let current = book.status(Instant::now());
            if let Some(expected) = expected
                && !matches!(&current, LeaseState::Held(view) if view.owner().session_id().to_wire() == expected)
            {
                return Err(Status::aborted("持有者已变化，请刷新后重新确认"));
            }
            let path = gate
                .dir
                .as_ref()
                .ok_or_else(|| Status::failed_precondition("接管需要状态目录"))?
                .join("takeover.pending");
            let mut file = std::fs::File::create_new(&path)
                .map_err(|_| Status::failed_precondition("无法登记接管"))?;
            use std::io::Write;
            let operations = {
                let active = gate
                    .active
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                gate.blocked.store(true, Ordering::Release);
                active.clone()
            };
            drop(book);
            let record = serde_json::json!({
                "instance": self.state.sources.instance().to_string(),
                "sources": self.state.sources.sources().iter().map(ToString::to_string).collect::<Vec<_>>(),
                "human": actor.name(),
                "previous": match current { LeaseState::Held(v) => Some(v.audit_label()), LeaseState::Free => None },
                "operations": operations.iter().map(|(id, op)| (id.to_string(), op.snapshot().0)).collect::<serde_json::Map<_, _>>(),
            });
            writeln!(file, "{record}")
                .and_then(|()| file.sync_all())
                .map_err(|_| Status::internal("接管记录未同步"))?;
            Some((path, operations, record))
        } else {
            None
        };
        let _exclusive = tokio::time::timeout_at(deadline, gate.flight.write())
            .await
            .map_err(|_| expired())?;
        if !force {
            gate.check()?;
        }
        // 换代后到关闭登记之间不能再有异步取消点。
        let mut receipts = tokio::time::timeout_at(deadline, gate.receipts.lock())
            .await
            .map_err(|_| expired())?;
        let mut writes = tokio::time::timeout_at(deadline, self.state.leases.lock())
            .await
            .map_err(|_| expired())?;
        let mut book = tokio::time::timeout_at(deadline, gate.book.lock())
            .await
            .map_err(|_| expired())?;
        if tokio::time::Instant::now() >= deadline {
            return Err(expired());
        }
        if !force {
            gate.check()?;
        }
        let now = Instant::now();
        let (grant, pending_path) = if let Some((path, operations, mut record)) = pending {
            let pending_record =
                std::fs::read(&path).map_err(|_| Status::internal("接管记录不可读"))?;
            if pending_record != format!("{record}\n").as_bytes() {
                return Err(Status::failed_precondition("接管登记已变化，须人工核查"));
            }
            let mut review = false;
            if let Some(reason) = gate.quarantine_reason.get() {
                record["quarantine_reason"] = (*reason).into();
                review = true;
            }
            for (id, op) in operations {
                let (final_state, unresolved) = op.snapshot();
                review |= unresolved;
                record["operations"][id.to_string()] = final_state;
            }
            record["requires_review"] = review.into();
            let audit = path.with_file_name("takeover.jsonl");
            use std::io::Write;
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(audit)
                .and_then(|mut file| {
                    writeln!(file, "{record}")?;
                    file.sync_all()
                })
                .map_err(|_| Status::internal("接管审计未同步"))?;
            if review {
                return Err(Status::failed_precondition(
                    "在途批次未核清，保留接管登记，请核对读回与审计",
                ));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(expired());
            }
            let now = Instant::now();
            if matches!(book.status(now), LeaseState::Free) {
                gate.record_expiry()?;
            }
            let grant = book.take_over(actor, now).map_err(error)?;
            gate.cancel_expiry();
            *writes = WriteLeaseBook::default();
            (grant, Some(path))
        } else {
            if matches!(writes.status(now), LeaseState::Held(_)) {
                return Err(Status::failed_precondition("请先释放现有 ECU 写权"));
            }
            if matches!(book.status(now), LeaseState::Free) {
                gate.record_expiry()?;
            }
            (book.acquire(actor, now).map_err(error)?, None)
        };
        *receipts = Default::default();
        drop(receipts);
        if let Err(status) = gate.record(
            if force { "takeover" } else { "acquire" },
            &grant.view().audit_label(),
            "",
            None,
        ) {
            let _ = book.release(grant.token(), Instant::now());
            return Err(status);
        }
        if let Some(path) = pending_path {
            if std::fs::remove_file(path).is_err() {
                let _ = book.release(grant.token(), Instant::now());
                return Err(Status::internal("接管记录未闭合"));
            }
            gate.blocked.store(false, Ordering::Release);
        }
        InteractionState::watch_expiry(&self.state, grant.view());
        tracing::info!(actor=%grant.view().audit_label(),force,"获得独占交互权");
        Ok(Response::new(p::LeaseGrant {
            token: grant.token().to_wire(),
            holder: Some(holder(grant.view())),
        }))
    }
}

#[tonic::async_trait]
impl p::interaction_server::Interaction for OpenApeService {
    async fn acquire(
        &self,
        req: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        self.interaction_grant(req, false).await
    }
    async fn take_over(
        &self,
        req: Request<p::ActorRequest>,
    ) -> Result<Response<p::LeaseGrant>, Status> {
        self.interaction_grant(req, true).await
    }
    async fn heartbeat(&self, req: Request<p::Empty>) -> Result<Response<p::LeaseHolder>, Status> {
        let gate = &self.state.interaction;
        gate.check()?;
        let mut book = gate.book.lock().await;
        gate.check()?;
        let view = book
            .renew(&credential(&req)?, Instant::now())
            .map_err(error)?;
        Ok(Response::new(holder(&view)))
    }
    async fn release(&self, req: Request<p::Empty>) -> Result<Response<p::Empty>, Status> {
        let token = credential(&req)?;
        let gate = &self.state.interaction;
        let _exclusive = gate.flight.write().await;
        let mut writes = self.state.leases.lock().await;
        let mut book = gate.book.lock().await;
        gate.check()?;
        let actor = book.release(&token, Instant::now()).map_err(error)?;
        *writes = WriteLeaseBook::default();
        gate.cancel_expiry();
        gate.record("release", &actor.audit_label(), "", None)?;
        tracing::info!(actor=%actor.audit_label(),"释放独占交互权");
        Ok(Response::new(p::Empty {}))
    }
    async fn get_holder(&self, _: Request<p::Empty>) -> Result<Response<p::LeaseHolder>, Status> {
        let gate = &self.state.interaction;
        gate.check()?;
        Ok(Response::new(
            match gate.book.lock().await.status(Instant::now()) {
                LeaseState::Free => p::LeaseHolder::default(),
                LeaseState::Held(view) => holder(&view),
            },
        ))
    }
}

#[test]
fn every_rpc_has_an_explicit_policy() {
    let mut service = "";
    for line in include_str!("../../proto/proto/openape/v1/openape.proto")
        .lines()
        .map(str::trim)
    {
        if let Some(rest) = line.strip_prefix("service ") {
            service = rest.split_whitespace().next().unwrap_or_default();
        }
        if let Some(rest) = line.strip_prefix("rpc ") {
            let name = rest.split('(').next().unwrap_or_default();
            let path = format!("/openape.v1.{service}/{name}");
            assert!(active(&path).is_some(), "{path}");
        }
    }
    assert!(active("/openape.v1.New/Health").is_none());
}

#[tokio::test]
#[allow(clippy::expect_used)]
async fn timed_out_takeover_stays_blocked_after_completion_and_restart() {
    use std::time::Duration;
    let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    let dir = std::env::temp_dir().join(format!("openape-pending-{}", state.instance()));
    std::fs::create_dir(&dir).expect("独占目录");
    state.interaction.bind(&dir);
    let state = Arc::new(state);
    let service = OpenApeService::new(state.clone());
    let permit = state
        .interaction
        .admit(None, "test-operation")
        .await
        .expect("已在途");
    let mut request = Request::new(p::ActorRequest {
        kind: "human".into(),
        name: "operator".into(),
    });
    request.set_timeout(Duration::from_millis(250));
    let err = tokio::time::timeout(
        Duration::from_secs(3),
        service.interaction_grant(request, true),
    )
    .await
    .expect("遵守较短的 RPC 期限")
    .expect_err("仍有在途命令");
    assert_eq!(err.code(), tonic::Code::DeadlineExceeded);
    let pending = std::fs::read_to_string(dir.join("takeover.pending")).expect("保留登记");
    assert!(pending.contains("test-operation"));
    drop(permit);
    assert!(state.interaction.admit(None, "late").await.is_err());
    assert!(matches!(
        state.interaction.book.lock().await.status(Instant::now()),
        LeaseState::Free
    ));
    let mut restarted = InteractionState::default();
    restarted.bind(&dir);
    assert!(restarted.admit(None, "restart").await.is_err());
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test]
#[allow(clippy::expect_used)]
async fn takeover_keeps_unconfirmed_batches_quarantined() {
    use std::time::Duration;
    for outcome in ["unknown", "unrestored", "changed", "page_failure"] {
        let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
        let dir =
            std::env::temp_dir().join(format!("openape-review-{outcome}-{}", state.instance()));
        std::fs::create_dir(&dir).expect("独占目录");
        state.interaction.bind(&dir);
        let state = Arc::new(state);
        let service = OpenApeService::new(state.clone());
        let gate = &state.interaction;
        let permit = gate.admit(None, BATCH_PATH).await.expect("批次准入");
        permit
            .begin_batch(gate, Some("write-42"))
            .expect("开始批写");
        let request = Request::new(p::ActorRequest {
            kind: "human".into(),
            name: "operator".into(),
        });
        let pending = dir.join("takeover.pending");
        let finish = async {
            while !gate.blocked.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
            assert!(
                std::fs::read_to_string(&pending)
                    .expect("待核查登记")
                    .contains("write-42")
            );
            match outcome {
                "changed" => {
                    std::fs::write(&pending, "replacement").expect("替换登记");
                    permit.finish_batch(true, false);
                }
                "page_failure" => {
                    gate.quarantine_page();
                    permit.finish_batch(true, false);
                }
                "unrestored" => permit.finish_batch(false, true),
                _ => {}
            }
            drop(permit);
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(service.interaction_grant(request, true), finish)
        })
        .await
        .expect("接管不死锁");
        assert_eq!(
            result.expect_err("禁止交接").code(),
            tonic::Code::FailedPrecondition
        );
        assert!(pending.exists());
        assert!(gate.admit(None, BATCH_PATH).await.is_err());
        assert!(matches!(
            gate.book.lock().await.status(Instant::now()),
            LeaseState::Free
        ));
        if outcome != "changed" {
            let audit: serde_json::Value = serde_json::from_slice(
                &std::fs::read(dir.join("takeover.jsonl")).expect("核查审计"),
            )
            .expect("解析核查记录");
            assert_eq!(audit["requires_review"], true);
            assert_eq!(audit["operations"]["0"]["transaction"], "write-42");
            if outcome == "page_failure" {
                assert_eq!(audit["quarantine_reason"], "page_restore_unconfirmed");
                assert_eq!(audit["operations"]["0"]["outcome"], "committed");
            } else {
                assert_eq!(audit["operations"]["0"]["outcome"], outcome);
            }
        }
        std::fs::remove_dir_all(dir).expect("清理");
    }
}
