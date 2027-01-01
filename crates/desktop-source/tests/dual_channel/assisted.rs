use super::*;
use openape_desktop_source::assist::Intent;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

async fn acknowledge(client: &mut TcpStream) {
    use tokio::io::AsyncReadExt as _;
    let mut bytes = [0; 31];
    client.read_exact(&mut bytes).await.expect("收到写前探测");
    assert!(bytes.starts_with(b"OPENAPE-CHECK ") && bytes.ends_with(b"\n"));
    client.write_all(&bytes).await.expect("回送写前确认");
}

async fn request(expected: f64) -> (Intent, TcpStream) {
    file_or_device_request(p::AssistedAction::CalibrationWrite {
        symbol: "cal_kp".into(),
        expected,
        value: 2.5,
    })
    .await
}

async fn file_or_device_request(action: p::AssistedAction) -> (Intent, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("监听");
    let mut client = TcpStream::connect(listener.local_addr().expect("地址"))
        .await
        .expect("连接");
    let mut bytes = serde_json::to_vec(&action).expect("序列化");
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
    let (intent, mut client) = request(1.5).await;
    let (_stop, rx) = oneshot::channel();
    let (result, ()) = tokio::join!(intent.approve(daemon.port, rx), acknowledge(&mut client));
    let result = result.expect("批准");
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
async fn tcp_half_close_and_extra_bytes_require_fresh_approval_without_write() {
    use tokio::io::AsyncReadExt;
    let daemon = DemoHarness::start("assisted-tcp-guard").await;

    let (intent, mut client) = request(1.5).await;
    client.shutdown().await.expect("客户端半关闭写侧");
    let (_stop, rx) = oneshot::channel();
    let result = intent.approve(daemon.port, rx).await;
    assert!(
        matches!(&result, Err(error) if error.starts_with("MCP_STOP")),
        "半关闭客户端必须被拒绝：{result:?}"
    );
    let mut wire = String::new();
    client
        .read_to_string(&mut wire)
        .await
        .expect("半关闭客户端仍应读取拒绝回执");
    assert_eq!(
        serde_json::from_str::<Result<String, String>>(wire.lines().last().expect("拒绝回执"))
            .expect("解析半关闭回执"),
        result
    );
    drop(client);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("监听");
    let mut client = TcpStream::connect(listener.local_addr().expect("地址"))
        .await
        .expect("连接");
    let mut bytes = serde_json::to_vec(&p::AssistedAction::CalibrationWrite {
        symbol: "cal_kp".into(),
        expected: 1.5,
        value: 2.5,
    })
    .expect("序列化");
    bytes.extend_from_slice(b"\nextra\n");
    client.write_all(&bytes).await.expect("请求及额外字节");
    match Intent::accept(listener).await {
        Err(error) => assert_eq!(error, "请求过长或不完整"),
        Ok(intent) => {
            // TCP 允许分包，后续数据也必须在批准时被拦截。
            let (_stop, rx) = oneshot::channel();
            let error = intent
                .approve(daemon.port, rx)
                .await
                .expect_err("拒绝额外数据");
            assert!(error.starts_with("MCP_STOP") || error.starts_with("MCP_DISCONNECTED"));
        }
    }
    drop(client);
    assert!(audits(daemon.port).await.is_empty());

    let (intent, mut client) = request(1.5).await;
    assert!(intent.summary().contains("cal_kp"));
    assert!(audits(daemon.port).await.is_empty());
    let mut human = acquired(&daemon).await;
    assert_eq!(
        call(&mut human, Action::Read("cal_kp".into()))
            .await
            .expect("核对原值"),
        "cal_kp = 1.5"
    );
    call(&mut human, Action::Release)
        .await
        .expect("释放人工写权");
    assert!(audits(daemon.port).await.is_empty());

    let (_stop, rx) = oneshot::channel();
    let (result, ()) = tokio::join!(intent.approve(daemon.port, rx), acknowledge(&mut client));
    let result = result.expect("新连接显式批准");
    assert!(result.contains("cal_kp"), "{result}");
    let mut wire = String::new();
    client
        .read_to_string(&mut wire)
        .await
        .expect("新连接应读取批准回执");
    assert_eq!(
        serde_json::from_str::<Result<String, String>>(&wire).expect("解析批准回执"),
        Ok(result)
    );
    let records = audits(daemon.port).await;
    assert_eq!(records.len(), 1);
    assert!(records[0].actor.contains("mcp"), "{:?}", records[0].actor);
    assert_eq!(records[0].symbol, "cal_kp");
    assert_eq!(compact_hex(&records[0].before_hex), "0000c03f");
    assert_eq!(compact_hex(&records[0].after_hex), "00002040");
    let mut human = acquired(&daemon).await;
    assert_eq!(
        call(&mut human, Action::Read("cal_kp".into()))
            .await
            .expect("人工回读"),
        "cal_kp = 2.5"
    );
    assert_eq!(audits(daemon.port).await.len(), 1);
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
        let (intent, mut client) = write_request("cal_kp", expected, 3.5).await;
        let (_stop, stop) = oneshot::channel();
        let approval = intent.with_commits(tx.clone()).approve(daemon.port, stop);
        let result = if expected == 1.5 {
            approval.await
        } else {
            tokio::join!(approval, acknowledge(&mut client)).0
        };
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

#[tokio::test]
async fn approved_files_use_local_targets_and_hide_paths() -> Result<(), Box<dyn std::error::Error>>
{
    use openape_desktop_source::{
        portable::ExportPurpose, project::prepare_export, recording::save_window,
    };
    use tokio::io::AsyncReadExt;
    let root = std::env::temp_dir().join(format!(
        "openape-private-files-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir(&root)?;
    let path = root.join("local.oape");
    let layout = Layout::capture(&Workbench::new(NonZeroUsize::MIN));
    let prepare = || {
        prepare_export(
            "schema_version = 2",
            &layout,
            &root,
            ExportPurpose::SignalProfile,
        )
    };
    for stopped in [true, false] {
        let (intent, mut client) =
            file_or_device_request(p::AssistedAction::ProjectPublish {}).await;
        let (tx, rx) = oneshot::channel();
        if stopped {
            drop(tx);
        }
        let result = intent.publish(prepare()?, path.clone(), rx).await;
        assert_eq!(result.is_ok(), !stopped);
        assert_eq!(path.exists(), !stopped);
        let mut wire = String::new();
        client.read_to_string(&mut wire).await?;
        assert_eq!(
            serde_json::from_str::<Result<String, String>>(&wire)?,
            result
        );
    }
    PortableProject::read(&path)?;
    let track = save_window(&root, "rpm", &[(0, 1.), (1000, 2.), (2000, 3.)])?;
    for valid in [false, true] {
        let (intent, mut client) = file_or_device_request(p::AssistedAction::ReplayReport {}).await;
        let (_tx, rx) = oneshot::channel();
        let source = if valid {
            track.path.clone()
        } else {
            root.join("private.mf4")
        };
        let result = intent.export_report(vec![source], root.clone(), rx).await;
        assert_eq!(result.is_ok(), valid);
        let mut wire = String::new();
        client.read_to_string(&mut wire).await?;
        assert!(!wire.contains("private"));
        assert_eq!(wire.contains("MCP_UNKNOWN"), !valid);
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn approved_analysis_is_read_only_and_hides_paths() -> Result<(), Box<dyn std::error::Error>>
{
    use openape_desktop_source::recording::save_window;
    use tokio::io::AsyncReadExt;
    let root = std::env::temp_dir().join(format!(
        "openape-analysis-request-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir(&root)?;
    let track = save_window(&root, "xcp:secret-channel", &[(0, 1.), (1000, 2.)])?;
    let before = std::fs::read_dir(&root)?.count();

    let (intent, mut client) = file_or_device_request(p::AssistedAction::ReplayAnalysis {}).await;
    let (_tx, rx) = oneshot::channel();
    let text = intent.share_analysis(vec![track.path], rx).await?;
    let value: serde_json::Value = serde_json::from_str(&text)?;
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["read_only"], true);
    assert_eq!(value["recordings"], 1);
    assert!(!text.contains("secret-channel"));
    assert!(!text.contains("openape-analysis-request"));
    let mut wire = String::new();
    client.read_to_string(&mut wire).await?;
    assert_eq!(
        serde_json::from_str::<Result<String, String>>(&wire)?,
        Ok(text)
    );
    assert_eq!(std::fs::read_dir(&root)?.count(), before);

    let (intent, mut client) = file_or_device_request(p::AssistedAction::ReplayAnalysis {}).await;
    let (_tx, rx) = oneshot::channel();
    let error = intent
        .share_analysis(vec![root.join("private-analysis.mf4")], rx)
        .await
        .expect_err("缺失录制必须拒绝");
    assert!(error.starts_with("MCP_READ_FAILED"), "{error}");
    assert!(!error.contains("private-analysis"));
    let mut wire = String::new();
    client.read_to_string(&mut wire).await?;
    assert!(wire.contains("MCP_READ_FAILED"));
    assert!(!wire.contains("private-analysis"));
    assert_eq!(std::fs::read_dir(&root)?.count(), before);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn group_approval_is_bound_to_page_and_members() {
    let mut data = Workbench::new(NonZeroUsize::MIN);
    data.restore_pages(
        vec![
            ("工况".into(), vec!["A/rpm".into(), "B/rpm".into()]),
            ("其他".into(), vec![]),
        ],
        0,
    )
    .expect("分页");
    for case in ["switch", "remove", "stop", "approve"] {
        let snapshot = Layout::capture(&data);
        let (intent, _client) = file_or_device_request(p::AssistedAction::WorkbenchGroup {
            page: "工况".into(),
            operation: "create".into(),
            group: "转速".into(),
            members: vec![],
        })
        .await;
        let (tx, rx) = oneshot::channel();
        match case {
            "switch" => assert!(data.show_page(1)),
            "remove" => data.remove("B/rpm"),
            "stop" => drop(tx),
            _ => {}
        }
        let before = Layout::capture(&data);
        let result = intent.apply_group(&mut data, &snapshot, rx).await;
        if case == "approve" {
            result.expect("批准");
            assert_eq!(data.page_group_collapsed("转速"), Some(false));
        } else {
            assert!(result.is_err());
            assert_eq!(before, Layout::capture(&data));
            snapshot.restore(&mut data).expect("恢复");
        }
    }
}

#[tokio::test]
async fn calibration_selection_requires_current_layout() {
    use openape_desktop_source::project::Layout;
    let mut data = Workbench::new(NonZeroUsize::MIN);
    data.set_page_calibrations("A", vec!["cal_kp".into()])
        .expect("主页");
    let old = Layout::capture(&data);
    assert!(data.add_page("巡航"));
    data.set_page_calibrations("A", vec!["cal_kp".into(), "cal_mode".into()])
        .expect("第二页");
    data.set_page_calibrations("B", vec!["cal_kp".into()])
        .expect("另一路");
    let current = Layout::capture(&data);
    for (channel, snapshot, stop, allowed) in [
        ("A", &old, false, false),
        ("A", &current, true, false),
        ("A", &current, false, true),
        ("B", &current, false, true),
        ("C", &current, false, false),
    ] {
        let (intent, _client) = file_or_device_request(p::AssistedAction::CalibrationSelection {
            channel: channel.into(),
        })
        .await;
        let (tx, rx) = oneshot::channel();
        if stop {
            tx.send(()).expect("接管");
        }
        let mut loaded = Vec::new();
        let result = intent
            .apply_selection(&data, snapshot, rx, |actual, symbols| {
                assert_eq!(actual, channel);
                loaded.extend_from_slice(symbols);
                Ok(())
            })
            .await;
        assert_eq!(result.is_ok(), allowed, "{result:?}");
        if !allowed {
            assert!(loaded.is_empty());
        } else if channel == "A" {
            assert_eq!(loaded, ["cal_kp", "cal_mode"]);
        } else {
            assert_eq!(loaded, ["cal_kp"]);
        }
        assert_eq!(Layout::capture(&data), current);
    }
}

#[tokio::test]
async fn tcp_half_close_wrong_reply_and_takeover_at_final_check_never_write() {
    use tokio::io::AsyncReadExt as _;
    let daemon = DemoHarness::start("assisted-final-guard").await;
    for mode in 0..3 {
        let (intent, mut client) = request(1.5).await;
        let (stop, rx) = oneshot::channel();
        let approve = intent.approve(daemon.port, rx);
        let interrupt = async {
            let mut probe = [0; 31];
            client.read_exact(&mut probe).await.expect("到达写前确认");
            assert!(probe.starts_with(b"OPENAPE-CHECK "));
            match mode {
                0 => client.shutdown().await.expect("探测后半关闭"),
                1 => {
                    probe[14] = b'!';
                    client.write_all(&probe).await.expect("错误应答");
                }
                _ => stop.send(()).expect("确认期间接管"),
            }
        };
        let (outcome, ()) = tokio::join!(approve, interrupt);
        assert!(outcome.expect_err("未确认不能写入").starts_with("MCP_STOP"));
        assert!(audits(daemon.port).await.is_empty());
    }
    daemon.stop().await;
}

#[tokio::test]
async fn interrupted_mcp_final_check_closes_old_interaction_and_requires_fresh_approval() {
    use tokio::io::AsyncReadExt as _;
    let daemon = DemoHarness::start("assisted-interrupted").await;
    let (intent, mut client) = request(1.5).await;
    let (stop, rx) = oneshot::channel();
    let approve = intent.approve(daemon.port, rx);
    let interrupt = async {
        let mut probe = [0; 31];
        client.read_exact(&mut probe).await.expect("到达写前确认");
        assert!(probe.starts_with(b"OPENAPE-CHECK "));
        stop.send(()).expect("确认期间接管");
    };
    let (outcome, ()) = tokio::join!(approve, interrupt);
    let error = outcome.expect_err("接管后旧请求不得继续写入");
    assert!(error.starts_with("MCP_STOP"), "{error}");
    let mut wire = String::new();
    client
        .read_to_string(&mut wire)
        .await
        .expect("旧交互应收到停止回执并关闭");
    assert_eq!(wire.lines().count(), 1, "{wire}");
    assert_eq!(
        serde_json::from_str::<Result<String, String>>(wire.trim()).expect("解析停止回执"),
        Err(error)
    );
    assert!(audits(daemon.port).await.is_empty());

    let mut human = acquired(&daemon).await;
    assert_eq!(
        call(&mut human, Action::Read("cal_kp".into()))
            .await
            .expect("核对旧请求未写入"),
        "cal_kp = 1.5"
    );
    call(&mut human, Action::Release)
        .await
        .expect("释放人工写权");

    let (intent, mut client) = request(1.5).await;
    let (_stop, rx) = oneshot::channel();
    let (result, ()) = tokio::join!(intent.approve(daemon.port, rx), acknowledge(&mut client));
    let result = result.expect("新交互必须单独批准");
    assert!(result.contains("cal_kp"), "{result}");
    let mut wire = String::new();
    client
        .read_to_string(&mut wire)
        .await
        .expect("新交互应收到批准回执");
    assert_eq!(
        serde_json::from_str::<Result<String, String>>(&wire).expect("解析批准回执"),
        Ok(result)
    );
    let records = audits(daemon.port).await;
    assert_eq!(records.len(), 1);
    assert!(records[0].actor.contains("mcp"), "{:?}", records[0].actor);
    let mut human = acquired(&daemon).await;
    assert_eq!(
        call(&mut human, Action::Read("cal_kp".into()))
            .await
            .expect("核对新请求写入"),
        "cal_kp = 2.5"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn marker_preview_requires_a_live_approval() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt as _;

    const NUMBER: u64 = 7;
    const TIME_US: u64 = 123_456;
    let action = || p::AssistedAction::MarkerPreview {
        number: NUMBER,
        time_us: TIME_US,
    };

    let encoded = serde_json::to_value(action()).expect("序列化标记预览请求");
    assert_eq!(encoded["name"], "marker_preview");
    assert_eq!(encoded["arguments"]["number"].as_u64(), Some(NUMBER));
    assert_eq!(encoded["arguments"]["time_us"].as_u64(), Some(TIME_US));

    {
        let (intent, mut client) = file_or_device_request(action()).await;
        let error = intent
            .marker_unavailable()
            .await
            .expect_err("失效标记必须停止");
        assert!(error.starts_with("MCP_STOP:"));
        let mut wire = String::new();
        client
            .read_to_string(&mut wire)
            .await
            .expect("读取目标失效回执");
        assert_eq!(
            serde_json::from_str::<Result<String, String>>(wire.trim()).expect("解析目标失效回执"),
            Err(error)
        );
    }
    {
        let (intent, mut client) = file_or_device_request(action()).await;
        assert_eq!(intent.capability(), "workbench.marker_preview");
        assert_eq!(intent.marker_preview(), Some((NUMBER, TIME_US)));
        let (tx, rx) = oneshot::channel::<()>();
        drop(tx);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_apply = Arc::clone(&calls);
        let result = intent
            .apply_marker(rx, move |_, _| async move {
                calls_for_apply.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await;
        let error = result.expect_err("取消后不得执行标记预览");
        assert!(error.starts_with("MCP_STOP"), "{error}");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let mut wire = String::new();
        client
            .read_to_string(&mut wire)
            .await
            .expect("读取取消回执");
        assert_eq!(
            serde_json::from_str::<Result<String, String>>(wire.trim()).expect("解析取消回执"),
            Err(error)
        );
    }

    {
        let (intent, mut client) = file_or_device_request(action()).await;
        assert_eq!(intent.capability(), "workbench.marker_preview");
        assert_eq!(intent.marker_preview(), Some((NUMBER, TIME_US)));
        let (_tx, rx) = oneshot::channel::<()>();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_apply = Arc::clone(&calls);
        let run = intent.apply_marker(rx, move |number, time_us| async move {
            assert_eq!((number, time_us), (NUMBER, TIME_US));
            calls_for_apply.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let (result, ()) = tokio::join!(run, acknowledge(&mut client));
        let message = result.expect("批准后应执行标记预览");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let mut wire = String::new();
        client
            .read_to_string(&mut wire)
            .await
            .expect("读取批准回执");
        assert_eq!(
            serde_json::from_str::<Result<String, String>>(wire.trim()).expect("解析批准回执"),
            Ok(message)
        );
    }

    {
        let (intent, mut client) = file_or_device_request(action()).await;
        assert_eq!(intent.capability(), "workbench.marker_preview");
        assert_eq!(intent.marker_preview(), Some((NUMBER, TIME_US)));
        client.shutdown().await.expect("客户端断开连接");
        let (_tx, rx) = oneshot::channel::<()>();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_apply = Arc::clone(&calls);
        let result = intent
            .apply_marker(rx, move |_, _| async move {
                calls_for_apply.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await;
        let error = result.expect_err("断连后不得执行标记预览");
        assert!(
            error.starts_with("MCP_STOP") || error.starts_with("MCP_DISCONNECTED"),
            "{error}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn assisted_range_failure_keeps_typed_fields_and_zero_writes() {
    use tokio::io::AsyncReadExt as _;
    let daemon = DemoHarness::start("assisted-range").await;
    let (intent, mut client) = write_request("cal_kp", 1.5, 2.0e10).await;
    let (_stop, rx) = oneshot::channel();
    let local = intent.approve(daemon.port, rx).await.expect_err("越界拒绝");
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).await.unwrap();
    assert!(audits(daemon.port).await.is_empty());
    daemon.stop().await;
    let wire: Result<String, Box<openape_diag::Diagnostic>> =
        serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("{error}: {local}"));
    let diagnostic = wire.unwrap_err();
    assert_eq!(diagnostic.code().get(), 4015);
    assert_eq!(diagnostic.target().unwrap().id(), "cal_kp");
    assert_eq!(diagnostic.target().unwrap().field(), Some("values[0]"));
    assert!(diagnostic.expected().is_some());
    assert_eq!(
        diagnostic.actual(),
        Some(&openape_diag::DiagnosticValue::Number(2.0e10))
    );
    assert_eq!(
        diagnostic.execution(),
        openape_diag::ExecutionState::Rejected
    );
    assert!(!diagnostic.auto_retry_allowed());
    assert!(local.contains("超出量程"));
}

#[tokio::test]
async fn live_history_requires_explicit_duration_and_stops_on_revocation() {
    use openape_desktop_source::assist::HistorySnapshot;
    use openape_workbench::takeover::Safety;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let action = |n| p::AssistedAction::OperationHistory { follow_seconds: n };
    for n in [0, 61, 255] {
        assert!(p::validate_view_action(&action(Some(n))).is_err());
    }
    let (single, _peer) = file_or_device_request(action(None)).await;
    assert!(single.history_duration().is_none());
    let (intent, socket) = file_or_device_request(action(Some(5))).await;
    let mut reader = BufReader::new(socket);
    let mut safety = Safety::new();
    safety.connect(1);
    let (stop, rx) = oneshot::channel();
    let (tx, updates) = tokio::sync::mpsc::channel(1);
    let server =
        tokio::spawn(intent.follow_history(HistorySnapshot::capture(&safety), updates, rx));
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(line, "OPENAPE-FEED-1\n");
    let request = p::assist_feed::SubscribeRequest::new(None);
    let bytes = p::assist_feed::encode_json_line(&request, 65536).unwrap();
    reader.get_mut().write_all(&bytes).await.unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["type"],
        "snapshot"
    );
    safety.disconnect(2);
    tx.send(HistorySnapshot::capture(&safety)).await.unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap()["type"],
        "event"
    );
    stop.send(()).unwrap();
    assert!(server.await.unwrap().unwrap_err().starts_with("MCP_STOP"));
    assert!(tx.is_closed());
    assert_eq!(reader.read_line(&mut line).await.unwrap(), 0);
}

#[tokio::test]
async fn binding_preview_is_bound_and_redacted() -> Result<(), Box<dyn std::error::Error>> {
    use openape_desktop_source::{
        portable::ExportPurpose,
        project::{DeviceRemap, LocalCatalog, prepare_export, preview_project_bindings},
    };
    use tokio::io::AsyncReadExt;

    let root = std::env::temp_dir().join(format!(
        "openape-binding-preview-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir(&root)?;
    let package = root.join("private-binding-preview.openape");
    let layout = Layout::capture(&Workbench::new(NonZeroUsize::MIN));
    prepare_export(
        "schema_version = 2",
        &layout,
        &root,
        ExportPurpose::SignalProfile,
    )?
    .export(&package)?;
    let local = LocalCatalog::default();
    let remap = DeviceRemap::default();
    let approved = preview_project_bindings(&package, &local, &remap).expect("生成同源预览");

    let (intent, mut client) = file_or_device_request(p::AssistedAction::ProjectBindingPreview {
        channels: String::new(),
        objects: String::new(),
    })
    .await;
    let (_stop, rx) = oneshot::channel();
    let (result, ()) = tokio::join!(
        intent.share_binding_preview(
            package.clone(),
            local.clone(),
            remap.clone(),
            approved.clone(),
            rx,
        ),
        acknowledge(&mut client),
    );
    let text = result.expect("确认后共享");
    assert_eq!(text, approved.to_json().expect("稳定 JSON"));
    let mut wire = String::new();
    client.read_to_string(&mut wire).await?;
    assert_eq!(
        serde_json::from_str::<Result<String, String>>(&wire)?,
        Ok(text.clone())
    );
    let forbidden = root.to_str().expect("临时路径");
    assert!(!text.contains(forbidden));
    assert!(!wire.contains(forbidden));

    let (intent, mut client) = file_or_device_request(p::AssistedAction::ProjectBindingPreview {
        channels: "A=B".into(),
        objects: String::new(),
    })
    .await;
    let (_stop, rx) = oneshot::channel();
    let error = intent
        .share_binding_preview(
            package.clone(),
            local.clone(),
            remap.clone(),
            approved.clone(),
            rx,
        )
        .await
        .expect_err("请求映射与人工快照不一致");
    assert!(error.starts_with("MCP_ARGUMENT"), "{error}");
    let mut wire = String::new();
    client.read_to_string(&mut wire).await?;
    assert!(!wire.contains(forbidden));
    assert_eq!(
        serde_json::from_str::<Result<String, String>>(&wire)?,
        Err(error)
    );

    let mut stale = approved.clone();
    stale.package_digest = "0".repeat(64);
    let (intent, mut client) = file_or_device_request(p::AssistedAction::ProjectBindingPreview {
        channels: String::new(),
        objects: String::new(),
    })
    .await;
    let (_stop, rx) = oneshot::channel();
    let (result, ()) = tokio::join!(
        intent.share_binding_preview(package.clone(), local.clone(), remap.clone(), stale, rx,),
        acknowledge(&mut client),
    );
    let error = result.expect_err("包内容变化后旧预览失效");
    assert!(error.starts_with("MCP_READ_FAILED"), "{error}");
    let mut wire = String::new();
    client.read_to_string(&mut wire).await?;
    assert!(!wire.contains(forbidden));
    assert_eq!(
        serde_json::from_str::<Result<String, String>>(&wire)?,
        Err(error)
    );

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut bad = TcpStream::connect(listener.local_addr()?).await?;
    let mut bytes = serde_json::to_vec(&p::AssistedAction::ProjectBindingPreview {
        channels: "A=B\nA=C".into(),
        objects: String::new(),
    })?;
    bytes.push(b'\n');
    bad.write_all(&bytes).await?;
    let error = Intent::accept(listener)
        .await
        .err()
        .expect("重复源不得生成待确认意图");
    assert!(error.starts_with("MCP_ARGUMENT"), "{error}");
    drop(bad);

    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn approved_batch_checks_every_baseline_and_emits_one_event() {
    let daemon = DemoHarness::start("approved-batch").await;
    let batch = |last| p::AssistedAction::CalibrationBatchWrite {
        changes: vec![
            p::BatchChange {
                symbol: "cal_kp".into(),
                shape: vec![],
                expected: vec![1.5],
                values: vec![2.5],
            },
            p::BatchChange {
                symbol: "cal_axis_x".into(),
                shape: vec![3],
                expected: vec![0., 0.5, last],
                values: vec![0.25, 0.75, 1.25],
            },
        ],
    };
    let (bad, _client) = file_or_device_request(batch(2.)).await;
    let (_stop, rx) = oneshot::channel();
    let conflict = bad.approve(daemon.port, rx).await.expect_err("末项冲突");
    assert!(
        conflict.contains("MCP_CONFLICT") && conflict.contains("cal_axis_x"),
        "{conflict}"
    );
    assert!(audits(daemon.port).await.is_empty());
    let (pending, mut client) = file_or_device_request(batch(1.)).await;
    let (stop, rx) = oneshot::channel();
    let (aborted, ()) = tokio::join!(pending.approve(daemon.port, rx), async {
        use tokio::io::AsyncReadExt as _;
        let mut probe = [0; 31];
        client.read_exact(&mut probe).await.expect("到达写前确认");
        assert!(probe.starts_with(b"OPENAPE-CHECK "));
        stop.send(()).expect("撤销整批");
    });
    assert!(aborted.expect_err("撤销").starts_with("MCP_STOP"));
    assert!(audits(daemon.port).await.is_empty());
    let (pending, mut client) = file_or_device_request(batch(1.)).await;
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    let (_stop, rx) = oneshot::channel();
    let pending = pending.with_timed_commits(events);
    assert_eq!(pending.batch_changes().len(), 2);
    let (result, ()) = tokio::join!(pending.approve(daemon.port, rx), acknowledge(&mut client));
    let receipt = result.expect("整批批准");
    let (time, detail) = received.try_recv().expect("一条标记");
    assert!(receipt.contains(&format!("回读时间: {} µs", time.expect("末项回读时间"))));
    assert!(detail.contains("cal_kp") && detail.contains("cal_axis_x"));
    assert!(received.try_recv().is_err());
    let entries = audits(daemon.port).await;
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|item| item.actor.contains("mcp")));
    let mut human = acquired(&daemon).await;
    assert_eq!(
        call(&mut human, Action::Read("cal_kp cal_axis_x".into()))
            .await
            .expect("人工复读"),
        "cal_kp = 2.5\ncal_axis_x = 0.25 0.75 1.25"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn stream_snapshots_require_approval_and_release_subscriptions() {
    use p::AssistedAction::*;
    use tokio::io::AsyncReadExt;
    let demo = DemoHarness::start("stream-snapshots").await;
    let replay = DemoHarness::configured("mixed-snapshots", |args| {
        args.demo = false;
        let path = args.state_dir.as_ref().expect("状态目录").join("mixed.asc");
        let mut log = String::from("Begin Triggerblock\n0.000000 1 Tx 111 1 00\n");
        for i in 1..=80 {
            log.push_str(&format!(
                "{:.6} 1 Rx 100 8 10 27 50 00 00 00 00 00\n",
                f64::from(i) / 40.
            ));
        }
        log.push_str("End TriggerBlock\n");
        std::fs::write(&path, log).expect("回放");
        args.replay = Some(path);
        args.dbc = Some(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../fixtures/dbc/typical.dbc"
            )
            .into(),
        );
    })
    .await;
    for (action, id) in [
        (ObservationStreamMixed {}, "observation.stream_mixed"),
        (TelemetryStreamValues {}, "telemetry.stream_values"),
        (RecordingSampleStream {}, "recording.sample_stream"),
        (
            AdapterVersionedSubscription {},
            "adapter.versioned_subscription",
        ),
    ] {
        let daemon = if matches!(
            action,
            ObservationStreamMixed {} | AdapterVersionedSubscription {}
        ) {
            &replay
        } else {
            &demo
        };
        let (intent, _client) = file_or_device_request(action.clone()).await;
        assert!(intent.reject().await.is_err());
        let (intent, mut client) = file_or_device_request(action).await;
        assert!(intent.summary().contains("8 帧"));
        let (_stop, rx) = oneshot::channel();
        let (result, ()) = tokio::join!(intent.approve(daemon.port, rx), acknowledge(&mut client));
        result.expect(id);
        let mut wire = String::new();
        client.read_to_string(&mut wire).await.expect("回执");
        let json = serde_json::from_str::<Result<String, String>>(wire.trim())
            .expect("解码")
            .expect("短订阅");
        let data: serde_json::Value = serde_json::from_str(&json).expect("信封");
        assert_eq!(data["capability"], id);
        assert!((1..=8).contains(&data["data"]["frames"].as_array().expect("帧").len()));
        assert!(!json.contains("payload") && !json.contains("instance_id"));
    }
    assert!(audits(demo.port).await.is_empty());
    replay.stop().await;
    demo.stop().await;
}

#[tokio::test]
async fn recording_commands_decline_stale_or_cancelled_approval() {
    use p::AssistedAction::*;
    for (action, expected) in [
        (
            RecordingLiveContinuous {
                operation: "pause".into(),
            },
            "pause",
        ),
        (RecordingSaveWindow {}, "single"),
        (RecordingMultiTrack {}, "multi"),
        (RecordingPlaybackOpen {}, "open"),
    ] {
        let (intent, mut client) = file_or_device_request(action.clone()).await;
        let (_tx, rx) = oneshot::channel();
        let (approved, ()) = tokio::join!(intent.prepare_view(rx), acknowledge(&mut client));
        let (intent, rx) = approved.expect("批准");
        assert_eq!(intent.recording_operation(), Some(expected));
        let failure = intent
            .dispatch_desktop(rx, |_| Err("MCP_STOP: 选量已变".into()))
            .await
            .expect_err("不可执行");
        assert!(failure.starts_with("MCP_STOP"));
        let (intent, _client) = file_or_device_request(action).await;
        let (tx, rx) = oneshot::channel();
        tx.send(()).expect("撤销");
        let mut dispatched = false;
        let result = intent
            .dispatch_desktop(rx, |_| {
                dispatched = true;
                Ok(())
            })
            .await;
        assert!(result.is_err() && !dispatched);
    }
    assert!(
        p::validate_view_action(&RecordingLiveContinuous {
            operation: "toggle".into()
        })
        .is_err()
    );
}

#[tokio::test]
async fn probe_approval_is_scoped_and_export_reparses() {
    use p::AssistedAction::*;
    use tokio::io::AsyncReadExt;
    let demo = DemoHarness::start("approved-probe").await;
    for action in [
        SessionChannelProbe {
            channel: "demo".into(),
        },
        AdapterConfigProbe {
            channel: "demo".into(),
        },
        AdapterConfigExport {},
    ] {
        let (intent, mut client) = file_or_device_request(action).await;
        let id = intent.capability();
        let (_stop, rx) = oneshot::channel();
        let (result, ()) = tokio::join!(intent.approve(demo.port, rx), acknowledge(&mut client));
        result.expect(id);
        let mut wire = String::new();
        client.read_to_string(&mut wire).await.expect("回执");
        let json = serde_json::from_str::<Result<String, String>>(wire.trim())
            .expect("回执")
            .expect("成功");
        let reply: serde_json::Value = serde_json::from_str(&json).expect("信封");
        assert_eq!(reply["capability"], id);
        if id == "adapter.config_export" {
            openape_assembly::config::BootConfig::from_toml(
                reply["data"]["toml"].as_str().expect("配置"),
            )
            .expect("可重读");
        }
    }
    assert!(audits(demo.port).await.is_empty());
    demo.stop().await;
}

#[tokio::test]
async fn settings_require_a_live_bound_single_approval() {
    use p::AssistedAction::*;
    for action in [
        SessionConnect {},
        SessionDisconnect {},
        ProjectLoad {},
        ConfigurationReplace {},
        CaptureSet {
            event: 0,
            divider: 1,
            ids: vec!["xcp:obs_rpm".into()],
        },
        DaqEventsSwitch {
            list: 0,
            expected: 0,
            event: 1,
        },
    ] {
        let (intent, mut client) = file_or_device_request(action).await;
        assert!(intent.settings_request().is_some());
        let (tx, rx) = oneshot::channel();
        let (approved, ()) = tokio::join!(intent.prepare_view(rx), acknowledge(&mut client));
        let (intent, rx) = approved.expect("确认");
        tx.send(()).expect("接管");
        let mut sent = false;
        assert!(
            intent
                .dispatch_desktop(rx, |_| {
                    sent = true;
                    Ok(())
                })
                .await
                .is_err()
        );
        assert!(!sent);
    }
    for ids in [vec![], vec!["a".into(), "a".into()], vec!["a\nb".into()]] {
        assert!(
            p::validate_view_action(&CaptureSet {
                event: 0,
                divider: 1,
                ids
            })
            .is_err()
        );
    }
}

#[tokio::test]
async fn device_commands_stop_before_acquiring_a_lease_on_cancellation() {
    for action in [
        p::AssistedAction::CalibrationPageSet {
            expected: 0,
            target: 1,
        },
        p::AssistedAction::SessionEcuUnlock {},
    ] {
        let (intent, _peer) = file_or_device_request(action).await;
        let (stop, rx) = oneshot::channel();
        stop.send(()).expect("撤回");
        assert!(
            intent
                .approve(1, rx)
                .await
                .expect_err("未联系服务")
                .starts_with("MCP_STOP")
        );
    }
}

#[tokio::test]
async fn page_switch_checks_baseline_and_approval_before_changing_demo() {
    let daemon = DemoHarness::start("page-mcp").await;
    let mut writer =
        p::write_client::WriteClient::connect(format!("http://127.0.0.1:{}", daemon.port))
            .await
            .expect("连接");
    let before = writer
        .get_cal_page(p::Empty {})
        .await
        .expect("当前页")
        .into_inner()
        .page as u8;
    let target = 1 - before;
    let (intent, _client) = file_or_device_request(p::AssistedAction::CalibrationPageSet {
        expected: target,
        target: before,
    })
    .await;
    let (_stop, rx) = oneshot::channel();
    assert!(
        intent
            .approve(daemon.port, rx)
            .await
            .expect_err("错误原页")
            .starts_with("MCP_CONFLICT")
    );
    for (expected, target) in [(before, target), (target, before)] {
        let (intent, mut client) =
            file_or_device_request(p::AssistedAction::CalibrationPageSet { expected, target })
                .await;
        let (_stop, rx) = oneshot::channel();
        let (result, ()) = tokio::join!(intent.approve(daemon.port, rx), acknowledge(&mut client));
        result.expect("切换并回读");
        assert_eq!(
            writer
                .get_cal_page(p::Empty {})
                .await
                .expect("复核")
                .into_inner()
                .page,
            u32::from(target)
        );
    }
    daemon.stop().await;
}

#[tokio::test]
async fn manual_staging_and_approved_batch_reject_same_range_without_writing() {
    use tokio::io::AsyncReadExt as _;
    let daemon = DemoHarness::start("batch-diagnostic-range").await;
    let mut editor = Editor::new(daemon.port);
    editor
        .run_detailed(Action::Acquire)
        .await
        .expect("取得人工写权");
    editor
        .run_detailed(Action::Read("cal_kp".into()))
        .await
        .expect("读基线");
    let error = editor
        .stage_detailed("cal_kp=20000000000")
        .expect_err("越界");
    let manual: openape_diag::Diagnostic =
        serde_json::from_str(&error.diagnostic_json().expect("手动复制诊断")).expect("编辑器 JSON");
    assert!(error.report().contains(&manual.to_string()));
    editor
        .run_detailed(Action::Release)
        .await
        .expect("释放人工写权");
    let (intent, mut client) = file_or_device_request(p::AssistedAction::CalibrationBatchWrite {
        changes: vec![p::BatchChange {
            symbol: "cal_kp".into(),
            shape: vec![],
            expected: vec![1.5],
            values: vec![2.0e10],
        }],
    })
    .await;
    let (_stop, rx) = oneshot::channel();
    let local = intent.approve(daemon.port, rx).await.expect_err("预检拒绝");
    assert!(local.contains("超出量程"), "{local}");
    let mut wire = Vec::new();
    client.read_to_end(&mut wire).await.expect("MCP 诊断");
    let result: Result<String, Box<openape_diag::Diagnostic>> =
        serde_json::from_slice(&wire).expect("结构化错误");
    let public = result.expect_err("拒绝");
    assert_eq!(*public, manual.for_assisted_batch(&["cal_kp"]));
    assert_eq!(public.code().get(), 4015);
    assert_eq!(public.actual(), manual.actual());
    assert_eq!(public.expected(), manual.expected());
    assert_eq!(public.target(), manual.target());
    assert!(!public.auto_retry_allowed());
    assert!(audits(daemon.port).await.is_empty());
    daemon.stop().await;
}
