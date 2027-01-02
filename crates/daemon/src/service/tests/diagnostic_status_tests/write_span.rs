use super::*;
#[tokio::test]
async fn write_span_raw_rpc_refuses_oversize_before_link_and_leaves_write_audit_empty() {
    use proto::write_server::Write as _;
    let dir = std::env::temp_dir().join(format!(
        "openape-span-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir(&dir).expect("独立目录");
    let context = WriteContext::open(&dir, "test", SourceMode::WithA2l).expect("审计上下文");
    let service = OpenApeService::new(Arc::new(
        AppState::idle(Arc::new(Metrics::new())).with_write_context(context.clone()),
    ));
    let raw = write_request("", "0x1000", 0, &"a5".repeat(65536));
    let status = service
        .write_memory(Request::new(raw.clone()))
        .await
        .expect_err("不信任省略长度");
    assert_eq!(status.code(), tonic::Code::InvalidArgument);
    assert!(status.message().contains("65536"));
    let batch = batch_request(vec![write_request("", "0x1000", 1, "ab"), raw], None);
    assert_preflight_rejected(
        proto::calibration_server::Calibration::write_batch(&service, batch)
            .await
            .expect_err("批次拒绝"),
        tonic::Code::InvalidArgument,
        "长度 65536 不合法",
    );
    assert!(context.audit().records().expect("写审计").is_empty());
    assert_eq!(
        std::fs::read_dir(context.snapshot_dir())
            .expect("快照")
            .count(),
        0
    );
    drop(service);
    drop(context);
    std::fs::remove_dir_all(dir).expect("清理独立目录");
}

#[test]
fn dispatch_expiry_diagnostic_distinguishes_no_download_from_completed_rollback() {
    let fault = Fault::new(
        FaultCode::from_const(Domain::Session, openape_session::seq::LEASE_EXPIRED),
        Severity::Error,
        "租约到期",
    );
    for (restored, execution, recovery) in [
        (false, ExecutionState::Rejected, RecoveryState::NotRequired),
        (true, ExecutionState::Failed, RecoveryState::Completed),
    ] {
        let diag = crate::service::calibration::batch_execution_diagnostic(Some(&fault), restored);
        assert_eq!(diag.code().get(), 4021);
        assert_eq!(diag.execution(), execution);
        assert_eq!(diag.recovery(), recovery);
        assert!(!diag.auto_retry_allowed());
    }
}
