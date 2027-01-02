use super::*;

#[tokio::test]
async fn checked_batch_rejects_missing_or_malformed_original_baselines_before_forwarding() {
    use proto::checked_calibration_server::CheckedCalibration;
    let service = OpenApeService::new(Arc::new(AppState::idle(Arc::new(Metrics::new()))));
    let write = |symbol: &str, len: u32, data_hex: &str, value: Option<f64>| proto::WriteRequest {
        symbol: symbol.to_owned(),
        address: "0x1000".to_owned(),
        len,
        data_hex: data_hex.to_owned(),
        value,
        ..Default::default()
    };
    let cases = [
        (
            "原始字节数量不一致",
            vec![write("engine.speed_limit", 1, "01", None)],
            Vec::new(),
        ),
        ("空符号", vec![write("", 1, "01", None)], vec![vec![0]]),
        (
            "携带旧物理值",
            vec![write("engine.speed_limit", 1, "01", Some(1.0))],
            vec![vec![0]],
        ),
        (
            "零字节原值",
            vec![write("engine.speed_limit", 0, "", None)],
            vec![vec![]],
        ),
        (
            "声明长度与原值不一致",
            vec![write("engine.speed_limit", 2, "0000", None)],
            vec![vec![0]],
        ),
    ];
    for (label, writes, originals) in cases {
        let request = Request::new(proto::CheckedBatch {
            writes,
            originals,
            ..Default::default()
        });
        let err = CheckedCalibration::write_batch(&service, request)
            .await
            .expect_err(label);
        assert_preflight_rejected(err, tonic::Code::InvalidArgument, "缺少标定目标或原始字节");
    }
}

#[tokio::test]
async fn checked_batch_rejects_instance_or_revision_drift_before_context() {
    use proto::checked_calibration_server::CheckedCalibration;
    let state = AppState::idle(Arc::new(Metrics::new()));
    let instance = state.sources.instance().to_string();
    let revision = state.config_tx.lock().await.gate.revision().get();
    let service = OpenApeService::new(Arc::new(state));
    let drifted_instance = format!("{instance}-drift");
    for (instance, revision) in [(drifted_instance, revision), (instance, revision + 1)] {
        let mut request = Request::new(proto::CheckedBatch {
            instance,
            revision,
            originals: vec![vec![0]],
            writes: vec![write_request("engine.speed_limit", "0x1000", 1, "01")],
            ..Default::default()
        });
        request
            .metadata_mut()
            .insert("x-openape-lease", "00".repeat(32).parse().unwrap());
        let err = CheckedCalibration::write_batch(&service, request)
            .await
            .expect_err("实例或配置代次漂移必须拒绝");
        assert_preflight_rejected(err, tonic::Code::Aborted, "配置或实例已变化");
    }
}

#[tokio::test]
async fn checked_batch_rejects_epoch_or_mode_drift_before_device_read() {
    use proto::checked_calibration_server::CheckedCalibration;

    for epoch_changed in [true, false] {
        let bus = Arc::new(ScriptedBus::new([connect_response()]));
        let (dir, context, state, service, mut request) =
            checked_fixture(variable("engine.speed_limit", 0x1000), bus.clone()).await;
        if epoch_changed {
            request.get_mut().epoch += 1;
        } else {
            request.get_mut().mode = "elf_only".to_owned();
        }
        let sent_before = bus.sent();
        let outcome = CheckedCalibration::write_batch(&service, request).await;
        drop(service);
        drop(state);
        drop(context);
        std::fs::remove_dir_all(&dir).expect("清理测试目录");
        let err = outcome.expect_err("连接代次或工程模式漂移必须在设备读取前拒绝");
        assert_preflight_rejected(err, tonic::Code::Aborted, "连接代次或工程模式已变化");
        assert_eq!(bus.sent(), sent_before, "拒绝路径不得读取设备");
    }
}

struct ScriptedBus {
    replies: std::sync::Mutex<std::collections::VecDeque<openape_bus::CanFrame>>,
    sent: std::sync::Mutex<Vec<Vec<u8>>>,
}

impl ScriptedBus {
    fn new(replies: impl IntoIterator<Item = openape_xcp_proto::Response>) -> Self {
        Self {
            replies: std::sync::Mutex::new(
                replies
                    .into_iter()
                    .map(|response| {
                        openape_bus::CanFrame::new(
                            openape_bus::CanId::standard_const(0x601),
                            response.encode(),
                        )
                        .expect("响应帧合法")
                    })
                    .collect(),
            ),
            sent: std::sync::Mutex::default(),
        }
    }

    fn sent(&self) -> usize {
        self.sent.lock().expect("已发请求").len()
    }
}

