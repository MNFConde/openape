//! 有界标定试验。只借用已持有写权且已读取基线的编辑器，绝不申请、接管或续租。
//! 模板不能携带确认。调用方须使用工作台同一个 Safety 进行人工确认、撤销与接管。
//! 所有入口按设备共用同一可信状态目录；从不接受模板指定的路径。
mod draft;
mod form;
pub mod review;
pub use form::FIELD_LABELS;
mod peer;
pub use peer::{Challenge, Peer};
mod output;
pub use output::ScriptPin;
mod runner;
pub use runner::{Prepared, Progress, RunWatch, Session, digest};
mod replay;
pub use replay::Replay;
mod evidence;
mod execute;
mod template;
#[cfg(test)]
mod tests;

use crate::{
    analysis::Series,
    editor::{Editor, EditorError},
    history::TaskEvent,
};
pub use evidence::{Pending, Store};
use openape_proto::ScriptVersion;
use openape_workbench::{
    Event,
    takeover::{Actor, Binding, Intent, OperationId, Safety, Source},
};
use serde::Serialize;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
pub use template::{NODES, Node, Range, Template};
use tokio::time::Instant;

/// 对外只返回可定位的错误类别。编辑器详情仅供本地人工核查。
#[derive(Debug)]
pub enum Error {
    /// 模板非法。
    Template,
    /// 未持有写权、非标量、暂存冲突或基线改变。
    Baseline,
    /// 入口与运行阶段不匹配。
    Phase,
    /// 状态目录或任务历史不可用。
    Storage,
    /// 已有未核查写入。
    Quarantined,
    /// 报告未能原子发布。
    Archive,
    /// 运行已被闭锁。
    Stopped(Stop),
    /// 保留原始结构化诊断和核查码，不通过文案判断执行结果。
    Editor(Box<EditorError>),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Template => f.write_str("流程模板或输入版本无效"),
            Self::Baseline => f.write_str("请核对写权、标量基线与暂存批次"),
            Self::Phase => f.write_str("流程阶段不允许该操作"),
            Self::Storage => f.write_str("流程状态目录不可用"),
            Self::Quarantined => f.write_str("存在未核清写入，禁止重试"),
            Self::Archive => f.write_str("试验归档失败"),
            Self::Stopped(reason) => write!(f, "试验停止：{reason:?}"),
            Self::Editor(_) => f.write_str("调参未确认成功，请核对编辑器诊断与写入审计"),
        }
    }
}
impl std::error::Error for Error {}

/// 首个停止原因不可撤回。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    /// 阶段超时。
    Timeout,
    /// 人工拒绝或缺少审批。
    Denied,
    /// 采集或协作连接中断。
    Disconnected,
    /// 人工接管。
    Takeover,
    /// 版本、采样时间、值或序列不可信。
    InvalidInput,
    /// 发送前或批次返回明确失败。
    Failed,
    /// 结果未知，须由人工对账。
    Unknown,
}

/// 运行状态与设备写入结果分开；停止时仍有可能已写入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// 等待稳定触发。
    Trigger,
    /// 写前窗口。
    Measure,
    /// 等待人工批准。
    Approval,
    /// 已通过最后一道写前守卫。
    InFlight,
    /// 写后独立窗口。
    Judge,
    /// 判定结束，布尔值表示是否通过阈值。
    Evaluated(bool),
    /// 不再执行任何步骤，仅允许归档与核查。
    Halted(Stop),
}

/// 对账时无需从结果文案推断是否发出写入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteState {
    /// 未发出。
    NotSent,
    /// 可能已发出，等待现有事务回执。
    InFlight,
    /// 编辑器确认提交成功。
    Committed,
    /// 明确拒绝，未写入。
    Rejected,
    /// 须核对事务、读回与独立审计。
    Unknown,
}

/// 在执行 future 持有可变借用时，连接监视与接管入口仍可通知停止。
#[derive(Clone, Default)]
pub struct Control {
    reason: Arc<Mutex<Option<Stop>>>,
    sent: Arc<std::sync::atomic::AtomicBool>,
    peer: Option<tokio::sync::watch::Receiver<bool>>,
}

impl Control {
    /// 只停止后续步骤，不丢弃已发送请求的回执。
    pub fn stop(&self, reason: Stop) {
        self.reason
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_or_insert(reason);
    }

