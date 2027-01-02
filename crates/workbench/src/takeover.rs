//! AI 操作可见与人工接管安全状态机。
//!
//! 本模块只做工作台侧投影与安全闸门，不持有设备句柄，也不直接访问 RPC。
//! 服务端仍是执行授权与设备结果的最终裁决者；这里的职责是确保界面在展示、
//! 人工确认、中断、人工接管和恢复时不会绕过安全条件。
//!
//! # 接口说明
//!
//! 1. **连接与同步**：初始状态为断开。先调用 [`Safety::connect`]，再在取得
//!    权威快照与历史后使用 [`Safety::resync`] 提交真实水位。没有远程观察流的
//!    本机单次协作使用 [`Safety::sync_local`]，保留操作与审计且不补造水位。
//! 2. **人工授权**：首次同步或断连、事件缺口、接管、紧急停止之后，AI 操作
//!    默认阻断。人工核对在途结果并通过 [`Safety::authorize_ai`] 明确授权后，
//!    AI 才能重新提交命令。人工来源的恢复通道在同步完成后不受 AI 授权限制，
//!    但紧急停止仍会阻断所有新命令。
//! 3. **意图与确认**：AI 执行前先调用 [`Safety::propose`] 展示意图。普通查询
//!    可直接进入执行；写入及需确认的只读或本地操作进入待确认状态，只有人工调用
//!    [`Safety::confirm`] 才能开始。确认绑定目标、旧新值、参数摘要、步骤与
//!    配置/连接/写权绑定；目标或参数变化必须用 [`Safety::amend`] 修订，旧确认
//!    立即失效并要求重新确认。界面收到确认事件不等于人工批准，二者分开判定。
//! 4. **步骤与中断**：调用 [`Safety::begin_step`] 与 [`Safety::finish_step`]
//!    推进步骤。暂停阻止下一步；取消只撤销未执行步骤，已进入设备写入的步骤
//!    转为停止请求或结果未知。紧急停止立即阻止新命令并请求安全中止；人工
//!    接管撤销 AI 控制权、清空旧确认并取消排队命令。
//! 5. **事件送达与去重**：界面观察事件按序号接收，携带目标身份用于高亮与差异
//!    展示；重复或陈旧事件计入统计但不重复审计。发现序号缺口或服务端缺口通知时
//!    立即阻断 AI、取消排队命令，并把在途操作标记为结果未知；重连后必须先同步，
//!    再逐个对账（[`Safety::reconcile`] 或回滚流程），最后人工授权恢复。
//! 6. **恢复与审计**：已知失败可进入回滚；未恢复项既不能用空清单表示，也不能
//!    直接按成功或停止结案，未恢复期间 AI 持续阻断。所有连接、同步、确认、步骤、
//!    停止、接管、对账和恢复动作都以单调递增序号写入 [`Safety::audit`]，并可
//!    按任务筛选；观察事件与审计记录都携带目标身份，供界面高亮和差异回溯。
//!
//! 时间参数统一由调用方传入毫秒时间戳，便于桌面与测试使用同一套可控时钟。
//! 本模块不自动重试未知结果，也不在接管、断连或缺口后自行恢复 AI 控制。

use crate::identity::{DataKey, Generation};
use std::collections::HashSet;
use std::fmt;

mod audit;
mod state;
#[cfg(test)]
mod tests;

pub use audit::{AuditAction, AuditEntry, AuditSink};
pub use state::Safety;

/// 任务编号。用于把人工与 AI 的操作历史和审计归到同一任务。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TaskId(u64);

impl TaskId {
    /// 由调用方的任务编号构造。
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// 取得原始编号。
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// 操作编号。同一编号重复提交相同意图时幂等，不同意图时拒绝。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OperationId(u64);

impl OperationId {
    /// 由调用方的操作编号构造。
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// 取得原始编号。
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// 操作或事件的发起来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// 人工界面或桌面用户。
    Human,
    /// AI / MCP 调用。
    Ai,
    /// 脚本宿主。
    Script,
    /// 系统内部动作，例如连接监视或安全治理。
    System,
}

impl Source {
    /// 是否属于人工来源。
    pub const fn is_human(self) -> bool {
        matches!(self, Self::Human)
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Ai => "ai",
            Self::Script => "script",
            Self::System => "system",
        }
    }
}

/// 操作者身份，包含来源和用于审计的名称。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Actor {
    /// 来源类别。
    pub source: Source,
    /// 审计用名称，例如 `desktop` 或 `mcp:session-1`。
    pub name: String,
}

