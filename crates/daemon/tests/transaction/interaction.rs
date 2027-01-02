//! 独占交互期间的权限、写入审计与故障隔离。
use super::*;

// 等待连接退出及历史写入线程排空，避免在 Windows 上读到 SQLite 的字节范围锁。
async fn check_persisted_tokens(harness: Harness, secrets: &[&str]) {
    fn visit(path: &std::path::Path, secrets: &[&str]) {
        if path.is_dir() {
            for entry in std::fs::read_dir(path).expect("读取状态目录") {
                visit(&entry.expect("状态目录项").path(), secrets);
            }
            return;
        }
        if !path.is_file() {
            return;
        }
        let bytes = std::fs::read(path).expect("读取状态文件");
        let text = String::from_utf8_lossy(&bytes);
        for secret in secrets {
            assert!(
                !text.contains(secret),
                "状态文件 {} 泄漏令牌",
                path.display()
            );
        }
    }
    harness
        .stop_and_inspect(|dir| {
            assert!(
                dir.join("tasks.sqlite3").is_file(),
                "历史库必须参与脱敏检查"
            );
            visit(dir, secrets);
        })
        .await;
}

#[test]
fn batched_receipts_keep_item_audit_request_summary_and_logs_token_free() {
    // tracing 调用点的兴趣缓存由整个进程共享，隔离并行用例首次注册调用点的影响。
    const CHILD: &str = "OPENAPE_TEST_AUDIT_LOG_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().expect("测试程序"))
            .args([
                "--exact",
                std::thread::current().name().expect("当前用例全名"),
            ])
            .env(CHILD, "1")
            .status()
            .expect("独立运行日志审计");
        assert!(status.success());
        return;
    }
    #[derive(Clone)]
    struct SharedLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for SharedLog {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("日志缓冲锁").extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || SharedLog(writer.clone()))
        .finish();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("构建单线程审计日志测试运行时");

    let (interaction_token, lease_token, forged_interaction) =
        tracing::subscriber::with_default(subscriber, || {
            runtime.block_on(async {
                let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
                ecu.poke(0x1000, &[0x10, 0x20]);
                ecu.poke(0x1002, &[0x30, 0x40]);
                let harness = start(ecu, "audit-summary").await;
                let mut clients = connect_clients(&harness.url).await;
                let mut interaction =
                    p::interaction_client::InteractionClient::connect(harness.url.clone())
                        .await
                        .expect("连接交互服务");
                let grant = interaction
                    .acquire(actor("cli"))
                    .await
                    .expect("申请交互会话")
                    .into_inner();
                let interaction_token = grant.token;
                let holder_actor = grant.holder.expect("交互持有者").actor;
                assert!(holder_actor.starts_with("cli:same@"));
                assert_eq!(
                    holder_actor
                        .rsplit_once('@')
                        .expect("审计归属应带会话分隔")
                        .1
                        .len(),
                    32,
                    "审计归属应带服务端生成的 32 位会话标识"
                );
                let lease = clients
                    .lease_a
                    .acquire(interactive(actor("cli"), &interaction_token))
                    .await
                    .expect("申请同主写权")
                    .into_inner();
                let lease_token = lease.token;
                let holder = clients
                    .lease_a
                    .get_holder(Request::new(p::Empty {}))
                    .await
                    .expect("查询写权持有者")
                    .into_inner();
                assert_eq!(holder.actor, holder_actor, "写权与交互归属应同源");

                let writes = vec![raw_write("0x1000", "aa bb"), raw_write("0x1002", "cc dd")];
                let mut transactions = Vec::new();
                let mut readbacks = Vec::new();
                for _ in 0..3 {
                    let response = clients
                        .calibration_a
                        .write_batch(batch_request(
                            writes.clone(),
                            &interaction_token,
                            &lease_token,
                            7,
                        ))
                        .await
                        .expect("同号同参批写");
                    transactions.push(
                        response
                            .metadata()
                            .get(p::TRANSACTION_HEADER)
                            .expect("事务头")
                            .to_str()
                            .expect("事务头文本")
                            .to_owned(),
                    );
                    readbacks.push(
                        response
                            .metadata()
                            .get(p::READBACK_US_HEADER)
                            .expect("回读时标头")
                            .to_str()
                            .expect("回读时标文本")
                            .to_owned(),
                    );
                    let body = response.into_inner();
                    assert!(body.committed);
                    assert!(body.failure.is_empty());
                    assert_eq!(body.written.len(), 2);
                }
                assert!(
                    transactions.windows(2).all(|pair| pair[0] == pair[1]),
                    "重放必须复用原批次号：{transactions:?}"
                );
                assert!(
                    readbacks.windows(2).all(|pair| pair[0] == pair[1]),
                    "重放必须复用原回读时标：{readbacks:?}"
                );
                let transaction = transactions[0].clone();

                let expected_downloads =
                    vec![(0x1000, vec![0xaa, 0xbb]), (0x1002, vec![0xcc, 0xdd])];
                assert_eq!(
                    downloads(&harness.trace),
                    expected_downloads,
                    "重复批写只能产生一份设备下载"
                );
                let mut snapshots = std::fs::read_dir(harness.dir.join("snapshots"))
                    .expect("快照目录")
                    .map(|entry| {
                        entry
                            .expect("快照项")
                            .file_name()
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect::<Vec<_>>();
                snapshots.sort();
                assert_eq!(snapshots.len(), 2, "重放不得新增快照");
                assert!(
                    snapshots
                        .iter()
                        .all(|name| name.contains(&format!("-{transaction}_raw"))),
                    "快照应绑定同一批次且每项一份：{snapshots:?}"
                );

                let audit_text = std::fs::read_to_string(harness.dir.join("write-audit.jsonl"))
                    .expect("写审计文件");
                let audit_rows = audit_text
                    .lines()
                    .map(|line| {
                        serde_json::from_str::<serde_json::Value>(line).expect("写审计 JSON")
                    })
                    .collect::<Vec<_>>();
                assert_eq!(audit_rows.len(), 2, "批写逐项审计，重放不得追加");
                for (row, (address, before, after)) in audit_rows.iter().zip([
                    ("0x00001000", "1020", "aabb"),
                    ("0x00001002", "3040", "ccdd"),
                ]) {
                    assert_eq!(row["transaction"].as_str(), Some(transaction.as_str()));
                    assert_eq!(row["actor"].as_str(), Some(holder_actor.as_str()));
                    assert_eq!(row["address"].as_str(), Some(address));
                    assert_eq!(row["before"].as_str(), Some(before));
                    assert_eq!(row["after"].as_str(), Some(after));
                }

                let conflict = clients
                    .calibration_a
                    .write_batch(batch_request(
                        vec![raw_write("0x1000", "ff ff"), raw_write("0x1002", "cc dd")],
                        &interaction_token,
                        &lease_token,
                        7,
                    ))
                    .await
                    .expect_err("同号异参必须拒绝");
                assert_eq!(conflict.code(), Code::AlreadyExists);
                assert!(!format!("{conflict:?}").contains(&interaction_token));
                assert!(!format!("{conflict:?}").contains(&lease_token));
                assert_eq!(
                    downloads(&harness.trace),
                    expected_downloads,
                    "同号异参拒绝不得新增设备下载"
                );
                assert_eq!(
                    std::fs::read_to_string(harness.dir.join("write-audit.jsonl"))
                        .expect("写审计文件"),
                    audit_text,
                    "同号异参拒绝不得新增写审计"
                );
                assert_eq!(
                    std::fs::read_dir(harness.dir.join("snapshots"))
                        .expect("快照目录")
                        .count(),
                    2,
                    "同号异参拒绝不得新增快照"
                );

                let invalid = clients
                    .calibration_a
                    .write_batch(batch_request(
                        Vec::new(),
                        &interaction_token,
                        &lease_token,
                        8,
                    ))
                    .await
                    .expect_err("空批次应被拒绝");
                assert_eq!(invalid.code(), Code::InvalidArgument);

                let forged_interaction = "deadbeef".repeat(8);
                let denied = clients
                    .calibration_a
                    .write_batch(batch_request(
                        writes.clone(),
                        &forged_interaction,
                        &lease_token,
                        9,
                    ))
                    .await
                    .expect_err("伪造交互令牌应被拒绝");
                assert_eq!(denied.code(), Code::PermissionDenied);
                assert!(!format!("{denied:?}").contains(&forged_interaction));
                assert!(!format!("{denied:?}").contains(&lease_token));
                assert_eq!(
                    downloads(&harness.trace),
                    expected_downloads,
                    "拒绝请求不得触发设备写入"
                );
                assert_eq!(
                    std::fs::read_to_string(harness.dir.join("write-audit.jsonl"))
                        .expect("写审计文件"),
                    audit_text,
                    "拒绝与空批次不得新增写审计"
                );

                let mut release_lease = signed(p::Empty {}, &lease_token);
                release_lease.metadata_mut().insert(
                    "x-openape-interaction",
                    interaction_token.parse().expect("交互令牌"),
                );
                clients
                    .lease_a
                    .release(release_lease)
                    .await
                    .expect("释放写权");
                interaction
                    .release(interactive(p::Empty {}, &interaction_token))
                    .await
                    .expect("释放交互权");

                let interaction_text =
                    std::fs::read_to_string(harness.dir.join("interaction.jsonl"))
                        .expect("交互审计文件");
                let interaction_rows = interaction_text
                    .lines()
                    .map(|line| {
                        serde_json::from_str::<serde_json::Value>(line).expect("交互审计 JSON")
                    })
                    .collect::<Vec<_>>();
                let count = |action: &str, method: &str, request_id: Option<u64>| {
                    interaction_rows
                        .iter()
                        .filter(|row| {
                            row["action"].as_str() == Some(action)
                                && row["method"].as_str() == Some(method)
                                && row["request_id"].as_u64() == request_id
                        })
                        .count()
                };
                assert_eq!(count("acquire", "", None), 1, "应记录交互申请");
                assert_eq!(
                    count("accepted", "write_batch", Some(7)),
                    1,
                    "请求汇总只记录一次接纳"
                );
                assert_eq!(
                    count("rpc_ok", "write_batch", Some(7)),
                    1,
                    "重放不得重复请求汇总"
                );
                assert_eq!(
                    count("replay_hit", "write_batch", Some(7)),
                    2,
                    "每次缓存命中应记录重放审计"
                );
                assert_eq!(count("accepted", "write_batch", Some(8)), 1);
                assert_eq!(count("rpc_error", "write_batch", Some(8)), 1);
                assert_eq!(
                    count("denied", "/openape.v1.Calibration/WriteBatch", None),
                    1,
                    "拒绝应记入交互审计"
                );
                assert_eq!(count("release", "", None), 1, "应记录交互释放");
                assert!(interaction_rows.iter().any(|row| {
                    row["action"] == "acquire"
                        && row["actor"].as_str() == Some(holder_actor.as_str())
                }));
                assert!(interaction_rows.iter().any(|row| {
                    row["action"] == "release"
                        && row["actor"].as_str() == Some(holder_actor.as_str())
                }));

                drop((clients, interaction));
                check_persisted_tokens(
                    harness,
                    &[&interaction_token, &lease_token, &forged_interaction],
                )
                .await;
                (interaction_token, lease_token, forged_interaction)
            })
        });

    let bytes = captured.lock().expect("日志缓冲锁").clone();
    let logs = String::from_utf8_lossy(&bytes).into_owned();
    assert!(
        logs.contains("交互请求收尾"),
        "日志采集应包含交互请求收尾事件：{logs}"
    );
    for secret in [&interaction_token, &lease_token, &forged_interaction] {
        assert!(!logs.contains(secret), "daemon 日志泄漏令牌");
    }
}

pub(super) async fn failed_batch_rollback_audit_is_separate_and_redacts_tokens() {
    let scenario = SimScenario::new().with_fault(FaultPoint::once(
        CommandCode::Download,
        1,
        ScenarioFault::PartialWrite {
            accepted: 1,
            error: ErrorCode::AccessDenied,
        },
    ));
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids()).with_scenario(scenario);
    ecu.poke(0x1000, &[0x10, 0x20]);
    ecu.poke(0x1002, &[0x30, 0x40]);
    let harness = start(ecu, "audit-rollback").await;
    let mut clients = connect_clients(&harness.url).await;
    let mut interaction = p::interaction_client::InteractionClient::connect(harness.url.clone())
        .await
        .expect("连接交互服务");
    let grant = interaction
        .acquire(actor("cli"))
        .await
        .expect("申请交互会话")
        .into_inner();
    let interaction_token = grant.token;
    let holder_actor = grant.holder.expect("交互持有者").actor;
    let lease = clients
        .lease_a
        .acquire(interactive(actor("cli"), &interaction_token))
        .await
        .expect("申请同主写权")
        .into_inner();
    let lease_token = lease.token;

    let response = clients
        .calibration_a
        .write_batch(batch_request(
            vec![raw_write("0x1000", "aa bb"), raw_write("0x1002", "cc dd")],
            &interaction_token,
            &lease_token,
            11,
        ))
        .await
        .expect("部分失败批写返回结构化回执");
    let transaction = response
        .metadata()
        .get(p::TRANSACTION_HEADER)
        .expect("失败批次号")
        .to_str()
        .expect("失败批次号文本")
        .to_owned();
    let result = response.into_inner();
    assert!(!result.committed, "部分写失败不能误报已提交");
    assert!(result.unrestored.is_empty(), "两项都应恢复成功");
    assert_eq!(
        downloads(&harness.trace),
        vec![
            (0x1000, vec![0xaa, 0xbb]),
            (0x1002, vec![0xcc, 0xdd]),
            (0x1002, vec![0x30, 0x40]),
            (0x1000, vec![0x10, 0x20]),
        ],
        "失败路径必须恰好下发两次新值与两次逆序恢复"
    );
    assert_eq!(
        interactive_read_hex(&mut clients.reader, &interaction_token, "0x1000", 4).await,
        "10203040",
        "失败后两项应恢复原值"
    );

    let audit_text =
        std::fs::read_to_string(harness.dir.join("write-audit.jsonl")).expect("写审计文件");
    let rows = audit_text
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("写审计 JSON"))
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 3, "原写入与两项恢复动作应各有独立审计");
    for row in &rows {
        assert_eq!(row["transaction"].as_str(), Some(transaction.as_str()));
    }
    let rollback_actor = format!("{holder_actor} (回滚)");
    assert_eq!(rows[0]["actor"].as_str(), Some(holder_actor.as_str()));
    assert_eq!(rows[0]["address"].as_str(), Some("0x00001000"));
    assert_eq!(rows[0]["after"].as_str(), Some("aabb"));
    assert_eq!(rows[1]["actor"].as_str(), Some(rollback_actor.as_str()));
    assert_eq!(rows[1]["address"].as_str(), Some("0x00001002"));
    assert_eq!(rows[1]["after"].as_str(), Some("3040"));
    assert_eq!(rows[2]["actor"].as_str(), Some(rollback_actor.as_str()));
    assert_eq!(rows[2]["address"].as_str(), Some("0x00001000"));
    assert_eq!(rows[2]["after"].as_str(), Some("1020"));

    let interaction_text =
        std::fs::read_to_string(harness.dir.join("interaction.jsonl")).expect("交互审计文件");
    let request_rows = interaction_text
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("交互审计 JSON"))
        .filter(|row| {
            row["method"].as_str() == Some("write_batch") && row["request_id"].as_u64() == Some(11)
        })
        .collect::<Vec<_>>();
    assert_eq!(request_rows.len(), 2, "一次请求只记录接纳与结果汇总");
    assert_eq!(request_rows[0]["action"].as_str(), Some("accepted"));
    assert_eq!(request_rows[1]["action"].as_str(), Some("rpc_ok"));
    assert_eq!(
        request_rows[0]["actor"].as_str(),
        Some(holder_actor.as_str())
    );
    assert_eq!(
        request_rows[1]["actor"].as_str(),
        Some(holder_actor.as_str())
    );

    drop((clients, interaction));
    check_persisted_tokens(harness, &[&interaction_token, &lease_token]).await;
}

