//! M6-02：真实 openaped 子进程与 UDP 模拟 ECU 的跨平台回归。
//!
//! 测试只走回环 UDP，不依赖 SocketCAN、管理员权限或硬件。覆盖动态配置、
//! 工程装载、建链、选量、在线改周期、Recorder 落盘、断开和离线重开。
#![allow(clippy::expect_used)]

use std::future::Future;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use openape_cal_core::{ByteLen, ByteOrder, ElemType};
use openape_diag::Metrics;
use openape_proto as proto;
use openape_session::{DaqSample, Recorder, RecorderChannel, RecorderConfig};
use openape_sim_ecu::{SimEcu, SimEcuConfig};
use openape_xcp::{DaqLayout, eth::HeaderMode};
use tonic::transport::{Channel, Endpoint};

const READY_TIMEOUT: Duration = Duration::from_secs(15);
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const EVENT_PERIOD: Duration = Duration::from_millis(10);
const INITIAL_PRESCALER: u32 = 1;
const CHANGED_PRESCALER: u32 = 5;
const BASELINE_SAMPLES: usize = 9;
const RECORDED_SAMPLES: usize = 10;
const FLAGS_ADDRESS: u32 = 0x403c;
const RPM_ADDRESS: u32 = 0x4040;
const FLAGS_VALUE: u16 = 0x1234;
const RPM_VALUE: f32 = 42.5;

struct TestDir(PathBuf);

