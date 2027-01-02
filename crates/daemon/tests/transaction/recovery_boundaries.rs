//! 在首个 DOWNLOAD 已到从站且尚未答复时取消原 RPC，用另一条 gRPC 通道取回结果。
use super::*;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_without_current_write_lease_is_rejected_before_any_download() {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x1000, &[0x10, 0x20]);
    let harness = start(ecu, "batch-no-lease").await;
    let mut clients = connect_clients(&harness.url).await;
    let mut control = p::interaction_client::InteractionClient::connect(harness.url.clone())
        .await
        .expect("交互连接");
    let session = control
        .acquire(actor("cli"))
        .await
        .expect("交互授权")
        .into_inner();

    let denied = clients
        .calibration_a
        .write_batch(batch_request(
            vec![raw_write("0x1000", "aa bb")],
            &session.token,
            &"00".repeat(32),
            81,
        ))
        .await
        .expect_err("伪造写权必须拒绝批写");

    assert!(
        matches!(
            denied.code(),
            tonic::Code::PermissionDenied | tonic::Code::FailedPrecondition
        ),
        "拒绝应来自写权校验：{denied:?}"
    );
    assert!(
        downloads(&harness.trace).is_empty(),
        "拒绝请求不得下发任何写入"
    );
    drop((control, clients));
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_rpc_partial_download_rejoins_failed_transaction_without_device_replay() {
    let fault = FaultPoint::once(
        CommandCode::Download,
        1,
        ScenarioFault::PartialWrite {
            accepted: 1,
            error: ErrorCode::AccessDenied,
        },
    );
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids())
        .with_scenario(SimScenario::new().with_fault(fault));
    ecu.poke(0x1000, &[0x10, 0x20]);
    ecu.poke(0x1002, &[0x30, 0x40]);
    let (harness, paused, release) = start_paused(ecu, "cancel-partial-rejoin").await;
    let mut clients = connect_clients(&harness.url).await;
    let mut control = p::interaction_client::InteractionClient::connect(harness.url.clone())
        .await
        .expect("交互连接");
    let session = control
        .acquire(actor("cli"))
        .await
        .expect("交互授权")
        .into_inner();
    let lease = clients
        .lease_a
        .acquire(interactive(actor("cli"), &session.token))
        .await
        .expect("同一主体的写权")
        .into_inner();
    let request = || {
        batch_request(
            vec![raw_write("0x1000", "aa bb"), raw_write("0x1002", "cc dd")],
            &session.token,
            &lease.token,
            71,
        )
    };
    {
        let mut departing = CalibrationClient::connect(harness.url.clone())
            .await
            .expect("独立原始连接");
        tokio::select! {
            result=departing.write_batch(request()) => panic!("屏障前请求不应结束：{result:?}"),
            signal=tokio::time::timeout(Duration::from_secs(5),paused) => {
                signal.expect("等待首个 DOWNLOAD 超时").expect("从站屏障断开");
            }
        }
    }
    // 到此处原请求 future 及其独立客户端均已释放。无需等待 TCP 断开传播。
    release.send(()).expect("放行模拟从站");
    let retry = tokio::time::timeout(
        Duration::from_secs(8),
        clients.calibration_b.write_batch(request()),
    )
    .await
    .expect("取消不能留下永远在途的回执")
    .expect("换通道取回结构化失败");
    let tx = retry
        .metadata()
        .get(p::TRANSACTION_HEADER)
        .expect("原事务号")
        .to_str()
        .expect("合法编号");
    let diagnostic: openape_diag::Diagnostic = serde_json::from_slice(
        &retry
            .metadata()
            .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
            .expect("失败诊断")
            .to_bytes()
            .expect("诊断编码"),
    )
    .expect("解码");
    assert!(!retry.get_ref().committed);
    assert!(!retry.get_ref().failure.is_empty());
    assert!(retry.get_ref().unrestored.is_empty());
    assert_eq!(
        diagnostic.recovery(),
        openape_diag::RecoveryState::Completed
    );
    assert_eq!(diagnostic.detail("batch_no"), Some(tx));
    assert_eq!(
        retry
            .metadata()
            .get_bin(p::RECOVERY_HEADER)
            .expect("逐项恢复")
            .to_bytes()
            .expect("恢复编码")
            .as_ref(),
        &[1, 1, 0, 1]
    );
    assert_failed_retry_timeline(&harness.url, tx).await;
    assert_eq!(
        interactive_read_hex(&mut clients.reader, &session.token, "0x1000", 4).await,
        "10203040"
    );
    assert_eq!(
        downloads(&harness.trace),
        [
            (0x1000, vec![0xaa, 0xbb]),
            (0x1002, vec![0xcc, 0xdd]),
            (0x1002, vec![0x30, 0x40]),
            (0x1000, vec![0x10, 0x20])
        ]
    );
    drop(control);
    drop(clients);
    harness
        .stop_and_inspect(|dir| {
            let encoded = std::fs::read_to_string(dir.join("write-tx.jsonl")).expect("读账本");
            let records: Vec<serde_json::Value> = encoded
                .lines()
                .map(|line| serde_json::from_str(line).expect("合法记录"))
                .collect();
            assert_eq!(records.len(), 2);
            assert_eq!(records[0]["kind"], "intent");
            assert_eq!(records[1]["kind"], "result");
            assert_eq!(records[1]["committed"], false);
            assert!(records.iter().all(|r| r["tx_id"] == tx));
            let entries = openape_session::AuditLog::open(dir)
                .expect("审计")
                .tagged_records()
                .expect("加载审计");
            assert_eq!(entries.len(), 3);
            assert!(entries.iter().all(|(id, _)| id.as_deref() == Some(tx)));
        })
        .await;
}
