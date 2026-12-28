//! 标定事务回归：真实 UDP ECU、真实 gRPC、写权租约、切页和失败回滚。
#![allow(clippy::expect_used)]

use clap::Parser;
use openape_daemon::{boot, server};
use openape_diag::Metrics;
use openape_proto::{
    self as p, calibration_client::CalibrationClient, session_client::SessionClient,
    write_client::WriteClient, write_lease_client::WriteLeaseClient,
};
use openape_sim_ecu::{FaultPoint, ScenarioFault, SimEcu, SimEcuConfig, SimScenario};
use openape_xcp::eth::HeaderMode;
use openape_xcp_proto::{Command, CommandCode, ErrorCode, ExampleSeedKey};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::net::{TcpListener, UdpSocket};
use tokio::task::JoinHandle;
use tonic::{Code, Request, transport::Channel};

type Trace = Arc<Mutex<Vec<Command>>>;

struct Harness {
    url: String,
    dir: PathBuf,
    server: JoinHandle<()>,
    slave: JoinHandle<()>,
    trace: Trace,
}

impl Harness {
    async fn stop(self) {
        self.server.abort();
        self.slave.abort();
        let _ = self.server.await;
        let _ = self.slave.await;
        std::fs::remove_dir_all(self.dir).expect("清理临时目录");
    }
}

struct Clients {
    lease_a: WriteLeaseClient<Channel>,
    lease_b: WriteLeaseClient<Channel>,
    calibration_a: CalibrationClient<Channel>,
    calibration_b: CalibrationClient<Channel>,
    writer: WriteClient<Channel>,
    reader: SessionClient<Channel>,
}

async fn start(ecu: SimEcu, case: &str) -> Harness {
    start_with_samples(ecu, case, Vec::new()).await
}

async fn start_with_samples(ecu: SimEcu, case: &str, samples: Vec<boot::SampleSpec>) -> Harness {
    let socket = Arc::new(
        UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("模拟 ECU 绑端口"),
    );
    let endpoint = socket.local_addr().expect("模拟 ECU 地址").to_string();
    let trace = Arc::new(Mutex::new(Vec::new()));
    let slave_trace = Arc::clone(&trace);
    let slave = tokio::spawn(async move {
        serve_udp_recording(ecu, socket, slave_trace).await;
    });

    let dir =
        std::env::temp_dir().join(format!("openape-transaction-{}-{case}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let state_dir = dir.to_string_lossy().into_owned();
    let mut args = boot::Args::parse_from([
        "openaped",
        "--xcp-udp",
        endpoint.as_str(),
        "--state-dir",
        state_dir.as_str(),
    ]);
    args.samples = samples;
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("启动 daemon");
    let app = server::build_router(state, &dir.join("empty"));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("gRPC 绑端口");
    let url = format!("http://{}", listener.local_addr().expect("gRPC 监听地址"));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("gRPC 服务");
    });

    Harness {
        url,
        dir,
        server,
        slave,
        trace,
    }
}

async fn serve_udp_recording(mut ecu: SimEcu, socket: Arc<UdpSocket>, trace: Trace) {
    let mode = HeaderMode::Headerless;
    let mut buffer = vec![0u8; 4096];
    let mut counter = 0u16;
    loop {
        let (received, peer) = socket.recv_from(&mut buffer).await.expect("模拟 ECU 收包");
        let message = mode.unwrap(&buffer[..received]).expect("无头 UDP 载荷");
        if let Ok(command) = Command::decode(message) {
            trace.lock().expect("记录 XCP 命令").push(command);
        }
        let Some(response) = ecu.handle_scenario(message) else {
            continue;
        };
        counter = counter.wrapping_add(1);
        let packet = mode.wrap(&response.encode(), counter);
        socket.send_to(&packet, peer).await.expect("模拟 ECU 回包");
    }
}

async fn connect_clients(url: &str) -> Clients {
    let endpoint = url.to_owned();
    Clients {
        lease_a: WriteLeaseClient::connect(endpoint.clone())
            .await
            .expect("连接租约 A"),
        lease_b: WriteLeaseClient::connect(endpoint.clone())
            .await
            .expect("连接租约 B"),
        calibration_a: CalibrationClient::connect(endpoint.clone())
            .await
            .expect("连接事务 A"),
        calibration_b: CalibrationClient::connect(endpoint.clone())
            .await
            .expect("连接事务 B"),
        writer: WriteClient::connect(endpoint.clone())
            .await
            .expect("连接写服务"),
        reader: SessionClient::connect(endpoint).await.expect("连接读服务"),
    }
}

