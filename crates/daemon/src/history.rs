//! 仅跟踪控制请求，不复制消息参数、凭据、操作人或原始返回值。
#[cfg(test)]
mod tests;
pub(crate) use openape_history::History;
use openape_proto::{self as proto, valid_task_id as valid_id};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use tonic::{Request, Response, Status};
#[tonic::async_trait]
impl proto::task_history_server::TaskHistory for crate::service::OpenApeService {
    async fn list(
        &self,
        request: Request<proto::TaskQuery>,
    ) -> Result<Response<proto::TaskPage>, Status> {
        let history = self
            .state
            .history
            .as_ref()
            .ok_or_else(|| Status::unavailable("任务历史未启用"))?;
        history.page(request.into_inner()).await.map(Response::new)
    }
}

#[derive(Clone)]
pub(crate) struct Trace(Arc<TraceState>);
struct TraceState {
    history: History,
    start: Instant,
    current: std::sync::Mutex<proto::TaskEvent>,
    failed: AtomicBool,
    finished: AtomicBool,
}

impl Trace {
    fn start(history: &History, mut event: proto::TaskEvent) -> Option<Self> {
        let mut bytes = [0_u8; 16];
        if getrandom::fill(&mut bytes).is_err() {
            tracing::error!("无法生成任务号");
            return None;
        }
        event.task = format!("{:032x}", u128::from_le_bytes(bytes));
        let trace = Self(Arc::new(TraceState {
            history: history.clone(),
            start: Instant::now(),
            current: std::sync::Mutex::new(event),
            failed: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        }));
        Some(trace)
    }

    pub(crate) fn step(&self, phase: &'static str, summary: impl Into<String>) {
        self.emit(phase, summary.into(), None, None);
    }

    fn emit(
        &self,
        phase: &'static str,
        summary: String,
        transaction: Option<&str>,
        diagnostic: Option<&str>,
    ) {
        let mut e = self
            .0
            .current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        e.phase = phase.into();
        e.summary = summary;
        e.step += 1;
        e.elapsed_us = u64::try_from(self.0.start.elapsed().as_micros()).unwrap_or(u64::MAX);
        e.unix_ms = openape_cal_core::Timestamp::now().unix_ms();
        if let Some(tx) = transaction {
            e.transaction = tx.into();
        }
        if let Some(code) = diagnostic {
            e.diagnostic = code.into();
        }
        self.0.history.append(e.clone());
    }

    pub(crate) fn batch(&self, transaction: Option<&str>, items: usize) {
        self.emit("execute", format!("items={items}"), transaction, None);
    }

    // 首次执行和从缓存取回的结构化失败都要关联同一事务，重试不重复标记执行。
    pub(crate) fn batch_output(
        &self,
        transaction: &str,
        committed: bool,
        written: usize,
        recovered: usize,
        unresolved: usize,
    ) {
        self.0.failed.store(!committed, Ordering::Relaxed);
        self.emit(
            "output",
            format!("committed={committed} written={written} recovered={recovered} unresolved={unresolved}"),
            Some(transaction),
            None,
        );
    }

    pub(crate) fn batch_failed(&self, restored: usize, unrestored: usize, code: Option<String>) {
        self.0.failed.store(true, Ordering::Relaxed);
        self.emit(
            "rollback",
            format!("recovered={restored} unresolved={unrestored}"),
            None,
            code.as_deref(),
        );
    }
}

tokio::task_local! { static CURRENT: Trace; }
pub(crate) fn current() -> Option<Trace> {
    CURRENT.try_with(Clone::clone).ok()
}
/// 在创建子任务时捕获当前跟踪上下文，终态仍由持有 RPC 的任务记录。
pub(crate) fn inherit<T>(work: impl Future<Output = T>) -> impl Future<Output = T> {
    let trace = current();
    async move {
        match trace {
            Some(trace) => CURRENT.scope(trace, work).await,
            None => work.await,
        }
    }
}

pub(crate) fn step(phase: &'static str, summary: impl Into<String>) {
    if let Some(trace) = current() {
        trace.step(phase, summary);
    }
}

