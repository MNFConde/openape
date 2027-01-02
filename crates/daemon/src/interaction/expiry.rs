//! 独占租约到期审计和换代前的时限检查。
use super::*;

impl InteractionState {
    pub(super) fn cancel_expiry(&self) {
        if let Some((_, task)) = self
            .expiry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            task.abort();
        }
    }

    // 到期审计可能同步落盘。仅在空闲时更新租约时标，避免跨过仍有效的旧租约边界。
    pub(super) fn before_grant(
        &self,
        state: LeaseState,
        now: Instant,
        deadline: tokio::time::Instant,
    ) -> Result<Instant, Status> {
        let grant_at = if matches!(state, LeaseState::Free) {
            self.record_expiry()?;
            Instant::now()
        } else {
            now
        };
        if tokio::time::Instant::now() >= deadline {
            return Err(Status::deadline_exceeded("等待在途操作超时"));
        }
        Ok(grant_at)
    }

    // 调用者持有 book 锁且已确认空闲。新申请可能比到期任务先被调度。
    pub(super) fn record_expiry(&self) -> Result<(), Status> {
        let mut watch = self
            .expiry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((actor, task)) = watch.as_ref() {
            self.record("expired", actor, "", None)?;
            task.abort();
            *watch = None;
        }
        Ok(())
    }

    // 授权仍由单调时钟裁决。定时任务只负责在客户端消失后记录过期，不续租。
    pub(super) fn watch_expiry(state: &Arc<AppState>, view: &openape_session::LeaseView) {
        let weak = Arc::downgrade(state);
        let actor = view.audit_label();
        let mut deadline = view.expires_at();
        state.interaction.cancel_expiry();
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep_until(deadline.into()).await;
                let Some(state) = weak.upgrade() else { break };
                let gate = &state.interaction;
                let book = gate.book.lock().await;
                match book.status(Instant::now()) {
                    LeaseState::Held(current) if current.audit_label() == actor => {
                        deadline = current.expires_at();
                    }
                    LeaseState::Free => {
                        if let Err(error) = gate.record_expiry() {
                            tracing::error!(%error, "交互到期审计未写入");
                        }
                        break;
                    }
                    LeaseState::Held(_) => break,
                }
            }
        });
        *state
            .interaction
            .expiry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((view.audit_label(), task.abort_handle()));
    }
}
