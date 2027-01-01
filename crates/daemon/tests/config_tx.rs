//! 验收（M9-02）：配置驱动接入的运行时校验、原子应用、回滚与有效配置回读。
//!
//! 全部用例都在**不碰硬件**的前提下跑：状态由 `AppState::idle` 加状态目录组成，
//! 配置提交走的是生产同一条路径（守卫、快照、账本、一次发布）。
//! 在线用例通过独立回环 UDP 模拟 ECU 核对真实命令及采集事件。
#![allow(clippy::expect_used)]

use std::path::Path;
use std::sync::{Arc, Mutex};

use clap::Parser;
use openape_cal_core::adapter::{ConfigRevision, DaemonInstanceId, EventData, StreamMetadata};
use openape_cal_core::{Address, SourceMode, Symbol, Timestamp};
use openape_daemon::service::{AppState, OpenApeService};
use openape_diag::Metrics;
use openape_proto::{
    self as p, adapter_config_server::AdapterConfig as _, configuration_server::Configuration as _,
    write_lease_server::WriteLease as _, write_server::Write as _,
};
use openape_session::{
    AuditLog, AuditRecord, ConfigLedger, ConfigSnapshot, DeviceState, IntentKind, JournalRecord,
    OperationId, SnapshotStore, TxOutcome,
};
use openape_xcp_proto::Command;
use tokio::net::UdpSocket;
use tonic::{Code, Request};

/// v2 配置：连接 + 适配配置 + 两个字段。
const V2: &str = r#"
schema_version = 2

channel = "vcan0"

[adapter]
source_id = "bench-a"
timeout_ms = 150
reconnect_attempts = 2
reconnect_delay_ms = 40

[[adapter.fields]]
id = "rpm"
can_id = 0x123
extended = false
frame_len = 8
start_bit = 0
width = 16
endian = "little"
signed = false
scale = 0.5
offset = 3.0

[[adapter.fields]]
id = "mode"
can_id = 0x123
extended = false
frame_len = 8
start_bit = 16
width = 8
endian = "little"
signed = false
"#;

fn state_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "openape-config-tx-{}-{:?}-{name}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir
}

/// 一台不碰硬件的 daemon：状态目录已接上，配置事务可提交。
fn daemon(dir: &std::path::Path) -> OpenApeService {
    let mut state = AppState::idle(Arc::new(Metrics::new()));
    state.bind_state_dir(dir).expect("状态目录可用");
    OpenApeService::new(Arc::new(state))
}

// 比较有效配置、校验后的配置快照、配置账本和独立的标定写审计。
#[derive(Debug, PartialEq)]
struct Evidence {
    view: p::EffectiveAdapterConfig,
    snapshots: std::collections::BTreeMap<String, ConfigSnapshot>,
    records: Vec<JournalRecord>,
    audit: Option<Vec<u8>>,
}

async fn effective(service: &OpenApeService) -> p::EffectiveAdapterConfig {
    service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读有效配置")
        .into_inner()
}

async fn evidence(service: &OpenApeService, dir: &Path) -> Evidence {
    assert!(dir.join(openape_session::config_tx::SNAPSHOT_DIR).is_dir());
    let store = SnapshotStore::open(dir).expect("快照库");
    let mut snapshots = std::collections::BTreeMap::new();
    for id in store.operations().expect("列出快照") {
        let snapshot = store.read(&id).expect("快照可读且校验通过");
        assert_eq!(snapshot.operation_id(), id.as_str());
        snapshots.insert(id.to_string(), snapshot);
    }
    assert_eq!(
        std::fs::read_dir(store.dir()).expect("快照目录").count(),
        snapshots.len(),
        "快照库存在未登记条目"
    );
    let ledger = ConfigLedger::open(dir).expect("配置账本");
    let log = AuditLog::open(dir).expect("写审计");
    Evidence {
        view: effective(service).await,
        snapshots,
        records: ledger.records().expect("读取配置账本"),
        audit: log
            .path()
            .try_exists()
            .expect("检查写审计")
            .then(|| std::fs::read(log.path()).expect("读取写审计")),
    }
}

// 原子改名被占位目录拒绝时，当前实现可能留下本次临时件。先核对再清理，
// 不把临时件算成正式快照，也不删除其他操作的文件。
fn remove_snapshot_blocker(blocker: &Path) {
    std::fs::remove_dir(blocker).expect("占位目录应仍存在且为空");
    let temp = blocker.with_file_name(".op-blocked.json.tmp");
    if temp.try_exists().expect("检查临时件") {
        let bytes = std::fs::read(&temp).expect("读取临时件");
        let pending: ConfigSnapshot = serde_json::from_slice(&bytes).expect("临时快照");
        pending.verify().expect("临时快照完整");
        assert_eq!(pending.operation_id(), "op-blocked");
        std::fs::remove_file(temp).expect("清理本次临时件");
    }
}

fn assert_refused(result: &p::ConfigCommitResult, view: &p::EffectiveAdapterConfig) {
    assert!(!result.committed);
    assert_eq!(result.device_state, DeviceState::NotDispatched.label());
    assert_eq!(result.revision, view.config_revision);
    assert_eq!(result.digest, view.digest);
    assert_eq!(result.config.as_ref(), Some(view));
}

fn assert_commit(
    before: &Evidence,
    after: &Evidence,
    result: &p::ConfigCommitResult,
    id: &str,
    device: DeviceState,
) {
    assert!(result.committed && result.code.is_empty(), "{result:?}");
    assert_eq!(result.operation_id, id);
    assert_eq!(result.device_state, device.label());
    assert_eq!(result.config.as_ref(), Some(&after.view));
    assert_eq!(result.revision, before.view.config_revision + 1);
    assert_eq!(result.revision, after.view.config_revision);
    assert_eq!(result.digest, after.view.digest);
    assert_eq!(before.audit, after.audit, "配置提交不得产生标定写审计");
    assert_eq!(after.snapshots.len(), before.snapshots.len() + 1);
    for (name, old) in &before.snapshots {
        assert_eq!(after.snapshots.get(name), Some(old));
    }
    let saved = after.snapshots.get(id).expect("本次提交的快照");
    assert_eq!(saved.actor(), "human:alice");
    assert_eq!(saved.revision_before(), before.view.config_revision);
    assert_eq!(saved.revision_after(), Some(result.revision));
    assert_eq!(openape_session::digest(saved.before()), before.view.digest);
    assert_eq!(openape_session::digest(saved.after()), after.view.digest);
    assert!(after.records.starts_with(&before.records));
    let added = &after.records[before.records.len()..];
    let [
        JournalRecord::Intent {
            operation_id,
            actor,
            kind,
            snapshot,
            snapshot_digest,
            ..
        },
        JournalRecord::Result {
            operation_id: closed,
            outcome,
            device: recorded,
            revision_after,
            ..
        },
    ] = added
    else {
        panic!("每次变更必须恰好追加意图和结果：{added:?}");
    };
    assert_eq!(operation_id, id);
    assert_eq!(closed, id);
    assert_eq!(actor, saved.actor());
    assert_eq!(snapshot, id);
    assert_eq!(snapshot_digest, &result.digest);
    assert_eq!(*outcome, TxOutcome::Applied);
    assert_eq!(*recorded, device);
    assert_eq!(*revision_after, Some(result.revision));
    if device == DeviceState::Confirmed {
        assert_eq!(*kind, IntentKind::Device);
    } else {
        assert_eq!(*kind, IntentKind::Software);
        assert!(saved.layouts_before().is_empty() && saved.layouts_after().is_empty());
    }
}

