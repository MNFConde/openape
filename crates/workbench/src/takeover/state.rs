//! 安全状态机持有操作队列，向审计日志追加不可变快照。
use super::audit::{AuditLog, OpMeta};
use super::*;
use std::collections::{HashMap, VecDeque};

/// AI 操作可见与人工接管安全状态机。
#[derive(Clone, Debug)]
pub struct Safety {
    link: Link,
    synced: bool,
    gap: bool,
    observed_stream: bool,
    last_seq: Option<u64>,
    stats: Stats,
    authorized: bool,
    taken_over: bool,
    emergency_stop: bool,
    paused: bool,
    operations: Vec<Operation>,
    index: HashMap<OperationId, usize>,
    queue: VecDeque<OperationId>,
    current: Option<OperationId>,
    last: Option<OperationId>,
    follow: bool,
    focus: Option<DataKey>,
    audit: AuditLog,
}

impl Default for Safety {
    fn default() -> Self {
        Self::new()
    }
}

impl Safety {
    /// 构造默认关闭的安全状态机。连接、同步与人工授权前不允许 AI 操作。
    pub fn new() -> Self {
        Self {
            link: Link::Disconnected,
            synced: false,
            gap: false,
            observed_stream: false,
            last_seq: None,
            stats: Stats::default(),
            authorized: false,
            taken_over: false,
            emergency_stop: false,
            paused: false,
            operations: Vec::new(),
            index: HashMap::new(),
            queue: VecDeque::new(),
            current: None,
            last: None,
            follow: false,
            focus: None,
            audit: AuditLog::default(),
        }
    }

    /// 仅转发后续快照，历史查询与状态恢复不重新发布。
    pub fn observe_audit(&mut self, sink: std::sync::Arc<dyn AuditSink>) {
        self.audit.sink = Some(sink);
    }

    /// 观察通道连接状态。
    pub fn link(&self) -> Link {
        self.link
    }

    /// 是否已取得可继续接收事件的同步水位。
    pub fn synced(&self) -> bool {
        self.synced
    }

    /// 最近一次同步或接收事件后的水位；未消费观察事件流时为空。
    pub fn last_seq(&self) -> Option<u64> {
        self.last_seq
    }

    /// 观察流计数。
    pub const fn stats(&self) -> Stats {
        self.stats
    }

    /// 是否已暂停。
    pub const fn paused(&self) -> bool {
        self.paused
    }

    /// 是否处于紧急停止锁存。
    pub const fn emergency_stopped(&self) -> bool {
        self.emergency_stop
    }

    /// 是否已由人工接管。
    pub const fn taken_over(&self) -> bool {
        self.taken_over
    }

    /// 是否已获得人工 AI 授权。
    pub const fn ai_authorized(&self) -> bool {
        self.authorized
    }

    /// 当前是否允许提交新的 AI 操作。
    pub fn ai_allowed(&self) -> bool {
        self.block().is_none()
    }

    /// 当前 AI 阻断原因。允许提交时为 `None`。
    pub fn block(&self) -> Option<Block> {
        if self.link == Link::Disconnected {
            return Some(Block::Disconnected);
        }
        if self.gap {
            return Some(Block::EventGap);
        }
        if !self.synced {
            return Some(Block::AwaitingSync);
        }
        if self.emergency_stop {
            return Some(Block::EmergencyStop);
        }
        if self.taken_over {
            return Some(Block::TakenOver);
        }
        if self.paused {
            return Some(Block::Paused);
        }
        if let Some(operation) = self.unresolved_current() {
            return Some(Block::Unresolved(operation));
        }
        if !self.authorized {
            return Some(Block::NotAuthorized);
        }
        None
    }

    /// 当前操作或仍需核对的未闭合操作。
    pub fn current(&self) -> Option<&Operation> {
        self.current.and_then(|id| self.operation(id))
    }

    /// 最近一次闭合的操作。
    pub fn last(&self) -> Option<&Operation> {
        self.last.and_then(|id| self.operation(id))
    }

    /// 按编号查询操作，包括已完成历史。
    pub fn operation(&self, id: OperationId) -> Option<&Operation> {
        self.index
            .get(&id)
            .and_then(|index| self.operations.get(*index))
    }

