//! 协作回执的稳定分类。仅兼容层读取线协议的首字段，展示文本不参与状态判定。
use crate::{Diagnostic, ExecutionState, RecoveryState};

/// 业务操作终态。收到成功回执和确认恢复是两件不同的事。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completion {
    /// 已成功并收到回执。
    Succeeded,
    /// 已明确拒绝，没有执行。
    Rejected,
    /// 已明确停止，不能自动恢复。
    Stopped,
    /// 已确认失败，恢复已完成或无需恢复。
    Failed,
    /// 已知仍有未恢复项。
    Unrestored,
    /// 下发、回读、恢复或归还租约的结果无法核实。
    Unknown,
    /// 回执连接中断，不能推断交易结果。
    Disconnected,
}

impl Completion {
    /// 由执行状态和恢复状态共同判断。恢复未确认时优先保留隔离。
    pub const fn from_diagnostic(detail: &Diagnostic) -> Self {
        match detail.recovery() {
            RecoveryState::Partial | RecoveryState::Failed => Self::Unrestored,
            RecoveryState::Pending | RecoveryState::InProgress | RecoveryState::Unknown => {
                Self::Unknown
            }
            RecoveryState::Completed | RecoveryState::NotRequired => match detail.execution() {
                ExecutionState::Failed => Self::Failed,
                ExecutionState::Rejected => Self::Rejected,
                ExecutionState::Succeeded => Self::Succeeded,
                ExecutionState::Partial
                    if matches!(detail.recovery(), RecoveryState::Completed) =>
                {
                    Self::Failed
                }
                ExecutionState::Partial | ExecutionState::Unknown => Self::Unknown,
            },
        }
    }

    /// 旧版文本回执仅用冒号之前的完整协议码。未识别的有副作用错误从严处理。
    pub fn from_error(error: &str, uncertain: bool) -> Self {
        match error.split_once(':').map_or(error, |pair| pair.0) {
            "MCP_STOP" => Self::Stopped,
            "MCP_DISCONNECTED" => Self::Disconnected,
            "MCP_RECOVERY_FAILED" => Self::Unrestored,
            "MCP_UNKNOWN" => Self::Unknown,
            "MCP_DENIED" | "MCP_EXPIRED" | "MCP_ARGUMENT" | "MCP_REJECTED" | "MCP_NON_SCALAR"
            | "MCP_CONFLICT" | "MCP_OFFLINE" | "MCP_READ_ARGUMENT" | "MCP_READ_REJECTED" => {
                Self::Rejected
            }
            "MCP_READ_TIMEOUT"
            | "MCP_READ_UNAVAILABLE"
            | "MCP_READ_TOO_LARGE"
            | "MCP_READ_FAILED"
            | "MCP_FAILED" => Self::Failed,
            _ if uncertain => Self::Unknown,
            _ => Self::Failed,
        }
    }

    /// 尚须人工核实的终态不可重试或切换入口重发。
    pub const fn needs_verification(self) -> bool {
        matches!(self, Self::Unknown | Self::Unrestored | Self::Disconnected)
    }

    /// 结构化故障对应的协作代码。成功状态出现在错误信封中也按未知处理。
    pub const fn failure_code(self) -> &'static str {
        match self {
            Self::Rejected => "MCP_REJECTED",
            Self::Unrestored => "MCP_RECOVERY_FAILED",
            Self::Failed => "MCP_FAILED",
            Self::Stopped => "MCP_STOP",
            Self::Disconnected => "MCP_DISCONNECTED",
            Self::Succeeded | Self::Unknown => "MCP_UNKNOWN",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Domain, FaultCode, Severity};
    #[test]
    fn presentation_cannot_change_confirmation_or_recovery() {
        for message in [
            "结果未知，释放写权失败",
            "已成功",
            "MCP_STOP: 连接中断",
            "字样替换",
        ] {
            let error = Diagnostic::new(
                FaultCode::from_const(Domain::Session, 53),
                Severity::Error,
                message,
            );
            for (execution, recovery, want) in [
                (
                    ExecutionState::Partial,
                    RecoveryState::Completed,
                    Completion::Failed,
                ),
                (
                    ExecutionState::Failed,
                    RecoveryState::Partial,
                    Completion::Unrestored,
                ),
                (
                    ExecutionState::Failed,
                    RecoveryState::Failed,
                    Completion::Unrestored,
                ),
                (
                    ExecutionState::Rejected,
                    RecoveryState::NotRequired,
                    Completion::Rejected,
                ),
                (
                    ExecutionState::Succeeded,
                    RecoveryState::Unknown,
                    Completion::Unknown,
                ),
                (
                    ExecutionState::Unknown,
                    RecoveryState::Completed,
                    Completion::Unknown,
                ),
                (
                    ExecutionState::Partial,
                    RecoveryState::NotRequired,
                    Completion::Unknown,
                ),
                (
                    ExecutionState::Succeeded,
                    RecoveryState::NotRequired,
                    Completion::Succeeded,
                ),
            ] {
                let detail = error
                    .clone()
                    .with_execution(execution)
                    .with_recovery(recovery);
                assert_eq!(Completion::from_diagnostic(&detail), want);
            }
            assert_eq!(
                Completion::from_error(&format!("MCP_DENIED: {message}"), true),
                Completion::Rejected
            );
            assert_eq!(
                Completion::from_error(&format!("MCP_UNKNOWN: {message}"), false),
                Completion::Unknown
            );
        }
        for unknown in [
            "MCP_STOPPED",
            "MCP_STOP 假前缀",
            "MCP_UNKNOWN_MORE: ...",
            "错误",
        ] {
            assert_eq!(Completion::from_error(unknown, true), Completion::Unknown);
        }
        for kind in [
            Completion::Unknown,
            Completion::Unrestored,
            Completion::Disconnected,
        ] {
            assert!(kind.needs_verification());
            assert_eq!(Completion::from_error(kind.failure_code(), false), kind);
        }
    }
}
