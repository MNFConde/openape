use super::*;
use openape_proto::interaction_server::Interaction as _;
use openape_session::LeaseErrorCode;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;
use tokio::sync::{Barrier, Notify, Semaphore};
use tonic::Code;

static DIR_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let serial = DIR_SERIAL.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "openape-interaction-{name}-{}-{serial}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("创建交互测试目录");
    dir
}

fn human(name: &str) -> Actor {
    Actor::new(ActorKind::Human, name).expect("人工署名")
}

fn numbered<T>(message: T, token: &LeaseToken, id: u64) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert(HEADER, token.to_wire().parse().expect("交互令牌"));
    request
        .metadata_mut()
        .insert("x-openape-request-id", id.into());
    request
}

fn small_request() -> p::ReadRequest {
    p::ReadRequest {
        address: "0x1000".into(),
        len: 2,
    }
}

fn small_response() -> p::ReadResponse {
    p::ReadResponse {
        channel: "ch".into(),
        address: "0x1000".into(),
        len: 2,
        data_hex: "00".into(),
    }
}

fn large_response() -> p::ReadResponse {
    p::ReadResponse {
        data_hex: "a".repeat(600_000),
        ..Default::default()
    }
}

async fn interaction_token(state: &InteractionState, actor: Actor) -> LeaseToken {
    let mut book = state.book.lock().await;
    let grant = book.acquire(actor, Instant::now()).expect("申请交互租约");
    grant.token().clone()
}

#[tokio::test]
async fn interaction_lease_expiry_boundary_allows_no_grace() {
    let state = InteractionState::default();
    let actor = Actor::cli("operator").expect("署名");
    let start = Instant::now();
    let (token, expires) = {
        let mut book = state.book.lock().await;
        let grant = book.acquire(actor, start).expect("申请交互租约");
        (grant.token().clone(), grant.expires_at())
    };
    assert_eq!(expires, start + DEFAULT_LEASE_TTL);
    let before = expires - Duration::from_nanos(1);
    let after = expires + Duration::from_nanos(1);
    {
        let mut book = state.book.lock().await;
        assert!(matches!(book.status(before), LeaseState::Held(_)));
        assert_eq!(book.status(expires), LeaseState::Free);
        assert_eq!(book.status(after), LeaseState::Free);
        assert_eq!(
            book.authorize(&token, before)
                .expect("到期前有效")
                .expires_at(),
            expires
        );
        assert_eq!(
            book.authorize(&token, expires)
                .expect_err("到期时刻即失效")
                .code(),
            LeaseErrorCode::Expired
        );
        assert_eq!(
            book.authorize(&token, after)
                .expect_err("到期后失效")
                .code(),
            LeaseErrorCode::Expired
        );
    }
    {
        let mut book = state.book.lock().await;
        assert_eq!(
            book.renew(&token, expires)
                .expect_err("到期不可续租")
                .code(),
            LeaseErrorCode::Expired
        );
        assert_eq!(
            book.release(&token, after)
                .expect_err("过期不可释放")
                .code(),
            LeaseErrorCode::Expired
        );
        let next = book
            .acquire(human("next"), after)
            .expect("到期后可重新申请");
        assert_ne!(next.token(), &token);
        assert_eq!(book.status(after), LeaseState::Held(next.view().clone()));
        assert_eq!(
            book.authorize(&token, after)
                .expect_err("旧令牌不可复活")
                .code(),
            LeaseErrorCode::Expired
        );
    }
}

