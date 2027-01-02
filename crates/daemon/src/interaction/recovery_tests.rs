use super::*;

// 独立于 active 的验收表。新 RPC 须明确选择是否排队，不能继承同名方法的策略。
const GUARDED: &[&str] = &[
    "Session/ListChannels",
    "Session/ProbeChannel",
    "Session/ReadMemory",
    "Write/WriteMemory",
    "Write/GetCalPage",
    "Write/SetCalPage",
    "Write/DiffPages",
    "Write/Unlock",
    "ScriptRuntime/Change",
    "Recording/OpenRecording",
    "ProjectLoader/LoadProject",
    "Configuration/SetConfig",
    "Control/ConnectEcu",
    "Control/Disconnect",
    "Control/SetCapture",
    "DaqEvents/Query",
    "DaqEvents/Switch",
    "WriteLease/Acquire",
    "WriteLease/TakeOver",
    "WriteLease/Release",
    "Calibration/WriteBatch",
    "CheckedCalibration/WriteBatch",
    "CalibrationView/ReadValues",
    "CalibrationView/Prepare",
    "AdapterConfig/Apply",
    "AdapterConfig/Rollback",
    "AdapterConfig/Probe",
];

const PASSIVE: &[&str] = &[
    "Session/Health",
    "Session/GetSession",
    "Write/ListAudit",
    "TaskHistory/List",
    "Recording/StreamSamples",
    "Project/ListVariables",
    "Project/ListFaults",
    "Metrics/GetMetrics",
    "Catalog/ListMeasurements",
    "Catalog/ListCharacteristics",
    "Configuration/GetConfig",
    "WriteLease/GetHolder",
    "Observation/StreamMixed",
    "Adapter/QueryCapabilities",
    "ScriptRuntime/Inspect",
    "Adapter/SubscribeVersioned",
    "Telemetry/StreamValues",
    "AdapterConfig/Check",
    "AdapterConfig/Effective",
    "AdapterConfig/Export",
    "AdapterConfig/Transactions",
    "Interaction/Acquire",
    "Interaction/Heartbeat",
    "Interaction/Release",
    "Interaction/GetHolder",
    "Interaction/TakeOver",
];

#[test]
fn every_rpc_has_an_explicit_policy() {
    let mut remaining = GUARDED
        .iter()
        .chain(PASSIVE)
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(remaining.len(), GUARDED.len() + PASSIVE.len());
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
            let method = format!("{service}/{name}");
            assert!(
                remaining.remove(method.as_str()),
                "新方法或重复方法 {method}"
            );
            let path = format!("/openape.v1.{method}");
            assert_eq!(
                active(&path),
                Some(GUARDED.contains(&method.as_str())),
                "{path}"
            );
        }
    }
    assert!(remaining.is_empty(), "缺少已登记 RPC {remaining:?}");
    assert!(active("/openape.v1.New/Health").is_none());
}

