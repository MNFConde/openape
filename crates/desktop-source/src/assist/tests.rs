use super::*;
#[test]
fn history_is_ordered_bounded_and_excludes_operator_text() {
    let mut safety = openape_workbench::takeover::Safety::new();
    for at in 0..20 {
        safety.connect(at * 2);
        safety.disconnect(at * 2 + 1);
    }
    let snapshot = HistorySnapshot::capture(&safety);
    let last = safety.audit().last().expect("审计").seq;
    safety.connect(99);
    let json: serde_json::Value = serde_json::from_str(&snapshot.0).expect("摘要");
    let events = json["events"].as_array().expect("事件");
    assert_eq!(events.len(), 32);
    assert_eq!(json["truncated"], true);
    assert_eq!(json["last_seq"], last);
    for (i, event) in events.iter().enumerate() {
        assert_eq!(event["seq"], last - 31 + i as u64);
        for key in [
            "detail",
            "summary",
            "diagnostic",
            "targets",
            "result",
            "name",
        ] {
            assert!(event.get(key).is_none());
        }
    }
}

#[tokio::test]
async fn pending_peer_detects_half_close_and_extra_bytes() -> std::io::Result<()> {
    for extra in [false, true] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let mut client = TcpStream::connect(listener.local_addr()?).await?;
        client
            .write_all(b"{\"name\":\"session_status\",\"arguments\":{}}\n")
            .await?;
        let intent = Intent::accept(listener)
            .await
            .map_err(std::io::Error::other)?;
        assert!(intent.pending_peer_open());
        if extra {
            client.write_all(b"x").await?;
        } else {
            client.shutdown().await?;
        }
        timeout(Duration::from_secs(2), async {
            while intent.pending_peer_open() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        assert!(!intent.pending_peer_open());
    }
    Ok(())
}

#[tokio::test]
async fn expired_request_cannot_connect_to_daemon() -> std::io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let mut client = TcpStream::connect(listener.local_addr()?).await?;
    client
        .write_all(b"{\"name\":\"session_status\",\"arguments\":{}}\n")
        .await?;
    let mut intent = Intent::accept(listener)
        .await
        .map_err(std::io::Error::other)?;
    tokio::time::pause();
    intent.received = tokio::time::Instant::now();
    let (_stop, mut rx) = oneshot::channel();
    let tick = Duration::from_nanos(1);
    tokio::time::advance(Duration::from_secs(30) - tick).await;
    assert!(intent.connected(&mut rx).is_ok());
    tokio::time::advance(tick).await;
    assert!(matches!(intent.connected(&mut rx), Err(e) if e.starts_with("MCP_EXPIRED")));
    tokio::time::advance(tick).await;
    assert!(matches!(intent.approve(0,rx).await,Err(e) if e.starts_with("MCP_EXPIRED")));
    Ok(())
}

#[tokio::test]
async fn config_check_summary_hides_inline_document_and_maps_capability() -> std::io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let action = serde_json::json!({
        "name": "adapter_config_check",
        "arguments": {
            "toml": "schema_version = 2\npassword = \"TOPSECRET\"\n"
        }
    });
    let mut client = TcpStream::connect(address).await?;
    let line = format!("{action}\n");
    client.write_all(line.as_bytes()).await?;
    let intent = Intent::accept(listener)
        .await
        .map_err(std::io::Error::other)?;
    assert_eq!(intent.capability(), "adapter.config_check");
    let summary = intent.summary();
    assert!(summary.contains("内联配置"));
    assert!(!summary.contains("TOPSECRET"));
    assert!(!summary.contains("schema_version"));
    assert!(!summary.contains("password"));
    Ok(())
}

#[tokio::test]
async fn approved_connection_watch_detects_fin_and_extra_bytes() -> std::io::Result<()> {
    for extra in [false, true] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let mut client = TcpStream::connect(listener.local_addr()?).await?;
        let (server, _) = listener.accept().await?;
        let socket = server.into_std()?;
        let (mut stop, watch) = watch_peer_control(&socket).map_err(std::io::Error::other)?;
        assert!(
            timeout(Duration::from_millis(20), &mut stop).await.is_err(),
            "静默连接不得触发审批中断"
        );
        if extra {
            client.write_all(b"x").await?;
        } else {
            client.shutdown().await?;
        }
        timeout(Duration::from_secs(2), &mut stop)
            .await
            .expect("监视任务应在限时内响应")
            .expect("监视任务应发出停止信号");
        assert!(watch.peer_lost());
    }
    Ok(())
}