// 从站发完应答才记延迟样本。这里在转发请求前计数，避免回执已到而计数尚未更新。
// 模拟 ECU 继续使用原有 serve_udp 的调度和应答，反向 DTO 不计作主站命令。
#[derive(Default)]
struct Commands(Arc<Mutex<Vec<Command>>>);

impl Commands {
    fn count(&self) -> usize {
        self.0.lock().expect("读取命令轨迹").len()
    }

    fn assert_reconfigured(&self, start: usize, event: u16) {
        let commands = self.0.lock().expect("读取重配轨迹");
        let slice = &commands[start..];
        let modes: Vec<_> = slice
            .iter()
            .filter_map(|cmd| match cmd {
                Command::SetDaqListMode {
                    daq_list,
                    event,
                    prescaler,
                    ..
                } => Some((*daq_list, *event, *prescaler)),
                _ => None,
            })
            .collect();
        assert_eq!(modes, [(0, event, 1)]);
        let resets = slice
            .iter()
            .filter(|c| matches!(c, Command::FreeDaq))
            .count();
        assert_eq!(resets, 1);
    }

    async fn serve(
        &self,
        ecu: openape_sim_ecu::SimEcu,
        relay: Arc<UdpSocket>,
    ) -> tokio::task::JoinHandle<()> {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.expect("从站端口"));
        let endpoint = socket.local_addr().expect("从站地址");
        let commands = Arc::clone(&self.0);
        tokio::spawn(async move {
            let server = openape_sim_ecu::serve_udp(
                ecu,
                socket,
                Arc::new(Metrics::new()),
                openape_xcp::eth::HeaderMode::Headerless,
            );
            let forward = async {
                let mut client = None;
                let mut bytes = [0u8; 4096];
                loop {
                    let (size, from) = relay.recv_from(&mut bytes).await.expect("回环收包");
                    let packet = &bytes[..size];
                    let to = if from == endpoint {
                        client.expect("响应前应先收到主站请求")
                    } else {
                        client = Some(from);
                        let command = Command::decode(packet).expect("解析无头 XCP 请求");
                        commands.lock().expect("记录命令").push(command);
                        endpoint
                    };
                    relay.send_to(packet, to).await.expect("回环转发");
                }
            };
            tokio::select! {
                result = server => panic!("模拟 ECU 意外退出：{result:?}"),
                _ = forward => panic!("回环转发意外退出"),
            }
        })
    }
}

fn assert_layout_change(evidence: &Evidence, id: &str, from: u16, to: u16) {
    let snapshot = evidence.snapshots.get(id).expect("设备配置快照");
    for (layouts, event) in [
        (snapshot.layouts_before(), from),
        (snapshot.layouts_after(), to),
    ] {
        let [layout] = layouts else {
            panic!("应只有一张 DAQ 表：{layouts:?}");
        };
        assert_eq!((layout.event, layout.prescaler), (event, 1));
        let [odt] = layout.odts.as_slice() else {
            panic!("obs_flags 应占一个 ODT");
        };
        assert_eq!(odt.pid, 0);
        assert_eq!(odt.signal_lens, [2]);
    }
}

async fn stream_metadata(state: &AppState) -> StreamMetadata {
    let link = state.link().await;
    let capture = link.capture().expect("建链时已起泵");
    let metadata = capture.events().expect("事件流").metadata().clone();
    assert_eq!(metadata.instance(), state.instance());
    assert!(metadata.epoch().get() > 0);
    metadata
}

// 提交返回后才订阅，避免把此前排队的老帧当成新配置的样本。
async fn dto_sequence(state: &AppState, stream: &StreamMetadata, revision: u64) -> u64 {
    let mut reader = {
        let link = state.link().await;
        let capture = link.capture().expect("采集仍在运行");
        capture.events().expect("采集事件").subscribe()
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let record = reader.recv().await.expect("采集流未结束");
            let event = record.event();
            if let EventData::XcpDto(dto) = event.data() {
                assert_eq!(dto.pid(), 0);
                assert_eq!(dto.payload(), &[1, 2]);
                let identity = event.identity();
                assert_eq!(identity.instance(), stream.instance());
                assert_eq!(identity.source(), stream.source());
                assert_eq!(identity.epoch(), stream.epoch());
                assert_eq!(event.config_revision().get(), revision);
                return identity.seq().get();
            }
        }
    })
    .await
    .expect("等待当前配置的 DTO 超时")
}

fn commit_request(toml: &str, operation: &str, revision: u64) -> Request<p::ConfigCommitRequest> {
    Request::new(p::ConfigCommitRequest {
        toml: toml.to_owned(),
        operation_id: operation.to_owned(),
        actor: "human:alice".to_owned(),
        instance_id: String::new(),
        expected_revision: revision,
        expected_epoch: None,
    })
}

/// 并发用例里一个候选配置的期望有效值。
#[derive(Clone)]
struct ExpectedConfig {
    toml: String,
    digest: String,
    revision: u64,
    source_id: String,
    field_id: String,
    scale: f64,
    offset: f64,
}

/// 从 V2 夹具派生候选：来源、首字段 id、比例与偏置都随位置变化。
fn variant_config(round: u64, writer: usize, writers: usize) -> String {
    let index = round as usize * writers + writer;
    let source_id = format!("bench-r{round}-w{writer}");
    let field_id = format!("rpm-r{round}-w{writer}");
    let scale = 0.25 * ((2 * index + 1) as f64);
    let offset = 3.0 + scale;
    V2.replace(
        "source_id = \"bench-a\"",
        &format!("source_id = \"{source_id}\""),
    )
    .replace("id = \"rpm\"", &format!("id = \"{field_id}\""))
    .replace("scale = 0.5", &format!("scale = {scale}"))
    .replace("offset = 3.0", &format!("offset = {offset}"))
}

