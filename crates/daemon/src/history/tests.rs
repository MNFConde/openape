use super::*;

#[tokio::test]
async fn restart_and_read_only_history() {
    let dir = std::env::temp_dir().join(format!("openape-reopen-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let history = History::open(&dir).unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("x-openape-request-id", "17".parse().unwrap());
    headers.insert(
        "x-openape-parent-task",
        "00000000000000000000000000000001".parse().unwrap(),
    );
    headers.insert("x-openape-lease", "secret".parse().unwrap());
    headers.insert("user-agent", "openape-cli".parse().unwrap());
    let _ = rpc(Some(&history), "Write/WriteMemory", &headers, async {
        step("authorized", "interaction");
        Status::permission_denied("private path /secret/file").into_http()
    })
    .await;
    let first = history
        .page(proto::TaskQuery::default())
        .await
        .unwrap()
        .events;
    drop(history);
    let reopened = History::open(&dir).unwrap();
    let page = reopened
        .page(proto::TaskQuery {
            before: 0,
            task: first[0].task.clone(),
        })
        .await
        .unwrap();
    assert_eq!(page.events.len(), 3);
    assert_eq!(page.events[0].phase, "denied");
    assert_eq!(page.events[0].source, "cli");
    assert_eq!(page.events[0].request, "17");
    assert!(page.events[0].parent.is_empty());
    assert!(!page.events[0].incomplete);
    assert!(!serde_json::to_string(&page).unwrap().contains("secret"));
    assert_eq!(page.events, first[..3]);
    drop(reopened);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn detached_admitted_operation_records_its_own_terminal() {
    let dir = std::env::temp_dir().join(format!("openape-detached-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let history = History::open(&dir).unwrap();
    let trace = Trace::start(&history, proto::TaskEvent::default()).unwrap();
    let task = trace.0.current.lock().unwrap().task.clone();
    trace.step("parsed", "rpc");
    let child = tokio::spawn(run_admitted(Some(trace), async {
        step("readback", "audited");
        axum::response::Response::new(axum::body::Body::empty())
    }));
    child.await.unwrap();
    let rows = history
        .page(proto::TaskQuery { before: 0, task })
        .await
        .unwrap()
        .events;
    assert_eq!(rows[0].phase, "done");
    assert!(!rows[0].incomplete);
    assert_eq!(rows[1].phase, "readback");
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn business_refusal_over_successful_transport_is_failed() {
    let dir = std::env::temp_dir().join(format!("openape-refusal-{}", getrandom::u64().unwrap()));
    std::fs::create_dir_all(&dir).unwrap();
    let history = History::open(&dir).unwrap();
    let _ = rpc(
        Some(&history),
        "AdapterConfig/Probe",
        &Default::default(),
        async {
            outcome(false, "ok=false".into(), Some("INVALID_CONFIG"));
            axum::response::Response::new(axum::body::Body::empty())
        },
    )
    .await;
    let page = history.page(Default::default()).await.unwrap();
    assert_eq!(page.events[0].phase, "failed");
    assert_eq!(page.events[0].diagnostic, "INVALID_CONFIG");
    assert_eq!(page.events[1].phase, "output");
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn rejected_script_intent_records_its_numeric_request_without_private_detail() {
    use crate::script::IntentOutcome;
    let dir = std::env::temp_dir().join(format!("openape-intent-{}", getrandom::u64().unwrap()));
    std::fs::create_dir_all(&dir).unwrap();
    let history = History::open(&dir).unwrap();
    let _ = script(Some(&history), 7, 91, 4, async {
        IntentOutcome::Rejected {
            code: "no_project",
            detail: "private details".into(),
        }
    })
    .await;
    let page = history.page(Default::default()).await.unwrap();
    assert_eq!(page.events.len(), 2);
    assert_eq!(page.events[0].phase, "denied");
    assert_eq!(page.events[0].diagnostic, "no_project");
    assert_eq!(page.events[1].summary, "generation=7 bytes=4");
    for event in &page.events {
        assert_eq!(event.request, "91");
        assert_eq!(event.source, "script");
        assert_eq!(event.task, page.events[0].task);
        assert!(!event.incomplete);
    }
    assert!(
        !serde_json::to_string(&page)
            .unwrap()
            .contains("private details")
    );
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn admitted_trace_closes_once_even_with_late_children() {
    use openape_history::{Notice, OperationEvent, Stage};
    let dir = std::env::temp_dir().join(format!("trace-close-{}", getrandom::u64().unwrap()));
    std::fs::create_dir(&dir).unwrap();
    let history = History::open(&dir).unwrap();
    let mut feed = history.subscribe();
    let _ = rpc(
        Some(&history),
        "Calibration/WriteBatch",
        &Default::default(),
        async {
            let trace = current().unwrap();
            let response = run_admitted(Some(trace.clone()), async {
                trace.batch(Some("batch-id"), 2);
                trace.batch_failed(1, 1, Some("4021".into()));
                trace.batch_output("batch-id", false, 1, 1, 1);
                axum::response::Response::default()
            })
            .await;
            trace.step("readback", "late");
            response
        },
    )
    .await;
    let page = history.page(Default::default()).await.unwrap();
    assert!(!page.history_loss);
    let task = &page.events[0].task;
    assert_eq!(page.events.len(), 6);
    for (index, row) in page.events.iter().rev().enumerate() {
        assert_eq!(&row.task, task);
        assert_eq!(row.step, index as u64 + 1);
        assert!(!row.incomplete);
        let event = OperationEvent::from_task(row).unwrap();
        assert_eq!(feed.try_recv(), Ok(Notice::Committed(event.clone())));
        assert!(!format!("{event:?}").contains("batch-id"));
        if index == 5 {
            assert_eq!(event.stage, Stage::Terminal(Terminal::Failed));
            assert_eq!(row.transaction, "batch-id");
            assert_eq!(row.diagnostic, "4021");
        } else {
            assert!(!matches!(event.stage, Stage::Terminal(_)));
        }
    }
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn malformed_and_unknown_execution_headers_never_become_success_or_public_text() {
    use openape_diag::{DIAGNOSTIC_CODE_HEADER, DIAGNOSTIC_EXECUTION_HEADER};
    let dir = std::env::temp_dir().join(format!("trace-header-{}", getrandom::u64().unwrap()));
    std::fs::create_dir(&dir).unwrap();
    let history = History::open(&dir).unwrap();
    for (code, state, phase, stored) in [
        ("4021", "unknown", "unknown", "4021"),
        ("4021", "partial", "failed", "4021"),
        ("private", "succeeded", "unknown", ""),
        ("5000", "private", "unknown", ""),
    ] {
        let response = rpc(
            Some(&history),
            "Write/WriteMemory",
            &Default::default(),
            async {
                let mut response = axum::response::Response::default();
                response
                    .headers_mut()
                    .insert(DIAGNOSTIC_CODE_HEADER, code.parse().unwrap());
                response
                    .headers_mut()
                    .insert(DIAGNOSTIC_EXECUTION_HEADER, state.parse().unwrap());
                response
            },
        )
        .await;
        assert_eq!(response.headers()[DIAGNOSTIC_CODE_HEADER], code);
        let page = history.page(Default::default()).await.unwrap();
        assert_eq!(page.events[0].phase, phase);
        assert_eq!(page.events[0].diagnostic, stored);
        assert!(!serde_json::to_string(&page).unwrap().contains("private"));
    }
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn disconnected_observer_cannot_release_quarantine_after_audit_failure() {
    use crate::service::{AppState, OpenApeService};
    use proto::interaction_server::Interaction as _;
    let dir = std::env::temp_dir().join(format!("trace-audit-{}", getrandom::u64().unwrap()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(dir.join("interaction.jsonl")).unwrap();
    let history = History::open(&dir).unwrap();
    let feed = history.subscribe();
    let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    state.interaction.bind(&dir);
    let state = Arc::new(state);
    let service = OpenApeService::new(state.clone());
    let response = rpc(
        Some(&history),
        "Interaction/TakeOver",
        &Default::default(),
        async {
            drop(feed);
            let status = service
                .take_over(Request::new(proto::ActorRequest {
                    kind: "human".into(),
                    name: "private-operator".into(),
                }))
                .await
                .unwrap_err();
            assert_eq!(status.code(), tonic::Code::Internal);
            assert!(status.message().contains("交互审计"));
            status.into_http()
        },
    )
    .await;
    assert_eq!(response.headers()["grpc-status"], "13");
    let page = history.page(Default::default()).await.unwrap();
    assert!(!page.history_loss);
    assert_eq!(page.events[0].phase, "failed");
    assert!(
        !serde_json::to_string(&page)
            .unwrap()
            .contains("private-operator")
    );
    assert!(dir.join("takeover.pending").is_file());
    assert_eq!(
        state.interaction.check().unwrap_err().code(),
        tonic::Code::FailedPrecondition
    );
    drop(history);
    drop(service);
    drop(state);
    let mut restarted = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    restarted.interaction.bind(&dir);
    assert_eq!(
        restarted.interaction.check().unwrap_err().code(),
        tonic::Code::FailedPrecondition
    );
    drop(restarted);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn stalled_observer_cannot_delay_a_control_result_or_change_its_terminal() {
    use openape_history::{Notice, Stage};
    let dir = std::env::temp_dir().join(format!("trace-lag-{}", getrandom::u64().unwrap()));
    std::fs::create_dir(&dir).unwrap();
    let history = History::open(&dir).unwrap();
    let mut stalled = history.subscribe();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        rpc(
            Some(&history),
            "Calibration/WriteBatch",
            &Default::default(),
            async {
                for _ in 0..80 {
                    step("readback", "verified");
                }
                axum::response::Response::default()
            },
        ),
    )
    .await
    .expect("未消费的通知不能阻塞控制请求");
    assert!(response.status().is_success());
    let page = history.page(Default::default()).await.unwrap();
    assert!(!page.history_loss);
    let terminal = &page.events[0];
    assert_eq!(terminal.step, 82);
    assert_eq!(terminal.phase, "done");
    assert!(!terminal.incomplete);
    let Err(tokio::sync::broadcast::error::TryRecvError::Lagged(missed)) = stalled.try_recv()
    else {
        panic!("应明确报告订阅缺口")
    };
    let mut next = missed + 1;
    while let Ok(notice) = stalled.try_recv() {
        let Notice::Committed(event) = notice else {
            panic!("订阅落后不应污染持久层")
        };
        assert_eq!(event.step, next);
        assert_eq!(event.task, terminal.task);
        assert_eq!(
            event.stage == Stage::Terminal(Terminal::Done),
            next == terminal.step
        );
        next += 1;
    }
    assert_eq!(next, terminal.step + 1);
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}
