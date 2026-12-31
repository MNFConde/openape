//! P9.02 真实回环 UDP：预览暂停与录制暂停相互独立，接收、解码、脚本与录制计数连续。
#![allow(clippy::expect_used)]

use openape_daemon::boot::{self, Args};
use openape_desktop_source::{
    recording::{list_segments, live::Recorder, open_playback, read_events, reopen_tracks},
    subscribe,
};
use openape_diag::{Fault, Metrics, Snapshot};
use openape_format_mf4::{EVENT_CAUSE_USER, EVENT_TYPE_MARKER};
use openape_sim_ecu::{SimEcu, SimEcuConfig, serve_udp};
use openape_workbench::{Event, Point, Workbench};
use openape_xcp::eth::HeaderMode;
use serde_json::{Value, json};
use std::{
    env, fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{net::UdpSocket, sync::mpsc, task::JoinHandle, time::Instant};

const FLAGS_ID: &str = "xcp:obs_flags";
const RPM_ID: &str = "xcp:obs_rpm";
const FLAGS_ADDR: u32 = 0x403c;
const RPM_ADDR: u32 = 0x4040;
const FLAGS_RAW: u16 = 0x1234;
const RPM_VALUE: f32 = 42.5;
const FLAGS_VALUE: f64 = FLAGS_RAW as f64;
const RPM_PHYSICAL: f64 = RPM_VALUE as f64;
const SELECTED: [&str; 2] = [FLAGS_ID, RPM_ID];
const EVENT_PERIOD: Duration = Duration::from_millis(10);
const WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const SCRIPT_PAUSE_HOLD: Duration = Duration::from_millis(300);
const SCRIPT_MIN_PROGRESS_EVENTS: u64 = 5;
const WORKBENCH_CAPACITY: usize = 16_384;
const ELF: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/elf/test.elf");
const A2L: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/a2l/elf-export-golden.a2l"
);
const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/script-tasks/link-adapter.lua"
);

static NEXT_CASE: AtomicU64 = AtomicU64::new(0);

struct Harness {
    port: u16,
    dir: Option<PathBuf>,
    server: Option<JoinHandle<()>>,
    simulator: Option<JoinHandle<Result<(), Fault>>>,
    daemon_metrics: Arc<Metrics>,
    sim_metrics: Arc<Metrics>,
    script_report: PathBuf,
}

impl Harness {
    async fn start() -> Self {
        let dir = temp_dir("udp-pause");
        let worker = script_worker();
        let socket = Arc::new(
            UdpSocket::bind("127.0.0.1:0")
                .await
                .expect("绑定真实回环 UDP 模拟 ECU"),
        );
        let endpoint = socket.local_addr().expect("读取模拟 ECU 地址").to_string();
        let mut ecu = SimEcu::new(SimEcuConfig {
            event_period: EVENT_PERIOD,
            ..SimEcuConfig::default_ids()
        });
        ecu.poke(FLAGS_ADDR, &FLAGS_RAW.to_le_bytes());
        ecu.poke(RPM_ADDR, &RPM_VALUE.to_le_bytes());
        let sim_metrics = Arc::new(Metrics::new());
        let simulator = tokio::spawn(serve_udp(
            ecu,
            socket,
            Arc::clone(&sim_metrics),
            HeaderMode::Headerless,
        ));

        let script_report = dir.join("script-report.json");
        let args = daemon_args(&dir, &endpoint, &script_report, &worker);
        let daemon_metrics = Arc::new(Metrics::new());
        let prepared = match boot::prepare(&args, Arc::clone(&daemon_metrics)).await {
            Ok(prepared) => prepared,
            Err(fault) => {
                simulator.abort();
                let _ = fs::remove_dir_all(&dir);
                panic!("启动真实 UDP daemon 失败：{fault}");
            }
        };
        let port = prepared.address.port();
        let server = tokio::spawn(async move {
            axum::serve(prepared.listener, prepared.app)
                .await
                .expect("真实 daemon 服务异常退出");
        });
        Self {
            port,
            dir: Some(dir),
            server: Some(server),
            simulator: Some(simulator),
            daemon_metrics,
            sim_metrics,
            script_report,
        }
    }

