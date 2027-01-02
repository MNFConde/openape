//! 服务协议回归。
use super::*;
mod channel_discovery_tests {
    use super::*;
    use proto::session_server::Session as _;

    #[tokio::test]
    async fn zlg_reports_unavailable_discovery_without_opening_hardware() -> Result<(), Status> {
        let mut state = AppState::idle(Arc::new(Metrics::new()));
        state.backend = Backend::Zlg;
        let response = OpenApeService::new(Arc::new(state))
            .list_channels(Request::new(proto::Empty {}))
            .await?;
        assert_eq!(
            response
                .metadata()
                .get("openape-enumeration")
                .and_then(|v| v.to_str().ok()),
            Some("unsupported")
        );
        assert!(response.get_ref().channels.is_empty());
        Ok(())
    }
}

mod diagnostic_status_tests {
    use openape_diag::{Diagnostic, Domain, ExecutionState, FaultCode, RecoveryState, Severity};
    use proto::calibration_server::Calibration as _;

    use super::*;

    fn fault_with_diagnostics() -> Fault {
        let inner = Fault::new(
            FaultCode::from_const(Domain::Bus, 1),
            Severity::Error,
            "socket 已关闭",
        )
        .with_context("channel", "vcan0");
        Fault::new(
            FaultCode::from_const(Domain::Session, 15),
            Severity::Error,
            "写入值超出量程",
        )
        .with_context("symbol", "engine.speed_limit")
        .with_context("field", "map[2][3]")
        .with_context("expected", "0..=100")
        .with_context("actual", "150")
        .with_context("location", "12:4")
        .with_hint("按 A2L 的 min/max 调整写入值")
        .with_cause(inner)
    }

    fn variable(symbol: &str, address: u32) -> Variable {
        let symbol = Symbol::new(symbol).expect("合法符号");
        Variable::new(
            symbol,
            Address::new(address),
            openape_cal_core::ElemType::U8,
        )
        .with_dims(vec![1])
        .expect("合法维度")
    }

    fn write_request(symbol: &str, address: &str, len: u32, data_hex: &str) -> proto::WriteRequest {
        proto::WriteRequest {
            symbol: symbol.to_owned(),
            address: address.to_owned(),
            len,
            data_hex: data_hex.to_owned(),
            ..Default::default()
        }
    }

    fn batch_request(
        writes: Vec<proto::WriteRequest>,
        correlation: Option<&str>,
    ) -> Request<proto::BatchWriteRequest> {
        let mut request = Request::new(proto::BatchWriteRequest { writes });
        request.metadata_mut().insert(
            "x-openape-lease",
            "00".repeat(32).parse().expect("测试写权令牌格式合法"),
        );
        if let Some(correlation) = correlation {
            request.metadata_mut().insert(
                proto::CORRELATION_HEADER,
                correlation.parse().expect("测试核查码头合法"),
            );
        }
        request
    }

    fn loaded_variables(
        valid: bool,
        tree: Option<VariableTree>,
        a2l_tree: Option<VariableTree>,
    ) -> openape_assembly::LoadedVariables {
        openape_assembly::LoadedVariables {
            project: Default::default(),
            valid,
            list: Default::default(),
            tree,
            a2l_tree,
            mode: SourceMode::WithA2l,
        }
    }

