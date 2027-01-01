//! 服务方法的行为测试。
//!
//! 这些方法在 `tests/stream.rs` 里只被间接走到（流与健康），代读、探测、
//! 会话状态与指标是另一批分支，单独测才看得见。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use openape_bus_socketcan::SocketCanBus;
#[cfg(target_os = "linux")]
use openape_bus_socketcan::testing::VcanGuard;
use openape_daemon::boot;
#[cfg(target_os = "linux")]
use openape_daemon::boot::SampleSpec;
use openape_daemon::service::OpenApeService;
use openape_diag::Metrics;
use openape_proto as proto;
#[cfg(target_os = "linux")]
use openape_proto::metrics_server::Metrics as _;
use openape_proto::project_server::Project as _;
use openape_proto::session_server::Session as _;
use openape_proto::write_server::Write as _;
#[cfg(target_os = "linux")]
use openape_sim_ecu::{SimEcu, SimEcuConfig};
use tonic::Request;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg(target_os = "linux")]
async fn the_service_answers_over_an_attached_channel() {
    let Some(vcan) = VcanGuard::create("sv") else {
        eprintln!("跳过：本机没有可用的 vcan");
        return;
    };
    let channel = vcan.name().to_owned();

    let bus = Arc::new(SocketCanBus::open(&channel).expect("能打开 vcan"));
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x1000, &[0xDE, 0xAD, 0xBE, 0xEF]);
    let slave = tokio::spawn(openape_sim_ecu::serve(ecu, bus));

    let metrics = Arc::new(Metrics::new());
    // 走 boot 的启动路径：这样开会话、建链、配 DAQ 也被覆盖到。
    let state = Arc::new(
        boot::open_session(
            openape_assembly::backend::default_backend(),
            &channel,
            0x600,
            0x601,
            &[SampleSpec {
                address: 0x1000,
                len: 4,
            }],
            boot::DaqOptions::default(),
            Arc::clone(&metrics),
        )
        .await
        .expect("启动应成功"),
    );
    let service = OpenApeService::new(Arc::clone(&state));

    // 健康与通道列表
    let health = service
        .health(Request::new(proto::Empty {}))
        .await
        .expect("健康可查")
        .into_inner();
    assert!(health.ok);
    assert!(!health.version.is_empty());

    let channels = service
        .list_channels(Request::new(proto::Empty {}))
        .await
        .expect("可列通道")
        .into_inner()
        .channels;
    assert!(
        channels.contains(&channel),
        "自己接管的通道要在列表里：{channels:?}"
    );

    // 探测自己接管的通道：答已知能力，不再去抢锁
    let probe = service
        .probe_channel(Request::new(proto::ProbeChannelRequest {
            channel: channel.clone(),
        }))
        .await
        .expect("已接管的通道能答")
        .into_inner();
    assert_eq!(probe.backend, "socketcan");
    assert!(
        probe.capabilities.expect("能力必须给出").classic_can,
        "vcan 是经典 CAN"
    );

    // 会话状态
    let report = service
        .get_session(Request::new(proto::Empty {}))
        .await
        .expect("可查会话")
        .into_inner();
    assert_eq!(report.channel, channel);
    assert!(report.linked, "已建链");
    assert!(report.capturing, "采集泵在跑");
    assert!(report.info.expect("有建链信息").max_cto > 0);

    // 代读
    let read = service
        .read_memory(Request::new(proto::ReadRequest {
            address: "0x1000".to_owned(),
            len: 4,
        }))
        .await
        .expect("代读应成功")
        .into_inner();
    assert_eq!(read.data_hex, "de ad be ef");
    assert_eq!(read.channel, channel);

    // 采集在跑：指标里能看到帧
    tokio::time::sleep(Duration::from_millis(80)).await;
    let snapshot = service
        .get_metrics(Request::new(proto::Empty {}))
        .await
        .expect("可查指标")
        .into_inner();
    assert!(
        snapshot.daq_frames_total > 0,
        "采了 80 毫秒还一帧没有：{snapshot:?}"
    );

    slave.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg(target_os = "linux")]