fn signed<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("x-openape-lease", token.parse().expect("写权令牌"));
    request
}

fn actor(kind: &str) -> p::ActorRequest {
    p::ActorRequest {
        kind: kind.into(),
        name: "same".into(),
    }
}

fn raw_write(address: &str, data_hex: &str) -> p::WriteRequest {
    p::WriteRequest {
        actor: "伪造".into(),
        address: address.into(),
        len: 2,
        data_hex: data_hex.into(),
        ..Default::default()
    }
}

fn batch(writes: Vec<p::WriteRequest>) -> p::BatchWriteRequest {
    p::BatchWriteRequest { writes }
}

fn compact_hex(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase()
}

fn contains_address(values: &[String], address: u32) -> bool {
    let needle = format!("{address:#010x}");
    values
        .iter()
        .any(|value| value.to_ascii_lowercase().contains(&needle))
}

fn downloads(trace: &Trace) -> Vec<(u32, Vec<u8>)> {
    let mut mta = 0;
    trace
        .lock()
        .expect("读取 XCP 轨迹")
        .iter()
        .filter_map(|command| match command {
            Command::SetMta { address, .. } => {
                mta = *address;
                None
            }
            Command::Download { data, .. } => Some((mta, data.clone())),
            Command::ShortDownload {
                address_extension,
                address,
                data,
                ..
            } => {
                assert_eq!(*address_extension, 0, "原始地址写要用绝对地址扩展");
                Some((*address, data.clone()))
            }
            _ => None,
        })
        .collect()
}

fn operation_index(operations: &[(u32, Vec<u8>)], address: u32, data: &[u8]) -> usize {
    operations
        .iter()
        .position(|(actual_address, actual_data)| {
            *actual_address == address && actual_data.as_slice() == data
        })
        .unwrap_or_else(|| panic!("轨迹里没有地址 {address:#010x} 的写入 {data:02x?}"))
}

async fn read_hex(reader: &mut SessionClient<Channel>, address: &str, len: u32) -> String {
    compact_hex(
        &reader
            .read_memory(Request::new(p::ReadRequest {
                address: address.into(),
                len,
            }))
            .await
            .expect("代读 ECU")
            .into_inner()
            .data_hex,
    )
}