#[async_trait::async_trait]
impl openape_bus::Bus for ScriptedBus {
    fn backend(&self) -> &'static str {
        "scripted"
    }

    fn channel(&self) -> &str {
        "test0"
    }

    fn capabilities(&self) -> openape_bus::BusCapabilities {
        openape_bus::BusCapabilities::CLASSIC_SOFT_TIMESTAMP
    }

    async fn send(&self, frame: openape_bus::CanFrame) -> Result<(), openape_bus::BusError> {
        self.sent
            .lock()
            .expect("已发请求")
            .push(frame.data.to_vec());
        Ok(())
    }

    async fn recv(
        &self,
        _timeout: std::time::Duration,
    ) -> Result<openape_bus::CanFrame, openape_bus::BusError> {
        self.replies
            .lock()
            .expect("锁未中毒")
            .pop_front()
            .ok_or(openape_bus::BusError::Closed)
    }
}

fn ok_response(payload: Vec<u8>) -> openape_xcp_proto::Response {
    openape_xcp_proto::Response::Ok { payload }
}

fn connect_response() -> openape_xcp_proto::Response {
    ok_response(vec![0x05, 0x00, 8, 8, 0, 1, 1])
}

fn harness_dir(prefix: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!(
        "openape-{prefix}-{}-{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&dir).expect("创建测试目录");
    dir
}

async fn checked_fixture(
    target: Variable,
    bus: Arc<ScriptedBus>,
) -> (
    std::path::PathBuf,
    WriteContext,
    Arc<AppState>,
    OpenApeService,
    Request<proto::CheckedBatch>,
) {
    let dir = harness_dir("checked-batch");
    let mut session =
        openape_session::Session::open_with_bus(openape_session::SessionConfig::new("test0"), bus)
            .expect("创建模拟会话");
    session.connect(0).await.expect("模拟建链");
    let mut state = AppState::idle(Arc::new(Metrics::new()));
    let _ = state.bind_state_dir(&dir).expect("绑定写事务状态目录");
    let context = WriteContext::open(&dir, "test", SourceMode::WithA2l).expect("创建写上下文");
    let mut state = state
        .with_tree(
            VariableTree::new(vec![target]).expect("合法变量树"),
            SourceMode::WithA2l,
        )
        .with_write_context(context.clone());
    state.link.get_mut().session = Some(tokio::sync::Mutex::new(session));
    let instance = state.sources.instance().to_string();
    let revision = state.config_tx.lock().await.gate.revision().get();
    let epoch = state.link.get_mut().events().metadata().epoch().get();
    let token = {
        let mut book = state.leases.lock().await;
        book.acquire(
            openape_session::Actor::new(openape_session::ActorKind::Human, "test")
                .expect("合法主体"),
            std::time::Instant::now(),
        )
        .expect("取得写权")
        .token()
        .to_wire()
    };
    let state = Arc::new(state);
    let service = OpenApeService::new(state.clone());
    let mut request = Request::new(proto::CheckedBatch {
        instance,
        revision,
        epoch,
        mode: "with_a2l".to_owned(),
        originals: vec![vec![0]],
        writes: vec![write_request("engine.speed_limit", "0x1000", 1, "01")],
        ..Default::default()
    });
    request
        .metadata_mut()
        .insert("x-openape-lease", token.parse().expect("租约元数据"));
    (dir, context, state, service, request)
}

#[tokio::test]
async fn checked_batch_rejects_target_length_mismatch_and_unchanged_value_before_read() {
    use proto::checked_calibration_server::CheckedCalibration;

    for (dims, data_hex, label) in [
        (2_u32, "01", "目标长度与原值长度不符"),
        (1_u32, "00", "写入原值未变化"),
    ] {
        let bus = Arc::new(ScriptedBus::new([connect_response()]));
        let target = variable("engine.speed_limit", 0x1000)
            .with_dims(vec![dims])
            .expect("目标维度合法");
        let (dir, context, state, service, mut request) =
            checked_fixture(target, bus.clone()).await;
        request.get_mut().writes[0].data_hex = data_hex.to_owned();
        let sent_before = bus.sent();
        let outcome = CheckedCalibration::write_batch(&service, request).await;
        drop(service);
        drop(state);
        drop(context);
        std::fs::remove_dir_all(&dir).expect("清理测试目录");

        let err = outcome.expect_err(label);
        assert_preflight_rejected(
            err,
            tonic::Code::InvalidArgument,
            "只读、未变化或目标长度不符",
        );
        assert_eq!(bus.sent(), sent_before, "预检拒绝不得读写设备");
    }
}

#[tokio::test]
async fn checked_batch_journal_records_commitment_and_success_has_no_diagnostic() {
    use proto::checked_calibration_server::CheckedCalibration;

    for committed in [true, false] {
        let replies = if committed {
            vec![
                connect_response(),
                ok_response(vec![0]),
                ok_response(vec![0]),
                ok_response(Vec::new()),
                ok_response(Vec::new()),
                ok_response(vec![1]),
                ok_response(vec![1]),
            ]
        } else {
            vec![
                connect_response(),
                ok_response(vec![0]),
                openape_xcp_proto::Response::Err { code: 0x22 },
            ]
        };
        let count = replies.len();
        let bus = Arc::new(ScriptedBus::new(replies));
        let (dir, context, state, service, request) =
            checked_fixture(variable("engine.speed_limit", 0x1000), bus.clone()).await;
        let outcome = CheckedCalibration::write_batch(&service, request).await;
        drop(service);
        drop(state);
        drop(context);
        let journal = std::fs::read_to_string(dir.join("write-tx.jsonl")).ok();
        std::fs::remove_dir_all(&dir).expect("清理测试目录");

        let response = outcome.expect("批写应返回终态回执");
        assert_eq!(response.get_ref().committed, committed);
        assert_eq!(bus.sent(), count);
        assert!(bus.replies.lock().expect("应答队列").is_empty());
        if committed {
            assert!(
                response
                    .metadata()
                    .get(openape_diag::DIAGNOSTIC_CODE_HEADER)
                    .is_none(),
                "成功回执不得携带失败诊断"
            );
        }
        let records: Vec<serde_json::Value> = journal
            .expect("读写事务账本")
            .lines()
            .map(|line| serde_json::from_str(line).expect("合法账本记录"))
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["kind"], "intent");
        assert_eq!(records[1]["kind"], "result");
        let transaction = records[0]["tx_id"].as_str().expect("事务号");
        assert!(!transaction.is_empty());
        assert_eq!(records[1]["tx_id"], transaction);
        assert_eq!(
            metadata_text(response.metadata(), proto::TRANSACTION_HEADER),
            Some(transaction)
        );
        assert_eq!(
            records[0]["items"],
            serde_json::json!([{
                "symbol": "engine.speed_limit", "address": 0x1000, "len": 1
            }])
        );
        assert_eq!(records[1]["committed"], committed);
    }
}

