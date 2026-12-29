//! P5.04 真依赖跨端工程交换：离线语义、标定读写与演示采集回放闭环。
#![allow(clippy::expect_used)]

use openape_daemon::boot::{self, Args};
use openape_desktop_source::{
    editor::{Action, Editor},
    portable::{DependencyKind, PortableProject},
    project::{
        ExportPurpose, Layout, PreparedExport, Project, export_project, import_project,
        prepare_export,
    },
    subscribe,
};
use openape_diag::{Fault, Metrics};
use openape_proto::{self as p, metrics_client::MetricsClient, write_client::WriteClient};
use openape_sim_ecu::{SimEcu, SimEcuConfig, serve_udp};
use openape_workbench::{Event, Point, Raw, Workbench};
use openape_xcp::eth::HeaderMode;
use std::{
    env, fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{task::JoinHandle, time::timeout};
use tonic::{
    Request,
    transport::{Channel, Endpoint},
};

const PACKAGE_NAME: &str = "project-exchange.oape";
const REPLAY_PATH: &str = "fixtures/replay/desktop-demo.asc";
const A2L_BYTES: &[u8] = include_bytes!("../../../fixtures/a2l/elf-export-golden.a2l");
const DBC_BYTES: &[u8] = include_bytes!("../../../fixtures/dbc/typical.dbc");
const ELF_BYTES: &[u8] = include_bytes!("../../../fixtures/elf/test.elf");
const CAN_ID: &str = "can:00000100:EngineSpeed";
const FLAGS_ID: &str = "xcp:obs_flags";
const RPM_ID: &str = "xcp:obs_rpm";
const CAL_KP: &str = "cal_kp";
const CAL_MODE: &str = "cal_mode";
const TX_ID: u32 = 0x600;
const RX_ID: u32 = 0x601;
const CAL_KP_ADDR: u32 = 0x2090;
const CAL_MODE_ADDR: u32 = 0x2024;
const FLAGS_ADDR: u32 = 0x403c;
const RPM_ADDR: u32 = 0x4040;
const FLAGS_RAW: u16 = 0x1234;
const RPM_VALUE: f32 = 42.5;
const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

const SOURCE_CONFIG: &str = r#"schema_version = 2
channel = "vcan0"
tx_id = 0x600
rx_id = 0x601
daq_event = 0
address_extension = 0
a2l = "fixtures/a2l/elf-export-golden.a2l"
dbc = "fixtures/dbc/typical.dbc"
elf = "fixtures/elf/test.elf"
replay = "/home/operator/desktop-demo.asc"
token = "secret-token"
lease = "runtime-lease"
script = "/home/operator/link.lua"
draft = "unsaved"
value = 17

[adapter]
source_id = "p5-project-exchange"
timeout_ms = 500
reconnect_attempts = 0
reconnect_delay_ms = 0
secret = "drop-me"

[[adapter.fields]]
id = "engine_speed"
can_id = 0x100
extended = false
frame_len = 8
start_bit = 0
width = 16
endian = "little"
signed = false
scale = 0.25
offset = 0.0
token = "drop-me-too"
"#;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        for _ in 0..1024 {
            let path = env::temp_dir().join(format!(
                "openape-project-exchange-{label}-{}-{}",
                process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("创建临时目录失败：{error}"),
            }
        }
        panic!("临时目录候选均已被占用");
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct RunningDaemon {
    port: u16,
    server: Option<JoinHandle<()>>,
    simulator: Option<JoinHandle<Result<(), Fault>>>,
}

impl RunningDaemon {
    async fn stop(mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
        if let Some(simulator) = self.simulator.take() {
            simulator.abort();
            let _ = simulator.await;
        }
    }
}

impl Drop for RunningDaemon {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
        if let Some(simulator) = self.simulator.take() {
            simulator.abort();
        }
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("定位仓库根目录")
}

fn sample_workbench() -> Workbench {
    let mut model = Workbench::new(NonZeroUsize::MIN);
    model
        .restore_pages_with_shared_and_calibrations(
            vec![
                (
                    "演示".to_owned(),
                    vec![CAN_ID.to_owned(), FLAGS_ID.to_owned(), RPM_ID.to_owned()],
                ),
                (
                    "标定".to_owned(),
                    vec![RPM_ID.to_owned(), CAN_ID.to_owned()],
                ),
            ],
            vec![
                vec![FLAGS_ID.to_owned(), RPM_ID.to_owned()],
                vec![RPM_ID.to_owned()],
            ],
            vec![Vec::new(), vec![CAL_KP.to_owned()]],
            vec![Vec::new(), vec![CAL_MODE.to_owned()]],
            1,
        )
        .expect("建立双页工程布局");
    assert!(model.show_page(0));
    assert!(model.create_page_group("动力"));
    model
        .set_page_group_members("动力", &[CAN_ID.to_owned()])
        .expect("设置动力组");
    assert!(model.create_page_group("观测"));
    model
        .set_page_group_members("观测", &[FLAGS_ID.to_owned(), RPM_ID.to_owned()])
        .expect("设置观测组");
    assert!(model.set_page_group_collapsed("观测", true));
    assert!(model.show_page(1));
    assert!(model.create_page_group("转速"));
    model
        .set_page_group_members("转速", &[RPM_ID.to_owned()])
        .expect("设置转速组");
    assert!(model.set_page_group_collapsed("转速", true));
    model
}

fn entry_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("读取目录")
        .map(|entry| {
            entry
                .expect("读取目录项")
                .file_name()
                .into_string()
                .expect("目录项名称必须为 UTF-8")
        })
        .collect();
    names.sort();
    names
}