fn switch_ecu_page(ecu: &mut SimEcu, page: u8) {
    let _ = ecu.handle(
        &Command::SetCalPage {
            mode: 0,
            segment: 0,
            page,
        }
        .encode()
        .expect("切页命令放得进一帧"),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_batch_respects_lease_protection_pages_readback_and_audit() {
    let mut ecu =
        SimEcu::new(SimEcuConfig::default_ids()).with_protection(Arc::new(ExampleSeedKey));
    ecu.poke(0x1000, &[0x10, 0x20]);
    ecu.poke(0x1002, &[0x30, 0x40]);
    switch_ecu_page(&mut ecu, 1);
    ecu.poke(0x1000, &[0x50, 0x60]);
    ecu.poke(0x1002, &[0x70, 0x80]);
    switch_ecu_page(&mut ecu, 0);

    let harness = start(ecu, "lease").await;
    let mut clients = connect_clients(&harness.url).await;
    let page_zero = batch(vec![
        raw_write("0x1000", "aa bb"),
        raw_write("0x1002", "cc dd"),
    ]);

    let no_token = clients
        .calibration_a
        .write_batch(Request::new(page_zero.clone()))
        .await
        .expect_err("无令牌不能批量写");
    assert_eq!(no_token.code(), Code::PermissionDenied);

    let first = clients
        .lease_a
        .acquire(actor("human"))
        .await
        .expect("客户端 A 申请写权")
        .into_inner();
    let held = clients
        .lease_b
        .acquire(actor("human"))
        .await
        .expect_err("客户端 B 不能抢同一写权");
    assert_eq!(held.code(), Code::AlreadyExists);
    assert_eq!(
        clients
            .lease_b
            .take_over(actor("ai"))
            .await
            .expect_err("AI 不能强制接管")
            .code(),
        Code::PermissionDenied
    );
    let next = clients
        .lease_b
        .take_over(actor("human"))
        .await
        .expect("客户端 B 显式人工接管")
        .into_inner();
    assert_ne!(first.token, next.token);

    let retired = clients
        .calibration_a
        .write_batch(signed(page_zero.clone(), &first.token))
        .await
        .expect_err("接管后的旧令牌不能写");
    assert_eq!(retired.code(), Code::PermissionDenied);
    assert_eq!(
        retired.metadata().get("x-openape-reason").expect("原因"),
        "lease_taken_over"
    );
    assert_eq!(
        read_hex(&mut clients.reader, "0x1000", 2).await,
        "1020",
        "竞争拒写不能改变内存"
    );

    for count in [0, 257] {
        let err = clients
            .calibration_b
            .write_batch(signed(
                batch(vec![raw_write("0x1000", "aa"); count]),
                &next.token,
            ))
            .await
            .expect_err("批次大小越界");
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
    }
    for addr in ["0x1001", "0xffffffff"] {
        let result = clients
            .calibration_b
            .write_batch(signed(
                batch(vec![raw_write("0x1000", "aabb"), raw_write(addr, "ccdd")]),
                &next.token,
            ))
            .await
            .expect("预检")
            .into_inner();
        assert!(!result.committed && result.failure.contains("重叠"));
    }
    assert!(downloads(&harness.trace).is_empty());
    let protected = clients
        .calibration_b
        .write_batch(signed(page_zero, &next.token))
        .await;
    if let Ok(response) = protected {
        assert!(
            !response.into_inner().committed,
            "未解锁不能报告批量写已提交"
        );
    }
    assert_eq!(
        read_hex(&mut clients.reader, "0x1000", 2).await,
        "1020",
        "受保护 ECU 拒写后内存不变"
    );

    clients
        .writer
        .unlock(signed(p::Empty {}, &next.token))
        .await
        .expect("解锁标定页");
    let switched = clients
        .writer
        .set_cal_page(signed(p::SetCalPageRequest { page: 1 }, &next.token))
        .await
        .expect("切到标定页 1")
        .into_inner();
    assert_eq!(switched.page, 1);

    let result = clients
        .calibration_b
        .write_batch(signed(
            batch(vec![
                raw_write("0x1000", "aa bb"),
                raw_write("0x1002", "cc dd"),
            ]),
            &next.token,
        ))
        .await
        .expect("批量写返回结果")
        .into_inner();
    assert!(result.committed);
    assert!(result.failure.is_empty());
    assert!(result.unrestored.is_empty());
    assert_eq!(result.written.len(), 2);

    let first_response = result
        .written
        .iter()
        .find(|written| written.address == "0x00001000")
        .expect("第一项响应");
    assert_eq!(compact_hex(&first_response.before_hex), "5060");
    assert_eq!(compact_hex(&first_response.after_hex), "aabb");
    assert_eq!(first_response.len, 2);
    let second_response = result
        .written
        .iter()
        .find(|written| written.address == "0x00001002")
        .expect("第二项响应");
    assert_eq!(compact_hex(&second_response.before_hex), "7080");
    assert_eq!(compact_hex(&second_response.after_hex), "ccdd");
    assert_eq!(second_response.len, 2);

    assert_eq!(read_hex(&mut clients.reader, "0x1000", 2).await, "aabb");
    assert_eq!(read_hex(&mut clients.reader, "0x1002", 2).await, "ccdd");
    clients
        .writer
        .set_cal_page(signed(p::SetCalPageRequest { page: 0 }, &next.token))
        .await
        .expect("切回标定页 0");
    assert_eq!(
        read_hex(&mut clients.reader, "0x1000", 2).await,
        "1020",
        "页 1 的写入不能串到页 0"
    );

    let audit = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("查询审计")
        .into_inner();
    let holder = clients
        .lease_b
        .get_holder(Request::new(p::Empty {}))
        .await
        .expect("查询持有者")
        .into_inner();
    let audit_first = audit
        .entries
        .iter()
        .find(|entry| entry.address == "0x00001000" && compact_hex(&entry.after_hex) == "aabb")
        .expect("第一项写入审计");
    assert_eq!(audit_first.actor, holder.actor, "审计按真实持权者归属");
    assert_eq!(compact_hex(&audit_first.before_hex), "5060");
    assert!(
        audit
            .entries
            .iter()
            .any(|entry| entry.address == "0x00001002"
                && compact_hex(&entry.before_hex) == "7080"
                && compact_hex(&entry.after_hex) == "ccdd"
                && entry.actor == holder.actor),
        "第二项写入也要留痕"
    );

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partial_second_write_rolls_back_both_addresses_in_reverse_order() {
    let scenario = SimScenario::new().with_fault(FaultPoint::once(
        CommandCode::Download,
        1,
        ScenarioFault::PartialWrite {
            accepted: 1,
            error: ErrorCode::AccessDenied,
        },
    ));
    let mut ecu =
        SimEcu::new(SimEcuConfig::default_ids()).with_protection(Arc::new(ExampleSeedKey));
    ecu = ecu.with_scenario(scenario);
    ecu.poke(0x1000, &[0x10, 0x20]);
    ecu.poke(0x1002, &[0x30, 0x40]);

    let harness = start(ecu, "partial").await;
    let mut clients = connect_clients(&harness.url).await;
    let grant = clients
        .lease_a
        .acquire(actor("human"))
        .await
        .expect("申请写权")
        .into_inner();
    clients
        .writer
        .unlock(signed(p::Empty {}, &grant.token))
        .await
        .expect("解锁");

    let result = clients
        .calibration_a
        .write_batch(signed(
            batch(vec![
                raw_write("0x1000", "aa bb"),
                raw_write("0x1002", "cc dd"),
            ]),
            &grant.token,
        ))
        .await
        .expect("部分写失败返回结构化结果")
        .into_inner();
    assert!(!result.committed, "失败不能误报已提交");
    assert!(!result.failure.is_empty(), "失败必须说明原因");
    assert!(result.unrestored.is_empty(), "两项都应恢复成功");

    let operations = downloads(&harness.trace);
    let first_new = operation_index(&operations, 0x1000, &[0xaa, 0xbb]);
    let second_new = operation_index(&operations, 0x1002, &[0xcc, 0xdd]);
    let second_old = operation_index(&operations, 0x1002, &[0x30, 0x40]);
    let first_old = operation_index(&operations, 0x1000, &[0x10, 0x20]);
    assert!(
        first_new < second_new && second_new < second_old && second_old < first_old,
        "回滚必须按写入逆序进行：{operations:02x?}"
    );

    assert_eq!(
        read_hex(&mut clients.reader, "0x1000", 4).await,
        "10203040",
        "部分写失败后读回必须是原值"
    );

    let audit = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("查询审计")
        .into_inner();
    let changes = audit
        .entries
        .iter()
        .map(|entry| (entry.address.as_str(), compact_hex(&entry.after_hex)))
        .collect::<Vec<_>>();
    assert_eq!(
        changes,
        vec![
            ("0x00001000", "aabb".into()),
            ("0x00001002", "3040".into()),
            ("0x00001000", "1020".into()),
        ],
        "审计应保留原写入，并按逆序留下两条回滚"
    );

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rollback_failure_reports_the_only_unrestored_hex_address() {
    let scenario = SimScenario::new()
        .with_fault(FaultPoint::once(
            CommandCode::Download,
            1,
            ScenarioFault::PartialWrite {
                accepted: 1,
                error: ErrorCode::AccessDenied,
            },
        ))
        .with_fault(FaultPoint::once(
            CommandCode::Download,
            3,
            ScenarioFault::PartialWrite {
                accepted: 1,
                error: ErrorCode::AccessDenied,
            },
        ));
    let mut ecu =
        SimEcu::new(SimEcuConfig::default_ids()).with_protection(Arc::new(ExampleSeedKey));
    ecu = ecu.with_scenario(scenario);
    ecu.poke(0x1000, &[0x10, 0x20]);
    ecu.poke(0x1002, &[0x30, 0x40]);

    let harness = start(ecu, "unrestored").await;
    let mut clients = connect_clients(&harness.url).await;
    let grant = clients
        .lease_a
        .acquire(actor("human"))
        .await
        .expect("申请写权")
        .into_inner();
    clients
        .writer
        .unlock(signed(p::Empty {}, &grant.token))
        .await
        .expect("解锁");

    let result = clients
        .calibration_a
        .write_batch(signed(
            batch(vec![
                raw_write("0x1000", "aa bb"),
                raw_write("0x1002", "cc dd"),
            ]),
            &grant.token,
        ))
        .await
        .expect("回滚失败也必须返回结构化结果")
        .into_inner();
    assert!(!result.committed, "回滚失败不能误报已提交");
    assert!(!result.failure.is_empty(), "失败必须说明原因");
    assert!(
        contains_address(&result.unrestored, 0x1000),
        "unrestored 要包含未恢复地址的十六进制写法：{:?}",
        result.unrestored
    );
    assert!(
        !contains_address(&result.unrestored, 0x1002),
        "已恢复的第二项不应列为未恢复：{:?}",
        result.unrestored
    );

    let operations = downloads(&harness.trace);
    let first_new = operation_index(&operations, 0x1000, &[0xaa, 0xbb]);
    let second_new = operation_index(&operations, 0x1002, &[0xcc, 0xdd]);
    let second_old = operation_index(&operations, 0x1002, &[0x30, 0x40]);
    let first_old = operation_index(&operations, 0x1000, &[0x10, 0x20]);
    assert!(
        first_new < second_new && second_new < second_old && second_old < first_old,
        "第二次回滚仍须发生在第一次回滚之后：{operations:02x?}"
    );

    assert_eq!(
        read_hex(&mut clients.reader, "0x1000", 4).await,
        "10bb3040",
        "0x1000 只恢复首字节，0x1002 已完整恢复"
    );

    let audit = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("查询审计")
        .into_inner();
    assert!(
        audit
            .entries
            .iter()
            .any(|entry| entry.address == "0x00001000" && compact_hex(&entry.after_hex) == "aabb"),
        "失败事务中已落地的首项仍要有审计"
    );
    assert!(
        audit
            .entries
            .iter()
            .any(|entry| entry.address == "0x00001002" && compact_hex(&entry.after_hex) == "3040"),
        "成功的第二项回滚也要留痕"
    );
    assert!(
        !audit.entries.iter().any(|entry| {
            entry.address == "0x00001000" && compact_hex(&entry.after_hex) == "1020"
        }),
        "失败的第一次回滚不能写成已恢复"
    );

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn udp_simulation_restores_original_and_reconnects_without_replaying_writes() {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x1000, &[0x12, 0x34]);
    let harness = start(ecu, "restore-reconnect").await;
    let mut clients = connect_clients(&harness.url).await;
    let mut adapter = p::adapter_client::AdapterClient::connect(harness.url.clone())
        .await
        .expect("能力");
    let mut config = p::adapter_config_client::AdapterConfigClient::connect(harness.url.clone())
        .await
        .expect("配置");
    let mut control = p::control_client::ControlClient::connect(harness.url.clone())
        .await
        .expect("连接");
    let empty = p::Empty {};
    let caps = adapter
        .query_capabilities(empty)
        .await
        .expect("能力")
        .into_inner();
    assert_eq!(caps.active_source, "xcp-udp");
    assert!(caps.sources.iter().any(|s| s.active
        && s.source_id == "xcp-udp"
        && s.capabilities.iter().any(|v| v == "dto_stream")));
    let before = config.effective(empty).await.expect("配置").into_inner();
    assert!(!before.digest.is_empty());
    let original = read_hex(&mut clients.reader, "0x1000", 2).await;
    assert_eq!(original, "1234");
    let lease = clients
        .lease_a
        .acquire(actor("cli"))
        .await
        .expect("写权")
        .into_inner();
    let mut readings = Vec::new();
    for value in ["abcd", "1234"] {
        clients
            .writer
            .write_memory(signed(raw_write("0x1000", value), &lease.token))
            .await
            .expect("受控写入");
        let observed = read_hex(&mut clients.reader, "0x1000", 2).await;
        assert_eq!(observed, value);
        readings.push(observed);
    }
    control.disconnect(empty).await.expect("断开");
    assert!(
        control
            .connect_ecu(empty)
            .await
            .expect("重连")
            .into_inner()
            .linked
    );
    let after = adapter
        .query_capabilities(empty)
        .await
        .expect("重连能力")
        .into_inner();
    assert!(after.connection_epoch > caps.connection_epoch);
    assert_eq!(
        config
            .effective(empty)
            .await
            .expect("读回")
            .into_inner()
            .digest,
        before.digest
    );
    assert!(
        clients
            .writer
            .write_memory(signed(raw_write("0x1000", "ffff"), &lease.token))
            .await
            .is_err()
    );
    let restored = read_hex(&mut clients.reader, "0x1000", 2).await;
    assert_eq!(restored, "1234");
    let writes = downloads(&harness.trace).len();
    assert_eq!(writes, 2);
    let audits = clients
        .writer
        .list_audit(empty)
        .await
        .expect("审计")
        .into_inner()
        .entries
        .len();
    assert_eq!(audits, 2);
    harness.stop().await;
    println!(
        "OPENAPE_RECOVERY {}",
        serde_json::json!({
            "before": original, "written": readings[0], "restored": restored,
            "audits": audits, "downloads": writes, "reconnected": after.connection_epoch > caps.connection_epoch,
        })
    );
}

fn interactive<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("x-openape-interaction", token.parse().expect("交互令牌"));
    request
}

fn batch_request(
    writes: Vec<p::WriteRequest>,
    interaction: &str,
    lease: &str,
    request_id: u64,
) -> Request<p::BatchWriteRequest> {
    let mut request = interactive(batch(writes), interaction);
    request
        .metadata_mut()
        .insert("x-openape-lease", lease.parse().expect("写权令牌"));
    request
        .metadata_mut()
        .insert("x-openape-request-id", request_id.into());
    request
}

async fn interactive_read_hex(
    reader: &mut SessionClient<Channel>,
    interaction: &str,
    address: &str,
    len: u32,
) -> String {
    compact_hex(
        &reader
            .read_memory(interactive(
                p::ReadRequest {
                    address: address.into(),
                    len,
                },
                interaction,
            ))
            .await
            .expect("代读 ECU")
            .into_inner()
            .data_hex,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replayed_batch_write_downloads_once_audits_each_item_and_rejects_changed_params() {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x1000, &[0x10, 0x20]);
    ecu.poke(0x1002, &[0x30, 0x40]);

    let harness = start(ecu, "batch-replay").await;
    let mut clients = connect_clients(&harness.url).await;
    let mut interaction = p::interaction_client::InteractionClient::connect(harness.url.clone())
        .await
        .expect("连接交互");
    let grant = interaction
        .acquire(actor("cli"))
        .await
        .expect("申请交互会话")
        .into_inner();
    let lease = clients
        .lease_a
        .acquire(interactive(actor("cli"), &grant.token))
        .await
        .expect("申请同主写权")
        .into_inner();
    let holder = clients
        .lease_a
        .get_holder(Request::new(p::Empty {}))
        .await
        .expect("查询持权者")
        .into_inner();
    assert!(holder.actor.starts_with("cli:same@"));
    assert_eq!(holder.actor, lease.holder.expect("写权持有者").actor);

    let writes = vec![raw_write("0x1000", "aa bb"), raw_write("0x1002", "cc dd")];
    for _ in 0..2 {
        let result = clients
            .calibration_a
            .write_batch(batch_request(writes.clone(), &grant.token, &lease.token, 7))
            .await
            .expect("同号同参批写")
            .into_inner();
        assert!(result.committed);
        assert!(result.failure.is_empty());
        assert_eq!(result.written.len(), 2);
    }
    let operations = downloads(&harness.trace);
    assert_eq!(
        operations,
        vec![(0x1000, vec![0xaa, 0xbb]), (0x1002, vec![0xcc, 0xdd]),],
        "同号同参重放只能产生一份设备下载"
    );
    let audit = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("查询审计")
        .into_inner();
    assert_eq!(audit.entries.len(), 2, "批写逐项审计，重放不能重复留痕");
    for (address, before, after) in [
        ("0x00001000", "1020", "aabb"),
        ("0x00001002", "3040", "ccdd"),
    ] {
        let entry = audit
            .entries
            .iter()
            .find(|entry| entry.address == address)
            .expect("逐项审计");
        assert_eq!(compact_hex(&entry.before_hex), before);
        assert_eq!(compact_hex(&entry.after_hex), after);
        assert_eq!(entry.actor, holder.actor);
    }

    let conflict = clients
        .calibration_b
        .write_batch(batch_request(
            vec![raw_write("0x1000", "ff ff"), raw_write("0x1002", "cc dd")],
            &grant.token,
            &lease.token,
            7,
        ))
        .await
        .expect_err("同号异参必须拒绝");
    assert_eq!(conflict.code(), Code::AlreadyExists);
    assert_eq!(
        downloads(&harness.trace),
        operations,
        "同号异参拒绝后不能新增设备下载"
    );
    assert_eq!(
        clients
            .writer
            .list_audit(Request::new(p::Empty {}))
            .await
            .expect("查询审计")
            .into_inner()
            .entries
            .len(),
        2,
        "同号异参拒绝后不能新增审计"
    );
    assert_eq!(
        interactive_read_hex(&mut clients.reader, &grant.token, "0x1000", 2).await,
        "aabb"
    );
    assert_eq!(
        interactive_read_hex(&mut clients.reader, &grant.token, "0x1002", 2).await,
        "ccdd"
    );

    let restored = clients
        .calibration_a
        .write_batch(batch_request(
            vec![raw_write("0x1000", "10 20"), raw_write("0x1002", "30 40")],
            &grant.token,
            &lease.token,
            8,
        ))
        .await
        .expect("恢复原值")
        .into_inner();
    assert!(restored.committed);
    assert_eq!(
        interactive_read_hex(&mut clients.reader, &grant.token, "0x1000", 2).await,
        "1020"
    );
    assert_eq!(
        interactive_read_hex(&mut clients.reader, &grant.token, "0x1002", 2).await,
        "3040"
    );
    let audit = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("查询审计")
        .into_inner();
    assert_eq!(audit.entries.len(), 4);
    assert!(audit.entries.iter().any(|entry| {
        entry.address == "0x00001000"
            && compact_hex(&entry.before_hex) == "aabb"
            && compact_hex(&entry.after_hex) == "1020"
    }));
    assert!(audit.entries.iter().any(|entry| {
        entry.address == "0x00001002"
            && compact_hex(&entry.before_hex) == "ccdd"
            && compact_hex(&entry.after_hex) == "3040"
    }));

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_map_whole_then_partial_update_preserves_neighbours() {
    use std::fmt::Write as _;
    let ecu = SimEcu::new(SimEcuConfig::default_ids());
    let harness = start(ecu, "large-map").await;
    let mut clients = connect_clients(&harness.url).await;
    let lease = clients
        .lease_a
        .acquire(actor("human"))
        .await
        .expect("写权")
        .into_inner();
    // 64 × 64 U16，每个位置均可识别字节序和行列偏移。
    let mut expected = String::new();
    for n in 0..4096u16 {
        write!(expected, "{:04x}", n.swap_bytes()).expect("编码");
    }
    let start = 2 * (31 * 64 + 17);
    for (offset, hex) in [(0, expected.clone()), (start, "cdabefbe".into())] {
        let address = format!("{:#x}", 0x4000 + offset);
        let mut write = raw_write(&address, &hex);
        write.len = u32::try_from(hex.len() / 2).expect("长度");
        let result = clients
            .calibration_a
            .write_batch(signed(batch(vec![write]), &lease.token))
            .await
            .expect("写入 Map")
            .into_inner();
        assert!(result.committed, "{}", result.failure);
        assert_eq!(result.written.len(), 1);
        assert_eq!(compact_hex(&result.written[0].after_hex), hex);
        expected.replace_range(2 * offset..2 * offset + hex.len(), &hex);
        let actual = read_hex(&mut clients.reader, "0x4000", 8192).await;
        assert_eq!(actual.len(), expected.len());
        assert!(actual == expected, "整表独立回读不一致");
    }
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_calibrations_commit_once_and_read_back_individually() {
    use openape_sim_ecu::calibration::fixtures;
    use std::fmt::Write as _;
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    let mut writes = Vec::new();
    for item in fixtures() {
        let bytes = item.initial_raw;
        ecu.poke(item.address, &vec![0xa5; bytes.len()]);
        let mut hex = String::new();
        for byte in bytes {
            write!(hex, "{byte:02x}").expect("编码");
        }
        let mut request = raw_write(&format!("{:#010x}", item.address), &hex);
        request.len = u32::try_from(bytes.len()).expect("夹具长度");
        writes.push(request);
    }
    assert_eq!(writes.len(), 24);
    let harness = start(ecu, "mixed-calibrations").await;
    let mut clients = connect_clients(&harness.url).await;
    let lease = clients
        .lease_a
        .acquire(actor("human"))
        .await
        .expect("写权")
        .into_inner();
    let result = clients
        .calibration_a
        .write_batch(signed(batch(writes.clone()), &lease.token))
        .await
        .expect("混合批写")
        .into_inner();
    assert!(result.committed, "{}", result.failure);
    assert!(result.unrestored.is_empty());
    assert_eq!(result.written.len(), writes.len());
    for request in writes {
        let reply = result
            .written
            .iter()
            .find(|item| item.address == request.address)
            .expect("逐项响应");
        assert_eq!(
            compact_hex(&reply.before_hex),
            "a5".repeat(request.len as usize)
        );
        assert_eq!(compact_hex(&reply.after_hex), request.data_hex);
        assert_eq!(
            read_hex(&mut clients.reader, &request.address, request.len).await,
            request.data_hex
        );
    }
    harness.stop().await;
}

#[tokio::test]
async fn named_event_switch_does_not_rebuild_daq_or_accept_stale_layout() {
    let harness = start_with_samples(
        SimEcu::new(SimEcuConfig::default_ids()),
        "switch",
        vec![boot::SampleSpec {
            address: 0x2000,
            len: 2,
        }],
    )
    .await;
    let mut client = p::daq_events_client::DaqEventsClient::connect(harness.url.clone())
        .await
        .expect("连接");
    let directory = client.query(p::Empty {}).await.expect("查询").into_inner();
    assert_eq!(directory.list_events, [0]);
    assert_eq!(
        directory
            .events
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["sim-tick", "sim-slow"]
    );
    harness.trace.lock().expect("轨迹").clear();
    let mut request = p::EventSwitch {
        list_index: 0,
        event: 1,
        name: "wrong".into(),
        layout_token: directory.layout_token,
    };
    client.switch(request.clone()).await.expect_err("名称错配");
    assert!(
        !harness
            .trace
            .lock()
            .expect("轨迹")
            .iter()
            .any(|cmd| matches!(
                cmd,
                Command::StartStopDaqList { .. } | Command::SetDaqListMode { .. }
            ))
    );
    request.name = "sim-slow".into();
    client.switch(request.clone()).await.expect("切换");
    assert_eq!(
        client.switch(request).await.expect_err("旧布局").code(),
        Code::FailedPrecondition
    );
    let next = client.query(p::Empty {}).await.expect("刷新").into_inner();
    assert_eq!(next.list_events, [1]);
    {
        let commands = harness.trace.lock().expect("轨迹");
        assert!(!commands.iter().any(|cmd| matches!(cmd, Command::FreeDaq)));
        assert_eq!(
            commands
                .iter()
                .filter(|cmd| matches!(cmd, Command::SetDaqListMode { event: 1, .. }))
                .count(),
            1
        );
    }
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_map_mid_transfer_fault_restores_every_byte() {
    // 先成功下载 16 块，在下一块只接收一个字节，故障仅触发一次。
    let scenario = SimScenario::new().with_fault(FaultPoint::once(
        CommandCode::Download,
        16,
        ScenarioFault::PartialWrite {
            accepted: 1,
            error: ErrorCode::AccessDenied,
        },
    ));
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids()).with_scenario(scenario);
    let original: Vec<_> = (0..4096u16).flat_map(u16::to_le_bytes).collect();
    ecu.poke(0x4000, &original);
    let harness = start(ecu, "map-partial").await;
    let mut clients = connect_clients(&harness.url).await;
    let grant = clients
        .lease_a
        .acquire(actor("human"))
        .await
        .expect("写权")
        .into_inner();
    let before = read_hex(&mut clients.reader, "0x4000", 8192).await;
    assert_eq!(before.len(), 16384);
    let mut request = raw_write("0x4000", &"a5".repeat(8192));
    request.len = 8192;
    let result = clients
        .calibration_a
        .write_batch(signed(batch(vec![request]), &grant.token))
        .await
        .expect("结构化错误")
        .into_inner();
    assert!(!result.committed && !result.failure.is_empty());
    assert!(result.unrestored.is_empty(), "{:?}", result.unrestored);
    let ops = downloads(&harness.trace);
    assert!(ops.len() > 17, "应有故障后的恢复下载");
    assert!(
        ops[..17]
            .iter()
            .all(|(_, data)| data.iter().all(|&byte| byte == 0xa5))
    );
    assert!(
        read_hex(&mut clients.reader, "0x4000", 8192).await == before,
        "整表未恢复"
    );
    harness.stop().await;
}