impl Actor {
    /// 人工操作者。
    pub fn human(name: impl Into<String>) -> Self {
        Self {
            source: Source::Human,
            name: name.into(),
        }
    }

    /// AI / MCP 操作者。
    pub fn ai(name: impl Into<String>) -> Self {
        Self {
            source: Source::Ai,
            name: name.into(),
        }
    }

    /// 脚本操作者。
    pub fn script(name: impl Into<String>) -> Self {
        Self {
            source: Source::Script,
            name: name.into(),
        }
    }

    /// 系统操作者。
    pub fn system(name: impl Into<String>) -> Self {
        Self {
            source: Source::System,
            name: name.into(),
        }
    }
}

impl fmt::Display for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.source.label(), self.name)
    }
}

/// 操作类别。写入与 `Gated` 要求人工确认，普通查询不需要。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationClass {
    /// 只读查询或观测。
    Query,
    /// 会改变 ECU 状态或设备配置的写入。
    Write,
    /// 需人工确认的操作，含只读、本地或临时切页。
    Gated,
}

/// 步骤对设备的影响类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    /// 仅本地整理或展示，不访问设备。
    Local,
    /// 读取设备。
    Read,
    /// 写入设备。
    Write,
    /// 改变连接、采集或配置，需审批且未知结果须人工核对。
    Control,
    /// 临时切换设备标定页，必须恢复并回读原页。
    PageSwitch,
}

/// 计划中的单个步骤。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// 展示给人工的步骤名称。
    pub label: String,
    /// 步骤影响类别。
    pub kind: StepKind,
}

impl Step {
    /// 构造步骤。
    pub fn new(label: impl Into<String>, kind: StepKind) -> Self {
        Self {
            label: label.into(),
            kind,
        }
    }
}

/// 参与确认绑定的脱敏参数。名称和值按原样保存，调用方应使用规范化文本。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parameter {
    /// 参数名。
    pub name: String,
    /// 脱敏后的参数值。
    pub value: String,
}

impl Parameter {
    /// 构造参数摘要项。
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
        }
    }
}

/// 操作目标。写入必须同时给出旧值与拟写值，便于展示差异和绑定确认。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// 工程内稳定身份，不使用显示名推断。
    pub key: DataKey,
    /// 旧值摘要；写入操作必填。
    pub before: Option<String>,
    /// 拟写值摘要；写入操作必填。
    pub after: Option<String>,
}

impl Target {
    /// 构造带旧值和新值的写入目标。
    pub fn write(key: DataKey, before: impl Into<String>, after: impl Into<String>) -> Self {
        Self {
            key,
            before: Some(before.into()),
            after: Some(after.into()),
        }
    }

    /// 构造只读目标。
    pub fn query(key: DataKey) -> Self {
        Self {
            key,
            before: None,
            after: None,
        }
    }
}

/// 确认绑定到的运行时上下文。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    /// 连接与配置代次。
    pub generation: Generation,
    /// 当前写权持有者；查询可为空。
    pub write_owner: String,
}

impl Binding {
    /// 构造确认绑定。
    pub fn new(generation: Generation, write_owner: impl Into<String>) -> Self {
        Self {
            generation,
            write_owner: write_owner.into(),
        }
    }
}

/// 操作前展示给人工的完整意图。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    /// 所属任务。
    pub task: TaskId,
    /// 操作编号。
    pub operation: OperationId,
    /// 稳定能力 ID。
    pub capability: String,
    /// 发起者。
    pub actor: Actor,
    /// 查询或写入。
    pub class: OperationClass,
    /// 目标通道，用于常驻状态栏展示。
    pub channel: String,
    /// 脱敏参数摘要，用于展示和确认绑定。
    pub summary: String,
    /// 规范化脱敏参数列表，顺序与文本均参与确认绑定。
    pub parameters: Vec<Parameter>,
    /// 目标对象与旧新差异。
    pub targets: Vec<Target>,
    /// 配置、连接与写权上下文。
    pub binding: Binding,
    /// 有序执行步骤。
    pub steps: Vec<Step>,
}

