use super::*;
use openape_workbench::takeover::{AuditAction, Phase, Safety};
use std::time::Duration;

#[tokio::test]
async fn approval_starts_only_the_displayed_live_request() -> std::io::Result<()> {
    let deadline = Duration::from_secs(30);
    let tick = Duration::from_nanos(1);
    for (accept, elapsed, changed, restarted, allowed) in [
        (true, deadline - tick, false, false, true),
        (false, Duration::ZERO, false, false, false),
        (true, deadline, false, false, false),
        (true, deadline + tick, false, false, false),
        (true, Duration::ZERO, true, false, false),
        (true, Duration::ZERO, false, true, false),
    ] {
        let (_client, mut intent) = approval_request("session_status").await?;
        let human = Actor::human("desktop");
        let ready = || {
            let mut safety = Safety::new();
            safety.connect(1);
            safety.sync_local(2).expect("同步");
            safety.authorize_ai(&human, 3).expect("允许审批");
            safety
        };
        let mut safety = ready();
        let operation = OperationId::new(7);
        intent
            .propose(&mut safety, 7, "查询".into(), vec![], 4)
            .expect("提交");
        if changed {
            let mut replacement = intent.operation_intent(7, "查询".into(), vec![]);
            replacement.capability = "session.operation_history".into();
            // 重建的会话可能复用旧审批号，但展示的能力已经不同。
            safety = ready();
            safety.propose(replacement, 5).expect("新会话提交");
        }
        let (tx, rx) = tokio::sync::watch::channel(());
        if restarted {
            tx.send(()).expect("通知重启");
        }
        tokio::time::pause();
        intent.received = tokio::time::Instant::now();
        tokio::time::advance(elapsed).await;
        let result = intent.decide(
            &mut safety,
            Decision {
                operation,
                at_ms: 6,
                accept,
                port: 0,
                calibration: CalibrationContext::default(),
                restart: Some(rx),
            },
        );
        tokio::time::resume();
        let phase = safety.operation(operation).expect("操作").phase();
        let recorded = |action| safety.audit().iter().any(|entry| entry.action == action);
        assert_eq!(recorded(AuditAction::StepStarted), allowed);
        assert_eq!(recorded(AuditAction::Denied), !allowed);
        if allowed {
            assert!(matches!(result, Ok(Some(_))));
            assert_eq!(phase, Phase::Running);
        } else {
            assert_eq!(phase, Phase::Cancelled);
            if accept {
                assert!(matches!(result, Err(Refusal::Stale)));
            } else {
                assert!(matches!(result, Ok(None)));
            }
        }
    }
    Ok(())
}
