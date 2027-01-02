//! 事务未闭合时在内存和状态目录保留人工核查要求。
use super::{BatchOutcome, InteractionState, Ordering, Status};

impl InteractionState {
    /// 结果未持久化时，不能依赖仅在请求存活期间可见的在途表。
    pub(crate) fn quarantine_batch(&self, transaction: &str) {
        self.quarantine("batch_journal_failure", transaction);
    }

    pub(crate) fn quarantine_interrupted(&self, transaction: &str) {
        self.quarantine("batch_interrupted", transaction);
    }

    pub(crate) fn quarantine_page(&self) {
        self.quarantine("page_restore_unconfirmed", "diff_pages");
    }

    fn quarantine(&self, reason: &'static str, transaction: &str) {
        self.blocked.store(true, Ordering::Release);
        self.record_quarantine(reason, transaction, BatchOutcome::Unknown);
    }

    /// 单点写入已到达下发边界，回读、审计或任务终态未能确认。
    pub(crate) fn quarantine_single(&self, origin: &'static str) {
        self.record_quarantine("single_write_unconfirmed", origin, BatchOutcome::Unknown);
    }

    /// 回滚未核对时禁止继续写入，保留当前进程独立读回与审计核查。
    pub(crate) fn quarantine_unrestored(&self, transaction: &str) {
        self.record_quarantine("batch_unrestored", transaction, BatchOutcome::Unrestored);
    }

    pub(crate) fn check_write(&self) -> Result<(), Status> {
        self.check()?;
        if self.quarantine_reason.get().is_some() {
            return Err(Status::failed_precondition(
                "写入结果或恢复状态未确认，已暂停写入，请人工核查",
            ));
        }
        Ok(())
    }

    fn record_quarantine(&self, reason: &'static str, transaction: &str, outcome: BatchOutcome) {
        use std::io::Write;
        let _ = self.quarantine_reason.set(reason);
        let Some(dir) = &self.dir else { return };
        let record = serde_json::json!({
            "reason": reason,
            "transaction": transaction,
            "outcome": outcome.label(),
            "requires_review": true,
        });
        // 并发接管已登记时保留原文。它持有同一批次的快照，排空后也会拒绝授予。
        let result =
            std::fs::File::create_new(dir.join("takeover.pending")).and_then(|mut file| {
                writeln!(file, "{record}")?;
                file.sync_all()
            });
        if let Err(error) = result
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            tracing::error!(%transaction, %error, "操作隔离登记未落盘，重启前须人工核查");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_marker_distinguishes_unrestored_from_interrupted_on_restart() {
        for (reason, outcome) in [
            ("batch_interrupted", "unknown"),
            ("batch_unrestored", "unrestored"),
            ("single_write_unconfirmed", "unknown"),
        ] {
            let dir = std::env::temp_dir().join(format!(
                "openape-write-review-{}-{outcome}",
                openape_session::fresh_instance_id()
            ));
            std::fs::create_dir(&dir).expect("创建状态目录");
            let mut initial = InteractionState::default();
            initial.bind(&dir);
            match reason {
                "batch_interrupted" => initial.quarantine_interrupted("tx-3"),
                "batch_unrestored" => initial.quarantine_unrestored("tx-3"),
                _ => initial.quarantine_single("tx-3"),
            }
            assert!(initial.check_write().is_err());
            if reason == "single_write_unconfirmed" {
                assert!(initial.check().is_ok(), "仍允许独立核查");
            }
            let bytes = std::fs::read(dir.join("takeover.pending")).expect("核查登记");
            let marker: serde_json::Value = serde_json::from_slice(&bytes).expect("结构");
            assert_eq!(marker["transaction"], "tx-3");
            assert_eq!(marker["outcome"], outcome);
            assert_eq!(marker["reason"], reason);
            assert_eq!(marker["requires_review"], true);
            let mut restarted = InteractionState::default();
            restarted.bind(&dir);
            assert!(restarted.check_write().is_err());
            std::fs::remove_dir_all(dir).expect("清理");
        }
    }
}