fn expected_config(toml: String, revision: u64) -> ExpectedConfig {
    let parsed = openape_daemon::config::BootConfig::from_toml(&toml).expect("候选配置可解析");
    let fields = parsed.adapter().fields().fields();
    assert_eq!(fields.len(), 2, "V2 夹具应有两个字段");
    ExpectedConfig {
        digest: parsed.digest(),
        source_id: parsed.adapter().source_id().as_str().to_owned(),
        field_id: fields[0].id().as_str().to_owned(),
        scale: fields[0].scale(),
        offset: fields[0].offset(),
        toml,
        revision,
    }
}

fn assert_consistent_view(view: &p::EffectiveAdapterConfig, expected: &[ExpectedConfig]) {
    let parsed =
        openape_daemon::config::BootConfig::from_toml(&view.toml).expect("回读的 TOML 必须可解析");
    assert_eq!(
        parsed.digest(),
        view.digest,
        "回读摘要必须与同一视图的 TOML 一致"
    );
    if view.config_revision == 0 {
        assert_eq!(view.source_id, "default", "初始来源应为旧单源投影");
        assert!(view.fields.is_empty(), "初始有效配置不应有字段");
        assert_eq!(
            view.digest,
            openape_daemon::config::BootConfig::default().digest(),
            "初始摘要应为默认配置摘要"
        );
        return;
    }
    let matched = expected
        .iter()
        .find(|candidate| candidate.digest == view.digest)
        .unwrap_or_else(|| panic!("回读摘要不属于任何候选配置：{}", view.digest));
    assert_eq!(view.config_revision, matched.revision, "代次与摘要必须同源");
    assert_eq!(view.source_id, matched.source_id, "来源与摘要必须同源");
    assert_eq!(view.fields.len(), 2, "字段映射不能半发布");
    assert_eq!(
        view.fields[0].id, matched.field_id,
        "首字段 id 与摘要必须同源"
    );
    assert_eq!(
        view.fields[0].scale, matched.scale,
        "首字段比例与摘要必须同源"
    );
    assert_eq!(
        view.fields[0].offset, matched.offset,
        "首字段偏置与摘要必须同源"
    );
    assert_eq!(view.fields[1].id, "mode", "次字段应保持夹具原样");
    assert_eq!(view.channel, "vcan0", "连接通道不能与摘要错位");
}

#[tokio::test]
async fn a_dry_run_check_opens_nothing_writes_nothing_and_keeps_the_revision() {
    let dir = state_dir("dry-run");
    let service = daemon(&dir);
    let baseline = evidence(&service, &dir).await;
    let before = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(before.config_revision, 0);
    assert!(before.fields.is_empty(), "启动时没有字段映射");

    let check = service
        .check(Request::new(p::ConfigDocument {
            toml: V2.to_owned(),
        }))
        .await
        .expect("dry-run 不报错")
        .into_inner();
    assert!(check.valid, "{}", check.message);
    assert_eq!(evidence(&service, &dir).await, baseline);
    assert_eq!(check.change_class, "reconnect", "来源变动要求断开");
    assert_eq!(check.digest.len(), 64, "摘要是 sha256 十六进制");
    assert!(
        check
            .origins
            .iter()
            .any(|item| item == "adapter.source_id=file"),
        "字段来源要逐项给出：{:?}",
        check.origins
    );

    // 不开设备、不写文件、不换代次。
    let after = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(after.config_revision, 0);
    assert_eq!(after.digest, before.digest);
    assert_eq!(after.toml, before.toml);
    let snapshots = dir.join(openape_session::config_tx::SNAPSHOT_DIR);
    assert!(
        std::fs::read_dir(&snapshots)
            .expect("快照目录已建")
            .next()
            .is_none(),
        "dry-run 不写快照"
    );
    let ledger = ConfigLedger::open(&dir).expect("账本");
    assert!(ledger.records().expect("读回").is_empty(), "dry-run 不记账");
}

#[tokio::test]
async fn apply_publishes_config_mapping_digest_and_revision_once() {
    let dir = state_dir("apply");
    let service = daemon(&dir);
    let applied = service
        .apply(commit_request(V2, "op-apply", 0))
        .await
        .expect("调用成功")
        .into_inner();
    assert!(applied.committed, "{}：{}", applied.code, applied.message);
    assert_eq!(applied.change_class, "reconnect");
    assert_eq!(applied.device_state, DeviceState::NotDispatched.label());
    assert_eq!(applied.revision, 1, "一次发布就一个代次");
    assert_eq!(applied.digest.len(), 64);

    // 有效配置回读：配置、映射、摘要与代次一起给。
    let view = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(view.config_revision, 1);
    assert_eq!(view.digest, applied.digest);
    assert_eq!(view.source_id, "bench-a");
    assert_eq!(view.timeout_ms, Some(150));
    assert_eq!(view.reconnect_attempts, 2);
    assert_eq!(view.reconnect_delay_ms, 40);
    assert_eq!(view.fields.len(), 2);
    assert_eq!(view.fields[0].id, "rpm");
    assert_eq!(view.fields[0].scale, 0.5);
    assert_eq!(view.fields[0].offset, 3.0);
    assert_eq!(view.fields[1].id, "mode");
    assert!(
        view.toml.starts_with("schema_version = 2\n"),
        "{}",
        view.toml
    );
    assert_eq!(view.channel, "vcan0");

    // 快照与账本都落了盘。
    let snapshots = SnapshotStore::open(&dir).expect("快照库");
    let operation = OperationId::new("op-apply").expect("合法");
    let snapshot = snapshots.read(&operation).expect("快照可读且摘要对得上");
    assert_eq!(snapshot.operation_id(), "op-apply");
    assert_eq!(snapshot.actor(), "human:alice");
    assert_eq!(snapshot.source_id(), "bench-a");
    assert_eq!(snapshot.device(), "channel:vcan0");
    assert_eq!(snapshot.revision_before(), 0);
    assert_eq!(snapshot.revision_after(), Some(1));
    assert!(
        snapshot.before().contains("connection.kind=idle"),
        "{}",
        snapshot.before()
    );
    assert!(snapshot.after().contains("adapter.source_id=\"bench-a\""));
    assert!(
        !snapshot.after().to_lowercase().contains("token"),
        "快照不得保存令牌"
    );
    let ledger = ConfigLedger::open(&dir).expect("账本");
    let records = ledger.records().expect("读回");
    assert_eq!(records.len(), 2, "一条意图一条结果：{records:?}");
    assert!(ledger.scan_open().expect("扫描").is_empty(), "已结案");
}

