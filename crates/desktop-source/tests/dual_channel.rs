//! 两路独立 daemon Demo 上，桌面订阅与标定编辑器对同名信号、标定量互不串线。
#![allow(clippy::expect_used)]

use openape_daemon::boot::{self, Args};
use openape_desktop_source::{
    editor::{Action, Editor},
    portable::PortableProject,
    project::Layout,
    recording::{live::Recorder, open_playback},
    subscribe,
};
use openape_diag::Metrics;
use openape_proto::{
    self as p, calibration_view_client::CalibrationViewClient,
    configuration_client::ConfigurationClient, control_client::ControlClient,
    daq_events_client::DaqEventsClient, session_client::SessionClient, write_client::WriteClient,
};
use openape_workbench::{
    Event, Point, Workbench,
    identity::{DataKey, Generation, Kind, Registry},
};
use std::{
    collections::HashMap,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinHandle, time::Instant};
use tonic::{
    Request, Status,
    transport::{Channel, Endpoint},
};

struct DemoHarness {
    port: u16,
    dir: Option<PathBuf>,
    server: JoinHandle<()>,
    metrics: Arc<Metrics>,
}

impl DemoHarness {
    async fn start(name: &str) -> Self {
        Self::configured(name, |_| {}).await
    }
    async fn configured(name: &str, configure: impl FnOnce(&mut boot::Args)) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "openape-desktop-source-dual-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建演示状态目录");
        let mut args = demo_args(&dir);
        configure(&mut args);
        let metrics = Arc::new(Metrics::new());
        let prepared = boot::prepare(&args, Arc::clone(&metrics))
            .await
            .expect("启动独立演示 daemon");
        let port = prepared.address.port();
        let server = tokio::spawn(async move {
            axum::serve(prepared.listener, prepared.app)
                .await
                .expect("演示 daemon 应正常服务");
        });
        Self {
            port,
            dir: Some(dir),
            server,
            metrics,
        }
    }

    async fn stop(mut self) {
        self.server.abort();
        let _ = (&mut self.server).await;
        if let Some(dir) = self.dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Drop for DemoHarness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn demo_args(dir: &Path) -> Args {
    Args {
        backend: None,
        config: None,
        listen: "127.0.0.1:0".to_owned(),
        demo: true,
        dbc: None,
        channel: None,
        replay: None,
        xcp_udp: None,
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
        samples: Vec::new(),
        script: None,
        script_report: None,
        script_worker: None,
        script_tick_us: 1_000,
        script_stateful: false,
        script_lease: None,
        script_actor: "script:openaped".to_owned(),
        elf: None,
        a2l: None,
        state_dir: Some(dir.to_owned()),
        quirk_file: None,
        print_config: false,
    }
}

async fn call(editor: &mut Editor, action: Action) -> Result<String, String> {
    tokio::time::timeout(Duration::from_secs(5), editor.run(action))
        .await
        .expect("桌面编辑动作应在限时内返回")
}

async fn acquired(harness: &DemoHarness) -> Editor {
    let mut editor = Editor::new(harness.port);
    call(&mut editor, Action::Acquire)
        .await
        .expect("申请写权应成功");
    editor
}

async fn channel(port: u16) -> Channel {
    Endpoint::from_shared(format!("http://127.0.0.1:{port}"))
        .expect("本机端口应可构造地址")
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .connect()
        .await
        .expect("应能连接演示 daemon")
}

async fn read_without_lease(port: u16) -> Status {
    let mut client = CalibrationViewClient::new(channel(port).await);
    client
        .read_values(Request::new(p::CalibrationSymbol {
            symbol: "cal_kp".to_owned(),
        }))
        .await
        .expect_err("真实 daemon 必须拒绝未带写权的读取")
}

async fn audits(port: u16) -> Vec<p::AuditEntry> {
    WriteClient::new(channel(port).await)
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("查询真实审计日志")
        .into_inner()
        .entries
}

async fn next_signal_id(events: &mut mpsc::Receiver<Event>) -> String {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Some(Event::Value(id, point)) => {
                    assert!(point.value.is_finite(), "信号值应为有限数");
                    return id;
                }
                Some(Event::DaqReceived) => {}
                Some(Event::End) => panic!("订阅不应正常结束"),
                Some(Event::Failed(reason)) => panic!("订阅失败: {reason}"),
                None => panic!("订阅通道不应提前关闭"),
            }
        }
    })
    .await
    .expect("限时内应收到桌面订阅信号")
}

async fn two_signal_ids(events: &mut mpsc::Receiver<Event>) -> Vec<String> {
    let mut ids = Vec::new();
    while ids.len() < 2 {
        let id = next_signal_id(events).await;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids.sort();
    ids
}

fn compact_hex(value: &str) -> String {
    value.chars().filter(|c| !c.is_whitespace()).collect()
}

fn empty_request() -> Request<p::Empty> {
    Request::new(p::Empty {})
}

fn assert_demo_measurement(id: &str, value: f64) {
    assert!(value.is_finite(), "{id} 值应为有限数");
    if id.ends_with("xcp:obs_rpm") {
        assert!(
            (700.0..=6100.0).contains(&value),
            "{id} 的演示转速超出预期范围：{value}"
        );
    } else if id.ends_with("xcp:obs_flags") {
        assert!(
            (50.0..=1100.0).contains(&value),
            "{id} 的演示标志位超出预期范围：{value}"
        );
    }
}

fn drain_backlog(events: &mut mpsc::Receiver<Event>) {
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(&event, Event::End | Event::Failed(_)),
            "操作期间不应中断订阅：{event:?}"
        );
    }
}

