//! P3.03：批量写进行中强杀真实 openaped 进程，重启后核对 ECU、审计、
//! 未恢复项与零重复下发。
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::future::Future;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use openape_cal_core::hex;
use openape_proto as proto;
use openape_session::{AuditLog, read_snapshot};
use openape_sim_ecu::calibration::fixtures;
use openape_sim_ecu::{SimEcu, SimEcuConfig};
use openape_xcp::eth::HeaderMode;
use openape_xcp_proto::Command;
use tokio::net::UdpSocket;
use tokio::sync::{Notify, oneshot};
use tonic::Request;
use tonic::transport::{Channel, Endpoint};

const READY_TIMEOUT: Duration = Duration::from_secs(15);
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const CRASH_INDEX: usize = 12;

mod support;
use support::TestDir;

type Trace = Arc<Mutex<Vec<Command>>>;

struct Daemon {
    child: Option<Child>,
}

impl Daemon {
    fn spawn(state_dir: &Path, args: &[&OsStr]) -> Self {
        let executable = std::env::var_os("OPENAPE_TEST_DAEMON")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_openaped").into());
        let child = ProcessCommand::new(executable)
            .args(args)
            .arg("--state-dir")
            .arg(state_dir)
            .args(["--listen", "127.0.0.1:0", "--static-dir"])
            .arg(state_dir.join("missing-ui"))
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("应能启动真实 openaped 子进程");
        Self { child: Some(child) }
    }

    async fn endpoint(&mut self) -> String {
        let stdout = self
            .child
            .as_mut()
            .expect("openaped 尚未回收")
            .stdout
            .take()
            .expect("openaped stdout 应可接管");
        let reader = tokio::task::spawn_blocking(move || {
            let mut stdout = std::io::BufReader::new(stdout);
            let mut line = String::new();
            while stdout.read_line(&mut line)? != 0 {
                if line.contains("openaped 监听 http://") {
                    break;
                }
                line.clear();
            }
            std::thread::spawn(move || std::io::copy(&mut stdout, &mut std::io::sink()));
            Ok::<_, std::io::Error>(line)
        });
        let line = tokio::time::timeout(READY_TIMEOUT, reader)
            .await
            .expect("等待 openaped 就绪超时")
            .expect("读取 openaped stdout 的任务异常")
            .expect("读取 openaped stdout 失败");
        let Some((_, address)) = line.split_once("http://") else {
            panic!("openaped 未报告有效监听地址，stdout：{line:?}");
        };
        let address = address.trim();
        assert!(!address.is_empty(), "openaped 报告的监听地址为空：{line:?}");
        format!("http://{address}")
    }

    async fn connect(&mut self) -> Channel {
        let endpoint = self.endpoint().await;
        Endpoint::new(endpoint)
            .expect("监听地址应能构造成 tonic 端点")
            .connect_timeout(RPC_TIMEOUT)
            .connect()
            .await
            .expect("连接 openaped 失败")
    }

    fn crash(mut self) {
        let mut child = self.child.take().expect("受测进程存在");
        assert!(child.try_wait().expect("查询进程").is_none());
        child.kill().expect("强制结束受测进程");
        assert!(!child.wait().expect("回收进程").success());
    }

    fn stop(mut self) {
        self.reap();
    }

    fn reap(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.reap();
    }
}

async fn rpc<T>(future: impl Future<Output = Result<T, tonic::Status>>) -> T {
    tokio::time::timeout(RPC_TIMEOUT, future)
        .await
        .expect("gRPC 调用超时")
        .expect("gRPC 调用失败")
}

fn signed<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("x-openape-lease", token.parse().expect("写权令牌"));
    request
}

fn compact_hex(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase()
}

struct Entry {
    address: u32,
    original: Vec<u8>,
    replacement: Vec<u8>,
    request: proto::WriteRequest,
}

