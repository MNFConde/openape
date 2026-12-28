//! 两路独立 daemon Demo 上，桌面订阅与标定编辑器对同名信号、标定量互不串线。
#![allow(clippy::expect_used)]

use openape_daemon::boot::{self, Args};
use openape_desktop_source::{
    editor::{Action, Editor},
    subscribe,
};
use openape_diag::Metrics;
use openape_proto::{
    self as p, calibration_view_client::CalibrationViewClient, write_client::WriteClient,
};
use openape_workbench::Event;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinHandle};
use tonic::{
    Request, Status,
    transport::{Channel, Endpoint},
};

struct DemoHarness {
    port: u16,
    dir: Option<PathBuf>,
    server: JoinHandle<()>,
}

impl DemoHarness {
    async fn start(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "openape-desktop-source-dual-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建演示状态目录");
        let args = demo_args(&dir);
        let prepared = boot::prepare(&args, Arc::new(Metrics::new()))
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
    use openape_desktop_source::recording::{live::Recorder, open_playback};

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