    async fn stop(mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
        if let Some(simulator) = self.simulator.take() {
            simulator.abort();
            let _ = simulator.await;
        }
        if let Some(dir) = self.dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
        if let Some(simulator) = self.simulator.take() {
            simulator.abort();
        }
        if let Some(dir) = self.dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let case = NEXT_CASE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    env::temp_dir().join(format!(
        "openape-desktop-source-{name}-{}-{case}-{nanos}",
        process::id()
    ))
}

fn daemon_args(dir: &Path, endpoint: &str, report: &Path, worker: &Path) -> Args {
    Args {
        backend: None,
        config: None,
        listen: "127.0.0.1:0".to_owned(),
        demo: false,
        dbc: None,
        channel: None,
        replay: None,
        xcp_udp: Some(endpoint.to_owned()),
        xcp_udp_headered: false,
        dto_header: None,
        socketcand: None,
        socketcand_channel: None,
        tx_id: None,
        rx_id: None,
        static_dir: dir.join("static"),
        daq_event: None,
        address_extension: None,
        daq_timestamp: false,
        samples: vec![
            boot::SampleSpec {
                address: FLAGS_ADDR,
                len: 2,
            },
            boot::SampleSpec {
                address: RPM_ADDR,
                len: 4,
            },
        ],
        script: Some(PathBuf::from(SCRIPT)),
        script_report: Some(report.to_path_buf()),
        script_worker: Some(worker.to_path_buf()),
        script_tick_us: 5_000,
        script_stateful: false,
        script_lease: None,
        script_actor: "script:openape-pause-test".to_owned(),
        elf: Some(PathBuf::from(ELF)),
        a2l: Some(PathBuf::from(A2L)),
        state_dir: Some(dir.join("state")),
        quirk_file: None,
        print_config: false,
    }
}

fn script_worker() -> PathBuf {
    static WORKER: OnceLock<PathBuf> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            if let Some(path) = env::var_os("OPENAPE_TEST_SCRIPT_WORKER") {
                let path = PathBuf::from(path);
                assert!(
                    path.is_file(),
                    "OPENAPE_TEST_SCRIPT_WORKER 指向的文件不存在：{}",
                    path.display()
                );
                return path;
            }
            let exe = env::current_exe().expect("读取当前测试进程路径");
            let profile = profile_dir(&exe).unwrap_or_else(|| {
                panic!(
                    "无法从测试进程路径推导 Cargo profile 目录：{}",
                    exe.display()
                )
            });
            let worker = profile.join(format!(
                "openape-script-worker{}",
                env::consts::EXE_SUFFIX
            ));
            assert!(
                worker.is_file(),
                "找不到当前构建的 openape-script-worker：{}；请在仓库根目录运行 `cargo test --workspace --locked`，或用 OPENAPE_TEST_SCRIPT_WORKER 指定",
                worker.display()
            );
            worker
        })
        .clone()
}

fn profile_dir(exe: &Path) -> Option<PathBuf> {
    exe.ancestors().skip(1).find_map(|dir| {
        if matches!(
            dir.file_name().and_then(|name| name.to_str()),
            Some("build" | "deps")
        ) {
            return dir.parent().map(Path::to_path_buf);
        }
        dir.join(".cargo-lock").is_file().then(|| dir.to_path_buf())
    })
}

struct ExpectedPause {
    paused_us: u64,
    last_paused_us: u64,
    resumed_us: Option<u64>,
}

#[derive(Default)]
struct ChannelExpected {
    history: Vec<(u64, f64)>,
    points: Vec<(u64, f64)>,
    pauses: Vec<ExpectedPause>,
    received: u64,
    paused: u64,
    written: u64,
    last_seen: Option<u64>,
}

impl ChannelExpected {
    fn observe(&mut self, id: &str, point: Point, paused: bool, expected_value: f64) {
        assert!(point.value.is_finite(), "{id} 物理值应为有限数");
        assert_eq!(
            point.value, expected_value,
            "{id} 物理值应来自真实 UDP 模拟 ECU"
        );
        if let Some(last) = self.last_seen {
            assert!(
                point.time_us > last,
                "{id} 采样时间戳应严格递增：{last} -> {}",
                point.time_us
            );
        }
        self.last_seen = Some(point.time_us);
        self.history.push((point.time_us, point.value));
        self.received += 1;
        if paused {
            self.paused += 1;
            if let Some(last) = self.pauses.last_mut()
                && last.resumed_us.is_none()
            {
                last.last_paused_us = point.time_us;
            } else {
                self.pauses.push(ExpectedPause {
                    paused_us: point.time_us,
                    last_paused_us: point.time_us,
                    resumed_us: None,
                });
            }
        } else {
            self.written += 1;
            self.points.push((point.time_us, point.value));
            if let Some(last) = self.pauses.last_mut()
                && last.resumed_us.is_none()
            {
                last.resumed_us = Some(point.time_us);
            }
        }
    }
}