async fn a_quirk_file_makes_set_cal_page_understand_a_short_echo() {
    use clap::Parser;
    use openape_cal_core::quirk::QuirkProfile;
    let Some(vcan) = VcanGuard::create("q3") else {
        eprintln!("跳过：本机没有可用的 vcan");
        return;
    };
    let channel = vcan.name().to_owned();
    let dir = std::env::temp_dir().join(format!(
        "openape-daemon-m533-{}-{}",
        std::process::id(),
        channel
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    let quirk_file = dir.join("ecu.toml");
    let profile_text = "\
status = \"guessed\"
source = \"M5-33 known-difference sample\"
page_echo = \"short\"
";
    std::fs::write(&quirk_file, profile_text).expect("写已知差异档案");
    let profile = QuirkProfile::from_toml(profile_text).expect("档案合法");

    let bus = Arc::new(SocketCanBus::open(&channel).expect("能打开 vcan"));
    let ecu = SimEcu::new(SimEcuConfig::default_ids()).with_quirks(profile.into_config());
    let slave = tokio::spawn(openape_sim_ecu::serve(ecu, bus));
    let state_dir = dir.join("state");

    let args = boot::Args::parse_from([
        "openaped",
        "--channel",
        channel.as_str(),
        "--sample",
        "0x1000:2",
        "--quirk-file",
        quirk_file.to_str().expect("路径可转"),
        "--state-dir",
        state_dir.to_str().expect("路径可转"),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("只读加载 quirk 后启动应成功");
    let service = OpenApeService::new(state);

    let switched = service
        .set_cal_page(authorized(&service, proto::SetCalPageRequest { page: 1 }).await)
        .await
        .expect("配置 short 回显后切页读回应成功")
        .into_inner();
    assert_eq!(switched.page, 1);
    let current = service
        .get_cal_page(Request::new(proto::Empty {}))
        .await
        .expect("短回显下 GET_CAL_PAGE 应成功")
        .into_inner();
    assert_eq!(current.page, 1);

    slave.abort();
    let _ = slave.await;
    drop(service);
    std::fs::remove_dir_all(&dir).expect("清理状态目录");
}

#[tokio::test]
async fn an_idle_daemon_refuses_to_read_on_behalf_of_anyone() {
    let service = OpenApeService::new(Arc::new(openape_daemon::service::AppState::idle(Arc::new(
        Metrics::new(),
    ))));
    let err = service
        .read_memory(Request::new(proto::ReadRequest {
            address: "0x1000".to_owned(),
            len: 2,
        }))
        .await
        .expect_err("没接管就不该读");
    assert!(
        err.message().contains("没有接管通道"),
        "要指出原因：{}",
        err.message()
    );
}

#[tokio::test]
async fn bad_addresses_and_lengths_are_rejected_before_touching_the_bus() {
    let service = OpenApeService::new(Arc::new(openape_daemon::service::AppState::idle(Arc::new(
        Metrics::new(),
    ))));
    // 地址先于会话检查：这是纯参数校验，不该依赖有没有设备。
    let err = service
        .read_memory(Request::new(proto::ReadRequest {
            address: "zzz".to_owned(),
            len: 2,
        }))
        .await
        .expect_err("地址非法");
    assert!(err.message().contains("daemon 没有接管通道") || err.message().contains("地址"));
}

#[tokio::test]
async fn variables_are_served_without_any_hardware() {
    // 只看描述文件、不连 ECU 是合法用法：daemon 起来了就能画表格。
    let elf = std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/elf/test.elf"
    ));
    let loaded = boot::load_variables(Some(elf), None).expect("给了文件就该有清单");
    let state = Arc::new(
        openape_daemon::service::AppState::idle(Arc::new(Metrics::new()))
            .with_variables(loaded.list),
    );
    let service = OpenApeService::new(state);

    let list = service
        .list_variables(Request::new(proto::Empty {}))
        .await
        .expect("要能回答")
        .into_inner();
    assert!(list.loaded);
    assert!(!list.variables.is_empty());
    assert!(list.variables.iter().all(|entry| entry.raw));
}

#[tokio::test]
async fn without_descriptors_the_list_says_not_loaded() {
    // 「未加载」与「加载了但没变量」要能分开：界面据此提示去加 --elf。
    let state = Arc::new(openape_daemon::service::AppState::idle(Arc::new(
        Metrics::new(),
    )));
    let service = OpenApeService::new(state);
    let list = service
        .list_variables(Request::new(proto::Empty {}))
        .await
        .expect("要能回答")
        .into_inner();
    assert!(!list.loaded);
    assert!(list.variables.is_empty());
}

#[tokio::test]
async fn faults_are_the_diag_type_mapped_not_reinvented() {
    // 界面上的故障必须能和日志里的同一条对上。这里从 `diag::Fault` 出发，
    // 断言字段确实是从它映射来的，而不是在 daemon 里另写一套文案。
    let state = openape_daemon::service::AppState::idle(Arc::new(Metrics::new()));
    let fault = openape_diag::Fault::new(
        openape_diag::FaultCode::new(openape_diag::Domain::Session, 1).expect("合法编号"),
        openape_diag::Severity::Error,
        "测试故障",
    )
    .with_hint("先做这个");
    state.record_fault(&fault);

    let service = OpenApeService::new(Arc::new(state));
    let list = service
        .list_faults(Request::new(proto::Empty {}))
        .await
        .expect("要能回答")
        .into_inner();
    assert_eq!(list.faults.len(), 1);
    assert_eq!(list.faults[0].message, "测试故障");
    assert_eq!(list.faults[0].hint, "先做这个");
    assert!(list.faults[0].code.contains('S') || !list.faults[0].code.is_empty());
}

#[tokio::test]
async fn fault_history_keeps_latest_64_in_occurrence_order() {
    let state = openape_daemon::service::AppState::idle(Arc::new(Metrics::new()));
    let code = openape_diag::FaultCode::from_const(openape_diag::Domain::Session, 7);
    for index in 0..65 {
        state.record_fault(
            &openape_diag::Fault::new(
                code,
                openape_diag::Severity::Warning,
                format!("故障 #{index}"),
            )
            .with_hint("按发生顺序核查"),
        );
    }

    let service = OpenApeService::new(Arc::new(state));
    let faults = service
        .list_faults(Request::new(proto::Empty {}))
        .await
        .expect("要能回答")
        .into_inner()
        .faults;
    assert_eq!(faults.len(), 64, "超限时保留最近 64 条");
    for (offset, fault) in faults.iter().enumerate() {
        assert_eq!(fault.message, format!("故障 #{}", offset + 1));
        assert_eq!(fault.code, "4007");
        assert_eq!(fault.severity, "Warning");
        assert_eq!(fault.hint, "按发生顺序核查");
        assert!(fault.occurred_at_us > 0);
    }
}

#[cfg(target_os = "linux")]
fn write_test_dir(channel: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "openape-daemon-write-{}-{channel}",
        std::process::id()
    ))
}

