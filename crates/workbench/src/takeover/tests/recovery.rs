use super::*;

const ID: OperationId = OperationId::new(1);
fn writing() -> Safety {
    let mut s = ready();
    s.propose(write_intent(1, 1, "kp"), 4).unwrap();
    s.confirm(&human(), ID, 5).unwrap();
    s.begin_step(ID, 6).unwrap();
    s.finish_step(ID, StepOutcome::Succeeded, 7).unwrap();
    s.begin_step(ID, 8).unwrap();
    s
}

#[test]
fn observation_counters_distinguish_local_duplicates_and_reported_gaps() {
    let mut s = Safety::new();
    assert!(!s.synced());
    assert!(!s.follow());
    assert!(!s.ai_authorized());
    s.connect(1);
    s.sync_local(2).unwrap();
    assert_eq!(s.block(), Some(Block::NotAuthorized));
    assert_eq!(s.stats().resyncs, 1);
    s.authorize_ai(&human(), 3).unwrap();
    s.sync_local(4).unwrap();
    assert!(!s.ai_authorized());
    assert_eq!(
        s.observe(observed(0, 1, 1, ObservedKind::Intent)),
        Delivery::Duplicate(0)
    );
    assert_eq!(
        s.sync_local(5),
        Err(SafetyError::Blocked(Block::AwaitingSync))
    );
    for skipped in 0..=1 {
        let got = s.observe(observed(skipped + 1, 1, 1, ObservedKind::Gap { skipped }));
        assert_eq!(
            got,
            if skipped == 0 {
                Delivery::Accepted
            } else {
                Delivery::ReportedGap { skipped }
            }
        );
    }
    assert_eq!(s.last_seq(), Some(2));
    s.resync(2, 105).unwrap();
    assert_eq!(
        s.observe(observed(4, 1, 1, ObservedKind::Intent)),
        Delivery::Gap {
            expected: 3,
            got: 4
        }
    );
    assert_eq!(
        s.stats(),
        Stats {
            resyncs: 3,
            delivered: 1,
            gaps: 2,
            duplicate_events: 1,
            duplicate_proposals: 0
        }
    );
    s.disconnect(106);
    assert!(!s.synced());
    s.connect(107);
    assert_eq!(
        s.sync_local(108),
        Err(SafetyError::Blocked(Block::AwaitingSync))
    );
}

#[test]
fn queued_approval_does_not_start_and_rejection_removes_only_its_slot() {
    let mut s = ready();
    let q = OperationId::new(2);
    for n in [1, 2, 2, 3] {
        s.propose(write_intent(n, 1, "kp"), 4).unwrap();
    }
    assert_eq!(s.stats().duplicate_proposals, 1);
    assert_eq!(
        s.audit()
            .iter()
            .find(|a| a.action == AuditAction::Promoted)
            .unwrap()
            .detail,
        "等待人工确认"
    );
    s.confirm(&human(), q, 5).unwrap();
    assert_eq!(s.operation(q).unwrap().phase(), Phase::Queued);
    assert!(s.audit().last().unwrap().detail.starts_with("人工确认写入"));
    s.reject(&human(), q, 6).unwrap();
    assert!(!s.operation(q).unwrap().stop_requested());
    assert_eq!(
        s.queued().map(Operation::id).collect::<Vec<_>>(),
        [OperationId::new(3)]
    );
    assert_eq!(
        s.begin_step(OperationId::new(99), 7),
        Err(SafetyError::UnknownOperation(OperationId::new(99)))
    );
    assert_eq!(s.begin_step(q, 8), Err(SafetyError::NotCurrent(q)));
    s.cancel(&human(), OperationId::new(3), 9).unwrap();
    assert_eq!(s.queued().count(), 0);
    s.cancel(&human(), ID, 10).unwrap();
    assert_eq!(s.queued().count(), 0);
    assert!(
        s.operations()
            .all(|op| op.phase() == Phase::Cancelled && !op.stop_requested())
    );
}