#[tokio::test]
async fn descriptor_probe_consumes_frozen_memory_snapshot() -> std::io::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let input = Arc::new(
        crate::descriptor::DescriptorProbeInput::new(vec![
            crate::descriptor::DescriptorFile::new(
                crate::portable::DependencyKind::A2l,
                include_bytes!("../../../../fixtures/a2l/elf-export-golden.a2l").to_vec(),
            )
            .map_err(std::io::Error::other)?,
            crate::descriptor::DescriptorFile::new(
                crate::portable::DependencyKind::Elf,
                include_bytes!("../../../../fixtures/elf/test.elf").to_vec(),
            )
            .map_err(std::io::Error::other)?,
        ])
        .map_err(std::io::Error::other)?,
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let mut client = TcpStream::connect(address).await?;
    client
        .write_all(b"{\"name\":\"project_descriptor_probe\",\"arguments\":{}}\n")
        .await?;
    let intent = Intent::accept(listener)
        .await
        .map_err(std::io::Error::other)?;
    assert_eq!(intent.capability(), "project.descriptor_probe");
    let (_stop, rx) = oneshot::channel();
    let (result, ()) = tokio::join!(intent.share_descriptor_probe(input, rx), async {
        let mut reader = BufReader::new(&mut client);
        let mut probe = String::new();
        reader.read_line(&mut probe).await.expect("连接确认");
        assert!(probe.starts_with("OPENAPE-CHECK "));
        reader
            .get_mut()
            .write_all(probe.as_bytes())
            .await
            .expect("连接确认回执");
    });
    let text = result.map_err(std::io::Error::other)?;
    assert!(text.contains("\"capability\":\"project.descriptor_probe\""));
    assert!(text.contains("\"consistent\":true"));
    assert!(!text.contains("fixtures"));
    assert!(!text.contains("elf-export-golden"));
    let mut wire = String::new();
    client.read_to_string(&mut wire).await?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&wire).map_err(std::io::Error::other)?,
        serde_json::json!({"Ok":text})
    );
    Ok(())
}

#[tokio::test]
async fn memory_read_summary_maps_capability_and_read_kind() -> std::io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let action = serde_json::json!({
        "name": "memory_read",
        "arguments": {"address": "0X00001000", "len": 16}
    });
    let mut client = TcpStream::connect(address).await?;
    client.write_all(format!("{action}\n").as_bytes()).await?;
    let intent = Intent::accept(listener)
        .await
        .map_err(std::io::Error::other)?;
    assert_eq!(intent.capability(), "memory.read");
    assert_eq!(
        intent.read_kind(),
        Some(crate::assist_read::ReadKind::MemoryRead {
            address: 0x1000,
            len: 16,
        })
    );
    let summary = intent.summary();
    assert!(summary.contains("0x00001000"));
    assert!(summary.contains("16 字节"));
    assert!(summary.contains("不申请写权"));
    Ok(())
}

#[tokio::test]
async fn layout_export_consumes_only_sanitized_preview() -> std::io::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let export = crate::project::ExportPreview {
        purpose: crate::project::ExportPurpose::SignalProfile,
        format_version: crate::portable::SIGNAL_PROFILE_FORMAT_VERSION,
        package_version: crate::portable::SCHEMA_VERSION,
        files: Vec::new(),
        pages: Vec::new(),
        active_page: 0,
        channels: vec!["secret-channel".into()],
        events: vec![7],
        excluded: vec!["凭据".into()],
        dropped_fields: vec!["secret-field".into()],
    };
    let preview = crate::layout_export::LayoutExportPreview::from_export(&export);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let mut client = TcpStream::connect(address).await?;
    client
        .write_all(b"{\"name\":\"workbench_layout_export\",\"arguments\":{}}\n")
        .await?;
    let intent = Intent::accept(listener)
        .await
        .map_err(std::io::Error::other)?;
    assert_eq!(intent.capability(), "workbench.layout_export");
    let (_stop, rx) = oneshot::channel();
    let (result, ()) = tokio::join!(intent.share_layout_export(preview, rx), async {
        let mut reader = BufReader::new(&mut client);
        let mut probe = String::new();
        reader.read_line(&mut probe).await.expect("连接确认");
        assert!(probe.starts_with("OPENAPE-CHECK "));
        reader
            .get_mut()
            .write_all(probe.as_bytes())
            .await
            .expect("连接确认回执");
    });
    let text = result.map_err(std::io::Error::other)?;
    assert!(text.contains("\"capability\":\"workbench.layout_export\""));
    assert!(text.contains("\"export_performed\":false"));
    assert!(text.contains("\"channels\":1"));
    assert!(!text.contains("secret-channel"));
    assert!(!text.contains("secret-field"));
    assert!(!text.contains("凭据"));
    let mut wire = String::new();
    client.read_to_string(&mut wire).await?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&wire).map_err(std::io::Error::other)?,
        serde_json::json!({"Ok":text})
    );
    Ok(())
}