fn assert_no_temporary_items(dir: &Path) {
    let leftovers: Vec<String> = entry_names(dir)
        .into_iter()
        .filter(|name| name.starts_with(".openape-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

fn page_members(workbench: &Workbench) -> Vec<(String, Vec<String>)> {
    workbench
        .page_members()
        .map(|(name, members)| (name.to_owned(), members.to_vec()))
        .collect()
}

fn page_shared(workbench: &Workbench) -> Vec<(String, Vec<String>)> {
    workbench
        .page_shared_members()
        .map(|(name, members)| (name.to_owned(), members.to_vec()))
        .collect()
}

fn page_calibrations(workbench: &Workbench) -> Vec<(String, Vec<String>, Vec<String>)> {
    workbench
        .page_calibration_members()
        .map(|(name, a, b)| (name.to_owned(), a.to_vec(), b.to_vec()))
        .collect()
}

fn assert_layout(layout: &Layout, expected: &Workbench) {
    let mut restored = Workbench::new(NonZeroUsize::MIN);
    layout.clone().restore(&mut restored).expect("恢复导入布局");
    assert_eq!(restored.page_names().collect::<Vec<_>>(), ["演示", "标定"]);
    assert_eq!(restored.active_page(), expected.active_page());
    assert_eq!(page_members(&restored), page_members(expected));
    assert_eq!(page_shared(&restored), page_shared(expected));
    assert_eq!(page_calibrations(&restored), page_calibrations(expected));
    assert_eq!(restored.all_page_groups(), expected.all_page_groups());
    assert_eq!(restored.page_calibrations("A"), [CAL_KP]);
    assert_eq!(restored.page_calibrations("B"), [CAL_MODE]);
    assert_eq!(restored.page_group_collapsed("转速"), Some(true));
    assert!(restored.show_page(0));
    assert_eq!(restored.shared_members(), [FLAGS_ID, RPM_ID]);
    assert_eq!(restored.page_group_collapsed("观测"), Some(true));
    assert!(restored.show_page(expected.active_page()));
    assert_eq!(Layout::capture(&restored), *layout);
}

fn assert_prepared(prepared: &PreparedExport) {
    assert_eq!(prepared.preview.purpose, ExportPurpose::FullMigration);
    assert_eq!(prepared.preview.format_version, 1);
    assert_eq!(prepared.preview.package_version, 2);
    assert_eq!(prepared.preview.active_page, 1);
    assert_eq!(prepared.preview.events, [0]);
    assert_eq!(prepared.preview.channels, ["A", "B", "default"]);
    assert_eq!(
        prepared
            .preview
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        [
            "project.toml",
            "dependencies/elf-export-golden.a2l",
            "dependencies/test.elf",
            "dependencies/typical.dbc"
        ]
    );
    for field in [
        "replay",
        "token",
        "lease",
        "script",
        "draft",
        "value",
        "adapter.secret",
        "adapter.fields.token",
    ] {
        assert!(
            prepared
                .preview
                .dropped_fields
                .iter()
                .any(|item| item == field),
            "缺少被移除字段 {field}：{:?}",
            prepared.preview.dropped_fields
        );
    }
    assert_eq!(prepared.package.files.len(), 3);
    for (path, kind, bytes) in [
        (
            "dependencies/elf-export-golden.a2l",
            DependencyKind::A2l,
            A2L_BYTES,
        ),
        ("dependencies/test.elf", DependencyKind::Elf, ELF_BYTES),
        ("dependencies/typical.dbc", DependencyKind::Dbc, DBC_BYTES),
    ] {
        let file = prepared.package.file(path).expect("包内依赖");
        assert_eq!(file.kind, kind, "{path}");
        assert_eq!(file.bytes.as_slice(), bytes, "{path}");
    }
}

fn assert_imported_offline(imported: &Path, repo: &Path) {
    assert_eq!(
        entry_names(imported),
        ["dependencies".to_owned(), "project.toml".to_owned()]
    );
    assert_eq!(
        entry_names(&imported.join("dependencies")),
        [
            "elf-export-golden.a2l".to_owned(),
            "test.elf".to_owned(),
            "typical.dbc".to_owned()
        ]
    );
    for (name, bytes) in [
        ("elf-export-golden.a2l", A2L_BYTES),
        ("test.elf", ELF_BYTES),
        ("typical.dbc", DBC_BYTES),
    ] {
        assert_eq!(
            fs::read(imported.join("dependencies").join(name)).expect("读取导入依赖"),
            bytes,
            "{name}"
        );
    }
    let config = fs::read_to_string(imported.join("project.toml")).expect("读取导入配置");
    for path in [
        "dependencies/elf-export-golden.a2l",
        "dependencies/test.elf",
        "dependencies/typical.dbc",
    ] {
        assert!(config.contains(path), "导入配置缺少包内引用 {path}");
    }
    let repo_text = repo.to_str().expect("仓库路径必须是 UTF-8");
    for forbidden in [
        "replay",
        "token",
        "lease",
        "script",
        "draft",
        "value",
        "secret",
        "/home/operator",
        "fixtures/",
        repo_text,
    ] {
        assert!(
            !config.contains(forbidden),
            "完整迁移配置不应包含 {forbidden}：\n{config}"
        );
    }
    let boot = openape_daemon::config::BootConfig::resolve(
        Some(&imported.join("project.toml")),
        &openape_daemon::config::CliOverrides::default(),
    )
    .expect("导入配置必须能由 daemon 装载");
    assert_eq!(boot.xcp().tx_id, TX_ID);
    assert_eq!(boot.xcp().rx_id, RX_ID);
    assert_eq!(boot.xcp().daq_event, 0);
    assert_eq!(boot.adapter().source_id().as_str(), "p5-project-exchange");
    assert_eq!(boot.adapter().fields().len(), 1);
}

fn sidecar_value<'a>(args: &'a [String], flag: &str) -> &'a str {
    let index = args
        .iter()
        .position(|arg| arg == flag)
        .unwrap_or_else(|| panic!("缺少侧车参数 {flag}：{args:?}"));
    args.get(index + 1)
        .map(String::as_str)
        .unwrap_or_else(|| panic!("侧车参数 {flag} 缺少取值"))
}

fn assert_sidecar(project: &Project, project_dir: &Path) {
    assert_eq!(
        PathBuf::from(sidecar_value(&project.args, "--config")),
        project_dir.join("project.toml")
    );
    for (flag, relative) in [
        ("--a2l", "dependencies/elf-export-golden.a2l"),
        ("--dbc", "dependencies/typical.dbc"),
        ("--elf", "dependencies/test.elf"),
    ] {
        let actual = PathBuf::from(sidecar_value(&project.args, flag));
        assert!(actual.starts_with(project_dir), "{flag} 越界：{actual:?}");
        assert_eq!(actual, project_dir.join(relative));
        assert!(actual.is_file(), "{flag} 指向的文件不存在：{actual:?}");
    }
}

fn snapshot_dir(dir: &Path) -> Vec<(String, Vec<u8>)> {
    fn visit(root: &Path, current: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = fs::read_dir(current)
            .expect("读取目录")
            .map(|entry| entry.expect("读取目录项"))
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .expect("相对路径")
                .to_string_lossy()
                .replace('\\', "/");
            if entry.file_type().expect("目录项类型").is_dir() {
                out.push((format!("{relative}/"), Vec::new()));
                visit(root, &path, out);
            } else {
                out.push((relative, fs::read(&path).expect("读取文件")));
            }
        }
    }
    let mut out = Vec::new();
    visit(dir, dir, &mut out);
    out
}

