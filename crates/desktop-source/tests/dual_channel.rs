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
