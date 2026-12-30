//! P5.04 真依赖跨端工程交换：离线语义、标定读写与演示采集回放闭环。
#![allow(clippy::expect_used)]

use openape_daemon::boot::{self, Args};
use openape_desktop_source::{
    editor::{Action, Editor},
    portable::{DependencyKind, PortableProject},
    project::{
        BindingStatus, ExportPurpose, Layout, LocalCatalog, LocalChannel, LocalObject,
        PreparedExport, Project, bind_signal_profile, export_project, import_project,
        parse_signal_profile, prepare_export,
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

fn binding_workbench() -> Workbench {
    let mut model = Workbench::new(NonZeroUsize::MIN);
    model
        .restore_pages_with_shared_and_calibrations(
            vec![
                (
                    "设备一".to_owned(),
                    vec![
                        "A/xcp:obs_rpm".to_owned(),
                        "B/xcp:obs_rpm".to_owned(),
                        "default/can:00000100:EngineSpeed".to_owned(),
                    ],
                ),
                (
                    "设备二".to_owned(),
                    vec!["B/xcp:obs_rpm".to_owned(), "A/xcp:obs_rpm".to_owned()],
                ),
            ],
            vec![
                vec!["A/xcp:obs_rpm".to_owned(), "B/xcp:obs_rpm".to_owned()],
                vec!["A/xcp:obs_rpm".to_owned()],
            ],
            vec![vec!["cal_kp".to_owned()], vec!["cal_kp".to_owned()]],
            vec![vec!["cal_mode".to_owned()], Vec::new()],
            1,
        )
        .expect("建立跨设备重绑布局");
    assert!(model.show_page(0));
    assert!(model.create_page_group("双通道"));
    model
        .set_page_group_members(
            "双通道",
            &["A/xcp:obs_rpm".to_owned(), "B/xcp:obs_rpm".to_owned()],
        )
        .expect("设置双通道组");
    assert!(model.set_page_group_collapsed("双通道", true));
    model
}

fn local_object(id: &str, name: &str, kind: &str, signature: &str) -> LocalObject {
    LocalObject {
        id: id.to_owned(),
        name: name.to_owned(),
        kind: kind.to_owned(),
        signature: signature.to_owned(),
    }
}

fn local_channel(
    id: &str,
    label: &str,
    objects: Vec<LocalObject>,
    events: Vec<u16>,
) -> LocalChannel {
    LocalChannel {
        id: id.to_owned(),
        label: label.to_owned(),
        objects,
        events,
    }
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

#[test]
fn migration_export_drops_malformed_adapter_values_before_packaging() {
    let temp = TempDir::new("p10-11-adapter-privacy");
    let layout = Layout::capture(&sample_workbench());
    let cases = [
        (
            "adapter-scalar",
            "schema_version = 2\nadapter = \"adapter-secret-11\"\n".to_owned(),
            "adapter-secret-11",
            "adapter",
        ),
        (
            "fields-scalar",
            "schema_version = 2\n[adapter]\nsource_id = \"kept-source\"\nfields = \"fields-secret-11\"\n"
                .to_owned(),
            "fields-secret-11",
            "adapter.fields",
        ),
        (
            "fields-item",
            "schema_version = 2\n[adapter]\nsource_id = \"kept-source\"\nfields = [\"field-secret-11\"]\n"
                .to_owned(),
            "field-secret-11",
            "adapter.fields[0]",
        ),
    ];
    for (name, config, marker, expected_drop) in cases {
        let prepared = prepare_export(&config, &layout, temp.path(), ExportPurpose::FullMigration)
            .unwrap_or_else(|error| panic!("{name} 不应导出失败：{error}"));
        assert!(
            prepared
                .preview
                .dropped_fields
                .iter()
                .any(|field| field == expected_drop),
            "{name} 缺少移除记录 {expected_drop}：{:?}",
            prepared.preview.dropped_fields
        );
        assert!(!prepared.package.config.contains(marker), "{name}");
        assert!(
            !format!("{:?}", prepared.preview).contains(marker),
            "{name}"
        );
        let encoded = prepared
            .package
            .encode()
            .unwrap_or_else(|error| panic!("{name} 编码失败：{error}"));
        assert!(
            !encoded
                .windows(marker.len())
                .any(|window| window == marker.as_bytes()),
            "{name} 包字节泄漏 {marker}"
        );
        let table: toml::Table = toml::from_str(&prepared.package.config)
            .unwrap_or_else(|error| panic!("{name}：{error}"));
        match name {
            "adapter-scalar" => assert!(table.get("adapter").is_none(), "{name}"),
            "fields-scalar" => {
                let adapter = table["adapter"].as_table().expect("adapter 表");
                assert!(!adapter.contains_key("fields"), "{name}");
                assert_eq!(adapter["source_id"].as_str(), Some("kept-source"), "{name}");
            }
            "fields-item" => {
                let adapter = table["adapter"].as_table().expect("adapter 表");
                assert!(
                    adapter["fields"]
                        .as_array()
                        .expect("fields 数组")
                        .is_empty(),
                    "{name}"
                );
                assert_eq!(adapter["source_id"].as_str(), Some("kept-source"), "{name}");
            }
            _ => unreachable!(),
        }
    }
    assert_no_temporary_items(temp.path());
}

#[test]
fn export_and_import_failures_preserve_existing_files_and_targets() {
    let temp = TempDir::new("p10-11-preserve");
    let root = temp.path();
    let model = sample_workbench();
    let layout = Layout::capture(&model);
    let existing = root.join("existing.openape");
    fs::write(&existing, b"previous-package").expect("写入既有导出包");

    let broken_full = "schema_version = 2\na2l = \"missing.a2l\"\n";
    assert!(
        export_project(
            broken_full,
            &layout,
            root,
            ExportPurpose::FullMigration,
            &existing
        )
        .is_err()
    );
    assert_eq!(
        fs::read(&existing).expect("复读既有包"),
        b"previous-package"
    );

    let broken_signal = "schema_version = 2\ndaq_event = 70000\n";
    assert!(
        export_project(
            broken_signal,
            &layout,
            root,
            ExportPurpose::SignalProfile,
            &existing
        )
        .is_err()
    );
    assert_eq!(
        fs::read(&existing).expect("复读既有包"),
        b"previous-package"
    );
    assert_no_temporary_items(root);

    let blocked = root.join("existing-directory");
    fs::create_dir(&blocked).expect("创建目标目录");
    fs::write(blocked.join("keep.txt"), b"keep").expect("写入目录哨兵");
    let blocked_before = snapshot_dir(&blocked);
    assert!(
        export_project(
            "schema_version = 2\n",
            &layout,
            root,
            ExportPurpose::FullMigration,
            &blocked
        )
        .is_err()
    );
    assert_eq!(snapshot_dir(&blocked), blocked_before);
    assert_no_temporary_items(root);

    let full_package = prepare_export(
        "schema_version = 2\nchannel = \"vcan0\"\n",
        &layout,
        root,
        ExportPurpose::FullMigration,
    )
    .expect("准备完整迁移失败保留样本")
    .package;
    let signal_package = prepare_export(
        "schema_version = 2\ndaq_event = 0\n",
        &layout,
        root,
        ExportPurpose::SignalProfile,
    )
    .expect("准备共享配置失败保留样本")
    .package;
    let full_path = root.join("full.oape");
    let signal_path = root.join("signal.oape");
    full_package.export(&full_path).expect("导出完整迁移样本");
    signal_package
        .export(&signal_path)
        .expect("导出共享配置样本");

    let occupied = root.join("occupied");
    fs::create_dir_all(occupied.join("nested/empty")).expect("创建非空目标目录");
    fs::create_dir(occupied.join("empty-dir")).expect("创建空子目录");
    fs::write(occupied.join("keep.txt"), b"keep").expect("写入目标哨兵");
    fs::write(occupied.join("nested/data.bin"), [0_u8, 1, 2, 255]).expect("写入嵌套哨兵");
    let occupied_before = snapshot_dir(&occupied);
    for package in [&full_path, &signal_path] {
        let error = import_project(package, &occupied).expect_err("非空目标必须拒绝");
        assert!(error.contains("非空"), "{error}");
        assert_eq!(snapshot_dir(&occupied), occupied_before);
        assert_no_temporary_items(root);
    }

    let mut damaged_bytes = fs::read(&full_path).expect("读取完整迁移样包");
    damaged_bytes.pop().expect("样包非空");
    let damaged = root.join("damaged.oape");
    fs::write(&damaged, damaged_bytes).expect("写入截断样包");
    assert!(import_project(&damaged, &occupied).is_err());
    assert_eq!(snapshot_dir(&occupied), occupied_before);
    assert_no_temporary_items(root);
}

#[test]
fn signal_profile_export_and_cross_device_rebind_keep_stable_identities() {
    let temp = TempDir::new("p10-11-rebind");
    let root = temp.path();
    let model = binding_workbench();
    let layout = Layout::capture(&model);
    let config = r#"schema_version = 2
daq_event = 7
channel = "vcan0"
token = "signal-export-secret"
replay = "/private/operator/replay.asc"
script = "/private/operator/link.lua"
draft = "private-draft"
value = 99

[adapter]
source_id = "private-device"
"#;
    let prepared = prepare_export(config, &layout, root, ExportPurpose::SignalProfile)
        .expect("准备仅信号配置");
    assert_eq!(prepared.preview.purpose, ExportPurpose::SignalProfile);
    assert_eq!(prepared.preview.channels, ["A", "B", "default"]);
    assert_eq!(prepared.preview.events, [7]);
    assert_eq!(prepared.preview.active_page, 0);
    assert!(prepared.package.files.is_empty());
    for field in [
        "channel", "token", "replay", "script", "draft", "value", "adapter",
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
    let table: toml::Table = toml::from_str(&prepared.package.config).expect("解析仅信号配置");
    assert_eq!(table.len(), 3);
    assert!(table.contains_key("schema_version"));
    assert!(table.contains_key("signal_profile"));
    assert!(table.contains_key("workbench"));
    let workbench = table["workbench"].as_table().expect("workbench 表");
    for key in ["active", "view", "chart_hidden"] {
        assert!(!workbench.contains_key(key), "共享配置泄漏布局字段 {key}");
    }
    for marker in [
        "vcan0",
        "signal-export-secret",
        "private-device",
        "/private/operator",
        "private-draft",
    ] {
        assert!(!prepared.package.config.contains(marker), "{marker}");
        assert!(
            !format!("{:?}", prepared.preview).contains(marker),
            "{marker}"
        );
    }

    let package_path = root.join("signals.oape");
    let preview = export_project(
        config,
        &layout,
        root,
        ExportPurpose::SignalProfile,
        &package_path,
    )
    .expect("导出共享包");
    assert_eq!(preview, prepared.preview);
    let encoded = fs::read(&package_path).expect("读回共享包");
    for marker in [
        "vcan0",
        "signal-export-secret",
        "private-device",
        "/private/operator",
        "private-draft",
    ] {
        assert!(
            !encoded
                .windows(marker.len())
                .any(|window| window == marker.as_bytes()),
            "共享包字节泄漏 {marker}"
        );
    }

    let imported_dir = root.join("device-b");
    fs::create_dir(&imported_dir).expect("创建设备 B 导入目录");
    let imported = import_project(&package_path, &imported_dir).expect("导入共享包");
    assert_eq!(imported.purpose, ExportPurpose::SignalProfile);
    assert_eq!(imported.format_version, 1);
    assert_eq!(imported.package, prepared.package);
    let signal = imported.signal.clone().expect("共享信号视图");
    assert_eq!(signal.channels, ["A", "B", "default"]);
    assert_eq!(signal.events, [7]);
    assert!(
        signal
            .items
            .iter()
            .any(|item| item.channel == "default" && item.object == "can:00000100:EngineSpeed")
    );
    let mut restored = Workbench::new(NonZeroUsize::MIN);
    imported
        .layout
        .clone()
        .restore(&mut restored)
        .expect("恢复共享布局");
    assert_eq!(
        restored.page_names().collect::<Vec<_>>(),
        ["设备一", "设备二"]
    );
    assert_eq!(restored.active_page(), 0);
    assert_eq!(restored.view, Default::default());
    assert!(!restored.chart_hidden());
    assert_eq!(page_shared(&restored), page_shared(&model));
    assert_eq!(page_calibrations(&restored), page_calibrations(&model));
    assert_eq!(restored.all_page_groups(), model.all_page_groups());

    let local = LocalCatalog {
        channels: vec![
            local_channel(
                "B",
                "工位二",
                vec![
                    local_object("xcp:local_decoy", "xcp:obs_rpm", "observation", ""),
                    local_object("xcp:obs_rpm", "转速", "xcp_observation", "u16"),
                    local_object("cal_mode", "模式", "cal", ""),
                ],
                vec![7],
            ),
            local_channel(
                "A",
                "工位一",
                vec![
                    local_object("xcp:obs_rpm", "转速 A", "observation", "u16"),
                    local_object("cal_kp", "Kp", "calibration", "u32"),
                ],
                vec![7],
            ),
            local_channel(
                "default",
                "默认通道",
                vec![local_object(
                    "can:00000100:EngineSpeed",
                    "发动机转速",
                    "can_signal",
                    "",
                )],
                vec![7],
            ),
        ],
    };
    let signal_before = imported.signal.clone();
    let local_before = local.clone();
    let files_before = snapshot_dir(&imported_dir);
    let report = imported.bind(&local).expect("跨设备绑定共享配置");
    assert!(
        report.is_complete(),
        "{:?}",
        report.issues().collect::<Vec<_>>()
    );
    assert_eq!(imported.signal, signal_before);
    assert_eq!(local, local_before);
    assert_eq!(snapshot_dir(&imported_dir), files_before);
    for (kind, channel, object) in [
        ("observation", "A", "xcp:obs_rpm"),
        ("observation", "B", "xcp:obs_rpm"),
        ("can", "default", "can:00000100:EngineSpeed"),
        ("calibration", "A", "cal_kp"),
        ("calibration", "B", "cal_mode"),
    ] {
        let entry = report
            .entries
            .iter()
            .find(|entry| entry.kind == kind && entry.channel == channel && entry.object == object)
            .unwrap_or_else(|| panic!("缺少绑定项 {kind}/{channel}/{object}"));
        assert_eq!(
            entry.status,
            BindingStatus::Bound,
            "{kind}/{channel}/{object}"
        );
        assert_eq!(entry.local.as_deref(), Some(object));
    }
    let event = report
        .entries
        .iter()
        .find(|entry| entry.kind == "event" && entry.object == "7")
        .expect("事件绑定项");
    assert_eq!(event.status, BindingStatus::Bound);
    assert_eq!(event.local.as_deref(), Some("A,B,default"));
    assert_no_temporary_items(root);
}

#[test]
fn cross_device_rebind_reports_missing_ambiguous_and_incompatible_items() {
    let temp = TempDir::new("p10-11-rebind-neg");
    let layout = Layout::capture(&binding_workbench());
    let prepared = prepare_export(
        "schema_version = 2\ndaq_event = 7\n",
        &layout,
        temp.path(),
        ExportPurpose::SignalProfile,
    )
    .expect("准备重绑配置");
    let profile = parse_signal_profile(&prepared.package.config).expect("解析重绑配置");

    let missing = LocalCatalog {
        channels: vec![local_channel(
            "A",
            "A",
            vec![
                local_object("xcp:other_rpm", "xcp:obs_rpm", "observation", ""),
                local_object("cal_kp", "Kp", "calibration", ""),
            ],
            vec![7],
        )],
    };
    let report = bind_signal_profile(&profile, &missing);
    assert!(!report.is_complete());
    assert!(report.entries.iter().any(|entry| entry.kind == "channel"
        && entry.channel == "B"
        && entry.status == BindingStatus::Missing));
    let same_name = report
        .entries
        .iter()
        .find(|entry| {
            entry.kind == "observation" && entry.channel == "A" && entry.object == "xcp:obs_rpm"
        })
        .expect("同名对象条目");
    assert_eq!(same_name.status, BindingStatus::Missing);
    assert!(same_name.detail.contains("同名"), "{}", same_name.detail);
    assert!(
        same_name.detail.contains("禁止按显示名绑定"),
        "{}",
        same_name.detail
    );

    let ambiguous = LocalCatalog {
        channels: vec![
            local_channel(
                "A",
                "A",
                vec![
                    local_object("xcp:obs_rpm", "rpm", "observation", ""),
                    local_object("cal_kp", "Kp", "calibration", ""),
                ],
                vec![7],
            ),
            local_channel(
                "B",
                "B",
                vec![
                    local_object("xcp:obs_rpm", "rpm", "observation", ""),
                    local_object("xcp:obs_rpm", "rpm copy", "observation", ""),
                    local_object("cal_mode", "mode", "calibration", ""),
                ],
                vec![7],
            ),
            local_channel(
                "default",
                "默认一",
                vec![local_object(
                    "can:00000100:EngineSpeed",
                    "engine",
                    "can",
                    "",
                )],
                vec![7],
            ),
            local_channel("default", "默认二", Vec::new(), vec![7]),
        ],
    };
    let report = bind_signal_profile(&profile, &ambiguous);
    assert!(!report.is_complete());
    assert!(report.entries.iter().any(|entry| entry.kind == "channel"
        && entry.channel == "default"
        && entry.status == BindingStatus::Ambiguous));
    assert!(
        report
            .entries
            .iter()
            .any(|entry| entry.kind == "observation"
                && entry.channel == "B"
                && entry.object == "xcp:obs_rpm"
                && entry.status == BindingStatus::Ambiguous)
    );

    let mut signed_profile = profile.clone();
    signed_profile
        .items
        .iter_mut()
        .find(|item| item.channel == "B" && item.object == "xcp:obs_rpm")
        .expect("B 转速项")
        .signature = "u32".to_owned();
    signed_profile
        .items
        .iter_mut()
        .find(|item| item.channel == "B" && item.object == "cal_mode")
        .expect("B 标定项")
        .signature = "u32".to_owned();
    let incompatible = LocalCatalog {
        channels: vec![
            local_channel(
                "A",
                "A",
                vec![
                    local_object("xcp:obs_rpm", "rpm", "calibration", "u32"),
                    local_object("cal_kp", "Kp", "calibration", ""),
                ],
                Vec::new(),
            ),
            local_channel(
                "B",
                "B",
                vec![
                    local_object("xcp:obs_rpm", "rpm", "observation", ""),
                    local_object("cal_mode", "mode", "calibration", "u16"),
                ],
                vec![7],
            ),
            local_channel(
                "default",
                "default",
                vec![local_object(
                    "can:00000100:EngineSpeed",
                    "engine",
                    "calibration",
                    "",
                )],
                vec![7],
            ),
        ],
    };
    let report = bind_signal_profile(&signed_profile, &incompatible);
    assert!(!report.is_complete());
    let entry = |kind: &str, channel: &str, object: &str| {
        report
            .entries
            .iter()
            .find(|entry| entry.kind == kind && entry.channel == channel && entry.object == object)
            .unwrap_or_else(|| panic!("缺少不兼容项 {kind}/{channel}/{object}"))
    };
    let a_obs = entry("observation", "A", "xcp:obs_rpm");
    assert_eq!(a_obs.status, BindingStatus::Incompatible);
    assert!(a_obs.detail.contains("类别"), "{}", a_obs.detail);
    let b_obs = entry("observation", "B", "xcp:obs_rpm");
    assert_eq!(b_obs.status, BindingStatus::Incompatible);
    assert!(
        b_obs.detail.contains("签名") && b_obs.detail.contains("缺失"),
        "{}",
        b_obs.detail
    );
    let b_cal = entry("calibration", "B", "cal_mode");
    assert_eq!(b_cal.status, BindingStatus::Incompatible);
    assert!(
        b_cal.detail.contains("u16") && b_cal.detail.contains("u32"),
        "{}",
        b_cal.detail
    );
    let default_can = entry("can", "default", "can:00000100:EngineSpeed");
    assert_eq!(default_can.status, BindingStatus::Incompatible);
    assert!(
        default_can.detail.contains("类别"),
        "{}",
        default_can.detail
    );
    assert!(report.entries.iter().any(|entry| entry.kind == "event"
        && entry.object == "7"
        && entry.status == BindingStatus::Incompatible));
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
