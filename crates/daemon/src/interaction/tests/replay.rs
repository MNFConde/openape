use super::*;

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

    let mut first = {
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
    // 审计写入失败时，首个请求会在设备调用前退出，不能只等设备通知。
    tokio::select! {
        _ = started.notified() => {}
        result = &mut first => panic!("设备调用前请求已结束：{result:?}"),
    }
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