fn base_daemon_args(project: &Project, state_dir: &Path) -> Args {
    fs::create_dir_all(state_dir).expect("创建独立状态目录");
    Args {
        backend: None,
        config: Some(PathBuf::from(sidecar_value(&project.args, "--config"))),
        listen: "127.0.0.1:0".to_owned(),
        demo: false,
        dbc: Some(PathBuf::from(sidecar_value(&project.args, "--dbc"))),
        channel: None,
        replay: None,
        xcp_udp: None,
        xcp_udp_headered: false,
        dto_header: None,
        socketcand: None,
        socketcand_channel: None,
        tx_id: None,
        rx_id: None,
        static_dir: state_dir.join("static"),
        daq_event: None,
        address_extension: None,
        daq_timestamp: false,
        samples: Vec::new(),
        script: None,
        script_report: None,
        script_worker: None,
        script_tick_us: 1_000,
        script_stateful: false,
        script_lease: None,
        script_actor: "script:openaped".to_owned(),
        elf: Some(PathBuf::from(sidecar_value(&project.args, "--elf"))),
        a2l: Some(PathBuf::from(sidecar_value(&project.args, "--a2l"))),
        state_dir: Some(state_dir.to_owned()),
        quirk_file: None,
        print_config: false,
    }
}

async fn launch_daemon(
    args: &Args,
    simulator: Option<JoinHandle<Result<(), Fault>>>,
) -> (RunningDaemon, Arc<Metrics>) {
    let metrics = Arc::new(Metrics::new());
    let prepared = match boot::prepare(args, Arc::clone(&metrics)).await {
        Ok(prepared) => prepared,
        Err(fault) => {
            if let Some(simulator) = simulator {
                simulator.abort();
            }
            panic!("启动导入工程的 daemon 失败：{fault}");
        }
    };
    let port = prepared.address.port();
    let server = tokio::spawn(async move {
        axum::serve(prepared.listener, prepared.app)
            .await
            .expect("导入工程 daemon 服务异常退出");
    });
    (
        RunningDaemon {
            port,
            server: Some(server),
            simulator,
        },
        metrics,
    )
}

