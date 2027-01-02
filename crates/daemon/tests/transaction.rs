//! 标定事务回归：真实 UDP ECU、真实 gRPC、写权租约、切页和失败回滚。
#![allow(clippy::expect_used)]

#[path = "support/test_server.rs"]
mod test_server;
use test_server::TestServer;

use clap::Parser;
use openape_daemon::{boot, server};
use openape_diag::Metrics;
use openape_proto::{
    self as p, calibration_client::CalibrationClient, recording_client::RecordingClient,
    session_client::SessionClient, write_client::WriteClient, write_lease_client::WriteLeaseClient,
};
use openape_sim_ecu::{FaultPoint, ScenarioFault, SimEcu, SimEcuConfig, SimScenario};
use openape_xcp::eth::HeaderMode;
use openape_xcp_proto::{Command, CommandCode, ErrorCode, ExampleSeedKey};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_stream::StreamExt;
use tonic::{Code, Request, transport::Channel};

type Trace = Arc<Mutex<Vec<Command>>>;

struct Harness {
    url: String,
    dir: PathBuf,
    server: TestServer,
    slave: JoinHandle<()>,
    trace: Trace,
}

impl Harness {
    async fn stop(self) {
        self.stop_and_inspect(|_| {}).await;
    }

    async fn stop_and_inspect(self, inspect: impl FnOnce(&std::path::Path)) {
        self.server.stop().await;
        self.slave.abort();
        let _ = self.slave.await;
        inspect(&self.dir);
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
    let server = TestServer::start(listener, app);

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
        .expect("部分写失败返回结构化结果");
    let batch_id = result
        .metadata()
        .get(p::TRANSACTION_HEADER)
        .expect("批次号")
        .clone();
    assert_eq!(
        result
            .metadata()
            .get_bin(p::RECOVERY_HEADER)
            .expect("回滚明细")
            .to_bytes()
            .expect("有效的批次元数据")
            .as_ref(),
        &[1, 1, 0, 1]
    );
    let result = result.into_inner();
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

    let mut query = Request::new(p::Empty {});
    query
        .metadata_mut()
        .insert(p::TRANSACTION_HEADER, batch_id.clone());
    let audit = clients.writer.list_audit(query).await.expect("按批次查询");
    assert_eq!(audit.metadata().get(p::TRANSACTION_HEADER), Some(&batch_id));
    let audit = audit.into_inner();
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
    let holder = grant.holder.as_ref().expect("租约带持有者");
    let rollback_actor = format!("{} (回滚)", holder.actor);
    assert_eq!(
        audit.entries[0].actor, holder.actor,
        "首项原写入应按持权者留痕"
    );
    assert_eq!(
        audit.entries[1].actor, rollback_actor,
        "逆序恢复第二项应标记为回滚"
    );
    assert_eq!(
        audit.entries[2].actor, rollback_actor,
        "逆序恢复第一项应标记为回滚"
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

    let before_denied_retry = downloads(&harness.trace);
    let denied_retry = clients
        .calibration_b
        .write_batch(signed(
            batch(vec![raw_write("0x1000", "55 66")]),
            &grant.token,
        ))
        .await
        .expect_err("有未恢复项时必须隔离后续批写");
    assert_eq!(denied_retry.code(), Code::FailedPrecondition);
    assert_eq!(
        downloads(&harness.trace),
        before_denied_retry,
        "隔离拒绝不得触碰设备"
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

    let harness = start_with_samples(
        ecu,
        "batch-replay",
        vec![boot::SampleSpec {
            address: 0x2000,
            len: 2,
        }],
    )
    .await;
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
    let mut previous = None;
    for _ in 0..2 {
        let result = clients
            .calibration_a
            .write_batch(batch_request(writes.clone(), &grant.token, &lease.token, 7))
            .await
            .expect("同号同参批写");
        let id = result
            .metadata()
            .get(p::TRANSACTION_HEADER)
            .expect("回执批次号")
            .clone();
        let at = result
            .metadata()
            .get(p::READBACK_US_HEADER)
            .expect("回读时标")
            .clone();
        if let Some(first) = previous.replace((id.clone(), at.clone())) {
            assert_eq!((id, at), first);
        }
        let result = result.into_inner();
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
async fn replayed_failed_batch_keeps_receipt_order_and_device_calls() {
    let scenario = SimScenario::new().with_fault(FaultPoint::once(
        CommandCode::Download,
        1,
        ScenarioFault::PartialWrite {
            accepted: 1,
            error: ErrorCode::AccessDenied,
        },
    ));
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids()).with_scenario(scenario);
    ecu.poke(0x1000, &[0x10, 0x20]);
    ecu.poke(0x1002, &[0x30, 0x40]);

    let harness = start(ecu, "failed-batch-replay").await;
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

    let writes = vec![raw_write("0x1000", "aa bb"), raw_write("0x1002", "cc dd")];
    let first = clients
        .calibration_a
        .write_batch(batch_request(
            writes.clone(),
            &grant.token,
            &lease.token,
            11,
        ))
        .await
        .expect("部分写失败返回结构化结果");
    let batch_id = first
        .metadata()
        .get(p::TRANSACTION_HEADER)
        .expect("失败批次号")
        .clone();
    let payload = first
        .metadata()
        .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
        .expect("批写失败须附诊断")
        .to_bytes()
        .expect("诊断载荷");
    let diagnostic: openape_diag::Diagnostic = serde_json::from_slice(&payload).expect("共享诊断");
    assert_eq!(
        diagnostic.recovery(),
        openape_diag::RecoveryState::Completed
    );
    assert_eq!(diagnostic.detail("batch_no"), batch_id.to_str().ok());
    let recovery = first
        .metadata()
        .get_bin(p::RECOVERY_HEADER)
        .expect("恢复明细")
        .to_bytes()
        .expect("有效恢复明细")
        .to_vec();
    assert_eq!(
        recovery.as_slice(),
        &[1, 1, 0, 1],
        "恢复明细须按逆序记录请求下标与结果"
    );
    assert!(first.metadata().get(p::READBACK_US_HEADER).is_none());
    let first = first.into_inner();
    assert!(!first.committed, "部分写失败不能误报已提交");
    assert!(!first.failure.is_empty(), "失败回执须说明失败原因");
    assert!(first.unrestored.is_empty(), "两项都应恢复成功");

    let operations = downloads(&harness.trace);
    assert_eq!(operations.len(), 4, "失败路径只应写入和逆序恢复各两项");
    let first_new = operation_index(&operations, 0x1000, &[0xaa, 0xbb]);
    let second_new = operation_index(&operations, 0x1002, &[0xcc, 0xdd]);
    let second_old = operation_index(&operations, 0x1002, &[0x30, 0x40]);
    let first_old = operation_index(&operations, 0x1000, &[0x10, 0x20]);
    assert!(
        first_new < second_new && second_new < second_old && second_old < first_old,
        "恢复顺序必须与写入相反：{operations:02x?}"
    );
    let device_calls = harness.trace.lock().expect("读取 XCP 轨迹").len();
    let audit = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("查询审计")
        .into_inner();
    assert_eq!(audit.entries.len(), 3, "失败批写应留下原写入与两条回滚审计");

    let replay = clients
        .calibration_a
        .write_batch(batch_request(writes, &grant.token, &lease.token, 11))
        .await
        .expect("同号同参重放失败回执");
    assert_eq!(
        replay.metadata().get(p::TRANSACTION_HEADER),
        Some(&batch_id),
        "失败重放须返回原批次号"
    );
    assert_eq!(
        replay
            .metadata()
            .get_bin(p::RECOVERY_HEADER)
            .expect("重放恢复明细")
            .to_bytes()
            .expect("有效重放恢复明细")
            .as_ref(),
        recovery.as_slice(),
        "失败重放须保持恢复顺序与结果"
    );
    assert_eq!(
        replay
            .metadata()
            .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
            .expect("重放诊断")
            .to_bytes()
            .expect("诊断载荷"),
        payload,
        "重放不得丢失初次诊断"
    );
    assert_eq!(replay.into_inner(), first, "失败重放须返回一致结果");
    assert_eq!(
        downloads(&harness.trace),
        operations,
        "失败重放不能再次下发写入或恢复"
    );
    assert_eq!(
        harness.trace.lock().expect("读取 XCP 轨迹").len(),
        device_calls,
        "失败重放不能增加设备调用次数"
    );
    assert_failed_retry_timeline(&harness.url, batch_id.to_str().expect("批次号")).await;
    let replayed_audit = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("查询重放后的审计")
        .into_inner();
    assert_eq!(replayed_audit, audit, "失败重放不能追加审计");
    assert_eq!(
        interactive_read_hex(&mut clients.reader, &grant.token, "0x1000", 4).await,
        "10203040",
        "失败重放后设备仍保持原值"
    );

    harness.stop().await;
}

async fn assert_failed_retry_timeline(url: &str, transaction: &str) {
    let mut history = p::task_history_client::TaskHistoryClient::connect(url.to_owned())
        .await
        .expect("连接任务历史");
    let events = history
        .list(p::TaskQuery::default())
        .await
        .expect("读取重试步骤")
        .into_inner()
        .events;
    let retry = events
        .iter()
        .find(|step| step.phase == "retry")
        .expect("同号重试");
    let steps = events
        .iter()
        .filter(|e| e.task == retry.task)
        .collect::<Vec<_>>();
    assert_eq!(steps[0].phase, "failed");
    assert_eq!(steps[0].transaction, transaction);
    assert!(!steps[0].diagnostic.is_empty());
    assert!(
        steps
            .iter()
            .any(|e| e.phase == "output" && e.summary.contains("recovered=2"))
    );
    assert!(
        !steps
            .iter()
            .any(|e| matches!(e.phase.as_str(), "execute" | "rollback"))
    );
    assert_eq!(events.iter().filter(|e| e.phase == "rollback").count(), 1);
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

const MIXED_READ_CHUNK: usize = 7;
const MIXED_WRITE_CHUNK: usize = 6;
const MIXED_FAILURE_INDEX: usize = 12;

struct MixedEntry {
    address: u32,
    original: Vec<u8>,
    replacement: Vec<u8>,
    request: p::WriteRequest,
}

fn write_bytes(address: u32, data: &[u8]) -> p::WriteRequest {
    p::WriteRequest {
        actor: "伪造".into(),
        address: format!("{address:#010x}"),
        len: u32::try_from(data.len()).expect("夹具长度"),
        data_hex: openape_cal_core::hex::encode(data),
        ..Default::default()
    }
}

fn patterned_bytes(index: u8, len: usize, base: u8) -> Vec<u8> {
    (0..len)
        .map(|offset| {
            let chunk = u8::try_from(offset / MIXED_WRITE_CHUNK).expect("块号放得进 u8");
            base + index + chunk
        })
        .collect()
}

fn mixed_entries(ecu: &mut SimEcu) -> Vec<MixedEntry> {
    use openape_sim_ecu::calibration::fixtures;
    let entries = fixtures()
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let index = u8::try_from(index).expect("夹具编号放得进 u8");
            let len = item.byte_len();
            let original = patterned_bytes(index, len, 0x10);
            let replacement = patterned_bytes(index, len, 0x80);
            ecu.poke(item.address, &original);
            MixedEntry {
                address: item.address,
                request: write_bytes(item.address, &replacement),
                original,
                replacement,
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(entries.len(), 24, "混合批量应覆盖全部 24 项夹具");
    entries
}

fn uploads_before_verify(entries: &[MixedEntry], target: usize) -> usize {
    // 已成功项各做写前读、写后校验读和最终读回；每段按 UPLOAD 7 字节切块。
    let prior = entries[..target]
        .iter()
        .map(|entry| {
            let len = entry.replacement.len();
            if len > MIXED_READ_CHUNK {
                len.div_ceil(MIXED_READ_CHUNK) * 3
            } else {
                0
            }
        })
        .sum::<usize>();
    let target_len = entries[target].replacement.len();
    assert!(
        target_len > MIXED_READ_CHUNK,
        "读回不符目标必须走 UPLOAD 分块"
    );
    prior + target_len.div_ceil(MIXED_READ_CHUNK)
}

fn downloads_before_chunk(entries: &[MixedEntry], target: usize, chunk: usize) -> usize {
    // 经典/UDP 帧装不下 SHORT_DOWNLOAD，所有写入都走 SET_MTA + 6 字节 DOWNLOAD。
    let prior = entries[..target]
        .iter()
        .map(|entry| entry.replacement.len().div_ceil(MIXED_WRITE_CHUNK))
        .sum::<usize>();
    prior + chunk
}

fn assert_mixed_download_order(
    operations: &[(u32, Vec<u8>)],
    entries: &[MixedEntry],
    target: usize,
) -> Vec<usize> {
    let new_positions = (0..=target)
        .map(|index| {
            let len = entries[index].replacement.len().min(MIXED_WRITE_CHUNK);
            operation_index(
                operations,
                entries[index].address,
                &entries[index].replacement[..len],
            )
        })
        .collect::<Vec<_>>();
    assert!(
        new_positions.windows(2).all(|pair| pair[0] < pair[1]),
        "新值必须按批次顺序写入：{new_positions:?}"
    );
    let restore_positions = (0..=target)
        .map(|index| {
            let len = entries[index].original.len().min(MIXED_WRITE_CHUNK);
            operation_index(
                operations,
                entries[index].address,
                &entries[index].original[..len],
            )
        })
        .collect::<Vec<_>>();
    assert!(
        restore_positions.windows(2).all(|pair| pair[0] > pair[1]),
        "回滚必须按已写项逆序写入：{restore_positions:?}"
    );
    let last_new = new_positions.last().copied().expect("至少下发一项新值");
    let first_restore = restore_positions.last().copied().expect("至少恢复一项");
    assert!(
        last_new < first_restore,
        "回滚必须发生在失败之后：{operations:02x?}"
    );
    for (index, entry) in entries.iter().enumerate().skip(target + 1) {
        assert!(
            !operations
                .iter()
                .any(|(address, _)| *address == entry.address),
            "失败后的项不应继续下发：{index}"
        );
    }
    restore_positions
}

fn assert_mixed_snapshots(dir: &std::path::Path, entries: &[MixedEntry], target: usize) {
    let mut paths = std::fs::read_dir(dir.join("snapshots"))
        .expect("读取快照目录")
        .map(|entry| entry.expect("读取快照项").path())
        .collect::<Vec<_>>();
    paths.sort();
    assert_eq!(paths.len(), target + 1, "每项写前都应留下快照");
    let mut by_address = std::collections::BTreeMap::new();
    for path in paths {
        let snapshot = openape_session::read_snapshot(&path).expect("快照可读回");
        let snapshot_entries = snapshot.entries();
        assert_eq!(snapshot_entries.len(), 1, "单项写前快照只含一项");
        by_address.insert(
            snapshot_entries[0].address().get(),
            snapshot_entries[0].raw().to_vec(),
        );
    }
    assert_eq!(by_address.len(), target + 1, "快照地址不应重复");
    for entry in &entries[..=target] {
        assert_eq!(
            by_address.get(&entry.address),
            Some(&entry.original),
            "写前快照应保留该项原值：{:#010x}",
            entry.address
        );
    }
    for (index, entry) in entries.iter().enumerate().skip(target + 1) {
        assert!(
            !by_address.contains_key(&entry.address),
            "失败后的项不应生成写前快照：{index}"
        );
    }
}

fn assert_mixed_audit(
    audit: &p::AuditList,
    entries: &[MixedEntry],
    target: usize,
    holder: &str,
    target_rollback_before: &[u8],
    unconfirmed: usize,
) {
    let mut observed = Vec::with_capacity(audit.entries.len());
    let rollback_actor = format!("{holder} (回滚)");
    for entry in &audit.entries {
        let index = entries
            .iter()
            .position(|item| format!("{:#010x}", item.address) == entry.address)
            .unwrap_or_else(|| panic!("审计地址不在夹具中：{}", entry.address));
        assert!(index <= target, "失败后的项不应有审计：{index}");
        let is_rollback = entry.actor == rollback_actor;
        assert!(
            is_rollback || entry.actor.as_str() == holder,
            "审计主体应来自持权者或回滚：{}",
            entry.actor
        );
        let before = compact_hex(&entry.before_hex);
        let after = compact_hex(&entry.after_hex);
        if is_rollback {
            assert_eq!(
                after,
                openape_cal_core::hex::encode(&entries[index].original),
                "回滚后读回应为原值：{index}"
            );
            let expected_before = if index == target {
                target_rollback_before
            } else {
                entries[index].replacement.as_slice()
            };
            assert_eq!(
                before,
                openape_cal_core::hex::encode(expected_before),
                "回滚前值应反映当前设备状态：{index}"
            );
        } else {
            assert_eq!(
                before,
                openape_cal_core::hex::encode(&entries[index].original),
                "写前值应为原值：{index}"
            );
            assert_eq!(
                after,
                openape_cal_core::hex::encode(&entries[index].replacement),
                "写后读回应为新值：{index}"
            );
        }
        observed.push((index, is_rollback));
    }
    let expected = (0..target)
        .map(|index| (index, false))
        .chain(
            (0..=target)
                .rev()
                .skip(unconfirmed)
                .map(|index| (index, true)),
        )
        .collect::<Vec<_>>();
    assert_eq!(observed, expected, "审计应先记录已写项，再按逆序记录回滚");
}

async fn assert_mixed_original_readback(
    reader: &mut SessionClient<Channel>,
    entries: &[MixedEntry],
) {
    for entry in entries {
        let address = format!("{:#010x}", entry.address);
        let len = u32::try_from(entry.original.len()).expect("夹具长度");
        assert_eq!(
            read_hex(reader, &address, len).await,
            openape_cal_core::hex::encode(&entry.original),
            "恢复后原值读回不一致：{address}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_calibrations_readback_mismatch_restores_in_reverse_order() {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    let entries = mixed_entries(&mut ecu);
    let target = MIXED_FAILURE_INDEX;
    let skip = uploads_before_verify(&entries, target);
    ecu = ecu.with_scenario(SimScenario::new().with_fault(FaultPoint::once(
        CommandCode::Upload,
        skip,
        ScenarioFault::MismatchRead {
            offset: 0,
            xor: 0x80,
        },
    )));
    let harness = start(ecu, "mixed-mismatch").await;
    let mut clients = connect_clients(&harness.url).await;
    let grant = clients
        .lease_a
        .acquire(actor("human"))
        .await
        .expect("写权")
        .into_inner();
    let holder = grant.holder.clone().expect("租约带持有者").actor;
    let token = grant.token;
    let writes = entries
        .iter()
        .map(|entry| entry.request.clone())
        .collect::<Vec<_>>();
    let result = clients
        .calibration_a
        .write_batch(signed(batch(writes), &token))
        .await
        .expect("读回不符返回结构化结果")
        .into_inner();
    assert!(!result.committed, "读回不符不能误报已提交");
    assert!(result.failure.contains("读回不一致"), "{}", result.failure);
    assert!(result.written.is_empty(), "失败批次不能返回成功项");
    assert!(result.unrestored.is_empty(), "{:?}", result.unrestored);

    let operations = downloads(&harness.trace);
    assert_mixed_download_order(&operations, &entries, target);
    assert_mixed_snapshots(&harness.dir, &entries, target);
    let audit = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("查询审计")
        .into_inner();
    assert_mixed_audit(
        &audit,
        &entries,
        target,
        &holder,
        &entries[target].replacement,
        0,
    );
    assert_mixed_original_readback(&mut clients.reader, &entries).await;
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_calibrations_unknown_result_restores_without_replaying_batch() {
    verify_mixed_response_loss(1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_calibrations_repeated_loss_reports_unconfirmed_restores() {
    verify_mixed_response_loss(3).await;
}

async fn verify_mixed_response_loss(losses: usize) {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    let entries = mixed_entries(&mut ecu);
    let target = MIXED_FAILURE_INDEX;
    let skip = downloads_before_chunk(&entries, target, 1);
    // 第一块已写入后，第二块丢响应，额外故障落到回滚命令，当前项处于部分写入的未知态。
    ecu = ecu.with_scenario(SimScenario::new().with_fault(FaultPoint::times(
        CommandCode::Download,
        skip,
        losses,
        ScenarioFault::DropResponse,
    )));
    let harness = start(
        ecu,
        if losses == 1 {
            "mixed-unknown"
        } else {
            "mixed-rollback-loss"
        },
    )
    .await;
    let mut clients = connect_clients(&harness.url).await;
    let grant = clients
        .lease_a
        .acquire(actor("human"))
        .await
        .expect("写权")
        .into_inner();
    let holder = grant.holder.clone().expect("租约带持有者").actor;
    let token = grant.token;
    let writes = entries
        .iter()
        .map(|entry| entry.request.clone())
        .collect::<Vec<_>>();
    let result = clients
        .calibration_a
        .write_batch(signed(batch(writes), &token))
        .await
        .expect("响应丢失返回结构化结果")
        .into_inner();
    assert!(!result.committed, "结果未知不能误报已提交");
    assert!(result.failure.contains("超时"), "{}", result.failure);
    assert!(result.written.is_empty(), "失败批次不能返回成功项");

    let operations = downloads(&harness.trace);

    let failed_chunk = &entries[target].replacement[MIXED_WRITE_CHUNK..MIXED_WRITE_CHUNK * 2];
    let attempts = operations
        .iter()
        .filter(|(address, data)| {
            *address == entries[target].address && data.as_slice() == failed_chunk
        })
        .count();
    assert_eq!(attempts, 1, "应答丢失不得重发分块或重放整批");
    if losses == 3 {
        assert_eq!(result.unrestored.len(), 2, "{:?}", result.unrestored);
        for entry in &entries[target - 1..=target] {
            assert!(contains_address(&result.unrestored, entry.address));
        }
        // 第二块写入以及前两项回滚的首块均被模拟端丢弃。必须报告未确认，
        // 不能给这两个地址记成功回滚，或把后续未执行项算成已尝试。
        assert_mixed_download_order(&operations, &entries, target);
        let completed_restore_chunks = downloads_before_chunk(&entries, target - 1, 0);
        assert_eq!(operations.len(), skip + 1 + 2 + completed_restore_chunks);
        assert_mixed_snapshots(&harness.dir, &entries, target);
        let audit = clients
            .writer
            .list_audit(Request::new(p::Empty {}))
            .await
            .expect("查询审计")
            .into_inner();
        assert_mixed_audit(&audit, &entries, target, &holder, &[], 2);
        for (index, entry) in entries.iter().enumerate() {
            let mut expected = entry.original.clone();
            if index == target {
                expected[..MIXED_WRITE_CHUNK]
                    .copy_from_slice(&entry.replacement[..MIXED_WRITE_CHUNK]);
            } else if index == target - 1 {
                expected.clone_from(&entry.replacement);
            }
            let address = format!("{:#010x}", entry.address);
            let len = u32::try_from(expected.len()).expect("夹具长度");
            assert_eq!(
                read_hex(&mut clients.reader, &address, len).await,
                openape_cal_core::hex::encode(&expected),
                "未确认恢复后的独立读回：{address}"
            );
        }
        assert_eq!(downloads(&harness.trace), operations, "核查不得触发写入");
        harness.stop().await;
        return;
    }
    assert!(result.unrestored.is_empty(), "{:?}", result.unrestored);
    let restore_positions = assert_mixed_download_order(&operations, &entries, target);
    let first_restore = restore_positions.last().copied().expect("至少回滚一项");
    let replacement_bytes = entries
        .iter()
        .flat_map(|entry| entry.replacement.iter().copied())
        .collect::<std::collections::BTreeSet<_>>();
    assert!(
        operations[first_restore..]
            .iter()
            .all(|(_, data)| data.iter().all(|byte| !replacement_bytes.contains(byte))),
        "回滚开始后不得再重放批次新值"
    );
    let mut target_before_rollback = entries[target].original.clone();
    target_before_rollback[..MIXED_WRITE_CHUNK]
        .copy_from_slice(&entries[target].replacement[..MIXED_WRITE_CHUNK]);
    assert_mixed_snapshots(&harness.dir, &entries, target);
    let audit = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("查询审计")
        .into_inner();
    assert_mixed_audit(
        &audit,
        &entries,
        target,
        &holder,
        &target_before_rollback,
        0,
    );
    assert_mixed_original_readback(&mut clients.reader, &entries).await;

    // 丢弃原客户端，重建连接后从 ECU 独立读取全部项目，核对没有重放。
    drop(clients);
    let mut control = p::control_client::ControlClient::connect(harness.url.clone())
        .await
        .expect("连接控制服务");
    control.disconnect(p::Empty {}).await.expect("断开 ECU");
    assert!(
        control
            .connect_ecu(p::Empty {})
            .await
            .expect("重新连接 ECU")
            .into_inner()
            .linked
    );
    let mut fresh = connect_clients(&harness.url).await;
    assert_mixed_original_readback(&mut fresh.reader, &entries).await;
    assert_eq!(downloads(&harness.trace), operations, "重连不能重放写入");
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
async fn event_switch_mode_failure_rolls_back_and_original_token_stays_valid() {
    // 启动配置会写一次 SET_DAQ_LIST_MODE；skip=1 命中切换目标事件的那一次。
    let scenario = SimScenario::new().with_fault(FaultPoint::once(
        CommandCode::SetDaqListMode,
        1,
        ScenarioFault::RejectUnlock(ErrorCode::AccessDenied),
    ));
    let ecu = SimEcu::new(SimEcuConfig::default_ids()).with_scenario(scenario);
    let harness = start_with_samples(
        ecu,
        "event-switch-mode-fail",
        vec![boot::SampleSpec {
            address: 0x2000,
            len: 2,
        }],
    )
    .await;
    let mut events = p::daq_events_client::DaqEventsClient::connect(harness.url.clone())
        .await
        .expect("连接事件服务");
    let mut session = SessionClient::connect(harness.url.clone())
        .await
        .expect("连接会话服务");
    let directory = events
        .query(p::Empty {})
        .await
        .expect("查询事件")
        .into_inner();
    assert_eq!(directory.list_events, [0]);
    let original_token = directory.layout_token.clone();
    assert!(
        session
            .get_session(Request::new(p::Empty {}))
            .await
            .expect("读取会话")
            .into_inner()
            .capturing,
        "切换前采集应处于活动状态"
    );
    harness.trace.lock().expect("轨迹").clear();

    let request = p::EventSwitch {
        list_index: 0,
        event: 1,
        name: "sim-slow".into(),
        layout_token: original_token.clone(),
    };
    let failure = events
        .switch(request.clone())
        .await
        .expect_err("目标事件下发失败");
    assert!(
        failure.message().contains("已恢复原事件"),
        "失败提示应说明已回滚：{failure:?}"
    );
    {
        let commands = harness.trace.lock().expect("轨迹");
        assert!(!commands.iter().any(|cmd| matches!(cmd, Command::FreeDaq)));
        let modes: Vec<_> = commands
            .iter()
            .filter_map(|cmd| match cmd {
                Command::SetDaqListMode {
                    event, prescaler, ..
                } => Some((*event, *prescaler)),
                _ => None,
            })
            .collect();
        assert_eq!(
            modes,
            [(1, 1), (0, 1)],
            "目标事件下发失败后必须把原事件与原预分频写回"
        );
        let starts: Vec<_> = commands
            .iter()
            .filter_map(|cmd| match cmd {
                Command::StartStopDaqList { mode, daq_list: 0 } => Some(*mode),
                _ => None,
            })
            .collect();
        assert_eq!(starts, [0, 0, 1], "目标列表先停一次，回滚再停并重新启动");
    }

    let refreshed = events
        .query(p::Empty {})
        .await
        .expect("刷新事件")
        .into_inner();
    assert_eq!(refreshed.list_events, [0], "失败后活动事件仍是原事件");
    assert_eq!(
        refreshed.layout_token, original_token,
        "回滚后列表快照一致，原布局令牌应继续有效"
    );
    assert!(
        session
            .get_session(Request::new(p::Empty {}))
            .await
            .expect("读取会话")
            .into_inner()
            .capturing,
        "回滚后原采集应保持活动"
    );

    events
        .switch(request)
        .await
        .expect("故障耗尽后用原令牌重试应成功");
    let switched = events
        .query(p::Empty {})
        .await
        .expect("切换后查询")
        .into_inner();
    assert_eq!(switched.list_events, [1]);
    assert_ne!(switched.layout_token, original_token);
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn event_switch_start_failure_after_mode_change_restores_the_old_event() {
    // 启动配置有一次 START_STOP_DAQ_LIST；skip=2 命中切换目标事件后启动列表的那一次。
    let scenario = SimScenario::new().with_fault(FaultPoint::once(
        CommandCode::StartStopDaqList,
        2,
        ScenarioFault::RejectUnlock(ErrorCode::AccessDenied),
    ));
    let ecu = SimEcu::new(SimEcuConfig::default_ids()).with_scenario(scenario);
    let harness = start_with_samples(
        ecu,
        "event-switch-start-fail",
        vec![boot::SampleSpec {
            address: 0x2000,
            len: 2,
        }],
    )
    .await;
    let mut events = p::daq_events_client::DaqEventsClient::connect(harness.url.clone())
        .await
        .expect("连接事件服务");
    let mut session = SessionClient::connect(harness.url.clone())
        .await
        .expect("连接会话服务");
    let directory = events
        .query(p::Empty {})
        .await
        .expect("查询事件")
        .into_inner();
    assert_eq!(directory.list_events, [0]);
    let original_token = directory.layout_token;
    harness.trace.lock().expect("轨迹").clear();

    let failure = events
        .switch(p::EventSwitch {
            list_index: 0,
            event: 1,
            name: "sim-slow".into(),
            layout_token: original_token.clone(),
        })
        .await
        .expect_err("目标事件已写入后启动失败");
    assert!(
        failure.message().contains("已恢复原事件"),
        "启动失败后应恢复原事件：{failure:?}"
    );
    {
        let commands = harness.trace.lock().expect("轨迹");
        assert!(!commands.iter().any(|cmd| matches!(cmd, Command::FreeDaq)));
        let modes: Vec<_> = commands
            .iter()
            .filter_map(|cmd| match cmd {
                Command::SetDaqListMode {
                    event, prescaler, ..
                } => Some((*event, *prescaler)),
                _ => None,
            })
            .collect();
        assert_eq!(
            modes,
            [(1, 1), (0, 1)],
            "目标事件已写入后失败，回滚必须把旧事件写回"
        );
    }

    let refreshed = events
        .query(p::Empty {})
        .await
        .expect("刷新事件")
        .into_inner();
    assert_eq!(refreshed.list_events, [0]);
    assert_eq!(refreshed.layout_token, original_token);
    assert!(
        session
            .get_session(Request::new(p::Empty {}))
            .await
            .expect("读取会话")
            .into_inner()
            .capturing
    );
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn event_switch_rollback_failure_stops_capture_and_closes_subscription() {
    // 启动配置消耗第一次 SET_DAQ_LIST_MODE；skip=1 起连续两次命中目标与回滚。
    let scenario = SimScenario::new().with_fault(FaultPoint::times(
        CommandCode::SetDaqListMode,
        1,
        2,
        ScenarioFault::RejectUnlock(ErrorCode::AccessDenied),
    ));
    let ecu = SimEcu::new(SimEcuConfig::default_ids()).with_scenario(scenario);
    let harness = start_with_samples(
        ecu,
        "event-switch-rollback-fail",
        vec![boot::SampleSpec {
            address: 0x2000,
            len: 2,
        }],
    )
    .await;
    let mut events = p::daq_events_client::DaqEventsClient::connect(harness.url.clone())
        .await
        .expect("连接事件服务");
    let mut session = SessionClient::connect(harness.url.clone())
        .await
        .expect("连接会话服务");
    let mut recording = RecordingClient::connect(harness.url.clone())
        .await
        .expect("连接录制服务");
    let mut samples = recording
        .stream_samples(p::StreamRequest {})
        .await
        .expect("订阅样本流")
        .into_inner();
    let directory = events
        .query(p::Empty {})
        .await
        .expect("查询事件")
        .into_inner();
    assert_eq!(directory.list_events, [0]);
    harness.trace.lock().expect("轨迹").clear();

    let failure = events
        .switch(p::EventSwitch {
            list_index: 0,
            event: 1,
            name: "sim-slow".into(),
            layout_token: directory.layout_token,
        })
        .await
        .expect_err("目标事件与回滚都失败");
    assert!(
        failure.message().contains("原事件恢复失败，采集已停止"),
        "不可恢复时必须明确报告停采：{failure:?}"
    );

    let report = session
        .get_session(Request::new(p::Empty {}))
        .await
        .expect("读取会话")
        .into_inner();
    assert!(report.linked, "失败后连接仍在，不重启进程");
    assert!(!report.capturing, "回滚失败后采集必须停止");
    let ended = tokio::time::timeout(std::time::Duration::from_secs(2), samples.next())
        .await
        .expect("停泵后订阅应结束");
    assert!(ended.is_none(), "停泵后客户端订阅必须收到流结束");
    {
        let commands = harness.trace.lock().expect("轨迹");
        let modes: Vec<_> = commands
            .iter()
            .filter_map(|cmd| match cmd {
                Command::SetDaqListMode { event, .. } => Some(*event),
                _ => None,
            })
            .collect();
        assert_eq!(modes, [1, 0], "目标事件与回滚旧事件各尝试下发一次");
        assert!(
            !commands
                .iter()
                .any(|cmd| matches!(cmd, Command::FreeDaq | Command::AllocDaq { .. })),
            "事件切换失败恢复不能整表重建 DAQ"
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

async fn serve_udp_pausing_first_download(
    mut ecu: SimEcu,
    socket: Arc<UdpSocket>,
    trace: Trace,
    paused: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
) {
    let mode = HeaderMode::Headerless;
    let mut buffer = vec![0u8; 4096];
    let mut counter = 0u16;
    let mut paused = Some(paused);
    let mut release = Some(release);
    loop {
        let (received, peer) = socket.recv_from(&mut buffer).await.expect("模拟 ECU 收包");
        let message = mode.unwrap(&buffer[..received]).expect("无头 UDP 载荷");
        let mut first_download = false;
        if let Ok(command) = Command::decode(message) {
            first_download = matches!(&command, Command::Download { .. });
            trace.lock().expect("记录 XCP 命令").push(command);
        }
        if first_download && let Some(notify) = paused.take() {
            let _ = notify.send(());
            release
                .take()
                .expect("首个 Download 需要释放屏障")
                .await
                .expect("首个 Download 屏障发送方不得提前丢弃");
        }
        let Some(response) = ecu.handle_scenario(message) else {
            continue;
        };
        counter = counter.wrapping_add(1);
        let packet = mode.wrap(&response.encode(), counter);
        socket.send_to(&packet, peer).await.expect("模拟 ECU 回包");
    }
}

async fn start_paused(
    ecu: SimEcu,
    case: &str,
) -> (Harness, oneshot::Receiver<()>, oneshot::Sender<()>) {
    let socket = Arc::new(
        UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("模拟 ECU 绑端口"),
    );
    let endpoint = socket.local_addr().expect("模拟 ECU 地址").to_string();
    let trace = Arc::new(Mutex::new(Vec::new()));
    let slave_trace = Arc::clone(&trace);
    let (paused_tx, paused_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let slave = tokio::spawn(async move {
        serve_udp_pausing_first_download(ecu, socket, slave_trace, paused_tx, release_rx).await;
    });

    let dir =
        std::env::temp_dir().join(format!("openape-transaction-{}-{case}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let state_dir = dir.to_string_lossy().into_owned();
    let args = boot::Args::parse_from([
        "openaped",
        "--xcp-udp",
        endpoint.as_str(),
        "--state-dir",
        state_dir.as_str(),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("启动 daemon");
    let app = server::build_router(state, &dir.join("empty"));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("gRPC 绑端口");
    let url = format!("http://{}", listener.local_addr().expect("gRPC 监听地址"));
    let server = TestServer::start(listener, app);

    (
        Harness {
            url,
            dir,
            server,
            slave,
            trace,
        },
        paused_rx,
        release_tx,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn human_takeover_during_inflight_batch_records_committed_transaction() {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x1000, &[0x10, 0x20]);
    let (harness, paused, release) = start_paused(ecu, "takeover-inflight").await;
    let mut clients = connect_clients(&harness.url).await;
    let mut cli_interaction =
        p::interaction_client::InteractionClient::connect(harness.url.clone())
            .await
            .expect("连接 CLI 交互");
    let mut human_interaction =
        p::interaction_client::InteractionClient::connect(harness.url.clone())
            .await
            .expect("连接人工交互");
    let cli_grant = cli_interaction
        .acquire(actor("cli"))
        .await
        .expect("申请交互会话")
        .into_inner();
    let lease = clients
        .lease_a
        .acquire(interactive(actor("cli"), &cli_grant.token))
        .await
        .expect("申请同主写权")
        .into_inner();
    let mut calibration = CalibrationClient::connect(harness.url.clone())
        .await
        .expect("连接批写");

    let batch_token = cli_grant.token.clone();
    let lease_token = lease.token.clone();
    let batch_task = tokio::spawn(async move {
        calibration
            .write_batch(batch_request(
                vec![raw_write("0x1000", "aa bb")],
                &batch_token,
                &lease_token,
                23,
            ))
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), paused)
        .await
        .expect("等待首个 Download 超时")
        .expect("模拟 ECU 应暂停在首个 Download");

    let takeover = tokio::spawn(async move { human_interaction.take_over(actor("human")).await });

    let pending_path = harness.dir.join("takeover.pending");
    let pending = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(&pending_path)
                && let Ok(record) = serde_json::from_str::<serde_json::Value>(&text)
                && let Some(operations) = record
                    .get("operations")
                    .and_then(serde_json::Value::as_object)
                && operations.values().any(|operation| {
                    operation.get("method").and_then(serde_json::Value::as_str)
                        == Some("/openape.v1.Calibration/WriteBatch")
                        && operation
                            .get("transaction")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|transaction| !transaction.is_empty())
                })
            {
                break record;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("等待 takeover.pending 含真实 transaction 超时");
    assert!(!takeover.is_finished(), "在途批写未结束时人工接管不得完成");
    let (operation_id, pending_transaction) = {
        let operations = pending["operations"]
            .as_object()
            .expect("takeover.pending operations");
        assert_eq!(operations.len(), 1, "接管登记应只有一笔在途批写");
        let (operation_id, pending_operation) = operations.iter().next().expect("在途批写登记");
        let pending_transaction = pending_operation["transaction"]
            .as_str()
            .expect("takeover.pending transaction")
            .to_owned();
        assert!(
            !pending_transaction.is_empty(),
            "takeover.pending 必须含真实 transaction"
        );
        (operation_id.clone(), pending_transaction)
    };

    release.send(()).expect("释放首个 Download 屏障");
    let response = tokio::time::timeout(std::time::Duration::from_secs(5), batch_task)
        .await
        .expect("批写完成超时")
        .expect("批写任务")
        .expect("批写应成功");
    let response_transaction = response
        .metadata()
        .get(p::TRANSACTION_HEADER)
        .expect("响应批次头")
        .to_str()
        .expect("响应批次头文本")
        .to_owned();
    assert_eq!(
        response_transaction, pending_transaction,
        "takeover.pending 记录的批次号应与响应头一致"
    );
    let result = response.into_inner();
    assert!(result.committed, "批写应成功提交");
    assert!(result.failure.is_empty(), "成功批写不应有失败原因");
    assert_eq!(result.written.len(), 1);

    let grant = tokio::time::timeout(std::time::Duration::from_secs(5), takeover)
        .await
        .expect("人工接管完成超时")
        .expect("人工接管任务")
        .expect("在途批写完成后人工接管应成功")
        .into_inner();
    assert_eq!(
        interactive_read_hex(&mut clients.reader, &grant.token, "0x1000", 2).await,
        "aabb",
        "接管完成后应能读回批写结果"
    );

    let audit_text =
        std::fs::read_to_string(harness.dir.join("takeover.jsonl")).expect("读取 takeover.jsonl");
    let lines = audit_text.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 1, "本次接管应写入一条审计");
    let audit = serde_json::from_str::<serde_json::Value>(lines[0]).expect("解析 takeover.jsonl");
    let operation = audit
        .get("operations")
        .and_then(|operations| operations.get(operation_id.as_str()))
        .expect("takeover.jsonl 应保留在途批写操作");
    assert_eq!(
        operation
            .get("transaction")
            .and_then(serde_json::Value::as_str),
        Some(response_transaction.as_str()),
        "takeover.jsonl 的 transaction 必须等于响应头"
    );
    assert_eq!(
        operation.get("outcome").and_then(serde_json::Value::as_str),
        Some("committed"),
        "接管审计的 outcome 应为 committed"
    );
    assert_eq!(
        audit
            .get("requires_review")
            .and_then(serde_json::Value::as_bool),
        Some(false),
        "已提交批写不需要人工复核"
    );
    assert!(
        !harness.dir.join("takeover.pending").exists(),
        "接管完成后应闭合 takeover.pending"
    );
    assert_eq!(
        downloads(&harness.trace),
        vec![(0x1000, vec![0xaa, 0xbb])],
        "真实批写只能向设备下载一次"
    );
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_batch_rollback_audit_is_separate_and_redacts_tokens() {
    interaction::failed_batch_rollback_audit_is_separate_and_redacts_tokens().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journal_result_failure_keeps_later_takeover_quarantined() {
    interaction::journal_result_failure_keeps_later_takeover_quarantined().await;
}

#[path = "transaction/interaction.rs"]
mod interaction;

#[path = "transaction/pages.rs"]
mod pages;

#[path = "transaction/recovery_boundaries.rs"]
mod recovery_boundaries;