async fn next_daq_batch(
    events: &mut mpsc::Receiver<Event>,
    prefix: &str,
    workbench: &mut Workbench,
    mut recorder: Option<&mut Recorder>,
    observed: &mut Vec<(String, Point)>,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Some(Event::Value(id, point)) => {
                    assert_demo_measurement(&id, point.value);
                    let full = format!("{prefix}/{id}");
                    if let Some(rec) = recorder.as_deref_mut() {
                        rec.observe(&Event::Value(full.clone(), point));
                    }
                    workbench.apply(Event::Value(full.clone(), point));
                    observed.push((full, point));
                }
                Some(Event::DaqReceived) => {
                    workbench.apply(Event::DaqReceived);
                    break;
                }
                Some(Event::End) => panic!("订阅不应正常结束"),
                Some(Event::Failed(reason)) => panic!("订阅失败：{reason}"),
                None => panic!("订阅通道不应提前关闭"),
            }
        }
    })
    .await
    .expect("限时内应收到 DAQ 批次");
}

async fn measure_window(
    events: &mut mpsc::Receiver<Event>,
    prefix: &str,
    window: Duration,
    workbench: &mut Workbench,
    mut recorder: Option<&mut Recorder>,
    observed: &mut Vec<(String, Point)>,
) -> (usize, usize) {
    let deadline = Instant::now() + window;
    let (mut flags, mut rpm) = (0usize, 0usize);
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline - now;
        match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Some(Event::Value(id, point))) => {
                assert_demo_measurement(&id, point.value);
                let full = format!("{prefix}/{id}");
                if let Some(rec) = recorder.as_deref_mut() {
                    rec.observe(&Event::Value(full.clone(), point));
                }
                workbench.apply(Event::Value(full.clone(), point));
                observed.push((full, point));
                if id == "xcp:obs_flags" {
                    flags += 1;
                } else if id == "xcp:obs_rpm" {
                    rpm += 1;
                }
            }
            Ok(Some(Event::DaqReceived)) => {
                workbench.apply(Event::DaqReceived);
            }
            Ok(Some(Event::End)) => panic!("订阅不应正常结束"),
            Ok(Some(Event::Failed(reason))) => panic!("订阅失败：{reason}"),
            Ok(None) => panic!("订阅通道不应提前关闭"),
            Err(_) => break,
        }
    }
    (flags, rpm)
}

async fn next_shared_daq_batch(
    events: &mut mpsc::Receiver<Event>,
    prefix: &str,
    workbenches: &mut [&mut Workbench],
    value_counts: &mut HashMap<String, usize>,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Some(Event::Value(id, point)) => {
                    assert_demo_measurement(&id, point.value);
                    let full = format!("{prefix}/{id}");
                    *value_counts.entry(full.clone()).or_default() += 1;
                    for workbench in workbenches.iter_mut() {
                        workbench.apply(Event::Value(full.clone(), point));
                    }
                }
                Some(Event::DaqReceived) => {
                    for workbench in workbenches.iter_mut() {
                        workbench.apply(Event::DaqReceived);
                    }
                    break;
                }
                Some(Event::End) => panic!("订阅不应正常结束"),
                Some(Event::Failed(reason)) => panic!("订阅失败：{reason}"),
                None => panic!("订阅通道不应提前关闭"),
            }
        }
    })
    .await
    .expect("限时内应收到 DAQ 批次");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_demo_channels_keep_same_named_editor_and_signal_state_isolated() {
    let daemon_a = DemoHarness::start("a").await;
    let daemon_b = DemoHarness::start("b").await;

    for daemon in [&daemon_a, &daemon_b] {
        let denied = read_without_lease(daemon.port).await;
        assert_eq!(
            denied.code(),
            tonic::Code::PermissionDenied,
            "未持写权读取必须由真实租约拒绝"
        );
    }

    let mut events_a = subscribe(daemon_a.port, Vec::new());
    let mut events_b = subscribe(daemon_b.port, Vec::new());
    let ids_a = two_signal_ids(&mut events_a).await;
    let ids_b = two_signal_ids(&mut events_b).await;
    let expected_signals = vec!["xcp:obs_flags".to_owned(), "xcp:obs_rpm".to_owned()];
    assert_eq!(ids_a, expected_signals, "A 路应收到两路同名工程信号");
    assert_eq!(ids_b, expected_signals, "B 路应收到两路同名工程信号");

    drop(events_a);
    assert!(
        next_signal_id(&mut events_b).await.starts_with("xcp:"),
        "A 路订阅掉线后 B 路仍应持续有信号"
    );

    let mut editor_a = acquired(&daemon_a).await;
    let mut editor_b = acquired(&daemon_b).await;
    assert_eq!(
        call(&mut editor_a, Action::Read("cal_kp".to_owned()))
            .await
            .expect("A 路读取同名标定量"),
        "cal_kp = 1.5"
    );
    assert_eq!(
        call(&mut editor_b, Action::Read("cal_kp".to_owned()))
            .await
            .expect("B 路读取同名标定量"),
        "cal_kp = 1.5"
    );

    let commit_a = call(&mut editor_a, Action::Commit("cal_kp = 2.5".to_owned()))
        .await
        .expect("A 路经真实设备链路写入");
    assert!(commit_a.contains("批量提交成功"));
    assert!(commit_a.contains("审计:"));
    assert!(commit_a.contains("cal_kp"));
    assert_eq!(
        call(&mut editor_a, Action::Read("cal_kp".to_owned()))
            .await
            .expect("A 路写后回读"),
        "cal_kp = 2.5"
    );
    assert_eq!(
        call(&mut editor_b, Action::Read("cal_kp".to_owned()))
            .await
            .expect("A 写入不得改变 B 路同名标定量"),
        "cal_kp = 1.5"
    );
    let audit_a = audits(daemon_a.port).await;
    assert_eq!(audit_a.len(), 1);
    assert_eq!(audit_a[0].symbol, "cal_kp");
    assert_eq!(compact_hex(&audit_a[0].before_hex), "0000c03f");
    assert_eq!(compact_hex(&audit_a[0].after_hex), "00002040");
    assert!(audits(daemon_b.port).await.is_empty());

    let commit_b = call(&mut editor_b, Action::Commit("cal_kp = 20.5".to_owned()))
        .await
        .expect("B 路经真实设备链路写入");
    assert!(commit_b.contains("批量提交成功"));
    assert!(commit_b.contains("审计:"));
    assert_eq!(
        call(&mut editor_b, Action::Read("cal_kp".to_owned()))
            .await
            .expect("B 路写后回读"),
        "cal_kp = 20.5"
    );
    assert_eq!(
        call(&mut editor_a, Action::Read("cal_kp".to_owned()))
            .await
            .expect("B 写入不得改变 A 路同名标定量"),
        "cal_kp = 2.5"
    );
    let audit_b = audits(daemon_b.port).await;
    assert_eq!(audit_b.len(), 1);
    assert_eq!(audit_b[0].symbol, "cal_kp");
    assert_eq!(compact_hex(&audit_b[0].before_hex), "0000c03f");
    assert_eq!(compact_hex(&audit_b[0].after_hex), "0000a441");
    assert_eq!(audits(daemon_a.port).await.len(), 1);

    assert_eq!(
        call(&mut editor_a, Action::Release)
            .await
            .expect("释放 A 路写权"),
        "已释放写权"
    );
    assert!(
        call(&mut editor_a, Action::Read("cal_kp".to_owned()))
            .await
            .is_err(),
        "A 路释放写权后不得继续读取"
    );
    daemon_a.stop().await;

    assert_eq!(
        call(&mut editor_b, Action::Read("cal_kp".to_owned()))
            .await
            .expect("A 路释放并掉线后 B 路仍可读取"),
        "cal_kp = 20.5"
    );
    let commit_b_again = call(&mut editor_b, Action::Commit("cal_kp = 3".to_owned()))
        .await
        .expect("A 路掉线后 B 路仍可写入");
    assert!(commit_b_again.contains("批量提交成功"));
    assert_eq!(
        call(&mut editor_b, Action::Read("cal_kp".to_owned()))
            .await
            .expect("B 路再次写后回读"),
        "cal_kp = 3"
    );
    let audit_b = audits(daemon_b.port).await;
    assert_eq!(audit_b.len(), 2);
    assert!(audit_b.iter().any(|entry| {
        entry.symbol == "cal_kp"
            && compact_hex(&entry.before_hex) == "0000a441"
            && compact_hex(&entry.after_hex) == "00004040"
    }));
    assert!(
        next_signal_id(&mut events_b).await.starts_with("xcp:"),
        "A 路 daemon 掉线后 B 路订阅仍可用"
    );

    drop(events_b);
    daemon_b.stop().await;
}