async fn channel(port: u16) -> Channel {
    Endpoint::from_shared(format!("http://127.0.0.1:{port}"))
        .expect("本机端口应可构造地址")
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .connect()
        .await
        .expect("应能连接导入工程 daemon")
}

async fn audits(port: u16) -> Vec<p::AuditEntry> {
    WriteClient::new(channel(port).await)
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("查询真实写入审计")
        .into_inner()
        .entries
}

async fn query_daemon_metrics(port: u16) -> p::MetricsSnapshot {
    MetricsClient::new(channel(port).await)
        .get_metrics(Request::new(p::Empty {}))
        .await
        .expect("查询真实 daemon 指标")
        .into_inner()
}

fn compact_hex(value: &str) -> String {
    value.chars().filter(|c| !c.is_whitespace()).collect()
}

async fn editor_call(editor: &mut Editor, action: Action) -> Result<String, String> {
    timeout(WAIT_TIMEOUT, editor.run(action))
        .await
        .expect("桌面编辑动作应在限时内返回")
}

async fn exercise_udp(project_dir: &Path, project: &Project) {
    let root = project_dir.parent().expect("工程父目录");
    let state_dir = root.join("state-udp");
    let socket = Arc::new(
        tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("绑定真实回环 UDP 模拟 ECU"),
    );
    let endpoint = socket.local_addr().expect("读取模拟 ECU 地址").to_string();
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(CAL_KP_ADDR, &1.5_f32.to_le_bytes());
    ecu.poke(CAL_MODE_ADDR, &1_u32.to_le_bytes());
    ecu.poke(FLAGS_ADDR, &FLAGS_RAW.to_le_bytes());
    ecu.poke(RPM_ADDR, &RPM_VALUE.to_le_bytes());
    let simulator_metrics = Arc::new(Metrics::new());
    let simulator = tokio::spawn(serve_udp(
        ecu,
        socket,
        Arc::clone(&simulator_metrics),
        HeaderMode::Headerless,
    ));

    let mut args = base_daemon_args(project, &state_dir);
    args.dbc = None;
    args.xcp_udp = Some(endpoint);
    args.samples = vec![
        boot::SampleSpec {
            address: FLAGS_ADDR,
            len: 2,
        },
        boot::SampleSpec {
            address: RPM_ADDR,
            len: 4,
        },
    ];
    let (running, daemon_metrics) = launch_daemon(&args, Some(simulator)).await;
    let port = running.port;

    let mut events = subscribe(port, Vec::new());
    let mut workbench = Workbench::new(NonZeroUsize::new(64).expect("历史容量"));
    project
        .layout
        .clone()
        .restore(&mut workbench)
        .expect("恢复运行工作台");
    timeout(WAIT_TIMEOUT, async {
        let mut flags = None;
        let mut rpm = None;
        while flags.is_none() || rpm.is_none() {
            match events.recv().await {
                Some(Event::Value(id, point)) if id == FLAGS_ID => {
                    assert_eq!(point.value, f64::from(FLAGS_RAW));
                    assert_eq!(point.raw, Raw::Daq(f64::from(FLAGS_RAW)));
                    flags = Some(point);
                    workbench.apply(Event::Value(id, point));
                }
                Some(Event::Value(id, point)) if id == RPM_ID => {
                    assert_eq!(point.value, f64::from(RPM_VALUE));
                    assert_eq!(point.raw, Raw::Daq(f64::from(RPM_VALUE)));
                    rpm = Some(point);
                    workbench.apply(Event::Value(id, point));
                }
                Some(Event::DaqReceived) => workbench.apply(Event::DaqReceived),
                Some(Event::Value(id, _)) => panic!("UDP 采集出现未请求信号：{id}"),
                Some(Event::End) => panic!("UDP 订阅不应结束"),
                Some(Event::Failed(reason)) => panic!("UDP 订阅失败：{reason}"),
                None => panic!("UDP 订阅通道提前关闭"),
            }
        }
        assert!(flags.is_some() && rpm.is_some());
    })
    .await
    .expect("等待真实 UDP 采集超时");
    let frames_before_write = daemon_metrics.snapshot().daq_frames_total;

    let mut editor = Editor::new(port);
    editor_call(&mut editor, Action::Acquire)
        .await
        .expect("申请真实写权");
    assert_eq!(
        editor_call(&mut editor, Action::Read(format!("{CAL_KP} {CAL_MODE}")))
            .await
            .expect("读取真实标定"),
        "cal_kp = 1.5\ncal_mode = 1"
    );
    let committed = editor_call(&mut editor, Action::Commit("cal_kp = 2.5".to_owned()))
        .await
        .expect("写入真实标定");
    assert!(committed.contains("批量提交成功"), "{committed}");
    let committed_hex = compact_hex(&committed);
    assert!(
        committed_hex.contains("0000c03f") && committed_hex.contains("00002040"),
        "{committed}"
    );
    assert_eq!(
        editor_call(&mut editor, Action::Read(format!("{CAL_KP} {CAL_MODE}")))
            .await
            .expect("写后回读真实标定"),
        "cal_kp = 2.5\ncal_mode = 1"
    );
    let audit = audits(port).await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].symbol, CAL_KP);
    assert_eq!(compact_hex(&audit[0].before_hex), "0000c03f");
    assert_eq!(compact_hex(&audit[0].after_hex), "00002040");

    loop {
        match events.try_recv() {
            Ok(Event::End) => panic!("UDP 订阅不应结束"),
            Ok(Event::Failed(reason)) => panic!("UDP 订阅失败：{reason}"),
            Ok(_) => {}
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                panic!("UDP 订阅通道提前关闭")
            }
        }
    }
    timeout(WAIT_TIMEOUT, async {
        loop {
            match events.recv().await {
                Some(Event::Value(id, point)) if id == FLAGS_ID || id == RPM_ID => {
                    workbench.apply(Event::Value(id, point));
                    break;
                }
                Some(Event::DaqReceived) => workbench.apply(Event::DaqReceived),
                Some(Event::Value(id, _)) => panic!("UDP 采集出现未请求信号：{id}"),
                Some(Event::End) => panic!("UDP 订阅不应结束"),
                Some(Event::Failed(reason)) => panic!("UDP 订阅失败：{reason}"),
                None => panic!("UDP 订阅通道提前关闭"),
            }
        }
    })
    .await
    .expect("写入后真实 UDP 采集应持续");
    assert!(
        daemon_metrics.snapshot().daq_frames_total > frames_before_write,
        "写入后 daemon 应继续收到真实 DAQ 帧"
    );
    assert_eq!(workbench.counts().1, 0);
    assert!(workbench.curve(FLAGS_ID).is_some_and(
        |curve| !curve.is_empty() && curve.iter().all(|p| p.value == f64::from(FLAGS_RAW))
    ));
    assert!(workbench.curve(RPM_ID).is_some_and(
        |curve| !curve.is_empty() && curve.iter().all(|p| p.value == f64::from(RPM_VALUE))
    ));
    assert_eq!(
        editor_call(&mut editor, Action::Release)
            .await
            .expect("释放真实写权"),
        "已释放写权"
    );
    let simulator_snapshot = simulator_metrics.snapshot();
    assert!(simulator_snapshot.daq_frames_total > 0);
    assert_eq!(simulator_snapshot.dropped_frames_total, 0);
    let metrics = query_daemon_metrics(port).await;
    assert!(metrics.daq_frames_total > 0);
    assert_eq!(metrics.dropped_frames_total, 0);
    drop(events);
    running.stop().await;
}