#[derive(Default)]
struct Expected {
    flags: ChannelExpected,
    rpm: ChannelExpected,
}

impl Expected {
    fn observe(&mut self, id: &str, point: Point, paused: bool) {
        if id == FLAGS_ID {
            self.flags.observe(id, point, paused, FLAGS_VALUE);
        } else if id == RPM_ID {
            self.rpm.observe(id, point, paused, RPM_PHYSICAL);
        } else {
            panic!("订阅收到未选择的信号：{id}");
        }
    }

    fn channel(&self, id: &str) -> &ChannelExpected {
        if id == FLAGS_ID {
            &self.flags
        } else if id == RPM_ID {
            &self.rpm
        } else {
            panic!("未知通道：{id}")
        }
    }

    fn totals(&self) -> (u64, u64, u64) {
        (
            self.flags.received + self.rpm.received,
            self.flags.paused + self.rpm.paused,
            self.flags.written + self.rpm.written,
        )
    }
}

async fn next_batch(
    events: &mut mpsc::Receiver<Event>,
    workbench: &mut Workbench,
    recorder: &mut Recorder,
    expected: &mut Expected,
) {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    let mut values = 0usize;
    loop {
        let event = tokio::time::timeout_at(deadline, events.recv())
            .await
            .expect("等待真实 UDP DAQ 批次超时")
            .expect("真实 UDP 订阅通道提前关闭");
        match event {
            Event::Value(id, point) => {
                values += 1;
                let paused = recorder.paused();
                expected.observe(&id, point, paused);
                workbench.apply(Event::Value(id.clone(), point));
                recorder.observe(&Event::Value(id, point));
            }
            Event::DaqReceived => {
                assert_eq!(values, 2, "每个 DTO 批次应解码出两路已选信号");
                workbench.apply(Event::DaqReceived);
                return;
            }
            Event::End => panic!("真实 UDP 订阅不应正常结束"),
            Event::Failed(reason) => panic!("真实 UDP 订阅失败：{reason}"),
        }
    }
}

