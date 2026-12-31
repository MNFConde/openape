use super::*;
#[test]
fn every_rpc_has_an_explicit_policy() {
    let mut service = "";
    for line in include_str!("../../../proto/proto/openape/v1/openape.proto")
        .lines()
        .map(str::trim)
    {
        if let Some(rest) = line.strip_prefix("service ") {
            service = rest.split_whitespace().next().unwrap_or_default();
        }
        if let Some(rest) = line.strip_prefix("rpc ") {
            let name = rest.split('(').next().unwrap_or_default();
            let path = format!("/openape.v1.{service}/{name}");
            assert!(active(&path).is_some(), "{path}");
        }
    }
    assert!(active("/openape.v1.New/Health").is_none());
}

#[tokio::test]
#[allow(clippy::expect_used)]
async fn timed_out_takeover_stays_blocked_after_completion_and_restart() {
    use std::time::Duration;
    let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    let dir = std::env::temp_dir().join(format!("openape-pending-{}", state.instance()));
    std::fs::create_dir(&dir).expect("独占目录");
    state.interaction.bind(&dir);
    let state = Arc::new(state);
    let service = OpenApeService::new(state.clone());
    let permit = state
        .interaction
        .admit(None, "test-operation")
        .await
        .expect("已在途");
    let mut request = Request::new(p::ActorRequest {
        kind: "human".into(),
        name: "operator".into(),
    });
    request.set_timeout(Duration::from_millis(250));
    let err = tokio::time::timeout(
        Duration::from_secs(3),
        service.interaction_grant(request, true),
    )
    .await
    .expect("遵守较短的 RPC 期限")
    .expect_err("仍有在途命令");
    assert_eq!(err.code(), tonic::Code::DeadlineExceeded);
    let pending = std::fs::read_to_string(dir.join("takeover.pending")).expect("保留登记");
    assert!(pending.contains("test-operation"));
    drop(permit);
    assert!(state.interaction.admit(None, "late").await.is_err());
    assert!(matches!(
        state.interaction.book.lock().await.status(Instant::now()),
        LeaseState::Free
    ));
    let mut restarted = InteractionState::default();
    restarted.bind(&dir);
    assert!(restarted.admit(None, "restart").await.is_err());
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test]
#[allow(clippy::expect_used)]
async fn takeover_keeps_unconfirmed_batches_quarantined() {
    use std::time::Duration;
    for outcome in ["unknown", "unrestored", "changed", "page_failure"] {
        let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
        let dir =
            std::env::temp_dir().join(format!("openape-review-{outcome}-{}", state.instance()));
        std::fs::create_dir(&dir).expect("独占目录");
        state.interaction.bind(&dir);
        let state = Arc::new(state);
        let service = OpenApeService::new(state.clone());
        let gate = &state.interaction;
        let permit = gate.admit(None, BATCH_PATH).await.expect("批次准入");
        permit
            .begin_batch(gate, Some("write-42"))
            .expect("开始批写");
        let request = Request::new(p::ActorRequest {
            kind: "human".into(),
            name: "operator".into(),
        });
        let pending = dir.join("takeover.pending");
        let finish = async {
            while !gate.blocked.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
            assert!(
                std::fs::read_to_string(&pending)
                    .expect("待核查登记")
                    .contains("write-42")
            );
            match outcome {
                "changed" => {
                    std::fs::write(&pending, "replacement").expect("替换登记");
                    permit.finish_batch(true, false);
                }
                "page_failure" => {
                    gate.quarantine_page();
                    permit.finish_batch(true, false);
                }
                "unrestored" => permit.finish_batch(false, true),
                _ => {}
            }
            drop(permit);
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(service.interaction_grant(request, true), finish)
        })
        .await
        .expect("接管不死锁");
        assert_eq!(
            result.expect_err("禁止交接").code(),
            tonic::Code::FailedPrecondition
        );
        assert!(pending.exists());
        assert!(gate.admit(None, BATCH_PATH).await.is_err());
        assert!(matches!(
            gate.book.lock().await.status(Instant::now()),
            LeaseState::Free
        ));
        if outcome != "changed" {
            let audit: serde_json::Value = serde_json::from_slice(
                &std::fs::read(dir.join("takeover.jsonl")).expect("核查审计"),
            )
            .expect("解析核查记录");
            assert_eq!(audit["requires_review"], true);
            assert_eq!(audit["operations"]["0"]["transaction"], "write-42");
            if outcome == "page_failure" {
                assert_eq!(audit["quarantine_reason"], "page_restore_unconfirmed");
                assert_eq!(audit["operations"]["0"]["outcome"], "committed");
            } else {
                assert_eq!(audit["operations"]["0"]["outcome"], outcome);
            }
        }
        std::fs::remove_dir_all(dir).expect("清理");
    }
}
