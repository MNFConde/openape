use super::*;

impl Safety {
    /// 复位前必须没有队列、未结案或在途操作。此操作永远不授权 AI。
    pub fn reset_manual(&mut self, actor: &Actor, at_ms: u64) -> Result<(), SafetyError> {
        if !actor.source.is_human() {
            return Err(SafetyError::HumanOnly("人工复位"));
        }
        if let Some(op) = self.current.or_else(|| self.queue.front().copied()) {
            return Err(SafetyError::ReconcileRequired(op));
        }
        if !self.emergency_stop {
            return Err(SafetyError::InvalidIntent("没有待复位的急停".into()));
        }
        self.authorized = false;
        self.paused = false;
        self.taken_over = false;
        self.emergency_stop = false;
        self.audit.push_audit(
            at_ms,
            AuditAction::Reconciled,
            actor.clone(),
            None,
            "人工复位急停，仅恢复人工操作，AI 仍关闭",
            None,
            None,
        );
        Ok(())
    }
}

#[test]
fn reset_requires_human_and_never_reauthorizes() {
    let mut safety = Safety::new();
    let human = Actor::human("desktop");
    assert!(safety.reset_manual(&human, 1).is_err());
    safety.emergency_stop(&human, 2).unwrap();
    assert!(safety.reset_manual(&Actor::ai("peer"), 3).is_err());
    assert!(safety.emergency_stopped());
    safety.reset_manual(&human, 4).unwrap();
    assert!(!safety.ai_authorized() && !safety.ai_allowed());
    assert!(!safety.emergency_stopped());
    assert!(safety.reset_manual(&human, 5).is_err());
}