    fn assert_preflight_rejected(status: Status, code: tonic::Code, message: &str) {
        assert_eq!(status.code(), code);
        assert_eq!(status.message(), message);
        assert_eq!(
            metadata_text(status.metadata(), openape_diag::DIAGNOSTIC_EXECUTION_HEADER),
            Some("rejected")
        );
        assert_eq!(
            metadata_text(status.metadata(), openape_diag::DIAGNOSTIC_RECOVERY_HEADER),
            Some("not_required")
        );
        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.code().get(), 4033);
        assert_eq!(decoded.execution(), ExecutionState::Rejected);
        assert_eq!(decoded.recovery(), RecoveryState::NotRequired);
        assert_eq!(decoded.retry().kind(), "after_condition");
        assert!(!decoded.auto_retry_allowed());
        assert_eq!(decoded.target().map(Target::id), Some("write_batch"));
        assert_eq!(decoded.message(), message);
    }

    #[tokio::test]
    async fn ambiguous_correlation_and_missing_approval_bytes_are_preflight_rejections() {
        use proto::checked_calibration_server::CheckedCalibration;
        let service = OpenApeService::new(Arc::new(AppState::idle(Arc::new(Metrics::new()))));
        let code = "00112233445566778899aAbBcCdDeEfF";
        let mut req = Request::new(proto::CheckedBatch::default());
        for reason in ["缺少标定目标或原始字节", "批次核查码无效"] {
            req.metadata_mut()
                .append(proto::CORRELATION_HEADER, code.parse().unwrap());
            let mut copy = Request::new(req.get_ref().clone());
            *copy.metadata_mut() = req.metadata().clone();
            let err = CheckedCalibration::write_batch(&service, copy)
                .await
                .unwrap_err();
            assert_preflight_rejected(err, tonic::Code::InvalidArgument, reason);
        }
    }

    mod checked_batch;

    #[tokio::test]
    async fn write_batch_request_rejections_before_spawn_are_structured() {
        let idle = || AppState::idle(Arc::new(Metrics::new()));
        let service = OpenApeService::new(Arc::new(idle()));
        let write = || write_request("", "0x1000", 1, "00");

        let invalid_reference = service
            .write_batch(batch_request(vec![write()], Some("badhex")))
            .await
            .expect_err("无效核查码必须在写前拒绝");
        assert_preflight_rejected(
            invalid_reference,
            tonic::Code::InvalidArgument,
            "批次核查码无效",
        );

        let empty = service
            .write_batch(batch_request(Vec::new(), None))
            .await
            .expect_err("空批次必须在写前拒绝");
        assert_preflight_rejected(
            empty,
            tonic::Code::InvalidArgument,
            "批次须包含 1 至 256 项",
        );

        let oversized = service
            .write_batch(batch_request(vec![write(); 257], None))
            .await
            .expect_err("超限批次必须在写前拒绝");
        assert_preflight_rejected(
            oversized,
            tonic::Code::InvalidArgument,
            "批次须包含 1 至 256 项",
        );

        let maximum = service
            .write_batch(batch_request(vec![write(); 256], None))
            .await
            .expect_err("满额批次应进入后续写前校验");
        assert_preflight_rejected(maximum, tonic::Code::FailedPrecondition, "没有审计上下文");

        let mut invalid_project = idle();
        invalid_project.project =
            tokio::sync::RwLock::new(Some(loaded_variables(false, None, None)));
        let invalid_project = OpenApeService::new(Arc::new(invalid_project))
            .write_batch(batch_request(vec![write()], None))
            .await
            .expect_err("无效工程必须在写前拒绝");
        assert_preflight_rejected(
            invalid_project,
            tonic::Code::FailedPrecondition,
            "工程校验失败",
        );

        let missing_context = service
            .write_batch(batch_request(vec![write()], None))
            .await
            .expect_err("缺少审计上下文必须在写前拒绝");
        assert_preflight_rejected(
            missing_context,
            tonic::Code::FailedPrecondition,
            "没有审计上下文",
        );
    }

    mod write_span;

    #[tokio::test]
    async fn write_batch_target_rejections_before_exclusive_link_are_structured() {
        static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "openape-write-preflight-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建写前校验测试目录");
        let context =
            WriteContext::open(&dir, "test", SourceMode::WithA2l).expect("创建写前校验上下文");

        let semantic =
            VariableTree::new(vec![variable("engine.speed_limit", 0x1000)]).expect("合法语义树");
        let primary =
            VariableTree::new(vec![variable("engine.limit", 0x2000)]).expect("合法主工程树");
        let mut missing_primary =
            AppState::idle(Arc::new(Metrics::new())).with_write_context(context.clone());
        missing_primary.project =
            tokio::sync::RwLock::new(Some(loaded_variables(true, Some(primary), Some(semantic))));
        let missing_primary = OpenApeService::new(Arc::new(missing_primary))
            .write_batch(batch_request(
                vec![write_request("engine.speed_limit", "0x1000", 1, "00")],
                None,
            ))
            .await
            .expect_err("主工程缺少目标必须在写前拒绝");
        assert_preflight_rejected(
            missing_primary,
            tonic::Code::InvalidArgument,
            "主工程缺少目标",
        );

        let primary =
            VariableTree::new(vec![variable("engine.speed_limit", 0x1000)]).expect("合法主工程树");
        let semantic =
            VariableTree::new(vec![variable("engine.speed_limit", 0x2000)]).expect("合法语义树");
        let mut conflict =
            AppState::idle(Arc::new(Metrics::new())).with_write_context(context.clone());
        conflict.project =
            tokio::sync::RwLock::new(Some(loaded_variables(true, Some(primary), Some(semantic))));
        let conflict = OpenApeService::new(Arc::new(conflict))
            .write_batch(batch_request(
                vec![write_request("engine.speed_limit", "0x1000", 1, "00")],
                None,
            ))
            .await
            .expect_err("目标布局冲突必须在写前拒绝");
        assert_preflight_rejected(
            conflict,
            tonic::Code::FailedPrecondition,
            "标定目标布局冲突",
        );

        let tree =
            VariableTree::new(vec![variable("engine.speed_limit", 0x1000)]).expect("合法变量树");
        let mismatch = OpenApeService::new(Arc::new(
            AppState::idle(Arc::new(Metrics::new()))
                .with_tree(tree, SourceMode::WithA2l)
                .with_write_context(context),
        ));
        for (address, len) in [("0x2000", 1), ("0x1000", 2)] {
            let status = mismatch
                .write_batch(batch_request(
                    vec![write_request("engine.speed_limit", address, len, "00")],
                    None,
                ))
                .await
                .expect_err("地址或长度不一致必须在写前拒绝");
            assert_preflight_rejected(
                status,
                tonic::Code::InvalidArgument,
                "地址或长度与目标不一致",
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn metadata_text<'a>(metadata: &'a tonic::metadata::MetadataMap, key: &str) -> Option<&'a str> {
        metadata.get(key).and_then(|value| value.to_str().ok())
    }

    fn status_diagnostic(status: &Status) -> Diagnostic {
        let metadata = status.metadata();
        let payload = metadata
            .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
            .and_then(|value| value.to_bytes().ok());
        openape_diag::decode_diagnostic(status.message(), payload.as_deref(), |key| {
            metadata.get(key)?.to_str().ok()
        })
        .expect("严格解码应得到完整诊断")
    }

    fn response_diagnostic(response: &Response<proto::BatchWriteResult>) -> Diagnostic {
        let metadata = response.metadata();
        let payload = metadata
            .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
            .and_then(|value| value.to_bytes().ok());
        openape_diag::decode_diagnostic("", payload.as_deref(), |key| {
            metadata.get(key)?.to_str().ok()
        })
        .expect("严格解码应得到完整诊断")
    }

    fn payload_bytes(metadata: &tonic::metadata::MetadataMap) -> Vec<u8> {
        metadata
            .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
            .expect("应附带结构化诊断元数据")
            .to_bytes()
            .expect("原始字节")
            .to_vec()
    }

    #[test]
    fn range_fault_encodes_shared_rejection_and_round_trips() {
        let fault = fault_with_diagnostics().with_context("physical", "150");
        let status = to_status(fault);

        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        assert!(status.message().contains("[4015] 写入值超出量程"));
        assert!(status.message().contains("按 A2L 的 min/max 调整写入值"));
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-code"),
            Some("4015")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-severity"),
            Some("error")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-execution"),
            Some("rejected")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-recovery"),
            Some("not_required")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-retry"),
            Some("after_condition")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-detail-level"),
            Some("summary")
        );

        let payload = payload_bytes(status.metadata());
        assert!(payload.len() <= openape_diag::MAX_DIAGNOSTIC_WIRE_BYTES);

        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.code().get(), 4015);
        assert_eq!(decoded.execution(), ExecutionState::Rejected);
        assert_eq!(decoded.recovery(), RecoveryState::NotRequired);
        assert_eq!(decoded.retry().kind(), "after_condition");
        assert!(!decoded.auto_retry_allowed());
        assert_eq!(
            decoded.target().map(|target| target.id()),
            Some("engine.speed_limit")
        );
        assert_eq!(
            decoded.target().and_then(|target| target.field()),
            Some("map[2][3]")
        );
        assert_eq!(
            decoded
                .target()
                .and_then(|target| target.source())
                .map(|source| (source.line, source.column)),
            Some((12, 4))
        );
        assert_eq!(
            decoded.expected().map(ToString::to_string).as_deref(),
            Some("0..=100")
        );
        assert_eq!(
            decoded.actual().map(ToString::to_string).as_deref(),
            Some("150")
        );
        assert_eq!(
            decoded.causes()[0].code(),
            Some(FaultCode::from_const(Domain::Bus, 1))
        );
        assert_eq!(decoded.detail("physical"), Some("150"));
        assert_eq!(decoded.detail("location"), Some("12:4"));
        assert!(
            decoded
                .suggestions()
                .iter()
                .any(|suggestion| suggestion.contains("min/max"))
        );
    }

    #[test]
    fn range_fault_uses_physical_as_actual_without_inventing_numeric_bounds() {
        let fault = Fault::new(
            FaultCode::from_const(Domain::Session, 15),
            Severity::Error,
            "engine.speed_limit 第 1 个值 150 越界",
        )
        .with_context("symbol", "engine.speed_limit")
        .with_context("field", "map[2][3]")
        .with_context("physical", "150")
        .with_context("token", "private-token");
        let status = to_status(fault);
        let payload = payload_bytes(status.metadata());
        assert!(!String::from_utf8_lossy(&payload).contains("private-token"));

        let decoded = status_diagnostic(&status);
        assert_eq!(
            decoded.target().map(|target| target.id()),
            Some("engine.speed_limit")
        );
        assert_eq!(
            decoded.target().and_then(|target| target.field()),
            Some("map[2][3]")
        );
        assert_eq!(
            decoded.expected().map(ToString::to_string).as_deref(),
            Some("对象定义的有效范围")
        );
        assert_eq!(
            decoded.actual().map(ToString::to_string).as_deref(),
            Some("150")
        );
        assert_eq!(decoded.detail("physical"), Some("150"));
        assert_eq!(decoded.detail("token"), None);
        assert_eq!(decoded.execution(), ExecutionState::Rejected);
        assert_eq!(decoded.recovery(), RecoveryState::NotRequired);
        assert_eq!(decoded.retry().kind(), "after_condition");
        assert!(!decoded.auto_retry_allowed());
    }

    #[test]
    fn timeout_fault_marks_unknown_result_and_closes_automatic_retry() {
        let fault = Fault::new(
            FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::TIMEOUT),
            Severity::Error,
            "等待从站响应超时（200 ms，结果未确认，未自动重发）",
        )
        .with_context("command", "0x04")
        .with_context("token", "private-token")
        .with_hint("先查状态或读回确认从站实际结果，禁止直接重放该命令");
        let status = to_status(fault);
        let payload = payload_bytes(status.metadata());
        assert!(!String::from_utf8_lossy(&payload).contains("private-token"));

        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.code().get(), 2001);
        assert_eq!(decoded.execution(), ExecutionState::Unknown);
        assert_eq!(decoded.recovery(), RecoveryState::Unknown);
        assert_eq!(decoded.retry().kind(), "after_verification");
        assert!(!decoded.auto_retry_allowed());
        assert_eq!(decoded.target().map(|target| target.id()), Some("xcp"));
        assert_eq!(
            decoded.target().and_then(|target| target.field()),
            Some("0x04")
        );
        assert_eq!(decoded.detail("command"), Some("0x04"));
        assert_eq!(decoded.detail("token"), None);
    }

    #[test]
    fn private_text_is_removed_from_status_and_payload() {
        let fault = Fault::new(SESSION_RANGE_CODE, Severity::Error, "拒绝 token=secret123")
            .with_hint("检查 C:\\private\\state")
            .with_context("token", "secret123")
            .with_context("actual", "secret123")
            .with_context("field", "values[0]")
            .with_context("symbol", "gain");
        let status = to_status(fault);
        let bytes = payload_bytes(status.metadata());
        for text in [status.message(), std::str::from_utf8(&bytes).unwrap()] {
            assert!(!text.contains("secret123") && !text.contains("private"));
        }
        assert_eq!(status_diagnostic(&status).target().unwrap().id(), "gain");
    }

    #[test]
    fn unlisted_unix_paths_are_removed_from_status_and_payload() {
        let fault = Fault::new(
            FaultCode::from_const(Domain::Internal, 1),
            Severity::Error,
            "读取 /var/private/state 失败",
        )
        .with_hint("检查 /etc/openape/private.conf");
        let status = to_status(fault);
        let bytes = payload_bytes(status.metadata());
        let payload = String::from_utf8_lossy(&bytes);
        assert_eq!(status.message(), "[9001] 故障含非公开信息，详情已省略");
        assert!(!status.message().contains("/var/private"));
        assert!(!status.message().contains("/etc/openape"));
        assert!(!payload.contains("/var/private"));
        assert!(!payload.contains("/etc/openape"));
        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.message(), "故障含非公开信息，详情已省略");
        assert!(decoded.suggestions().is_empty());
    }

    #[test]
    fn private_context_is_removed_without_dropping_safe_payload() {
        let sensitive = "private-token";
        let cause = Fault::new(
            FaultCode::from_const(Domain::Bus, 1),
            Severity::Error,
            format!("底层原因包含 {sensitive}"),
        )
        .with_context("channel", "vcan0")
        .with_context("token", sensitive);
        let fault = fault_with_diagnostics()
            .with_context("token", sensitive)
            .with_context("path", "/home/private/snapshot.json")
            .with_cause(cause);
        let status = to_status(fault);
        let payload = payload_bytes(status.metadata());
        let payload_text = String::from_utf8_lossy(&payload);
        assert!(payload.len() <= openape_diag::MAX_DIAGNOSTIC_WIRE_BYTES);
        assert!(!payload_text.contains(sensitive));
        assert!(!payload_text.contains("/home/private"));
        assert!(!status.message().contains(sensitive));

        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.detail("token"), None);
        assert_eq!(decoded.detail("path"), None);
        assert_eq!(decoded.detail("physical"), None);
        assert_eq!(
            decoded.target().map(|target| target.id()),
            Some("engine.speed_limit")
        );
        assert!(decoded.causes()[0].message().contains("已省略"));
        assert!(!decoded.causes()[0].message().contains(sensitive));
    }

    #[test]
    fn oversized_diagnostics_keep_summary_without_binary_payload() {
        for fault in [
            fault_with_diagnostics().with_context("actual", "大".repeat(4096)),
            fault_with_diagnostics().with_context("physical", "1".repeat(4096)),
            fault_with_diagnostics().with_hint("大".repeat(4096)),
        ] {
            let status = to_status(fault);
            assert_eq!(
                metadata_text(status.metadata(), "x-openape-code"),
                Some("4015")
            );
            assert_eq!(
                metadata_text(status.metadata(), "x-openape-retry"),
                Some("after_condition")
            );
            assert!(status.message().len() <= 1027);
            assert!(
                status
                    .metadata()
                    .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
                    .is_none()
            );
        }
    }

    #[test]
    fn to_status_minimal_fault_keeps_message_and_metadata() {
        let fault = Fault::new(
            FaultCode::from_const(Domain::Internal, 1),
            Severity::Error,
            "参数无效",
        );
        let status = to_status(fault);
        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        assert_eq!(status.message(), "[9001] 参数无效");
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-code"),
            Some("9001")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-retry"),
            Some("never")
        );
        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.code().get(), 9001);
        assert_eq!(decoded.message(), "参数无效");
        assert!(!decoded.auto_retry_allowed());
    }

    mod recovery;

    #[test]
    fn rollback_failure_encodes_sanitized_shared_diagnostic_on_response() {
        let inputs = vec![
            (variable("engine.speed_limit", 0x1000), vec![0]),
            (variable("engine.limit", 0x2000), vec![0]),
        ];
        let raw_unrestored = vec![
            "engine.speed_limit @ 0x00001000: /home/private/snapshot denied".to_owned(),
            "engine.limit @ 0x00002000: token=private-token".to_owned(),
        ];
        let public_unrestored = public_unrestored_items(&raw_unrestored, &inputs);
        let result = proto::BatchWriteResult {
            committed: false,
            failure: "读取 /home/private/snapshot 失败".to_owned(),
            unrestored: raw_unrestored,
            ..Default::default()
        };
        let original_failure = result.failure.clone();
        let mut response = Response::new(result);
        attach_batch_failure_diagnostic(&mut response, "tx-7", &public_unrestored);

        assert_eq!(response.get_ref().failure, original_failure);
        assert_eq!(
            metadata_text(response.metadata(), "x-openape-code"),
            Some("4013")
        );
        assert_eq!(
            metadata_text(response.metadata(), "x-openape-execution"),
            Some("partial")
        );
        assert_eq!(
            metadata_text(response.metadata(), "x-openape-recovery"),
            Some("failed")
        );
        assert_eq!(
            metadata_text(response.metadata(), "x-openape-retry"),
            Some("manual")
        );
        let payload = payload_bytes(response.metadata());
        let payload_text = String::from_utf8_lossy(&payload);
        assert!(!payload_text.contains("/home/private"));
        assert!(!payload_text.contains("private-token"));

        let decoded = response_diagnostic(&response);
        assert_eq!(decoded.code().get(), 4013);
        assert_eq!(decoded.execution(), ExecutionState::Partial);
        assert_eq!(decoded.recovery(), RecoveryState::Failed);
        assert_eq!(decoded.retry().kind(), "manual");
        assert!(!decoded.auto_retry_allowed());
        assert_eq!(decoded.target().map(|target| target.id()), Some("tx-7"));
        assert_eq!(
            decoded.detail("unrestored"),
            Some("engine.speed_limit @ 0x00001000, engine.limit @ 0x00002000")
        );
        assert_eq!(decoded.detail("batch_no"), Some("tx-7"));
        assert_eq!(
            decoded.actual().map(ToString::to_string).as_deref(),
            Some("engine.speed_limit @ 0x00001000, engine.limit @ 0x00002000")
        );
    }

    #[test]
    fn batch_diagnostic_distinguishes_preflight_from_timeout_after_write() {
        let fault = Fault::new(XCP_TIMEOUT_CODE, Severity::Error, "等待超时");
        let preflight = batch_execution_diagnostic(Some(&fault), false);
        assert_eq!(preflight.execution(), ExecutionState::Rejected);
        assert_eq!(preflight.recovery(), RecoveryState::NotRequired);
        let restored = batch_execution_diagnostic(Some(&fault), true);
        assert_eq!(restored.execution(), ExecutionState::Unknown);
        assert_eq!(restored.recovery(), RecoveryState::Completed);
        let range = Fault::new(SESSION_RANGE_CODE, Severity::Error, "标定值越界")
            .with_context("symbol", "cal_kp")
            .with_context("field", "values[0]")
            .with_context("expected", "0..=10")
            .with_context("actual", "12");
        let rejected = batch_execution_diagnostic(Some(&range), false);
        assert_eq!(rejected.code(), SESSION_RANGE_CODE);
        assert_eq!(rejected.target().map(Target::id), Some("cal_kp"));
        assert!(rejected.actual().is_some() && rejected.expected().is_some());
    }

    #[test]
    fn failed_batch_without_unrestored_evidence_is_not_mislabeled_as_rollback_failure() {
        let mut response = Response::new(proto::BatchWriteResult {
            committed: false,
            failure: "批次预检失败".to_owned(),
            ..Default::default()
        });
        attach_batch_failure_diagnostic(&mut response, "tx-8", &[]);
        assert_eq!(metadata_text(response.metadata(), "x-openape-code"), None);
        assert!(
            response
                .metadata()
                .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
                .is_none()
        );
        assert_eq!(response.get_ref().failure, "批次预检失败");
    }

    #[test]
    fn oversized_rollback_diagnostic_keeps_headers_without_payload() {
        let result = proto::BatchWriteResult {
            committed: false,
            failure: "批量写入失败".to_owned(),
            unrestored: (0..256)
                .map(|index| format!("symbol_{index:03} @ 0x{:x}: restore failed", 0x1000 + index))
                .collect(),
            ..Default::default()
        };
        let public_unrestored = (0..256)
            .map(|index| format!("symbol_{index:03} @ 0x{:08x}", 0x1000 + index))
            .collect::<Vec<_>>();
        let diagnostic = batch_failure_diagnostic(&result, "tx-big", &public_unrestored)
            .expect("应构造回滚失败诊断");
        let mut status = Status::failed_precondition("批量写入失败");
        attach_diagnostic_metadata(&mut status, &diagnostic, true);
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-code"),
            Some("4013")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-recovery"),
            Some("failed")
        );
        assert!(
            status
                .metadata()
                .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
                .is_none()
        );
    }
}

mod stream_ownership {
    use super::*;
    use proto::recording_server::Recording as _;

    #[tokio::test]
    async fn stopping_streams_closes_idle_and_late_subscriptions() {
        use tokio_stream::StreamExt;
        let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
        let service = OpenApeService::new(state.clone());
        for _ in 0..2 {
            let mut rx = service
                .stream_samples(Request::new(proto::StreamRequest::default()))
                .await
                .expect("订阅")
                .into_inner();
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                state.stop_streams().await;
                assert!(rx.next().await.is_none());
            })
            .await
            .expect("停服应关闭活跃和迟到的订阅");
        }
    }

    #[tokio::test]
    async fn cancelled_idle_readers_exit_without_waiting_for_a_sample() {
        let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
        let service = OpenApeService::new(state.clone());
        for _ in 0..32 {
            let response = service
                .stream_samples(Request::new(proto::StreamRequest::default()))
                .await
                .expect("订阅");
            drop(response);
        }
        let mut tasks = state
            .streams
            .lock()
            .expect("任务组")
            .take()
            .expect("未关停");
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(task) = tasks.join_next().await {
                task.expect("订阅正常退出");
            }
        })
        .await
        .expect("取消无需等空闲来源产生数据");
    }
}

mod activation_binding;
