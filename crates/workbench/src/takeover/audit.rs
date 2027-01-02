//! 只记录调用方提供的快照，不读取或改变安全状态。
use super::{Actor, DataKey, Intent, OperationId, Progress, TaskId};

/// 审计动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditAction {
    /// 观察界面已连接。
    Connected,
    /// 观察界面断开。
    Disconnected,
    /// 已同步快照与历史。
    Resynced,
    /// 观察流缺口。
    EventGap,
    /// 收到共享操作事件。
    Observed,
    /// 操作意图已展示。
    IntentShown,
    /// 意图目标或参数已修订，确认失效。
    Amended,
    /// 人工已确认。
    Confirmed,
    /// 人工已拒绝。
    Denied,
    /// 已确认操作因上下文变化失效。
    ConfirmationInvalidated,
    /// 排队操作进入当前槽位。
    Promoted,
    /// 步骤开始。
    StepStarted,
    /// 步骤结束。
    StepFinished,
    /// 已暂停。
    Paused,
    /// 已恢复执行。
    Resumed,
    /// 操作已取消或排队命令失效。
    Cancelled,
    /// 已请求停止在途步骤。
    StopRequested,
    /// 紧急停止已触发。
    EmergencyStopped,
    /// 操作已停止。
    Stopped,
    /// 回滚开始。
    RollbackStarted,
    /// 回滚结束。
    RollbackFinished,
    /// 在途或未知结果已对账。
    Reconciled,
    /// 结果未知需要核对。
    UnknownResult,
    /// 人工已接管。
    TakenOver,
    /// 人工已授权恢复 AI。
    AiAuthorized,
}

/// 追加式审计记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEntry {
    /// 审计序号，从 1 单调递增。
    pub seq: u64,
    /// 动作时刻，毫秒。
    pub at_ms: u64,
    /// 动作类型。
    pub action: AuditAction,
    /// 关联任务。
    pub task: Option<TaskId>,
    /// 关联操作。
    pub operation: Option<OperationId>,
    /// 执行动作的操作者。
    pub actor: Actor,
    /// 稳定能力 ID。
    pub capability: String,
    /// 目标通道。
    pub channel: String,
    /// 脱敏参数摘要。
    pub summary: String,
    /// 关联目标，用于定位与差异回溯。
    pub targets: Vec<DataKey>,
    /// 动作说明。
    pub detail: String,
    /// 事件或动作进度。
    pub progress: Option<Progress>,
    /// 结果摘要。
    pub result: Option<String>,
    /// 诊断或异常说明。
    pub diagnostic: Option<String>,
}

#[derive(Clone)]
pub(super) struct OpMeta {
    pub(super) task: TaskId,
    pub(super) operation: OperationId,
    pub(super) capability: String,
    pub(super) channel: String,
    pub(super) summary: String,
    pub(super) targets: Vec<DataKey>,
}

impl OpMeta {
    pub(super) fn from_intent(intent: &Intent) -> Self {
        Self {
            task: intent.task,
            operation: intent.operation,
            capability: intent.capability.clone(),
            channel: intent.channel.clone(),
            summary: intent.summary.clone(),
            targets: intent
                .targets
                .iter()
                .map(|target| target.key.clone())
                .collect(),
        }
    }
}

/// 旁路接收已生成的审计快照。实现不能阻塞或改变操作权限。
pub trait AuditSink: std::fmt::Debug + Send + Sync {
    /// 接受一次已追加事件，不能用它驱动设备操作。
    fn observe(&self, entry: &AuditEntry);
    /// 当前操作真正离开在途状态。失败后还需对账时不会提前通知。
    fn closed(&self, _id: OperationId, _phase: super::Phase, _at_ms: u64) {}
}

#[derive(Debug, Default)]
pub(super) struct AuditLog {
    pub(super) sink: Option<std::sync::Arc<dyn AuditSink>>,
    entries: Vec<AuditEntry>,
}

// 副本用于推演与只读快照，不得把模拟审批提交到实际时间线。
impl Clone for AuditLog {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            sink: None,
        }
    }
}
impl AuditLog {
    pub(super) fn entries(&self) -> &[AuditEntry] {
        &self.entries
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_audit(
        &mut self,
        at_ms: u64,
        action: AuditAction,
        actor: Actor,
        meta: Option<&OpMeta>,
        detail: impl Into<String>,
        result: Option<String>,
        diagnostic: Option<String>,
    ) {
        self.push_audit_progress(at_ms, action, actor, meta, detail, None, result, diagnostic);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_audit_progress(
        &mut self,
        at_ms: u64,
        action: AuditAction,
        actor: Actor,
        meta: Option<&OpMeta>,
        detail: impl Into<String>,
        progress: Option<Progress>,
        result: Option<String>,
        diagnostic: Option<String>,
    ) {
        let (task, operation, capability, channel, summary, targets) = match meta {
            Some(meta) => (
                Some(meta.task),
                Some(meta.operation),
                meta.capability.clone(),
                meta.channel.clone(),
                meta.summary.clone(),
                meta.targets.clone(),
            ),
            None => (
                None,
                None,
                String::new(),
                String::new(),
                String::new(),
                Vec::new(),
            ),
        };
        let entry = AuditEntry {
            seq: self.entries.len() as u64 + 1,
            at_ms,
            action,
            task,
            operation,
            actor,
            capability,
            channel,
            summary,
            targets,
            detail: detail.into(),
            progress,
            result,
            diagnostic,
        };
        if let Some(sink) = &self.sink {
            sink.observe(&entry);
        }
        self.entries.push(entry);
    }
}
