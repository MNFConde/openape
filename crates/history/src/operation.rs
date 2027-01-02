//! 只发布本写入者已提交的控制事件。跨进程、重开或订阅滞后时按任务号分页补查。
//! 不携带自由文本、事务输入、外部父任务号、操作人、凭据或设备值。
use crate::proto;

/// 和已有 SQLite 终态字面量一一对应，未知结果不能当作成功。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Terminal {
    /// 成功完成。
    Done,
    /// 执行失败，包括部分恢复。
    Failed,
    /// 未获准执行。
    Denied,
    /// 执行结果无法确认。
    Unknown,
}

impl Terminal {
    /// 转为原任务历史标签。
    pub const fn phase(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Denied => "denied",
            Self::Unknown => "unknown",
        }
    }

    /// 从已有任务标签识别终态，非终态返回空。
    pub fn from_phase(phase: &str) -> Option<Self> {
        [Self::Done, Self::Failed, Self::Denied, Self::Unknown]
            .into_iter()
            .find(|result| result.phase() == phase)
    }
}

/// 只透出数字诊断号。旧版符号诊断和异常文本仅表示存在诊断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticRef {
    /// 未记录诊断。
    Absent,
    /// 四位编号，域校验由诊断层负责。
    Number(u32),
    /// 非数字诊断，仅标明存在。
    Other,
}

impl DiagnosticRef {
    pub(crate) fn project(code: &str) -> Self {
        if code.is_empty() {
            return Self::Absent;
        }
        if code.len() == 4
            && code.bytes().all(|c| c.is_ascii_digit())
            && let Ok(number) = code.parse()
        {
            return Self::Number(number);
        }
        Self::Other
    }
}

/// 阶段按语义归类，不能把未知的阶段字符串当成可公开的标签。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// 收到请求或展示意图。
    Received,
    /// 审批或权限校验。
    Authorized,
    /// 调度或执行。
    Executing,
    /// 基线或回读核对。
    Verifying,
    /// 回滚与恢复。
    Recovering,
    /// 输出业务结果，尚未闭合。
    Output,
    /// 其它中间步骤。
    Other,
    /// 已闭合的执行结果。
    Terminal(Terminal),
}

impl Stage {
    pub(crate) fn project(phase: &str) -> Self {
        match phase {
            "received" | "parsed" | "input" | "intent_shown" => Self::Received,
            "authorized" | "lease" | "confirmed" => Self::Authorized,
            "dispatch" | "execute" | "applied" | "step_started" => Self::Executing,
            "baseline" | "readback" | "reconciled" => Self::Verifying,
            "rollback" | "restore" | "rollback_started" | "rollback_finished" => Self::Recovering,
            "output" | "step_finished" => Self::Output,
            _ => Terminal::from_phase(phase).map_or(Self::Other, Self::Terminal),
        }
    }
}

/// seq 是数据库全局游标，只有同一 task 的 step 必须连续。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationEvent {
    /// 本地生成的操作编号。
    pub task: String,
    /// 全局数据库游标。
    pub seq: u64,
    /// 操作内从一开始的步骤号。
    pub step: u64,
    /// 当前阶段或唯一终态。
    pub stage: Stage,
    /// 脱敏诊断引用。
    pub diagnostic: DiagnosticRef,
    /// 从操作开始计的微秒数。
    pub elapsed_us: u64,
}

impl OperationEvent {
    /// 供持久页和实时流复用同一投影。旧库中的非法编号不进入日志。
    pub fn from_task(event: &proto::TaskEvent) -> Option<Self> {
        if !proto::valid_task_id(&event.task) || event.seq == 0 || event.step == 0 {
            return None;
        }
        Some(Self {
            task: event.task.clone(),
            seq: event.seq,
            step: event.step,
            stage: Stage::project(&event.phase),
            diagnostic: DiagnosticRef::project(&event.diagnostic),
            elapsed_us: event.elapsed_us,
        })
    }
}

/// 读者自身落后由 broadcast 的 Lagged 单独报告，不污染持久历史。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// 成功写入的步骤。
    Committed(OperationEvent),
    /// 记录不完整，须查询持久历史和独立审计。
    HistoryLoss,
}
