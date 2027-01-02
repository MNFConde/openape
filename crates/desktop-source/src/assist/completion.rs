//! 业务结果与回环响应交付分开核实。一条命令最多有一个业务回执。
use super::{Completion, Diagnostic, Effect, Intent, oneshot, takeover};
use takeover::StepOutcome;

pub(super) fn classify(
    error: Option<&str>,
    diagnostic: Option<&Diagnostic>,
    effect: Effect,
) -> Completion {
    let Some(message) = error else {
        return Completion::Succeeded;
    };
    if let Some(detail) = diagnostic {
        return match Completion::from_diagnostic(detail) {
            Completion::Succeeded => Completion::Unknown,
            outcome => outcome,
        };
    }
    Completion::from_error(
        message,
        matches!(effect, Effect::Write | Effect::Control | Effect::PageSwitch),
    )
}

pub(super) fn protect_legacy_result(outcome: Completion, error: Option<&mut String>) {
    if outcome.needs_verification()
        && let Some(message) = error
    {
        *message = format!("MCP_UNKNOWN: {message}");
    }
}

/// 交付层区分任务丢失和业务返回错误，不能把异常退出当成普通拒绝。
#[derive(Debug)]
pub enum DeliveryError {
    /// 业务调用已返回，文本仅用于展示或兼容旧协议。
    Returned(String),
    /// 任务未正常返回，不能确定设备状态。
    Interrupted,
}

/// 绑定一条请求的本地类型化回执。通道容量为一，接收方退出不会阻塞命令。
pub struct Receipt {
    received: oneshot::Receiver<Completion>,
    effect: Effect,
}

impl Intent {
    /// 工作台派发前绑定本次回执，原有线协议和独立客户端保持兼容。
    pub fn track(mut self) -> (Self, Receipt) {
        let (sender, received) = oneshot::channel();
        let effect = self.action.definition().effect;
        self.completion = Some(sender);
        (self, Receipt { received, effect })
    }
}

impl Receipt {
    /// 在命令已结束后核对回执。异常退出、失联与恢复不完整均不能直接重发。
    pub fn finish(
        mut self,
        safety: &mut takeover::Safety,
        operation: takeover::OperationId,
        approved: bool,
        following: bool,
        job: Result<String, DeliveryError>,
        at_ms: u64,
    ) -> String {
        let (state, detail) = match job {
            Ok(detail) => (
                self.received.try_recv().unwrap_or(Completion::Unknown),
                detail,
            ),
            Err(DeliveryError::Returned(detail)) => {
                let state = self
                    .received
                    .try_recv()
                    .unwrap_or_else(|_| classify(Some(&detail), None, self.effect));
                (state, detail)
            }
            Err(DeliveryError::Interrupted) => {
                (Completion::Unknown, "任务异常终止，请核对设备与审计".into())
            }
        };
        let label = if approved {
            let (outcome, label) = step_result(state, detail);
            if let Err(error) = safety.finish_step(operation, outcome, at_ms) {
                safety.disconnect(at_ms);
                return format!("未能核对操作终态 · {error}");
            }
            label
        } else if state == Completion::Succeeded {
            detail
        } else {
            format!("未完成 · {detail}")
        };
        if state == Completion::Disconnected || (following && state != Completion::Succeeded) {
            safety.disconnect(at_ms);
        }
        label
    }
}

fn step_result(outcome: Completion, detail: String) -> (StepOutcome, String) {
    match outcome {
        Completion::Succeeded => (StepOutcome::Succeeded, detail),
        Completion::Stopped => (
            StepOutcome::Stopped {
                detail: detail.clone(),
            },
            format!("已停止 · {detail}"),
        ),
        Completion::Rejected | Completion::Failed => (
            StepOutcome::Failed {
                detail: detail.clone(),
            },
            format!("未完成 · {detail}"),
        ),
        Completion::Unknown | Completion::Disconnected | Completion::Unrestored => {
            let reason = if outcome == Completion::Unrestored {
                "仍有未恢复项"
            } else {
                "结果未知"
            };
            (
                StepOutcome::Unknown {
                    detail: detail.clone(),
                },
                format!("{reason}，已闭锁 · {detail}"),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_diag::{Domain, ExecutionState, FaultCode, RecoveryState, Severity};
    #[test]
    fn structured_outcomes_override_words_and_preserve_unrestored_state() {
        for text in ["MCP_STOP: 文案", "结果未知，释放写权失败", "操作成功"] {
            let error = Diagnostic::new(
                FaultCode::from_const(Domain::Session, 53),
                Severity::Error,
                text,
            )
            .with_execution(ExecutionState::Failed);
            for (recovery, expected) in [
                (RecoveryState::Completed, Completion::Failed),
                (RecoveryState::Failed, Completion::Unrestored),
                (RecoveryState::Unknown, Completion::Unknown),
            ] {
                let error = error.clone().with_recovery(recovery);
                let state = classify(Some(text), Some(&error), Effect::Write);
                assert_eq!(state, expected);
                assert_eq!(
                    matches!(
                        step_result(state, text.into()).0,
                        StepOutcome::Unknown { .. }
                    ),
                    expected.needs_verification()
                );
            }
        }
        assert_eq!(
            classify(Some("MCP_DENIED: 结果未知"), None, Effect::Write),
            Completion::Rejected
        );
        assert_eq!(
            classify(Some("未识别的回执"), None, Effect::Write),
            Completion::Unknown
        );
    }
}