#[test]
fn assist_intent_binds_channel_generation_and_write_owner() {
    let parameters = vec![Parameter::new("other", "A"), Parameter::new("channel", "B")];
    let write = assist_intent(
        7,
        "calibration.scalar_write",
        false,
        "核对写入".into(),
        parameters,
        Some(("cal_kp", 1.5, 2.5)),
    );
    assert_eq!(write.channel, "B");
    assert_eq!(write.binding.generation.instance, 0);
    assert_eq!(write.binding.generation.epoch, 0);
    assert_eq!(write.binding.generation.revision, 0);
    assert_eq!(write.binding.write_owner, "human:desktop");

    let fallback = assist_intent(
        8,
        "session.status",
        false,
        "核对状态".into(),
        vec![Parameter::new("other", "A")],
        None,
    );
    assert_eq!(fallback.channel, "主通道");
    assert!(fallback.binding.write_owner.is_empty());
}

#[test]
fn changed_generation_revision_invalidates_confirmation() {
    let human = Actor::human("desktop");
    let operation = OperationId::new(11);
    let mut safety = openape_workbench::takeover::Safety::new();
    safety.connect(1);
    safety.sync_local(2).expect("同步安全状态");
    safety.authorize_ai(&human, 3).expect("授权 AI 请求");
    let original = assist_intent(
        11,
        "calibration.scalar_write",
        false,
        "核对写入".into(),
        Vec::new(),
        Some(("cal_kp", 1.5, 2.5)),
    );
    assert_eq!(original.binding.generation.revision, 0);
    safety.propose(original.clone(), 4).expect("提出写入");
    safety.confirm(&human, operation, 5).expect("人工确认");
    let mut revised = original;
    revised.binding.generation.revision = 1;
    safety.amend(&human, operation, revised, 6).expect("修订");
    let current = safety.current().expect("当前操作");
    assert_eq!(
        current.phase(),
        openape_workbench::takeover::Phase::AwaitingConfirmation
    );
    assert!(current.confirmed_by().is_none());
}

#[test]
fn unregistered_report_fallback_is_local_not_read() {
    let report = assist_intent(
        12,
        "unregistered.capability",
        true,
        "导出".into(),
        Vec::new(),
        None,
    );
    assert_eq!(report.steps[0].kind, StepKind::Local);
    let read = assist_intent(
        13,
        "unregistered.capability",
        false,
        "查询".into(),
        Vec::new(),
        None,
    );
    assert_eq!(read.steps[0].kind, StepKind::Read);
}

#[tokio::test]
async fn desktop_only_actions_cannot_fall_through_to_the_editor() -> std::io::Result<()> {
    for name in [
        "operation_history",
        "session_connect",
        "recording_save_window",
        "workbench_pages",
        "calibration_prepare",
        "replay_report",
        "replay_analysis",
        "project_binding_preview",
        "project_descriptor_probe",
        "workbench_layout_export",
        "experiment_publish",
        "project_publish",
        "adapter_config_apply",
        "adapter_config_rollback",
    ] {
        let (_client, intent) = approval_request(name).await?;
        match name {
            "adapter_config_apply" => assert_eq!(intent.config_operation(), Some(true)),
            "adapter_config_rollback" => assert_eq!(intent.config_operation(), Some(false)),
            _ => {
                assert_eq!(intent.config_operation(), None);
                // 即使对端已取消，也必须先拒绝错误入口，不能尝试连接设备。
                let (stop, mut rx) = oneshot::channel();
                drop(stop);
                let error = intent
                    .execute(0, &mut rx, &mut None)
                    .await
                    .expect_err("非编辑器操作");
                assert!(error.starts_with("MCP_ARGUMENT:"), "{name}: {error}");
            }
        }
    }
    Ok(())
}

mod decision;

async fn approval_request(name: &str) -> std::io::Result<(TcpStream, Intent)> {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let fixtures = include_str!("../../tests/support/approval.jsonl")
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<Result<Vec<_>, _>>()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let fixture = fixtures
            .iter()
            .find(|item| item["name"] == name)
            .expect("审批样例");
        let request = serde_json::json!({"name":name, "arguments":fixture["arguments"]});
        let mut client = TcpStream::connect(listener.local_addr()?).await?;
        client.write_all(format!("{request}\n").as_bytes()).await?;
        let (stream, _) = listener.accept().await?;
        let intent = Intent::from_loopback(stream)
            .await
            .map_err(std::io::Error::other)?;
        assert_eq!(intent.capability(), fixture["capability"], "{name}");
        Ok((client, intent))
    })
    .await?
}