fn read_script_report(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn json_u64(report: &Value, key: &str) -> u64 {
    report[key]
        .as_u64()
        .unwrap_or_else(|| panic!("脚本报告缺少整数字段 {key}：{report}"))
}

fn report_batches(report: &Value) -> u64 {
    json_u64(report, "batches")
}

fn report_events(report: &Value) -> u64 {
    json_u64(report, "events_seen")
}

fn assert_script_healthy(report: &Value) {
    let batches = report_batches(report);
    assert!(batches > 0, "脚本应至少执行一批：{report}");
    assert_eq!(
        batches,
        json_u64(report, "last_batch"),
        "脚本批号应连续：{report}"
    );
    assert!(report_events(report) > 0, "脚本应收到真实事件：{report}");
    assert_eq!(
        json_u64(report, "events_gap"),
        0,
        "暂停不应造成脚本事件缺口：{report}"
    );
    assert_eq!(
        json_u64(report, "units_in"),
        json_u64(report, "units_committed"),
        "脚本不应新增丢失：{report}"
    );
    assert_eq!(
        report["consistent"].as_bool(),
        Some(true),
        "脚本宿主计数应对账平衡：{report}"
    );
    let intents = &report["intents"];
    assert_eq!(json_u64(intents, "executed"), 0, "测试脚本不应发意图");
    assert_eq!(json_u64(intents, "rejected"), 0, "{report}");
    let counters = &report["counters"];
    assert_eq!(json_u64(counters, "dropped"), 0, "脚本不应丢批：{report}");
    assert_eq!(json_u64(counters, "gaps"), 0, "脚本不应缺批：{report}");
    assert_eq!(json_u64(counters, "failed"), 0, "脚本不应失败：{report}");
}

fn assert_script_advanced(phase: &str, before: &Value, after: &Value) {
    assert!(
        report_batches(after) > report_batches(before),
        "{phase}期间脚本应继续分批执行：{} -> {}",
        report_batches(before),
        report_batches(after)
    );
    assert!(
        report_events(after) >= report_events(before) + SCRIPT_MIN_PROGRESS_EVENTS,
        "{phase}期间脚本应持续收到新事件：{} -> {}",
        report_events(before),
        report_events(after)
    );
    assert_script_healthy(after);
}

async fn consume_until_script_ready(
    events: &mut mpsc::Receiver<Event>,
    workbench: &mut Workbench,
    recorder: &mut Recorder,
    expected: &mut Expected,
    script_report: &Path,
) -> (usize, Value) {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    let mut batches = 0usize;
    loop {
        next_batch(events, workbench, recorder, expected).await;
        batches += 1;
        if let Some(report) = read_script_report(script_report)
            && report_batches(&report) > 0
            && report_events(&report) > 0
        {
            return (batches, report);
        }
        assert!(
            Instant::now() < deadline,
            "等待真实链路脚本报告就绪超时：{}",
            script_report.display()
        );
    }
}

async fn consume_phase(
    events: &mut mpsc::Receiver<Event>,
    workbench: &mut Workbench,
    recorder: &mut Recorder,
    expected: &mut Expected,
    script_report: &Path,
    baseline: &Value,
    phase: &str,
) -> (usize, Value) {
    let started = Instant::now();
    let deadline = started + WAIT_TIMEOUT;
    let base_batches = report_batches(baseline);
    let base_events = report_events(baseline);
    let mut batches = 0usize;
    loop {
        next_batch(events, workbench, recorder, expected).await;
        batches += 1;
        if started.elapsed() >= SCRIPT_PAUSE_HOLD
            && let Some(report) = read_script_report(script_report)
            && report_batches(&report) > base_batches
            && report_events(&report) >= base_events + SCRIPT_MIN_PROGRESS_EVENTS
        {
            assert_script_advanced(phase, baseline, &report);
            return (batches, report);
        }
        assert!(
            Instant::now() < deadline,
            "{phase}期间等待脚本继续前进超时：{}",
            script_report.display()
        );
    }
}

async fn wait_script_healthy(path: &Path) -> Value {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    loop {
        if let Some(report) = read_script_report(path)
            && report_batches(&report) > 0
            && report_events(&report) > 0
            && report["consistent"].as_bool() == Some(true)
            && json_u64(&report, "events_gap") == 0
            && json_u64(&report, "units_in") == json_u64(&report, "units_committed")
            && report_batches(&report) == json_u64(&report, "last_batch")
        {
            return report;
        }
        assert!(
            Instant::now() < deadline,
            "等待脚本报告对账就绪超时：{}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn visible_curves(workbench: &Workbench) -> Vec<(String, Vec<Point>)> {
    SELECTED
        .iter()
        .map(|id| {
            (
                (*id).to_owned(),
                workbench
                    .curve(id)
                    .map(|curve| curve.iter().copied().collect())
                    .unwrap_or_default(),
            )
        })
        .collect()
}

fn visible_table(workbench: &Workbench) -> Vec<(String, Point)> {
    let table = workbench.table();
    (0..table.row_count())
        .map(|index| {
            let (id, point) = table.row(index).expect("表格行号应有效");
            (id.to_owned(), point)
        })
        .collect()
}

fn assert_reception_continues(
    phase: &str,
    sim_before: &Snapshot,
    sim_after: &Snapshot,
    daemon_before: &Snapshot,
    daemon_after: &Snapshot,
) {
    assert!(
        sim_after.daq_frames_total > sim_before.daq_frames_total,
        "{phase}期间模拟 ECU 应继续发送真实 UDP DAQ"
    );
    assert_eq!(
        sim_after.dropped_frames_total, sim_before.dropped_frames_total,
        "{phase}期间回环 UDP 不应丢帧"
    );
    assert!(
        daemon_after.daq_frames_total > daemon_before.daq_frames_total,
        "{phase}期间 daemon 应继续接收并解码 DAQ"
    );
    assert_eq!(
        daemon_after.dropped_frames_total, daemon_before.dropped_frames_total,
        "{phase}期间 daemon 不应记录丢帧"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_udp_preview_and_recording_pauses_preserve_capture_script_and_counts() {
    let harness = Harness::start().await;
    let recording_root = harness
        .dir
        .as_ref()
        .expect("临时目录存在")
        .join("recording");
    let mut recorder = Recorder::start(recording_root, &[FLAGS_ID.to_owned(), RPM_ID.to_owned()])
        .expect("启动连续录制");
    let mut workbench =
        Workbench::new(NonZeroUsize::new(WORKBENCH_CAPACITY).expect("工作台容量非零"));
    let mut events = subscribe(harness.port, Vec::new());
    let mut expected = Expected::default();

    let (initial_batches, initial_report) = consume_until_script_ready(
        &mut events,
        &mut workbench,
        &mut recorder,
        &mut expected,
        &harness.script_report,
    )
    .await;
    assert!(initial_batches > 0);
    assert_script_healthy(&initial_report);
    let initial_totals = expected.totals();
    assert!(initial_totals.0 > 0, "启动后应收到真实 UDP 样本");
    assert_eq!(initial_totals.1, 0, "初始阶段不应有录制暂停样本");
    assert_eq!(initial_totals.2, initial_totals.0);
    assert_eq!(workbench.counts().1, 0, "投影与解码不应拒收样本");

    // 预览暂停：曲线/表格冻结，但 daemon、脚本与录制继续。
    let preview_curves_before = visible_curves(&workbench);
    let preview_table_before = visible_table(&workbench);
    let preview_daq_before = workbench.counts().0;
    let preview_totals_before = expected.totals();
    let sim_before = harness.sim_metrics.snapshot();
    let daemon_before = harness.daemon_metrics.snapshot();
    workbench.set_preview_paused(true);
    assert!(workbench.preview_paused());
    assert!(!recorder.paused(), "预览暂停不得改变录制状态");
    let (preview_batches, preview_report) = consume_phase(
        &mut events,
        &mut workbench,
        &mut recorder,
        &mut expected,
        &harness.script_report,
        &initial_report,
        "预览暂停",
    )
    .await;
    assert!(preview_batches > 0);
    assert_eq!(
        visible_curves(&workbench),
        preview_curves_before,
        "预览暂停应冻结曲线"
    );
    assert_eq!(
        visible_table(&workbench),
        preview_table_before,
        "预览暂停应冻结表格"
    );
    assert!(
        workbench.counts().0 > preview_daq_before,
        "预览暂停期间 DAQ 计数仍应前进"
    );
    assert_eq!(workbench.counts().1, 0);
    let preview_totals_after = expected.totals();
    assert!(preview_totals_after.0 > preview_totals_before.0);
    assert_eq!(
        preview_totals_after.1, preview_totals_before.1,
        "预览暂停不应计为录制暂停"
    );
    assert!(
        preview_totals_after.2 > preview_totals_before.2,
        "预览暂停期间录制应继续写出"
    );
    assert_script_advanced("预览暂停", &initial_report, &preview_report);
    assert_reception_continues(
        "预览暂停",
        &sim_before,
        &harness.sim_metrics.snapshot(),
        &daemon_before,
        &harness.daemon_metrics.snapshot(),
    );

    workbench.set_preview_paused(false);
    assert!(!workbench.preview_paused());
    let preview_resumed = visible_curves(&workbench);
    assert_eq!(
        preview_resumed[0].1.len(),
        expected.flags.history.len(),
        "恢复预览后应立即看到暂停期间完整历史"
    );
    assert_eq!(preview_resumed[1].1.len(), expected.rpm.history.len());
    assert_eq!(
        preview_resumed[0]
            .1
            .last()
            .map(|point| (point.time_us, point.value)),
        expected.flags.history.last().copied()
    );
    assert_eq!(
        preview_resumed[1]
            .1
            .last()
            .map(|point| (point.time_us, point.value)),
        expected.rpm.history.last().copied()
    );

    // 录制暂停：只停落盘，预览解码、订阅、脚本和真实 UDP 接收继续。
    let record_curves_before = visible_curves(&workbench);
    let record_daq_before = workbench.counts().0;
    let record_totals_before = expected.totals();
    let sim_before = harness.sim_metrics.snapshot();
    let daemon_before = harness.daemon_metrics.snapshot();
    recorder.toggle_pause();
    assert!(recorder.paused());
    assert!(!workbench.preview_paused());
    let (record_batches, record_report) = consume_phase(
        &mut events,
        &mut workbench,
        &mut recorder,
        &mut expected,
        &harness.script_report,
        &preview_report,
        "录制暂停",
    )
    .await;
    assert!(record_batches > 0);
    assert!(recorder.paused());
    let record_totals_after = expected.totals();
    assert!(record_totals_after.0 > record_totals_before.0);
    assert!(
        record_totals_after.1 > record_totals_before.1,
        "录制暂停期间样本应计入暂停"
    );
    assert_eq!(
        record_totals_after.2, record_totals_before.2,
        "录制暂停期间不应写出样本"
    );
    assert!(
        workbench.counts().0 > record_daq_before,
        "录制暂停不应影响预览/解码接收"
    );
    assert_eq!(workbench.counts().1, 0);
    let record_curves_after = visible_curves(&workbench);
    for (before, after) in record_curves_before.iter().zip(&record_curves_after) {
        assert_eq!(before.0, after.0);
        assert!(
            after.1.len() > before.1.len(),
            "录制暂停期间预览曲线应继续增长"
        );
        assert!(
            after.1.last().expect("暂停后曲线非空").time_us
                > before.1.last().expect("暂停前曲线非空").time_us
        );
    }
    assert_script_advanced("录制暂停", &preview_report, &record_report);
    assert_reception_continues(
        "录制暂停",
        &sim_before,
        &harness.sim_metrics.snapshot(),
        &daemon_before,
        &harness.daemon_metrics.snapshot(),
    );

    // 录制恢复：继续落盘且不补写暂停样本，时间戳保持严格递增。
    let resume_totals_before = expected.totals();
    let sim_before = harness.sim_metrics.snapshot();
    let daemon_before = harness.daemon_metrics.snapshot();
    recorder.toggle_pause();
    assert!(!recorder.paused());
    let (resume_batches, resume_report) = consume_phase(
        &mut events,
        &mut workbench,
        &mut recorder,
        &mut expected,
        &harness.script_report,
        &record_report,
        "录制恢复",
    )
    .await;
    assert!(resume_batches > 0);
    let resume_totals_after = expected.totals();
    assert!(resume_totals_after.0 > resume_totals_before.0);
    assert_eq!(
        resume_totals_after.1, resume_totals_before.1,
        "恢复后不应再累计暂停样本"
    );
    assert!(
        resume_totals_after.2 > resume_totals_before.2,
        "恢复后应继续写出"
    );
    assert_script_advanced("录制恢复", &record_report, &resume_report);
    assert_reception_continues(
        "录制恢复",
        &sim_before,
        &harness.sim_metrics.snapshot(),
        &daemon_before,
        &harness.daemon_metrics.snapshot(),
    );

    let first_pause_flags = expected.flags.pauses.first().expect("第一次录制暂停区间");
    let first_pause_rpm = expected.rpm.pauses.first().expect("第一次录制暂停区间");
    assert_eq!(first_pause_flags.paused_us, first_pause_rpm.paused_us);
    assert_eq!(first_pause_flags.resumed_us, first_pause_rpm.resumed_us);
    let resumed_us = first_pause_flags.resumed_us.expect("第一次录制暂停已恢复");
    assert!(first_pause_flags.last_paused_us < resumed_us);
    for track in [&expected.flags, &expected.rpm] {
        assert!(
            track.points.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "写出的 MF4 时间戳必须严格递增，不能重复或倒退"
        );
        assert!(
            track
                .points
                .iter()
                .all(|(time, _)| *time < first_pause_flags.paused_us || *time >= resumed_us),
            "暂停区间内不应补写样本"
        );
        let resumed_position = track
            .points
            .iter()
            .position(|(time, _)| *time >= resumed_us)
            .expect("恢复后应写出样本");
        assert_eq!(
            track.points[resumed_position].0, resumed_us,
            "恢复后的首个写出点必须正好是首个恢复样本"
        );
    }

    // 第二次暂停直接收尾：验证停止时尚未恢复的区间写入 null。
    let final_pause_before = expected.totals();
    recorder.toggle_pause();
    assert!(recorder.paused());
    next_batch(&mut events, &mut workbench, &mut recorder, &mut expected).await;
    let final_pause_after = expected.totals();
    assert!(final_pause_after.0 > final_pause_before.0);
    assert!(final_pause_after.1 > final_pause_before.1);
    assert_eq!(final_pause_after.2, final_pause_before.2);
    assert!(recorder.paused());
    drop(events);

    let done = recorder.finish().expect("完成真实链路连续录制");
    let expected_received = expected.totals().0;
    let expected_paused = expected.totals().1;
    let expected_written = expected.totals().2;
    assert_eq!(
        (
            done.counts.received,
            done.counts.paused,
            done.counts.written,
            done.counts.dropped
        ),
        (expected_received, expected_paused, expected_written, 0),
        "接收、暂停、写出与丢弃计数应连续对账"
    );
    assert_eq!(
        done.counts.received,
        done.counts.paused + done.counts.written + done.counts.dropped
    );
    assert!(!done.dir.join("incomplete").exists());

    assert_eq!(done.last.len(), SELECTED.len());
    for (playback, id) in done.last.iter().zip(SELECTED) {
        let expected_track = expected.channel(id);
        assert_eq!(playback.id, id);
        assert_eq!(
            playback.points, expected_track.points,
            "{id} 的 MF4 数据必须与未暂停样本逐点一致"
        );
        assert!(
            playback.points.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "{id} 的 MF4 读回时间戳应严格递增"
        );
    }
    let segments = list_segments(&done.dir).expect("枚举已完成录制分段");
    assert_eq!(segments.len(), 1, "短录制应只产生一个已完成分段");
    let reopened = reopen_tracks(&segments[0]).expect("重开录制分段");
    let playback = open_playback(&done.dir).expect("重开整次录制末段");
    assert_eq!(reopened.len(), SELECTED.len());
    assert_eq!(playback.len(), SELECTED.len());
    for (index, id) in SELECTED.iter().enumerate() {
        let expected_track = expected.channel(id);
        assert_eq!(reopened[index].id, *id);
        assert_eq!(reopened[index].points, expected_track.points);
        assert_eq!(playback[index].id, *id);
        assert_eq!(playback[index].points, expected_track.points);
    }

    let pauses: Value =
        serde_json::from_slice(&fs::read(done.dir.join("pauses.json")).expect("读取 pauses.json"))
            .expect("解析 pauses.json");
    assert_eq!(pauses["schema_version"], 1);
    let expected_channels: Vec<Value> = SELECTED
        .iter()
        .map(|id| {
            let track = expected.channel(id);
            assert_eq!(track.pauses.len(), 2, "{id} 应有两段录制暂停记录");
            assert!(track.pauses[0].resumed_us.is_some());
            assert!(track.pauses[1].resumed_us.is_none());
            json!({
                "id": id,
                "pauses": track.pauses.iter().map(|pause| json!({
                    "paused_us": pause.paused_us,
                    "resumed_us": pause.resumed_us,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    assert_eq!(pauses["channels"], Value::Array(expected_channels));

    let counts: Value =
        serde_json::from_slice(&fs::read(done.dir.join("counts.json")).expect("读取 counts.json"))
            .expect("解析 counts.json");
    assert_eq!(
        counts,
        json!({
            "received": done.counts.received,
            "paused": done.counts.paused,
            "dropped": done.counts.dropped,
            "written": done.counts.written,
        })
    );

    let markers = read_events(&done.dir).expect("读取 MF4 时间轴事件");
    let first = &expected.flags.pauses[0];
    let second = &expected.flags.pauses[1];
    let expected_markers = [
        ("录制暂停", first.paused_us),
        ("录制恢复", first.resumed_us.expect("首段暂停已恢复")),
        ("录制暂停", second.paused_us),
    ];
    let actual_markers: Vec<_> = markers
        .iter()
        .map(|event| (event.name.as_str(), event.timestamp_us))
        .collect();
    assert_eq!(actual_markers, expected_markers);
    for event in &markers {
        assert_eq!(event.event_type, EVENT_TYPE_MARKER);
        assert_eq!(event.cause, EVENT_CAUSE_USER);
    }

    for id in SELECTED {
        let history: Vec<(u64, f64)> = workbench
            .history(id)
            .expect("工作台保留完整历史")
            .iter()
            .map(|point| (point.time_us, point.value))
            .collect();
        assert_eq!(
            history,
            expected.channel(id).history,
            "{id} 的共享历史应与真实订阅样本一致"
        );
    }
    assert_eq!(workbench.counts().1, 0, "完整订阅不应出现拒收点");

    let final_report = wait_script_healthy(&harness.script_report).await;
    assert_script_healthy(&final_report);
    assert!(report_events(&final_report) >= report_events(&resume_report));
    harness.stop().await;
}
