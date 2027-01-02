use super::*;

#[test]
fn rollback_retry_disconnect_cannot_erase_unrestored_evidence() {
    let id = OperationId::new(1);
    let mut s = ready();
    s.propose(write_intent(1, 1, "kp"), 1).expect("提交");
    s.confirm(&human(), id, 2).expect("批准");
    s.begin_step(id, 3).expect("选择");
    s.finish_step(id, StepOutcome::Succeeded, 4).expect("完成");
    s.begin_step(id, 5).expect("写");
    s.takeover(&human(), 6).expect("接管");
    s.reconcile(
        &human(),
        id,
        Reconcile::Unrecovered {
            items: vec!["kp".into()],
        },
        7,
    )
    .expect("部分恢复");
    s.begin_rollback(&human(), id, 8).expect("重试");
    s.disconnect(9);
    s.connect(10);
    s.resync(0, 11).expect("同步");
    for outcome in [
        Reconcile::Succeeded,
        Reconcile::Stopped {
            detail: String::new(),
        },
    ] {
        assert_eq!(
            s.reconcile(&human(), id, outcome, 12),
            Err(SafetyError::ReconcileRequired(id))
        );
    }
    assert_eq!(s.current().expect("核对").unrestored(), ["kp"]);
    s.reconcile(&human(), id, Reconcile::Recovered, 13)
        .expect("确认恢复");
    assert!(!s.ai_allowed());
    s.authorize_ai(&human(), 14).expect("重新授权");
    assert!(s.ai_allowed());
}

#[test]
fn stop_sequences_never_reissue_in_flight_writes() {
    let id = OperationId::new(1);
    for mut sequence in 0..3_u32.pow(5) {
        let mut s = ready();
        s.propose(write_intent(1, 1, "kp"), 1).expect("提交");
        s.confirm(&human(), id, 2).expect("批准");
        s.begin_step(id, 3).expect("选择");
        s.finish_step(id, StepOutcome::Succeeded, 4).expect("完成");
        s.begin_step(id, 5).expect("写");
        for time in 6..11 {
            match sequence % 3 {
                0 => s.takeover(&human(), time).expect("接管"),
                1 => s.emergency_stop(&human(), time).expect("急停"),
                _ => assert_eq!(
                    s.cancel(&human(), id, time),
                    Ok(CancelOutcome::StopRequested)
                ),
            }
            sequence /= 3;
            assert!(s.begin_step(id, time).is_err());
            assert_eq!(s.current().expect("在途").phase(), Phase::Stopping);
            assert_eq!(
                s.audit_for_task(TaskId::new(1))
                    .filter(|e| e.action == AuditAction::StopRequested)
                    .count(),
                1
            );
            assert!(
                s.audit()
                    .iter()
                    .enumerate()
                    .all(|(i, e)| e.seq == i as u64 + 1)
            );
        }
    }
}

#[test]
fn human_work_survives_takeover_but_not_emergency_stop() {
    let mut s = ready();
    s.propose(human_query(1, 1), 1).expect("人工查询");
    s.pause(&human(), 2).expect("暂停");
    let before = s.audit().len();
    assert_eq!(
        s.takeover(&ai(), 3),
        Err(SafetyError::HumanOnly("人工接管"))
    );
    assert_eq!(
        s.emergency_stop(&ai(), 3),
        Err(SafetyError::HumanOnly("紧急停止"))
    );
    assert_eq!(s.audit().len(), before);
    s.takeover(&human(), 4).expect("接管");
    assert!(s.paused());
    assert_eq!(s.current().expect("保留人工查询").phase(), Phase::Running);
    s.emergency_stop(&human(), 5).expect("急停");
    assert!(!s.paused());
    assert_eq!(s.last().expect("人工查询停止").phase(), Phase::Stopped);
}

#[test]
fn stale_watermark_cannot_close_a_reported_or_inferred_gap() {
    for event in [
        observed(1, 1, 1, ObservedKind::Gap { skipped: 3 }),
        observed(4, 1, 1, ObservedKind::Intent),
    ] {
        let mut s = ready();
        s.observe(event);
        assert_eq!(s.resync(2, 110), Err(SafetyError::Blocked(Block::EventGap)));
        assert_eq!(s.stats().resyncs, 1);
        assert_eq!(
            s.authorize_ai(&human(), 111),
            Err(SafetyError::Blocked(Block::EventGap))
        );
        s.resync(3, 112).unwrap();
        assert!(!s.ai_authorized());
        assert_eq!(
            s.observe(observed(4, 1, 1, ObservedKind::Intent)),
            Delivery::Accepted
        );
        assert!(s.resync(3, 113).is_err());
        assert_eq!(
            s.observe(observed(4, 1, 1, ObservedKind::Intent)),
            Delivery::Duplicate(4)
        );
    }
}

#[test]
fn exhausted_stream_interrupts_an_inflight_write_and_needs_a_new_connection() {
    let mut s = ready();
    let id = OperationId::new(1);
    s.propose(write_intent(1, 1, "kp"), 4).unwrap();
    s.confirm(&human(), id, 5).unwrap();
    s.begin_step(id, 6).unwrap();
    s.finish_step(id, StepOutcome::Succeeded, 7).unwrap();
    s.begin_step(id, 8).unwrap();
    s.resync(u64::MAX - 1, 9).unwrap();
    let mut event = observed(1, 1, 1, ObservedKind::Intent);
    event.seq = u64::MAX;
    let delivered = s.stats().delivered;
    assert_eq!(s.observe(event), Delivery::Accepted);
    assert_eq!(s.stats().delivered, delivered + 1);
    assert_eq!(
        s.observe(observed(1, 1, 1, ObservedKind::Intent)),
        Delivery::Exhausted
    );
    assert!(!s.ai_authorized());
    assert_eq!(s.current().unwrap().phase(), Phase::ResultUnknown);
    assert!(s.resync(0, 110).is_err());
    assert_eq!(s.resync(u64::MAX, 111), Err(SafetyError::SequenceExhausted));
    s.disconnect(112);
    s.connect(113);
    s.resync(0, 114).unwrap();
    assert_eq!(
        s.authorize_ai(&human(), 115),
        Err(SafetyError::ReconcileRequired(id))
    );
}
