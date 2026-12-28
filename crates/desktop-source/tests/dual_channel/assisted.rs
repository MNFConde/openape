use super::*;
use openape_desktop_source::assist::Intent;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

async fn request(expected: f64) -> (Intent, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("监听");
    let mut client = TcpStream::connect(listener.local_addr().expect("地址"))
        .await
        .expect("连接");
    let mut bytes = serde_json::to_vec(&p::AssistedAction::CalibrationWrite {
        symbol: "cal_kp".into(),
        expected,
        value: 2.5,
    })
    .expect("序列化");
    bytes.push(b'\n');
    client.write_all(&bytes).await.expect("请求");
    (Intent::accept(listener).await.expect("待确认"), client)
}

async fn write_request(symbol: &str, expected: f64, value: f64) -> (Intent, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("监听");
    let mut client = TcpStream::connect(listener.local_addr().expect("地址"))
        .await
        .expect("连接");
    let mut bytes = serde_json::to_vec(&p::AssistedAction::CalibrationWrite {
        symbol: symbol.into(),
        expected,
        value,
    })
    .expect("序列化");
    bytes.push(b'\n');
    client.write_all(&bytes).await.expect("请求");
    (Intent::accept(listener).await.expect("待确认"), client)
}

#[tokio::test]
async fn approval_and_baseline_are_required_before_demo_write() {
    let daemon = DemoHarness::start("assisted").await;
    let (intent, _client) = request(1.5).await;
    assert!(intent.summary().contains("cal_kp"));
    assert!(intent.reject().await.is_err());
    let (intent, _client) = request(1.5).await;
    let (stop, rx) = oneshot::channel();
    stop.send(()).expect("接管");
    assert!(intent.approve(daemon.port, rx).await.is_err());
    let (intent, _client) = request(0.5).await;
    let (_stop, rx) = oneshot::channel();
    assert!(
        intent
            .approve(daemon.port, rx)
            .await
            .expect_err("原值不符")
            .contains("MCP_CONFLICT")
    );
    assert!(audits(daemon.port).await.is_empty());
    let (intent, _client) = request(1.5).await;
    let (_stop, rx) = oneshot::channel();
    let result = intent.approve(daemon.port, rx).await.expect("批准");
    assert!(result.contains("cal_kp"));
    let records = audits(daemon.port).await;
    assert_eq!(records.len(), 1);
    assert!(records[0].actor.contains("mcp"), "{:?}", records[0].actor);
    assert_eq!(compact_hex(&records[0].after_hex), "00002040");
    let mut human = acquired(&daemon).await;
    assert_eq!(
        call(&mut human, Action::Read("cal_kp".into()))
            .await
            .expect("人工核对"),
        "cal_kp = 2.5"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn session_status_requires_approval_and_lists_holder_and_catalog() {
    let daemon = DemoHarness::start("assisted-status").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("监听");
    let mut client = TcpStream::connect(listener.local_addr().expect("地址"))
        .await
        .expect("连接");
    let mut bytes = serde_json::to_vec(&p::AssistedAction::SessionStatus {}).expect("序列化");
    bytes.push(b'\n');
    client.write_all(&bytes).await.expect("请求");
    let intent = Intent::accept(listener).await.expect("待确认");
    assert!(intent.summary().contains("查询"));
    let (stop, rx) = oneshot::channel();
    stop.send(()).expect("接管");
    assert!(intent.approve(daemon.port, rx).await.is_err());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("监听");
    let mut client = TcpStream::connect(listener.local_addr().expect("地址"))
        .await
        .expect("连接");
    client.write_all(&bytes).await.expect("请求");
    let intent = Intent::accept(listener).await.expect("待确认");
    let (_stop, rx) = oneshot::channel();
    let result = intent.approve(daemon.port, rx).await.expect("批准查询");
    assert!(result.contains("写权:"), "{result}");
    assert!(result.contains("cal_kp"), "{result}");
    assert!(audits(daemon.port).await.is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn calibration_write_rejects_non_scalar_targets_without_device_write() {
    let daemon = DemoHarness::start("assisted-scalar").await;
    for symbol in ["cal_axis_x", "cal_map"] {
        let (intent, _client) = write_request(symbol, 1.0, 2.0).await;
        let (_stop, rx) = oneshot::channel();
        let error = intent
            .approve(daemon.port, rx)
            .await
            .expect_err("非标量必须拒绝");
        assert!(error.starts_with("MCP_NON_SCALAR"), "{symbol}: {error}");
    }
    assert!(audits(daemon.port).await.is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn marks_one_event_per_confirmed_batch_and_none_on_conflict() {
    let daemon = DemoHarness::start("mark-batch").await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut editor = acquired(&daemon).await.with_commits(tx.clone());
    call(&mut editor, Action::Read("cal_kp cal_mode".into()))
        .await
        .expect("整批读");
    let input = "cal_kp = 2.5\ncal_mode = 2";
    call(&mut editor, Action::Commit(input.into()))
        .await
        .expect("批写");
    let detail = rx.try_recv().expect("一条批写事件");
    assert!(
        detail.contains("cal_kp[0]") && detail.contains("cal_mode[0]"),
        "{detail}"
    );
    assert!(rx.try_recv().is_err());
    call(&mut editor, Action::Release).await.expect("释放");
    for expected in [1.5, 2.5] {
        let (intent, _client) = write_request("cal_kp", expected, 3.5).await;
        let (_stop, stop) = oneshot::channel();
        let result = intent
            .with_commits(tx.clone())
            .approve(daemon.port, stop)
            .await;
        if expected == 1.5 {
            assert!(result.is_err());
        } else {
            result.expect("单个修改");
            assert!(rx.try_recv().expect("单个事件").contains("2.5 → 3.5"));
        }
        assert!(rx.try_recv().is_err());
    }
    daemon.stop().await;
}