#[test]
fn amendments_cannot_switch_any_one_identity_field() {
    let mut s = ready();
    let initial = query_intent(1, 1);
    s.propose(initial.clone(), 4).unwrap();
    for replacement in [query_intent(1, 2), human_query(1, 1), gated_query(1, 1), {
        let mut changed = initial.clone();
        changed.capability = "other".into();
        changed
    }] {
        replacement.validate().unwrap();
        assert!(matches!(
            s.amend(&human(), ID, replacement, 5),
            Err(SafetyError::InvalidIntent(_))
        ));
        assert_eq!(s.current().unwrap().intent(), &initial);
    }
    s.begin_step(ID, 6).unwrap();
    s.finish_step(ID, StepOutcome::Succeeded, 7).unwrap();
    let mut changed = initial;
    changed.summary = "changed".into();
    assert!(matches!(
        s.amend(&human(), ID, changed, 8),
        Err(SafetyError::InvalidPhase { .. })
    ));
}

#[test]
fn repeated_takeover_cancels_queue_once_and_disconnect_preserves_unknown_step() {
    let mut s = writing();
    assert_eq!(s.current().unwrap().progress().cancelled, 0);
    s.propose(query_intent(2, 1), 9).unwrap();
    for t in [10, 11] {
        s.takeover(&human(), t).unwrap();
        assert!(
            s.audit()
                .iter()
                .any(|a| a.action == AuditAction::TakenOver && a.at_ms == 10)
        );
    }
    assert!(!s.ai_authorized());
    assert_eq!(
        s.audit()
            .iter()
            .filter(|a| a.action == AuditAction::TakenOver)
            .count(),
        1
    );
    assert!(!s.operation(OperationId::new(2)).unwrap().stop_requested());
    let p = s.current().unwrap().progress();
    assert_eq!((p.completed, p.cancelled, p.in_flight), (1, 2, Some(1)));
    s.disconnect(12);
    assert_eq!(s.current().unwrap().step_states()[1], StepState::Unknown);
    assert_eq!(s.unresolved_current(), Some(ID));
    s.connect(13);
    s.resync(0, 14).unwrap();
    s.reconcile(
        &human(),
        ID,
        Reconcile::Failed {
            detail: "not applied".into(),
        },
        15,
    )
    .unwrap();
    assert_eq!(s.unresolved_current(), Some(ID));
    s.begin_rollback(&human(), ID, 16).unwrap();
    assert!(!s.current().unwrap().stop_requested());
    s.finish_rollback(&human(), ID, vec!["kp".into()], 17)
        .unwrap();
    assert!(!s.current().unwrap().stop_requested());
    s.reconcile(&human(), ID, Reconcile::Recovered, 18).unwrap();
    assert!(!s.operation(ID).unwrap().stop_requested());
    assert!(!s.ai_allowed());
}

#[test]
fn settled_outcomes_clear_stop_request_without_regranting_authority() {
    for outcome in [
        Reconcile::Succeeded,
        Reconcile::Stopped {
            detail: "verified".into(),
        },
        Reconcile::Unrecovered {
            items: vec!["kp".into()],
        },
    ] {
        let mut s = writing();
        s.takeover(&human(), 9).unwrap();
        s.reconcile(&human(), ID, outcome, 10).unwrap();
        assert!(!s.operation(ID).unwrap().stop_requested());
        assert!(!s.ai_authorized());
    }
}

#[test]
fn completion_audit_is_specific_to_the_actual_outcome() {
    for result in [
        StepOutcome::Succeeded,
        StepOutcome::Failed {
            detail: "failed".into(),
        },
        StepOutcome::Unknown {
            detail: "unknown".into(),
        },
    ] {
        let mut s = writing();
        s.takeover(&human(), 9).unwrap();
        s.finish_step(ID, result, 10).unwrap();
        let op = s.operation(ID).unwrap();
        for (action, phase) in [
            (AuditAction::Stopped, Phase::Stopped),
            (AuditAction::UnknownResult, Phase::ResultUnknown),
        ] {
            assert_eq!(
                s.audit().iter().any(|a| a.action == action),
                op.phase() == phase
            );
        }
        if op.phase() != Phase::ResultUnknown {
            assert!(!op.stop_requested());
        }
    }
}