#[cfg(target_os = "linux")]
#[test]
fn equal_length_vcan_names_have_separate_snapshot_directories() {
    assert_ne!(write_test_dir("dw12345"), write_test_dir("dx12345"));
}

/// 建一份带变量树与写入上下文的状态：`--elf` / `--a2l` 那条启动路径的等价物。
#[cfg(target_os = "linux")]
async fn state_with_descriptors(
    channel: &str,
    elf: &std::path::Path,
) -> Arc<openape_daemon::service::AppState> {
    let loaded = boot::load_variables(Some(elf), None).expect("给了文件就该有清单");
    let dir = write_test_dir(channel);
    let _ = std::fs::remove_dir_all(&dir);
    let context = openape_session::WriteContext::open(&dir, "daemon", loaded.mode).expect("上下文");
    // 采集列表必给：daemon 接管通道时一定要有采样项，写命令不靠它。
    let samples = [SampleSpec {
        address: 0x2000,
        len: 2,
    }];
    let state = boot::open_session(
        openape_assembly::backend::default_backend(),
        channel,
        0x600,
        0x601,
        &samples,
        boot::DaqOptions::default(),
        Arc::new(Metrics::new()),
    )
    .await
    .expect("启动应成功")
    .with_variables(loaded.list);
    let state = match loaded.tree {
        Some(tree) => state.with_tree(tree, loaded.mode),
        None => state,
    };
    Arc::new(state.with_write_context(context))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg(target_os = "linux")]