async fn record_rpm(
    events: &mut mpsc::Receiver<Event>,
    recorder: &mut openape_desktop_source::recording::live::Recorder,
    prefix: &str,
) -> (u64, f64) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.expect("订阅提前关闭") {
                Event::Value(id, point) if id == "xcp:obs_rpm" => {
                    assert_demo_measurement(&id, point.value);
                    let sample = (point.time_us, point.value);
                    recorder.observe(&Event::Value(format!("{prefix}/{id}"), point));
                    return sample;
                }
                Event::Value(..) | Event::DaqReceived => {}
                Event::End | Event::Failed(_) => panic!("取得转速前订阅终止"),
            }
        }
    })
    .await
    .expect("限时内取得转速")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recording_keeps_same_named_tracks_separate_after_one_subscription_closes() {
    let a = DemoHarness::start("record-a").await;
    let b = DemoHarness::start("record-b").await;
    let mut left = subscribe(a.port, vec![]);
    let mut right = subscribe(b.port, vec![]);
    let ids = ["A/xcp:obs_rpm".to_owned(), "B/xcp:obs_rpm".to_owned()];
    let mut recorder =
        Recorder::start(b.dir.clone().expect("录制目录"), &ids).expect("开始双路录制");
    let first = record_rpm(&mut left, &mut recorder, "A").await;
    let mut continuing = vec![record_rpm(&mut right, &mut recorder, "B").await];
    drop(left);
    a.stop().await;
    // 清掉掉线前可能积压的旧值，核验 B 仍在产生新样本。
    while right.try_recv().is_ok() {}
    for _ in 0..3 {
        continuing.push(record_rpm(&mut right, &mut recorder, "B").await);
    }
    assert!(continuing[3].0 > continuing[0].0);
    let done = recorder.finish().expect("正常收尾");
    assert_eq!(done.counts.received, 5);
    assert_eq!(done.counts.written, 5);
    assert_eq!(done.counts.dropped, 0);
    let tracks = open_playback(&done.dir).expect("重开双路录制");
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].id, ids[0]);
    assert_eq!(tracks[0].points, [first]);
    assert_eq!(tracks[1].id, ids[1]);
    assert_eq!(tracks[1].points, continuing);
    drop(right);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_named_daq_values_and_histories_stay_isolated_across_disconnect() {
    let a = DemoHarness::start("daq-values-a").await;
    let b = DemoHarness::start("daq-values-b").await;
    let mut left = subscribe(a.port, Vec::new());
    let mut right = subscribe(b.port, Vec::new());
    let mut data = Workbench::new(NonZeroUsize::new(64).expect("历史容量"));
    let mut observed = Vec::new();

    for _ in 0..6 {
        next_daq_batch(&mut left, "A", &mut data, None, &mut observed).await;
    }
    for _ in 0..3 {
        next_daq_batch(&mut right, "B", &mut data, None, &mut observed).await;
    }

    for id in [
        "A/xcp:obs_flags",
        "A/xcp:obs_rpm",
        "B/xcp:obs_flags",
        "B/xcp:obs_rpm",
    ] {
        let history = data.curve(id).expect("两路同名历史都应存在");
        let expected: Vec<Point> = observed
            .iter()
            .filter(|(current, _)| current == id)
            .map(|(_, point)| *point)
            .collect();
        assert_eq!(
            history.iter().copied().collect::<Vec<_>>(),
            expected,
            "{id} 历史应与本路接收序列一致"
        );
    }
    assert_eq!(data.curve("A/xcp:obs_rpm").expect("A 历史").len(), 6);
    assert_eq!(data.curve("B/xcp:obs_rpm").expect("B 历史").len(), 3);
    assert!(
        data.curve("xcp:obs_rpm").is_none(),
        "未加通道前缀的同名项不应混入"
    );
    assert_eq!(data.counts(), (9, 0));

    drop(left);
    a.stop().await;
    drain_backlog(&mut right);
    for _ in 0..3 {
        next_daq_batch(&mut right, "B", &mut data, None, &mut observed).await;
    }
    let b_expected: Vec<Point> = observed
        .iter()
        .filter(|(current, _)| current == "B/xcp:obs_rpm")
        .map(|(_, point)| *point)
        .collect();
    let b_actual: Vec<Point> = data
        .curve("B/xcp:obs_rpm")
        .expect("B 历史")
        .iter()
        .copied()
        .collect();
    assert_eq!(b_actual, b_expected);
    assert_eq!(b_actual.len(), 6);
    assert!(
        b_actual
            .windows(2)
            .all(|pair| pair[0].time_us <= pair[1].time_us),
        "B 路断开 A 后历史时间应保持单调"
    );
    assert_eq!(data.curve("A/xcp:obs_rpm").expect("A 历史").len(), 6);
    drop(right);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_and_chart_references_share_one_subscription_and_history() {
    let a = DemoHarness::start("daq-refs-a").await;
    let b = DemoHarness::start("daq-refs-b").await;
    let generation = Generation {
        instance: 1,
        epoch: 1,
        revision: 1,
    };
    let key_a = DataKey {
        project: "demo".to_owned(),
        source: "ecu".to_owned(),
        channel: "A".to_owned(),
        kind: Kind::Observation,
        object: "xcp:obs_rpm".to_owned(),
    };
    let key_b = DataKey {
        channel: "B".to_owned(),
        ..key_a.clone()
    };

    let mut subscriptions: Registry<Option<mpsc::Receiver<Event>>> = Registry::default();
    let mut created = 0usize;
    for view in [1, 2, 3, 11, 12] {
        assert!(subscriptions.attach(key_a.clone(), generation, view, || {
            created += 1;
            Some(subscribe(a.port, Vec::new()))
        }));
        assert!(subscriptions.attach(key_b.clone(), generation, view, || {
            created += 1;
            Some(subscribe(b.port, Vec::new()))
        }));
    }
    assert_eq!(created, 2, "三页加两图只应为每路各建一次订阅");
    let mut rx_a = subscriptions
        .receive(&key_a, generation)
        .expect("A 共享节点")
        .take()
        .expect("A 订阅只创建一次");
    let mut rx_b = subscriptions
        .receive(&key_b, generation)
        .expect("B 共享节点")
        .take()
        .expect("B 订阅只创建一次");
    assert!(subscriptions.get(&key_a, 1).is_some());
    assert!(subscriptions.get(&key_a, 11).is_some());
    assert!(subscriptions.get(&key_a, 12).is_some());
    assert!(subscriptions.get(&key_a, 99).is_none());

    let ids = vec![
        "A/xcp:obs_flags".to_owned(),
        "A/xcp:obs_rpm".to_owned(),
        "B/xcp:obs_flags".to_owned(),
        "B/xcp:obs_rpm".to_owned(),
    ];
    let mut one_page = Workbench::new(NonZeroUsize::new(64).expect("历史容量"));
    one_page
        .restore_pages(vec![("单页".to_owned(), ids.clone())], 0)
        .expect("单页引用");
    let mut many_pages = Workbench::new(NonZeroUsize::new(64).expect("历史容量"));
    many_pages
        .restore_pages_with_shared(
            vec![
                ("工况 1".to_owned(), ids.clone()),
                ("工况 2".to_owned(), ids.iter().rev().cloned().collect()),
                ("工况 3".to_owned(), ids.clone()),
            ],
            vec![
                vec!["A/xcp:obs_rpm".to_owned(), "B/xcp:obs_rpm".to_owned()],
                vec!["A/xcp:obs_rpm".to_owned()],
                Vec::new(),
            ],
            0,
        )
        .expect("三页引用");

    let mut value_counts = HashMap::new();
    for _ in 0..8 {
        next_shared_daq_batch(
            &mut rx_a,
            "A",
            &mut [&mut one_page, &mut many_pages],
            &mut value_counts,
        )
        .await;
        next_shared_daq_batch(
            &mut rx_b,
            "B",
            &mut [&mut one_page, &mut many_pages],
            &mut value_counts,
        )
        .await;
    }
    assert_eq!(one_page.counts(), (16, 0));
    assert_eq!(many_pages.counts(), (16, 0));
    assert_eq!(value_counts.len(), ids.len());
    assert_eq!(
        value_counts.values().sum::<usize>(),
        32,
        "每个 DAQ 批次只应解码出两项"
    );
    for (id, count) in &value_counts {
        assert_eq!(*count, 8, "{id} 应各收到 8 个样本");
        let single = one_page.curve(id).expect("单页历史");
        let shared = many_pages.curve(id).expect("多页历史");
        assert_eq!(single.len(), 8);
        assert_eq!(shared.len(), 8);
        assert_eq!(shared, single, "三页与两图引用不应重复写历史");
    }

    for page in 0..3 {
        assert!(many_pages.show_page(page));
        for id in &ids {
            assert_eq!(many_pages.curve(id), one_page.curve(id));
        }
    }

    assert!(many_pages.show_page(0));
    many_pages.remove("A/xcp:obs_rpm");
    assert!(!many_pages.selected().iter().any(|id| id == "A/xcp:obs_rpm"));
    assert!(many_pages.curve("A/xcp:obs_rpm").is_some());
    assert!(many_pages.show_page(1));
    assert!(many_pages.selected().iter().any(|id| id == "A/xcp:obs_rpm"));
    assert!(many_pages.close_page());
    assert_eq!(
        many_pages.page_names().collect::<Vec<_>>(),
        ["工况 1", "工况 3"]
    );
    assert_eq!(many_pages.active_page(), 1);
    assert!(many_pages.selected().iter().any(|id| id == "A/xcp:obs_rpm"));
    assert!(subscriptions.detach(&key_a, 2).is_none());
    assert!(subscriptions.detach(&key_b, 2).is_none());
    assert!(subscriptions.get(&key_a, 2).is_none());
    assert!(subscriptions.get(&key_a, 1).is_some());

    for _ in 0..2 {
        next_shared_daq_batch(
            &mut rx_a,
            "A",
            &mut [&mut one_page, &mut many_pages],
            &mut value_counts,
        )
        .await;
        next_shared_daq_batch(
            &mut rx_b,
            "B",
            &mut [&mut one_page, &mut many_pages],
            &mut value_counts,
        )
        .await;
    }
    assert_eq!(value_counts.values().sum::<usize>(), 40);
    for id in &ids {
        assert_eq!(one_page.curve(id).expect("单页继续接收").len(), 10);
        assert_eq!(many_pages.curve(id).expect("多页继续接收").len(), 10);
    }
    assert!(a.metrics.snapshot().daq_frames_total >= 8);
    assert!(b.metrics.snapshot().daq_frames_total >= 8);

    assert!(subscriptions.detach(&key_a, 1).is_none());
    assert!(subscriptions.get(&key_a, 1).is_none());
    assert!(subscriptions.get(&key_a, 11).is_some());
    let mut recreated = 0usize;
    assert!(subscriptions.attach(key_a.clone(), generation, 1, || {
        recreated += 1;
        None
    }));
    assert_eq!(recreated, 0, "重复引用不应重新创建订阅");
    for view in [1, 3, 11] {
        assert!(subscriptions.detach(&key_a, view).is_none());
    }
    assert!(
        subscriptions.detach(&key_a, 12).is_some(),
        "最后一份引用离开时才释放共享节点"
    );
    assert!(subscriptions.get(&key_a, 12).is_none());
    for view in [1, 3, 11] {
        assert!(subscriptions.detach(&key_b, view).is_none());
    }
    assert!(subscriptions.detach(&key_b, 12).is_some());

    drop(rx_a);
    drop(rx_b);
    a.stop().await;
    b.stop().await;
}

#[test]
fn legacy_project_defaults_to_single_page_and_paging_round_trips_references() {
    let legacy = Layout::parse("schema_version = 1\n").expect("旧工程缺少布局应默认单页");
    let mut defaulted = Workbench::new(NonZeroUsize::new(16).expect("历史容量"));
    legacy.restore(&mut defaulted).expect("恢复默认单页");
    assert_eq!(defaulted.page_names().collect::<Vec<_>>(), ["工况 1"]);
    assert_eq!(defaulted.active_page(), 0);
    assert!(defaulted.selected().is_empty());
    assert!(defaulted.shared_members().is_empty());
    assert!(defaulted.page_calibrations("A").is_empty());
    assert!(defaulted.page_calibrations("B").is_empty());

    let legacy_layout = Layout::parse(
        r#"
schema_version = 1
[workbench]
active = 0
pages = [["旧页", ["A/xcp:obs_flags", "B/xcp:obs_rpm"]]]
"#,
    )
    .expect("旧版 workbench 布局应兼容默认空组");
    let mut old = Workbench::new(NonZeroUsize::new(16).expect("历史容量"));
    legacy_layout.restore(&mut old).expect("恢复旧版布局");
    assert_eq!(old.selected(), ["A/xcp:obs_flags", "B/xcp:obs_rpm"]);
    assert!(old.shared_members().is_empty());
    assert!(old.page_calibrations("A").is_empty());
    assert!(old.page_calibrations("B").is_empty());

    let pages = vec![
        (
            "低速".to_owned(),
            vec![
                "A/xcp:obs_flags".to_owned(),
                "A/xcp:obs_rpm".to_owned(),
                "B/xcp:obs_rpm".to_owned(),
            ],
        ),
        (
            "高速".to_owned(),
            vec![
                "B/xcp:obs_flags".to_owned(),
                "B/xcp:obs_rpm".to_owned(),
                "A/xcp:obs_rpm".to_owned(),
            ],
        ),
        (
            "对比".to_owned(),
            vec!["A/xcp:obs_rpm".to_owned(), "B/xcp:obs_rpm".to_owned()],
        ),
    ];
    let shared = vec![
        vec!["A/xcp:obs_rpm".to_owned(), "B/xcp:obs_rpm".to_owned()],
        vec!["B/xcp:obs_rpm".to_owned()],
        vec!["A/xcp:obs_rpm".to_owned(), "B/xcp:obs_rpm".to_owned()],
    ];
    let cals_a = vec![
        vec!["cal_kp".to_owned()],
        Vec::new(),
        vec!["cal_kp".to_owned()],
    ];
    let cals_b = vec![
        Vec::new(),
        vec!["cal_mode".to_owned()],
        vec!["cal_mode".to_owned()],
    ];
    let mut data = Workbench::new(NonZeroUsize::new(16).expect("历史容量"));
    data.restore_pages_with_shared_and_calibrations(
        pages.clone(),
        shared.clone(),
        cals_a.clone(),
        cals_b.clone(),
        1,
    )
    .expect("建立三页引用");
    let packed = Layout::capture(&data)
        .pack("schema_version = 1\n", Path::new("."))
        .expect("打包分页布局");
    let bytes = packed.encode().expect("编码工程包");
    let decoded = PortableProject::decode(&bytes).expect("解码工程包");
    let parsed = Layout::parse(&decoded.config).expect("解析工程布局");
    let mut restored = Workbench::new(NonZeroUsize::new(16).expect("历史容量"));
    parsed.restore(&mut restored).expect("恢复工程布局");
    assert_eq!(restored.active_page(), 1);
    for (index, (name, selected)) in pages.iter().enumerate() {
        assert!(restored.show_page(index));
        assert_eq!(restored.page_names().nth(index), Some(name.as_str()));
        assert_eq!(restored.selected(), selected.as_slice());
        assert_eq!(restored.shared_members(), shared[index].as_slice());
        assert_eq!(restored.page_calibrations("A"), cals_a[index].as_slice());
        assert_eq!(restored.page_calibrations("B"), cals_b[index].as_slice());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paging_edits_do_not_reconnect_or_reconfigure_capture() {
    let a = DemoHarness::start("paging-live-a").await;
    let b = DemoHarness::start("paging-live-b").await;
    let mut rx_a = subscribe(a.port, Vec::new());
    let mut rx_b = subscribe(b.port, Vec::new());
    let ids = vec![
        "A/xcp:obs_flags".to_owned(),
        "A/xcp:obs_rpm".to_owned(),
        "B/xcp:obs_flags".to_owned(),
        "B/xcp:obs_rpm".to_owned(),
    ];
    let mut data = Workbench::new(NonZeroUsize::new(128).expect("历史容量"));
    data.restore_pages(
        vec![
            ("低速".to_owned(), ids.clone()),
            ("高速".to_owned(), ids.iter().rev().cloned().collect()),
        ],
        0,
    )
    .expect("双通道分页");
    let mut observed = Vec::new();
    for _ in 0..3 {
        next_daq_batch(&mut rx_a, "A", &mut data, None, &mut observed).await;
        next_daq_batch(&mut rx_b, "B", &mut data, None, &mut observed).await;
    }
    assert_eq!(data.curve("A/xcp:obs_rpm").expect("A 历史").len(), 3);
    assert_eq!(data.curve("B/xcp:obs_rpm").expect("B 历史").len(), 3);

    let mut session_a = SessionClient::new(channel(a.port).await);
    let mut session_b = SessionClient::new(channel(b.port).await);
    let mut config_a = ConfigurationClient::new(channel(a.port).await);
    let mut config_b = ConfigurationClient::new(channel(b.port).await);
    let before_session_a = session_a
        .get_session(empty_request())
        .await
        .expect("读取 A 会话")
        .into_inner();
    let before_session_b = session_b
        .get_session(empty_request())
        .await
        .expect("读取 B 会话")
        .into_inner();
    let before_config_a = config_a
        .get_config(empty_request())
        .await
        .expect("读取 A 配置")
        .into_inner();
    let before_config_b = config_b
        .get_config(empty_request())
        .await
        .expect("读取 B 配置")
        .into_inner();
    assert!(before_session_a.linked && before_session_a.capturing);
    assert!(before_session_b.linked && before_session_b.capturing);
    let frames_before = a.metrics.snapshot().daq_frames_total;

    assert!(data.show_page(1));
    assert!(data.rename_page("高速对比"));
    assert!(data.move_page(0));
    assert!(data.add_page("归档"));
    assert_eq!(data.active_page(), 2);
    assert!(data.show_page(0));
    assert!(data.copy_selected_to_page(2));
    assert!(data.show_page(2));
    assert!(data.toggle_shared("A/xcp:obs_rpm"));
    assert!(data.move_page(0));
    assert!(data.close_page());
    assert!(data.undo_page_edit());
    assert!(data.redo_page_edit());
    assert!(data.show_page(1));
    assert_eq!(data.selected(), ids.as_slice());
    let before_remove = data.selected().len();
    data.remove("A/xcp:obs_flags");
    assert_eq!(data.selected().len(), before_remove - 1);
    assert!(data.show_page(0));
    assert!(
        data.selected().iter().any(|id| id == "A/xcp:obs_flags"),
        "其他页仍保留该引用"
    );

    // 保留操作期间积压的全部事件，避免在批次中间丢弃部分值。
    let before_counts = data.counts();
    let frames_b = b.metrics.snapshot().daq_frames_total;
    assert!(data.set_chart_hidden(true));
    data.set_preview_paused(true);
    let mut batches = 0;
    while batches < 3
        || a.metrics.snapshot().daq_frames_total <= frames_before
        || b.metrics.snapshot().daq_frames_total <= frames_b
    {
        assert!(batches < 96, "两路后台采集计数必须增长");
        assert!(data.show_page((batches + 1) % 2));
        next_daq_batch(&mut rx_a, "A", &mut data, None, &mut observed).await;
        next_daq_batch(&mut rx_b, "B", &mut data, None, &mut observed).await;
        batches += 1;
        assert_eq!(data.counts(), (before_counts.0 + 2 * batches as u64, 0));
        assert_eq!(data.curve("A/xcp:obs_rpm").expect("冻结预览").len(), 3);
    }
    data.set_preview_paused(false);
    for id in &ids {
        assert_eq!(data.history(id).expect("隐藏期间的历史").len(), 3 + batches);
    }
    assert!(data.set_chart_hidden(false));
    for id in &ids {
        assert_eq!(data.curve(id).expect("恢复显示").len(), 3 + batches);
    }

    let after_session_a = session_a
        .get_session(empty_request())
        .await
        .expect("A 会话")
        .into_inner();
    let after_session_b = session_b
        .get_session(empty_request())
        .await
        .expect("B 会话")
        .into_inner();
    let after_config_a = config_a
        .get_config(empty_request())
        .await
        .expect("A 配置")
        .into_inner();
    let after_config_b = config_b
        .get_config(empty_request())
        .await
        .expect("B 配置")
        .into_inner();
    assert_eq!(after_session_a, before_session_a, "分页编辑不得重连或停采");
    assert_eq!(after_session_b, before_session_b, "另一路会话不得受影响");
    assert_eq!(after_config_a, before_config_a, "分页编辑不得改采集配置");
    assert_eq!(after_config_b, before_config_b, "另一路配置不得受影响");

    drop(rx_a);
    drop(rx_b);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn named_event_switch_changes_only_target_cadence_and_keeps_recording() {
    let a = DemoHarness::start("event-switch-a").await;
    let b = DemoHarness::start("event-switch-b").await;

    let mut control = ControlClient::new(channel(a.port).await);
    let capture = control
        .set_capture(Request::new(p::CaptureRequest {
            lists: vec![
                p::CaptureList {
                    event: 0,
                    prescaler: 1,
                    measurement_ids: vec!["xcp:obs_flags".to_owned()],
                },
                p::CaptureList {
                    event: 0,
                    prescaler: 1,
                    measurement_ids: vec!["xcp:obs_rpm".to_owned()],
                },
            ],
        }))
        .await
        .expect("按两条列表配置采集")
        .into_inner();
    assert!(capture.linked && capture.capturing, "重配后应继续采集");

    let mut events = DaqEventsClient::new(channel(a.port).await);
    let directory = events
        .query(empty_request())
        .await
        .expect("查询事件目录")
        .into_inner();
    assert_eq!(directory.list_events, [0, 0]);
    assert_eq!(
        directory
            .events
            .iter()
            .map(|event| event.index)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(
        directory
            .events
            .iter()
            .map(|event| event.name.as_str())
            .collect::<Vec<_>>(),
        ["sim-tick", "sim-slow"]
    );
    let token0 = directory.layout_token.clone();
    assert!(!token0.is_empty(), "查询结果应携带布局令牌");

    let mut primary = subscribe(a.port, Vec::new());
    let mut unrelated = subscribe(a.port, Vec::new());
    let mut secondary = subscribe(b.port, Vec::new());

    let record_ids = vec!["A/xcp:obs_flags".to_owned(), "A/xcp:obs_rpm".to_owned()];
    let mut recorder =
        Recorder::start(a.dir.clone().expect("录制目录"), &record_ids).expect("开始录制");
    let mut workbench = Workbench::new(NonZeroUsize::new(1024).expect("历史容量"));
    workbench
        .restore_pages(
            vec![
                ("事件".to_owned(), record_ids.clone()),
                ("对照".to_owned(), vec!["B/xcp:obs_rpm".to_owned()]),
            ],
            0,
        )
        .expect("建立布局");
    let layout_before = toml::Value::try_from(Layout::capture(&workbench)).expect("布局转 TOML");
    let mut observed = Vec::new();

    let (warm_flags, warm_rpm) = measure_window(
        &mut primary,
        "A",
        Duration::from_millis(150),
        &mut workbench,
        Some(&mut recorder),
        &mut observed,
    )
    .await;
    assert!(
        warm_flags > 0 && warm_rpm > 0,
        "事件切换前两条列表都应出样：{warm_flags} / {warm_rpm}"
    );

    let (flags_before, rpm_before) = measure_window(
        &mut primary,
        "A",
        Duration::from_millis(500),
        &mut workbench,
        Some(&mut recorder),
        &mut observed,
    )
    .await;
    assert!(flags_before >= 10, "快事件标志采样过少：{flags_before}");
    assert!(rpm_before >= 10, "无关列表采样过少：{rpm_before}");
    let split_time = observed
        .iter()
        .filter(|(id, _)| id == "A/xcp:obs_rpm")
        .map(|(_, point)| point.time_us)
        .max()
        .expect("切换前应已收到转速样本");

    let mut session = SessionClient::new(channel(a.port).await);
    // 总线级“非法事件零状态命令”由 daemon/tests/transaction.rs 的指令轨迹核对；
    // 这里核对可观察状态、布局令牌与订阅连续性。
    for attempt in [
        p::EventSwitch {
            list_index: 0,
            event: 1,
            name: "not-an-event".to_owned(),
            layout_token: token0.clone(),
        },
        p::EventSwitch {
            list_index: 0,
            event: 9,
            name: "sim-slow".to_owned(),
            layout_token: token0.clone(),
        },
        p::EventSwitch {
            list_index: 2,
            event: 1,
            name: "sim-slow".to_owned(),
            layout_token: token0.clone(),
        },
    ] {
        events
            .switch(Request::new(attempt))
            .await
            .expect_err("非法事件切换必须拒绝");
    }
    let unchanged = events
        .query(empty_request())
        .await
        .expect("失败后查询事件")
        .into_inner();
    assert_eq!(unchanged.list_events, [0, 0], "非法切换不得改动列表事件");
    assert_eq!(unchanged.layout_token, token0, "非法切换不得改变布局令牌");
    let report = session
        .get_session(empty_request())
        .await
        .expect("失败后读取会话")
        .into_inner();
    assert!(report.linked && report.capturing, "非法切换不得停止采集");

    let switched = events
        .switch(Request::new(p::EventSwitch {
            list_index: 0,
            event: 1,
            name: "sim-slow".to_owned(),
            layout_token: token0.clone(),
        }))
        .await
        .expect("合法事件切换应成功")
        .into_inner();
    assert!(switched.linked && switched.capturing);
    let after_switch = events
        .query(empty_request())
        .await
        .expect("切换后查询事件")
        .into_inner();
    assert_eq!(
        after_switch.list_events,
        [1, 0],
        "只允许目标列表切换事件，无关列表保持原事件"
    );
    assert_ne!(after_switch.layout_token, token0, "列表变化后令牌应更新");
    assert_eq!(
        events
            .switch(Request::new(p::EventSwitch {
                list_index: 0,
                event: 0,
                name: "sim-tick".to_owned(),
                layout_token: token0,
            }))
            .await
            .expect_err("旧布局令牌必须失效")
            .code(),
        tonic::Code::FailedPrecondition
    );

    let _ = measure_window(
        &mut primary,
        "A",
        Duration::from_millis(180),
        &mut workbench,
        Some(&mut recorder),
        &mut observed,
    )
    .await;
    let (flags_after, rpm_after) = measure_window(
        &mut primary,
        "A",
        Duration::from_millis(500),
        &mut workbench,
        Some(&mut recorder),
        &mut observed,
    )
    .await;
    assert!(flags_after >= 2, "慢事件仍应有采样：{flags_after}");
    assert!(rpm_after >= 10, "无关列表应保持快节拍：{rpm_after}");
    assert!(
        flags_before > flags_after * 2,
        "目标列表切到慢事件后出样应明显变慢：前 {flags_before}，后 {flags_after}"
    );
    assert!(
        rpm_after > flags_after * 2,
        "无关列表应继续按快事件出样：标志 {flags_after}，转速 {rpm_after}"
    );
    assert!(
        rpm_before <= rpm_after * 4 && rpm_after <= rpm_before * 4,
        "目标列表切换不得改变无关列表节拍：前 {rpm_before}，后 {rpm_after}"
    );

    drain_backlog(&mut unrelated);
    let mut unrelated_ids = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(300);
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, unrelated.recv()).await {
            Ok(Some(Event::Value(id, point))) => {
                assert_demo_measurement(&id, point.value);
                unrelated_ids.push(id);
            }
            Ok(Some(Event::DaqReceived)) => {}
            Ok(Some(Event::End)) => panic!("无关订阅不应结束"),
            Ok(Some(Event::Failed(reason))) => panic!("无关订阅失败：{reason}"),
            Ok(None) => panic!("无关订阅通道不应关闭"),
            Err(_) => break,
        }
    }
    assert!(
        unrelated_ids.iter().any(|id| id == "xcp:obs_flags"),
        "无关订阅应继续收到标志量"
    );
    assert!(
        unrelated_ids.iter().any(|id| id == "xcp:obs_rpm"),
        "无关订阅应继续收到转速"
    );
    drain_backlog(&mut secondary);
    assert_eq!(
        two_signal_ids(&mut secondary).await,
        vec!["xcp:obs_flags".to_owned(), "xcp:obs_rpm".to_owned()],
        "A 路切换事件不应影响 B 路订阅"
    );

    let layout_after = toml::Value::try_from(Layout::capture(&workbench)).expect("布局转 TOML");
    assert_eq!(layout_after, layout_before, "事件切换不得改变页面布局");
    assert_eq!(workbench.page_names().collect::<Vec<_>>(), ["事件", "对照"]);
    assert_eq!(workbench.selected(), record_ids.as_slice());
    let observed_flags = observed
        .iter()
        .filter(|(id, _)| id == "A/xcp:obs_flags")
        .count();
    let observed_rpm = observed
        .iter()
        .filter(|(id, _)| id == "A/xcp:obs_rpm")
        .count();
    assert_eq!(
        workbench
            .curve("A/xcp:obs_flags")
            .expect("A 标志历史")
            .len(),
        observed_flags
    );
    assert_eq!(
        workbench.curve("A/xcp:obs_rpm").expect("A 转速历史").len(),
        observed_rpm
    );

    drop(primary);
    drop(unrelated);
    drop(secondary);
    let done = recorder.finish().expect("录制正常收尾");
    assert_eq!(done.counts.dropped, 0, "录制队列不应丢点");
    assert_eq!(done.counts.paused, 0);
    assert_eq!(done.counts.received, done.counts.written);
    let tracks = open_playback(&done.dir).expect("重开事件切换期间录制");
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].id, "A/xcp:obs_flags");
    assert_eq!(tracks[1].id, "A/xcp:obs_rpm");
    for (track, id) in [
        (&tracks[0], "A/xcp:obs_flags"),
        (&tracks[1], "A/xcp:obs_rpm"),
    ] {
        let expected: Vec<(u64, f64)> = observed
            .iter()
            .filter(|(current, _)| current == id)
            .map(|(_, point)| (point.time_us, point.value))
            .collect();
        assert!(expected.len() >= 10, "{id} 录制点过少");
        assert_eq!(
            track.points, expected,
            "{id} 录制点应与事件切换前后的接收序列一致"
        );
        assert!(
            track.points.windows(2).all(|pair| pair[0].0 <= pair[1].0),
            "{id} 录制时间应保持单调"
        );
        assert!(
            track.points.iter().any(|(time, _)| *time <= split_time),
            "{id} 应保留切换前样本"
        );
        assert!(
            track.points.iter().any(|(time, _)| *time > split_time),
            "{id} 应继续录制切换后样本"
        );
    }

    a.stop().await;
    b.stop().await;
}

#[path = "dual_channel/assisted.rs"]
mod assisted;
#[path = "dual_channel/calibration_readonly.rs"]
mod calibration_readonly;
#[path = "dual_channel/raw.rs"]
mod raw;
#[path = "dual_channel/refs.rs"]
mod refs;
#[path = "dual_channel/staging.rs"]
mod staging;