impl Intent {
    /// 校验意图字段与写入安全约束。
    pub fn validate(&self) -> Result<(), SafetyError> {
        fn text(value: &str) -> bool {
            !value.trim().is_empty() && !value.chars().any(char::is_control)
        }

        if !text(&self.capability) {
            return Err(SafetyError::InvalidIntent(
                "能力 ID 不能为空或含控制字符".into(),
            ));
        }
        if !text(&self.actor.name) {
            return Err(SafetyError::InvalidIntent(
                "操作者名称不能为空或含控制字符".into(),
            ));
        }
        if !text(&self.channel) {
            return Err(SafetyError::InvalidIntent(
                "目标通道不能为空或含控制字符".into(),
            ));
        }
        if !text(&self.summary) {
            return Err(SafetyError::InvalidIntent(
                "参数摘要不能为空或含控制字符".into(),
            ));
        }
        if self.steps.is_empty() {
            return Err(SafetyError::InvalidIntent("操作步骤不能为空".into()));
        }
        for (index, step) in self.steps.iter().enumerate() {
            if !text(&step.label) {
                return Err(SafetyError::InvalidIntent(format!(
                    "第 {index} 个步骤名称无效"
                )));
            }
        }
        for (index, parameter) in self.parameters.iter().enumerate() {
            if !text(&parameter.name) {
                return Err(SafetyError::InvalidIntent(format!(
                    "第 {index} 个参数名称无效"
                )));
            }
        }

        let mut seen = HashSet::new();
        for target in &self.targets {
            if !seen.insert(&target.key) {
                return Err(SafetyError::InvalidIntent(format!(
                    "目标重复：{} / {}",
                    target.key.channel, target.key.object
                )));
            }
            if self.class == OperationClass::Write
                && (target.before.is_none() || target.after.is_none())
            {
                return Err(SafetyError::InvalidIntent(format!(
                    "写入目标缺少旧值或拟写值：{}/{}",
                    target.key.channel, target.key.object
                )));
            }
        }

        match self.class {
            OperationClass::Write => {
                if self.targets.is_empty() {
                    return Err(SafetyError::InvalidIntent("写入操作必须有目标".into()));
                }
                if !self.steps.iter().any(|step| step.kind == StepKind::Write) {
                    return Err(SafetyError::InvalidIntent("写入操作缺少写入步骤".into()));
                }
                if !text(&self.binding.write_owner) {
                    return Err(SafetyError::InvalidIntent(
                        "写入操作必须绑定写权持有者".into(),
                    ));
                }
            }
            OperationClass::Query => {
                if self.steps.iter().any(|step| {
                    matches!(
                        step.kind,
                        StepKind::Write | StepKind::PageSwitch | StepKind::Control
                    )
                }) {
                    return Err(SafetyError::InvalidIntent(
                        "查询操作不能包含写入步骤".into(),
                    ));
                }
            }
            OperationClass::Gated => {
                if self.steps.iter().any(|step| step.kind == StepKind::Write) {
                    return Err(SafetyError::InvalidIntent(
                        "需确认的只读或本地操作不能包含写入步骤".into(),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// 观察通道连接状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Link {
    /// 未连接。
    #[default]
    Disconnected,
    /// 已连接，但可能仍需同步快照与历史。
    Connected,
}

/// 操作所处阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// 在队列中等待前序操作结束。
    Queued,
    /// 等待人工确认。
    AwaitingConfirmation,
    /// 已确认或无需确认，可开始步骤。
    Running,
    /// 已请求停止，等待在途步骤结束。
    Stopping,
    /// 已停止，且没有已写入项需要后续处理。
    Stopped,
    /// 正在对已写项逆序恢复。
    RollingBack,
    /// 恢复完成并核对。
    Recovered,
    /// 恢复结束但仍有未恢复项。
    NotRecovered,
    /// 全部步骤完成。
    Succeeded,
    /// 操作失败，需查看诊断或进入恢复。
    Failed,
    /// 无法判断设备最终状态，禁止自动重试。
    ResultUnknown,
    /// 未执行或仅执行局部步骤后取消。
    Cancelled,
}

impl Phase {
    fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded
                | Self::Failed
                | Self::Stopped
                | Self::Recovered
                | Self::NotRecovered
                | Self::Cancelled
        )
    }
}

/// 单个步骤的执行状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    /// 尚未开始。
    Pending,
    /// 正在执行，可能已经下发设备请求。
    InFlight,
    /// 已成功完成。
    Done,
    /// 执行失败。
    Failed,
    /// 被停止请求终止。
    Stopped,
    /// 结果无法确认。
    Unknown,
    /// 因取消、停止或接管而不再执行。
    Cancelled,
}

/// 操作进度快照。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// 已成功完成的步骤数。
    pub completed: usize,
    /// 计划步骤总数。
    pub total: usize,
    /// 当前在途步骤下标。
    pub in_flight: Option<usize>,
    /// 未执行而取消的步骤数。
    pub cancelled: usize,
}

/// 一次操作的可展示状态与只读历史。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation {
    id: OperationId,
    intent: Intent,
    phase: Phase,
    steps: Vec<StepState>,
    in_flight_step: Option<usize>,
    device_write_started: bool,
    stop_requested: bool,
    confirmation: Option<Confirmation>,
    proposed_at_ms: u64,
    started_at_ms: Option<u64>,
    finished_at_ms: Option<u64>,
    outcome: Option<String>,
    diagnostic: Option<String>,
    unrestored: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Confirmation {
    actor: Actor,
    at_ms: u64,
}

impl Operation {
    fn new(intent: Intent, proposed_at_ms: u64) -> Self {
        let steps = vec![StepState::Pending; intent.steps.len()];
        Self {
            id: intent.operation,
            intent,
            phase: Phase::Queued,
            steps,
            in_flight_step: None,
            device_write_started: false,
            stop_requested: false,
            confirmation: None,
            proposed_at_ms,
            started_at_ms: None,
            finished_at_ms: None,
            outcome: None,
            diagnostic: None,
            unrestored: Vec::new(),
        }
    }