    fn reason(&self) -> Option<Stop> {
        if !runner::connected(self.peer.as_ref()) {
            self.stop(Stop::Disconnected)
        }
        *self
            .reason
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// 从受信任的运行时读取，不反序列化工具请求中的授权或版本声明。
#[derive(Clone, Debug, PartialEq)]
pub struct LiveInputs {
    /// 当前实例、连接代次、配置修订和写权归属。write_owner 须为含会话号的完整持有人标签。
    pub binding: Binding,
    /// 正在使用的工程修订或内容摘要。
    pub project_version: String,
    /// 仅脚本模式提供当前宿主完整的 Inspect 回执。
    pub script: Option<ScriptVersion>,
}

/// 一次运行不可克隆、反序列化或复位。模板可以在核查完毕后重新创建运行。
pub struct Run<'a> {
    editor: Option<&'a mut Editor>,
    safety: &'a Mutex<Safety>,
    store: &'a Store,
    intent: Intent,
    template: Template,
    fingerprint: String,
    baseline: Option<String>,
    script: Option<ScriptVersion>,
    control: Control,
    phase: Phase,
    write: WriteState,
    local_receipt: Option<String>,
    diagnostic: Option<openape_diag::FaultCode>,
    task: String,
    started: Instant,
    deadline: Instant,
    history: Vec<TaskEvent>,
    window: Window,
    proposed: bool,
}

#[derive(Default)]
struct Window {
    last: Option<u64>,
    stable: Option<u64>,
    window_start: Option<u64>,
    triggered: Option<u64>,
    before: Vec<(u64, f64)>,
    after: Vec<(u64, f64)>,
}

impl<'a> Run<'a> {
    /// 使用已核对的工程及脚本版本和当前工作台授权上下文。脚本模式只消费既有宿主输出。
    pub fn start(
        template: Template,
        editor: &'a mut Editor,
        store: &'a Store,
        safety: &'a Mutex<Safety>,
        actor: Actor,
        inputs: LiveInputs,
    ) -> Result<Self, Error> {
        Self::begin(
            template,
            editor,
            store,
            safety,
            actor,
            inputs,
            (runner::number()?, Control::default()),
        )
    }

    fn begin(
        template: Template,
        editor: &'a mut Editor,
        store: &'a Store,
        safety: &'a Mutex<Safety>,
        actor: Actor,
        inputs: LiveInputs,
        ticket: (u128, Control),
    ) -> Result<Self, Error> {
        let LiveInputs {
            binding,
            project_version,
            script,
        } = inputs;
        let fingerprint = template.fingerprint()?;
        store.ensure_clear()?;
        if project_version != template.project_version
            || !matches!(actor.source, Source::Human | Source::Ai)
            || template.script
                != script
                    .as_ref()
                    .map(|v| {
                        ScriptPin::from_version(
                            v,
                            &template.signal,
                            template.script.as_ref().map_or(0, |p| p.gaps),
                        )
                    })
                    .transpose()?
        {
            return Err(Error::Template);
        }
        // 同名操作者重新申请后也是新会话。这里只能收紧绑定，实际权限仍由 daemon 裁决。
        let (owner, remaining) = editor.lease_observation().ok_or(Error::Baseline)?;
        let origin = if actor.source == Source::Ai {
            "ai:"
        } else {
            "human:"
        };
        if owner != binding.write_owner || !owner.starts_with(origin) || remaining == 0 {
            return Err(Error::Baseline);
        }
        if editor.workflow_owner() != Some(owner)
            || !editor.snapshot().staged_is_empty()
            || editor
                .draft(&template.symbol)
                .is_none_or(|(_, values)| values != [template.expected])
            || editor.metadata(&template.symbol).is_some_and(|m| m.ascii())
        {
            return Err(Error::Baseline);
        }
        editor
            .preview_detailed(&template.edit())
            .map_err(|e| Error::Editor(Box::new(e)))?;
        let (number, control) = ticket;
        let task = format!("{number:032x}");
        let intent = execute::intent(
            &template,
            &fingerprint,
            actor,
            binding,
            OperationId::new(number as u64),
        );
        intent.validate().map_err(|_| Error::Template)?;
        let started = Instant::now();
        let deadline = started + Duration::from_millis(u64::from(template.timeout_ms));
        let baseline = editor
            .metadata(&template.symbol)
            .and_then(|m| m.raw())
            .map(crate::portable::sha256_hex);
        let mut run = Self {
            baseline,
            editor: Some(editor),
            safety,
            store,
            intent,
            template,
            fingerprint,
            script,
            control,
            phase: Phase::Trigger,
            write: WriteState::NotSent,
            local_receipt: None,
            diagnostic: None,
            task,
            started,
            deadline,
            history: Vec::new(),
            window: Window::default(),
            proposed: false,
        };
        run.record("received");
        Ok(run)
    }

    /// 已校验并锁定的可视化模板，运行中不可修改。
    pub fn template(&self) -> &Template {
        &self.template
    }

    /// 一次性任务号，和 SQLite 历史及试验包相同。
    pub fn task(&self) -> &str {
        &self.task
    }
    /// 传给接管或断开监视线程。
    pub fn control(&self) -> Control {
        self.control.clone()
    }
    /// 当前流程节点。
    pub fn phase(&self) -> Phase {
        self.phase
    }
    /// 独立设备结果。
    pub fn write_state(&self) -> WriteState {
        self.write
    }
    /// 仅供本机人工对账，可能含地址和字节，禁止传入 MCP、任务历史或试验包。
    pub fn local_receipt(&self) -> Option<&str> {
        self.local_receipt.as_deref()
    }