fn install_entries(ecu: &mut SimEcu) -> Vec<Entry> {
    fixtures()
        .iter()
        .map(|item| {
            let original = item.initial_raw.to_vec();
            let replacement = original
                .iter()
                .enumerate()
                .map(|(offset, byte)| byte.wrapping_add(1 + (offset as u8 % 7)))
                .collect::<Vec<_>>();
            ecu.poke(item.address, &original);
            let request = proto::WriteRequest {
                address: format!("{:#010x}", item.address),
                len: u32::try_from(original.len()).expect("夹具长度"),
                data_hex: hex::encode(&replacement),
                symbol: String::new(),
                actor: "ignored".to_owned(),
                ..Default::default()
            };
            Entry {
                address: item.address,
                original,
                replacement,
                request,
            }
        })
        .collect()
}

async fn serve_ecu(
    mut ecu: SimEcu,
    socket: Arc<UdpSocket>,
    trace: Trace,
    block_address: u32,
    trigger: oneshot::Sender<usize>,
    release: Arc<Notify>,
    inspect: oneshot::Sender<Vec<Vec<u8>>>,
) {
    let mut inspect = Some(inspect);
    let mode = HeaderMode::Headerless;
    let mut buffer = vec![0u8; 65536];
    let mut counter = 0u16;
    let mut mta = 0u32;
    let mut blocked = false;
    let mut trigger = Some(trigger);
    loop {
        let (received, peer) = socket.recv_from(&mut buffer).await.expect("模拟 ECU 收包");
        let packet = buffer[..received].to_vec();
        let message = mode.unwrap(&packet).expect("无头 UDP 载荷");
        let command = Command::decode(message).ok();
        if let Some(command) = &command {
            trace.lock().expect("记录 XCP 轨迹").push(command.clone());
            if let Command::SetMta { address, .. } = command {
                mta = *address;
            }
        }
        if !blocked
            && mta == block_address
            && let Some(Command::Download { data, .. }) = &command
        {
            blocked = true;
            let chunk_len = data.len();
            let response = ecu.handle_scenario(message);
            assert!(response.is_some(), "目标下载不应被故障丢弃");
            if let Some(trigger) = trigger.take() {
                let _ = trigger.send(chunk_len);
            }
            release.notified().await;
            // 仅模拟台架可用的独立只读探针。旧进程回收后才读，不经待核查的 daemon。
            if let Some(inspect) = inspect.take() {
                let values = fixtures()
                    .iter()
                    .map(|f| ecu.peek(f.address, f.initial_raw.len()).to_vec())
                    .collect();
                let _ = inspect.send(values);
            }
            continue;
        }
        let Some(response) = ecu.handle_scenario(message) else {
            continue;
        };
        counter = counter.wrapping_add(1);
        let packet = mode.wrap(&response.encode(), counter);
        socket.send_to(&packet, peer).await.expect("模拟 ECU 回包");
    }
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

fn snapshots_by_address(dir: &Path) -> BTreeMap<u32, Vec<u8>> {
    let mut paths = std::fs::read_dir(dir)
        .expect("读取快照目录")
        .map(|entry| entry.expect("读取快照项").path())
        .collect::<Vec<PathBuf>>();
    paths.sort();
    let mut by_address = BTreeMap::new();
    for path in paths {
        let snapshot = read_snapshot(&path).expect("快照可读回");
        assert_eq!(snapshot.entries().len(), 1, "批量写前快照只含单项");
        let entry = &snapshot.entries()[0];
        assert!(
            by_address
                .insert(entry.address().get(), entry.raw().to_vec())
                .is_none(),
            "同一批次的快照地址不应重复"
        );
    }
    by_address
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kill_daemon_mid_batch_reports_unrestored_and_never_replays() {
    verify_crash(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_takeover_stays_quarantined_until_independent_review() {
    verify_crash(true).await;
}

async fn verify_crash(takeover: bool) {
    let test_dir = TestDir::create(if takeover {
        "takeover-kill"
    } else {
        "transaction-kill"
    });
    let state_dir = test_dir.path().join("state");
    let socket = Arc::new(
        UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("模拟 ECU 应可绑定回环 UDP"),
    );
    let endpoint = socket.local_addr().expect("模拟 ECU 地址").to_string();
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    let entries = install_entries(&mut ecu);
    assert_eq!(entries.len(), 24, "混合夹具应覆盖 24 项");
    assert!(
        entries[CRASH_INDEX].original.len() > 6,
        "强杀目标必须能产生分块中途写入"
    );

    let trace: Trace = Arc::new(Mutex::new(Vec::new()));
    let (trigger_tx, trigger_rx) = oneshot::channel();
    let release = Arc::new(Notify::new());
    let (inspect, values) = oneshot::channel();
    let slave = tokio::spawn(serve_ecu(
        ecu,
        socket,
        Arc::clone(&trace),
        entries[CRASH_INDEX].address,
        trigger_tx,
        Arc::clone(&release),
        inspect,
    ));

    let args: [&OsStr; 2] = [OsStr::new("--xcp-udp"), OsStr::new(endpoint.as_str())];
    let mut daemon = Daemon::spawn(&state_dir, &args);
    let channel = daemon.connect().await;
    let mut lease = proto::write_lease_client::WriteLeaseClient::new(channel.clone());
    let grant = rpc(lease.acquire(proto::ActorRequest {
        kind: "human".into(),
        name: "kill-recovery".into(),
    }))
    .await
    .into_inner();
    let holder = grant.holder.expect("写权持有者").actor;
    let token = grant.token;
    let writes = entries.iter().map(|entry| entry.request.clone()).collect();
    let mut calibration = proto::calibration_client::CalibrationClient::new(channel.clone());
    let mut pending = tokio::spawn(async move {
        calibration
            .write_batch(signed(proto::BatchWriteRequest { writes }, &token))
            .await
    });
    let chunk_len = tokio::time::timeout(RPC_TIMEOUT, trigger_rx)
        .await
        .expect("等待写入中途触发超时")
        .expect("模拟 ECU 应收到目标项下载");
    assert!(
        chunk_len > 0 && chunk_len < entries[CRASH_INDEX].original.len(),
        "强杀点应位于当前项首个分块之后"
    );

    let marker = state_dir.join("takeover.pending");
    let operator = || proto::ActorRequest {
        kind: "human".into(),
        name: "review".into(),
    };
    if takeover {
        let mut clients = proto::interaction_client::InteractionClient::new(channel.clone());
        let mut attempt = Box::pin(clients.take_over(operator()));
        tokio::select! {
            result = &mut attempt => panic!("批写仍阻塞时接管提前结束: {result:?}"),
            () = async {
                loop {
                    if std::fs::read(&marker).is_ok_and(|bytes| bytes.ends_with(b"\n")) { break; }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            } => {}
            () = tokio::time::sleep(RPC_TIMEOUT) => panic!("接管未登记"),
        }
        // 丢弃接管方的请求，由运维停止仍阻塞的旧执行单元。
    }
    daemon.crash();
    release.notify_one();
    match tokio::time::timeout(Duration::from_secs(5), &mut pending).await {
        Ok(_) => {}
        Err(_) => {
            pending.abort();
            let _ = pending.await;
        }
    }

    let downloads_at_crash = downloads(&trace);
    let prior_downloads: usize = entries[..CRASH_INDEX]
        .iter()
        .map(|entry| entry.replacement.len().div_ceil(chunk_len))
        .sum();
    assert_eq!(
        downloads_at_crash.len(),
        prior_downloads + 1,
        "强杀应正好停在当前项首个分块"
    );
    assert_eq!(
        downloads_at_crash.last().expect("至少有一次下载"),
        &(
            entries[CRASH_INDEX].address,
            entries[CRASH_INDEX].replacement[..chunk_len].to_vec()
        )
    );
    for entry in &entries[..=CRASH_INDEX] {
        let original_prefix = &entry.original[..chunk_len.min(entry.original.len())];
        assert!(
            !downloads_at_crash
                .iter()
                .any(|(address, data)| *address == entry.address
                    && data.as_slice() == original_prefix),
            "强杀前不应开始回滚写原值：{:#010x}",
            entry.address
        );
    }

    let snapshots = snapshots_by_address(&state_dir.join("snapshots"));
    assert_eq!(
        snapshots.len(),
        CRASH_INDEX + 1,
        "仅已开始的项目留下写前快照"
    );
    for entry in &entries[..=CRASH_INDEX] {
        assert_eq!(
            snapshots.get(&entry.address),
            Some(&entry.original),
            "写前快照应保存原值：{:#010x}",
            entry.address
        );
    }
    for entry in &entries[CRASH_INDEX + 1..] {
        assert!(
            !snapshots.contains_key(&entry.address),
            "未开始项不应有写前快照：{:#010x}",
            entry.address
        );
    }

    let audit_path = state_dir.join("write-audit.jsonl");
    let audit_file_before_restart = std::fs::read(&audit_path).expect("强杀前应已有逐项审计");
    let audit_records = AuditLog::open(&state_dir)
        .expect("打开审计日志")
        .tagged_records()
        .expect("读回审计日志");
    let batch = audit_records
        .first()
        .and_then(|(id, _)| id.as_deref())
        .expect("强杀前的批次标识");
    assert_eq!(
        audit_records.len(),
        CRASH_INDEX,
        "强杀前只有已完成读回的项留下审计"
    );
    for ((id, record), entry) in audit_records.iter().zip(&entries[..CRASH_INDEX]) {
        assert_eq!(id.as_deref(), Some(batch));
        assert_eq!(record.address.get(), entry.address);
        assert_eq!(record.before, entry.original);
        assert_eq!(record.after, entry.replacement);
        assert_eq!(record.actor, holder);
    }

    if takeover {
        let registration = std::fs::read_to_string(&marker).expect("中断接管记录");
        assert!(registration.contains(batch));
        let prior = trace.lock().expect("轨迹").len();
        let mut isolated = Daemon::spawn(&state_dir, &args);
        let connection = isolated.connect().await;
        let mut interaction = proto::interaction_client::InteractionClient::new(connection.clone());
        let mut writer = proto::write_client::WriteClient::new(connection);
        assert_eq!(
            rpc(writer.list_audit(proto::Empty {}))
                .await
                .into_inner()
                .entries
                .len(),
            CRASH_INDEX
        );
        assert_eq!(
            interaction
                .acquire(operator())
                .await
                .expect_err("不得重新授权")
                .code(),
            tonic::Code::FailedPrecondition
        );
        assert_eq!(
            interaction
                .take_over(operator())
                .await
                .expect_err("不得绕行")
                .code(),
            tonic::Code::FailedPrecondition
        );
        isolated.stop();
        assert_eq!(
            trace.lock().expect("轨迹").len(),
            prior,
            "隔离启动不得连接或下发"
        );
        let measured = tokio::time::timeout(RPC_TIMEOUT, values)
            .await
            .expect("探针超时")
            .expect("独立读回");
        assert_eq!(measured.len(), entries.len());
        for (index, (actual, entry)) in measured.iter().zip(&entries).enumerate() {
            let mut expected = entry.original.clone();
            if index < CRASH_INDEX {
                expected.clone_from(&entry.replacement);
            }
            if index == CRASH_INDEX {
                expected[..chunk_len].copy_from_slice(&entry.replacement[..chunk_len]);
            }
            assert_eq!(actual, &expected, "核查第 {index} 项");
        }
        assert_eq!(
            std::fs::read_to_string(&marker).expect("保留登记"),
            registration
        );
        std::fs::rename(&marker, test_dir.path().join("reviewed.json"))
            .expect("模拟操作员核对后停服留档");
    }
    let mut restarted = Daemon::spawn(&state_dir, &args);
    let channel = restarted.connect().await;

    if takeover {
        let mut interaction = proto::interaction_client::InteractionClient::new(channel.clone());
        let grant = rpc(interaction.acquire(operator())).await.into_inner();
        let mut request = Request::new(proto::Empty {});
        request
            .metadata_mut()
            .insert("x-openape-interaction", grant.token.parse().expect("令牌"));
        rpc(interaction.release(request)).await;
    }
    let mut project = proto::project_client::ProjectClient::new(channel.clone());
    let faults = rpc(project.list_faults(proto::Empty {}))
        .await
        .into_inner()
        .faults;
    let write_faults = faults
        .iter()
        .filter(|fault| fault.message.contains("标定写事务"))
        .collect::<Vec<_>>();
    assert_eq!(
        write_faults.len(),
        CRASH_INDEX + 1,
        "应逐项列出未恢复或结果未知项：{write_faults:?}"
    );
    for entry in &entries[..=CRASH_INDEX] {
        let needle = format!("{:#010x}", entry.address);
        assert!(
            write_faults
                .iter()
                .any(|fault| fault.message.contains(&needle)),
            "未恢复清单缺少 {needle}：{write_faults:?}"
        );
    }
    for entry in &entries[CRASH_INDEX + 1..] {
        let needle = format!("{:#010x}", entry.address);
        assert!(
            write_faults
                .iter()
                .all(|fault| !fault.message.contains(&needle)),
            "未触碰项不应列为未恢复：{needle}"
        );
    }
    let target_needle = format!("{:#010x}", entries[CRASH_INDEX].address);
    let target_fault = write_faults
        .iter()
        .find(|fault| fault.message.contains(&target_needle))
        .expect("当前项故障");
    assert!(
        target_fault.message.contains("结果未知"),
        "当前项应标明结果未知：{}",
        target_fault.message
    );
    assert!(
        write_faults
            .iter()
            .all(|fault| fault.hint.contains("禁止自动重放")),
        "未恢复项必须带禁止重放提示"
    );

    let mut writer = proto::write_client::WriteClient::new(channel.clone());
    let mut query = Request::new(proto::Empty {});
    query.metadata_mut().insert(
        proto::TRANSACTION_HEADER,
        batch.parse().expect("合法批次号"),
    );
    let filtered = rpc(writer.list_audit(query)).await;
    assert_eq!(
        filtered
            .metadata()
            .get(proto::TRANSACTION_HEADER)
            .expect("有效的批次元数据"),
        batch
    );
    let audit = rpc(writer.list_audit(proto::Empty {})).await.into_inner();
    assert_eq!(filtered.into_inner(), audit);
    assert_eq!(
        audit.entries.len(),
        CRASH_INDEX,
        "重启不得新增审计或自动补写回滚"
    );
    for entry in &entries[..CRASH_INDEX] {
        let address = format!("{:#010x}", entry.address);
        let record = audit
            .entries
            .iter()
            .find(|record| record.address == address)
            .expect("逐项审计");
        assert_eq!(record.actor, holder);
        assert_eq!(
            compact_hex(&record.before_hex),
            hex::encode(&entry.original)
        );
        assert_eq!(
            compact_hex(&record.after_hex),
            hex::encode(&entry.replacement)
        );
    }
    assert_eq!(
        std::fs::read(&audit_path).expect("重启后读回审计文件"),
        audit_file_before_restart,
        "重启与核对不得改变审计日志"
    );

    let mut reader = proto::session_client::SessionClient::new(channel.clone());
    for (index, entry) in entries.iter().enumerate() {
        let expected = if index < CRASH_INDEX {
            entry.replacement.clone()
        } else if index == CRASH_INDEX {
            let mut partial = entry.original.clone();
            partial[..chunk_len].copy_from_slice(&entry.replacement[..chunk_len]);
            partial
        } else {
            entry.original.clone()
        };
        let actual = rpc(reader.read_memory(Request::new(proto::ReadRequest {
            address: format!("{:#010x}", entry.address),
            len: u32::try_from(expected.len()).expect("夹具长度"),
        })))
        .await
        .into_inner()
        .data_hex;
        assert_eq!(
            compact_hex(&actual),
            hex::encode(&expected),
            "重启后第 {index} 项 ECU 状态不符"
        );
    }

    assert_eq!(
        downloads(&trace),
        downloads_at_crash,
        "重启后不得重放旧批次，也不得自动回滚写 ECU"
    );

    restarted.stop();
    release.notify_one();
    slave.abort();
    let _ = slave.await;
    test_dir.cleanup().expect("清理临时目录");
}
