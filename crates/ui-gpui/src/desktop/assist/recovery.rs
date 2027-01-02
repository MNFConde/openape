//! 仅在本机核查和复位。协作操作号只绑定当前代次，不能替代工作流运行号。
use super::*;
use openape_desktop_source::workflow::review;

#[derive(Debug)]
pub(in super::super) enum RecoveryError {
    Changed,
    Unresolved,
    Evidence(openape_desktop_source::workflow::Error),
    Safety(takeover::SafetyError),
}
impl std::fmt::Display for RecoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Changed => f.write_str("协作代次或操作已变化，禁止核销"),
            Self::Unresolved => f.write_str("仍有未核清操作"),
            Self::Evidence(e) => write!(f, "核查未闭合 · {e}"),
            Self::Safety(e) => write!(f, "{e}"),
        }
    }
}
impl Panel {
    pub(in super::super) fn emergency(&self) -> bool {
        self.safety.emergency_stopped()
    }

    fn quiet(&self) -> bool {
        !self.reading
            && self.waiting.is_none()
            && self.pending.is_none()
            && self.stop.is_none()
            && self.safety.queued().next().is_none()
    }

    /// 仅允许核销该代次已终止的工作流。正在停止、回滚或未恢复均不可签收。
    pub(in super::super) fn review_scope(
        &self,
        remote: Option<u64>,
    ) -> Option<(u64, Option<OperationId>)> {
        if !self.quiet() {
            return None;
        }
        let Some(op) = self.safety.current() else {
            return Some((self.generation, None));
        };
        if remote != Some(self.generation)
            || op.id() != OperationId::new(self.generation)
            || op.intent().capability != "calibration.workflow"
            || op.current_step().is_some()
            || !op.unrestored().is_empty()
            || !matches!(
                op.phase(),
                Phase::Stopped | Phase::ResultUnknown | Phase::Failed
            )
        {
            return None;
        }
        Some((self.generation, Some(op.id())))
    }

    pub(in super::super) fn sign_review(
        &mut self,
        operation: Option<OperationId>,
        verified: review::Verified,
    ) -> Result<(), RecoveryError> {
        if self.review_scope(Some(self.generation)) != Some((self.generation, operation)) {
            return Err(RecoveryError::Changed);
        }
        verified.acknowledge().map_err(RecoveryError::Evidence)?;
        if let Some(id) = operation {
            self.safety
                .reconcile(
                    &human(),
                    id,
                    Reconcile::Stopped {
                        detail: "人工核查完毕，保留原始终态，不重发".into(),
                    },
                    now_ms(),
                )
                .map_err(RecoveryError::Safety)?;
        }
        // 即使核查前已允许过协作，也不留下可继续执行的授权。
        self.safety
            .takeover(&human(), now_ms())
            .map_err(RecoveryError::Safety)?;
        self.label = "已人工核查 · AI 关闭".into();
        Ok(())
    }

    pub(in super::super) fn can_reset(&self) -> bool {
        self.quiet() && self.emergency() && self.safety.current().is_none()
    }

    pub(in super::super) fn reset(
        &mut self,
        ticket: review::Emergency,
    ) -> Result<(), RecoveryError> {
        if !self.can_reset() {
            return Err(RecoveryError::Unresolved);
        }
        ticket.confirm().map_err(RecoveryError::Evidence)?;
        self.safety
            .reset_manual(&human(), now_ms())
            .map_err(RecoveryError::Safety)?;
        self.label = "已复位 · AI 关闭，须另外人工授权".into();
        Ok(())
    }
}

impl Workspace {
    pub(super) fn reconcile(&mut self, cx: &mut Context<Self>) {
        let Some(op) = self.assist.safety.current() else {
            return;
        };
        if op.intent().capability == "calibration.workflow" {
            self.workflow.open = true;
            self.workflow.message = "请使用流程核查，不能直接解除未知".into();
        } else if self.assist.quiet()
            && op.current_step().is_none()
            && op.unrestored().is_empty()
            && matches!(op.phase(), Phase::Failed | Phase::Stopped)
        {
            let id = op.id();
            self.assist.label = match self.assist.safety.reconcile(
                &human(),
                id,
                Reconcile::Stopped {
                    detail: "人工核对已停止，未声明恢复".into(),
                },
                now_ms(),
            ) {
                Ok(()) => "已核对停止结果".into(),
                Err(error) => format!("核对未完成 · {error}"),
            };
        } else {
            self.assist.label = "仍在途、未恢复或结果未知 · 需要独立事务凭据，保持闭锁".into();
        }
        cx.notify();
    }
}

impl Workspace {
    pub(in super::super) fn emergency_local(&mut self, cx: &mut Context<Self>) {
        let durable = self.latch_workflow(cx);
        let panel = &mut self.assist;
        if let Err(e) = panel.safety.emergency_stop(&human(), now_ms()) {
            panel.label = e.to_string();
        } else {
            if let Some(task) = panel.waiting.take() {
                task.abort();
                panel.generation += 1;
            }
            if let Some(intent) = panel.pending.take() {
                tokio::spawn(async move {
                    let _ = intent.reject().await;
                });
            }
            panel.selection = None;
            panel.layout = None;
            panel.calibration = None;
            panel.report = None;
            panel.analysis = None;
            panel.export = None;
            panel.layout_export = None;
            panel.binding_preview = None;
            panel.descriptor_probe = None;
            panel.restart = None;
            panel.label = if let Some(stop) = panel.stop.as_mut() {
                if let Some(tx) = stop.take() {
                    let _ = tx.send(());
                }
                "紧急停止，等待在途操作结果"
            } else {
                "已紧急停止，先在标定流程中核查和复位"
            }
            .into();
        }

        if !durable {
            panel.label = "急停落盘失败 · 本机闭锁，请立即核查状态目录，勿重启或操作设备".into();
        }
        cx.notify();
    }
}