    /// 操作编号。
    pub fn id(&self) -> OperationId {
        self.id
    }

    /// 操作意图，含目标、旧新值、参数与步骤。
    pub fn intent(&self) -> &Intent {
        &self.intent
    }

    /// 当前阶段。
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// 计划步骤。
    pub fn steps(&self) -> &[Step] {
        &self.intent.steps
    }

    /// 每个步骤的当前状态。
    pub fn step_states(&self) -> &[StepState] {
        &self.steps
    }

    /// 汇总进度。
    pub fn progress(&self) -> Progress {
        Progress {
            completed: self
                .steps
                .iter()
                .filter(|state| **state == StepState::Done)
                .count(),
            total: self.steps.len(),
            in_flight: self.in_flight_step,
            cancelled: self
                .steps
                .iter()
                .filter(|state| **state == StepState::Cancelled)
                .count(),
        }
    }

    /// 当前在途步骤；否则为运行中第一个待执行步骤。
    pub fn current_step(&self) -> Option<usize> {
        if let Some(index) = self.in_flight_step {
            return Some(index);
        }
        if self.phase == Phase::Running {
            return self
                .steps
                .iter()
                .position(|state| *state == StepState::Pending);
        }
        None
    }

    /// 是否已请求停止。
    pub fn stop_requested(&self) -> bool {
        self.stop_requested
    }

    /// 是否已经进入过写入步骤；进入后取消不能假装没有设备副作用。
    pub fn device_write_started(&self) -> bool {
        self.device_write_started
    }

    /// 人工确认者；未确认或确认已失效时为空。
    pub fn confirmed_by(&self) -> Option<&Actor> {
        self.confirmation
            .as_ref()
            .map(|confirmation| &confirmation.actor)
    }

    /// 人工确认时刻。
    pub fn confirmed_at_ms(&self) -> Option<u64> {
        self.confirmation
            .as_ref()
            .map(|confirmation| confirmation.at_ms)
    }

    /// 意图展示时刻。
    pub const fn proposed_at_ms(&self) -> u64 {
        self.proposed_at_ms
    }

    /// 首次开始步骤的时刻。
    pub const fn started_at_ms(&self) -> Option<u64> {
        self.started_at_ms
    }

    /// 完成并闭合的时刻；仍有后续恢复时保持为空。
    pub const fn finished_at_ms(&self) -> Option<u64> {
        self.finished_at_ms
    }

    /// 结果摘要。
    pub fn outcome(&self) -> Option<&str> {
        self.outcome.as_deref()
    }

    /// 失败、未知或恢复诊断。
    pub fn diagnostic(&self) -> Option<&str> {
        self.diagnostic.as_deref()
    }

    /// 仍未恢复的逐项原因。
    pub fn unrestored(&self) -> &[String] {
        &self.unrestored
    }

    fn has_pending(&self) -> bool {
        self.steps.contains(&StepState::Pending)
    }