#[tokio::test]
async fn the_same_value_does_not_bump_the_revision() {
    let dir = state_dir("same-value");
    let service = daemon(&dir);
    let first = service
        .apply(commit_request(V2, "op-1", 0))
        .await
        .expect("调用")
        .into_inner();
    assert_eq!(first.revision, 1);
    // 同一份值（另加注释与空白）再提交一次：不递增代次。
    let again = service
        .apply(commit_request(
            &format!("# 注释不影响摘要\n{V2}\n\n"),
            "op-2",
            1,
        ))
        .await
        .expect("调用")
        .into_inner();
    assert!(again.committed, "同值仍算提交成功：{}", again.message);
    assert_eq!(again.change_class, "unchanged");
    assert_eq!(again.revision, 1, "同值不递增");
    let restored = service
        .rollback(commit_request("", "op-rb-after-noop", 1))
        .await
        .expect("回滚")
        .into_inner();
    assert_eq!(restored.revision, 2, "同值提交不能覆盖回滚目标");
    assert_eq!(restored.config.expect("回读").source_id, "default");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_commits_and_effective_readbacks_stay_on_one_published_config() {
    const ROUNDS: u64 = 4;
    const WRITERS: usize = 4;
    const READERS: usize = 3;
    const READS_PER_READER: usize = 32;

    let dir = state_dir("concurrent-consistency");
    let service = Arc::new(daemon(&dir));
    let initial = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("初始回读")
        .into_inner();
    assert_eq!(initial.config_revision, 0);

    let expected = Arc::new(
        (0..ROUNDS)
            .flat_map(|round| {
                (0..WRITERS).map(move |writer| {
                    expected_config(variant_config(round, writer, WRITERS), round + 1)
                })
            })
            .collect::<Vec<_>>(),
    );
    assert_consistent_view(&initial, expected.as_slice());

    for round in 0..ROUNDS {
        let round_offset = round as usize * WRITERS;
        let barrier = Arc::new(tokio::sync::Barrier::new(WRITERS + READERS));

        let mut writer_tasks = Vec::with_capacity(WRITERS);
        for writer in 0..WRITERS {
            let service = Arc::clone(&service);
            let barrier = Arc::clone(&barrier);
            let expected = Arc::clone(&expected);
            let index = round_offset + writer;
            let operation = format!("op-r{round}-w{writer}");
            writer_tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let result = service
                    .apply(commit_request(&expected[index].toml, &operation, round))
                    .await
                    .expect("并发提交调用")
                    .into_inner();
                (index, result)
            }));
        }

        let mut reader_tasks = Vec::with_capacity(READERS);
        for _ in 0..READERS {
            let service = Arc::clone(&service);
            let barrier = Arc::clone(&barrier);
            let expected = Arc::clone(&expected);
            reader_tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                for _ in 0..READS_PER_READER {
                    let view = service
                        .effective(Request::new(p::Empty {}))
                        .await
                        .expect("并发回读")
                        .into_inner();
                    assert_consistent_view(&view, expected.as_slice());
                }
            }));
        }

        let mut results = Vec::with_capacity(WRITERS);
        for task in writer_tasks {
            results.push(task.await.expect("提交任务"));
        }
        for task in reader_tasks {
            task.await.expect("回读任务");
        }

        let winners: Vec<usize> = results
            .iter()
            .enumerate()
            .filter_map(|(position, (_, result))| result.committed.then_some(position))
            .collect();
        assert_eq!(
            winners.len(),
            1,
            "第 {round} 轮同基线并发提交只允许成功一次"
        );
        let winner_position = winners[0];
        let (winner_index, winner_result) = &results[winner_position];
        let winner = &expected[*winner_index];
        assert_eq!(winner_result.revision, round + 1, "成功提交只换代一次");
        assert_eq!(winner_result.digest, winner.digest, "成功结果要报告新摘要");
        assert_eq!(winner_result.change_class, "reconnect", "换来源要求断开");
        assert_eq!(
            winner_result.device_state,
            DeviceState::NotDispatched.label()
        );

        for (position, (_, result)) in results.iter().enumerate() {
            let committed_view = result.config.as_ref().expect("提交结果应带回有效配置");
            assert_consistent_view(committed_view, expected.as_slice());
            if position == winner_position {
                continue;
            }
            assert!(!result.committed, "同基线其余提交不得成功");
            assert_eq!(result.code, "stale_revision", "其余提交按陈旧代次拒绝");
            assert_eq!(result.revision, round + 1, "拒绝结果要报告当前代次");
            assert_eq!(result.digest, winner.digest, "拒绝结果要报告当前有效摘要");
            assert_eq!(result.device_state, DeviceState::NotDispatched.label());
        }

        let view = service
            .effective(Request::new(p::Empty {}))
            .await
            .expect("每轮提交后回读")
            .into_inner();
        assert_consistent_view(&view, expected.as_slice());
        assert_eq!(view.config_revision, round + 1);
        assert_eq!(view.digest, winner.digest);
        assert_eq!(view.source_id, winner.source_id);
        assert_eq!(view.fields[0].id, winner.field_id);
        assert_eq!(view.fields[0].scale, winner.scale);
        assert_eq!(view.fields[0].offset, winner.offset);
    }
}