impl TestDir {
    fn create() -> Self {
        // Windows 并发启动时可能读到相同墙钟值。只有原子创建成功才能拥有目录。
        for index in 0..1024 {
            let path = std::env::temp_dir().join(format!(
                "openape-runtime-e2e-{}-{index}",
                std::process::id()
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("创建临时目录失败：{err}"),
            }
        }
        panic!("临时目录候选均已被占用")
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn cleanup(mut self) -> std::io::Result<()> {
        // 删除成功后其他测试可以立刻复用这个名字，Drop 不能再删一次。
        std::fs::remove_dir_all(&self.0)?;
        self.0.clear();
        Ok(())
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[test]
fn runtime_directories_are_exclusive_and_cleaned_independently() {
    let first = TestDir::create();
    let second = TestDir::create();
    assert_ne!(first.path(), second.path());
    first.cleanup().expect("清理首个目录");
    assert!(second.path().is_dir());
    second.cleanup().expect("清理第二个目录");
}

struct Daemon {
    child: Option<Child>,
}

impl Daemon {
    fn spawn(state_dir: &Path, args: &[&std::ffi::OsStr]) -> Self {
        let executable = std::env::var_os("OPENAPE_TEST_DAEMON")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_openaped").into());
        let child = Command::new(executable)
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
            // 保持管道打开，后台日志不能因就绪读取完成而遭遇断管。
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
        Endpoint::new(self.endpoint().await)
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

fn capture_request(prescaler: u32, measurement_ids: &[String]) -> proto::CaptureRequest {
    proto::CaptureRequest {
        lists: vec![proto::CaptureList {
            event: 0,
            prescaler,
            measurement_ids: measurement_ids.to_vec(),
        }],
    }
}

fn median_gap(timestamps: &[u64]) -> u64 {
    let mut gaps: Vec<u64> = timestamps
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .collect();
    gaps.sort_unstable();
    gaps[gaps.len() / 2]
}

async fn collect_recording(
    client: &mut proto::recording_client::RecordingClient<Channel>,
    path: &str,
    channel: &str,
) -> Vec<proto::RecordingPoint> {
    let mut stream = rpc(client.open_recording(proto::RecordingRequest {
        path: path.to_owned(),
        channel: channel.to_owned(),
    }))
    .await
    .into_inner();
    let mut points = Vec::new();
    while let Some(point) = rpc(stream.message()).await {
        points.push(point);
    }
    points
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dynamic_udp_session_records_and_reopens_mf4() {
    let test_dir = TestDir::create();
    let state_dir = test_dir.path().join("state");
    let mf4_path = test_dir.path().join("runtime.mf4");
    let csv_path = test_dir.path().join("runtime.csv");

    let socket = Arc::new(
        tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("模拟 ECU 应可绑定回环 UDP"),
    );
    let simulator_address = socket.local_addr().expect("模拟 ECU 地址应可读取");
    let mut ecu = SimEcu::new(SimEcuConfig {
        event_period: EVENT_PERIOD,
        ..SimEcuConfig::default_ids()
    });
    ecu.poke(FLAGS_ADDRESS, &FLAGS_VALUE.to_le_bytes());
    ecu.poke(RPM_ADDRESS, &RPM_VALUE.to_le_bytes());
    let simulator_metrics = Arc::new(Metrics::new());
    let simulator = tokio::spawn(openape_sim_ecu::serve_udp(
        ecu,
        socket,
        Arc::clone(&simulator_metrics),
        HeaderMode::Headerless,
    ));

    let fixture = test_dir.path().join("golden.a2l");
    std::fs::write(
        &fixture,
        include_bytes!("../../../fixtures/a2l/elf-export-golden.a2l"),
    )
    .expect("示例工程");
    let mut daemon = Daemon::spawn(&state_dir, &["--a2l".as_ref(), fixture.as_os_str()]);
    let transport = daemon.connect().await;

    let mut configuration =
        proto::configuration_client::ConfigurationClient::new(transport.clone());
    let effective = rpc(configuration.set_config(proto::ConfigDocument {
        toml: format!("schema_version = 1\nxcp_udp = \"{simulator_address}\"\ndaq_event = 0\n"),
    }))
    .await
    .into_inner();
    assert_eq!(effective.xcp_udp, simulator_address.to_string());
    assert_eq!(effective.dto_header, "standard");

    let mut loader = proto::project_loader_client::ProjectLoaderClient::new(transport.clone());
    let loaded = rpc(loader.load_project(proto::Empty {})).await.into_inner();
    assert!(loaded.loaded, "LoadProject 应装入 A2L 工程");

    let mut catalog = proto::catalog_client::CatalogClient::new(transport.clone());
    let measurements = rpc(catalog.list_measurements(proto::Empty {}))
        .await
        .into_inner()
        .items;
    let measurement_names = ["obs_flags", "obs_rpm"];
    let measurement_ids: Vec<String> = measurement_names
        .iter()
        .map(|name| {
            measurements
                .iter()
                .find(|item| item.name == *name)
                .unwrap_or_else(|| panic!("工程观测量里缺少 {name}"))
                .id
                .clone()
        })
        .collect();

    let mut control = proto::control_client::ControlClient::new(transport.clone());
    let connected = rpc(control.connect_ecu(proto::Empty {})).await.into_inner();
    assert!(connected.linked, "ConnectEcu 应建立 XCP 会话");
    assert!(!connected.capturing, "建链阶段还没有 DAQ 采集");
    assert_eq!(connected.channel, "udp");

    let mut expected_payload = FLAGS_VALUE.to_le_bytes().to_vec();
    expected_payload.extend_from_slice(&RPM_VALUE.to_le_bytes());

    let initial_report =
        rpc(control.set_capture(capture_request(INITIAL_PRESCALER, &measurement_ids)))
            .await
            .into_inner();
    assert!(initial_report.capturing, "初始采集配置应立即生效");

    let mut recording = proto::recording_client::RecordingClient::new(transport.clone());
    let mut baseline_stream = rpc(recording.stream_samples(proto::StreamRequest {}))
        .await
        .into_inner();
    let mut baseline_timestamps = Vec::with_capacity(BASELINE_SAMPLES);
    for index in 0..BASELINE_SAMPLES {
        let sample = rpc(baseline_stream.message())
            .await
            .unwrap_or_else(|| panic!("第 {} 条基准样本前流已结束", index + 1));
        assert_eq!(sample.pid, 0, "单 ODT 配置应使用绝对 PID 0");
        assert_eq!(
            sample.payload, expected_payload,
            "实时样本应包含两个已选观测量的原始值"
        );
        baseline_timestamps.push(sample.timestamp_us);
    }
    drop(baseline_stream);
    assert!(
        baseline_timestamps.windows(2).all(|pair| pair[0] < pair[1]),
        "基准样本时间戳必须严格递增：{baseline_timestamps:?}"
    );
    let baseline_gap_us = median_gap(&baseline_timestamps);

    let changed_report =
        rpc(control.set_capture(capture_request(CHANGED_PRESCALER, &measurement_ids)))
            .await
            .into_inner();
    assert!(changed_report.capturing, "在线改周期后采集应继续运行");

    let mut layout = DaqLayout::default();
    layout.insert_odt(0, &[ByteLen::TWO, ByteLen::FOUR]);
    let recorder_config = RecorderConfig {
        channels: vec![
            RecorderChannel::new(0, 0, "obs_flags", ElemType::U16, ByteOrder::Little),
            RecorderChannel::new(0, 1, "obs_rpm", ElemType::F32, ByteOrder::Little),
        ],
        mf4: mf4_path.clone(),
        csv: csv_path,
        queue_capacity: 32,
        notes: Vec::new(),
    };
    let recorder = Recorder::start(recorder_config, &layout).expect("Recorder 应能开始录制");
    let mut sample_stream = rpc(recording.stream_samples(proto::StreamRequest {}))
        .await
        .into_inner();
    let mut recorded_timestamps = Vec::with_capacity(RECORDED_SAMPLES);
    // 普通回归仍验证固定样本数。长测按实际采集时长结束，收尾和离线读取不计时。
    let seconds = std::env::var_os("OPENAPE_SOAK_SECONDS").map_or(0, |value| {
        value
            .to_string_lossy()
            .parse::<u64>()
            .expect("长测秒数应为正整数")
    });
    if seconds > 0 {
        println!(
            "SOAK_START {}",
            daemon.child.as_ref().expect("受测进程存在").id()
        );
    }
    let started = std::time::Instant::now();
    while recorded_timestamps.len() < RECORDED_SAMPLES
        || started.elapsed() < Duration::from_secs(seconds)
    {
        let index = recorded_timestamps.len();
        let sample = rpc(sample_stream.message())
            .await
            .unwrap_or_else(|| panic!("第 {} 条录制样本前流已结束", index + 1));
        assert_eq!(sample.pid, 0, "录制样本应来自已配置的单 ODT");
        assert_eq!(sample.payload, expected_payload, "录制前样本值发生变化");
        let replayable = DaqSample {
            pid: u8::try_from(sample.pid).expect("PID 应落在 u8 范围内"),
            timestamp_us: sample.timestamp_us,
            payload: sample.payload,
        };
        recorder.feed_sample(&layout, &replayable);
        recorded_timestamps.push(replayable.timestamp_us);
    }
    let recorded_duration = started.elapsed();
    let sample_count = recorded_timestamps.len();
    let recorder_stats = tokio::task::spawn_blocking(move || recorder.finish())
        .await
        .expect("Recorder 收尾任务异常")
        .expect("Recorder 收尾失败");

    assert_eq!(
        recorder_stats.received, sample_count as u64,
        "所有录制样本都应被 Recorder 接收"
    );
    assert_eq!(
        recorder_stats.written, sample_count as u64,
        "落盘行数应等于接收数"
    );
    assert_eq!(
        recorder_stats.dropped_backpressure, 0,
        "回环测试不应产生录制背压丢帧"
    );
    assert_eq!(recorder_stats.decode_errors, 0, "录制布局应能解出全部样本");
    assert!(
        recorded_timestamps.windows(2).all(|pair| pair[0] < pair[1]),
        "录制样本时间戳必须严格递增：{recorded_timestamps:?}"
    );
    let changed_gap_us = median_gap(&recorded_timestamps[2..]);
    assert!(
        changed_gap_us >= baseline_gap_us.saturating_mul(2),
        "预分频 {INITIAL_PRESCALER} -> {CHANGED_PRESCALER} 后周期应显著增长：\
         基准中位间隔 {baseline_gap_us}us，改后中位间隔 {changed_gap_us}us"
    );

    drop(sample_stream);
    let disconnected = rpc(control.disconnect(proto::Empty {})).await.into_inner();
    assert!(!disconnected.linked, "Disconnect 应关闭 XCP 会话");
    assert!(!disconnected.capturing, "Disconnect 应停止采集");

    let mf4_path_text = mf4_path
        .to_str()
        .expect("MF4 路径应是测试可回传的 UTF-8")
        .to_owned();
    let flags_points = collect_recording(&mut recording, &mf4_path_text, "obs_flags").await;
    let rpm_points = collect_recording(&mut recording, &mf4_path_text, "obs_rpm").await;
    assert_eq!(flags_points.len(), sample_count);
    assert_eq!(rpm_points.len(), sample_count);
    assert_eq!(
        flags_points
            .iter()
            .map(|point| point.timestamp_us)
            .collect::<Vec<_>>(),
        recorded_timestamps,
        "OpenRecording 重开的时间轴应与录制时逐行一致"
    );
    assert_eq!(
        rpm_points
            .iter()
            .map(|point| point.timestamp_us)
            .collect::<Vec<_>>(),
        recorded_timestamps,
        "同一 MF4 的通道应共享同一条时间轴"
    );
    assert!(
        flags_points
            .iter()
            .all(|point| point.value == f64::from(FLAGS_VALUE)),
        "MF4 中的 obs_flags 值应逐条等于模拟 ECU 内存"
    );
    assert!(
        rpm_points
            .iter()
            .all(|point| point.value == f64::from(RPM_VALUE)),
        "MF4 中的 obs_rpm 值应逐条等于模拟 ECU 内存"
    );

    let mut metrics_client = proto::metrics_client::MetricsClient::new(transport);
    let metrics = rpc(metrics_client.get_metrics(proto::Empty {}))
        .await
        .into_inner();
    assert_eq!(
        metrics.dropped_frames_total, 0,
        "daemon 在回环端到端流程中不应记录丢帧"
    );
    assert!(
        metrics.daq_frames_total >= sample_count as u64,
        "daemon 应记录到本次采集帧：{metrics:?}"
    );
    let simulator_snapshot = simulator_metrics.snapshot();
    assert_eq!(
        simulator_snapshot.dropped_frames_total, 0,
        "模拟 ECU 不应因地址或发送失败丢帧"
    );
    assert!(
        simulator_snapshot.daq_frames_total > 0,
        "模拟 ECU 应实际发送过 DAQ 帧"
    );

    daemon.stop();
    simulator.abort();
    let _ = simulator.await;
    test_dir.cleanup().expect("应清理临时目录");
    if seconds > 0 {
        println!("SOAK_DONE {sample_count} {}", recorded_duration.as_millis());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_preserves_completed_recording_and_audit_without_replaying_writes() {
    let dir = TestDir::create();
    let state = dir.path().join("state");
    let path = dir.path().join("completed.mf4");
    let mut daemon = Daemon::spawn(&state, &["--demo".as_ref()]);
    let channel = daemon.connect().await;
    let mut recording = proto::recording_client::RecordingClient::new(channel.clone());
    let mut samples = rpc(recording.stream_samples(proto::StreamRequest {}))
        .await
        .into_inner();
    let mut file = openape_format_mf4::Writer::create(
        &path,
        &[openape_format_mf4::ChannelSpec::new("obs_flags")],
    )
    .expect("创建录制");
    let mut expected = Vec::new();
    for _ in 0..3 {
        let sample = rpc(samples.message()).await.expect("演示流应出样");
        let value = f64::from(u16::from_le_bytes([sample.payload[0], sample.payload[1]]));
        file.write_row(sample.timestamp_us as f64 / 1e6, &[value])
            .expect("写样本");
        expected.push(value);
    }
    file.finish().expect("录制已收尾");

    let mut lease = proto::write_lease_client::WriteLeaseClient::new(channel.clone());
    let grant = rpc(lease.acquire(proto::ActorRequest {
        kind: "human".into(),
        name: "recovery".into(),
    }))
    .await
    .into_inner();
    let mut request = tonic::Request::new(proto::WriteRequest {
        symbol: "cal_kp".into(),
        address: "0x00002090".into(),
        value: Some(2.5),
        actor: "recovery".into(),
        ..Default::default()
    });
    request
        .metadata_mut()
        .insert("x-openape-lease", grant.token.parse().expect("租约"));
    let mut writes = proto::write_client::WriteClient::new(channel);
    let applied = rpc(writes.write_memory(request)).await.into_inner();
    assert_eq!(applied.after_hex, "00 00 20 40");
    let audit = rpc(writes.list_audit(proto::Empty {})).await.into_inner();
    assert_eq!(audit.entries.len(), 1);
    daemon.crash();
    assert!(
        tokio::time::timeout(RPC_TIMEOUT, async {
            while let Ok(Some(_)) = samples.message().await {}
        })
        .await
        .is_ok(),
        "旧采集流应在进程死亡后结束"
    );

    let mut recovered = Daemon::spawn(&state, &["--demo".as_ref()]);
    let channel = recovered.connect().await;
    let mut session = proto::session_client::SessionClient::new(channel.clone());
    let value = rpc(session.read_memory(proto::ReadRequest {
        address: "0x00002090".into(),
        len: 4,
    }))
    .await
    .into_inner();
    assert_eq!(value.data_hex, "00 00 c0 3f", "新模拟 ECU 不应重放历史写");
    let mut writes = proto::write_client::WriteClient::new(channel.clone());
    assert_eq!(
        rpc(writes.list_audit(proto::Empty {})).await.into_inner(),
        audit
    );
    let mut recording = proto::recording_client::RecordingClient::new(channel);
    let points = collect_recording(&mut recording, path.to_str().expect("路径"), "obs_flags").await;
    assert_eq!(
        points.iter().map(|point| point.value).collect::<Vec<_>>(),
        expected
    );
    recovered.stop();
    dir.cleanup().expect("清理状态与录制");
}