    fn cancel_pending(&mut self) {
        for state in &mut self.steps {
            if *state == StepState::Pending {
                *state = StepState::Cancelled;
            }
        }
    }
}

/// 步骤结束结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    /// 步骤成功完成。
    Succeeded,
    /// 步骤被停止。
    Stopped {
        /// 停止原因或核对说明。
        detail: String,
    },
    /// 步骤失败。
    Failed {
        /// 失败诊断。
        detail: String,
    },
    /// 步骤结果无法确认。
    Unknown {
        /// 需要核对的说明。
        detail: String,
    },
}

/// 取消操作的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelOutcome {
    /// 尚未开始设备副作用，操作已撤销。
    Cancelled,
    /// 在途步骤无法直接撤销，已转为停止请求。
    StopRequested,
    /// 已进入写入但尚未核对结果，转入结果未知。
    ResultUnknown,
}

/// 在途或未恢复操作的人工对账结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reconcile {
    /// 核对确认操作已成功完成。
    Succeeded,
    /// 核对确认操作已停止。
    Stopped {
        /// 停止或核对说明。
        detail: String,
    },
    /// 核对确认操作失败。
    Failed {
        /// 失败诊断。
        detail: String,
    },
    /// 核对确认已恢复。
    Recovered,
    /// 核对确认仍有未恢复项；列表不得为空。
    Unrecovered {
        /// 逐项未恢复原因。
        items: Vec<String>,
    },
    /// 核对后仍无法判断结果，保持阻断。
    Unknown {
        /// 仍需核对的说明。
        detail: String,
    },
}

/// 观察到的操作事件类型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObservedKind {
    /// 操作意图已展示。
    Intent,
    /// 请求人工确认。
    ConfirmationRequest,
    /// 人工已确认。
    Confirmed,
    /// 人工已拒绝。
    Denied,
    /// 操作结果。
    Result {
        /// 结果摘要。
        detail: String,
    },
    /// 诊断或异常。
    Diagnostic {
        /// 稳定诊断码。
        code: String,
        /// 可读说明。
        message: String,
    },
    /// 服务端通知发生了事件缺口。
    Gap {
        /// 被跳过的条数。
        skipped: u64,
    },
}

/// 从共享操作流送达界面的单条事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedEvent {
    /// 观察流序号，每个同步周期从 1 开始。
    pub seq: u64,
    /// 事件时刻，毫秒。
    pub at_ms: u64,
    /// 所属任务。
    pub task: TaskId,
    /// 操作编号。
    pub operation: OperationId,
    /// 发起者。
    pub actor: Actor,
    /// 稳定能力 ID。
    pub capability: String,
    /// 目标通道。
    pub channel: String,
    /// 脱敏参数摘要。
    pub summary: String,
    /// 事件涉及的目标，用于界面高亮与差异展示。
    pub targets: Vec<Target>,
    /// 服务端报告的进度。
    pub progress: Option<Progress>,
    /// 事件类型。
    pub kind: ObservedKind,
}

/// 单条观察事件的接收结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// 按序接收并记录。
    Accepted,
    /// 重复或陈旧序号，已忽略。
    Duplicate(u64),
    /// 序号跳跃，需要同步快照与历史。
    Gap {
        /// 期望序号。
        expected: u64,
        /// 实际收到的序号。
        got: u64,
    },
    /// 服务端明确报告缺口。
    ReportedGap {
        /// 被跳过的条数。
        skipped: u64,
    },
    /// 观察界面未连接。
    Offline,
    /// 尚未同步或正在等待重同步。
    NeedsSync,
    /// 序号空间已经耗尽。
    Exhausted,
}

/// 观察流计数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// 按序接收的事件数。
    pub delivered: u64,
    /// 忽略的重复或陈旧事件数。
    pub duplicate_events: u64,
    /// 检测到的缺口次数。
    pub gaps: u64,
    /// 成功同步次数。
    pub resyncs: u64,
    /// 幂等忽略的重复意图提交数。
    pub duplicate_proposals: u64,
}

/// AI 操作当前的阻断原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    /// 观察界面未连接。
    Disconnected,
    /// 观察流出现缺口，等待同步。
    EventGap,
    /// 已连接但尚未同步快照与历史。
    AwaitingSync,
    /// 紧急停止已触发。
    EmergencyStop,
    /// 已由人工接管。
    TakenOver,
    /// 已暂停。
    Paused,
    /// 尚未获得人工 AI 授权。
    NotAuthorized,
    /// 指定操作仍有无需等待的在途或恢复事项。
    Unresolved(OperationId),
}