#[tokio::test]
async fn plain_batch_accepts_omitted_length_for_target() {
    use proto::calibration_server::Calibration as _;

    let dir = harness_dir("plain-batch");
    let context = WriteContext::open(&dir, "test", SourceMode::WithA2l).expect("创建写上下文");
    let state = AppState::idle(Arc::new(Metrics::new()))
        .with_tree(
            VariableTree::new(vec![variable("engine.speed_limit", 0x1000)]).expect("合法变量树"),
            SourceMode::WithA2l,
        )
        .with_write_context(context);
    let service = OpenApeService::new(Arc::new(state));
    let err = service
        .write_batch(batch_request(
            vec![write_request("engine.speed_limit", "0x1000", 0, "00")],
            None,
        ))
        .await
        .expect_err("未声明长度应通过目标预检，在独占链路前拒绝");
    drop(service);
    std::fs::remove_dir_all(&dir).expect("清理测试目录");

    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert!(err.message().contains("没有接管通道"), "{}", err.message());
}

#[tokio::test]
async fn final_read_failure_reports_only_verified_restoration() {
    use proto::checked_calibration_server::CheckedCalibration;
    for restored in [true, false] {
        let mut replies = vec![
            connect_response(),
            ok_response(vec![0]),                            // 服务核对基线
            ok_response(vec![0]),                            // 会话写前复核
            ok_response(Vec::new()),                         // 定位
            ok_response(Vec::new()),                         // 写入
            ok_response(vec![1]),                            // 协议层验读
            openape_xcp_proto::Response::Err { code: 0x22 }, // 会话终读失败
            ok_response(vec![1]),                            // 补偿前确认设备已变更
            ok_response(Vec::new()),                         // 重新定位
            ok_response(Vec::new()),                         // 写回原值
            ok_response(vec![0]),                            // 协议层验读
        ];
        replies.push(ok_response(vec![u8::from(!restored)]));
        let bus = Arc::new(ScriptedBus::new(replies));
        let (dir, context, state, service, request) =
            checked_fixture(variable("engine.speed_limit", 0x1000), bus.clone()).await;
        let outcome = CheckedCalibration::write_batch(&service, request).await;
        drop(service);
        drop(state);
        drop(context);
        let journal = std::fs::read_to_string(dir.join("write-tx.jsonl"));
        std::fs::remove_dir_all(&dir).expect("清理目录");
        let response = outcome.expect("批写终态");
        assert!(!response.get_ref().committed);
        assert_eq!(response.get_ref().unrestored.is_empty(), restored);
        let recovery = response
            .metadata()
            .get_bin(proto::RECOVERY_HEADER)
            .map(|header| header.to_bytes().expect("恢复回执"));
        assert_eq!(recovery.as_deref(), restored.then_some([0u8, 1].as_slice()));
        let record: serde_json::Value =
            serde_json::from_str(journal.expect("事务账本").lines().last().expect("结果行"))
                .expect("解析结果");
        assert_eq!(record["kind"], "result");
        assert_eq!(record["committed"], false);
        assert_eq!(
            record["unrestored"]
                .as_array()
                .expect("未恢复列表")
                .is_empty(),
            restored
        );
        let sent = bus.sent.lock().expect("设备请求");
        assert_eq!(sent.len(), 12);
        assert_eq!(&sent[4][..3], &[0xf0, 1, 1]);
        assert_eq!(&sent[9][..3], &[0xf0, 1, 0]);
    }
}