    /// 只读任务步骤，不含写权令牌或服务端自由文本。
    pub fn steps(&self) -> &[TaskEvent] {
        &self.history
    }
    /// 当前节点截止时间。空闲时调用方使用 sleep_until 后调用 poll。
    pub fn deadline(&self) -> Instant {
        self.deadline
    }
    /// 按写前、写后顺序给出窗口均值。
    pub fn means(&self) -> (Option<f64>, Option<f64>) {
        let mean = |points: &[(u64, f64)]| {
            Series::new(&self.template.signal, "", points.to_vec())
                .stats()
                .map(|stats| stats.mean)
        };
        (mean(&self.window.before), mean(&self.window.after))
    }

    fn closed(&self) -> bool {
        matches!(self.phase, Phase::Evaluated(_) | Phase::Halted(_))
    }

    fn halt(&mut self, reason: Stop) -> Error {
        if !self.closed() {
            self.phase = Phase::Halted(reason);
            self.cancel_proposal();
            self.record(match reason {
                Stop::Denied => "denied",
                Stop::Unknown => "unknown",
                _ => "failed",
            });
        }
        Error::Stopped(reason)
    }

    /// 主动检查时限与停止通知，不能由外部提供或回拨时钟。
    pub fn poll(&mut self) -> Result<Phase, Error> {
        if self.closed() {
            return Ok(self.phase);
        }
        if let Some(reason) = self.control.reason() {
            return Err(self.halt(reason));
        }
        if Instant::now() >= self.deadline {
            return Err(self.halt(Stop::Timeout));
        }
        Ok(self.phase)
    }

    /// 直接接收 subscribe_segmented 的事件。空分段、结束及失败都使旧审批失效。
    pub fn observe(&mut self, event: Option<&Event>) -> Result<Phase, Error> {
        self.poll()?;
        if self.closed() {
            return Err(Error::Phase);
        }
        match event {
            None | Some(Event::End | Event::Failed(_)) => Err(self.halt(Stop::Disconnected)),
            Some(Event::Value(id, p)) if self.script.is_none() && id == &self.template.signal => {
                self.sample(p.time_us, p.value)
            }
            _ => Ok(self.phase),
        }
    }

    /// 仅接受已隔离脚本宿主校验过的同版本逻辑输出，不执行脚本或事务意图。
    pub fn observe_script(
        &mut self,
        version: &ScriptVersion,
        key: &str,
        time_us: u64,
        physical: f64,
    ) -> Result<Phase, Error> {
        self.poll()?;
        if self.closed() {
            return Err(Error::Phase);
        }
        if self.script.as_ref() != Some(version) {
            return Err(self.halt(Stop::InvalidInput));
        }
        if key != self.template.signal {
            return Ok(self.phase);
        }
        self.sample(time_us, physical)
    }

    fn sample(&mut self, time: u64, value: f64) -> Result<Phase, Error> {
        if !value.is_finite() || self.window.last.is_some_and(|last| time <= last) {
            return Err(self.halt(Stop::InvalidInput));
        }
        if self.phase != Phase::Approval {
            let start = *self.window.window_start.get_or_insert(time);
            if time - start >= u64::from(self.template.timeout_ms) * 1000 {
                return Err(self.halt(Stop::Timeout));
            }
        }
        let gap = self
            .window
            .last
            .is_some_and(|last| time - last > self.template.max_gap_us);
        self.window.last = Some(time);
        match self.phase {
            Phase::Trigger => {
                if gap || !self.template.trigger.contains(value) {
                    self.window.stable = None;
                }
                if self.template.trigger.contains(value) {
                    let start = *self.window.stable.get_or_insert(time);
                    if time - start >= self.template.stable_us {
                        self.window.triggered = Some(time);
                        self.advance(Phase::Measure, "triggered");
                    }
                }
            }
            Phase::Measure | Phase::Judge => self.measure(time, value, gap)?,
            Phase::Approval => {}
            _ => return Err(Error::Phase),
        }
        Ok(self.phase)
    }

    fn measure(&mut self, time: u64, value: f64, gap: bool) -> Result<(), Error> {
        let before = self.phase == Phase::Measure;
        let points = if before {
            &mut self.window.before
        } else {
            &mut self.window.after
        };
        if gap && (before || !points.is_empty()) {
            return Err(self.halt(Stop::InvalidInput));
        }
        points.push((time, value));
        if points.len() == usize::from(self.template.samples) {
            if before {
                self.advance(Phase::Approval, "measured");
            } else {
                let passed = self
                    .means()
                    .1
                    .is_some_and(|v| self.template.acceptance.contains(v));
                self.phase = Phase::Evaluated(passed);
                self.record(if passed { "done" } else { "failed" });
            }
        }
        Ok(())
    }

    fn advance(&mut self, phase: Phase, label: &str) {
        self.phase = phase;
        self.window.window_start = None;
        let ms = if phase == Phase::Approval {
            self.template.approval_ms
        } else {
            self.template.timeout_ms
        };
        self.deadline = Instant::now() + Duration::from_millis(u64::from(ms));
        self.record(label);
    }
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        if !self.closed() {
            let reason = if self.write == WriteState::InFlight {
                Stop::Unknown
            } else {
                Stop::Disconnected
            };
            self.halt(reason);
        }
    }
}