impl fmt::Display for Block {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disconnected => f.write_str("观测界面未连接"),
            Self::EventGap => f.write_str("观测流出现缺口，需要同步快照与历史"),
            Self::AwaitingSync => f.write_str("观测界面尚未同步快照与历史"),
            Self::EmergencyStop => f.write_str("紧急停止已触发，需人工授权恢复"),
            Self::TakenOver => f.write_str("已由人工接管，AI 控制权未恢复"),
            Self::Paused => f.write_str("操作已暂停，下一步被阻止"),
            Self::NotAuthorized => f.write_str("AI 操作尚未获得人工授权"),
            Self::Unresolved(id) => write!(f, "操作 #{} 仍有在途或未恢复结果，需先核对", id.get()),
        }
    }
}

/// 状态栏常驻状态快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// 观察通道连接状态。
    pub link: Link,
    /// 是否已完成同步。
    pub synced: bool,
    /// AI 当前是否可提交新操作。
    pub ai_allowed: bool,
    /// 当前阻断原因；可提交时为 `None`。
    pub block: Option<Block>,
    /// 紧急停止锁存。
    pub emergency_stop: bool,
    /// 人工接管锁存。
    pub taken_over: bool,
    /// 暂停状态。
    pub paused: bool,
    /// 当前操作或待核对操作。
    pub current: Option<Operation>,
    /// 最近一次闭合的操作。
    pub last: Option<Operation>,
    /// 排队操作数。
    pub queued: usize,
    /// 是否处于自动跟随定位。
    pub follow: bool,
    /// 当前高亮目标。
    pub focus: Option<DataKey>,
}

/// 安全状态机错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SafetyError {
    /// 当前安全闸门阻止操作。
    Blocked(Block),
    /// 该动作只能由人工执行。
    HumanOnly(&'static str),
    /// 意图字段或未恢复列表无效。
    InvalidIntent(String),
    /// 操作编号不存在。
    UnknownOperation(OperationId),
    /// 同一操作编号携带了不同意图。
    OperationConflict(OperationId),
    /// 操作当前不在执行槽位。
    NotCurrent(OperationId),
    /// 操作阶段不允许该动作。
    InvalidPhase {
        /// 操作编号。
        operation: OperationId,
        /// 当前阶段。
        phase: Phase,
    },
    /// 查询操作不需要人工确认。
    ConfirmationNotRequired(OperationId),
    /// 没有可开始的待执行步骤。
    NoPendingStep(OperationId),
    /// 已有步骤在途。
    StepInFlight(OperationId),
    /// 必须先核对未知或未恢复结果。
    ReconcileRequired(OperationId),
    /// 没有进入设备写入，无需回滚。
    NothingToRollBack(OperationId),
    /// 观察事件序号空间耗尽。
    SequenceExhausted,
}

impl fmt::Display for SafetyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blocked(block) => write!(f, "{block}"),
            Self::HumanOnly(action) => write!(f, "{action}只能由人工执行"),
            Self::InvalidIntent(detail) => write!(f, "操作意图无效：{detail}"),
            Self::UnknownOperation(id) => write!(f, "未知操作 #{}", id.get()),
            Self::OperationConflict(id) => {
                write!(f, "操作 #{} 已存在且参数不同，禁止覆盖或重放", id.get())
            }
            Self::NotCurrent(id) => write!(f, "操作 #{} 当前不在执行槽位", id.get()),
            Self::InvalidPhase { operation, phase } => {
                write!(
                    f,
                    "操作 #{} 当前阶段为 {phase:?}，不允许该动作",
                    operation.get()
                )
            }
            Self::ConfirmationNotRequired(id) => {
                write!(f, "操作 #{} 是查询，不需要人工确认", id.get())
            }
            Self::NoPendingStep(id) => write!(f, "操作 #{} 没有待执行步骤", id.get()),
            Self::StepInFlight(id) => write!(f, "操作 #{} 已有步骤在途", id.get()),
            Self::ReconcileRequired(id) => {
                write!(f, "操作 #{} 必须先核对在途或未恢复结果", id.get())
            }
            Self::NothingToRollBack(id) => {
                write!(f, "操作 #{} 没有进入设备写入，无需回滚", id.get())
            }
            Self::SequenceExhausted => f.write_str("观察事件序号空间已耗尽"),
        }
    }
}

impl std::error::Error for SafetyError {}
