//! 主通道控制历史只读查询。
pub use openape_history::{Stage, Terminal, TimelineStep, timeline};
pub use openape_proto::TaskEvent;
use openape_proto::{TaskQuery, task_history_client::TaskHistoryClient};
use std::time::Duration;
use tonic::{Status, transport::Endpoint};

/// 读取一个不可重放的快照页，按全局序号降序返回。
pub async fn page(port: u16, before: u64, task: String) -> Result<openape_proto::TaskPage, Status> {
    let channel = crate::history::endpoint(format!("http://127.0.0.1:{port}"))
        .map_err(|_| Status::invalid_argument("本机端口无效"))?
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .connect()
        .await
        .map_err(|_| Status::unavailable("无法连接主通道"))?;
    let page = TaskHistoryClient::new(channel)
        .list(TaskQuery { before, task })
        .await?;
    Ok(page.into_inner())
}

use openape_workbench::takeover::{
    AuditAction, AuditEntry, AuditSink, OperationId, Phase, Safety, Source,
};
pub(crate) fn action_name(action: AuditAction) -> &'static str {
    match action {
        AuditAction::Connected => "connected",
        AuditAction::Disconnected => "disconnected",
        AuditAction::Resynced => "resynced",
        AuditAction::EventGap => "event_gap",
        AuditAction::Observed => "observed",
        AuditAction::IntentShown => "intent_shown",
        AuditAction::Amended => "amended",
        AuditAction::Confirmed => "confirmed",
        AuditAction::Denied => "denied",
        AuditAction::ConfirmationInvalidated => "confirmation_invalidated",
        AuditAction::Promoted => "promoted",
        AuditAction::StepStarted => "step_started",
        AuditAction::StepFinished => "step_finished",
        AuditAction::Paused => "paused",
        AuditAction::Resumed => "resumed",
        AuditAction::Cancelled => "cancelled",
        AuditAction::StopRequested => "stop_requested",
        AuditAction::EmergencyStopped => "emergency_stopped",
        AuditAction::Stopped => "stopped",
        AuditAction::RollbackStarted => "rollback_started",
        AuditAction::RollbackFinished => "rollback_finished",
        AuditAction::Reconciled => "reconciled",
        AuditAction::UnknownResult => "unknown_result",
        AuditAction::TakenOver => "taken_over",
        AuditAction::AiAuthorized => "ai_authorized",
    }
}
pub(crate) fn source_name(source: Source) -> &'static str {
    match source {
        Source::Ai => "ai",
        Source::Human => "human",
        Source::Script => "script",
        Source::System => "system",
    }
}

use openape_history::History;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock},
};
static RUN: OnceLock<u64> = OnceLock::new();
tokio::task_local! {static PARENT:u64;}

fn task_id(id: u64) -> String {
    format!("{:016x}{id:016x}", RUN.get().copied().unwrap_or_default())
}

/// 只在已批准的调用作用域内关联 RPC，不改变凭据和操作权限。
pub async fn approved<T>(id: u64, work: impl Future<Output = T>) -> T {
    PARENT.scope(id, work).await
}

pub(crate) fn endpoint(url: String) -> Result<Endpoint, tonic::transport::Error> {
    let agent = PARENT
        .try_with(|id| format!("openape-mcp/{}", task_id(*id)))
        .unwrap_or_else(|_| "openape-desktop".to_string());
    Endpoint::from_shared(url)?.user_agent(agent)
}

#[derive(Debug)]
struct Observer {
    method: &'static str,
    writer: History,
    active: Mutex<BTreeMap<u64, (u64, u64)>>,
}

/// 订阅本进程安全状态机输出。仅持久化固定枚举、计数和编号。
pub fn observe(
    safety: &mut Safety,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    observe_method(safety, dir, "Desktop/Approval")
}

pub(crate) fn observe_method(
    safety: &mut Safety,
    dir: &std::path::Path,
    method: &'static str,
) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let seed = getrandom::u64().map_err(|_| "无法生成会话号")?;
    RUN.get_or_init(|| seed);
    let writer = History::open(dir)?;
    safety.observe_audit(Arc::new(Observer {
        method,
        writer,
        active: Mutex::default(),
    }));
    Ok(())
}