#[tokio::test]
async fn interaction_methods_reject_expired_token_and_admit_new_session() {
    let state = InteractionState::default();
    let actor = Actor::cli("old").expect("署名");
    let token = interaction_token(&state, actor.clone()).await;
    let wire = token.to_wire();

    assert!(state.admit(Some(wire.as_str()), "active").await.is_ok());
    let denied = state
        .admit(None, "anonymous")
        .await
        .err()
        .expect("有效租约独占");
    assert_eq!(denied.code(), Code::PermissionDenied);
    assert!(
        state
            .write_session(Some(wire.as_str()), &human("other"))
            .await
            .is_err()
    );
    assert!(
        state
            .write_session(Some(wire.as_str()), &actor)
            .await
            .expect("同主")
            .is_some()
    );
    assert!(state.write_session(None, &actor).await.is_err());

    let app = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
    let service = OpenApeService::new(app.clone());
    let past = Instant::now() - DEFAULT_LEASE_TTL - Duration::from_secs(1);
    let old_token = {
        let mut book = app.interaction.book.lock().await;
        book.acquire(actor.clone(), past)
            .expect("过期租约")
            .token()
            .clone()
    };
    let old_wire = old_token.to_wire();
    let mut heartbeat = Request::new(p::Empty {});
    heartbeat
        .metadata_mut()
        .insert(HEADER, old_wire.parse().expect("令牌"));
    let error = service
        .heartbeat(heartbeat)
        .await
        .expect_err("过期不可续租");
    assert_eq!(error.code(), Code::PermissionDenied);
    assert_eq!(
        error.metadata().get("x-openape-reason").expect("原因"),
        "lease_expired"
    );
    let metadata = error.metadata();
    assert_eq!(
        metadata
            .get("x-openape-code")
            .and_then(|value| value.to_str().ok()),
        Some("4021")
    );
    assert_eq!(
        metadata
            .get("x-openape-execution")
            .and_then(|value| value.to_str().ok()),
        Some("rejected")
    );
    assert_eq!(
        metadata
            .get("x-openape-recovery")
            .and_then(|value| value.to_str().ok()),
        Some("not_required")
    );
    assert_eq!(
        metadata
            .get("x-openape-retry")
            .and_then(|value| value.to_str().ok()),
        Some("after_condition")
    );
    let payload = metadata
        .get_bin("x-openape-diagnostic-bin")
        .and_then(|value| value.to_bytes().ok());
    let bytes = payload.as_deref().expect("租约诊断");
    let diagnostic = openape_diag::decode_diagnostic(error.message(), Some(bytes), |key| {
        metadata.get(key)?.to_str().ok()
    })
    .expect("严格解码租约诊断");
    assert_eq!(diagnostic.code().to_string(), "4021");
    assert_eq!(
        diagnostic.execution(),
        openape_diag::ExecutionState::Rejected
    );
    assert_eq!(
        diagnostic.recovery(),
        openape_diag::RecoveryState::NotRequired
    );
    assert_eq!(diagnostic.retry().kind(), "after_condition");
    assert_eq!(
        diagnostic.target().and_then(|target| target.field()),
        Some("token")
    );
    assert!(!diagnostic.auto_retry_allowed());
    assert!(!String::from_utf8_lossy(bytes).contains(&old_wire));
    let mut release = Request::new(p::Empty {});
    release
        .metadata_mut()
        .insert(HEADER, old_wire.parse().expect("令牌"));
    let error = service.release(release).await.expect_err("过期不可释放");
    assert_eq!(error.code(), Code::PermissionDenied);
    assert_eq!(
        error.metadata().get("x-openape-reason").expect("原因"),
        "lease_expired"
    );
    assert!(
        app.interaction
            .admit(Some(old_wire.as_str()), "old")
            .await
            .is_err()
    );
    assert!(app.interaction.admit(None, "after-expiry").await.is_ok());
    assert!(
        app.interaction
            .write_session(Some(old_wire.as_str()), &actor)
            .await
            .is_err()
    );
    assert!(
        app.interaction
            .write_session(None, &actor)
            .await
            .expect("过期后空闲")
            .is_none()
    );
    let holder = service
        .get_holder(Request::new(p::Empty {}))
        .await
        .expect("查询")
        .into_inner();
    assert!(holder.actor.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_acquires_grant_one_holder() {
    let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
    let service = OpenApeService::new(state.clone());
    let barrier = Arc::new(Barrier::new(8));
    let mut tasks = Vec::new();
    for index in 0..8 {
        let service = service.clone();
        let barrier = barrier.clone();
        tasks.push(tokio::spawn(async move {
            let request = Request::new(p::ActorRequest {
                kind: "cli".into(),
                name: format!("client-{index}"),
            });
            barrier.wait().await;
            service.acquire(request).await
        }));
    }
    let mut winners = Vec::new();
    let mut denied = Vec::new();
    for task in tasks {
        match task.await.expect("任务") {
            Ok(response) => winners.push(response.into_inner()),
            Err(status) => denied.push(status),
        }
    }
    assert_eq!(winners.len(), 1, "并发申请只能有一个持有者");
    assert_eq!(denied.len(), 7);
    for status in denied {
        assert_eq!(status.code(), Code::AlreadyExists);
        assert_eq!(
            status.metadata().get("x-openape-reason").expect("原因"),
            "lease_held"
        );
    }
    let holder = state.interaction.book.lock().await.status(Instant::now());
    let LeaseState::Held(view) = holder else {
        panic!("应有持有者");
    };
    assert_eq!(
        view.audit_label().as_str(),
        winners[0].holder.as_ref().expect("持有者").actor.as_str()
    );
    state.interaction.cancel_expiry();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn takeover_drains_in_flight_operation_and_blocks_new_requests() {
    let dir = temp_dir("takeover");
    let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    state.interaction.bind(&dir);
    let state = Arc::new(state);
    let service = OpenApeService::new(state.clone());
    let permit = state
        .interaction
        .admit(None, "in-flight-batch")
        .await
        .expect("在途操作");

    let takeover = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .take_over(Request::new(p::ActorRequest {
                    kind: "human".into(),
                    name: "operator".into(),
                }))
                .await
        })
    };
    // 固定让出次数无法保证后台任务已获调度并写完待核查文件。
    tokio::time::timeout(Duration::from_secs(5), async {
        while !state.interaction.blocked.load(Ordering::Acquire) {
            assert!(!takeover.is_finished(), "接管在进入待核查前结束");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("接管应进入待核查");
    assert!(!takeover.is_finished(), "有在途操作时不得完成接管");
    let blocked = state
        .interaction
        .admit(None, "new-operation")
        .await
        .err()
        .expect("接管中拒绝新操作");
    assert_eq!(blocked.code(), Code::FailedPrecondition);
    let heartbeat = service
        .heartbeat(Request::new(p::Empty {}))
        .await
        .expect_err("接管中拒绝心跳");
    assert_eq!(heartbeat.code(), Code::FailedPrecondition);

    drop(permit);
    let response = tokio::time::timeout(Duration::from_secs(5), takeover)
        .await
        .expect("接管不应死锁")
        .expect("任务")
        .expect("接管成功")
        .into_inner();
    assert!(!state.interaction.blocked.load(Ordering::Acquire));
    assert!(!dir.join("takeover.pending").exists());
    let record = std::fs::read_to_string(dir.join("takeover.jsonl")).expect("接管审计");
    assert!(record.contains("in-flight-batch"));
    let holder = response.holder.expect("持有者");
    assert!(holder.actor.starts_with("human:operator@"));
    let denied = state
        .interaction
        .admit(None, "anonymous")
        .await
        .err()
        .expect("新持有者独占");
    assert_eq!(denied.code(), Code::PermissionDenied);
    assert!(
        state
            .interaction
            .admit(Some(response.token.as_str()), "with-token")
            .await
            .is_ok()
    );
    state.interaction.cancel_expiry();
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_and_release_race_leaves_no_holder_or_deadlock() {
    let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
    let service = OpenApeService::new(state.clone());
    let grant = service
        .acquire(Request::new(p::ActorRequest {
            kind: "cli".into(),
            name: "racer".into(),
        }))
        .await
        .expect("申请")
        .into_inner();
    let token = grant.token;
    let barrier = Arc::new(Barrier::new(2));
    let heartbeat = {
        let service = service.clone();
        let barrier = barrier.clone();
        let token = token.clone();
        tokio::spawn(async move {
            let mut request = Request::new(p::Empty {});
            request
                .metadata_mut()
                .insert(HEADER, token.parse().expect("令牌"));
            barrier.wait().await;
            service.heartbeat(request).await
        })
    };
    let release = {
        let service = service.clone();
        let barrier = barrier.clone();
        let token = token.clone();
        tokio::spawn(async move {
            let mut request = Request::new(p::Empty {});
            request
                .metadata_mut()
                .insert(HEADER, token.parse().expect("令牌"));
            barrier.wait().await;
            service.release(request).await
        })
    };
    let heartbeat = heartbeat.await.expect("任务");
    release.await.expect("任务").expect("释放应成功");
    if let Err(status) = heartbeat {
        assert_eq!(status.code(), Code::PermissionDenied);
        assert_eq!(
            status.metadata().get("x-openape-reason").expect("原因"),
            "lease_released"
        );
    }
    let holder = service
        .get_holder(Request::new(p::Empty {}))
        .await
        .expect("查询持有者")
        .into_inner();
    assert!(holder.actor.is_empty(), "释放后不得复活");
    assert!(matches!(
        state.interaction.book.lock().await.status(Instant::now()),
        LeaseState::Free
    ));
    let mut stale = Request::new(p::Empty {});
    stale
        .metadata_mut()
        .insert(HEADER, token.parse().expect("令牌"));
    let error = service.heartbeat(stale).await.expect_err("旧令牌不可续期");
    assert_eq!(
        error.metadata().get("x-openape-reason").expect("原因"),
        "lease_released"
    );
    state.interaction.cancel_expiry();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_same_id_requests_share_one_device_call_and_reject_changed_body() {
    let dir = temp_dir("same-id-replay-audit");
    let mut initial = InteractionState::default();
    initial.bind(&dir);
    let state = Arc::new(initial);
    let actor = Actor::cli("caller").expect("署名");
    let token = interaction_token(state.as_ref(), actor).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let second_ready = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let first = {
        let state = state.clone();
        let token = token.clone();
        let calls = calls.clone();
        let started = started.clone();
        let release = release.clone();
        tokio::spawn(async move {
            let request = numbered(small_request(), &token, 9);
            state
                .once("read_memory", request, move |_| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    release.notified().await;
                    Ok(Response::new(p::ReadResponse {
                        channel: "ch".into(),
                        address: "0x1000".into(),
                        len: 2,
                        data_hex: "aabb".into(),
                    }))
                })
                .await
        })
    };
    started.notified().await;
    let second = {
        let state = state.clone();
        let token = token.clone();
        let calls = calls.clone();
        let second_ready = second_ready.clone();
        tokio::spawn(async move {
            let request = numbered(small_request(), &token, 9);
            let calls_inner = calls;
            second_ready.notify_one();
            state
                .once("read_memory", request, move |_| async move {
                    calls_inner.fetch_add(1, Ordering::SeqCst);
                    Ok(Response::new(p::ReadResponse {
                        data_hex: "ffff".into(),
                        ..Default::default()
                    }))
                })
                .await
        })
    };
    second_ready.notified().await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let logged = std::fs::read_to_string(dir.join("interaction.jsonl"))
            .ok()
            .is_some_and(|text| {
                text.lines().any(|line| {
                    serde_json::from_str::<serde_json::Value>(line).is_ok_and(|row| {
                        row["action"] == "replay_hit"
                            && row["request_id"].as_u64() == Some(9)
                            && row["in_flight"].as_bool() == Some(true)
                    })
                })
            });
        if logged {
            break;
        }
        assert!(Instant::now() < deadline, "等待在途重放审计超时");
        tokio::task::yield_now().await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "同号同参在途不得重复调用");
    assert!(!second.is_finished(), "跟随者应等待首个请求完成");
    release.notify_one();
    let first = first
        .await
        .expect("任务")
        .expect("首个请求成功")
        .into_inner();
    let second = second
        .await
        .expect("任务")
        .expect("跟随者成功")
        .into_inner();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(first.data_hex, "aabb");
    assert_eq!(second.data_hex, "aabb");

    let changed = numbered(
        p::ReadRequest {
            address: "0x1000".into(),
            len: 4,
        },
        &token,
        9,
    );
    let calls_changed = calls.clone();
    let error = state
        .once("read_memory", changed, move |_| async move {
            calls_changed.fetch_add(1, Ordering::SeqCst);
            Ok(Response::new(p::ReadResponse::default()))
        })
        .await
        .expect_err("同号异参");
    assert_eq!(error.code(), Code::AlreadyExists);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let replay_calls = calls.clone();
    let replay = state
        .once(
            "read_memory",
            numbered(small_request(), &token, 9),
            move |_| async move {
                replay_calls.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(p::ReadResponse {
                    data_hex: "ffff".into(),
                    ..Default::default()
                }))
            },
        )
        .await
        .expect("已完成回执应命中")
        .into_inner();
    assert_eq!(replay.data_hex, "aabb");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let expected_actor = state
        .book
        .lock()
        .await
        .authorize(&token, Instant::now())
        .expect("当前交互会话")
        .audit_label();
    let audit = std::fs::read_to_string(dir.join("interaction.jsonl")).expect("交互审计");
    let rows = audit
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("审计行"))
        .collect::<Vec<_>>();
    let replay_rows = rows
        .iter()
        .filter(|row| row["action"] == "replay_hit")
        .collect::<Vec<_>>();
    assert_eq!(replay_rows.len(), 2, "在途合并与已完成命中均应审计");
    for row in replay_rows {
        assert_eq!(row["actor"].as_str(), Some(expected_actor.as_str()));
        assert_eq!(row["method"].as_str(), Some("read_memory"));
        assert_eq!(row["request_id"].as_u64(), Some(9));
    }
    assert!(
        rows.iter().any(|row| {
            row["action"] == "replay_hit" && row["in_flight"].as_bool() == Some(true)
        })
    );
    assert!(
        rows.iter().any(|row| {
            row["action"] == "replay_hit" && row["in_flight"].as_bool() == Some(false)
        })
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["action"] == "accepted"
                && row["method"] == "read_memory"
                && row["request_id"].as_u64() == Some(9))
            .count(),
        1,
        "重放不得重复记录首次接纳"
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["action"] == "rpc_ok"
                && row["method"] == "read_memory"
                && row["request_id"].as_u64() == Some(9))
            .count(),
        1,
        "重放不得重复记录首次完成"
    );
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_flight_capacity_rejects_the_257th_request_without_calling_device() {
    let state = Arc::new(InteractionState::default());
    let actor = Actor::cli("capacity").expect("署名");
    let token = interaction_token(state.as_ref(), actor).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    let mut tasks = Vec::new();
    for id in 1..=256u64 {
        let state = state.clone();
        let token = token.clone();
        let calls = calls.clone();
        let on_entry = entered.clone();
        let release = release.clone();
        tasks.push(tokio::spawn(async move {
            let request = numbered(p::Empty {}, &token, id);
            state
                .once("write_memory", request, move |_| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    on_entry.notify_one();
                    let _permit = release.acquire().await.expect("等待放行");
                    Ok(Response::new(p::Empty {}))
                })
                .await
        }));
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap_or_else(|_| panic!("请求 {id} 未按序入场"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 256);
    let rejected_calls = Arc::new(AtomicUsize::new(0));
    let calls_rejected = rejected_calls.clone();
    let error = state
        .once(
            "write_memory",
            numbered(p::Empty {}, &token, 257),
            move |_| async move {
                calls_rejected.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(p::Empty {}))
            },
        )
        .await
        .expect_err("在途满表拒绝新请求");
    assert_eq!(error.code(), Code::ResourceExhausted);
    assert_eq!(rejected_calls.load(Ordering::SeqCst), 0);
    release.add_permits(256);
    for task in tasks {
        task.await.expect("任务").expect("在途请求成功");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 256);
}