#[tokio::test]
async fn exclusive_session_checks_every_rpc_before_dispatch()
-> Result<(), Box<dyn std::error::Error>> {
    use axum::{Router, body::Body, http::StatusCode, routing::post};
    use tower::ServiceExt as _;

    let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
    let grant = state
        .interaction
        .book
        .lock()
        .await
        .acquire(Actor::cli("holder")?, Instant::now())?;
    let token = grant.token().to_wire();
    let router = Router::new()
        .route("/{*path}", post(|| async { StatusCode::NO_CONTENT }))
        .route_layer(axum::middleware::from_fn_with_state(state, guard));
    for method in GUARDED.iter().chain(PASSIVE).copied().chain(["New/Health"]) {
        for authenticated in [false, true] {
            let mut builder = HttpRequest::post(format!("/openape.v1.{method}"));
            if authenticated {
                builder = builder.header(HEADER, &token);
            }
            let response = router.clone().oneshot(builder.body(Body::empty())?).await?;
            let expected = if method == "New/Health" {
                Some("12")
            } else if !authenticated && GUARDED.contains(&method) {
                Some("7")
            } else {
                None
            };
            let status = response
                .headers()
                .get("grpc-status")
                .map(|v| v.to_str())
                .transpose()?;
            assert_eq!(status, expected, "{method} authenticated={authenticated}");
            assert_eq!(
                response.status() == StatusCode::NO_CONTENT,
                expected.is_none(),
                "{method}"
            );
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn authority_change_must_still_fit_the_budget_after_journal_work() {
    use std::time::Duration;
    let budget = Duration::from_millis(20);
    let gate = InteractionState::default();
    let deadline = tokio::time::Instant::now() + budget;
    gate.before_grant(LeaseState::Free, Instant::now(), deadline)
        .unwrap();
    tokio::time::advance(budget).await;
    assert_eq!(
        gate.before_grant(LeaseState::Free, Instant::now(), deadline)
            .unwrap_err()
            .code(),
        tonic::Code::DeadlineExceeded
    );
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_eq!(
        gate.before_grant(LeaseState::Free, Instant::now(), deadline)
            .unwrap_err()
            .code(),
        tonic::Code::DeadlineExceeded
    );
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

#[tokio::test]
async fn recovery_boundaries_takeover_drains_both_batches_and_a_read_without_losing_evidence() {
    let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    let dir = std::env::temp_dir().join(format!("openape-multi-drain-{}", state.instance()));
    std::fs::create_dir(&dir).unwrap();
    state.interaction.bind(&dir);
    let state = Arc::new(state);
    let svc = OpenApeService::new(Arc::clone(&state));
    let gate = &state.interaction;
    let checked = gate.admit(None, CHECKED_BATCH_PATH).await.unwrap();
    checked.begin_batch(gate, Some("write-checked")).unwrap();
    let diff = gate
        .admit(None, "/openape.v1.Write/DiffPages")
        .await
        .unwrap();
    diff.begin_batch(gate, Some("diff-pages")).unwrap();
    let query = gate
        .admit(None, "/openape.v1.Session/ReadMemory")
        .await
        .unwrap();
    let request = Request::new(p::ActorRequest {
        kind: "human".into(),
        name: "operator".into(),
    });
    let takeover = p::interaction_server::Interaction::take_over(&svc, request);
    tokio::pin!(takeover);
    // 无竞争的短锁都可立即取得，三个读守卫使接管停在排空屏障。
    tokio::select! {
        biased;
        done=&mut takeover => panic!("在途操作尚未收尾：{done:?}"),
        ()=tokio::task::yield_now()=>{}
    }
    let pending = dir.join("takeover.pending");
    assert!(gate.check().is_err());
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&pending).unwrap()).unwrap();
    let before = record["operations"].as_object().unwrap();
    assert_eq!(before.len(), 3);
    assert!(
        before
            .values()
            .any(|value| value == "/openape.v1.Session/ReadMemory")
    );
    for tx in ["write-checked", "diff-pages"] {
        assert!(
            before
                .values()
                .any(|v| v["transaction"] == tx && v["outcome"] == "unknown")
        );
    }
    checked.finish_batch(false, false);
    diff.finish_batch(true, false);
    drop((query, diff, checked));
    let grant = tokio::time::timeout(std::time::Duration::from_secs(3), takeover)
        .await
        .unwrap()
        .unwrap()
        .into_inner();
    assert!(!pending.exists());
    let audit: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("takeover.jsonl")).unwrap()).unwrap();
    assert_eq!(audit["requires_review"], false);
    let after = audit["operations"].as_object().unwrap();
    assert_eq!(after.len(), before.len());
    for (id, first) in before {
        let last = after.get(id).unwrap();
        if first.is_string() {
            assert_eq!(last, first);
        } else {
            assert_eq!(last["transaction"], first["transaction"]);
            assert_eq!(last["method"], first["method"]);
            let expected = if first["transaction"] == "write-checked" {
                "failed_no_unrestored"
            } else {
                "committed"
            };
            assert_eq!(last["outcome"], expected);
        }
    }
    let mut release = Request::new(p::Empty {});
    release
        .metadata_mut()
        .insert(HEADER, grant.token.parse().unwrap());
    p::interaction_server::Interaction::release(&svc, release)
        .await
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn dangling_pending_entry_is_not_clearance_to_resume_device_access() {
    let dir = std::env::temp_dir().join(format!("pending-dangling-{}", getrandom::u64().unwrap()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("takeover.pending");
    std::os::unix::fs::symlink("missing", &path).unwrap();
    let mut state = InteractionState::default();
    state.bind(&dir);
    assert_eq!(
        state.check_write().unwrap_err().code(),
        tonic::Code::FailedPrecondition
    );
    assert!(state.check().is_err());
    assert!(path.symlink_metadata().unwrap().is_symlink());
    std::fs::remove_file(path).unwrap();
    let mut reopened = InteractionState::default();
    reopened.bind(&dir);
    reopened.check_write().unwrap();
    std::fs::remove_dir(dir).unwrap();
}