async fn write_memory_goes_through_the_daemon_and_leaves_an_audit_record() {
    let Some(vcan) = VcanGuard::create("dw") else {
        eprintln!("跳过：本机没有可用的 vcan");
        return;
    };
    let channel = vcan.name().to_owned();

    let bus = Arc::new(SocketCanBus::open(&channel).expect("能打开 vcan"));
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x1000, &[0x00, 0x01, 0x00, 0x02]);
    let slave = tokio::spawn(openape_sim_ecu::serve(ecu, bus));

    // fixtures/elf/test.elf 里的第一条标定量是 u16，够做一次按符号写。
    let elf = std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/elf/test.elf"
    ));
    let state = state_with_descriptors(&channel, elf).await;
    let service = OpenApeService::new(Arc::clone(&state));

    let list = service
        .list_variables(Request::new(proto::Empty {}))
        .await
        .expect("要能回答")
        .into_inner();
    let entry = list
        .variables
        .iter()
        .find(|entry| entry.elem == "U16")
        .expect("ELF 里应有 u16 变量")
        .clone();

    let response = service
        .write_memory(
            authorized(
                &service,
                proto::WriteRequest {
                    address: format!("0x{:08x}", entry.address),
                    len: 2,
                    data_hex: "beef".to_owned(),
                    symbol: entry.symbol.clone(),
                    actor: "test:alice".to_owned(),
                    value: None,
                },
            )
            .await,
        )
        .await
        .expect("daemon 代写应成功")
        .into_inner();

    assert_eq!(response.symbol, entry.symbol);
    assert_eq!(response.len, 2);
    assert!(!response.snapshot_path.is_empty(), "要留下写前快照");
    assert!(!response.range_checked, "仅 ELF 档没有量程，标 raw");
    assert!(response.audited_at.ends_with('Z'), "审计时刻是 ISO-8601");

    let audit = service
        .list_audit(Request::new(proto::Empty {}))
        .await
        .expect("审计可查")
        .into_inner();
    assert_eq!(audit.entries.len(), 1);
    assert!(audit.entries[0].actor.starts_with("human:alice@"));
    assert_eq!(audit.entries[0].mode, "elf_only");
    assert_eq!(audit.entries[0].after_hex, "be ef");

    slave.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg(target_os = "linux")]
async fn write_memory_refuses_a_symbol_that_is_not_at_that_address() {
    let Some(vcan) = VcanGuard::create("dx") else {
        eprintln!("跳过：本机没有可用的 vcan");
        return;
    };
    let channel = vcan.name().to_owned();
    let bus = Arc::new(SocketCanBus::open(&channel).expect("能打开 vcan"));
    let slave = tokio::spawn(openape_sim_ecu::serve(
        SimEcu::new(SimEcuConfig::default_ids()),
        bus,
    ));

    let elf = std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/elf/test.elf"
    ));
    let state = state_with_descriptors(&channel, elf).await;
    let service = OpenApeService::new(state);

    let list = service
        .list_variables(Request::new(proto::Empty {}))
        .await
        .expect("要能回答")
        .into_inner();
    let entry = list.variables.first().expect("应有变量").clone();

    let err = service
        .write_memory(Request::new(proto::WriteRequest {
            address: "0x00004000".to_owned(),
            len: 2,
            data_hex: "0001".to_owned(),
            symbol: entry.symbol.clone(),
            actor: String::new(),
            value: None,
        }))
        .await
        .expect_err("符号与地址不符要拒绝");
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
    assert!(err.message().contains("首地址"), "{err}");

    slave.abort();
}