pub(super) async fn journal_result_failure_keeps_later_takeover_quarantined() {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x1000, &[0x10, 0x20]);
    let (harness, paused, release) = start_paused(ecu, "journal-failure-takeover").await;
    let mut clients = connect_clients(&harness.url).await;
    let mut cli_interaction =
        p::interaction_client::InteractionClient::connect(harness.url.clone())
            .await
            .expect("连接 CLI 交互");
    let cli_grant = cli_interaction
        .acquire(actor("cli"))
        .await
        .expect("申请交互会话")
        .into_inner();
    let lease = clients
        .lease_a
        .acquire(interactive(actor("cli"), &cli_grant.token))
        .await
        .expect("申请同主写权")
        .into_inner();
    let mut calibration = CalibrationClient::connect(harness.url.clone())
        .await
        .expect("连接批写");

    let batch_token = cli_grant.token.clone();
    let lease_token = lease.token.clone();
    let batch_task = tokio::spawn(async move {
        calibration
            .write_batch(batch_request(
                vec![raw_write("0x1000", "aa bb")],
                &batch_token,
                &lease_token,
                23,
            ))
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), paused)
        .await
        .expect("等待首个 Download 超时")
        .expect("模拟 ECU 应暂停在首个 Download");

    let journal = harness.dir.join("write-tx.jsonl");
    let original = std::fs::read(&journal).expect("写事务账本应在首个 Download 前落盘");
    let tx_id = original
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .find_map(|line| {
            let value: serde_json::Value = serde_json::from_slice(line).ok()?;
            if value.get("kind").and_then(serde_json::Value::as_str) == Some("intent") {
                value
                    .get("tx_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            } else {
                None
            }
        })
        .expect("写事务意图应含事务号");
    std::fs::remove_file(&journal).expect("移走写事务账本");
    std::fs::create_dir(&journal).expect("用目录占住写事务账本路径");

    release.send(()).expect("释放首个 Download 屏障");
    let failure = tokio::time::timeout(std::time::Duration::from_secs(5), batch_task)
        .await
        .expect("批写完成超时")
        .expect("批写任务")
        .expect_err("写事务结果不可落盘时必须返回 DataLoss");
    assert_eq!(failure.code(), Code::DataLoss);
    let expected_downloads = vec![(0x1000, vec![0xaa, 0xbb])];
    assert_eq!(
        downloads(&harness.trace),
        expected_downloads,
        "结果落盘失败不得触发重复下发"
    );
    let device_calls_after_failure = harness.trace.lock().expect("读取 XCP 轨迹").len();
    let audit_after_failure = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("隔离后仍可查询写审计")
        .into_inner();
    let pending_path = harness.dir.join("takeover.pending");
    let takeover_audit_path = harness.dir.join("takeover.jsonl");
    assert!(
        !takeover_audit_path.exists(),
        "结果落盘失败不得生成 takeover.jsonl"
    );
    let pending_text =
        std::fs::read_to_string(&pending_path).expect("结果落盘失败应立即保留待核查登记");
    let pending: serde_json::Value =
        serde_json::from_str(&pending_text).expect("待核查登记应是严格 JSON");
    assert_eq!(pending["reason"].as_str(), Some("batch_journal_failure"));
    assert_eq!(pending["transaction"].as_str(), Some(tx_id.as_str()));
    assert_eq!(pending["outcome"].as_str(), Some("unknown"));
    assert_eq!(pending["requires_review"].as_bool(), Some(true));

    std::fs::remove_dir(&journal).expect("移除占位目录");
    std::fs::write(&journal, &original).expect("恢复未闭合写事务账本");

    let mut human_interaction =
        p::interaction_client::InteractionClient::connect(harness.url.clone())
            .await
            .expect("连接独立人工交互");
    let rejected = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        human_interaction.take_over(actor("human")),
    )
    .await
    .expect("独立接管不得挂起")
    .expect_err("未闭合批写后独立接管必须被拒");
    assert_eq!(rejected.code(), Code::FailedPrecondition);
    let read_denied = clients
        .reader
        .read_memory(interactive(
            p::ReadRequest {
                address: "0x1000".into(),
                len: 2,
            },
            &cli_grant.token,
        ))
        .await
        .expect_err("结果落盘失败后旧会话主动读必须被阻断");
    assert_eq!(read_denied.code(), Code::FailedPrecondition);
    let write_denied = clients
        .calibration_a
        .write_batch(batch_request(
            vec![raw_write("0x1000", "cc dd")],
            &cli_grant.token,
            &lease.token,
            24,
        ))
        .await
        .expect_err("结果落盘失败后旧会话主动写必须被阻断");
    assert_eq!(write_denied.code(), Code::FailedPrecondition);
    let heartbeat_denied = cli_interaction
        .heartbeat(interactive(p::Empty {}, &cli_grant.token))
        .await
        .expect_err("结果落盘失败后旧会话心跳必须被阻断");
    assert_eq!(heartbeat_denied.code(), Code::FailedPrecondition);
    let health = clients
        .reader
        .health(Request::new(p::Empty {}))
        .await
        .expect("隔离后健康查询仍应可用")
        .into_inner();
    assert!(health.ok, "隔离不改变健康状态");
    let audit_after_denials = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("隔离后写审计仍应可查询")
        .into_inner();
    assert_eq!(
        audit_after_denials, audit_after_failure,
        "阻断的主动操作不得追加写审计"
    );
    assert_eq!(
        std::fs::read_to_string(&pending_path).expect("读取待核查记录"),
        pending_text,
        "接管被拒与主动操作阻断不得改写待核查登记"
    );
    assert!(
        !takeover_audit_path.exists(),
        "失败闭锁期间不得生成 takeover.jsonl"
    );
    assert_eq!(
        downloads(&harness.trace),
        expected_downloads,
        "接管被拒与主动操作阻断不得产生额外设备下发"
    );
    assert_eq!(
        harness.trace.lock().expect("读取 XCP 轨迹").len(),
        device_calls_after_failure,
        "失败闭锁后不得新增任何设备调用"
    );
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anonymous_active_rpc_matrix_is_rejected_without_config_or_audit_side_effects() {
    use openape_proto::{
        adapter_config_client::AdapterConfigClient, calibration_client::CalibrationClient,
        calibration_view_client::CalibrationViewClient, configuration_client::ConfigurationClient,
        daq_events_client::DaqEventsClient, project_loader_client::ProjectLoaderClient,
        recording_client::RecordingClient,
    };

    use openape_proto::{control_client::ControlClient, interaction_client::InteractionClient};
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x1000, &[7, 8]);
    let harness = start(ecu, "anonymous-matrix").await;
    let url = harness.url.clone();
    let write = || raw_write("0x1000", "01 02");

    let empty = p::Empty {};
    let mut session = SessionClient::connect(url.clone()).await.expect("会话");
    let mut writer = WriteClient::connect(url.clone()).await.expect("写");
    let mut recording = RecordingClient::connect(url.clone()).await.expect("录制");
    let mut loader = ProjectLoaderClient::connect(url.clone())
        .await
        .expect("工程");
    let mut configuration = ConfigurationClient::connect(url.clone())
        .await
        .expect("配置");
    let mut control = ControlClient::connect(url.clone()).await.expect("控制");
    let mut write_lease = WriteLeaseClient::connect(url.clone()).await.expect("写权");
    let mut calibration = CalibrationClient::connect(url.clone()).await.expect("标定");
    let mut calibration_view = CalibrationViewClient::connect(url.clone())
        .await
        .expect("标定视图");
    let mut daq_events = DaqEventsClient::connect(url.clone()).await.expect("事件");
    let mut adapter_config = AdapterConfigClient::connect(url.clone())
        .await
        .expect("适配配置");
    let mut interaction = InteractionClient::connect(url).await.expect("交互");

    let before_effective = adapter_config
        .effective(empty)
        .await
        .expect("有效配置")
        .into_inner();
    let before_config = configuration
        .get_config(empty)
        .await
        .expect("旧有效配置")
        .into_inner();
    let before_transactions = adapter_config
        .transactions(empty)
        .await
        .expect("配置事务")
        .into_inner();
    let before_audit = writer.list_audit(empty).await.expect("写审计").into_inner();
    let before_session = session
        .get_session(empty)
        .await
        .expect("会话状态")
        .into_inner();

    let candidate = "schema_version = 2\n[adapter]\nsource_id = \"matrix\"\n";
    let commit = |operation: &str, revision: u64, toml: &str| p::ConfigCommitRequest {
        toml: toml.to_owned(),
        operation_id: operation.to_owned(),
        actor: "anonymous-matrix".to_owned(),
        instance_id: String::new(),
        expected_revision: revision,
        expected_epoch: None,
    };

    let grant = interaction
        .acquire(actor("cli"))
        .await
        .expect("持有交互租约")
        .into_inner();
    let holder = grant.holder.expect("持有者").actor;
    let interaction_token = grant.token;

    let before_commands = harness.trace.lock().expect("命令记录").len();
    macro_rules! deny {
        ($name:literal, $call:expr) => {{
            let err = $call
                .await
                .expect_err(concat!($name, " 匿名调用必须被拒绝"));
            assert_eq!(err.code(), Code::PermissionDenied, "{}: {err:?}", $name);
            assert!(
                err.message().contains(holder.as_str()),
                "{} 应由交互守卫拒绝: {}",
                $name,
                err.message()
            );
        }};
    }

    deny!("Session/ListChannels", session.list_channels(empty));
    deny!(
        "Session/ProbeChannel",
        session.probe_channel(p::ProbeChannelRequest {
            channel: "matrix".into(),
        })
    );
    deny!(
        "Session/ReadMemory",
        session.read_memory(p::ReadRequest {
            address: "0x1000".into(),
            len: 2,
        })
    );
    deny!("Write/WriteMemory", writer.write_memory(write()));
    deny!("Write/GetCalPage", writer.get_cal_page(empty));
    deny!(
        "Write/SetCalPage",
        writer.set_cal_page(p::SetCalPageRequest { page: 0 })
    );
    deny!(
        "Write/DiffPages",
        writer.diff_pages(p::PageDiffRequest {
            reference_page: 0,
            working_page: 1,
        })
    );
    deny!("Write/Unlock", writer.unlock(empty));
    deny!(
        "Recording/OpenRecording",
        recording.open_recording(p::RecordingRequest {
            path: "matrix.mf4".into(),
            channel: "matrix".into(),
        })
    );
    deny!("ProjectLoader/LoadProject", loader.load_project(empty));
    deny!(
        "Configuration/SetConfig",
        configuration.set_config(p::ConfigDocument {
            toml: candidate.to_owned(),
        })
    );
    deny!("Control/ConnectEcu", control.connect_ecu(empty));
    deny!("Control/Disconnect", control.disconnect(empty));
    deny!(
        "Control/SetCapture",
        control.set_capture(p::CaptureRequest { lists: Vec::new() })
    );
    deny!("DaqEvents/Query", daq_events.query(empty));
    deny!(
        "DaqEvents/Switch",
        daq_events.switch(p::EventSwitch {
            list_index: 0,
            event: 0,
            name: "matrix".into(),
            layout_token: Vec::new(),
        })
    );
    deny!("WriteLease/Acquire", write_lease.acquire(actor("cli")));
    deny!("WriteLease/TakeOver", write_lease.take_over(actor("human")));
    deny!("WriteLease/Release", write_lease.release(empty));
    deny!(
        "Calibration/WriteBatch",
        calibration.write_batch(p::BatchWriteRequest {
            writes: vec![write()],
        })
    );
    deny!(
        "CalibrationView/ReadValues",
        calibration_view.read_values(p::CalibrationSymbol {
            symbol: "cal_kp".into(),
        })
    );
    deny!(
        "CalibrationView/Prepare",
        calibration_view.prepare(p::CalibrationValues {
            symbol: "cal_kp".into(),
            shape: Vec::new(),
            values: vec![2.5],
        })
    );
    deny!(
        "AdapterConfig/Apply",
        adapter_config.apply(commit(
            "matrix-apply",
            before_effective.config_revision,
            candidate,
        ))
    );
    deny!(
        "AdapterConfig/Rollback",
        adapter_config.rollback(commit(
            "matrix-rollback",
            before_effective.config_revision,
            ""
        ))
    );
    deny!(
        "AdapterConfig/Probe",
        adapter_config.probe(p::ConfigDocument {
            toml: candidate.to_owned(),
        })
    );

    let after_effective = adapter_config
        .effective(empty)
        .await
        .expect("有效配置")
        .into_inner();
    assert_eq!(
        after_effective, before_effective,
        "匿名拒绝不得改变有效配置或代次"
    );
    let after_transactions = adapter_config
        .transactions(empty)
        .await
        .expect("配置事务")
        .into_inner();
    assert_eq!(
        after_transactions, before_transactions,
        "匿名拒绝不得写配置账本"
    );
    let after_config = configuration
        .get_config(empty)
        .await
        .expect("旧有效配置")
        .into_inner();
    assert_eq!(
        after_config, before_config,
        "匿名拒绝不得改变旧配置入口视图"
    );
    let after_audit = writer.list_audit(empty).await.expect("写审计").into_inner();
    assert!(before_audit.entries.is_empty(), "基线不应已有写审计");
    assert!(after_audit.entries.is_empty(), "匿名拒绝不得产生写审计");
    assert_eq!(after_audit, before_audit, "匿名拒绝不得改变写审计");
    let after_session = session
        .get_session(empty)
        .await
        .expect("会话状态")
        .into_inner();
    assert_eq!(
        after_session, before_session,
        "匿名拒绝不得连接、断开或改采集"
    );
    assert_eq!(
        harness.trace.lock().expect("命令记录").len(),
        before_commands,
        "匿名请求不得下发任何设备命令"
    );
    let memory = session
        .read_memory(interactive(
            p::ReadRequest {
                address: "0x1000".into(),
                len: 2,
            },
            &interaction_token,
        ))
        .await
        .expect("授权读回")
        .into_inner();
    assert_eq!(memory.data_hex, "07 08", "匿名拒绝不得写入设备");

    interaction
        .release(interactive(empty, &interaction_token))
        .await
        .expect("释放交互租约");
    harness.stop().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timed_out_human_takeover_keeps_active_ops_blocked_while_health_and_audit_remain_available()
{
    use std::time::Duration;

    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x1000, &[0x10, 0x20]);
    let (harness, paused, release) = start_paused(ecu, "timed-out-takeover-recovery").await;
    let mut clients = connect_clients(&harness.url).await;
    let mut cli_interaction =
        p::interaction_client::InteractionClient::connect(harness.url.clone())
            .await
            .expect("连接 CLI 交互");
    let mut human_interaction =
        p::interaction_client::InteractionClient::connect(harness.url.clone())
            .await
            .expect("连接人工交互");
    let cli_grant = cli_interaction
        .acquire(actor("cli"))
        .await
        .expect("申请交互会话")
        .into_inner();
    let lease = clients
        .lease_a
        .acquire(interactive(actor("cli"), &cli_grant.token))
        .await
        .expect("申请同主写权")
        .into_inner();
    let before_audit = clients
        .writer
        .list_audit(Request::new(p::Empty {}))
        .await
        .expect("读取基线写审计")
        .into_inner();
    let mut calibration = CalibrationClient::connect(harness.url.clone())
        .await
        .expect("连接批写");

    let batch_token = cli_grant.token.clone();
    let lease_token = lease.token.clone();
    let batch_task = tokio::spawn(async move {
        calibration
            .write_batch(batch_request(
                vec![raw_write("0x1000", "aa bb")],
                &batch_token,
                &lease_token,
                23,
            ))
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), paused)
        .await
        .expect("等待首个 Download 超时")
        .expect("模拟 ECU 应暂停在首个 Download");
    let expected_downloads = vec![(0x1000, vec![0xaa, 0xbb])];
    assert_eq!(
        downloads(&harness.trace),
        expected_downloads,
        "设备停顿时应只出现首个 Download"
    );

    let mut takeover_request = Request::new(actor("human"));
    takeover_request.set_timeout(Duration::from_millis(250));
    let takeover_task =
        tokio::spawn(async move { human_interaction.take_over(takeover_request).await });

    let pending_path = harness.dir.join("takeover.pending");
    let (pending, pending_text) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(&pending_path)
                && text.ends_with('\n')
                && text.ends_with('\n')
                && let Ok(record) = serde_json::from_str::<serde_json::Value>(&text)
                && record
                    .get("operations")
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(|operations| {
                        operations.values().any(|operation| {
                            operation.get("method").and_then(serde_json::Value::as_str)
                                == Some("/openape.v1.Calibration/WriteBatch")
                                && operation
                                    .get("transaction")
                                    .and_then(serde_json::Value::as_str)
                                    .is_some_and(|transaction| !transaction.is_empty())
                        })
                    })
            {
                break (record, text);
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("等待 takeover.pending 含在途批写超时");

    let timed_out = tokio::time::timeout(Duration::from_secs(5), takeover_task)
        .await
        .expect("人工接管超时返回")
        .expect("人工接管任务")
        .expect_err("设备无响应时接管必须超时");
    assert!(
        timed_out.code() == Code::DeadlineExceeded
            || (timed_out.code() == Code::Cancelled
                && timed_out.message().to_lowercase().contains("timeout")),
        "{timed_out:?}"
    );
    assert!(pending_path.exists(), "接管超时后必须保留 takeover.pending");
    assert!(
        !harness.dir.join("takeover.jsonl").exists(),
        "未完成接管不得生成 takeover.jsonl"
    );
    let operations = pending["operations"]
        .as_object()
        .expect("takeover.pending operations");
    assert_eq!(operations.len(), 1, "接管登记应只含在途批写");
    let operation = operations.values().next().expect("在途批写登记");
    assert_eq!(
        operation["outcome"].as_str(),
        Some("unknown"),
        "接管登记应保留未知结果"
    );
    let transaction = operation["transaction"]
        .as_str()
        .expect("takeover.pending transaction");
    assert!(!transaction.is_empty(), "接管登记应记录真实事务号");

    let read_denied = clients
        .reader
        .read_memory(interactive(
            p::ReadRequest {
                address: "0x1000".into(),
                len: 2,
            },
            &cli_grant.token,
        ))
        .await
        .expect_err("接管超时后主动读必须被阻断");
    assert_eq!(read_denied.code(), Code::FailedPrecondition);
    let write_denied = clients
        .calibration_a
        .write_batch(batch_request(
            vec![raw_write("0x1000", "cc dd")],
            &cli_grant.token,
            &lease.token,
            24,
        ))
        .await
        .expect_err("接管超时后主动写必须被阻断");
    assert_eq!(write_denied.code(), Code::FailedPrecondition);
    let heartbeat_denied = cli_interaction
        .heartbeat(interactive(p::Empty {}, &cli_grant.token))
        .await
        .expect_err("接管超时后旧会话心跳必须被阻断");
    assert_eq!(heartbeat_denied.code(), Code::FailedPrecondition);

    let health = tokio::time::timeout(
        Duration::from_secs(2),
        clients.reader.health(Request::new(p::Empty {})),
    )
    .await
    .expect("健康查询不得等待停滞设备")
    .expect("设备停顿时健康查询应可用")
    .into_inner();
    assert!(health.ok, "健康状态应正常");
    let audit = tokio::time::timeout(
        Duration::from_secs(2),
        clients.writer.list_audit(Request::new(p::Empty {})),
    )
    .await
    .expect("审计查询不得等待停滞设备")
    .expect("设备停顿时审计查询应可用")
    .into_inner();
    assert_eq!(audit, before_audit, "未成功写入不得新增写审计");
    assert_eq!(
        downloads(&harness.trace),
        expected_downloads,
        "阻断请求不得新增设备下载"
    );

    let failed_receipt = tokio::time::timeout(Duration::from_secs(5), batch_task)
        .await
        .expect("等待设备无响应批写失败超时")
        .expect("批写任务")
        .expect("无响应设备的批写应返回结构化失败");
    let failed_receipt = failed_receipt.into_inner();
    assert!(!failed_receipt.committed, "设备无响应批写不得提交");
    assert!(
        !failed_receipt.failure.is_empty(),
        "设备无响应批写必须给出失败原因"
    );
    assert_eq!(
        std::fs::read_to_string(&pending_path).expect("读取待核查记录"),
        pending_text,
        "在途批写迟到完成后待核查记录必须保持原样"
    );
    assert!(
        !harness.dir.join("takeover.jsonl").exists(),
        "迟到完成不得归档接管"
    );
    let read_still_denied = clients
        .reader
        .read_memory(interactive(
            p::ReadRequest {
                address: "0x1000".into(),
                len: 2,
            },
            &cli_grant.token,
        ))
        .await
        .expect_err("迟到完成后主动操作仍必须被阻断");
    assert_eq!(read_still_denied.code(), Code::FailedPrecondition);
    assert_eq!(
        downloads(&harness.trace),
        expected_downloads,
        "迟到完成与拒绝均不得新增设备下载"
    );
    harness.stop().await;
    drop(release);
}
