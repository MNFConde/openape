//! 同一条日志同时提供原始 DTO 与 DBC 信号，核对共同的采集时钟。
#![allow(clippy::expect_used)]
use clap::Parser;
use openape_daemon::{boot, service::OpenApeService};
use openape_diag::Metrics;
use openape_proto::{
    self as p, catalog_server::Catalog as _, observation_sample::Sample,
    observation_server::Observation as _, telemetry_server::Telemetry as _,
};
use std::{sync::Arc, time::Duration};
use tokio_stream::StreamExt;
use tonic::{Code, Request};
const ID: &str = "can:00000100:EngineSpeed";
const DBC: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/dbc/typical.dbc"
);
const A2L: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/a2l/elf-export-golden.a2l"
);
fn selected(id: &str) -> Request<p::MixedRequest> {
    Request::new(p::MixedRequest {
        can_ids: vec![id.into()],
    })
}
#[tokio::test]
async fn one_log_one_clock_and_one_catalog() {
    let dir = std::env::temp_dir().join(format!("openape-mixed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("目录");
    let path = dir.join("mixed.asc");
    std::fs::write(
        &path,
        "Begin Triggerblock
0.000000 1 Tx 111 1 00
0.150000 1 Rx 100 8 10 27 50 00 00 00 00 00
0.175000 1 Rx 100 1 00
0.200000 1 Rx 601 3 00 34 12
End TriggerBlock
",
    )
    .expect("日志");
    let args = boot::Args::parse_from([
        "openaped",
        "--dbc",
        DBC,
        "--a2l",
        A2L,
        "--sample",
        "0x403c:2",
        "--replay",
        path.to_str().expect("路径"),
        "--state-dir",
        dir.to_str().expect("目录"),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("装载");
    let s = OpenApeService::new(state);
    let items = s
        .list_measurements(Request::new(p::Empty {}))
        .await
        .expect("目录")
        .into_inner()
        .items;
    assert!(items.iter().any(|i| i.id == ID && i.unit == "rpm"));
    assert!(items.iter().any(|i| i.id == "xcp:obs_flags"));
    assert!(s.stream_mixed(selected("unknown")).await.is_err());
    let mut stream = s
        .stream_mixed(selected(ID))
        .await
        .expect("订阅")
        .into_inner();
    let mut times = [None, None];
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(result) = stream.next().await {
            match result.expect("样本").sample.expect("来源") {
                Sample::Can(v) => {
                    assert_eq!(v.id, ID);
                    assert_eq!(v.raw, 10000);
                    assert_eq!(v.physical, 2500.0);
                    assert!(times[0].replace(v.timestamp_us).is_none());
                }
                Sample::Daq(v) => {
                    assert_eq!(v.payload, [0x34, 0x12]);
                    assert!(times[1].replace(v.timestamp_us).is_none());
                }
            }
        }
    })
    .await
    .expect("回放结束");
    assert_eq!(times, [Some(150_000), Some(200_000)]);
    assert_eq!(times[1].expect("DTO") - times[0].expect("CAN"), 50000);
    drop(s);
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test]
async fn telemetry_projects_daq_with_can_filter_applied_only_to_can() {
    let dir = std::env::temp_dir().join(format!("openape-mixed-telemetry-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("目录");
    let path = dir.join("mixed.asc");
    std::fs::write(
        &path,
        "Begin Triggerblock
0.000000 1 Tx 111 1 00
0.150000 1 Rx 100 8 10 27 50 00 00 00 00 00
0.175000 1 Rx 100 1 00
0.200000 1 Rx 601 3 00 34 12
End TriggerBlock
",
    )
    .expect("日志");
    let args = boot::Args::parse_from([
        "openaped",
        "--dbc",
        DBC,
        "--a2l",
        A2L,
        "--sample",
        "0x403c:2",
        "--replay",
        path.to_str().expect("路径"),
        "--state-dir",
        dir.to_str().expect("目录"),
    ]);
    let s = OpenApeService::new(
        boot::build_state(&args, Arc::new(Metrics::new()))
            .await
            .expect("装载"),
    );

    let invalid = s
        .stream_values(selected("unknown"))
        .await
        .expect_err("未知 CAN 信号应拒绝");
    assert_eq!(invalid.code(), Code::InvalidArgument);
    assert!(invalid.message().contains("未知 CAN 信号"));

    let mut stream = s
        .stream_values(selected(ID))
        .await
        .expect("订阅")
        .into_inner();
    let mut can_count = 0;
    let mut daq_count = 0;
    let mut times = [None, None];
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(result) = stream.next().await {
            let batch = result.expect("批次");
            let sample = batch.frame.and_then(|frame| frame.sample).expect("来源");
            match sample {
                Sample::Can(v) => {
                    can_count += 1;
                    assert_eq!(v.id, ID);
                    assert_eq!(v.raw, 10000);
                    assert_eq!(v.physical, 2500.0);
                    assert!(batch.values.is_empty());
                    assert!(times[0].replace(v.timestamp_us).is_none());
                }
                Sample::Daq(v) => {
                    daq_count += 1;
                    assert_eq!(v.payload, [0x34, 0x12]);
                    assert_eq!(
                        batch.values,
                        vec![p::DaqValue {
                            id: "xcp:obs_flags".to_owned(),
                            raw: 4660.0,
                            physical: 4660.0,
                        }]
                    );
                    assert!(times[1].replace(v.timestamp_us).is_none());
                }
            }
        }
    })
    .await
    .expect("回放结束");
    assert_eq!((can_count, daq_count), (1, 1));
    assert_eq!(times, [Some(150_000), Some(200_000)]);
    assert_eq!(times[1].expect("DTO") - times[0].expect("CAN"), 50_000);
    drop(s);
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test]
async fn telemetry_rejects_can_filter_without_dbc_or_capture() {
    let dir = std::env::temp_dir().join(format!(
        "openape-mixed-telemetry-errors-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("目录");
    let path = dir.join("mixed.asc");
    std::fs::write(
        &path,
        "Begin Triggerblock
0.200000 1 Rx 601 3 00 34 12
End TriggerBlock
",
    )
    .expect("日志");
    let args = boot::Args::parse_from([
        "openaped",
        "--a2l",
        A2L,
        "--sample",
        "0x403c:2",
        "--replay",
        path.to_str().expect("路径"),
        "--state-dir",
        dir.to_str().expect("目录"),
    ]);
    let without_dbc = OpenApeService::new(
        boot::build_state(&args, Arc::new(Metrics::new()))
            .await
            .expect("装载"),
    );
    let no_dbc = without_dbc
        .stream_values(selected(ID))
        .await
        .expect_err("没有 DBC 时不能过滤 CAN");
    assert_eq!(no_dbc.code(), Code::FailedPrecondition);
    assert!(no_dbc.message().contains("没有 DBC"));
    drop(without_dbc);

    let idle_args = boot::Args::parse_from(["openaped", "--dbc", DBC, "--a2l", A2L]);
    let idle = OpenApeService::new(
        boot::build_state(&idle_args, Arc::new(Metrics::new()))
            .await
            .expect("装载"),
    );
    let not_connected = idle
        .stream_values(Request::new(p::MixedRequest::default()))
        .await
        .expect_err("未连接时不能订阅");
    assert_eq!(not_connected.code(), Code::FailedPrecondition);
    assert!(not_connected.message().contains("尚未连接"));
    drop(idle);
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test]
async fn dbc_only_does_not_invent_a_calibration_target() {
    let args = boot::Args::parse_from(["openaped", "--dbc", DBC]);
    let s = OpenApeService::new(
        boot::build_state(&args, Arc::new(Metrics::new()))
            .await
            .expect("装载"),
    );
    let empty = || Request::new(p::Empty {});
    assert!(
        s.list_measurements(empty())
            .await
            .expect("目录")
            .into_inner()
            .items
            .iter()
            .any(|v| v.id == ID)
    );
    assert!(
        s.list_characteristics(empty())
            .await
            .expect("标定量")
            .into_inner()
            .items
            .is_empty()
    );
    assert!(s.stream_mixed(selected(ID)).await.is_err());
}