#[tokio::test]
async fn evicted_receipt_retry_never_calls_device_again() {
    let state = InteractionState::default();
    let actor = Actor::cli("batch").expect("署名");
    let token = interaction_token(&state, actor).await;
    let calls = Arc::new(AtomicUsize::new(0));

    for id in 1..=256u64 {
        let request = numbered(small_request(), &token, id);
        let calls_inner = calls.clone();
        let reply = state
            .once("read_memory", request, move |_| async move {
                calls_inner.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(small_response()))
            })
            .await
            .expect("首轮请求成功")
            .into_inner();
        assert_eq!(reply.data_hex, "00");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 256);

    let calls_inner = calls.clone();
    state
        .once(
            "read_memory",
            numbered(small_request(), &token, 257),
            move |_| async move {
                calls_inner.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(small_response()))
            },
        )
        .await
        .expect("满表后淘汰旧项");
    assert_eq!(calls.load(Ordering::SeqCst), 257);

    let calls_retry = calls.clone();
    let error = state
        .once(
            "read_memory",
            numbered(small_request(), &token, 1),
            move |_| async move {
                calls_retry.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(small_response()))
            },
        )
        .await
        .expect_err("淘汰后不可重放");
    assert_eq!(error.code(), Code::OutOfRange);
    assert_eq!(calls.load(Ordering::SeqCst), 257);

    let calls_cache = calls.clone();
    let replay = state
        .once(
            "read_memory",
            numbered(small_request(), &token, 2),
            move |_| async move {
                calls_cache.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(p::ReadResponse {
                    data_hex: "ff".into(),
                    ..Default::default()
                }))
            },
        )
        .await
        .expect("命中缓存")
        .into_inner();
    assert_eq!(replay.data_hex, "00");
    assert_eq!(calls.load(Ordering::SeqCst), 257);
}