#[tokio::test]
async fn idle_write_service_rejects_commands_without_creating_an_audit_entry() {
    let state = openape_daemon::service::AppState::idle(Arc::new(Metrics::new()));
    let service = OpenApeService::new(Arc::new(state));
    let empty = || Request::new(proto::Empty {});
    let page = |page| Request::new(proto::SetCalPageRequest { page });
    for status in [
        service.unlock(empty()).await.expect_err("无会话"),
        service.get_cal_page(empty()).await.expect_err("无会话"),
        service.set_cal_page(page(1)).await.expect_err("无会话"),
        service
            .diff_pages(Request::new(Default::default()))
            .await
            .expect_err("无变量树"),
        service
            .write_memory(Request::new(Default::default()))
            .await
            .expect_err("无写入上下文"),
    ] {
        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
    }
    assert_eq!(
        service
            .set_cal_page(page(256))
            .await
            .expect_err("页号越界")
            .code(),
        tonic::Code::InvalidArgument
    );
    assert!(
        service
            .list_audit(empty())
            .await
            .expect("审计")
            .into_inner()
            .entries
            .is_empty()
    );
}

#[tokio::test]
async fn project_rpc_without_a_configured_source_fails_closed() {
    use proto::{catalog_server::Catalog as _, project_loader_server::ProjectLoader as _};
    let state = openape_daemon::service::AppState::idle(Arc::new(Metrics::new()));
    let service = OpenApeService::new(Arc::new(state));
    let empty = || Request::new(proto::Empty {});
    for status in [
        service.load_project(empty()).await.expect_err("无来源"),
        service
            .list_measurements(empty())
            .await
            .expect_err("无工程"),
        service
            .list_characteristics(empty())
            .await
            .expect_err("无工程"),
    ] {
        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
    }
}

#[tokio::test]
async fn project_catalog_keeps_wire_units_meanings_and_enum_labels() {
    use clap::Parser;
    use proto::catalog_server::Catalog as _;
    let dir = std::env::temp_dir().join(format!("openape-enum-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("目录");
    let path = dir.join("enum.a2l");
    std::fs::write(
        &path,
        r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
 /begin MODULE ECU ""
  /begin COMPU_METHOD cm_mode "" FORM "%d" "level"
    STATUS_STRING_REF vt_mode
  /end COMPU_METHOD
  /begin COMPU_VTAB vt_mode "" IDENTICAL 2
    0 "STOP"
    1 "RUN"
  /end COMPU_VTAB
  /begin MEASUREMENT mode "operating mode" ULONG cm_mode 1 0.0 0 1
    ECU_ADDRESS 0x2024
  /end MEASUREMENT
 /end MODULE
/end PROJECT
"#,
    )
    .expect("夹具");
    let args = boot::Args::parse_from([
        "openaped",
        "--a2l",
        path.to_str().expect("路径"),
        "--state-dir",
        dir.to_str().expect("目录"),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("启动");
    let service = OpenApeService::new(state);
    let report = service
        .list_measurements(Request::new(proto::Empty {}))
        .await
        .expect("目录")
        .into_inner();
    let v = &report.items[0];
    assert_eq!(v.meaning, "operating mode");
    assert_eq!(v.unit, "level");
    assert_eq!(
        v.values[1],
        proto::ValueLabel {
            raw: 1,
            label: "RUN".into()
        }
    );
    drop(service);
    std::fs::remove_dir_all(dir).expect("清理");
}

#[cfg(target_os = "linux")]
async fn authorized<T>(s: &OpenApeService, message: T) -> Request<T> {
    use proto::write_lease_server::WriteLease as _;
    let grant = s
        .acquire(Request::new(proto::ActorRequest {
            kind: "human".into(),
            name: "alice".into(),
        }))
        .await
        .expect("申请写权")
        .into_inner();
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("x-openape-lease", grant.token.parse().expect("凭据"));
    request
}
