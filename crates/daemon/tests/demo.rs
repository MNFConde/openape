//! M5-23 验收：无硬件、无 vcan、无 root 的 `--demo` 端到端路径。

#![allow(clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use openape_daemon::boot::{self, Args};
use openape_daemon::service::OpenApeService;
use openape_diag::Metrics;
use openape_proto as proto;
use openape_proto::catalog_server::Catalog as _;
use openape_proto::configuration_server::Configuration as _;
use openape_proto::project_loader_server::ProjectLoader as _;
use openape_proto::project_server::Project as _;
use openape_proto::session_server::Session as _;
use openape_proto::write_server::Write as _;
use tonic::Request;

fn demo_args(name: &str) -> (Args, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "openape-demo-{}-{}-{name}",
        std::process::id(),
        std::thread::current().name().unwrap_or("worker")
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    let args = Args::parse_from([
        "openaped",
        "--demo",
        "--listen",
        "127.0.0.1:0",
        "--state-dir",
        dir.to_str().expect("路径可转"),
    ]);
    (args, dir)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo_loads_the_fixture_project_and_streams_a_moving_curve() {
    let (args, _dir) = demo_args("stream");
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("演示模式不依赖硬件、vcan 或 root");

    assert_eq!(state.link().await.channel(), Some("demo"));
    assert!(state.link().await.info().is_some(), "演示会话已完成建链");
    assert!(state.tree().is_some(), "示例工程已装载");

    let list = state.variables().expect("示例变量清单已装载");
    assert!(list.loaded);
    assert!(
        list.variables
            .iter()
            .any(|entry| entry.symbol == "cal_kp" && entry.address == 0x2090),
        "示例标定量要与假标定页地址对齐"
    );
    assert!(
        list.variables
            .iter()
            .any(|entry| entry.symbol == "obs_flags" && entry.address == 0x403C),
        "示例观测量要与合成曲线地址对齐"
    );

    let link = state.link().await;
    let capture = link.capture().expect("演示模式自动开始采集");
    let mut reader = capture.stream().subscribe();
    let mut samples = Vec::new();
    for _ in 0..8 {
        let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("两秒内应有下一条样本")
            .expect("样本流未关闭");
        samples.push(sample);
    }

    for sample in &samples {
        assert_eq!(sample.pid, 0);
        assert_eq!(sample.payload.len(), 6, "obs_flags 2 字节 + obs_rpm 4 字节");
    }
    let flags: Vec<u16> = samples
        .iter()
        .map(|sample| u16::from_le_bytes([sample.payload[0], sample.payload[1]]))
        .collect();
    assert!(
        flags.windows(2).any(|pair| pair[0] != pair[1]),
        "连续采样窗口里的曲线值应发生变化：{flags:?}"
    );
    assert!(
        samples
            .windows(2)
            .all(|pair| pair[1].timestamp_us > pair[0].timestamp_us),
        "样本时间戳应逐条递增"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo_project_catalog_and_configuration_use_existing_services() {
    let (args, _dir) = demo_args("project");
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("演示模式可装配");
    let service = OpenApeService::new(state);
    let empty = || Request::new(proto::Empty {});

    let loaded = service
        .load_project(empty())
        .await
        .expect("演示工程可由 ProjectLoader 重新装载")
        .into_inner();
    assert!(loaded.loaded);
    assert!(!loaded.variables.is_empty());

    let characteristics = service
        .list_characteristics(empty())
        .await
        .expect("可列示例标定量")
        .into_inner();
    let kp = characteristics
        .items
        .iter()
        .find(|item| item.name == "cal_kp")
        .expect("示例工程含 cal_kp");
    assert_eq!(kp.address, "0x00002090");
    assert_eq!(kp.data_type, "f32");

    let measurements = service
        .list_measurements(empty())
        .await
        .expect("可列示例观测量")
        .into_inner();
    assert!(
        measurements
            .items
            .iter()
            .any(|item| item.name == "obs_flags"),
        "示例工程含合成曲线 obs_flags"
    );

    let config = service
        .get_config(empty())
        .await
        .expect("演示模式可回读有效配置")
        .into_inner();
    assert_eq!(config.backend, "udp");
    assert_eq!(config.channel, "demo");
    assert_eq!(config.tx_id, 0x600);
    assert_eq!(config.rx_id, 0x601);

    let err = service
        .set_config(Request::new(proto::ConfigDocument {
            toml: "schema_version = 1\n".to_owned(),
        }))
        .await
        .expect_err("演示连接固定，不能被运行时配置替换");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(
        service
            .get_config(empty())
            .await
            .expect("拒绝后仍可回读")
            .into_inner(),
        config,
        "拒绝替换后有效配置保持不变"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo_calibration_write_reads_back_through_the_service() {
    let (args, dir) = demo_args("write");
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("演示模式可装配");
    let service = OpenApeService::new(state);

    use proto::{adapter_config_server::AdapterConfig as _, adapter_server::Adapter as _};
    let empty = || Request::new(proto::Empty {});
    let caps = service
        .query_capabilities(empty())
        .await
        .expect("虚拟总线能力")
        .into_inner();
    assert_eq!(caps.active_source, "xcp-udp");
    assert!(caps.sources.iter().any(|s| s.active
        && s.source_id == caps.active_source
        && s.capabilities.iter().any(|v| v == "dto_stream")));
    let config = service
        .effective(empty())
        .await
        .expect("有效配置")
        .into_inner();
    assert!(!config.digest.is_empty());
    assert_eq!(
        service
            .export(empty())
            .await
            .expect("导出配置")
            .into_inner()
            .toml,
        config.toml
    );
    let list = service
        .list_variables(Request::new(proto::Empty {}))
        .await
        .expect("可列示例工程")
        .into_inner();
    let target = list
        .variables
        .iter()
        .find(|entry| entry.symbol == "cal_kp")
        .expect("示例工程含 cal_kp");
    let address = format!("0x{:08x}", target.address);

    let before = service
        .read_memory(Request::new(proto::ReadRequest {
            address: address.clone(),
            len: 4,
        }))
        .await
        .expect("可读假标定页")
        .into_inner();
    assert_eq!(before.data_hex, "00 00 c0 3f", "初始值为 1.5f32（小端）");

    let request = signed(
        &service,
        proto::WriteRequest {
            address: address.clone(),
            symbol: "cal_kp".to_owned(),
            value: Some(2.5),
            ..Default::default()
        },
    )
    .await;
    let mut restore = Request::new(proto::WriteRequest {
        value: Some(1.5),
        ..request.get_ref().clone()
    });
    *restore.metadata_mut() = request.metadata().clone();
    let written = service
        .write_memory(request)
        .await
        .expect("模拟写入")
        .into_inner();
    assert_eq!(written.before_hex, before.data_hex);
    assert_eq!(written.after_hex, "00 00 20 40", "2.5f32（小端）");

    let after = service
        .read_memory(Request::new(proto::ReadRequest {
            address: format!("0x{:08x}", target.address),
            len: 4,
        }))
        .await
        .expect("写后可读回")
        .into_inner();
    assert_eq!(after.data_hex, written.after_hex, "读回须与写入一致");
    let restored = service
        .write_memory(restore)
        .await
        .expect("恢复原值")
        .into_inner();
    assert_eq!(restored.before_hex, after.data_hex);
    assert_eq!(restored.after_hex, before.data_hex);
    let check = service
        .read_memory(Request::new(proto::ReadRequest { address, len: 4 }))
        .await
        .expect("独立读回")
        .into_inner();
    assert_eq!(check.data_hex, before.data_hex);
    let audits = service
        .list_audit(empty())
        .await
        .expect("审计")
        .into_inner()
        .entries
        .len();
    assert_eq!(audits, 2);
    drop(service);
    std::fs::remove_dir_all(&dir).expect("清理演示夹具");
    println!(
        "OPENAPE_RECOVERY {}",
        serde_json::json!({
            "before": before.data_hex, "written": after.data_hex,
            "restored": check.data_hex, "audits": audits,
        })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo_curve_calibration_can_be_written_and_read_back() {
    let (args, _dir) = demo_args("curve-write");
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("演示模式可装配");
    let service = OpenApeService::new(state);

    let list = service
        .list_variables(Request::new(proto::Empty {}))
        .await
        .expect("可列示例工程")
        .into_inner();
    let target = list
        .variables
        .iter()
        .find(|entry| entry.symbol == "cal_axis_x")
        .expect("示例工程含曲线标定量 cal_axis_x");
    assert_eq!(target.elem, "F32");
    assert_eq!(target.dims, vec![3], "cal_axis_x 应是三元素曲线");
    let address = format!("0x{:08x}", target.address);

    let before = service
        .read_memory(Request::new(proto::ReadRequest {
            address: address.clone(),
            len: 12,
        }))
        .await
        .expect("可读假标定页里的曲线")
        .into_inner();
    assert_eq!(
        before.data_hex, "00 00 00 00 00 00 00 3f 00 00 80 3f",
        "初始曲线为 0.0、0.5、1.0f32（小端）"
    );

    let written = service
        .write_memory(
            signed(
                &service,
                proto::WriteRequest {
                    address,
                    len: 12,
                    data_hex: "0000803e 0000403f 0000a03f".to_owned(),
                    symbol: "cal_axis_x".to_owned(),
                    actor: "demo-test".to_owned(),
                    value: None,
                },
            )
            .await,
        )
        .await
        .expect("按原始字节写曲线应成功")
        .into_inner();
    assert_eq!(
        written.after_hex, "00 00 80 3e 00 00 40 3f 00 00 a0 3f",
        "写后曲线应为 0.25、0.75、1.25f32（小端）"
    );

    let after = service
        .read_memory(Request::new(proto::ReadRequest {
            address: format!("0x{:08x}", target.address),
            len: 12,
        }))
        .await
        .expect("曲线写后可读回")
        .into_inner();
    assert_eq!(after.data_hex, written.after_hex, "曲线读回须与写入一致");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_demo_state_reclaims_the_capture_task() {
    let (args, _dir) = demo_args("drop");
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("演示模式可装配");
    let mut reader = state
        .link()
        .await
        .capture()
        .expect("演示采集在跑")
        .stream()
        .subscribe();
    tokio::time::timeout(Duration::from_secs(2), reader.recv())
        .await
        .expect("采集应已出样")
        .expect("样本流未关闭");

    drop(state);
    tokio::time::timeout(Duration::from_secs(2), async {
        while reader.recv().await.is_some() {}
    })
    .await
    .expect("释放状态后采集流应在宽限期内关闭");
}

async fn signed(s: &OpenApeService, write: proto::WriteRequest) -> Request<proto::WriteRequest> {
    use proto::write_lease_server::WriteLease as _;
    let grant = s
        .acquire(Request::new(proto::ActorRequest {
            kind: "human".into(),
            name: "demo".into(),
        }))
        .await
        .expect("申请写权")
        .into_inner();
    let mut req = Request::new(write);
    req.metadata_mut()
        .insert("x-openape-lease", grant.token.parse().expect("凭据"));
    req
}

#[tokio::test]
async fn demo_can_restart_its_private_loopback_after_disconnect() {
    use proto::control_server::Control as _;
    let (args, dir) = demo_args("restart");
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("演示");
    let service = OpenApeService::new(state);
    let empty = || Request::new(proto::Empty {});
    service.disconnect(empty()).await.expect("断开");
    let report = service
        .connect_ecu(empty())
        .await
        .expect("重连")
        .into_inner();
    assert!(report.linked && report.capturing);
    assert_eq!(report.channel, "demo");
    service.disconnect(empty()).await.expect("收尾");
    drop(service);
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test]
async fn editor_prepares_scalars_curves_and_maps_before_one_verified_batch() {
    use proto::{
        calibration_server::Calibration as _, calibration_view_server::CalibrationView as _,
    };
    let (args, dir) = demo_args("editor");
    let s = OpenApeService::new(
        boot::build_state(&args, Arc::new(Metrics::new()))
            .await
            .expect("演示"),
    );
    let auth = signed(&s, Default::default()).await;
    fn request<T>(auth: &Request<proto::WriteRequest>, value: T) -> Request<T> {
        let mut req = Request::new(value);
        *req.metadata_mut() = auth.metadata().clone();
        req
    }
    let symbol = |name: &str| proto::CalibrationSymbol {
        symbol: name.into(),
    };
    assert!(s.read_values(Request::new(symbol("cal_kp"))).await.is_err());
    assert!(
        s.read_values(request(&auth, symbol("obs_flags")))
            .await
            .is_err()
    );
    let mut writes = vec![];
    let mut expected = vec![];
    for (name, n) in [
        ("cal_kp", 1),
        ("cal_axis_x", 3),
        ("cal_map", 12),
        ("cal_mode", 1),
    ] {
        let original = s
            .read_values(request(&auth, symbol(name)))
            .await
            .expect("按工程读")
            .into_inner();
        assert_eq!(original.values.len(), n);
        let mut draft = original.clone();
        if name == "cal_kp" {
            assert_eq!(draft.values, [1.5]);
        }
        for bad in [f64::NAN, f64::INFINITY, 2e9] {
            draft.values[n - 1] = bad;
            assert!(s.prepare(request(&auth, draft.clone())).await.is_err());
        }
        if name == "cal_mode" {
            draft.values[0] = 1.25;
            assert!(s.prepare(request(&auth, draft.clone())).await.is_err());
        }
        draft.values.pop();
        assert!(s.prepare(request(&auth, draft.clone())).await.is_err());
        draft.values = (0..n).map(|i| i as f64 + 2.).collect();
        let write = s
            .prepare(request(&auth, draft.clone()))
            .await
            .expect("整项预检")
            .into_inner();
        assert_eq!(
            original,
            s.read_values(request(&auth, symbol(name)))
                .await
                .expect("准备未写入")
                .into_inner()
        );
        writes.push(write);
        expected.push(draft);
    }
    let result = s
        .write_batch(request(&auth, proto::BatchWriteRequest { writes }))
        .await
        .expect("写批次");
    let at = result
        .metadata()
        .get(proto::READBACK_US_HEADER)
        .expect("回读时间")
        .to_str()
        .expect("微秒文本")
        .parse::<u64>()
        .expect("微秒");
    assert!(at > 0);
    let result = result.into_inner();
    assert!(result.committed, "{}", result.failure);
    assert_eq!(result.written.len(), 4);
    assert!(result.unrestored.is_empty());
    for item in expected {
        let read = s
            .read_values(request(&auth, symbol(&item.symbol)))
            .await
            .expect("核对回读")
            .into_inner();
        assert_eq!(item, read);
    }
    drop(s);
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_keeps_past_audit_without_replaying_its_write() {
    let (args, dir) = demo_args("recovery-restart");
    let address = "0x00002090".to_owned();
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("首次启动演示 daemon");
    let service = OpenApeService::new(state.clone());

    let written = service
        .write_memory(
            signed(
                &service,
                proto::WriteRequest {
                    address: address.clone(),
                    len: 0,
                    data_hex: String::new(),
                    symbol: "cal_kp".to_owned(),
                    actor: "recovery-test".to_owned(),
                    value: Some(2.5),
                },
            )
            .await,
        )
        .await
        .expect("写入模拟 ECU")
        .into_inner();
    assert_eq!(written.after_hex, "00 00 20 40");
    let audit_before = service
        .list_audit(Request::new(proto::Empty {}))
        .await
        .expect("读取首次审计")
        .into_inner()
        .entries;
    assert_eq!(audit_before.len(), 1, "首次写入应留下一份审计");

    // 不释放写权、不断开设备，仅丢弃内存状态。真实进程强杀另见 runtime_e2e。
    drop(service);
    drop(state);
    let restarted_state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("以同一状态目录重新启动演示 daemon");
    let restarted = OpenApeService::new(restarted_state.clone());

    let value = restarted
        .read_memory(Request::new(proto::ReadRequest { address, len: 4 }))
        .await
        .expect("重启后读取模拟 ECU")
        .into_inner();
    assert_eq!(
        value.data_hex, "00 00 c0 3f",
        "重启后的 ECU 应保持初始值，不能重放历史写"
    );
    let audit_after = restarted
        .list_audit(Request::new(proto::Empty {}))
        .await
        .expect("重启后读取审计")
        .into_inner()
        .entries;
    assert_eq!(
        audit_after, audit_before,
        "历史审计应原样保留，重启不能为此再执行或追加写记录"
    );

    drop(restarted);
    drop(restarted_state);
    std::fs::remove_dir_all(dir).expect("清理");
}

#[test]
fn corrupt_startup_config_is_rejected_instead_of_falling_back_to_defaults() {
    let dir = std::env::temp_dir().join(format!(
        "openape-daemon-m8-02-{}-config",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    let path = dir.join("broken.toml");
    std::fs::write(&path, "schema_version = 1\nchannel = [").expect("写损坏配置");
    let path_text = path.to_str().expect("路径可转");
    let args = Args::parse_from(["openaped", "--config", path_text]);

    let fault = match args.boot_config() {
        Ok(config) => panic!("损坏配置不得静默回退默认值：{config:?}"),
        Err(fault) => fault,
    };
    assert!(fault.message().contains("第 2 行"), "{fault}");
    assert!(fault.message().contains("语法错误"), "{fault}");

    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_hundred_demo_reconnects_close_the_previous_stream() {
    use proto::control_server::Control as _;
    let (args, dir) = demo_args("reconnect-100");
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("演示");
    let service = OpenApeService::new(state.clone());
    let empty = || Request::new(proto::Empty {});
    for round in 1..=100 {
        let step = async {
            let mut old = state
                .link()
                .await
                .capture()
                .expect("已采集")
                .stream()
                .subscribe();
            old.recv().await.expect("断开前出样");
            let stopped = service
                .disconnect(empty())
                .await
                .expect("断开")
                .into_inner();
            assert!(!stopped.linked && !stopped.capturing);
            while old.recv().await.is_some() {}
            let next = service
                .connect_ecu(empty())
                .await
                .expect("重连")
                .into_inner();
            assert!(next.linked && next.capturing);
            assert_eq!(next.channel, "demo");
            let mut fresh = state
                .link()
                .await
                .capture()
                .expect("新采集")
                .stream()
                .subscribe();
            fresh.recv().await.expect("重连后出样");
            assert!(old.recv().await.is_none(), "旧会话不得复活");
        };
        assert!(
            tokio::time::timeout(Duration::from_secs(5), step)
                .await
                .is_ok(),
            "第 {round} 轮重连超时"
        );
    }
    service.disconnect(empty()).await.expect("最终断开");
    drop(service);
    drop(state);
    std::fs::remove_dir_all(dir).expect("回收演示目录");
}