#[tokio::test]
async fn a_stale_or_mismatched_request_is_refused_with_zero_dispatch_and_zero_publish() {
    let dir = state_dir("refusal");
    let service = daemon(&dir);
    // 实例与摘要先记下来，拒绝之后要一模一样。
    let before = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    let snapshots_before = std::fs::read_dir(dir.join(openape_session::config_tx::SNAPSHOT_DIR))
        .expect("目录")
        .count();

    // 1. 基线代次不对（并发同基线只成功一个）。
    let applied = service
        .apply(commit_request(V2, "op-first", 0))
        .await
        .expect("调用")
        .into_inner();
    assert!(applied.committed);
    let published = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(published.config_revision, 1);

    // 第二条基于同一个基线（0）：被守卫拒。
    let baseline = evidence(&service, &dir).await;
    let second = service
        .apply(commit_request(
            &V2.replace("source_id = \"bench-a\"", "source_id = \"bench-b\""),
            "op-second",
            0,
        ))
        .await
        .expect("调用")
        .into_inner();
    assert!(!second.committed);
    assert_eq!(second.code, "stale_revision");
    assert_refused(&second, &baseline.view);
    assert_eq!(evidence(&service, &dir).await, baseline);
    assert!(
        second.next_action.contains("重新校验"),
        "{}",
        second.next_action
    );
    assert_eq!(second.revision, 1, "拒绝不改代次");
    assert_eq!(second.digest, published.digest, "拒绝不换摘要");
    assert_eq!(second.device_state, DeviceState::NotDispatched.label());

    // 2. 实例标识不对。
    let wrong_instance = service
        .apply(Request::new(p::ConfigCommitRequest {
            toml: V2.replace("timeout_ms = 150", "timeout_ms = 151"),
            operation_id: "op-third".to_owned(),
            actor: "ai:bot".to_owned(),
            instance_id: DaemonInstanceId::new("another-instance")
                .expect("合法")
                .to_string(),
            expected_revision: 1,
            expected_epoch: None,
        }))
        .await
        .expect("调用")
        .into_inner();
    assert!(!wrong_instance.committed);
    assert_eq!(wrong_instance.code, "stale_instance");
    assert_refused(&wrong_instance, &baseline.view);
    assert_eq!(evidence(&service, &dir).await, baseline);

    // 3. 拒绝期间有效配置一字未改。
    let after = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(after.digest, published.digest);
    assert_eq!(after.config_revision, published.config_revision);
    assert_eq!(after.source_id, "bench-a", "被拒的 bench-b 没有生效");
    assert_eq!(after.timeout_ms, Some(150));
    assert_eq!(after.toml, published.toml);

    // 4. 被拒的提交不写快照、不记账（零下发、零发布的另一个侧面）。
    let snapshots_after = std::fs::read_dir(dir.join(openape_session::config_tx::SNAPSHOT_DIR))
        .expect("目录")
        .count();
    assert_eq!(
        snapshots_after,
        snapshots_before + 1,
        "只有成功的那一次写了快照"
    );
    let ledger = ConfigLedger::open(&dir).expect("账本");
    let operations: Vec<String> = ledger
        .records()
        .expect("读回")
        .iter()
        .filter_map(|record| match record {
            openape_session::JournalRecord::Intent { operation_id, .. } => {
                Some(operation_id.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(operations, vec!["op-first".to_owned()], "{operations:?}");
    assert!(before.config_revision == ConfigRevision::INITIAL.get());
}

#[tokio::test]
async fn rollback_returns_to_the_previous_effective_config_and_bumps_the_revision() {
    let dir = state_dir("rollback");
    let service = daemon(&dir);
    // 还没有成功切换过：没有可回滚的快照。
    let baseline = evidence(&service, &dir).await;
    let none = service
        .rollback(Request::new(p::ConfigCommitRequest {
            toml: String::new(),
            operation_id: "op-rb-0".to_owned(),
            actor: "human:alice".to_owned(),
            instance_id: String::new(),
            expected_revision: 0,
            expected_epoch: None,
        }))
        .await
        .expect("调用")
        .into_inner();
    assert!(!none.committed);
    assert_eq!(none.code, "no_snapshot");
    assert_refused(&none, &baseline.view);
    assert_eq!(evidence(&service, &dir).await, baseline);

    let first = service
        .apply(commit_request(V2, "op-1", 0))
        .await
        .expect("调用")
        .into_inner();
    assert!(first.committed);
    let applied = evidence(&service, &dir).await;
    assert_commit(
        &baseline,
        &applied,
        &first,
        "op-1",
        DeviceState::NotDispatched,
    );
    let before = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(before.source_id, "bench-a");

    // 回滚：回到上一次成功切换前的有效配置（启动时空闲）。
    let rolled = service
        .rollback(Request::new(p::ConfigCommitRequest {
            toml: String::new(),
            operation_id: "op-rb-1".to_owned(),
            actor: "human:alice".to_owned(),
            instance_id: String::new(),
            expected_revision: 1,
            expected_epoch: None,
        }))
        .await
        .expect("调用")
        .into_inner();
    assert!(rolled.committed, "{}：{}", rolled.code, rolled.message);
    assert_eq!(rolled.revision, 2, "回滚也产生新代次");
    let restored = evidence(&service, &dir).await;
    assert_commit(
        &applied,
        &restored,
        &rolled,
        "op-rb-1",
        DeviceState::NotDispatched,
    );
    assert_eq!(restored.view.digest, baseline.view.digest);
    assert_eq!(restored.view.toml, baseline.view.toml);
    assert_eq!(restored.snapshots.len(), 2);
    assert_eq!(restored.records.len(), 4);
    let after = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(after.config_revision, 2);
    assert_eq!(after.source_id, "default", "回到旧单源投影");
    assert!(after.fields.is_empty());
    assert_eq!(after.channel, "", "回到空闲连接");
    assert_ne!(after.digest, before.digest);

    // 运行时应用不改启动文件：状态目录里只有快照与账本，没有配置文件。
    let names: Vec<String> = std::fs::read_dir(&dir)
        .expect("目录")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !names.iter().any(|name| name.ends_with(".toml")),
        "运行时应用不写启动文件：{names:?}"
    );
}

#[tokio::test]
async fn the_startup_scan_closes_software_intents_and_freezes_device_ones() {
    let dir = state_dir("scan");
    // 造两条未闭合的意图：一条纯软件、一条涉及设备。
    let ledger = ConfigLedger::open(&dir).expect("账本");
    let at = openape_cal_core::Timestamp::from_unix_ms(1_709_210_096_789);
    ledger
        .append_intent(
            &OperationId::new("op-soft").expect("合法"),
            "ai:bot",
            IntentKind::Software,
            "digest-soft",
            false,
            at,
        )
        .expect("意图");
    ledger
        .append_intent(
            &OperationId::new("op-device").expect("合法"),
            "human:alice",
            IntentKind::Device,
            "digest-device",
            true,
            at,
        )
        .expect("意图");

    let service = daemon(&dir);
    // 纯软件那条补记"重启已失效"，涉及设备的那条仍然未闭合并冻结来源。
    let ledger = ConfigLedger::open(&dir).expect("账本");
    let open = ledger.scan_open().expect("扫描");
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].operation_id, "op-device");
    assert!(
        ledger
            .records()
            .expect("读回")
            .iter()
            .any(|record| matches!(
                record,
                openape_session::JournalRecord::Result { operation_id, outcome, .. }
                    if operation_id == "op-soft" && *outcome == TxOutcome::ExpiredOnRestart
            )),
        "纯软件变更要注明重启已失效"
    );

    // 冻结期间不接受提交：先核查再解锁。
    let baseline = evidence(&service, &dir).await;
    let refused = service
        .apply(commit_request(V2, "op-new", 0))
        .await
        .expect("调用")
        .into_inner();
    assert!(!refused.committed);
    assert_eq!(refused.code, "frozen");
    assert_refused(&refused, &baseline.view);
    assert_eq!(evidence(&service, &dir).await, baseline);
    assert!(refused.message.contains("op-device"), "{}", refused.message);

    // 事务列表把未闭合的那条标出来。
    let list = service
        .transactions(Request::new(p::Empty {}))
        .await
        .expect("列表")
        .into_inner();
    assert!(list.frozen, "来源冻结要给出来");
    assert!(
        list.transactions
            .iter()
            .any(|entry| entry.operation_id == "op-device" && entry.open),
        "{:?}",
        list.transactions
    );
}

#[tokio::test]
async fn a_probe_takes_the_device_lock_briefly_and_never_preempts_an_active_link() {
    let dir = state_dir("probe");
    let service = daemon(&dir);
    let baseline = evidence(&service, &dir).await;
    // 不存在的通道：探测失败，但设备锁必须释放。
    let probed = service
        .probe(Request::new(p::ConfigDocument {
            toml: "schema_version = 2\nchannel = \"openape-no-such-can9\"\n".to_owned(),
        }))
        .await
        .expect("探测调用")
        .into_inner();
    assert_eq!(probed.device_lock, "released", "失败也要释放");
    assert!(!probed.ok || probed.device_lock == "released");
    assert!(!probed.ok, "不存在的通道不能探测成功");
    assert_eq!(probed.channel, "openape-no-such-can9");
    assert_eq!(evidence(&service, &dir).await, baseline);

    // 非硬件来源不探测。将目标绑定到本例自己的端口，直接查收包队列。
    let sink = std::net::UdpSocket::bind("127.0.0.1:0").expect("探测目标");
    sink.set_nonblocking(true).expect("非阻塞检查");
    let peer = sink.local_addr().expect("回环地址");
    let udp = service
        .probe(Request::new(p::ConfigDocument {
            toml: format!("schema_version = 2\nxcp_udp = \"{peer}\"\n"),
        }))
        .await
        .expect("探测调用")
        .into_inner();
    assert!(!udp.ok);
    assert!(udp.message.contains("只对本地硬件通道"), "{}", udp.message);
    assert_eq!(udp.device_lock, "released");
    assert_eq!(
        sink.recv_from(&mut [0; 64])
            .expect_err("探测不得发送 UDP 命令")
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(evidence(&service, &dir).await, baseline);

    // 解析失败的文档也不碰设备。
    let bad = service
        .probe(Request::new(p::ConfigDocument {
            toml: "schema_version = 2\nchannel = \n".to_owned(),
        }))
        .await
        .expect("探测调用")
        .into_inner();
    assert!(!bad.ok);
    assert_eq!(bad.device_lock, "released");
    assert_eq!(evidence(&service, &dir).await, baseline);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_probe_keeps_config_revision_write_lease_and_audit() {
    let socket = Arc::new(
        tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("模拟 ECU 端口"),
    );
    let addr = socket.local_addr().expect("模拟 ECU 地址");
    let ecu = openape_sim_ecu::SimEcu::new(openape_sim_ecu::SimEcuConfig::default_ids());
    let commands = Commands::default();
    let slave = commands.serve(ecu, socket).await;

    let dir = state_dir("probe-failure-guard");
    let args = openape_daemon::boot::Args::parse_from([
        "openaped",
        "--state-dir",
        dir.to_str().expect("状态目录"),
    ]);
    let state = openape_daemon::boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("启动状态");
    let service = OpenApeService::new(Arc::clone(&state));
    service
        .set_config(Request::new(p::ConfigDocument {
            toml: format!("schema_version = 2\nxcp_udp = \"{addr}\"\ndaq_event = 0\n"),
        }))
        .await
        .expect("设置 UDP 配置");
    openape_proto::control_server::Control::connect_ecu(&service, Request::new(p::Empty {}))
        .await
        .expect("连接模拟 ECU");

    let audit = AuditLog::open(&dir).expect("审计日志");
    audit
        .append(&AuditRecord {
            at: Timestamp::from_unix_ms(1_709_210_096_789),
            actor: "human:baseline".to_owned(),
            symbol: Symbol::new("cal_kp").expect("合法符号"),
            address: Address::new(0x1000),
            before: vec![0x01, 0x02],
            after: vec![0x03, 0x04],
            mode: SourceMode::WithA2l,
        })
        .expect("预置基线审计");

    let grant = service
        .acquire(Request::new(p::ActorRequest {
            kind: "human".to_owned(),
            name: "alice".to_owned(),
        }))
        .await
        .expect("申请写权")
        .into_inner();
    let before = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读基线配置")
        .into_inner();
    let holder_before = service
        .get_holder(Request::new(p::Empty {}))
        .await
        .expect("基线写权")
        .into_inner();
    let audit_before = service
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("基线审计")
        .into_inner();

    let baseline = evidence(&service, &dir).await;
    let epoch = stream_metadata(&state).await;
    let calls = commands.count();
    assert!(calls > 0, "建链应已有设备命令");
    let probed = service
        .probe(Request::new(p::ConfigDocument {
            toml: "schema_version = 2\nchannel = \"openape-no-such-can9\"\n".to_owned(),
        }))
        .await
        .expect("探测调用")
        .into_inner();
    assert!(!probed.ok, "已建链时探测必须失败");
    assert_eq!(probed.device_lock, "busy", "活动连接不能被探测抢占");
    assert_eq!(commands.count(), calls, "拒绝探测不得触碰已连接的 ECU");
    assert_eq!(stream_metadata(&state).await, epoch);
    assert_eq!(evidence(&service, &dir).await, baseline);
    assert!(
        probed.message.contains("不抢占活动连接"),
        "{}",
        probed.message
    );

    let after = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("失败后配置回读")
        .into_inner();
    assert_eq!(
        after.config_revision, before.config_revision,
        "探测失败不得换代次"
    );
    assert_eq!(after.digest, before.digest, "探测失败不得替换配置摘要");
    assert_eq!(after.toml, before.toml, "探测失败不得改写有效配置");

    let holder_after = service
        .get_holder(Request::new(p::Empty {}))
        .await
        .expect("失败后写权")
        .into_inner();
    assert_eq!(
        holder_after.actor, holder_before.actor,
        "探测失败不得释放或替换写权"
    );
    let denied = service
        .acquire(Request::new(p::ActorRequest {
            kind: "human".to_owned(),
            name: "bob".to_owned(),
        }))
        .await
        .expect_err("原写权仍应保留");
    assert_eq!(denied.code(), Code::AlreadyExists, "原写权不得被探测清掉");

    let audit_after = service
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("失败后审计")
        .into_inner();
    assert_eq!(audit_after, audit_before, "探测失败不得追加或改写审计");

    assert_eq!(commands.count(), calls, "拒绝竞争写权后仍无新增设备命令");
    let mut release = Request::new(p::Empty {});
    release
        .metadata_mut()
        .insert("x-openape-lease", grant.token.parse().expect("写权令牌"));
    service.release(release).await.expect("原写权仍可释放");
    assert!(
        service
            .get_holder(Request::new(p::Empty {}))
            .await
            .expect("释放后写权")
            .into_inner()
            .actor
            .is_empty(),
        "释放后写权应为空"
    );

    openape_proto::control_server::Control::disconnect(&service, Request::new(p::Empty {}))
        .await
        .expect("断开模拟 ECU");
    slave.abort();
    let _ = slave.await;
    drop(service);
    drop(state);
    std::fs::remove_dir_all(&dir).expect("清理状态目录");
}

#[tokio::test]
async fn the_exported_document_is_version_2_and_the_legacy_entry_keeps_its_limits() {
    let dir = state_dir("export");
    let service = daemon(&dir);
    service
        .apply(commit_request(V2, "op-1", 0))
        .await
        .expect("调用");

    // 工具输出：写 v2，读回来摘要不变。
    let exported = service
        .export(Request::new(p::Empty {}))
        .await
        .expect("导出")
        .into_inner()
        .toml;
    assert!(exported.starts_with("schema_version = 2\n"), "{exported}");
    assert!(exported.contains("[[adapter.fields]]"), "{exported}");
    let reread =
        openape_daemon::config::BootConfig::from_toml(&exported).expect("导出的必须读得回来");
    assert_eq!(reread.adapter().fields().len(), 2);

    // 旧入口不能用 v1 文档清空 v2 专有字段。
    let baseline = evidence(&service, &dir).await;
    let cleared = service
        .set_config(Request::new(p::ConfigDocument {
            toml: "schema_version = 1\nchannel = \"vcan0\"\n".to_owned(),
        }))
        .await
        .expect_err("v1 文档不得清空 v2 字段");
    assert!(
        cleared.message().contains("v2 专有字段") || cleared.message().contains("[adapter]"),
        "{cleared}"
    );
    let view = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(view.fields.len(), 2, "适配配置没有被清掉");
    assert_eq!(evidence(&service, &dir).await, baseline);

    // 旧入口仍然能整体替换（同值不递增代次）。
    let same = service
        .set_config(Request::new(p::ConfigDocument { toml: exported }))
        .await
        .expect("同值替换");
    assert_eq!(same.into_inner().tx_id, 0x600);
    let view = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(view.config_revision, 1, "同值不递增");
}

#[tokio::test]
async fn a_rejected_document_names_the_field_and_changes_nothing() {
    let dir = state_dir("invalid");
    let service = daemon(&dir);
    let bad = V2.replace("endian = \"little\"", "endian = \"middle\"");
    let baseline = evidence(&service, &dir).await;
    let refused = service
        .apply(commit_request(&bad, "op-bad", 0))
        .await
        .expect("调用")
        .into_inner();
    assert!(!refused.committed);
    assert_eq!(refused.code, "invalid_config");
    assert_refused(&refused, &baseline.view);
    assert_eq!(evidence(&service, &dir).await, baseline);
    assert!(refused.message.contains("endian"), "{}", refused.message);
    let view = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(view.config_revision, 0);
    assert!(view.fields.is_empty());
    // 守卫拒绝也走同一条路：没有快照、没有意图。
    let ledger = ConfigLedger::open(&dir).expect("账本");
    assert!(ledger.records().expect("读回").is_empty());
}

#[tokio::test]
async fn a_failed_snapshot_write_dispatches_and_publishes_nothing() {
    // 落盘失败点：快照写不进去就零下发、零发布。用同名目录占住落点让写入失败。
    let dir = state_dir("snapshot-fail");
    let service = daemon(&dir);
    let blocker = dir
        .join(openape_session::config_tx::SNAPSHOT_DIR)
        .join("op-blocked.json");
    let baseline = evidence(&service, &dir).await;
    std::fs::create_dir_all(&blocker).expect("占住落点");
    let refused = service
        .apply(commit_request(V2, "op-blocked", 0))
        .await
        .expect("调用")
        .into_inner();
    assert!(!refused.committed);
    assert_eq!(refused.code, "snapshot_failed");
    assert!(blocker.is_dir(), "失败不得覆盖占位目录");
    assert_refused(&refused, &baseline.view);
    remove_snapshot_blocker(&blocker);
    assert_eq!(evidence(&service, &dir).await, baseline);
    assert_eq!(refused.revision, 0, "没有换代次");
    let view = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(view.config_revision, 0);
    assert!(view.fields.is_empty(), "新配置没有发布");
    // 意图也不该落账：快照没成，账本上不该有这条事务。
    let ledger = ConfigLedger::open(&dir).expect("账本");
    assert!(
        ledger.records().expect("读回").is_empty(),
        "快照失败时零下发、零记账"
    );
}

/// 设备侧：在线 DAQ 装配变更走 `Exclusive::reconfigure_daq`，映射切换不发命令。
///
/// 用真实 UDP 回环的 sim-ecu 做从站：连接、采集、再提交只改 DAQ 事件的配置，
/// 设备侧要报"已确认"并换代次；连着的期间要求断开的变更仍被拒。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_linked_session_reports_the_device_side_separately() {
    let socket = Arc::new(
        tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("端口"),
    );
    let addr = socket.local_addr().expect("地址");
    let mut ecu = openape_sim_ecu::SimEcu::new(openape_sim_ecu::SimEcuConfig::default_ids());
    ecu.poke(0x403c, &[1, 2]);
    let commands = Commands::default();
    let slave = commands.serve(ecu, socket).await;
    let dir = state_dir("device-side");
    let args = openape_daemon::boot::Args::parse_from([
        "openaped",
        "--a2l",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/a2l/elf-export-golden.a2l"
        ),
        "--state-dir",
        dir.to_str().expect("路径"),
    ]);
    let state = openape_daemon::boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("启动");
    let service = OpenApeService::new(Arc::clone(&state));
    let base = format!("schema_version = 2\nxcp_udp = \"{addr}\"\ndaq_event = 0\n");
    service
        .set_config(Request::new(p::ConfigDocument { toml: base.clone() }))
        .await
        .expect("离线配置");
    openape_proto::control_server::Control::connect_ecu(&service, Request::new(p::Empty {}))
        .await
        .expect("连接");
    openape_proto::control_server::Control::set_capture(
        &service,
        Request::new(p::CaptureRequest {
            lists: vec![p::CaptureList {
                event: 0,
                prescaler: 1,
                measurement_ids: vec!["xcp:obs_flags".to_owned()],
            }],
        }),
    )
    .await
    .expect("开始采集");

    // 在线改 DAQ 事件：只换装配参数，设备侧要走独占重配并确认。
    let initial = evidence(&service, &dir).await;
    let stream = stream_metadata(&state).await;
    let first_seq = dto_sequence(&state, &stream, 1).await;
    let start = commands.count();
    let applied = service
        .apply(commit_request(
            &format!("schema_version = 2\nxcp_udp = \"{addr}\"\ndaq_event = 1\n"),
            "op-device",
            1,
        ))
        .await
        .expect("调用")
        .into_inner();
    assert!(applied.committed, "{}：{}", applied.code, applied.message);
    assert_eq!(applied.change_class, "mapping", "在线 DAQ 装配不断链");
    assert_eq!(applied.device_state, "confirmed", "设备侧单独报已确认");
    assert_eq!(applied.revision, 2);
    commands.assert_reconfigured(start, 1);
    let published = evidence(&service, &dir).await;
    assert_commit(
        &initial,
        &published,
        &applied,
        "op-device",
        DeviceState::Confirmed,
    );
    assert_layout_change(&published, "op-device", 0, 1);
    let switched_seq = dto_sequence(&state, &stream, 2).await;
    assert!(switched_seq > first_seq);

    // 在可下发的活动链路上分别核对旧配置、旧连接和错误实例。
    let calls = commands.count();
    let check = service
        .check(Request::new(p::ConfigDocument { toml: base.clone() }))
        .await
        .expect("在线预检")
        .into_inner();
    assert!(check.valid);
    assert_eq!(check.digest, initial.view.digest);
    assert_eq!(evidence(&service, &dir).await, published);
    assert_eq!(commands.count(), calls, "预检不得下发");
    let mut stale_epoch = commit_request(&base, "old-epoch", 2);
    stale_epoch.get_mut().expected_epoch = Some(stream.epoch().get() - 1);
    let mut wrong_instance = commit_request(&base, "wrong-instance", 2);
    wrong_instance.get_mut().instance_id = "another-instance".to_owned();
    for (request, code) in [
        (
            commit_request("schema_version = ", "bad-document", 2),
            "invalid_config",
        ),
        (commit_request(&base, "old-config", 1), "stale_revision"),
        (stale_epoch, "stale_epoch"),
        (wrong_instance, "stale_instance"),
    ] {
        let rejection = service.apply(request).await.expect("在线守卫").into_inner();
        assert_eq!(rejection.code, code);
        assert_refused(&rejection, &published.view);
        assert_eq!(evidence(&service, &dir).await, published);
        assert_eq!(commands.count(), calls, "{code} 不得下发");
    }

    // 候选配置会触发真实重配。先让写快照失败，确认没有发出任何命令。
    let blocker = dir
        .join(openape_session::config_tx::SNAPSHOT_DIR)
        .join("op-blocked.json");
    std::fs::create_dir(&blocker).expect("占住在线快照落点");
    let failed = service
        .apply(commit_request(&base, "op-blocked", 2))
        .await
        .expect("在线快照失败回执")
        .into_inner();
    assert_eq!(failed.code, "snapshot_failed");
    assert_refused(&failed, &published.view);
    remove_snapshot_blocker(&blocker);
    assert_eq!(evidence(&service, &dir).await, published);
    assert_eq!(commands.count(), calls, "快照失败不得下发");

    // 连着的期间改连接参数：要求断开，守卫拒绝。
    let refused = service
        .apply(commit_request(
            &format!("schema_version = 2\nxcp_udp = \"{addr}\"\ndaq_event = 1\n\n[adapter]\ntimeout_ms = 400\n"),
            "op-link-change",
            2,
        ))
        .await
        .expect("调用")
        .into_inner();
    assert!(!refused.committed);
    assert_eq!(refused.code, "disconnect_required");
    assert_eq!(refused.change_class, "reconnect");
    assert_refused(&refused, &published.view);
    assert_eq!(evidence(&service, &dir).await, published);
    let view = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(view.config_revision, 2, "拒绝不改代次");
    assert_eq!(view.timeout_ms, None, "时间戳仍未生效");
    let rejected_seq = dto_sequence(&state, &stream, 2).await;
    assert!(rejected_seq > switched_seq);
    assert_eq!(commands.count(), calls, "拒绝期间不得新增设备命令");

    // 拒绝操作不能覆盖回滚目标。回滚重配旧事件，沿用同一连接并发布新配置代次。
    let rolled = service
        .rollback(commit_request("", "op-device-rb", 2))
        .await
        .expect("在线回滚")
        .into_inner();
    commands.assert_reconfigured(calls, 0);
    let restored = evidence(&service, &dir).await;
    assert_commit(
        &published,
        &restored,
        &rolled,
        "op-device-rb",
        DeviceState::Confirmed,
    );
    assert_layout_change(&restored, "op-device-rb", 1, 0);
    assert_eq!(restored.view.digest, initial.view.digest);
    assert_eq!(restored.view.toml, initial.view.toml);
    assert!(dto_sequence(&state, &stream, 3).await > rejected_seq);
    openape_proto::control_server::Control::disconnect(&service, Request::new(p::Empty {}))
        .await
        .expect("断开模拟 ECU");
    slave.abort();
    let _ = slave.await;
}

#[tokio::test]
async fn a_missing_state_dir_refuses_the_commit_instead_of_publishing_untracked() {
    // 没有状态目录就没有快照与账本：宁可拒绝，也不做"看不见的"配置切换。
    let state = AppState::idle(Arc::new(Metrics::new()));
    let service = OpenApeService::new(Arc::new(state));
    let initial = effective(&service).await;
    let refused = service
        .apply(commit_request(V2, "op-1", 0))
        .await
        .expect("调用")
        .into_inner();
    assert!(!refused.committed);
    assert_eq!(refused.code, "no_state_dir");
    assert_refused(&refused, &initial);
    assert_eq!(effective(&service).await, initial);
    let view = service
        .effective(Request::new(p::Empty {}))
        .await
        .expect("回读")
        .into_inner();
    assert_eq!(view.config_revision, 0);
}

#[tokio::test]
async fn a_legacy_document_still_reads_back_through_the_old_rpc() {
    // 旧 RPC 的形状不变：GetConfig 仍按老字段回读。
    let dir = state_dir("legacy");
    let service = daemon(&dir);
    let effective = service
        .set_config(Request::new(p::ConfigDocument {
            toml: "schema_version = 1\nchannel = \"vcan0\"\ntx_id = 0x610\n".to_owned(),
        }))
        .await
        .expect("v1 仍可提交")
        .into_inner();
    assert_eq!(effective.channel, "vcan0");
    assert_eq!(effective.tx_id, 0x610);
    assert_eq!(effective.schema_version, 1, "旧版配置原样保留版本号");
    assert_eq!(
        service
            .get_config(Request::new(p::Empty {}))
            .await
            .expect("回读")
            .into_inner(),
        effective
    );
    assert_eq!(
        service
            .set_config(Request::new(p::ConfigDocument {
                toml: "schema_version = 1\ntx_id = 0x800\n".to_owned(),
            }))
            .await
            .expect_err("越界仍按参数错")
            .code(),
        Code::InvalidArgument
    );
}