#[test]
fn refusal_and_disconnect_leave_no_pending_stop_or_replay() {
    for mut intent in [query_intent(1, 1), write_intent(1, 1, "kp")] {
        let mut s = ready();
        for text in [" ", "read\nname"] {
            let mut malformed = intent.clone();
            malformed.capability = text.into();
            assert!(malformed.validate().is_err());
        }
        s.propose(intent.clone(), 4).unwrap();
        s.disconnect(5);
        assert!(!s.ai_authorized());
        assert!(!s.operation(ID).unwrap().stop_requested());
        assert_eq!(s.operation(ID).unwrap().phase(), Phase::Cancelled);
        if intent.class == OperationClass::Write {
            intent.steps.retain(|step| step.kind != StepKind::Write);
            assert!(intent.validate().is_err());
        }
    }
}

#[test]
fn task_history_and_stops_distinguish_started_from_pending_work() {
    for running in [false, true] {
        let mut s = ready();
        s.propose(write_intent(1, 1, "kp"), 4).unwrap();
        s.propose(query_intent(2, 2), 5).unwrap();
        assert_eq!(
            s.operations_for_task(TaskId::new(1))
                .map(Operation::id)
                .collect::<Vec<_>>(),
            [ID]
        );
        if running {
            s.confirm(&human(), ID, 6).unwrap();
        }
        s.takeover(&human(), 7).unwrap();
        assert!(!s.operation(ID).unwrap().stop_requested());
        assert!(
            s.audit_for_task(TaskId::new(1))
                .last()
                .unwrap()
                .detail
                .ends_with(if running {
                    "未执行步骤"
                } else {
                    "未执行操作"
                })
        );
    }
}

#[test]
fn stop_after_write_requires_readback_even_between_steps() {
    let mut s = writing();
    s.finish_step(ID, StepOutcome::Succeeded, 9).unwrap();
    s.takeover(&human(), 10).unwrap();
    assert_eq!(s.current().unwrap().phase(), Phase::ResultUnknown);
    assert!(s.current().unwrap().stop_requested());
    assert_eq!(
        s.authorize_ai(&human(), 11),
        Err(SafetyError::ReconcileRequired(ID))
    );
}

#[test]
fn query_cancel_and_normal_completion_do_not_leave_stop_latched() {
    for cancel in [true, false] {
        let mut s = ready();
        s.propose(query_intent(1, 1), 4).unwrap();
        if cancel {
            s.cancel(&human(), ID, 5).unwrap();
        } else {
            for i in 0..2 {
                s.begin_step(ID, 5 + 2 * i).unwrap();
                s.finish_step(ID, StepOutcome::Succeeded, 6 + 2 * i)
                    .unwrap();
            }
        }
        assert!(!s.operation(ID).unwrap().stop_requested());
    }
}

#[test]
fn approval_cannot_be_rejected_as_unstarted_after_promotion() {
    let mut s = ready();
    s.propose(write_intent(1, 1, "kp"), 4).unwrap();
    s.confirm(&human(), ID, 5).unwrap();
    assert_eq!(
        s.reject(&human(), ID, 6),
        Err(SafetyError::InvalidPhase {
            operation: ID,
            phase: Phase::Running
        })
    );
    assert_eq!(s.begin_step(ID, 7).unwrap(), 0);
}

#[test]
fn rejecting_current_promotes_next_without_retaining_approval() {
    let mut s = ready();
    s.propose(write_intent(1, 1, "kp"), 4).unwrap();
    s.propose(query_intent(2, 2), 5).unwrap();
    s.reject(&human(), ID, 6).unwrap();
    assert_eq!(s.current().unwrap().id(), OperationId::new(2));
    assert_eq!(s.queued().count(), 0);
    assert!(!s.operation(ID).unwrap().stop_requested());
}