#[tokio::test]
async fn interaction_sessions_do_not_reuse_receipts_or_high_watermarks() {
    let state = InteractionState::default();
    let actor = Actor::cli("same").expect("署名");
    let token = interaction_token(&state, actor.clone()).await;
    let calls = Arc::new(AtomicUsize::new(0));

    let calls_first = calls.clone();
    let first = state
        .once(
            "read_memory",
            numbered(small_request(), &token, 1),
            move |_| async move {
                calls_first.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(p::ReadResponse {
                    data_hex: "aa".into(),
                    ..Default::default()
                }))
            },
        )
        .await
        .expect("第一会话首次请求")
        .into_inner();
    assert_eq!(first.data_hex, "aa");

    let calls_replay = calls.clone();
    let replay = state
        .once(
            "read_memory",
            numbered(small_request(), &token, 1),
            move |_| async move {
                calls_replay.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(p::ReadResponse {
                    data_hex: "ff".into(),
                    ..Default::default()
                }))
            },
        )
        .await
        .expect("同一会话重放")
        .into_inner();
    assert_eq!(replay.data_hex, "aa", "同一会话不得重发");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let next_token = {
        let mut book = state.book.lock().await;
        book.release(&token, Instant::now()).expect("释放第一会话");
        let grant = book
            .acquire(actor.clone(), Instant::now())
            .expect("第二会话");
        grant.token().clone()
    };
    let calls_second = calls.clone();
    let second = state
        .once(
            "read_memory",
            numbered(small_request(), &next_token, 1),
            move |_| async move {
                calls_second.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(p::ReadResponse {
                    data_hex: "bb".into(),
                    ..Default::default()
                }))
            },
        )
        .await
        .expect("新会话同号同参应重新准入")
        .into_inner();
    assert_eq!(second.data_hex, "bb", "新会话不得继承旧回执");
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let third_token = {
        let mut book = state.book.lock().await;
        book.release(&next_token, Instant::now())
            .expect("释放第二会话");
        let grant = book.acquire(actor, Instant::now()).expect("第三会话");
        grant.token().clone()
    };
    let calls_third = calls.clone();
    let third = state
        .once(
            "read_memory",
            numbered(
                p::ReadRequest {
                    address: "0x1000".into(),
                    len: 4,
                },
                &third_token,
                1,
            ),
            move |_| async move {
                calls_third.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(p::ReadResponse {
                    data_hex: "cc".into(),
                    ..Default::default()
                }))
            },
        )
        .await
        .expect("新会话同号异参应重新准入")
        .into_inner();
    assert_eq!(third.data_hex, "cc", "新会话不得继承旧高水位或摘要");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    state
        .book
        .lock()
        .await
        .release(&third_token, Instant::now())
        .expect("释放第三会话");
}

