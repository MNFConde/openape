use super::*;

fn takeover_request(timeout: &'static str) -> Request<p::ActorRequest> {
    let mut request = Request::new(p::ActorRequest {
        kind: "human".into(),
        name: "operator".into(),
    });
    request
        .metadata_mut()
        .insert("grpc-timeout", timeout.parse().expect("期限"));
    request
}

#[test]
fn hour_budget_is_capped_but_not_rounded_down_to_zero() {
    assert_eq!(wait_budget("1H").expect("一小时"), DEFAULT_LEASE_TTL);
}

#[tokio::test]
async fn simultaneous_permits_remain_individually_visible_until_dropped() {
    let gate = InteractionState::default();
    let first = gate.admit(None, "first").await.expect("首项");
    let second = gate.admit(None, "second").await.expect("次项");
    let active = || gate.active.lock().expect("在途表");
    assert_eq!(active().len(), 2);
    drop(first);
    assert_eq!(
        active().get(&second.id).expect("次项仍在途").method,
        "second"
    );
    drop(second);
    assert!(active().is_empty());
}

#[tokio::test(start_paused = true)]
async fn exhausted_budget_cannot_create_a_pending_takeover() {
    let dir = temp_dir("expired-before-registration");
    let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    state.interaction.bind(&dir);
    let service = OpenApeService::new(Arc::new(state));
    let error = service
        .take_over(takeover_request("0n"))
        .await
        .expect_err("已到期");
    assert_eq!(error.code(), Code::DeadlineExceeded);
    assert!(!InteractionState::pending(&dir).expect("读取登记"));
    assert!(service.state.interaction.check().is_ok());
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test(start_paused = true)]
async fn lock_ready_at_deadline_keeps_registration_without_a_grant() {
    let dir = temp_dir("deadline-before-audit");
    let mut app = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    app.interaction.bind(&dir);
    let state = Arc::new(app);
    let service = OpenApeService::new(state.clone());
    let writes = state.leases.lock().await;
    let mut takeover = std::pin::pin!(service.take_over(takeover_request("10m")));
    std::future::poll_fn(|cx| {
        assert!(takeover.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    assert!(InteractionState::pending(&dir).expect("接管已登记"));
    tokio::time::advance(Duration::from_millis(10)).await;
    drop(writes);
    let error = takeover.await.expect_err("到期不得换代");
    assert_eq!(error.code(), Code::DeadlineExceeded);
    assert!(InteractionState::pending(&dir).expect("保留待核查"));
    assert!(state.interaction.check().is_err());
    assert!(!dir.join("takeover.jsonl").exists());
    std::fs::remove_dir_all(dir).expect("清理");
}

#[test]
fn unreadable_registration_state_blocks_admission() {
    let dir = temp_dir("invalid-parent");
    let file = dir.join("regular-file");
    std::fs::write(&file, b"not a directory").expect("普通文件");
    let mut gate = InteractionState::default();
    gate.bind(&file);
    assert_eq!(gate.check().unwrap_err().code(), Code::FailedPrecondition);
    std::fs::remove_dir_all(dir).expect("清理");
}