/// gRPC 成功也可能返回业务拒绝。仅接收调用点给出的固定摘要及公开诊断码。
pub(crate) fn outcome(ok: bool, summary: String, diagnostic: Option<&str>) {
    if let Some(trace) = current() {
        if !ok {
            trace.0.failed.store(true, Ordering::Relaxed);
        }
        trace.emit("output", summary, None, diagnostic);
    }
}

fn identity(headers: &axum::http::HeaderMap) -> proto::TaskEvent {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    };
    let source = match header("user-agent").split_whitespace().next() {
        Some("openape-cli") => "cli",
        Some("openape-desktop") => "desktop",
        Some(tag) if tag.starts_with("openape-mcp/") => "mcp",
        Some("openape-mcp") => "mcp",
        _ if headers.contains_key("x-grpc-web") => "web",
        _ => "rpc",
    };
    let parent = header("user-agent")
        .split_whitespace()
        .next()
        .and_then(|s| s.strip_prefix("openape-mcp/"))
        .unwrap_or_default();
    proto::TaskEvent {
        source: source.into(),
        parent: if valid_id(parent) {
            parent.to_owned()
        } else {
            String::new()
        },
        request: header("x-openape-request-id")
            .parse::<u64>()
            .map(|i| i.to_string())
            .unwrap_or_default(),
        ..Default::default()
    }
}

/// 只记录已登记的控制方法。来源标记仅用于排查，永不作为授权依据。
pub(crate) async fn rpc(
    history: Option<&History>,
    method: &str,
    headers: &axum::http::HeaderMap,
    work: impl Future<Output = axum::response::Response>,
) -> axum::response::Response {
    let Some(history) = history else {
        return work.await;
    };
    let event = proto::TaskEvent {
        method: method.to_owned(),
        ..identity(headers)
    };
    let Some(trace) = Trace::start(history, event) else {
        return work.await;
    };
    trace.step("received", "rpc");
    let response = CURRENT.scope(trace.clone(), work).await;
    finish_rpc(&trace, &response);
    response
}

// 先由已准入的独立任务收尾。排队拒绝或任务异常时由请求侧兜底。
fn finish_rpc(trace: &Trace, response: &axum::response::Response) {
    if trace.0.finished.swap(true, Ordering::AcqRel) {
        return;
    }
    let headers = response.headers();
    let status = headers
        .get("grpc-status")
        .and_then(|v| v.to_str().ok()?.parse::<u32>().ok())
        .unwrap_or(0);
    let code = headers
        .get(openape_diag::DIAGNOSTIC_CODE_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|s| s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    let phase = match status {
        7 | 16 => "denied",
        0 if response.status().is_success()
            && !trace.0.failed.load(Ordering::Relaxed)
            && code.is_none() =>
        {
            "done"
        }
        _ => "failed",
    };
    trace.emit(phase, format!("grpc={status}"), None, code);
}

pub(crate) async fn script(
    history: Option<&History>,
    generation: u64,
    intent_id: u32,
    bytes: usize,
    work: impl Future<Output = crate::script::IntentOutcome>,
) -> crate::script::IntentOutcome {
    use crate::script::IntentOutcome;
    let Some(trace) = history.and_then(|h| {
        Trace::start(
            h,
            proto::TaskEvent {
                method: "Script/Intent".into(),
                source: "script".into(),
                request: intent_id.to_string(),
                ..Default::default()
            },
        )
    }) else {
        return work.await;
    };
    trace.step("parsed", format!("generation={generation} bytes={bytes}"));
    let outcome = CURRENT.scope(trace.clone(), work).await;
    let (phase, code) = match &outcome {
        IntentOutcome::Executed { bytes, .. } => {
            trace.step("readback", format!("bytes={bytes} audited"));
            ("done", None)
        }
        IntentOutcome::Rejected { code, .. } => ("denied", Some(*code)),
        IntentOutcome::Unconfirmed { .. } => ("unknown", None),
    };
    trace.emit(phase, outcome.label().to_string(), None, code);
    outcome
}

pub(crate) async fn run_admitted(
    trace: Option<Trace>,
    work: impl Future<Output = axum::response::Response>,
) -> axum::response::Response {
    if let Some(trace) = trace {
        let response = CURRENT
            .scope(trace.clone(), async {
                step("dispatch", "rpc");
                work.await
            })
            .await;
        finish_rpc(&trace, &response);
        response
    } else {
        work.await
    }
}