#[tokio::test]
async fn byte_budget_eviction_retry_does_not_call_device() {
    let state = InteractionState::default();
    let actor = Actor::cli("big").expect("署名");
    let token = interaction_token(&state, actor).await;
    let calls = Arc::new(AtomicUsize::new(0));

    for id in 1..=2u64 {
        let calls_inner = calls.clone();
        let reply = state
            .once(
                "read_memory",
                numbered(small_request(), &token, id),
                move |_| async move {
                    calls_inner.fetch_add(1, Ordering::SeqCst);
                    Ok(Response::new(large_response()))
                },
            )
            .await
            .expect("大回执请求成功")
            .into_inner();
        assert_eq!(reply.data_hex.len(), 600_000);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let calls_retry = calls.clone();
    let error = state
        .once(
            "read_memory",
            numbered(small_request(), &token, 1),
            move |_| async move {
                calls_retry.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(large_response()))
            },
        )
        .await
        .expect_err("字节超限淘汰后禁止重放");
    assert_eq!(error.code(), Code::OutOfRange);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let calls_cache = calls.clone();
    let replay = state
        .once(
            "read_memory",
            numbered(small_request(), &token, 2),
            move |_| async move {
                calls_cache.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(p::ReadResponse::default()))
            },
        )
        .await
        .expect("命中缓存")
        .into_inner();
    assert_eq!(replay.data_hex.len(), 600_000);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn oversized_receipt_is_reported_to_retry_without_replaying_device() {
    let state = InteractionState::default();
    let actor = Actor::cli("oversized").expect("署名");
    let token = interaction_token(&state, actor).await;
    let calls = Arc::new(AtomicUsize::new(0));

    let calls_first = calls.clone();
    let first = state
        .once(
            "read_memory",
            numbered(small_request(), &token, 1),
            move |_| async move {
                calls_first.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(p::ReadResponse {
                    data_hex: "a".repeat(1024 * 1024 + 1),
                    ..Default::default()
                }))
            },
        )
        .await
        .expect("首个调用仍返回业务结果")
        .into_inner();
    assert_eq!(first.data_hex.len(), 1024 * 1024 + 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let calls_retry = calls.clone();
    let error = state
        .once(
            "read_memory",
            numbered(small_request(), &token, 1),
            move |_| async move {
                calls_retry.fetch_add(1, Ordering::SeqCst);
                Ok(Response::new(p::ReadResponse::default()))
            },
        )
        .await
        .expect_err("超限回执不得重放");
    assert_eq!(error.code(), Code::OutOfRange);
    assert!(error.message().contains("回执过大"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

fn empty_with_token(token: &str) -> Request<p::Empty> {
    let mut request = Request::new(p::Empty {});
    request
        .metadata_mut()
        .insert(HEADER, token.parse().expect("交互令牌"));
    request
}

async fn wait_for_takeover_pending(
    state: &InteractionState,
    dir: &std::path::Path,
    operation: &str,
) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if state.blocked.load(Ordering::Acquire)
            && let Ok(record) = std::fs::read_to_string(dir.join("takeover.pending"))
            // JSON 主体可先于行尾落盘，须等完整记录再比较原文。
            && record.ends_with('\n')
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(&record)
            && value["operations"].as_object().is_some_and(|operations| {
                operations
                    .values()
                    .any(|entry| entry.as_str() == Some(operation))
            })
        {
            return record;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "接管未登记包含在途操作的待核查记录"
        );
        tokio::task::yield_now().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_takeover_stays_blocked_after_late_in_flight_completion() {
    let dir = temp_dir("cancelled-pending");
    let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    state.interaction.bind(&dir);
    let state = Arc::new(state);
    let service = OpenApeService::new(state.clone());
    let grant = service
        .acquire(Request::new(p::ActorRequest {
            kind: "cli".into(),
            name: "old".into(),
        }))
        .await
        .expect("申请旧交互权")
        .into_inner();
    let old_token = grant.token;
    let old_holder = grant.holder.expect("旧持有者").actor;
    let permit = state
        .interaction
        .admit(Some(old_token.as_str()), "old-slow-operation")
        .await
        .expect("旧在途操作");
    let takeover = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .take_over(Request::new(p::ActorRequest {
                    kind: "human".into(),
                    name: "operator".into(),
                }))
                .await
        })
    };
    let pending_before =
        wait_for_takeover_pending(&state.interaction, &dir, "old-slow-operation").await;
    let pending_json: serde_json::Value =
        serde_json::from_str(&pending_before).expect("待核查记录可解析");
    assert_eq!(pending_json["human"].as_str(), Some("operator"));
    assert_eq!(pending_json["previous"].as_str(), Some(old_holder.as_str()));

    takeover.abort();
    let cancelled = tokio::time::timeout(Duration::from_secs(5), takeover)
        .await
        .expect("取消接管不应挂起")
        .expect_err("接管任务应被取消");
    assert!(cancelled.is_cancelled());

    drop(permit);
    assert!(
        state.interaction.blocked.load(Ordering::Acquire),
        "在途操作迟到完成不得解除待核查封锁"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("takeover.pending")).expect("保留待核查记录"),
        pending_before
    );
    assert!(!dir.join("takeover.jsonl").exists(), "未完成的接管不得归档");
    assert!(matches!(
        state.interaction.book.lock().await.status(Instant::now()),
        LeaseState::Held(view) if view.audit_label().as_str() == old_holder.as_str()
    ));

    let error = state
        .interaction
        .admit(None, "late-operation")
        .await
        .err()
        .expect("取消后的迟到请求不得绕过封锁");
    assert_eq!(error.code(), Code::FailedPrecondition);
    let error = service
        .heartbeat(empty_with_token(&old_token))
        .await
        .expect_err("旧心跳不得解除封锁或续期");
    assert_eq!(error.code(), Code::FailedPrecondition);
    let error = service
        .release(empty_with_token(&old_token))
        .await
        .expect_err("封锁期间不得释放旧持有者");
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert!(matches!(
        state.interaction.book.lock().await.status(Instant::now()),
        LeaseState::Held(view) if view.audit_label().as_str() == old_holder.as_str()
    ));
    state.interaction.cancel_expiry();
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_heartbeat_and_takeover_paths_cannot_bypass_pending_block() {
    let dir = temp_dir("blocked-stale");
    let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    state.interaction.bind(&dir);
    let state = Arc::new(state);
    let service = OpenApeService::new(state.clone());
    let grant = service
        .acquire(Request::new(p::ActorRequest {
            kind: "cli".into(),
            name: "old".into(),
        }))
        .await
        .expect("申请旧交互权")
        .into_inner();
    let old_token = grant.token;
    let old_holder = grant.holder.expect("旧持有者").actor;
    let permit = state
        .interaction
        .admit(Some(old_token.as_str()), "blocking-operation")
        .await
        .expect("在途操作");
    let takeover = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .take_over(Request::new(p::ActorRequest {
                    kind: "human".into(),
                    name: "operator".into(),
                }))
                .await
        })
    };
    let pending_before =
        wait_for_takeover_pending(&state.interaction, &dir, "blocking-operation").await;
    let expected_session = match state.interaction.book.lock().await.status(Instant::now()) {
        LeaseState::Held(view) => view.owner().session_id().to_wire(),
        LeaseState::Free => panic!("旧持有者应仍在"),
    };
    let expires_before = match state.interaction.book.lock().await.status(Instant::now()) {
        LeaseState::Held(view) => view.expires_at(),
        LeaseState::Free => panic!("旧持有者应仍在"),
    };

    let error = service
        .heartbeat(empty_with_token(&old_token))
        .await
        .expect_err("旧心跳不得续期");
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert!(error.message().contains("人工接管待核查"));
    let expires_after = match state.interaction.book.lock().await.status(Instant::now()) {
        LeaseState::Held(view) => view.expires_at(),
        LeaseState::Free => panic!("旧持有者应仍在"),
    };
    assert_eq!(expires_after, expires_before, "被拒绝的心跳不得续期");

    let mut stale = Request::new(p::ActorRequest {
        kind: "human".into(),
        name: "second".into(),
    });
    stale.metadata_mut().insert(
        "x-openape-expected-session",
        expected_session.parse().expect("会话"),
    );
    let error = service
        .take_over(stale)
        .await
        .expect_err("旧 TakeOver 不得覆盖待核查封锁");
    assert_eq!(error.code(), Code::FailedPrecondition);

    let error = state
        .interaction
        .admit(Some(old_token.as_str()), "/openape.v1.WriteLease/TakeOver")
        .await
        .err()
        .expect("旧入口守卫不得绕过封锁");
    assert_eq!(error.code(), Code::FailedPrecondition);
    let error = state
        .interaction
        .write_session(Some(old_token.as_str()), &human("operator"))
        .await
        .expect_err("旧写权接管校验不得绕过封锁");
    assert_eq!(error.code(), Code::FailedPrecondition);

    assert_eq!(
        std::fs::read_to_string(dir.join("takeover.pending")).expect("待核查记录仍在"),
        pending_before
    );
    assert!(!dir.join("takeover.jsonl").exists());
    assert!(matches!(
        state.interaction.book.lock().await.status(Instant::now()),
        LeaseState::Held(view) if view.audit_label().as_str() == old_holder.as_str()
    ));

    drop(permit);
    let response = tokio::time::timeout(Duration::from_secs(5), takeover)
        .await
        .expect("接管不应死锁")
        .expect("任务")
        .expect("接管成功")
        .into_inner();
    assert!(
        response
            .holder
            .expect("新持有者")
            .actor
            .starts_with("human:operator@")
    );
    assert!(!dir.join("takeover.pending").exists());
    assert!(dir.join("takeover.jsonl").exists());
    state.interaction.cancel_expiry();
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_preserves_pending_takeover_record_and_remains_blocked() {
    let dir = temp_dir("restart-pending");
    let mut first = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    first.interaction.bind(&dir);
    let first = Arc::new(first);
    let first_service = OpenApeService::new(first.clone());
    let grant = first_service
        .acquire(Request::new(p::ActorRequest {
            kind: "cli".into(),
            name: "before-restart".into(),
        }))
        .await
        .expect("申请旧交互权")
        .into_inner();
    let old_token = grant.token;
    let permit = first
        .interaction
        .admit(Some(old_token.as_str()), "pre-restart-operation")
        .await
        .expect("在途操作");
    let takeover = {
        let service = first_service.clone();
        tokio::spawn(async move {
            service
                .take_over(Request::new(p::ActorRequest {
                    kind: "human".into(),
                    name: "operator".into(),
                }))
                .await
        })
    };
    let pending =
        wait_for_takeover_pending(&first.interaction, &dir, "pre-restart-operation").await;
    takeover.abort();
    tokio::time::timeout(Duration::from_secs(5), takeover)
        .await
        .expect("取消接管不应挂起")
        .expect_err("接管任务应被取消");
    drop(permit);
    first.interaction.cancel_expiry();
    drop(first_service);
    drop(first);

    let mut restarted = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    restarted.interaction.bind(&dir);
    let restarted = Arc::new(restarted);
    let service = OpenApeService::new(restarted.clone());
    assert!(restarted.interaction.blocked.load(Ordering::Acquire));
    assert_eq!(
        std::fs::read_to_string(dir.join("takeover.pending")).expect("重启后记录仍在"),
        pending
    );
    let error = restarted
        .interaction
        .admit(None, "after-restart")
        .await
        .err()
        .expect("重启不得自动解除待核查封锁");
    assert_eq!(error.code(), Code::FailedPrecondition);
    let error = service
        .acquire(Request::new(p::ActorRequest {
            kind: "cli".into(),
            name: "after-restart".into(),
        }))
        .await
        .expect_err("重启后不得申请新会话");
    assert_eq!(error.code(), Code::FailedPrecondition);
    let error = service
        .heartbeat(empty_with_token(&old_token))
        .await
        .expect_err("重启后旧心跳不得绕过待核查");
    assert_eq!(error.code(), Code::FailedPrecondition);
    let error = service
        .take_over(Request::new(p::ActorRequest {
            kind: "human".into(),
            name: "operator".into(),
        }))
        .await
        .expect_err("重启后不得自动完成接管");
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert_eq!(
        std::fs::read_to_string(dir.join("takeover.pending")).expect("记录保持原样"),
        pending
    );
    assert!(!dir.join("takeover.jsonl").exists());
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_runs_while_slow_operation_is_in_flight() {
    let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
    let service = OpenApeService::new(state.clone());
    let grant = service
        .acquire(Request::new(p::ActorRequest {
            kind: "cli".into(),
            name: "slow-operator".into(),
        }))
        .await
        .expect("申请交互权")
        .into_inner();
    let token = grant.token;
    let holder = grant.holder.expect("持有者").actor;
    let slow = state
        .interaction
        .admit(Some(token.as_str()), "slow-device-operation")
        .await
        .expect("慢操作保持在途");
    assert!(
        state
            .interaction
            .active
            .lock()
            .expect("在途表")
            .values()
            .any(|operation| operation.method == "slow-device-operation"),
        "慢操作仍在途"
    );

    let heartbeat = tokio::time::timeout(
        Duration::from_secs(2),
        service.heartbeat(empty_with_token(&token)),
    )
    .await
    .expect("心跳不得等待慢操作完成")
    .expect("慢操作期间心跳可执行")
    .into_inner();
    assert_eq!(heartbeat.actor, holder);
    assert!(heartbeat.remaining_ms > 0);

    let current = tokio::time::timeout(
        Duration::from_secs(2),
        service.get_holder(Request::new(p::Empty {})),
    )
    .await
    .expect("状态查询不得等待慢操作完成")
    .expect("慢操作期间可查询持有者")
    .into_inner();
    assert_eq!(current.actor, holder);
    assert!(
        state
            .interaction
            .active
            .lock()
            .expect("在途表")
            .values()
            .any(|operation| operation.method == "slow-device-operation"),
        "心跳不得提前注销慢操作"
    );
    drop(slow);
    assert!(
        state
            .interaction
            .active
            .lock()
            .expect("在途表")
            .values()
            .all(|operation| operation.method != "slow-device-operation")
    );
    state.interaction.cancel_expiry();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn takeover_stays_isolated_when_interaction_audit_fails() {
    let dir = temp_dir("audit-failure");
    let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    state.interaction.bind(&dir);
    let state = Arc::new(state);
    let service = OpenApeService::new(state.clone());
    let grant = service
        .acquire(Request::new(p::ActorRequest {
            kind: "cli".into(),
            name: "before-audit-failure".into(),
        }))
        .await
        .expect("申请旧交互权")
        .into_inner();
    let old_token = grant.token;
    let old_holder = grant.holder.expect("旧持有者").actor;
    let audit_path = dir.join("interaction.jsonl");
    std::fs::remove_file(&audit_path).expect("移除交互审计");
    std::fs::create_dir(&audit_path).expect("让交互审计不可写");

    let error = service
        .take_over(Request::new(p::ActorRequest {
            kind: "human".into(),
            name: "operator".into(),
        }))
        .await
        .expect_err("交互审计失败必须拒绝接管");
    assert_eq!(error.code(), Code::Internal);
    assert!(error.message().contains("交互审计"));
    assert!(
        state.interaction.blocked.load(Ordering::Acquire),
        "审计失败后必须保持隔离"
    );
    let pending =
        std::fs::read_to_string(dir.join("takeover.pending")).expect("审计失败不得移除 pending");
    let pending_json: serde_json::Value = serde_json::from_str(&pending).expect("待核查记录可解析");
    assert_eq!(pending_json["human"].as_str(), Some("operator"));
    assert_eq!(pending_json["previous"].as_str(), Some(old_holder.as_str()));
    let error = state
        .interaction
        .admit(None, "after-audit-failure")
        .await
        .err()
        .expect("隔离期拒绝新操作");
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert!(error.message().contains("人工接管待核查"));
    let error = service
        .heartbeat(empty_with_token(&old_token))
        .await
        .expect_err("隔离期拒绝旧心跳");
    assert_eq!(error.code(), Code::FailedPrecondition);
    let error = service
        .take_over(Request::new(p::ActorRequest {
            kind: "human".into(),
            name: "retry".into(),
        }))
        .await
        .expect_err("pending 未核查前拒绝再次接管");
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert_eq!(
        std::fs::read_to_string(dir.join("takeover.pending")).expect("pending 仍保留"),
        pending
    );
    state.interaction.cancel_expiry();
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test]
async fn takeover_blocks_queued_write_authorization_and_grant() {
    let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
    let service = OpenApeService::new(state.clone());
    let actor = human("queued");
    let mut writes = state.leases.lock().await;
    let grant = writes.acquire(actor.clone(), Instant::now()).expect("写权");
    let book = state.interaction.book.lock().await;
    let authorize = service.authorize(grant.token().clone());
    let session = state.interaction.write_session(None, &actor);
    tokio::pin!(authorize, session);
    // 两个请求均在阻断前进入，并且已分别等待写权锁与交互锁。
    tokio::select! {
        biased;
        _ = &mut authorize => panic!("写权未排队"),
        _ = &mut session => panic!("交互权未排队"),
        () = std::future::ready(()) => {}
    }
    state.interaction.blocked.store(true, Ordering::Release);
    drop(book);
    drop(writes);
    assert_eq!(
        authorize.await.expect_err("禁止写入").code(),
        Code::FailedPrecondition
    );
    assert_eq!(
        session.await.expect_err("禁止新写权").code(),
        Code::FailedPrecondition
    );
}

#[tokio::test]
async fn cancelled_takeover_still_prevents_a_queued_batch_from_dispatching() {
    let dir = temp_dir("cancel-before-dispatch");
    let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    state.interaction.bind(&dir);
    let state = Arc::new(state);
    let service = OpenApeService::new(state.clone());
    let gate = &state.interaction;
    let permit = gate.admit(None, BATCH_PATH).await.expect("批写已排队");
    {
        let takeover = service.take_over(Request::new(p::ActorRequest {
            kind: "human".into(),
            name: "operator".into(),
        }));
        tokio::select! {
            biased;
            _ = takeover => panic!("仍有在途批写"),
            () = std::future::ready(()) => {}
        }
    }
    let pending = dir.join("takeover.pending");
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&pending).expect("接管登记")).expect("登记可读");
    let op = &record["operations"][permit.id.to_string()];
    assert_eq!(op["outcome"], "not_dispatched");
    assert!(op["transaction"].is_null());
    assert_eq!(
        permit
            .begin_batch(gate, Some("late"))
            .expect_err("取消后禁止迟到下发")
            .code(),
        Code::FailedPrecondition
    );
    drop(permit);
    assert!(gate.admit(None, BATCH_PATH).await.is_err());
    assert!(pending.exists());
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test]
async fn reacquire_before_expiry_task_runs_still_audits_old_holder_once() {
    let dir = temp_dir("expiry-reacquire");
    let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    state.interaction.bind(&dir);
    let state = Arc::new(state);
    let old = state
        .interaction
        .book
        .lock()
        .await
        .acquire(human("previous"), Instant::now() - DEFAULT_LEASE_TTL)
        .expect("已到期租约");
    InteractionState::watch_expiry(&state, old.view());
    let service = OpenApeService::new(state.clone());
    let new = service
        .acquire(Request::new(p::ActorRequest {
            kind: "cli".into(),
            name: "next".into(),
        }))
        .await
        .expect("重新申请")
        .into_inner();
    tokio::task::yield_now().await;
    service
        .release(empty_with_token(&new.token))
        .await
        .expect("释放");
    let text = std::fs::read_to_string(dir.join("interaction.jsonl")).expect("审计");
    let rows = text
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("审计行"))
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["actor"], old.view().audit_label());
    assert_eq!(rows[0]["action"], "expired");
    assert_eq!(rows[1]["action"], "acquire");
    assert_eq!(rows[2]["action"], "release");
    assert!(!text.contains(&old.token().to_wire()) && !text.contains(&new.token));
    std::fs::remove_dir_all(dir).expect("清理");
}