async fn exercise_replay(project_dir: &Path, project: &Project) {
    let root = project_dir.parent().expect("工程父目录");
    let state_dir = root.join("state-replay");
    let replay = repo_root().join(REPLAY_PATH);
    assert!(replay.is_file(), "回放夹具不存在：{}", replay.display());
    let mut args = base_daemon_args(project, &state_dir);
    args.replay = Some(replay);
    args.samples = vec![boot::SampleSpec {
        address: FLAGS_ADDR,
        len: 2,
    }];
    let (running, _metrics) = launch_daemon(&args, None).await;
    let port = running.port;

    let mut events = subscribe(port, vec![CAN_ID.to_owned()]);
    let mut workbench = Workbench::new(NonZeroUsize::new(64).expect("历史容量"));
    project
        .layout
        .clone()
        .restore(&mut workbench)
        .expect("恢复回放工作台");
    let mut can_points: Vec<Point> = Vec::new();
    let mut flag_points: Vec<Point> = Vec::new();
    timeout(WAIT_TIMEOUT, async {
        loop {
            match events.recv().await {
                Some(Event::Value(id, point)) => {
                    if id == CAN_ID {
                        can_points.push(point);
                    } else if id == FLAGS_ID {
                        flag_points.push(point);
                    } else {
                        panic!("回放收到未请求信号：{id}");
                    }
                    workbench.apply(Event::Value(id, point));
                }
                Some(Event::DaqReceived) => workbench.apply(Event::DaqReceived),
                Some(Event::End) => {
                    workbench.apply(Event::End);
                    break;
                }
                Some(Event::Failed(reason)) => panic!("回放订阅失败：{reason}"),
                None => panic!("回放订阅提前关闭"),
            }
        }
    })
    .await
    .expect("等待真实回放结束超时");

    assert_eq!(
        can_points.iter().map(|point| point.raw).collect::<Vec<_>>(),
        [Raw::Can(10_000), Raw::Can(20_000), Raw::Can(10_000)]
    );
    assert_eq!(
        can_points
            .iter()
            .map(|point| point.value)
            .collect::<Vec<_>>(),
        [2_500.0, 5_000.0, 2_500.0]
    );
    assert_eq!(
        flag_points
            .iter()
            .map(|point| point.raw)
            .collect::<Vec<_>>(),
        [Raw::Daq(4_660.0), Raw::Daq(4_661.0), Raw::Daq(4_662.0)]
    );
    assert_eq!(
        flag_points
            .iter()
            .map(|point| point.value)
            .collect::<Vec<_>>(),
        [4_660.0, 4_661.0, 4_662.0]
    );
    assert_eq!(workbench.counts(), (3, 0));
    assert_eq!(workbench.curve(CAN_ID).expect("回放 CAN 历史").len(), 3);
    assert_eq!(workbench.curve(FLAGS_ID).expect("回放 DAQ 历史").len(), 3);
    let snapshot = query_daemon_metrics(port).await;
    assert_eq!(snapshot.daq_frames_total, 3);
    assert_eq!(snapshot.dropped_frames_total, 0);
    drop(events);
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_fixture_project_exchanges_and_runs_calibration_and_replay() {
    let temp = TempDir::new("p5");
    let root = temp.path();
    let repo = repo_root();
    let model = sample_workbench();
    let layout = Layout::capture(&model);
    let prepared = prepare_export(SOURCE_CONFIG, &layout, &repo, ExportPurpose::FullMigration)
        .expect("准备真实夹具完整迁移包");
    assert_prepared(&prepared);
    let encoded = prepared.package.encode().expect("编码真实夹具包");

    let local_export = root.join("local-export");
    fs::create_dir(&local_export).expect("创建本地导出目录");
    let local_package = local_export.join(PACKAGE_NAME);
    let preview = export_project(
        SOURCE_CONFIG,
        &layout,
        &repo,
        ExportPurpose::FullMigration,
        &local_package,
    )
    .expect("导出本地真实夹具包");
    assert_eq!(preview, prepared.preview);
    assert_eq!(fs::read(&local_package).expect("读回本地包"), encoded);

    if let Some(dir) = env::var_os("OPENAPE_TEST_EXPORT_DIR").map(PathBuf::from) {
        let destination = dir.join(PACKAGE_NAME);
        assert!(
            !destination.exists(),
            "OPENAPE_TEST_EXPORT_DIR 已包含 {PACKAGE_NAME}，拒绝覆盖"
        );
        let preview = export_project(
            SOURCE_CONFIG,
            &layout,
            &repo,
            ExportPurpose::FullMigration,
            &destination,
        )
        .expect("导出跨端交换包");
        assert_eq!(preview, prepared.preview);
        assert_eq!(fs::read(&destination).expect("读回跨端交换包"), encoded);
    }

    let package_path = env::var_os("OPENAPE_TEST_IMPORT_DIR")
        .map(PathBuf::from)
        .map(|dir| dir.join(PACKAGE_NAME))
        .unwrap_or_else(|| local_package.clone());
    let package_before = fs::read(&package_path)
        .unwrap_or_else(|error| panic!("无法读取交换包 {}：{error}", package_path.display()));
    assert_eq!(package_before, encoded, "跨端包字节必须与本地参考一致");
    assert_eq!(
        PortableProject::decode(&package_before).expect("解码跨端交换包"),
        prepared.package
    );

    let imported_dir = root.join("imported");
    fs::create_dir(&imported_dir).expect("创建空导入目录");
    let imported = import_project(&package_path, &imported_dir).expect("导入真实夹具工程");
    assert_eq!(
        fs::read(&package_path).expect("复读交换包"),
        package_before,
        "导入不得改写输入包"
    );
    assert_eq!(imported.purpose, ExportPurpose::FullMigration);
    assert_eq!(imported.format_version, 1);
    assert_eq!(imported.package, prepared.package);
    assert!(imported.signal.is_none());
    assert_no_temporary_items(root);
    assert_imported_offline(&imported_dir, &repo);
    assert_layout(&imported.layout, &model);

    let relocated = root.join("relocated");
    fs::rename(&imported_dir, &relocated).expect("移动导入工程");
    let project_dir = relocated.canonicalize().expect("规范导入工程路径");
    let opened = Project::open(&project_dir).expect("从新路径重开工程");
    assert_eq!(opened.config, prepared.package.config);
    assert_eq!(opened.layout, layout);
    assert_sidecar(&opened, &project_dir);
    let before_runtime = snapshot_dir(&project_dir);

    exercise_udp(&project_dir, &opened).await;
    exercise_replay(&project_dir, &opened).await;

    assert_eq!(
        snapshot_dir(&project_dir),
        before_runtime,
        "采集、标定写入和回放不得修改导入工程"
    );
    assert_no_temporary_items(root);
}
