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
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;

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

    fn meta(&self) -> OpMeta {
        OpMeta::from_intent(&self.intent)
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
    audit: Vec<AuditEntry>,
    audit_seq: u64,
}

#[derive(Clone)]
struct OpMeta {
    task: TaskId,
    operation: OperationId,
    capability: String,
    channel: String,
    summary: String,
    targets: Vec<DataKey>,
}

impl OpMeta {
    fn from_intent(intent: &Intent) -> Self {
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
            audit: Vec::new(),
            audit_seq: 0,
        }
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
        &self.audit
    }

    /// 按任务筛选审计记录。
    pub fn audit_for_task(&self, task: TaskId) -> impl Iterator<Item = &AuditEntry> + '_ {
        self.audit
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
        self.push_audit(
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
        self.push_audit(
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
        self.push_audit(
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
        self.push_audit(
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
        self.push_audit_progress(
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
        self.push_audit(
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
        self.push_audit(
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
        self.push_audit(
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
        self.push_audit(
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
            self.push_audit(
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
        self.push_audit_progress(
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
        self.push_audit_progress(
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
            self.push_audit(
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
            self.push_audit(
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
        self.push_audit(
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
        self.push_audit(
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
            self.push_audit(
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
                self.push_audit(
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
                    self.push_audit(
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
                    self.push_audit_progress(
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
                self.push_audit(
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
        if !actor.source.is_human() {
            return Err(SafetyError::HumanOnly("紧急停止"));
        }
        let first = !self.emergency_stop;
        self.emergency_stop = true;
        self.authorized = false;
        self.paused = false;
        if first {
            self.push_audit(
                at_ms,
                AuditAction::EmergencyStopped,
                actor.clone(),
                None,
                "紧急停止：立即阻止新命令并请求安全中止",
                None,
                None,
            );
        }
        self.cancel_queued(actor, at_ms, "紧急停止，取消排队命令");
        let Some(operation) = self.current else {
            return Ok(());
        };
        let index = match self.index.get(&operation).copied() {
            Some(index) => index,
            None => return Ok(()),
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
                    item.outcome = Some("紧急停止".into());
                }
                self.push_audit(
                    at_ms,
                    AuditAction::Cancelled,
                    actor.clone(),
                    Some(&meta),
                    "紧急停止，取消未执行操作",
                    Some("已取消".into()),
                    None,
                );
                self.finish_current(at_ms);
            }
            Phase::Running => {
                if in_flight.is_some() {
                    self.operations[index].phase = Phase::Stopping;
                    self.operations[index].stop_requested = true;
                    self.operations[index].cancel_pending();
                    self.operations[index].outcome = Some("紧急停止待确认".into());
                    self.push_audit(
                        at_ms,
                        AuditAction::StopRequested,
                        actor.clone(),
                        Some(&meta),
                        "紧急停止：等待在途步骤结束",
                        Some("停止中".into()),
                        None,
                    );
                } else if writes {
                    let progress;
                    {
                        let item = &mut self.operations[index];
                        item.cancel_pending();
                        item.phase = Phase::ResultUnknown;
                        item.stop_requested = true;
                        item.outcome = Some("结果未知".into());
                        item.diagnostic = Some("紧急停止发生在写入后，需核对设备状态".into());
                        item.finished_at_ms = None;
                        progress = item.progress();
                    }
                    self.push_audit_progress(
                        at_ms,
                        AuditAction::UnknownResult,
                        actor.clone(),
                        Some(&meta),
                        "紧急停止发生在写入后，需核对设备状态",
                        Some(progress),
                        Some("结果未知".into()),
                        Some("紧急停止发生在写入后，需核对设备状态".into()),
                    );
                } else {
                    {
                        let item = &mut self.operations[index];
                        item.cancel_pending();
                        item.phase = Phase::Stopped;
                        item.stop_requested = false;
                        item.finished_at_ms = Some(at_ms);
                        item.outcome = Some("紧急停止".into());
                    }
                    self.push_audit(
                        at_ms,
                        AuditAction::Stopped,
                        actor.clone(),
                        Some(&meta),
                        "操作已停止",
                        Some("已停止".into()),
                        None,
                    );
                    self.finish_current(at_ms);
                }
            }
            Phase::Stopping => {
                self.operations[index].stop_requested = true;
            }
            Phase::ResultUnknown
            | Phase::NotRecovered
            | Phase::RollingBack
            | Phase::Failed
            | Phase::Stopped => {}
            Phase::Succeeded | Phase::Recovered | Phase::Cancelled => {}
        }
        Ok(())
    }

    /// 人工接管：撤销 AI 控制权，清空未开始确认、取消排队命令并停止 AI 在途操作。
    pub fn takeover(&mut self, actor: &Actor, at_ms: u64) -> Result<(), SafetyError> {
        if !actor.source.is_human() {
            return Err(SafetyError::HumanOnly("人工接管"));
        }
        let first = !self.taken_over;
        self.taken_over = true;
        self.authorized = false;
        if first {
            self.push_audit(
                at_ms,
                AuditAction::TakenOver,
                actor.clone(),
                None,
                "人工接管：撤销 AI 控制权，旧确认与排队命令失效",
                None,
                None,
            );
        }
        self.cancel_queued(actor, at_ms, "人工接管，旧排队命令失效");
        let Some(operation) = self.current else {
            return Ok(());
        };
        let index = match self.index.get(&operation).copied() {
            Some(index) => index,
            None => return Ok(()),
        };
        let (phase, in_flight, writes, source, meta) = {
            let item = &self.operations[index];
            (
                item.phase,
                item.in_flight_step,
                item.device_write_started,
                item.intent.actor.source,
                item.meta(),
            )
        };
        if source.is_human() {
            return Ok(());
        }
        match phase {
            Phase::AwaitingConfirmation | Phase::Queued => {
                {
                    let item = &mut self.operations[index];
                    item.cancel_pending();
                    item.confirmation = None;
                    item.phase = Phase::Cancelled;
                    item.stop_requested = false;
                    item.finished_at_ms = Some(at_ms);
                    item.outcome = Some("人工接管".into());
                }
                self.push_audit(
                    at_ms,
                    AuditAction::Cancelled,
                    actor.clone(),
                    Some(&meta),
                    "人工接管，取消未执行操作",
                    Some("已取消".into()),
                    None,
                );
                self.finish_current(at_ms);
            }
            Phase::Running => {
                if in_flight.is_some() {
                    self.operations[index].phase = Phase::Stopping;
                    self.operations[index].stop_requested = true;
                    self.operations[index].cancel_pending();
                    self.operations[index].outcome = Some("人工接管待确认".into());
                    self.push_audit(
                        at_ms,
                        AuditAction::StopRequested,
                        actor.clone(),
                        Some(&meta),
                        "人工接管：停止在途步骤",
                        Some("停止中".into()),
                        None,
                    );
                } else if writes {
                    let progress;
                    {
                        let item = &mut self.operations[index];
                        item.cancel_pending();
                        item.phase = Phase::ResultUnknown;
                        item.stop_requested = true;
                        item.outcome = Some("结果未知".into());
                        item.diagnostic = Some("人工接管发生在写入后，需核对在途结果".into());
                        item.finished_at_ms = None;
                        progress = item.progress();
                    }
                    self.push_audit_progress(
                        at_ms,
                        AuditAction::UnknownResult,
                        actor.clone(),
                        Some(&meta),
                        "人工接管发生在写入后，需核对在途结果",
                        Some(progress),
                        Some("结果未知".into()),
                        Some("人工接管发生在写入后，需核对在途结果".into()),
                    );
                } else {
                    {
                        let item = &mut self.operations[index];
                        item.cancel_pending();
                        item.confirmation = None;
                        item.phase = Phase::Cancelled;
                        item.stop_requested = false;
                        item.finished_at_ms = Some(at_ms);
                        item.outcome = Some("人工接管".into());
                    }
                    self.push_audit(
                        at_ms,
                        AuditAction::Cancelled,
                        actor.clone(),
                        Some(&meta),
                        "人工接管，取消未执行步骤",
                        Some("已取消".into()),
                        None,
                    );
                    self.finish_current(at_ms);
                }
            }
            Phase::Stopping => {
                self.operations[index].stop_requested = true;
            }
            Phase::ResultUnknown
            | Phase::NotRecovered
            | Phase::RollingBack
            | Phase::Failed
            | Phase::Stopped => {}
            Phase::Succeeded | Phase::Recovered | Phase::Cancelled => {}
        }
        Ok(())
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
            item.unrestored.clear();
        }
        self.push_audit(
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
        self.push_audit_progress(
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
        self.push_audit_progress(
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
        self.push_audit(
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
            self.push_audit(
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
            self.push_audit(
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
                self.push_audit(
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
                self.push_audit(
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
                self.push_audit_progress(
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
        self.push_audit(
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

    #[allow(clippy::too_many_arguments)]
    fn push_audit(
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
    fn push_audit_progress(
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
        self.audit_seq += 1;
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
        self.audit.push(AuditEntry {
            seq: self.audit_seq,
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
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Kind;

    fn generation() -> Generation {
        Generation {
            instance: 1,
            epoch: 1,
            revision: 1,
        }
    }

    fn key(object: &str) -> DataKey {
        DataKey {
            project: "p".into(),
            source: "ecu".into(),
            channel: "A".into(),
            kind: Kind::Calibration,
            object: object.into(),
        }
    }

    fn human() -> Actor {
        Actor::human("ui")
    }

    fn ai() -> Actor {
        Actor::ai("mcp")
    }

    fn write_intent(operation: u64, task: u64, object: &str) -> Intent {
        Intent {
            task: TaskId::new(task),
            operation: OperationId::new(operation),
            capability: "calibration.write".into(),
            actor: ai(),
            class: OperationClass::Write,
            channel: "A".into(),
            summary: format!("{object} 1.5 → 2.5"),
            parameters: vec![Parameter::new("value", "2.5")],
            targets: vec![Target::write(key(object), "1.5", "2.5")],
            binding: Binding::new(generation(), "human:ui"),
            steps: vec![
                Step::new("选择", StepKind::Local),
                Step::new("写入", StepKind::Write),
                Step::new("读回", StepKind::Read),
                Step::new("审计", StepKind::Local),
            ],
        }
    }

    fn query_intent(operation: u64, task: u64) -> Intent {
        Intent {
            task: TaskId::new(task),
            operation: OperationId::new(operation),
            capability: "calibration.read".into(),
            actor: ai(),
            class: OperationClass::Query,
            channel: "A".into(),
            summary: "读取 rpm".into(),
            parameters: vec![],
            targets: vec![Target::query(key("rpm"))],
            binding: Binding::new(generation(), ""),
            steps: vec![
                Step::new("选择", StepKind::Local),
                Step::new("读取", StepKind::Read),
            ],
        }
    }

    fn human_query(operation: u64, task: u64) -> Intent {
        let mut intent = query_intent(operation, task);
        intent.actor = human();
        intent
    }

    fn gated_query(operation: u64, task: u64) -> Intent {
        let mut intent = query_intent(operation, task);
        intent.class = OperationClass::Gated;
        intent
    }

    fn ready() -> Safety {
        let mut safety = Safety::new();
        safety.connect(1);
        safety.resync(0, 2).expect("同步");
        safety.authorize_ai(&human(), 3).expect("授权");
        safety
    }

    fn observed(seq: u64, task: u64, operation: u64, kind: ObservedKind) -> ObservedEvent {
        ObservedEvent {
            seq,
            at_ms: 100 + seq,
            task: TaskId::new(task),
            operation: OperationId::new(operation),
            actor: ai(),
            capability: "calibration.write".into(),
            channel: "A".into(),
            summary: "kp 1.5 → 2.5".into(),
            targets: vec![Target::write(key("kp"), "1.5", "2.5")],
            progress: None,
            kind,
        }
    }

    #[test]
    fn lifecycle_requires_sync_and_human_authorization_for_ai() {
        let mut safety = Safety::new();
        assert_eq!(safety.link(), Link::Disconnected);
        assert_eq!(safety.block(), Some(Block::Disconnected));

        safety.connect(1);
        assert_eq!(safety.block(), Some(Block::AwaitingSync));
        assert_eq!(
            safety.authorize_ai(&human(), 2),
            Err(SafetyError::Blocked(Block::AwaitingSync))
        );
        safety.resync(0, 3).expect("同步");
        assert_eq!(safety.block(), Some(Block::NotAuthorized));
        assert_eq!(
            safety.propose(query_intent(1, 1), 4),
            Err(SafetyError::Blocked(Block::NotAuthorized))
        );

        assert!(safety.propose(human_query(2, 1), 5).is_ok());
        assert_eq!(safety.current().expect("当前操作").phase(), Phase::Running);
        safety.authorize_ai(&human(), 6).expect("授权");
        assert!(safety.ai_allowed());
    }

    #[test]
    fn write_confirmation_is_human_bound_and_amend_requires_reconfirm() {
        let mut safety = ready();
        safety.propose(write_intent(1, 7, "kp"), 10).expect("提交");
        assert_eq!(
            safety.current().expect("当前").phase(),
            Phase::AwaitingConfirmation
        );
        assert_eq!(
            safety.confirm(&ai(), OperationId::new(1), 11),
            Err(SafetyError::HumanOnly("人工确认"))
        );
        safety
            .confirm(&human(), OperationId::new(1), 12)
            .expect("确认");
        assert_eq!(safety.current().expect("当前").phase(), Phase::Running);
        let audit_count = safety.audit().len();
        safety
            .confirm(&human(), OperationId::new(1), 13)
            .expect("重复确认幂等");
        assert_eq!(safety.audit().len(), audit_count);

        let mut changed = write_intent(1, 7, "kp");
        changed.targets[0].after = Some("3.0".into());
        changed.parameters[0].value = "3.0".into();
        safety
            .amend(&ai(), OperationId::new(1), changed, 14)
            .expect("修订");
        assert_eq!(
            safety.current().expect("当前").phase(),
            Phase::AwaitingConfirmation
        );
        assert!(
            safety
                .operation(OperationId::new(1))
                .expect("操作")
                .confirmed_by()
                .is_none()
        );
        safety
            .confirm(&human(), OperationId::new(1), 15)
            .expect("重新确认");
        assert_eq!(safety.begin_step(OperationId::new(1), 16).expect("开始"), 0);
        assert_eq!(
            safety.amend(&ai(), OperationId::new(1), write_intent(1, 7, "kp"), 17),
            Err(SafetyError::InvalidPhase {
                operation: OperationId::new(1),
                phase: Phase::Running,
            })
        );
    }

    #[test]
    fn observed_confirmation_never_replaces_human_approval() {
        let mut safety = ready();
        safety.propose(write_intent(1, 60, "kp"), 10).expect("提交");
        assert_eq!(
            safety.observe(observed(1, 60, 1, ObservedKind::ConfirmationRequest)),
            Delivery::Accepted
        );
        assert_eq!(
            safety.observe(observed(2, 60, 1, ObservedKind::Confirmed)),
            Delivery::Accepted
        );
        assert_eq!(
            safety.current().expect("当前").phase(),
            Phase::AwaitingConfirmation
        );
        assert!(
            safety
                .operation(OperationId::new(1))
                .expect("操作")
                .confirmed_by()
                .is_none()
        );
    }

    #[test]
    fn delivery_deduplicates_events_and_gap_requires_resync_reconcile_and_authorization() {
        let mut safety = ready();
        safety.propose(query_intent(1, 9), 10).expect("提交");
        safety.begin_step(OperationId::new(1), 11).expect("开始");
        assert_eq!(
            safety.observe(observed(1, 9, 1, ObservedKind::Intent)),
            Delivery::Accepted
        );
        let observed_audit = safety
            .audit()
            .iter()
            .rev()
            .find(|entry| entry.action == AuditAction::Observed)
            .expect("观察审计");
        assert_eq!(observed_audit.targets, vec![key("kp")]);
        assert_eq!(
            safety.observe(observed(1, 9, 1, ObservedKind::Intent)),
            Delivery::Duplicate(1)
        );
        assert_eq!(
            safety.observe(observed(3, 9, 1, ObservedKind::Intent)),
            Delivery::Gap {
                expected: 2,
                got: 3,
            }
        );
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::ResultUnknown
        );
        assert_eq!(safety.block(), Some(Block::EventGap));
        assert_eq!(
            safety.observe(observed(2, 9, 1, ObservedKind::Intent)),
            Delivery::NeedsSync
        );
        assert_eq!(
            safety.authorize_ai(&human(), 20),
            Err(SafetyError::Blocked(Block::EventGap))
        );
        safety.resync(2, 21).expect("重新同步");
        assert_eq!(safety.block(), Some(Block::Unresolved(OperationId::new(1))));
        assert_eq!(
            safety.authorize_ai(&human(), 22),
            Err(SafetyError::ReconcileRequired(OperationId::new(1)))
        );
        safety
            .reconcile(
                &human(),
                OperationId::new(1),
                Reconcile::Stopped {
                    detail: "核对无设备副作用".into(),
                },
                23,
            )
            .expect("对账");
        assert!(safety.current().is_none());
        assert_eq!(safety.block(), Some(Block::NotAuthorized));
        assert_eq!(
            safety.observe(observed(3, 9, 1, ObservedKind::Intent)),
            Delivery::Accepted
        );
        safety.authorize_ai(&human(), 24).expect("人工授权");
        assert!(safety.ai_allowed());
    }

    #[test]
    fn disconnect_marks_in_flight_unknown_cancels_queue_and_requires_manual_recovery() {
        let mut safety = ready();
        safety.propose(write_intent(1, 10, "kp"), 10).expect("提交");
        safety
            .confirm(&human(), OperationId::new(1), 11)
            .expect("确认");
        safety.begin_step(OperationId::new(1), 12).expect("选择");
        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 13)
            .expect("选择完成");
        safety.begin_step(OperationId::new(1), 14).expect("写入");
        safety.propose(query_intent(2, 10), 15).expect("排队");

        safety.disconnect(16);
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::ResultUnknown
        );
        assert_eq!(
            safety.operation(OperationId::new(2)).expect("排队").phase(),
            Phase::Cancelled
        );
        assert_eq!(
            safety.current().map(Operation::id),
            Some(OperationId::new(1))
        );
        assert_eq!(safety.block(), Some(Block::Disconnected));
        assert_eq!(
            safety.begin_step(OperationId::new(1), 17),
            Err(SafetyError::Blocked(Block::Disconnected))
        );

        safety.connect(18);
        assert_eq!(safety.block(), Some(Block::AwaitingSync));
        safety.resync(0, 19).expect("重同步");
        assert_eq!(
            safety.authorize_ai(&human(), 20),
            Err(SafetyError::ReconcileRequired(OperationId::new(1)))
        );
        safety
            .reconcile(&human(), OperationId::new(1), Reconcile::Succeeded, 21)
            .expect("对账");
        assert_eq!(safety.block(), Some(Block::NotAuthorized));
        safety.authorize_ai(&human(), 22).expect("授权");
        assert!(safety.ai_allowed());
        assert!(
            safety
                .audit()
                .iter()
                .any(|entry| entry.action == AuditAction::UnknownResult)
        );
    }

    #[test]
    fn pause_cancel_and_rollback_preserve_unexecuted_steps() {
        let mut safety = ready();
        safety.propose(write_intent(1, 11, "kp"), 10).expect("提交");
        safety
            .confirm(&human(), OperationId::new(1), 11)
            .expect("确认");
        safety.begin_step(OperationId::new(1), 12).expect("选择");
        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 13)
            .expect("选择完成");
        safety.pause(&human(), 14).expect("暂停");
        assert_eq!(
            safety.begin_step(OperationId::new(1), 15),
            Err(SafetyError::Blocked(Block::Paused))
        );
        assert_eq!(
            safety.resume(&ai(), 16),
            Err(SafetyError::HumanOnly("恢复操作"))
        );
        safety.resume(&human(), 17).expect("恢复");
        assert_eq!(safety.begin_step(OperationId::new(1), 18).expect("写入"), 1);
        assert_eq!(
            safety
                .cancel(&human(), OperationId::new(1), 19)
                .expect("取消"),
            CancelOutcome::StopRequested
        );
        let operation = safety.operation(OperationId::new(1)).expect("操作");
        assert_eq!(operation.phase(), Phase::Stopping);
        assert!(operation.stop_requested());
        assert_eq!(operation.step_states()[2], StepState::Cancelled);

        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 20)
            .expect("在途结束");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Stopped
        );
        assert!(safety.current().is_some());
        safety
            .begin_rollback(&human(), OperationId::new(1), 21)
            .expect("回滚");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::RollingBack
        );
        safety
            .finish_rollback(&human(), OperationId::new(1), vec![], 22)
            .expect("恢复完成");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Recovered
        );
        assert!(safety.current().is_none());
        assert!(safety.ai_allowed());
    }

    #[test]
    fn queued_cancel_cancels_all_remaining_steps() {
        let mut safety = ready();
        safety.propose(write_intent(1, 12, "kp"), 10).expect("提交");
        safety.propose(query_intent(2, 12), 11).expect("排队");
        assert_eq!(
            safety
                .cancel(&human(), OperationId::new(2), 12)
                .expect("取消排队"),
            CancelOutcome::Cancelled
        );
        assert_eq!(
            safety.operation(OperationId::new(2)).expect("排队").phase(),
            Phase::Cancelled
        );
        assert_eq!(
            safety
                .cancel(&human(), OperationId::new(1), 13)
                .expect("取消当前"),
            CancelOutcome::Cancelled
        );
        let operation = safety.operation(OperationId::new(1)).expect("操作");
        assert_eq!(operation.phase(), Phase::Cancelled);
        assert!(
            operation
                .step_states()
                .iter()
                .all(|state| *state == StepState::Cancelled)
        );
        assert!(safety.current().is_none());
    }

    #[test]
    fn emergency_stop_cancels_queue_latches_and_requires_human_authorization() {
        let mut safety = ready();
        safety.propose(write_intent(1, 20, "kp"), 10).expect("提交");
        safety
            .confirm(&human(), OperationId::new(1), 11)
            .expect("确认");
        safety.begin_step(OperationId::new(1), 12).expect("选择");
        safety.propose(query_intent(2, 20), 13).expect("排队");
        assert_eq!(
            safety.emergency_stop(&ai(), 14),
            Err(SafetyError::HumanOnly("紧急停止"))
        );
        safety.emergency_stop(&human(), 15).expect("急停");
        assert!(safety.emergency_stopped());
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Stopping
        );
        assert!(
            safety
                .operation(OperationId::new(1))
                .expect("操作")
                .stop_requested()
        );
        assert_eq!(
            safety.operation(OperationId::new(2)).expect("排队").phase(),
            Phase::Cancelled
        );
        assert_eq!(safety.block(), Some(Block::EmergencyStop));
        assert_eq!(
            safety.propose(query_intent(3, 20), 16),
            Err(SafetyError::Blocked(Block::EmergencyStop))
        );
        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 17)
            .expect("停止在途");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Stopped
        );
        assert!(safety.current().is_none());
        safety.authorize_ai(&human(), 18).expect("人工授权恢复");
        assert!(safety.ai_allowed());
        assert!(!safety.emergency_stopped());
    }

    #[test]
    fn takeover_revokes_ai_cancels_confirmations_and_keeps_human_recovery_channel() {
        let mut safety = ready();
        safety.propose(write_intent(1, 30, "kp"), 10).expect("提交");
        safety
            .confirm(&human(), OperationId::new(1), 11)
            .expect("确认");
        safety.propose(query_intent(2, 30), 12).expect("排队");
        assert_eq!(
            safety.takeover(&ai(), 13),
            Err(SafetyError::HumanOnly("人工接管"))
        );
        safety.takeover(&human(), 14).expect("接管");
        assert!(safety.taken_over());
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Cancelled
        );
        assert!(
            safety
                .operation(OperationId::new(1))
                .expect("操作")
                .confirmed_by()
                .is_none()
        );
        assert_eq!(
            safety.operation(OperationId::new(2)).expect("排队").phase(),
            Phase::Cancelled
        );
        assert_eq!(safety.block(), Some(Block::TakenOver));
        assert_eq!(
            safety.propose(query_intent(3, 30), 15),
            Err(SafetyError::Blocked(Block::TakenOver))
        );
        assert!(safety.propose(human_query(4, 30), 16).is_ok());
        safety.authorize_ai(&human(), 17).expect("授权");
        assert!(safety.ai_allowed());
        assert!(safety.propose(query_intent(5, 30), 18).is_ok());
    }

    #[test]
    fn takeover_blocks_ai_amend_while_human_can_still_edit_pending_intent() {
        let mut safety = ready();
        safety.propose(human_query(1, 81), 10).expect("提交");
        safety.takeover(&human(), 11).expect("接管");
        let mut changed = human_query(1, 81);
        changed.summary = "读取 rpm 与 kp".into();
        assert_eq!(
            safety.amend(&ai(), OperationId::new(1), changed.clone(), 12),
            Err(SafetyError::Blocked(Block::TakenOver))
        );
        safety
            .amend(&human(), OperationId::new(1), changed, 13)
            .expect("人工仍可修订");
        assert_eq!(
            safety
                .operation(OperationId::new(1))
                .expect("操作")
                .intent()
                .summary,
            "读取 rpm 与 kp"
        );
    }

    #[test]
    fn unknown_write_requires_reconcile_and_unrestored_items_remain_blocking() {
        let mut safety = ready();
        safety.propose(write_intent(1, 40, "kp"), 10).expect("提交");
        safety
            .confirm(&human(), OperationId::new(1), 11)
            .expect("确认");
        safety.begin_step(OperationId::new(1), 12).expect("选择");
        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 13)
            .expect("选择完成");
        safety.begin_step(OperationId::new(1), 14).expect("写入");
        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 15)
            .expect("写入完成");
        safety.emergency_stop(&human(), 16).expect("急停");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::ResultUnknown
        );
        assert_eq!(safety.unresolved_current(), Some(OperationId::new(1)));
        assert!(matches!(
            safety.reconcile(
                &Actor::ai("agent"),
                OperationId::new(1),
                Reconcile::Recovered,
                17
            ),
            Err(SafetyError::HumanOnly(_))
        ));
        assert_eq!(
            safety.reconcile(
                &human(),
                OperationId::new(1),
                Reconcile::Unrecovered { items: vec![] },
                17,
            ),
            Err(SafetyError::InvalidIntent(
                "未恢复项不能为空；全部恢复请使用 Recovered".into()
            ))
        );
        safety
            .reconcile(
                &human(),
                OperationId::new(1),
                Reconcile::Unrecovered {
                    items: vec!["读回失败".into()],
                },
                18,
            )
            .expect("未恢复");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::NotRecovered
        );
        assert_eq!(
            safety.authorize_ai(&human(), 19),
            Err(SafetyError::ReconcileRequired(OperationId::new(1)))
        );
        safety
            .begin_rollback(&human(), OperationId::new(1), 20)
            .expect("开始回滚");
        safety
            .finish_rollback(
                &human(),
                OperationId::new(1),
                vec!["恢复写入超时".into()],
                21,
            )
            .expect("仍未恢复");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::NotRecovered
        );
        assert_eq!(
            safety
                .operation(OperationId::new(1))
                .expect("操作")
                .unrestored(),
            ["恢复写入超时"]
        );
        safety
            .begin_rollback(&human(), OperationId::new(1), 22)
            .expect("重试回滚");
        safety
            .finish_rollback(&human(), OperationId::new(1), vec![], 23)
            .expect("恢复完成");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Recovered
        );
        assert!(safety.current().is_none());
        safety.authorize_ai(&human(), 24).expect("恢复 AI");
        assert!(safety.ai_allowed());
    }

    #[test]
    fn unrecovered_items_cannot_be_closed_as_succeeded_or_stopped() {
        let mut safety = ready();
        safety.propose(write_intent(1, 82, "kp"), 10).expect("提交");
        safety
            .confirm(&human(), OperationId::new(1), 11)
            .expect("确认");
        safety.begin_step(OperationId::new(1), 12).expect("选择");
        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 13)
            .expect("选择完成");
        safety.begin_step(OperationId::new(1), 14).expect("写入");
        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 15)
            .expect("写入完成");
        safety.disconnect(16);
        safety.connect(17);
        safety.resync(0, 18).expect("重同步");
        safety
            .reconcile(
                &human(),
                OperationId::new(1),
                Reconcile::Unrecovered {
                    items: vec!["读回失败".into()],
                },
                19,
            )
            .expect("未恢复");
        for outcome in [
            Reconcile::Succeeded,
            Reconcile::Stopped {
                detail: "核对无副作用".into(),
            },
        ] {
            assert_eq!(
                safety.reconcile(&human(), OperationId::new(1), outcome, 20),
                Err(SafetyError::ReconcileRequired(OperationId::new(1)))
            );
        }
        let operation = safety.operation(OperationId::new(1)).expect("操作");
        assert_eq!(operation.phase(), Phase::NotRecovered);
        assert_eq!(operation.unrestored(), ["读回失败"]);
        safety
            .reconcile(&human(), OperationId::new(1), Reconcile::Recovered, 21)
            .expect("明确恢复");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Recovered
        );
        assert!(safety.current().is_none());
    }

    #[test]
    fn explicit_gap_notice_sets_watermark_and_blocks_until_resync() {
        let mut safety = ready();
        safety.propose(write_intent(1, 60, "kp"), 10).expect("提交");
        assert_eq!(
            safety.observe(observed(1, 60, 1, ObservedKind::Intent)),
            Delivery::Accepted
        );
        assert_eq!(
            safety.observe(observed(2, 60, 1, ObservedKind::Gap { skipped: 2 })),
            Delivery::ReportedGap { skipped: 2 }
        );
        assert_eq!(safety.last_seq(), Some(3));
        assert_eq!(safety.block(), Some(Block::EventGap));
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Cancelled
        );
        assert_eq!(
            safety.observe(observed(4, 60, 1, ObservedKind::Intent)),
            Delivery::NeedsSync
        );
    }

    #[test]
    fn validation_rejects_unsafe_intents() {
        let mut safety = ready();
        let mut query_with_write = query_intent(1, 70);
        query_with_write
            .steps
            .push(Step::new("写入", StepKind::Write));
        assert!(matches!(
            safety.propose(query_with_write, 10),
            Err(SafetyError::InvalidIntent(_))
        ));

        let mut missing_before = write_intent(2, 70, "kp");
        missing_before.targets[0].before = None;
        assert!(matches!(
            safety.propose(missing_before, 10),
            Err(SafetyError::InvalidIntent(_))
        ));

        let mut duplicate_target = write_intent(3, 70, "kp");
        let target = duplicate_target.targets[0].clone();
        duplicate_target.targets.push(target);
        assert!(matches!(
            safety.propose(duplicate_target, 10),
            Err(SafetyError::InvalidIntent(_))
        ));
    }

    #[test]
    fn gated_query_requires_confirmation_and_unknown_result_locks() {
        let mut safety = ready();
        safety.propose(gated_query(1, 90), 10).expect("提交");
        assert_eq!(
            safety.current().expect("当前").phase(),
            Phase::AwaitingConfirmation
        );
        assert_eq!(
            safety.confirm(&ai(), OperationId::new(1), 11),
            Err(SafetyError::HumanOnly("人工确认"))
        );
        safety
            .confirm(&human(), OperationId::new(1), 12)
            .expect("确认");
        assert_eq!(safety.current().expect("当前").phase(), Phase::Running);
        safety
            .begin_step(OperationId::new(1), 13)
            .expect("开始查询");
        assert!(!safety.current().expect("当前").device_write_started());
        safety
            .finish_step(
                OperationId::new(1),
                StepOutcome::Unknown {
                    detail: "查询结果未确认".into(),
                },
                14,
            )
            .expect("未知结果");
        assert_eq!(
            safety.current().expect("当前").phase(),
            Phase::ResultUnknown
        );
        assert!(matches!(safety.block(), Some(Block::Unresolved(_))));
        assert_eq!(
            safety.authorize_ai(&human(), 15),
            Err(SafetyError::ReconcileRequired(OperationId::new(1)))
        );
        safety
            .reconcile(&human(), OperationId::new(1), Reconcile::Recovered, 16)
            .expect("核对");
        safety.authorize_ai(&human(), 17).expect("授权");
        assert!(safety.ai_allowed());

        safety.propose(gated_query(2, 90), 18).expect("提交");
        safety
            .reject(&human(), OperationId::new(2), 19)
            .expect("拒绝");
        assert_eq!(
            safety.operation(OperationId::new(2)).expect("历史").phase(),
            Phase::Cancelled
        );
        assert!(
            safety
                .audit()
                .iter()
                .any(|entry| entry.action == AuditAction::Denied)
        );
    }

    #[test]
    fn follow_locate_and_task_history_stay_consistent() {
        let mut safety = ready();
        safety.set_follow(true);
        let mut first = write_intent(1, 50, "kp");
        first.actor = human();
        safety.propose(first, 10).expect("提交");
        assert_eq!(safety.focus(), Some(&key("kp")));
        safety.set_follow(false);

        let mut second = query_intent(2, 51);
        second.actor = human();
        second.targets = vec![Target::query(key("rpm"))];
        safety.propose(second, 11).expect("排队");
        assert_eq!(safety.focus(), Some(&key("kp")));
        assert_eq!(safety.locate(OperationId::new(2)), Some(key("rpm")));
        assert_eq!(safety.focus(), Some(&key("rpm")));

        assert_eq!(safety.operations_for_task(TaskId::new(50)).count(), 1);
        assert!(safety.audit_for_task(TaskId::new(50)).count() > 0);
        let seqs: Vec<_> = safety.audit().iter().map(|entry| entry.seq).collect();
        assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn takeover_during_in_flight_write_blocks_old_ai_until_reconcile_and_authorization() {
        let mut safety = ready();
        safety.propose(write_intent(1, 91, "kp"), 10).expect("提交");
        safety
            .confirm(&human(), OperationId::new(1), 11)
            .expect("确认");
        assert_eq!(safety.begin_step(OperationId::new(1), 12).expect("选择"), 0);
        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 13)
            .expect("选择完成");
        assert_eq!(safety.begin_step(OperationId::new(1), 14).expect("写入"), 1);
        safety.propose(query_intent(2, 91), 15).expect("排队");

        safety.takeover(&human(), 16).expect("接管");
        {
            let operation = safety.operation(OperationId::new(1)).expect("操作");
            assert_eq!(operation.phase(), Phase::Stopping);
            assert!(operation.stop_requested());
            assert_eq!(
                operation.step_states(),
                &[
                    StepState::Done,
                    StepState::InFlight,
                    StepState::Cancelled,
                    StepState::Cancelled,
                ]
            );
            assert_eq!(operation.progress().cancelled, 2);
        }
        assert_eq!(
            safety.operation(OperationId::new(2)).expect("排队").phase(),
            Phase::Cancelled
        );
        assert_eq!(safety.block(), Some(Block::TakenOver));
        assert_eq!(
            safety.begin_step(OperationId::new(1), 17),
            Err(SafetyError::Blocked(Block::TakenOver))
        );
        assert_eq!(
            safety.propose(query_intent(3, 91), 18),
            Err(SafetyError::Blocked(Block::Unresolved(OperationId::new(1))))
        );
        let mut amended = write_intent(1, 91, "kp");
        amended.targets[0].after = Some("3.0".into());
        assert_eq!(
            safety.amend(&ai(), OperationId::new(1), amended, 19),
            Err(SafetyError::Blocked(Block::TakenOver))
        );
        assert_eq!(
            safety.confirm(&ai(), OperationId::new(1), 20),
            Err(SafetyError::HumanOnly("人工确认"))
        );
        assert_eq!(
            safety.authorize_ai(&ai(), 21),
            Err(SafetyError::HumanOnly("恢复 AI 授权"))
        );

        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 22)
            .expect("在途写入只报告结果");
        {
            let operation = safety.operation(OperationId::new(1)).expect("操作");
            assert_eq!(operation.phase(), Phase::Stopped);
            assert_eq!(
                operation.step_states(),
                &[
                    StepState::Done,
                    StepState::Done,
                    StepState::Cancelled,
                    StepState::Cancelled,
                ]
            );
            assert!(operation.finished_at_ms().is_none());
        }
        assert_eq!(
            safety.current().map(Operation::id),
            Some(OperationId::new(1))
        );
        assert_eq!(
            safety.begin_step(OperationId::new(1), 23),
            Err(SafetyError::Blocked(Block::TakenOver))
        );
        assert_eq!(
            safety.propose(query_intent(3, 91), 24),
            Err(SafetyError::Blocked(Block::Unresolved(OperationId::new(1))))
        );

        safety
            .reconcile(&human(), OperationId::new(1), Reconcile::Recovered, 25)
            .expect("人工核对");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Recovered
        );
        assert!(safety.current().is_none());
        assert_eq!(safety.block(), Some(Block::TakenOver));
        assert_eq!(
            safety.propose(query_intent(3, 91), 26),
            Err(SafetyError::Blocked(Block::TakenOver))
        );

        safety.authorize_ai(&human(), 27).expect("人工恢复授权");
        assert!(safety.ai_allowed());
        assert_eq!(safety.propose(query_intent(2, 91), 28), Ok(()));
        assert_eq!(safety.propose(write_intent(1, 91, "kp"), 29), Ok(()));
        assert!(safety.current().is_none());
        assert_eq!(safety.queued().count(), 0);
        assert_eq!(
            safety
                .operation(OperationId::new(2))
                .expect("旧排队")
                .phase(),
            Phase::Cancelled
        );
        assert_eq!(
            safety
                .operation(OperationId::new(1))
                .expect("已核对")
                .phase(),
            Phase::Recovered
        );
        assert!(safety.propose(query_intent(3, 91), 30).is_ok());
    }

    #[test]
    fn emergency_stop_during_in_flight_write_blocks_old_ai_until_human_recovery() {
        let mut safety = ready();
        safety.propose(write_intent(1, 92, "kp"), 10).expect("提交");
        safety
            .confirm(&human(), OperationId::new(1), 11)
            .expect("确认");
        assert_eq!(safety.begin_step(OperationId::new(1), 12).expect("选择"), 0);
        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 13)
            .expect("选择完成");
        assert_eq!(safety.begin_step(OperationId::new(1), 14).expect("写入"), 1);
        safety.propose(query_intent(2, 92), 15).expect("排队");

        safety.emergency_stop(&human(), 16).expect("急停");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Stopping
        );
        assert_eq!(
            safety.operation(OperationId::new(2)).expect("排队").phase(),
            Phase::Cancelled
        );
        assert_eq!(safety.block(), Some(Block::EmergencyStop));
        assert_eq!(
            safety.begin_step(OperationId::new(1), 17),
            Err(SafetyError::Blocked(Block::EmergencyStop))
        );
        assert_eq!(
            safety.propose(query_intent(3, 92), 18),
            Err(SafetyError::Blocked(Block::EmergencyStop))
        );
        assert_eq!(
            safety.authorize_ai(&ai(), 19),
            Err(SafetyError::HumanOnly("恢复 AI 授权"))
        );

        safety
            .finish_step(OperationId::new(1), StepOutcome::Succeeded, 20)
            .expect("在途写入只报告结果");
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Stopped
        );
        assert_eq!(
            safety.current().map(Operation::id),
            Some(OperationId::new(1))
        );
        assert_eq!(
            safety.propose(query_intent(3, 92), 21),
            Err(SafetyError::Blocked(Block::EmergencyStop))
        );
        safety
            .reconcile(&human(), OperationId::new(1), Reconcile::Recovered, 22)
            .expect("人工核对");
        assert!(safety.current().is_none());
        assert_eq!(safety.block(), Some(Block::EmergencyStop));
        assert_eq!(
            safety.propose(query_intent(3, 92), 23),
            Err(SafetyError::Blocked(Block::EmergencyStop))
        );

        safety.authorize_ai(&human(), 24).expect("人工恢复授权");
        assert!(safety.ai_allowed());
        assert!(safety.propose(query_intent(3, 92), 25).is_ok());
    }

    #[test]
    fn reconnect_after_disconnect_keeps_cancelled_old_commands_inert_until_authorized() {
        let mut safety = ready();
        safety.propose(query_intent(1, 93), 10).expect("当前");
        safety.propose(query_intent(2, 93), 11).expect("排队");
        safety.disconnect(12);
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Cancelled
        );
        assert_eq!(
            safety.operation(OperationId::new(2)).expect("排队").phase(),
            Phase::Cancelled
        );
        assert!(safety.current().is_none());
        assert_eq!(safety.block(), Some(Block::Disconnected));
        assert_eq!(
            safety.propose(query_intent(3, 93), 13),
            Err(SafetyError::Blocked(Block::Disconnected))
        );

        safety.connect(14);
        assert_eq!(safety.block(), Some(Block::AwaitingSync));
        safety.resync(0, 15).expect("重同步");
        assert_eq!(safety.block(), Some(Block::NotAuthorized));
        assert_eq!(
            safety.propose(query_intent(3, 93), 16),
            Err(SafetyError::Blocked(Block::NotAuthorized))
        );
        assert_eq!(
            safety.authorize_ai(&ai(), 17),
            Err(SafetyError::HumanOnly("恢复 AI 授权"))
        );
        safety.authorize_ai(&human(), 18).expect("人工授权");
        assert_eq!(safety.propose(query_intent(1, 93), 19), Ok(()));
        assert_eq!(safety.propose(query_intent(2, 93), 20), Ok(()));
        assert!(safety.current().is_none());
        assert_eq!(safety.queued().count(), 0);
        assert_eq!(
            safety
                .operation(OperationId::new(1))
                .expect("旧当前")
                .phase(),
            Phase::Cancelled
        );
        assert_eq!(
            safety
                .operation(OperationId::new(2))
                .expect("旧排队")
                .phase(),
            Phase::Cancelled
        );
        assert!(safety.propose(query_intent(3, 93), 21).is_ok());
    }

    #[test]
    fn event_gap_blocks_old_ai_after_resync_until_human_authorization() {
        let mut safety = ready();
        safety.propose(query_intent(1, 94), 10).expect("当前");
        assert_eq!(
            safety.observe(observed(1, 94, 1, ObservedKind::Intent)),
            Delivery::Accepted
        );
        assert_eq!(
            safety.observe(observed(2, 94, 1, ObservedKind::Gap { skipped: 2 })),
            Delivery::ReportedGap { skipped: 2 }
        );
        assert_eq!(safety.last_seq(), Some(3));
        assert_eq!(safety.block(), Some(Block::EventGap));
        assert_eq!(
            safety.operation(OperationId::new(1)).expect("操作").phase(),
            Phase::Cancelled
        );
        assert!(safety.current().is_none());
        assert_eq!(
            safety.propose(query_intent(2, 94), 11),
            Err(SafetyError::Blocked(Block::EventGap))
        );
        safety.resync(3, 12).expect("重同步");
        assert_eq!(safety.block(), Some(Block::NotAuthorized));
        assert_eq!(
            safety.propose(query_intent(2, 94), 13),
            Err(SafetyError::Blocked(Block::NotAuthorized))
        );
        safety.authorize_ai(&human(), 14).expect("人工授权");
        assert!(safety.propose(query_intent(2, 94), 15).is_ok());
    }

    #[test]
    fn local_snapshot_resync_rejects_observed_gap() {
        let mut safety = Safety::new();
        safety.connect(1);
        safety.resync(0, 2).expect("观察流初始同步");
        assert_eq!(
            safety.observe(observed(3, 96, 1, ObservedKind::Intent)),
            Delivery::Gap {
                expected: 1,
                got: 3
            }
        );
        assert_eq!(safety.block(), Some(Block::EventGap));
        assert_eq!(
            safety.sync_local(4),
            Err(SafetyError::Blocked(Block::EventGap))
        );
        assert!(!safety.synced());
        assert_eq!(safety.block(), Some(Block::EventGap));
    }

    #[test]
    fn local_snapshot_resync_rejects_unresolved_operation() {
        let mut safety = ready();
        safety
            .propose(query_intent(1, 97), 10)
            .expect("提交当前操作");
        assert_eq!(
            safety
                .begin_step(OperationId::new(1), 11)
                .expect("开始步骤"),
            0
        );
        safety.disconnect(12);
        safety.connect(13);
        assert_eq!(
            safety.sync_local(14),
            Err(SafetyError::ReconcileRequired(OperationId::new(1)))
        );
        assert!(!safety.synced());
        assert_eq!(safety.unresolved_current(), Some(OperationId::new(1)));
    }

    #[test]
    fn local_snapshot_resync_rejects_real_observation_stream_history() {
        let mut safety = Safety::new();
        safety.connect(1);
        safety.resync(0, 2).expect("观察流初始同步");
        safety.disconnect(3);
        safety.connect(4);
        assert_eq!(
            safety.sync_local(5),
            Err(SafetyError::Blocked(Block::AwaitingSync))
        );
        assert!(!safety.synced());
    }
}
