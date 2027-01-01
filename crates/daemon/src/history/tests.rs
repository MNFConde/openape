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
