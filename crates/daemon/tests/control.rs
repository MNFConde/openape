//! 真实 UDP 回环，连接、重配、断开与重连全程共用同一服务。
#![allow(clippy::expect_used)]
use clap::Parser;
use openape_daemon::{boot, script, service::OpenApeService};
use openape_diag::Metrics;
use openape_proto::telemetry_server::Telemetry as _;
use openape_proto::{
    self as p, configuration_server::Configuration as _, control_server::Control as _,
    recording_server::Recording as _, session_server::Session as _,
    write_lease_server::WriteLease as _,
};
use openape_sim_ecu::{SimEcu, SimEcuConfig};
use std::{sync::Arc, time::Duration};
use tokio_stream::StreamExt;
use tonic::{Code, Request};
fn empty() -> Request<p::Empty> {
    Request::new(p::Empty {})
}
fn capture(event: u32, prescaler: u32, ids: &[&str]) -> Request<p::CaptureRequest> {
    Request::new(p::CaptureRequest {
        lists: vec![p::CaptureList {
            event,
            prescaler,
            measurement_ids: ids.iter().map(|id| (*id).into()).collect(),
        }],
    })
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn udp_link_switches_measurements_without_restarting_the_stream() {
    let socket = Arc::new(
        tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("端口"),
    );
    let addr = socket.local_addr().expect("地址");
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x403c, &[1, 2]);
    ecu.poke(0x4040, &[3, 4, 5, 6]);
    let task = tokio::spawn(openape_sim_ecu::serve_udp(
        ecu,
        socket,
        Arc::new(Metrics::new()),
        openape_xcp::eth::HeaderMode::Headerless,
    ));
    let dir = std::env::temp_dir().join(format!("openape-control-{}", std::process::id()));
    let args = boot::Args::parse_from([
        "openaped",
        "--a2l",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/a2l/elf-export-golden.a2l"
        ),
        "--state-dir",
        dir.to_str().expect("路径"),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("启动");
    let s = OpenApeService::new(state);
    assert_eq!(
        s.connect_ecu(empty()).await.expect_err("无来源").code(),
        Code::FailedPrecondition
    );
    assert!(s.set_capture(capture(0, 1, &[])).await.is_err());
    s.set_config(Request::new(p::ConfigDocument {
        toml: format!("schema_version=1\nxcp_udp='{addr}'"),
    }))
    .await
    .expect("离线配置");
    let start = s.connect_ecu(empty()).await.expect("连接").into_inner();
    assert!(start.linked && !start.capturing);
    assert_eq!(
        s.connect_ecu(empty()).await.expect_err("不重复开泵").code(),
        Code::AlreadyExists
    );
    assert!(
        s.set_config(Request::new(p::ConfigDocument {
            toml: "schema_version=1".into()
        }))
        .await
        .is_err()
    );
    let mut stream = s
        .stream_samples(Request::new(Default::default()))
        .await
        .expect("订阅")
        .into_inner();
    let mut projected = s
        .stream_values(Request::new(p::MixedRequest::default()))
        .await
        .expect("无 DBC 也能订阅 DAQ")
        .into_inner();
    assert!(
        s.stream_values(Request::new(p::MixedRequest {
            can_ids: vec!["unknown".into()]
        }))
        .await
        .is_err()
    );
    let flags = "xcp:obs_flags";
    s.set_capture(capture(0, 1, &[flags])).await.expect("开始");
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("超时")
        .expect("流")
        .expect("样本");
    assert_eq!(first.payload, [1, 2]);
    let batch = tokio::time::timeout(Duration::from_secs(2), projected.next())
        .await
        .expect("超时")
        .expect("有帧")
        .expect("有效");
    assert_eq!(
        batch.values,
        vec![p::DaqValue {
            id: flags.into(),
            raw: 513.,
            physical: 513.
        }]
    );
    for bad in [
        capture(65536, 1, &[flags]),
        capture(0, 256, &[flags]),
        capture(0, 0, &[flags]),
        capture(0, 1, &["unknown"]),
        capture(0, 1, &[flags, flags]),
        capture(0, 1, &[]),
        Request::new(Default::default()),
    ] {
        assert_eq!(
            s.set_capture(bad).await.expect_err("非法配置").code(),
            Code::InvalidArgument
        );
    }
    assert!(
        s.get_session(empty())
            .await
            .expect("保持")
            .into_inner()
            .capturing
    );
    s.set_capture(capture(0, 2, &["xcp:obs_rpm"]))
        .await
        .expect("重配");
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(sample) = stream.next().await {
            let v = sample.expect("样本");
            if v.payload == [3, 4, 5, 6] {
                assert!(v.timestamp_us > first.timestamp_us);
                return;
            }
        }
        panic!("重配中断了流")
    })
    .await
    .expect("新布局");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let batch = projected.next().await.expect("有帧").expect("有效");
            assert_eq!(batch.values.len(), 1);
            let point = &batch.values[0];
            if point.id == flags {
                assert_eq!(point.raw, 513.);
                continue;
            }
            assert_eq!(point.id, "xcp:obs_rpm");
            assert_eq!(point.raw, f64::from(f32::from_le_bytes([3, 4, 5, 6])));
            break;
        }
    })
    .await
    .expect("重配后仍沿用订阅");
    assert!(
        !s.disconnect(empty())
            .await
            .expect("断开")
            .into_inner()
            .linked
    );
    for _ in 0..2 {
        s.connect_ecu(empty()).await.expect("重连");
        s.set_capture(capture(0, 1, &[flags]))
            .await
            .expect("重新采集");
        tokio::time::timeout(Duration::from_secs(1), async {
            while let Some(sample) = stream.next().await {
                assert_ne!(sample.expect("旧样本").payload, [1, 2]);
            }
        })
        .await
        .expect("旧流已关闭");
        s.disconnect(empty()).await.expect("断开");
    }
    task.abort();
    drop(s);
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_cancels_connect_waiting_for_first_ecu_reply_without_restoring_write_lease() {
    const LIMIT: Duration = Duration::from_secs(2);
    let ecu = tokio::net::UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("ECU 回环端口");
    let peer = ecu.local_addr().expect("ECU 地址");
    let dir = std::env::temp_dir().join(format!("openape-control-cancel-{}", std::process::id()));
    let args = boot::Args::parse_from(["openaped", "--state-dir", dir.to_str().expect("路径")]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("启动");
    let lease = script::grant_lease(&state, "human", "cancelled-connect")
        .await
        .expect("写权");
    let service = OpenApeService::new(state);
    service
        .set_config(Request::new(p::ConfigDocument {
            toml: format!("schema_version=1\nxcp_udp='{peer}'"),
        }))
        .await
        .expect("离线配置");
    assert!(
        service
            .get_holder(empty())
            .await
            .expect("断开前写权")
            .into_inner()
            .actor
            .starts_with("human:cancelled-connect@")
    );
    let connecting = tokio::spawn({
        let service = service.clone();
        async move { service.connect_ecu(empty()).await }
    });
    let mut connect_packet = [0u8; 64];
    let (bytes, _) = tokio::time::timeout(LIMIT, ecu.recv_from(&mut connect_packet))
        .await
        .expect("等待首次 CONNECT 超时")
        .expect("收到 CONNECT");
    assert_eq!(
        &connect_packet[..bytes],
        &[0xFF, 0x00],
        "首次到达 ECU 的应是 CONNECT"
    );
    let report = tokio::time::timeout(LIMIT, service.disconnect(empty()))
        .await
        .expect("断开超时")
        .expect("断开")
        .into_inner();
    assert!(!report.linked, "取消建链后不应保持连接");
    let err = tokio::time::timeout(LIMIT, connecting)
        .await
        .expect("连接任务超时")
        .expect("连接任务")
        .expect_err("建链应被取消");
    assert_eq!(err.code(), Code::Cancelled);
    assert_eq!(err.message(), "已取消重连");
    assert!(
        service
            .get_holder(empty())
            .await
            .expect("写权持有者")
            .into_inner()
            .actor
            .is_empty(),
        "disconnect 后写权不得恢复"
    );
    let mut release = Request::new(p::Empty {});
    release
        .metadata_mut()
        .insert("x-openape-lease", lease.to_wire().parse().expect("令牌"));
    assert!(
        service.release(release).await.is_err(),
        "旧写权令牌应已失效"
    );
    drop(ecu);
    std::fs::remove_dir_all(dir).expect("清理");
}