    /// 按提交顺序遍历全部操作。
    pub fn operations(&self) -> impl Iterator<Item = &Operation> + '_ {
        self.operations.iter()
    }

    /// 按任务筛选操作历史。
    pub fn operations_for_task(&self, task: TaskId) -> impl Iterator<Item = &Operation> + '_ {
        self.operations
            .iter()
            .filter(move |operation| operation.intent.task == task)
    }

    /// 当前排队等待的操作。
    pub fn queued(&self) -> impl Iterator<Item = &Operation> + '_ {
        self.queue.iter().filter_map(|id| self.operation(*id))
    }

    /// 追加式审计记录。
    pub fn audit(&self) -> &[AuditEntry] {
        self.audit.entries()
    }

    /// 按任务筛选审计记录。
    pub fn audit_for_task(&self, task: TaskId) -> impl Iterator<Item = &AuditEntry> + '_ {
        self.audit()
            .iter()
            .filter(move |entry| entry.task == Some(task))
    }

    /// 状态栏常驻快照。
    pub fn status(&self) -> Status {
        let block = self.block();
        Status {
            link: self.link,
            synced: self.synced,
            ai_allowed: block.is_none(),
            block,
            emergency_stop: self.emergency_stop,
            taken_over: self.taken_over,
            paused: self.paused,
            current: self.current().cloned(),
            last: self.last().cloned(),
            queued: self.queue.len(),
            follow: self.follow,
            focus: self.focus.clone(),
        }
    }

    /// 是否处于跟随定位。
    pub const fn follow(&self) -> bool {
        self.follow
    }

    /// 设置跟随定位；开启时立即定位当前操作目标，关闭时保留最后高亮。
    pub fn set_follow(&mut self, follow: bool) {
        self.follow = follow;
        if follow {
            self.focus = self
                .current()
                .and_then(|operation| operation.intent.targets.first())
                .map(|target| target.key.clone());
        }
    }

    /// 当前高亮目标。
    pub fn focus(&self) -> Option<&DataKey> {
        self.focus.as_ref()
    }

    /// 一键定位指定操作的主目标；与跟随开关无关。
    pub fn locate(&mut self, operation: OperationId) -> Option<DataKey> {
        let key = self
            .operation(operation)?
            .intent
            .targets
            .first()?
            .key
            .clone();
        self.focus = Some(key.clone());
        Some(key)
    }

    /// 观察界面已连接；随后必须同步快照与历史。
    pub fn connect(&mut self, at_ms: u64) {
        if self.link == Link::Connected {
            return;
        }
        self.link = Link::Connected;
        self.synced = false;
        self.gap = false;
        self.last_seq = None;
        self.authorized = false;
        self.audit.push_audit(
            at_ms,
            AuditAction::Connected,
            Actor::system("observation"),
            None,
            "观测界面已连接，等待同步快照与历史",
            None,
            None,
        );
    }

    /// 观察界面断开；在途操作转为结果未知，排队命令失效，AI 立即阻断。
    pub fn disconnect(&mut self, at_ms: u64) {
        if self.link == Link::Disconnected {
            return;
        }
        self.link = Link::Disconnected;
        self.synced = false;
        self.gap = false;
        self.last_seq = None;
        self.authorized = false;
        let actor = Actor::system("observation");
        self.audit.push_audit(
            at_ms,
            AuditAction::Disconnected,
            actor.clone(),
            None,
            "观测界面断开，AI 操作被阻止",
            None,
            None,
        );
        self.interrupt_operations(&actor, at_ms, "观测断开");
    }

    /// 直接用事件流水位完成同步。`last_seq` 表示已覆盖的最大事件序号。
    ///
    /// 仅使用来自权威快照与历史的真实水位。
    pub fn resync(&mut self, last_seq: u64, at_ms: u64) -> Result<(), SafetyError> {
        if self.link == Link::Disconnected {
            return Err(SafetyError::Blocked(Block::Disconnected));
        }
        if last_seq == u64::MAX {
            return Err(SafetyError::SequenceExhausted);
        }
        self.observed_stream = true;
        self.synced = true;
        self.gap = false;
        self.last_seq = Some(last_seq);
        self.stats.resyncs += 1;
        self.audit.push_audit(
            at_ms,
            AuditAction::Resynced,
            Actor::system("observation"),
            None,
            format!("同步快照与历史，水位 {last_seq}"),
            None,
            None,
        );
        Ok(())
    }

    /// 本机单次协作无需远程水位。保留本地审计、接管与急停锁存，不恢复授权。
    pub fn sync_local(&mut self, at_ms: u64) -> Result<(), SafetyError> {
        if self.link == Link::Disconnected {
            return Err(SafetyError::Blocked(Block::Disconnected));
        }
        if self.gap {
            return Err(SafetyError::Blocked(Block::EventGap));
        }
        if let Some(operation) = self.unresolved_current() {
            return Err(SafetyError::ReconcileRequired(operation));
        }
        if self.observed_stream || self.last_seq.is_some() {
            return Err(SafetyError::Blocked(Block::AwaitingSync));
        }
        self.synced = true;
        self.authorized = false;
        self.stats.resyncs += 1;
        self.audit.push_audit(
            at_ms,
            AuditAction::Resynced,
            Actor::system("desktop"),
            None,
            "本机单次协作，无远程观察水位",
            None,
            None,
        );
        Ok(())
    }

    /// 接收一条共享操作事件。按序去重，缺口立即阻断 AI 并触发在途核对。
    pub fn observe(&mut self, event: ObservedEvent) -> Delivery {
        self.observed_stream = true;
        if self.link == Link::Disconnected {
            return Delivery::Offline;
        }
        if !self.synced {
            return Delivery::NeedsSync;
        }
        let expected = match self.last_seq {
            Some(last) => match last.checked_add(1) {
                Some(next) => next,
                None => return Delivery::Exhausted,
            },
            None => 1,
        };
        if event.seq < expected {
            self.stats.duplicate_events += 1;
            return Delivery::Duplicate(event.seq);
        }
        if event.seq > expected {
            self.stats.gaps += 1;
            self.enter_gap(
                &event.actor,
                event.at_ms,
                format!("事件序号缺口：期望 {expected}，收到 {}", event.seq),
            );
            return Delivery::Gap {
                expected,
                got: event.seq,
            };
        }

        if let ObservedKind::Gap { skipped } = &event.kind
            && *skipped > 0
        {
            self.last_seq = Some(event.seq.saturating_add(skipped.saturating_sub(1)));
            self.stats.gaps += 1;
            self.enter_gap(
                &event.actor,
                event.at_ms,
                format!("服务端报告事件缺口，跳过 {skipped} 条"),
            );
            return Delivery::ReportedGap { skipped: *skipped };
        }

        self.last_seq = Some(event.seq);
        self.stats.delivered += 1;
        let targets = event
            .targets
            .iter()
            .map(|target| target.key.clone())
            .collect();
        let meta = OpMeta {
            task: event.task,
            operation: event.operation,
            capability: event.capability,
            channel: event.channel,
            summary: event.summary,
            targets,
        };
        let (detail, result, diagnostic) = match &event.kind {
            ObservedKind::Intent => ("观测到操作意图".to_owned(), None, None),
            ObservedKind::ConfirmationRequest => ("观测到人工确认请求".to_owned(), None, None),
            ObservedKind::Confirmed => ("观测到人工确认事件".to_owned(), None, None),
            ObservedKind::Denied => ("观测到人工拒绝事件".to_owned(), None, None),
            ObservedKind::Result { detail } => {
                ("观测到操作结果".to_owned(), Some(detail.clone()), None)
            }
            ObservedKind::Diagnostic { code, message } => {
                (message.clone(), None, Some(code.clone()))
            }
            ObservedKind::Gap { skipped } => {
                (format!("观测缺口通知，跳过 {skipped} 条"), None, None)
            }
        };
        self.audit.push_audit_progress(
            event.at_ms,
            AuditAction::Observed,
            event.actor,
            Some(&meta),
            detail,
            event.progress,
            result,
            diagnostic,
        );
        Delivery::Accepted
    }

    /// 提交一条已展示给界面的操作意图。写入进入待确认，查询可直接执行。
    pub fn propose(&mut self, intent: Intent, at_ms: u64) -> Result<(), SafetyError> {
        intent.validate()?;
        self.check_proposal(&intent.actor)?;
        if let Some(existing) = self.operation(intent.operation) {
            if existing.intent == intent {
                self.stats.duplicate_proposals += 1;
                return Ok(());
            }
            return Err(SafetyError::OperationConflict(intent.operation));
        }

        let meta = OpMeta::from_intent(&intent);
        let actor = intent.actor.clone();
        let id = intent.operation;
        let operation = Operation::new(intent, at_ms);
        let index = self.operations.len();
        self.operations.push(operation);
        self.index.insert(id, index);
        self.queue.push_back(id);
        self.audit.push_audit(
            at_ms,
            AuditAction::IntentShown,
            actor,
            Some(&meta),
            format!("展示操作意图：{}", meta.summary),
            None,
            None,
        );
        if self.current.is_none() {
            self.promote(at_ms);
        }
        Ok(())
    }

    /// 修订尚未开始的意图。目标、参数、步骤或绑定变化会立即使原确认失效。
    pub fn amend(
        &mut self,
        actor: &Actor,
        operation: OperationId,
        intent: Intent,
        at_ms: u64,
    ) -> Result<(), SafetyError> {
        intent.validate()?;
        if !actor.source.is_human()
            && let Some(block) = self.block()
        {
            return Err(SafetyError::Blocked(block));
        }
        if intent.operation != operation {
            return Err(SafetyError::InvalidIntent("修订不能更换操作编号".into()));
        }
        let index = self
            .index
            .get(&operation)
            .copied()
            .ok_or(SafetyError::UnknownOperation(operation))?;
        {
            let old = &self.operations[index].intent;
            if old.task != intent.task
                || old.actor != intent.actor
                || old.class != intent.class
                || old.capability != intent.capability
            {
                return Err(SafetyError::InvalidIntent(
                    "修订不能改变任务、发起者、能力或操作类别".into(),
                ));
            }
            if old == &intent {
                return Ok(());
            }
        }
        let phase = self.operations[index].phase;
        if !matches!(
            phase,
            Phase::AwaitingConfirmation | Phase::Queued | Phase::Running
        ) {
            return Err(SafetyError::InvalidPhase { operation, phase });
        }
        if self.operations[index].started_at_ms.is_some()
            || self.operations[index].in_flight_step.is_some()
            || self.operations[index].device_write_started
        {
            return Err(SafetyError::InvalidPhase { operation, phase });
        }

        let class = intent.class;
        self.operations[index].intent = intent;
        let step_count = self.operations[index].intent.steps.len();
        self.operations[index].steps = vec![StepState::Pending; step_count];
        self.operations[index].in_flight_step = None;
        self.operations[index].device_write_started = false;
        self.operations[index].stop_requested = false;
        self.operations[index].confirmation = None;
        self.operations[index].started_at_ms = None;
        self.operations[index].finished_at_ms = None;
        self.operations[index].outcome = None;
        self.operations[index].diagnostic = None;
        self.operations[index].unrestored.clear();
        let is_current = self.current == Some(operation);
        self.operations[index].phase = if is_current {
            match class {
                OperationClass::Write | OperationClass::Gated => Phase::AwaitingConfirmation,
                OperationClass::Query => Phase::Running,
            }
        } else {
            Phase::Queued
        };
        let meta = self.operations[index].meta();
        if self.follow {
            self.focus = self.operations[index]
                .intent
                .targets
                .first()
                .map(|target| target.key.clone());
        }
        self.audit.push_audit(
            at_ms,
            AuditAction::Amended,
            actor.clone(),
            Some(&meta),
            "目标或参数变化，原确认失效，需要重新确认",
            None,
            None,
        );
        Ok(())
    }

    /// 人工确认待执行操作。界面收到确认事件不会调用本方法，必须由人工显式触发。
    pub fn confirm(
        &mut self,
        actor: &Actor,
        operation: OperationId,
        at_ms: u64,
    ) -> Result<(), SafetyError> {
        if !actor.source.is_human() {
            return Err(SafetyError::HumanOnly("人工确认"));
        }
        if self.link == Link::Disconnected {
            return Err(SafetyError::Blocked(Block::Disconnected));
        }
        if self.gap {
            return Err(SafetyError::Blocked(Block::EventGap));
        }
        if !self.synced {
            return Err(SafetyError::Blocked(Block::AwaitingSync));
        }
        if self.emergency_stop {
            return Err(SafetyError::Blocked(Block::EmergencyStop));
        }
        let index = self
            .index
            .get(&operation)
            .copied()
            .ok_or(SafetyError::UnknownOperation(operation))?;
        let (class, phase, confirmed, meta) = {
            let existing = &self.operations[index];
            (
                existing.intent.class,
                existing.phase,
                existing.confirmation.is_some(),
                existing.meta(),
            )
        };
        if !matches!(class, OperationClass::Write | OperationClass::Gated) {
            return Err(SafetyError::ConfirmationNotRequired(operation));
        }
        if confirmed {
            return Ok(());
        }
        if !matches!(phase, Phase::AwaitingConfirmation | Phase::Queued) {
            return Err(SafetyError::InvalidPhase { operation, phase });
        }
        if self.operations[index].started_at_ms.is_some()
            || self.operations[index].in_flight_step.is_some()
            || self.operations[index].device_write_started
        {
            return Err(SafetyError::InvalidPhase { operation, phase });
        }

        self.operations[index].confirmation = Some(Confirmation {
            actor: actor.clone(),
            at_ms,
        });
        if self.current == Some(operation)
            && self.operations[index].phase == Phase::AwaitingConfirmation
        {
            self.operations[index].phase = Phase::Running;
        }
        let detail = if class == OperationClass::Write {
            format!("人工确认写入：{}", meta.summary)
        } else {
            format!("人工确认操作：{}", meta.summary)
        };
        self.audit.push_audit(
            at_ms,
            AuditAction::Confirmed,
            actor.clone(),
            Some(&meta),
            detail,
            Some("已确认".into()),
            None,
        );
        Ok(())
    }

    /// 人工拒绝待确认操作，不产生设备副作用。
    pub fn reject(
        &mut self,
        actor: &Actor,
        operation: OperationId,
        at_ms: u64,
    ) -> Result<(), SafetyError> {
        if !actor.source.is_human() {
            return Err(SafetyError::HumanOnly("拒绝确认"));
        }
        let index = self
            .index
            .get(&operation)
            .copied()
            .ok_or(SafetyError::UnknownOperation(operation))?;
        let (class, phase, started, meta) = {
            let existing = &self.operations[index];
            (
                existing.intent.class,
                existing.phase,
                existing.started_at_ms.is_some()
                    || existing.in_flight_step.is_some()
                    || existing.device_write_started,
                existing.meta(),
            )
        };
        if !matches!(class, OperationClass::Write | OperationClass::Gated) {
            return Err(SafetyError::ConfirmationNotRequired(operation));
        }
        if !matches!(phase, Phase::AwaitingConfirmation | Phase::Queued) || started {
            return Err(SafetyError::InvalidPhase { operation, phase });
        }
        let was_current = self.current == Some(operation);
        if !was_current && !self.queue.contains(&operation) {
            return Err(SafetyError::InvalidPhase { operation, phase });
        }
        if !was_current {
            self.queue.retain(|id| *id != operation);
        }
        {
            let item = &mut self.operations[index];
            item.cancel_pending();
            item.confirmation = None;
            item.phase = Phase::Cancelled;
            item.stop_requested = false;
            item.finished_at_ms = Some(at_ms);
            item.outcome = Some("人工拒绝".into());
        }
        self.audit.push_audit(
            at_ms,
            AuditAction::Denied,
            actor.clone(),
            Some(&meta),
            "人工拒绝确认",
            Some("已拒绝".into()),
            None,
        );
        if was_current {
            self.finish_current(at_ms);
        }
        Ok(())
    }

    /// 令所有尚未开始的确认失效；已开始步骤的操作留给停止或接管流程处理。
    pub fn invalidate_confirmations(&mut self, actor: &Actor, at_ms: u64, reason: &str) -> usize {
        let current = self.current;
        let mut changed = Vec::new();
        for item in &mut self.operations {
            if item.confirmation.is_none()
                || item.started_at_ms.is_some()
                || item.in_flight_step.is_some()
                || item.device_write_started
                || item.phase.is_terminal()
            {
                continue;
            }
            item.confirmation = None;
            if current == Some(item.id)
                && item.phase == Phase::Running
                && matches!(
                    item.intent.class,
                    OperationClass::Write | OperationClass::Gated
                )
            {
                item.phase = Phase::AwaitingConfirmation;
            }
            changed.push(item.meta());
        }
        let reason = if reason.trim().is_empty() {
            "上下文变化"
        } else {
            reason
        };
        for meta in &changed {
            self.audit.push_audit(
                at_ms,
                AuditAction::ConfirmationInvalidated,
                actor.clone(),
                Some(meta),
                format!("确认失效，需要重新确认：{reason}"),
                None,
                None,
            );
        }
        changed.len()
    }

    /// 开始当前操作的下一个待执行步骤。
    pub fn begin_step(&mut self, operation: OperationId, at_ms: u64) -> Result<usize, SafetyError> {
        if self.link == Link::Disconnected {
            return Err(SafetyError::Blocked(Block::Disconnected));
        }
        if self.gap {
            return Err(SafetyError::Blocked(Block::EventGap));
        }
        if !self.synced {
            return Err(SafetyError::Blocked(Block::AwaitingSync));
        }
        if self.emergency_stop {
            return Err(SafetyError::Blocked(Block::EmergencyStop));
        }
        if self.paused {
            return Err(SafetyError::Blocked(Block::Paused));
        }
        if self.current != Some(operation) {
            if !self.index.contains_key(&operation) {
                return Err(SafetyError::UnknownOperation(operation));
            }
            return Err(SafetyError::NotCurrent(operation));
        }
        let index = self
            .index
            .get(&operation)
            .copied()
            .ok_or(SafetyError::UnknownOperation(operation))?;
        let (phase, source, meta) = {
            let item = &self.operations[index];
            (item.phase, item.intent.actor.source, item.meta())
        };
        if !source.is_human() {
            if self.taken_over {
                return Err(SafetyError::Blocked(Block::TakenOver));
            }
            if !self.authorized {
                return Err(SafetyError::Blocked(Block::NotAuthorized));
            }
        }
        if phase != Phase::Running {
            return Err(SafetyError::InvalidPhase { operation, phase });
        }
        if self.operations[index].stop_requested {
            return Err(SafetyError::Blocked(Block::Unresolved(operation)));
        }
        if self.operations[index].in_flight_step.is_some() {
            return Err(SafetyError::StepInFlight(operation));
        }
        let next = self.operations[index]
            .steps
            .iter()
            .position(|state| *state == StepState::Pending)
            .ok_or(SafetyError::NoPendingStep(operation))?;
        self.operations[index].steps[next] = StepState::InFlight;
        self.operations[index].in_flight_step = Some(next);
        if self.operations[index].started_at_ms.is_none() {
            self.operations[index].started_at_ms = Some(at_ms);
        }
        if matches!(
            self.operations[index].intent.steps[next].kind,
            StepKind::Write | StepKind::PageSwitch | StepKind::Control
        ) {
            self.operations[index].device_write_started = true;
        }
        let progress = self.operations[index].progress();
        let label = self.operations[index].intent.steps[next].label.clone();
        let actor = self.operations[index].intent.actor.clone();
        self.audit.push_audit_progress(
            at_ms,
            AuditAction::StepStarted,
            actor,
            Some(&meta),
            format!("开始步骤 {next}：{label}"),
            Some(progress),
            None,
            None,
        );
        Ok(next)
    }

    /// 结束当前在途步骤，并按结果推进阶段或进入核对/恢复。
    pub fn finish_step(
        &mut self,
        operation: OperationId,
        outcome: StepOutcome,
        at_ms: u64,
    ) -> Result<(), SafetyError> {
        let index = self
            .index
            .get(&operation)
            .copied()
            .ok_or(SafetyError::UnknownOperation(operation))?;
        if self.current != Some(operation) {
            return Err(SafetyError::NotCurrent(operation));
        }
        let (phase, step_index, stop_requested, actor, meta) = {
            let item = &self.operations[index];
            (
                item.phase,
                item.in_flight_step,
                item.stop_requested,
                item.intent.actor.clone(),
                item.meta(),
            )
        };
        if !matches!(phase, Phase::Running | Phase::Stopping) {
            return Err(SafetyError::InvalidPhase { operation, phase });
        }
        let Some(step_index) = step_index else {
            return Err(SafetyError::InvalidPhase { operation, phase });
        };

        let (step_state, detail, diagnostic) = match outcome {
            StepOutcome::Succeeded => (StepState::Done, String::new(), None),
            StepOutcome::Stopped { detail } => (StepState::Stopped, detail, None),
            StepOutcome::Failed { detail } => (StepState::Failed, String::new(), Some(detail)),
            StepOutcome::Unknown { detail } => (StepState::Unknown, String::new(), Some(detail)),
        };
        let mut audit_detail = String::new();
        let mut audit_result: Option<String> = None;
        let mut audit_diagnostic: Option<String> = None;
        let progress;
        {
            let item = &mut self.operations[index];
            item.steps[step_index] = step_state;
            item.in_flight_step = None;
            match step_state {
                StepState::Done => {
                    if stop_requested {
                        item.cancel_pending();
                        item.phase = Phase::Stopped;
                        item.stop_requested = false;
                        item.outcome = Some("停止请求后在途步骤已结束".into());
                        item.finished_at_ms = if item.device_write_started {
                            None
                        } else {
                            Some(at_ms)
                        };
                        audit_detail = "停止请求后的在途步骤已完成".into();
                        audit_result = Some("已停止".into());
                    } else if item.has_pending() {
                        audit_detail = "步骤完成".into();
                    } else {
                        item.phase = Phase::Succeeded;
                        item.stop_requested = false;
                        item.outcome = Some("成功".into());
                        item.finished_at_ms = Some(at_ms);
                        audit_detail = "步骤完成，操作成功".into();
                        audit_result = Some("成功".into());
                    }
                }
                StepState::Stopped => {
                    item.cancel_pending();
                    item.phase = Phase::Stopped;
                    item.stop_requested = false;
                    item.outcome = Some(if detail.is_empty() {
                        "已停止".into()
                    } else {
                        detail.clone()
                    });
                    item.finished_at_ms = if item.device_write_started {
                        None
                    } else {
                        Some(at_ms)
                    };
                    audit_detail = if detail.is_empty() {
                        "操作已停止".into()
                    } else {
                        detail.clone()
                    };
                    audit_result = Some("已停止".into());
                }
                StepState::Failed => {
                    item.cancel_pending();
                    item.phase = Phase::Failed;
                    item.stop_requested = false;
                    item.outcome = Some("失败".into());
                    item.diagnostic = diagnostic.clone();
                    item.finished_at_ms = if item.device_write_started {
                        None
                    } else {
                        Some(at_ms)
                    };
                    audit_detail = "步骤失败".into();
                    audit_result = Some("失败".into());
                    audit_diagnostic = diagnostic.clone();
                }
                StepState::Unknown => {
                    item.cancel_pending();
                    item.phase = Phase::ResultUnknown;
                    item.outcome = Some("结果未知".into());
                    item.diagnostic = diagnostic.clone();
                    item.finished_at_ms = None;
                    audit_detail = "步骤结果未知，禁止自动重试".into();
                    audit_result = Some("结果未知".into());
                    audit_diagnostic = diagnostic.clone();
                }
                _ => {}
            }
            progress = item.progress();
        }

        let final_phase = self.operations[index].phase;
        let writes = self.operations[index].device_write_started;
        self.audit.push_audit_progress(
            at_ms,
            AuditAction::StepFinished,
            actor.clone(),
            Some(&meta),
            audit_detail,
            Some(progress),
            audit_result,
            audit_diagnostic,
        );
        if final_phase == Phase::Stopped {
            self.audit.push_audit(
                at_ms,
                AuditAction::Stopped,
                actor.clone(),
                Some(&meta),
                "操作已停止",
                Some("已停止".into()),
                None,
            );
        }
        if final_phase == Phase::ResultUnknown {
            let diagnostic = self.operations[index].diagnostic.clone();
            self.audit.push_audit(
                at_ms,
                AuditAction::UnknownResult,
                actor.clone(),
                Some(&meta),
                "结果未知，禁止自动重试，等待重新读回核对",
                Some("结果未知".into()),
                diagnostic,
            );
            self.cancel_queued(&actor, at_ms, "结果未知，取消排队命令");
        }
        let keep_current = matches!(
            final_phase,
            Phase::Stopping | Phase::RollingBack | Phase::ResultUnknown | Phase::NotRecovered
        ) || (matches!(final_phase, Phase::Stopped | Phase::Failed) && writes);
        if !keep_current && final_phase.is_terminal() {
            self.finish_current(at_ms);
        }
        Ok(())
    }

    /// 暂停下一步与新的自动操作；不中断已经在途的步骤。
    pub fn pause(&mut self, actor: &Actor, at_ms: u64) -> Result<(), SafetyError> {
        if self.paused {
            return Ok(());
        }
        self.paused = true;
        self.audit.push_audit(
            at_ms,
            AuditAction::Paused,
            actor.clone(),
            None,
            "已暂停，阻止下一步与新的自动操作",
            None,
            None,
        );
        Ok(())
    }

    /// 人工恢复暂停；不会清除断连、缺口、接管或紧急停止等其他阻断。
    pub fn resume(&mut self, actor: &Actor, at_ms: u64) -> Result<(), SafetyError> {
        if !actor.source.is_human() {
            return Err(SafetyError::HumanOnly("恢复操作"));
        }
        if !self.paused {
            return Ok(());
        }
        self.paused = false;
        self.audit.push_audit(
            at_ms,
            AuditAction::Resumed,
            actor.clone(),
            None,
            "已恢复执行，仍遵守其他安全阻断",
            None,
            None,
        );
        Ok(())
    }

    /// 取消指定操作。未执行步骤立即撤销；在途步骤转为停止请求；已写入未核对转为结果未知。
    pub fn cancel(
        &mut self,
        actor: &Actor,
        operation: OperationId,
        at_ms: u64,
    ) -> Result<CancelOutcome, SafetyError> {
        let index = self
            .index
            .get(&operation)
            .copied()
            .ok_or(SafetyError::UnknownOperation(operation))?;
        if self.current != Some(operation) {
            let phase = self.operations[index].phase;
            if matches!(phase, Phase::ResultUnknown | Phase::NotRecovered) {
                return Err(SafetyError::ReconcileRequired(operation));
            }
            if phase != Phase::Queued {
                return Err(SafetyError::InvalidPhase { operation, phase });
            }
            if !self.queue.contains(&operation) {
                return Err(SafetyError::InvalidPhase { operation, phase });
            }
            self.queue.retain(|id| *id != operation);
            let meta = self.operations[index].meta();
            {
                let item = &mut self.operations[index];
                item.cancel_pending();
                item.confirmation = None;
                item.phase = Phase::Cancelled;
                item.stop_requested = false;
                item.finished_at_ms = Some(at_ms);
                item.outcome = Some("已取消".into());
            }
            self.audit.push_audit(
                at_ms,
                AuditAction::Cancelled,
                actor.clone(),
                Some(&meta),
                "取消未执行操作",
                Some("已取消".into()),
                None,
            );
            return Ok(CancelOutcome::Cancelled);
        }

        let phase = self.operations[index].phase;
        match phase {
            Phase::AwaitingConfirmation | Phase::Queued => {
                let meta = self.operations[index].meta();
                {
                    let item = &mut self.operations[index];
                    item.cancel_pending();
                    item.confirmation = None;
                    item.phase = Phase::Cancelled;
                    item.stop_requested = false;
                    item.finished_at_ms = Some(at_ms);
                    item.outcome = Some("已取消".into());
                }
                self.audit.push_audit(
                    at_ms,
                    AuditAction::Cancelled,
                    actor.clone(),
                    Some(&meta),
                    "取消未执行操作",
                    Some("已取消".into()),
                    None,
                );
                self.finish_current(at_ms);
                Ok(CancelOutcome::Cancelled)
            }
            Phase::Running => {
                let (in_flight, writes, meta) = {
                    let item = &self.operations[index];
                    (item.in_flight_step, item.device_write_started, item.meta())
                };
                if in_flight.is_some() {
                    self.operations[index].phase = Phase::Stopping;
                    self.operations[index].stop_requested = true;
                    self.operations[index].cancel_pending();
                    self.operations[index].outcome = Some("停止请求待确认".into());
                    self.audit.push_audit(
                        at_ms,
                        AuditAction::StopRequested,
                        actor.clone(),
                        Some(&meta),
                        "取消请求已转为停止在途步骤",
                        Some("停止中".into()),
                        None,
                    );
                    return Ok(CancelOutcome::StopRequested);
                }
                if writes {
                    let progress;
                    {
                        let item = &mut self.operations[index];
                        item.cancel_pending();
                        item.phase = Phase::ResultUnknown;
                        item.stop_requested = true;
                        item.outcome = Some("结果未知".into());
                        item.diagnostic = Some("取消发生在写入后，需核对设备状态".into());
                        item.finished_at_ms = None;
                        progress = item.progress();
                    }
                    self.audit.push_audit_progress(
                        at_ms,
                        AuditAction::UnknownResult,
                        actor.clone(),
                        Some(&meta),
                        "取消发生在写入后，需核对设备状态",
                        Some(progress),
                        Some("结果未知".into()),
                        Some("取消发生在写入后，需核对设备状态".into()),
                    );
                    self.cancel_queued(actor, at_ms, "结果未知，取消排队命令");
                    return Ok(CancelOutcome::ResultUnknown);
                }
                {
                    let item = &mut self.operations[index];
                    item.cancel_pending();
                    item.confirmation = None;
                    item.phase = Phase::Cancelled;
                    item.stop_requested = false;
                    item.finished_at_ms = Some(at_ms);
                    item.outcome = Some("已取消".into());
                }
                self.audit.push_audit(
                    at_ms,
                    AuditAction::Cancelled,
                    actor.clone(),
                    Some(&meta),
                    "取消未进入设备写入的操作",
                    Some("已取消".into()),
                    None,
                );
                self.finish_current(at_ms);
                Ok(CancelOutcome::Cancelled)
            }
            Phase::Stopping => Ok(CancelOutcome::StopRequested),
            Phase::ResultUnknown | Phase::NotRecovered => {
                Err(SafetyError::ReconcileRequired(operation))
            }
            Phase::RollingBack
            | Phase::Succeeded
            | Phase::Failed
            | Phase::Stopped
            | Phase::Recovered
            | Phase::Cancelled => Err(SafetyError::InvalidPhase { operation, phase }),
        }
    }

    /// 紧急停止：立即阻止新命令，取消排队，请求停止在途步骤，并锁存到人工授权恢复。
    pub fn emergency_stop(&mut self, actor: &Actor, at_ms: u64) -> Result<(), SafetyError> {
        self.stop(StopCommand::Emergency, actor, at_ms)
    }

    /// 人工接管：撤销 AI 控制权，清空未开始确认、取消排队命令并停止 AI 在途操作。
    pub fn takeover(&mut self, actor: &Actor, at_ms: u64) -> Result<(), SafetyError> {
        self.stop(StopCommand::Takeover, actor, at_ms)
    }

    fn stop(&mut self, command: StopCommand, actor: &Actor, at_ms: u64) -> Result<(), SafetyError> {
        use StopCommand::*;
        let reason = command.reason();
        if !actor.source.is_human() {
            return Err(SafetyError::HumanOnly(reason));
        }
        let (latch, action, detail, queued) = match command {
            Emergency => {
                self.paused = false;
                (
                    &mut self.emergency_stop,
                    AuditAction::EmergencyStopped,
                    "紧急停止：立即阻止新命令并请求安全中止",
                    "紧急停止，取消排队命令",
                )
            }
            Takeover => (
                &mut self.taken_over,
                AuditAction::TakenOver,
                "人工接管：撤销 AI 控制权，旧确认与排队命令失效",
                "人工接管，旧排队命令失效",
            ),
        };
        self.authorized = false;
        if !std::mem::replace(latch, true) {
            self.audit
                .push_audit(at_ms, action, actor.clone(), None, detail, None, None);
        }
        self.cancel_queued(actor, at_ms, queued);
        self.stop_current(command, actor, at_ms);
        Ok(())
    }

    fn stop_current(&mut self, command: StopCommand, actor: &Actor, at_ms: u64) {
        use StopCommand::*;
        let Some(&index) = self.current.and_then(|id| self.index.get(&id)) else {
            return;
        };
        let item = &mut self.operations[index];
        let reason = command.reason();
        let transition = command.transition(item);
        let meta = item.meta();
        match transition {
            StopTransition::Keep => {}
            StopTransition::Wait => {
                item.phase = Phase::Stopping;
                item.stop_requested = true;
                item.cancel_pending();
                item.outcome = Some(format!("{reason}待确认"));
                let detail = match command {
                    Emergency => "紧急停止：等待在途步骤结束",
                    Takeover => "人工接管：停止在途步骤",
                };
                self.audit.push_audit(
                    at_ms,
                    AuditAction::StopRequested,
                    actor.clone(),
                    Some(&meta),
                    detail,
                    Some("停止中".into()),
                    None,
                );
            }
            StopTransition::Verify => {
                let detail = match command {
                    Emergency => "紧急停止发生在写入后，需核对设备状态",
                    Takeover => "人工接管发生在写入后，需核对在途结果",
                };
                item.cancel_pending();
                item.phase = Phase::ResultUnknown;
                item.stop_requested = true;
                item.outcome = Some("结果未知".into());
                item.diagnostic = Some(detail.into());
                item.finished_at_ms = None;
                self.audit.push_audit_progress(
                    at_ms,
                    AuditAction::UnknownResult,
                    actor.clone(),
                    Some(&meta),
                    detail,
                    Some(item.progress()),
                    item.outcome.clone(),
                    item.diagnostic.clone(),
                );
            }
            StopTransition::Cancel | StopTransition::Stop => {
                let (action, detail, result) = if matches!(transition, StopTransition::Stop) {
                    item.phase = Phase::Stopped;
                    (AuditAction::Stopped, "操作已停止".to_owned(), "已停止")
                } else {
                    let suffix = if item.phase == Phase::Running {
                        "步骤"
                    } else {
                        "操作"
                    };
                    item.confirmation = None;
                    item.phase = Phase::Cancelled;
                    (
                        AuditAction::Cancelled,
                        format!("{reason}，取消未执行{suffix}"),
                        "已取消",
                    )
                };
                item.cancel_pending();
                item.stop_requested = false;
                item.finished_at_ms = Some(at_ms);
                item.outcome = Some(reason.into());
                self.audit.push_audit(
                    at_ms,
                    action,
                    actor.clone(),
                    Some(&meta),
                    detail,
                    Some(result.into()),
                    None,
                );
                self.finish_current(at_ms);
            }
        }
    }

    /// 对已进入写入的失败或停止操作开始逆序恢复。
    pub fn begin_rollback(
        &mut self,
        actor: &Actor,
        operation: OperationId,
        at_ms: u64,
    ) -> Result<(), SafetyError> {
        let index = self
            .index
            .get(&operation)
            .copied()
            .ok_or(SafetyError::UnknownOperation(operation))?;
        if self.current != Some(operation) {
            return Err(SafetyError::NotCurrent(operation));
        }
        let (phase, writes, meta) = {
            let item = &self.operations[index];
            (item.phase, item.device_write_started, item.meta())
        };
        if phase == Phase::ResultUnknown {
            return Err(SafetyError::ReconcileRequired(operation));
        }
        if !matches!(phase, Phase::Failed | Phase::Stopped | Phase::NotRecovered) {
            return Err(SafetyError::InvalidPhase { operation, phase });
        }
        if !writes {
            return Err(SafetyError::NothingToRollBack(operation));
        }
        {
            let item = &mut self.operations[index];
            item.phase = Phase::RollingBack;
            item.stop_requested = false;
            item.diagnostic = None;
            item.finished_at_ms = None;
            // 重试仍可能断连，只有明确的恢复结果才能替换未恢复项。
        }
        self.audit.push_audit(
            at_ms,
            AuditAction::RollbackStarted,
            actor.clone(),
            Some(&meta),
            "开始逆序恢复",
            None,
            None,
        );
        Ok(())
    }

    /// 结束回滚。空列表表示全部恢复；非空列表逐项保留为未恢复并持续阻断 AI。
    pub fn finish_rollback(
        &mut self,
        actor: &Actor,
        operation: OperationId,
        unrestored: Vec<String>,
        at_ms: u64,
    ) -> Result<(), SafetyError> {
        let index = self
            .index
            .get(&operation)
            .copied()
            .ok_or(SafetyError::UnknownOperation(operation))?;
        if self.current != Some(operation) {
            return Err(SafetyError::NotCurrent(operation));
        }
        let phase = self.operations[index].phase;
        if phase != Phase::RollingBack {
            return Err(SafetyError::InvalidPhase { operation, phase });
        }
        if unrestored.iter().any(|item| item.trim().is_empty()) {
            return Err(SafetyError::InvalidIntent(
                "未恢复项不能包含空字符串".into(),
            ));
        }
        let meta = self.operations[index].meta();
        let recovered = unrestored.is_empty();
        let progress;
        {
            let item = &mut self.operations[index];
            item.stop_requested = false;
            if recovered {
                item.phase = Phase::Recovered;
                item.unrestored.clear();
                item.outcome = Some("已恢复".into());
                item.diagnostic = None;
                item.finished_at_ms = Some(at_ms);
            } else {
                item.phase = Phase::NotRecovered;
                item.outcome = Some("未恢复".into());
                item.diagnostic = Some(format!(
                    "未恢复 {} 项：{}",
                    unrestored.len(),
                    unrestored.join("；")
                ));
                item.unrestored = unrestored.clone();
                item.finished_at_ms = None;
            }
            progress = item.progress();
        }
        let diagnostic = if recovered {
            None
        } else {
            Some(format!("未恢复 {} 项", unrestored.len()))
        };
        self.audit.push_audit_progress(
            at_ms,
            AuditAction::RollbackFinished,
            actor.clone(),
            Some(&meta),
            if recovered {
                "恢复完成并逐项核对"
            } else {
                "恢复未完成，逐项保留未恢复"
            },
            Some(progress),
            Some(if recovered {
                "已恢复".into()
            } else {
                "未恢复".into()
            }),
            diagnostic,
        );
        if recovered {
            self.finish_current(at_ms);
        } else {
            self.cancel_queued(actor, at_ms, "存在未恢复项，取消排队命令");
        }
        Ok(())
    }

    /// 对在途、未知或未恢复操作进行人工/服务端对账。未知结果不会自动重试。
    /// 已有未恢复项时，只允许 [`Reconcile::Recovered`]、[`Reconcile::Unrecovered`]、
    /// [`Reconcile::Failed`] 或 [`Reconcile::Unknown`]；拒绝直接按成功或停止结案。
    pub fn reconcile(
        &mut self,
        actor: &Actor,
        operation: OperationId,
        outcome: Reconcile,
        at_ms: u64,
    ) -> Result<(), SafetyError> {
        if !actor.source.is_human() {
            return Err(SafetyError::HumanOnly("核对在途结果"));
        }
        let index = self
            .index
            .get(&operation)
            .copied()
            .ok_or(SafetyError::UnknownOperation(operation))?;
        if self.current != Some(operation) {
            return Err(SafetyError::NotCurrent(operation));
        }
        let phase = self.operations[index].phase;
        if !matches!(
            phase,
            Phase::Stopping
                | Phase::ResultUnknown
                | Phase::NotRecovered
                | Phase::Failed
                | Phase::Stopped
        ) {
            return Err(SafetyError::InvalidPhase { operation, phase });
        }
        if let Reconcile::Unrecovered { items } = &outcome
            && (items.is_empty() || items.iter().any(|item| item.trim().is_empty()))
        {
            return Err(SafetyError::InvalidIntent(
                "未恢复项不能为空；全部恢复请使用 Recovered".into(),
            ));
        }
        if !self.operations[index].unrestored.is_empty()
            && matches!(&outcome, Reconcile::Succeeded | Reconcile::Stopped { .. })
        {
            return Err(SafetyError::ReconcileRequired(operation));
        }

        let meta = self.operations[index].meta();
        let audit_detail;
        let audit_result: Option<String>;
        let audit_diagnostic: Option<String>;
        let progress;
        {
            let item = &mut self.operations[index];
            match outcome {
                Reconcile::Succeeded => {
                    if let Some(step) = item.in_flight_step.take() {
                        item.steps[step] = StepState::Done;
                    }
                    item.cancel_pending();
                    item.phase = Phase::Succeeded;
                    item.stop_requested = false;
                    item.outcome = Some("成功".into());
                    item.diagnostic = None;
                    item.finished_at_ms = Some(at_ms);
                    audit_detail = "对账确认成功".into();
                    audit_result = Some("成功".into());
                    audit_diagnostic = None;
                }
                Reconcile::Stopped { detail } => {
                    if let Some(step) = item.in_flight_step.take() {
                        item.steps[step] = StepState::Stopped;
                    }
                    item.cancel_pending();
                    item.phase = Phase::Stopped;
                    item.stop_requested = false;
                    item.outcome = Some(if detail.is_empty() {
                        "已停止".into()
                    } else {
                        detail.clone()
                    });
                    item.diagnostic = None;
                    item.finished_at_ms = Some(at_ms);
                    audit_detail = if detail.is_empty() {
                        "对账确认已停止".into()
                    } else {
                        detail
                    };
                    audit_result = Some("已停止".into());
                    audit_diagnostic = None;
                }
                Reconcile::Failed { detail } => {
                    if let Some(step) = item.in_flight_step.take() {
                        item.steps[step] = StepState::Failed;
                    }
                    item.cancel_pending();
                    item.phase = Phase::Failed;
                    item.stop_requested = false;
                    item.outcome = Some("失败".into());
                    item.diagnostic = Some(detail.clone());
                    item.finished_at_ms = if item.device_write_started {
                        None
                    } else {
                        Some(at_ms)
                    };
                    audit_detail = "对账确认失败".into();
                    audit_result = Some("失败".into());
                    audit_diagnostic = Some(detail);
                }
                Reconcile::Recovered => {
                    if let Some(step) = item.in_flight_step.take() {
                        item.steps[step] = StepState::Done;
                    }
                    item.cancel_pending();
                    item.phase = Phase::Recovered;
                    item.stop_requested = false;
                    item.outcome = Some("已恢复".into());
                    item.diagnostic = None;
                    item.unrestored.clear();
                    item.finished_at_ms = Some(at_ms);
                    audit_detail = "对账确认已恢复".into();
                    audit_result = Some("已恢复".into());
                    audit_diagnostic = None;
                }
                Reconcile::Unrecovered { items } => {
                    if let Some(step) = item.in_flight_step.take() {
                        item.steps[step] = StepState::Unknown;
                    }
                    item.cancel_pending();
                    item.phase = Phase::NotRecovered;
                    item.stop_requested = false;
                    item.outcome = Some("未恢复".into());
                    item.diagnostic =
                        Some(format!("未恢复 {} 项：{}", items.len(), items.join("；")));
                    item.unrestored = items;
                    item.finished_at_ms = None;
                    audit_detail = "对账确认存在未恢复项".into();
                    audit_result = Some("未恢复".into());
                    audit_diagnostic = item.diagnostic.clone();
                }
                Reconcile::Unknown { detail } => {
                    if let Some(step) = item.in_flight_step.take() {
                        item.steps[step] = StepState::Unknown;
                    }
                    item.cancel_pending();
                    item.phase = Phase::ResultUnknown;
                    item.outcome = Some("结果未知".into());
                    item.diagnostic = Some(detail.clone());
                    item.finished_at_ms = None;
                    audit_detail = "对账后结果仍未知，禁止自动重试".into();
                    audit_result = Some("结果未知".into());
                    audit_diagnostic = Some(detail);
                }
            }
            progress = item.progress();
        }
        self.audit.push_audit_progress(
            at_ms,
            AuditAction::Reconciled,
            actor.clone(),
            Some(&meta),
            audit_detail,
            Some(progress),
            audit_result,
            audit_diagnostic,
        );
        let final_phase = self.operations[index].phase;
        let writes = self.operations[index].device_write_started;
        if matches!(final_phase, Phase::ResultUnknown | Phase::NotRecovered) {
            self.cancel_queued(actor, at_ms, "对账结果未闭合，取消排队命令");
        } else if self.current == Some(operation) && !(final_phase == Phase::Failed && writes) {
            self.finish_current(at_ms);
        }
        Ok(())
    }

    /// 人工明确授权恢复 AI。要求已连接并同步，且没有待核对的在途或未恢复操作。
    pub fn authorize_ai(&mut self, actor: &Actor, at_ms: u64) -> Result<(), SafetyError> {
        if !actor.source.is_human() {
            return Err(SafetyError::HumanOnly("恢复 AI 授权"));
        }
        if self.link == Link::Disconnected {
            return Err(SafetyError::Blocked(Block::Disconnected));
        }
        if self.gap {
            return Err(SafetyError::Blocked(Block::EventGap));
        }
        if !self.synced {
            return Err(SafetyError::Blocked(Block::AwaitingSync));
        }
        if let Some(operation) = self.unresolved_current() {
            return Err(SafetyError::ReconcileRequired(operation));
        }
        self.authorized = true;
        self.taken_over = false;
        self.emergency_stop = false;
        self.paused = false;
        self.audit.push_audit(
            at_ms,
            AuditAction::AiAuthorized,
            actor.clone(),
            None,
            "人工授权恢复 AI 控制",
            None,
            None,
        );
        Ok(())
    }

    fn check_proposal(&self, actor: &Actor) -> Result<(), SafetyError> {
        if self.link == Link::Disconnected {
            return Err(SafetyError::Blocked(Block::Disconnected));
        }
        if self.gap {
            return Err(SafetyError::Blocked(Block::EventGap));
        }
        if !self.synced {
            return Err(SafetyError::Blocked(Block::AwaitingSync));
        }
        if self.emergency_stop {
            return Err(SafetyError::Blocked(Block::EmergencyStop));
        }
        if let Some(operation) = self.unresolved_current() {
            return Err(SafetyError::Blocked(Block::Unresolved(operation)));
        }
        if !actor.source.is_human() {
            if self.taken_over {
                return Err(SafetyError::Blocked(Block::TakenOver));
            }
            if self.paused {
                return Err(SafetyError::Blocked(Block::Paused));
            }
            if !self.authorized {
                return Err(SafetyError::Blocked(Block::NotAuthorized));
            }
        }
        Ok(())
    }

    /// 即使断连、接管或急停同时生效，仍返回需要人工核对的当前操作。
    pub fn unresolved_current(&self) -> Option<OperationId> {
        let id = self.current?;
        let operation = self.operation(id)?;
        match operation.phase {
            Phase::Stopping
            | Phase::RollingBack
            | Phase::ResultUnknown
            | Phase::NotRecovered
            | Phase::Failed
            | Phase::Stopped => Some(id),
            _ => None,
        }
    }

    fn promote(&mut self, at_ms: u64) {
        if self.current.is_some() {
            return;
        }
        while let Some(id) = self.queue.pop_front() {
            let Some(index) = self.index.get(&id).copied() else {
                continue;
            };
            let phase = {
                let item = &self.operations[index];
                if item.phase == Phase::Cancelled {
                    continue;
                }
                match (item.intent.class, item.confirmation.is_some()) {
                    (OperationClass::Write | OperationClass::Gated, false) => {
                        Phase::AwaitingConfirmation
                    }
                    _ => Phase::Running,
                }
            };
            self.operations[index].phase = phase;
            let meta = self.operations[index].meta();
            if self.follow {
                self.focus = self.operations[index]
                    .intent
                    .targets
                    .first()
                    .map(|target| target.key.clone());
            }
            self.current = Some(id);
            let detail = if phase == Phase::AwaitingConfirmation {
                "等待人工确认"
            } else {
                "开始执行"
            };
            self.audit.push_audit(
                at_ms,
                AuditAction::Promoted,
                Actor::system("safety"),
                Some(&meta),
                detail,
                None,
                None,
            );
            break;
        }
    }

    fn finish_current(&mut self, at_ms: u64) {
        if let Some(id) = self.current.take() {
            if let (Some(sink), Some(item)) = (&self.audit.sink, self.operation(id)) {
                sink.closed(id, item.phase(), at_ms);
            }
            self.last = Some(id);
        }
        self.promote(at_ms);
    }

    fn cancel_queued(&mut self, actor: &Actor, at_ms: u64, reason: &str) -> usize {
        let ids: Vec<OperationId> = self.queue.drain(..).collect();
        let mut count = 0;
        for id in ids {
            let Some(index) = self.index.get(&id).copied() else {
                continue;
            };
            if self.operations[index].phase.is_terminal() {
                continue;
            }
            let meta = {
                let item = &mut self.operations[index];
                item.cancel_pending();
                item.confirmation = None;
                item.phase = Phase::Cancelled;
                item.stop_requested = false;
                item.finished_at_ms = Some(at_ms);
                item.outcome = Some(reason.to_owned());
                item.meta()
            };
            self.audit.push_audit(
                at_ms,
                AuditAction::Cancelled,
                actor.clone(),
                Some(&meta),
                reason.to_owned(),
                Some("已取消".into()),
                None,
            );
            count += 1;
        }
        count
    }

    fn interrupt_operations(&mut self, actor: &Actor, at_ms: u64, reason: &str) {
        self.cancel_queued(actor, at_ms, reason);
        let Some(operation) = self.current else {
            return;
        };
        let index = match self.index.get(&operation).copied() {
            Some(index) => index,
            None => return,
        };
        let (phase, in_flight, writes, meta) = {
            let item = &self.operations[index];
            (
                item.phase,
                item.in_flight_step,
                item.device_write_started,
                item.meta(),
            )
        };
        match phase {
            Phase::AwaitingConfirmation | Phase::Queued => {
                {
                    let item = &mut self.operations[index];
                    item.cancel_pending();
                    item.confirmation = None;
                    item.phase = Phase::Cancelled;
                    item.stop_requested = false;
                    item.finished_at_ms = Some(at_ms);
                    item.outcome = Some(reason.to_owned());
                }
                self.audit.push_audit(
                    at_ms,
                    AuditAction::Cancelled,
                    actor.clone(),
                    Some(&meta),
                    reason.to_owned(),
                    Some("已取消".into()),
                    None,
                );
                self.current = None;
                self.last = Some(operation);
            }
            Phase::Running if in_flight.is_none() && !writes => {
                self.operations[index].cancel_pending();
                self.operations[index].confirmation = None;
                self.operations[index].phase = Phase::Cancelled;
                self.operations[index].stop_requested = false;
                self.operations[index].finished_at_ms = Some(at_ms);
                self.operations[index].outcome = Some(reason.to_owned());
                self.audit.push_audit(
                    at_ms,
                    AuditAction::Cancelled,
                    actor.clone(),
                    Some(&meta),
                    reason.to_owned(),
                    Some("已取消".into()),
                    None,
                );
                self.current = None;
                self.last = Some(operation);
            }
            Phase::Running
            | Phase::Stopping
            | Phase::RollingBack
            | Phase::Failed
            | Phase::Stopped => {
                let progress;
                {
                    let item = &mut self.operations[index];
                    if let Some(step) = item.in_flight_step.take()
                        && item.steps[step] == StepState::InFlight
                    {
                        item.steps[step] = StepState::Unknown;
                    }
                    item.cancel_pending();
                    item.phase = Phase::ResultUnknown;
                    item.outcome = Some("结果未知".into());
                    item.diagnostic = Some(format!("{reason}，需核对在途结果"));
                    item.finished_at_ms = None;
                    progress = item.progress();
                }
                self.audit.push_audit_progress(
                    at_ms,
                    AuditAction::UnknownResult,
                    actor.clone(),
                    Some(&meta),
                    format!("{reason}，需要核对在途结果"),
                    Some(progress),
                    Some("结果未知".into()),
                    Some(format!("{reason}，需核对在途结果")),
                );
            }
            Phase::ResultUnknown
            | Phase::NotRecovered
            | Phase::Succeeded
            | Phase::Recovered
            | Phase::Cancelled => {}
        }
    }

    fn enter_gap(&mut self, actor: &Actor, at_ms: u64, detail: String) {
        self.gap = true;
        self.synced = false;
        self.authorized = false;
        self.audit.push_audit(
            at_ms,
            AuditAction::EventGap,
            actor.clone(),
            None,
            detail,
            None,
            None,
        );
        self.interrupt_operations(actor, at_ms, "事件缺口");
    }
}