#[test]
fn observed_confirmation_never_replaces_human_approval() {
    let mut safety = ready();
    safety.propose(write_intent(1, 60, "kp"), 10).expect("提交");
    let operation = safety.current().expect("当前").id();
    assert_eq!(
        safety.observe(observed(1, 60, 1, ObservedKind::ConfirmationRequest)),
        Delivery::Accepted
    );
    let receipt = safety.audit().last().expect("确认请求观测回执");
    assert_eq!(receipt.action, AuditAction::Observed);
    assert_eq!(receipt.task, Some(TaskId::new(60)));
    assert_eq!(receipt.operation, Some(operation));
    assert_eq!(receipt.detail, "观测到人工确认请求");
    assert_eq!(receipt.result, None);
    assert_eq!(
        safety.observe(observed(2, 60, 1, ObservedKind::Confirmed)),
        Delivery::Accepted
    );
    let receipt = safety.audit().last().expect("确认事件观测回执");
    assert_eq!(receipt.action, AuditAction::Observed);
    assert_eq!(receipt.task, Some(TaskId::new(60)));
    assert_eq!(receipt.operation, Some(operation));
    assert_eq!(receipt.detail, "观测到人工确认事件");
    assert_eq!(receipt.result, None);
    assert_eq!(safety.current().map(Operation::id), Some(operation));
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
fn in_flight_write_confirmation_is_idempotent_and_rejection_cannot_cancel_it() {
    let mut s = ready();
    let current = OperationId::new(1);
    let queued = OperationId::new(2);
    s.propose(write_intent(1, 1, "kp"), 4).unwrap();
    s.propose(write_intent(2, 1, "rpm"), 5).unwrap();
    s.confirm(&human(), current, 6).unwrap();
    s.begin_step(current, 7).unwrap();
    s.finish_step(current, StepOutcome::Succeeded, 8).unwrap();
    s.begin_step(current, 9).unwrap();

    let audit_len = s.audit().len();
    let in_flight = s.operation(current).unwrap().clone();
    s.confirm(&human(), current, 10).expect("重复确认保持幂等");
    assert_eq!(s.audit().len(), audit_len);
    assert_eq!(s.operation(current), Some(&in_flight));
    assert_eq!(
        s.reject(&human(), current, 11),
        Err(SafetyError::InvalidPhase {
            operation: current,
            phase: Phase::Running,
        })
    );
    assert_eq!(s.operation(current), Some(&in_flight));

    s.confirm(&human(), queued, 12)
        .expect("排队项可以先记录人工确认");
    assert_eq!(s.operation(queued).unwrap().phase(), Phase::Queued);
    assert_eq!(s.operation(queued).unwrap().confirmed_by(), Some(&human()));
    assert_eq!(s.reject(&human(), queued, 13), Ok(()));
    assert_eq!(s.operation(queued).unwrap().phase(), Phase::Cancelled);
    assert_eq!(s.current().map(Operation::id), Some(current));
}

#[test]
fn disconnect_during_event_gap_requires_sync_and_new_human_authorization() {
    let mut s = ready();
    assert_eq!(
        s.observe(observed(2, 1, 1, ObservedKind::Intent)),
        Delivery::Gap {
            expected: 1,
            got: 2,
        }
    );
    assert_eq!(s.block(), Some(Block::EventGap));
    s.disconnect(5);
    assert_eq!(s.block(), Some(Block::Disconnected));
    assert!(!s.synced());
    assert!(!s.ai_authorized());

    s.connect(6);
    assert_eq!(s.block(), Some(Block::AwaitingSync));
    s.resync(0, 7).unwrap();
    assert_eq!(s.block(), Some(Block::NotAuthorized));
    assert!(!s.ai_allowed());
    s.authorize_ai(&human(), 8).unwrap();
    assert!(s.ai_allowed());
}

#[test]
fn takeover_cancels_each_live_pending_operation_once_without_count_side_effects() {
    let mut s = ready();
    s.propose(write_intent(1, 1, "kp"), 4).unwrap();
    s.propose(query_intent(2, 1), 5).unwrap();
    s.propose(query_intent(3, 1), 6).unwrap();

    s.takeover(&human(), 7).unwrap();
    assert_eq!(s.queued().count(), 0);
    for id in [
        OperationId::new(1),
        OperationId::new(2),
        OperationId::new(3),
    ] {
        assert_eq!(s.operation(id).unwrap().phase(), Phase::Cancelled);
    }
    let cancelled = s
        .audit()
        .iter()
        .filter(|entry| entry.action == AuditAction::Cancelled)
        .count();
    assert_eq!(cancelled, 3);

    s.takeover(&human(), 8).unwrap();
    assert_eq!(
        s.audit()
            .iter()
            .filter(|entry| entry.action == AuditAction::Cancelled)
            .count(),
        cancelled
    );
}