impl AuditSink for Observer {
    fn closed(&self, operation: OperationId, phase: Phase, at_ms: u64) {
        let id = operation.get();
        let Some((start, step)) = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id)
        else {
            return;
        };
        let (result, summary) = match phase {
            Phase::Succeeded => ("done", "succeeded"),
            Phase::Stopped => ("failed", "stopped"),
            Phase::Failed => ("failed", "failed"),
            Phase::Recovered => ("failed", "recovered"),
            _ => ("unknown", "unverified"),
        };
        self.writer.append(TaskEvent {
            task: task_id(id),
            source: "system".into(),
            method: self.method.into(),
            step: step + 1,
            elapsed_us: at_ms.saturating_sub(start).saturating_mul(1000),
            phase: result.into(),
            summary: summary.into(),
            unix_ms: at_ms,
            ..Default::default()
        });
    }

    fn observe(&self, entry: &AuditEntry) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let operation = entry.operation.map(|id| id.get());
        let action = action_name(entry.action);
        let mut event = TaskEvent {
            source: source_name(entry.actor.source).into(),
            method: self.method.into(),
            unix_ms: entry.at_ms,
            request: entry.seq.to_string(),
            summary: action.into(),
            ..Default::default()
        };
        if let Some(id) = operation {
            if entry.action == AuditAction::IntentShown && active.len() < 256 {
                active.insert(id, (entry.at_ms, 0));
            }
            if let Some((start, step)) = active.get_mut(&id) {
                *step += 1;
                event.task = task_id(id);
                event.elapsed_us = entry.at_ms.saturating_sub(*start).saturating_mul(1000);
                event.step = *step;
                if let Some(terminal) = terminal(entry) {
                    event.phase = terminal.into();
                    active.remove(&id);
                } else {
                    event.phase = action.into();
                }
            } else {
                event.parent = task_id(id);
            }
        }
        if event.task.is_empty() {
            event.task = task_id(u64::MAX - entry.seq);
            event.step = 1;
            event.phase = terminal(entry)
                .unwrap_or(if operation.is_some() || entry.diagnostic.is_some() {
                    "unknown"
                } else {
                    "done"
                })
                .into();
        }
        if entry.diagnostic.is_some() {
            event.diagnostic = "DESKTOP_STEP".into();
        }
        self.writer.append(event);
    }
}

fn terminal(entry: &AuditEntry) -> Option<&'static str> {
    match entry.action {
        AuditAction::Denied => "denied",
        AuditAction::Cancelled => "failed",
        _ => return None,
    }
    .into()
}

pub(crate) fn query_summary(before: u64, task: &str) -> String {
    let label = if task.is_empty() { "全部" } else { task };
    format!("共享主通道跨重启脱敏历史，最多 32 步 · 任务 {label} · 游标 {before}")
}

pub(crate) fn feed_summary(duration: Option<u8>) -> String {
    match duration {
        Some(n) => format!("持续共享协作摘要 {n} 秒 · 最近 32 条及后续事件 · 可随时停止"),
        None => "共享本次会话最近 32 条协作事件摘要（不含参数、路径或设备值）".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_workbench::takeover::{Actor, OperationId, Reconcile};

    #[tokio::test]
    async fn takeover_unrecovered_keeps_one_open_history() {
        let dir =
            std::env::temp_dir().join(format!("openape-recovery-{}", getrandom::u64().unwrap()));
        let mut s = Safety::new();
        let human = Actor::human("operator");
        s.connect(0);
        s.resync(0, 1).unwrap();
        s.authorize_ai(&human, 2).unwrap();
        observe(&mut s, &dir).unwrap();
        let id = OperationId::new(8);
        s.propose(
            crate::assist::assist_intent(
                8,
                "calibration.scalar_write",
                false,
                "sensitive".into(),
                vec![],
                Some(("kp", 1., 2.)),
            ),
            3,
        )
        .unwrap();
        s.confirm(&human, id, 4).unwrap();
        s.begin_step(id, 5).unwrap();
        s.takeover(&human, 6).unwrap();
        s.reconcile(
            &human,
            id,
            Reconcile::Unrecovered {
                items: vec!["kp".into()],
            },
            7,
        )
        .unwrap();
        s.begin_rollback(&human, id, 8).unwrap();
        s.disconnect(9);
        s.connect(10);
        s.resync(0, 11).unwrap();
        s.reconcile(&human, id, Reconcile::Recovered, 12).unwrap();
        drop(s);
        let history = History::open(&dir).unwrap();
        let events = history
            .page(TaskQuery {
                task: task_id(8),
                before: 0,
            })
            .await
            .unwrap()
            .events;
        assert_eq!(events[0].summary, "recovered");
        assert_eq!(events[0].phase, "failed");
        assert_eq!(events[0].elapsed_us, 9000);
        assert!(events.iter().any(|e| e.phase == "rollback_started"));
        assert_eq!(events.iter().filter(|e| e.phase == "reconciled").count(), 2);
        assert!(
            events
                .iter()
                .all(|e| !e.incomplete && !e.summary.contains("sensitive"))
        );
        assert!(events.windows(2).all(|w| w[0].step == w[1].step + 1));
        drop(history);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod late_observer;
