use super::*;
use openape_proto::adapter_config_server::AdapterConfig;
use openape_proto::interaction_server::Interaction as _;
use std::sync::Arc;

#[tokio::test]
async fn business_refusals_never_finish_done() {
    let dir = std::env::temp_dir().join(format!("config-history-{}", getrandom::u64().unwrap()));
    std::fs::create_dir(&dir).unwrap();
    let history = crate::history::History::open(&dir).unwrap();
    let service = OpenApeService::new(Arc::new(AppState::idle(Arc::new(
        openape_diag::Metrics::new(),
    ))));
    let token = service
        .acquire(Request::new(proto::ActorRequest {
            kind: "cli".into(),
            name: "history".into(),
        }))
        .await
        .unwrap()
        .into_inner()
        .token;
    let methods = [
        "AdapterConfig/Probe",
        "AdapterConfig/Apply",
        "AdapterConfig/Rollback",
    ];
    for (method, id) in [
        (methods[0], 0u64),
        (methods[1], 1),
        (methods[1], 1),
        (methods[2], 2),
        (methods[2], 2),
    ] {
        let _ = crate::history::rpc(Some(&history), method, &Default::default(), async {
            if method == "AdapterConfig/Probe" {
                let request = proto::ConfigDocument {
                    toml: "[private-canary".into(),
                };
                assert!(
                    !service
                        .probe(Request::new(request))
                        .await
                        .unwrap()
                        .into_inner()
                        .ok
                );
            } else {
                let mut request = Request::new(proto::ConfigCommitRequest {
                    operation_id: "private-canary!".into(),
                    ..Default::default()
                });
                request
                    .metadata_mut()
                    .insert("x-openape-interaction", token.parse().unwrap());
                request
                    .metadata_mut()
                    .insert("x-openape-request-id", id.into());
                let result = if method == "AdapterConfig/Apply" {
                    service.apply(request).await
                } else {
                    service.rollback(request).await
                }
                .unwrap()
                .into_inner();
                assert!(!result.committed);
                assert!(!result.code.is_empty());
            }
            axum::response::Response::default()
        })
        .await;
    }
    let events = history.page(Default::default()).await.unwrap().events;
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("private-canary")
    );
    for method in methods {
        let count = |phase: &str| {
            events
                .iter()
                .filter(|e| e.method == method && e.phase == phase)
                .count()
        };
        if method != methods[0] {
            let step = events
                .iter()
                .find(|e| e.method == method && e.phase == "execute")
                .unwrap();
            assert_eq!(
                step.summary,
                method
                    .strip_prefix("AdapterConfig/")
                    .unwrap()
                    .to_ascii_lowercase()
            );
        }
        let retries = usize::from(method != methods[0]);
        assert_eq!(count("execute"), 1, "{method}");
        let (summary, diagnostic) = if method == methods[0] {
            ("ok=false", "CONFIG_PROBE_FAILED")
        } else {
            ("committed=false", "CONFIG_COMMIT_FAILED")
        };
        for output in events
            .iter()
            .filter(|e| e.method == method && e.phase == "output")
        {
            assert_eq!(output.summary, summary);
            assert_eq!(output.diagnostic, diagnostic);
        }
        assert_eq!(count("retry"), retries, "{method}");
        assert_eq!(count("done"), 0, "{method}");
        assert_eq!(count("failed"), 1 + retries, "{method}");
        assert_eq!(count("output"), 1 + retries, "{method}");
    }
    assert!(events.iter().all(|e| !e.incomplete));
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}

mod boundaries;
