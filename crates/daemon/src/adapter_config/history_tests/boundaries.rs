use super::super::*;
use openape_diag::Metrics;
use openape_proto::adapter_config_server::AdapterConfig;
use std::sync::Arc;

const LOCAL: &str = "schema_version = 2\nchannel = \"vcan0\"\n";
const UDP: &str = "schema_version = 2\nxcp_udp = \"127.0.0.1:5555\"\n";

#[tokio::test]
async fn idle_daq_change_records_software_intent_and_only_reconnect_requests_disconnect() {
    let dir = std::env::temp_dir().join(format!("config-intent-{}", getrandom::u64().unwrap()));
    std::fs::create_dir(&dir).unwrap();
    let mut state = AppState::idle(Arc::new(Metrics::new()));
    state.bind_state_dir(&dir).unwrap();
    let service = OpenApeService::new(Arc::new(state));
    for (id, event, revision, class) in [
        ("connect-plan", 1, 0, "reconnect"),
        ("mapping-plan", 2, 1, "mapping"),
    ] {
        let result = service
            .apply(Request::new(proto::ConfigCommitRequest {
                toml: format!("{UDP}daq_event = {event}\n"),
                operation_id: id.into(),
                actor: "human:alice".into(),
                expected_revision: revision,
                ..Default::default()
            }))
            .await
            .unwrap()
            .into_inner();
        assert!(result.committed, "{result:?}");
        assert_eq!(result.change_class, class);
        assert_eq!(result.device_state, DeviceState::NotDispatched.label());
    }
    let list = service
        .transactions(Request::new(proto::Empty {}))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(list.transactions.len(), 2);
    for (tx, (id, disconnect)) in list
        .transactions
        .iter()
        .zip([("connect-plan", true), ("mapping-plan", false)])
    {
        assert_eq!(tx.operation_id, id);
        assert_eq!(tx.kind, IntentKind::Software.label());
        assert_eq!(tx.disconnect_required, disconnect);
        assert!(!tx.open);
    }
    drop(service);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn explicit_backend_and_v1_warning_track_separate_user_choices() {
    let mut state = AppState::idle(Arc::new(Metrics::new()));
    state.backend_explicit = true;
    let service = OpenApeService::new(Arc::new(state));
    let current = BootConfig::from_toml(LOCAL).unwrap();
    let check = check_document(&service, LOCAL, &current);
    assert!(check.valid && check.notes.is_empty(), "{check:?}");
    let old = check_document(
        &service,
        "schema_version = 1\nchannel = \"vcan0\"\n",
        &current,
    );
    assert!(old.valid && old.notes.iter().any(|s| s.contains("文档是 v1")));
    let udp = BootConfig::from_toml(UDP).unwrap();
    assert!(matches!(
        policy_violations(&service.state, &current, &udp).as_slice(),
        [PolicyRule::ExplicitBackend]
    ));
}

#[tokio::test]
async fn replay_without_connect_info_still_prevents_driver_probe() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/replay/desktop-demo.asc");
    let state = crate::boot::open_replay_session(
        &path,
        0x600,
        0x601,
        &[crate::boot::SampleSpec {
            address: 0x403c,
            len: 2,
        }],
        Arc::new(Metrics::new()),
    )
    .unwrap();
    let service = OpenApeService::new(Arc::new(state));
    {
        let link = service.state.link().await;
        assert!(link.info().is_none() && link.session().is_some());
        let _held = link.session().unwrap().lock().await;
        let previous = BootConfig::from_toml(LOCAL).unwrap();
        let next = BootConfig::from_toml(&format!("{LOCAL}daq_event = 1\n")).unwrap();
        // 纯回放没有下发入口，即使会话忙，也应在首次轮询直接返回。
        tokio::select! {
            biased;
            result = service.dispatch(&previous, &next, ChangeClass::Mapping) => {
                assert!(matches!(result, Ok(DeviceState::NotDispatched)));
            }
            () = std::future::ready(()) => panic!("回放误等设备锁"),
        }
    }
    let reply = probe_with(&service, LOCAL, |_| Ok("unexpected-open".into())).await;
    assert!(!reply.ok);
    assert_eq!(reply.device_lock, "busy");
    assert!(reply.message.contains("不抢占活动连接"));
}

#[tokio::test]
async fn active_layout_snapshot_preserves_first_odt_of_each_list() {
    use openape_cal_core::{Address, ByteLen};
    use openape_xcp::{DaqListSpec, DaqSignal};
    let lists =
        [(0, 0x403c, ByteLen::TWO), (1, 0x4040, ByteLen::FOUR)].map(|(event, address, len)| {
            DaqListSpec::new(
                event,
                1,
                vec![DaqSignal {
                    address: Address::new(address),
                    len,
                }],
            )
            .unwrap()
        });
    let registry = Arc::new(openape_session::SourceRegistry::new(
        openape_session::fresh_instance_id(),
    ));
    let state =
        crate::boot::demo::open_with_lists(Arc::new(Metrics::new()), registry, Some(&lists))
            .await
            .unwrap();
    let layout = layout_refs(&state).await;
    assert_eq!(layout.len(), 2);
    for (list, (event, pid, len)) in layout.iter().zip([(0, 0, 2), (1, 1, 4)]) {
        assert_eq!((list.event, list.prescaler), (event, 1));
        assert_eq!(list.odts.len(), 1);
        assert_eq!(list.odts[0].pid, pid);
        assert_eq!(list.odts[0].signal_lens, [len]);
    }
}
