mod faults;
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