impl Operation {
    fn meta(&self) -> OpMeta {
        OpMeta::from_intent(&self.intent)
    }
}

#[derive(Clone, Copy)]
enum StopCommand {
    Emergency,
    Takeover,
}
enum StopTransition {
    Keep,
    Wait,
    Verify,
    Cancel,
    Stop,
}

impl StopCommand {
    fn reason(self) -> &'static str {
        match self {
            Self::Emergency => "紧急停止",
            Self::Takeover => "人工接管",
        }
    }

    fn transition(&self, item: &Operation) -> StopTransition {
        use StopTransition::*;
        if matches!(self, Self::Takeover) && item.intent.actor.source.is_human() {
            return Keep;
        }
        match item.phase {
            Phase::AwaitingConfirmation | Phase::Queued => Cancel,
            Phase::Running if item.in_flight_step.is_some() => Wait,
            Phase::Running if item.device_write_started => Verify,
            Phase::Running => match self {
                Self::Emergency => Stop,
                Self::Takeover => Cancel,
            },
            Phase::Stopping
            | Phase::ResultUnknown
            | Phase::NotRecovered
            | Phase::RollingBack
            | Phase::Failed
            | Phase::Stopped
            | Phase::Succeeded
            | Phase::Recovered
            | Phase::Cancelled => Keep,
        }
    }
}
