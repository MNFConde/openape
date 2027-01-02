//! CLI 写权租约回归：申请、携带、成功/失败释放，以及绝不自动接管。
#![allow(clippy::expect_used)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use openape_cli::calibration::{self, SessionOptions, WriteOptions};
use openape_cli::{commands, output};
use openape_diag::{DetailLevel, Diagnostic, Domain, Fault, FaultCode, Severity, Target};
use openape_proto as proto;
use tonic::metadata::{MetadataMap, MetadataValue};
use tonic::transport::server::TcpIncoming;
use tonic::{Code, Request, Response, Status};

const LEASE_HEADER: &str = "x-openape-lease";
const REASON_HEADER: &str = "x-openape-reason";
const ACTION_HEADER: &str = "x-openape-action";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Acquire { kind: String, name: String },
    TakeOver,
    Write { lease: Option<String> },
    Release { lease: Option<String> },
    SetPage { page: u32, lease: Option<String> },
    Diff { lease: Option<String> },
}

#[derive(Clone)]
struct MockDaemon {
    events: Arc<Mutex<Vec<Event>>>,
    deny_acquire: bool,
    acquire_failure: Option<Status>,
    fail_write: bool,
    write_failure: Option<Status>,
    batch_failure: Option<Diagnostic>,
    alter_receipt: Option<fn(&mut proto::BatchWriteResult)>,
}

impl MockDaemon {
    fn new() -> Self {
        Self {
            events: Arc::new(Mutex::new(Vec::new())),
            deny_acquire: false,
            acquire_failure: None,
            fail_write: false,
            write_failure: None,
            batch_failure: None,
            alter_receipt: None,
        }
    }

    fn record(&self, event: Event) {
        self.events.lock().expect("事件锁").push(event);
    }

    fn snapshot(&self) -> Vec<Event> {
        self.events.lock().expect("事件锁").clone()
    }
}

fn lease_header<T>(request: &Request<T>) -> Option<String> {
    request
        .metadata()
        .get(LEASE_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn structured_error(message: &'static str, reason: &'static str, action: &'static str) -> Status {
    let mut metadata = MetadataMap::new();
    metadata.insert(REASON_HEADER, MetadataValue::from_static(reason));
    metadata.insert(ACTION_HEADER, MetadataValue::from_static(action));
    Status::with_metadata(Code::FailedPrecondition, message, metadata)
}

fn attach_diagnostic(metadata: &mut MetadataMap, diagnostic: &Diagnostic, include_payload: bool) {
    let encoded = if include_payload {
        openape_diag::encode_diagnostic(diagnostic)
    } else {
        openape_diag::encode_diagnostic_with_limit(diagnostic, 0)
    };
    for (key, value) in encoded.headers() {
        metadata.insert(
            key,
            MetadataValue::try_from(value.to_owned()).expect("摘要头可作元数据"),
        );
    }
    if let Some(payload) = encoded.payload() {
        metadata.insert_bin(
            openape_diag::DIAGNOSTIC_PAYLOAD_HEADER,
            MetadataValue::from_bytes(payload),
        );
    }
}

fn diagnostic_error(diagnostic: &Diagnostic, reason: &'static str, action: &'static str) -> Status {
    let mut metadata = MetadataMap::new();
    metadata.insert(REASON_HEADER, MetadataValue::from_static(reason));
    metadata.insert(ACTION_HEADER, MetadataValue::from_static(action));
    attach_diagnostic(&mut metadata, diagnostic, true);
    let mut status = Status::failed_precondition(diagnostic.message());
    *status.metadata_mut() = metadata;
    status
}

fn rendered_json(fault: &Fault) -> serde_json::Value {
    serde_json::from_str(&output::render_fault(fault, true)).expect("故障 JSON 合法")
}

fn rendered_diagnostic(fault: &Fault) -> Diagnostic {
    let text = output::render_fault(fault, true);
    serde_json::from_str(&text).expect("故障输出可还原为共享诊断")
}

#[tonic::async_trait]
impl proto::write_lease_server::WriteLease for MockDaemon {
    async fn acquire(
        &self,
        request: Request<proto::ActorRequest>,
    ) -> Result<Response<proto::LeaseGrant>, Status> {
        let actor = request.into_inner();
        self.record(Event::Acquire {
            kind: actor.kind.clone(),
            name: actor.name.clone(),
        });
        if let Some(status) = &self.acquire_failure {
            return Err(status.clone());
        }
        if self.deny_acquire {
            return Err(structured_error(
                "写权被占用",
                "lease_held",
                "wait_for_holder",
            ));
        }
        Ok(Response::new(proto::LeaseGrant {
            token: "server-token".to_owned(),
            holder: Some(proto::LeaseHolder {
                actor: format!("{}:{}", actor.kind, actor.name),
                remaining_ms: 30_000,
            }),
        }))
    }

    async fn take_over(
        &self,
        _: Request<proto::ActorRequest>,
    ) -> Result<Response<proto::LeaseGrant>, Status> {
        self.record(Event::TakeOver);
        Ok(Response::new(proto::LeaseGrant {
            token: "takeover-token".to_owned(),
            holder: None,
        }))
    }

    async fn release(
        &self,
        request: Request<proto::Empty>,
    ) -> Result<Response<proto::Empty>, Status> {
        self.record(Event::Release {
            lease: lease_header(&request),
        });
        Ok(Response::new(proto::Empty {}))
    }

    async fn get_holder(
        &self,
        _: Request<proto::Empty>,
    ) -> Result<Response<proto::LeaseHolder>, Status> {
        Ok(Response::new(proto::LeaseHolder {
            actor: String::new(),
            remaining_ms: 0,
        }))
    }
}

#[tonic::async_trait]
impl proto::write_server::Write for MockDaemon {
    async fn write_memory(
        &self,
        request: Request<proto::WriteRequest>,
    ) -> Result<Response<proto::WriteResponse>, Status> {
        let lease = lease_header(&request);
        let request = request.into_inner();
        self.record(Event::Write { lease });
        if let Some(status) = &self.write_failure {
            return Err(status.clone());
        }
        if self.fail_write {
            return Err(structured_error(
                "写入被拒绝",
                "write_denied",
                "release_and_retry",
            ));
        }
        Ok(Response::new(proto::WriteResponse {
            channel: "vcan0".to_owned(),
            symbol: request.symbol,
            address: request.address,
            before_hex: "00 01".to_owned(),
            after_hex: request.data_hex,
            snapshot_path: "snapshot.json".to_owned(),
            range_checked: false,
            range: None,
            audited_at: "2026-12-20T00:00:00Z".to_owned(),
            len: request.len,
        }))
    }

    async fn get_cal_page(
        &self,
        _: Request<proto::Empty>,
    ) -> Result<Response<proto::CalPageResponse>, Status> {
        Ok(Response::new(proto::CalPageResponse {
            channel: "vcan0".to_owned(),
            page: 0,
        }))
    }

    async fn set_cal_page(
        &self,
        request: Request<proto::SetCalPageRequest>,
    ) -> Result<Response<proto::CalPageResponse>, Status> {
        let lease = lease_header(&request);
        let request = request.into_inner();
        self.record(Event::SetPage {
            page: request.page,
            lease,
        });
        Ok(Response::new(proto::CalPageResponse {
            channel: "vcan0".to_owned(),
            page: request.page,
        }))
    }

    async fn diff_pages(
        &self,
        request: Request<proto::PageDiffRequest>,
    ) -> Result<Response<proto::PageDiffResponse>, Status> {
        let lease = lease_header(&request);
        let request = request.into_inner();
        self.record(Event::Diff { lease });
        Ok(Response::new(proto::PageDiffResponse {
            reference_page: request.reference_page,
            working_page: request.working_page,
            differences: Vec::new(),
        }))
    }

    async fn list_audit(
        &self,
        _: Request<proto::Empty>,
    ) -> Result<Response<proto::AuditList>, Status> {
        Ok(Response::new(proto::AuditList {
            entries: Vec::new(),
        }))
    }

    async fn unlock(
        &self,
        _: Request<proto::Empty>,
    ) -> Result<Response<proto::UnlockResponse>, Status> {
        Ok(Response::new(proto::UnlockResponse {
            channel: "vcan0".to_owned(),
        }))
    }
}

#[tonic::async_trait]
impl proto::calibration_server::Calibration for MockDaemon {
    async fn write_batch(
        &self,
        request: Request<proto::BatchWriteRequest>,
    ) -> Result<Response<proto::BatchWriteResult>, Status> {
        self.record(Event::Write {
            lease: lease_header(&request),
        });
        assert!(request.metadata().contains_key(proto::CORRELATION_HEADER));
        let writes = request.into_inner().writes;
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0].symbol, "gain");
        assert_eq!(writes[0].address, "0x00001000");
        assert_eq!(writes[1].value, Some(-1.0));
        if let Some(diagnostic) = &self.batch_failure {
            let mut response = Response::new(proto::BatchWriteResult {
                failure: "private-device-text".into(),
                ..Default::default()
            });
            attach_diagnostic(response.metadata_mut(), diagnostic, true);
            return Ok(response);
        }
        if let Some(status) = &self.write_failure {
            return Err(status.clone());
        }
        let mut result = proto::BatchWriteResult {
            committed: true,
            written: writes
                .into_iter()
                .map(|w| proto::WriteResponse {
                    symbol: w.symbol,
                    address: w.address,
                    before_hex: "00".into(),
                    after_hex: "01".into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        if let Some(alter) = self.alter_receipt {
            alter(&mut result);
        }
        Ok(Response::new(result))
    }
}

async fn serve(mock: MockDaemon) -> (String, tokio::task::JoinHandle<()>) {
    let incoming =
        TcpIncoming::bind("127.0.0.1:0".parse().expect("测试地址合法")).expect("绑定随机端口");
    let address = incoming.local_addr().expect("读取监听地址");
    let server_mock = mock.clone();
    let server = tokio::spawn(async move {
        let result = tonic::transport::Server::builder()
            .add_service(proto::write_lease_server::WriteLeaseServer::new(
                server_mock.clone(),
            ))
            .add_service(proto::calibration_server::CalibrationServer::new(
                server_mock.clone(),
            ))
            .add_service(proto::write_server::WriteServer::new(server_mock))
            .serve_with_incoming(incoming)
            .await;
        assert!(result.is_ok(), "mock daemon 异常退出：{result:?}");
    });
    (format!("http://{address}"), server)
}

fn session() -> SessionOptions {
    SessionOptions {
        channel: "unused".to_owned(),
        tx_id: 0x600,
        rx_id: 0x601,
        timeout_ms: 200,
    }
}

fn write_options(actor: &str) -> WriteOptions {
    WriteOptions {
        session: session(),
        symbol: None,
        address: Some(0x1000),
        data: Some("0102".to_owned()),
        value: None,
        elf: None,
        a2l: None,
        state_dir: PathBuf::new(),
        actor: actor.to_owned(),
    }
}

#[tokio::test]
async fn write_acquires_sends_and_releases_cli_lease() {
    let mock = MockDaemon::new();
    let (url, server) = serve(mock.clone()).await;

    calibration::write_via_daemon(&url, &write_options("batch-writer"), true)
        .await
        .expect("经 daemon 写入");

    server.abort();
    assert_eq!(
        mock.snapshot(),
        vec![
            Event::Acquire {
                kind: "cli".to_owned(),
                name: "batch-writer".to_owned(),
            },
            Event::Write {
                lease: Some("server-token".to_owned()),
            },
            Event::Release {
                lease: Some("server-token".to_owned()),
            },
        ]
    );
}

#[tokio::test]
async fn failed_write_keeps_daemon_reason_and_still_releases_lease() {
    let mut mock = MockDaemon::new();
    mock.fail_write = true;
    let (url, server) = serve(mock.clone()).await;

    let fault: Fault = calibration::write_via_daemon(&url, &write_options("cli"), true)
        .await
        .expect_err("写入应失败");

    server.abort();
    assert!(fault.message().contains("x-openape-reason=write_denied"));
    assert!(
        fault
            .message()
            .contains("x-openape-action=release_and_retry")
    );
    assert_eq!(fault.hint(), Some("release_and_retry"));
    assert_eq!(
        mock.snapshot(),
        vec![
            Event::Acquire {
                kind: "cli".to_owned(),
                name: "cli".to_owned(),
            },
            Event::Write {
                lease: Some("server-token".to_owned()),
            },
            Event::Release {
                lease: Some("server-token".to_owned()),
            },
        ]
    );
}

#[tokio::test]
async fn page_set_and_diff_carry_and_release_their_leases() {
    let mock = MockDaemon::new();
    let (url, server) = serve(mock.clone()).await;

    calibration::page_set(&session(), Some(&url), 2, true)
        .await
        .expect("切页");
    calibration::page_diff(&write_options("page-cli"), Some(&url), 0, 1, true)
        .await
        .expect("页对比");

    server.abort();
    assert_eq!(
        mock.snapshot(),
        vec![
            Event::Acquire {
                kind: "cli".to_owned(),
                name: "cli".to_owned(),
            },
            Event::SetPage {
                page: 2,
                lease: Some("server-token".to_owned()),
            },
            Event::Release {
                lease: Some("server-token".to_owned()),
            },
            Event::Acquire {
                kind: "cli".to_owned(),
                name: "page-cli".to_owned(),
            },
            Event::Diff {
                lease: Some("server-token".to_owned()),
            },
            Event::Release {
                lease: Some("server-token".to_owned()),
            },
        ]
    );
}

#[tokio::test]
async fn busy_lease_is_reported_without_taking_over() {
    let mut mock = MockDaemon::new();
    mock.deny_acquire = true;
    let (url, server) = serve(mock.clone()).await;

    let fault = calibration::write_via_daemon(&url, &write_options("cli"), true)
        .await
        .expect_err("写权被占用");

    server.abort();
    assert!(fault.message().contains("x-openape-reason=lease_held"));
    assert_eq!(fault.hint(), Some("wait_for_holder"));
    assert_eq!(
        mock.snapshot(),
        vec![Event::Acquire {
            kind: "cli".to_owned(),
            name: "cli".to_owned(),
        }]
    );
}

#[tokio::test]
async fn write_timeout_preserves_unknown_result_and_releases_lease() {
    let diagnostic = Diagnostic::timeout(
        FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::TIMEOUT),
        Severity::Error,
        "等待从站响应超时（结果未确认，未自动重发）",
        Some(Target::session("xcp").with_field("0x04")),
        "等待响应超时，未收到确定回执",
    )
    .with_suggestion("先读回确认从站实际结果，禁止直接重放该命令")
    .with_detail(DetailLevel::Summary, "command", || "0x04".to_owned());
    let mut mock = MockDaemon::new();
    mock.write_failure = Some(diagnostic_error(
        &diagnostic,
        "xcp_timeout",
        "verify_before_retry",
    ));
    let (url, server) = serve(mock.clone()).await;

    let fault = calibration::write_via_daemon(&url, &write_options("timeout-cli"), true)
        .await
        .expect_err("写后超时应返回未知结果");

    server.abort();
    let json = rendered_json(&fault);
    assert_eq!(json["code"], 2001);
    assert_eq!(json["execution"], "unknown");
    assert_eq!(json["recovery"], "unknown");
    assert_eq!(json["retry"]["kind"], "after_verification");
    assert_eq!(json["target"]["kind"], "session");
    assert_eq!(json["target"]["id"], "xcp");
    assert_eq!(json["target"]["field"], "0x04");
    assert_eq!(json["expected"]["value"], "在时限内收到可核对的执行回执");
    assert_eq!(json["actual"]["value"], "等待响应超时，未收到确定回执");
    assert!(!rendered_diagnostic(&fault).auto_retry_allowed());
    assert_eq!(json["details"]["command"], "0x04");
    assert_eq!(json["context"]["command"], "0x04");
    assert_eq!(
        json["suggestions"][1],
        "先读回确认从站实际结果，禁止直接重放该命令"
    );
    assert_eq!(json["context"]["x-openape-reason"], "xcp_timeout");
    assert_eq!(json["context"]["x-openape-action"], "verify_before_retry");
    assert!(output::render_fault(&fault, false).contains("结果未知"));
    assert_eq!(
        mock.snapshot(),
        vec![
            Event::Acquire {
                kind: "cli".to_owned(),
                name: "timeout-cli".to_owned(),
            },
            Event::Write {
                lease: Some("server-token".to_owned()),
            },
            Event::Release {
                lease: Some("server-token".to_owned()),
            },
        ]
    );
}

#[tokio::test]
async fn expired_lease_keeps_rejection_and_does_not_take_over() {
    let diagnostic = Diagnostic::lease_expired(
        FaultCode::from_const(Domain::Session, openape_session::seq::LEASE_EXPIRED),
        Severity::Error,
        "写权租约已经超时",
        Target::session("lease").with_field("token"),
        "lease_expired",
    );
    let mut mock = MockDaemon::new();
    mock.acquire_failure = Some(diagnostic_error(
        &diagnostic,
        "lease_expired",
        "reacquire_lease",
    ));
    let (url, server) = serve(mock.clone()).await;

    let fault = calibration::write_via_daemon(&url, &write_options("expired-cli"), true)
        .await
        .expect_err("过期租约应拒绝申请");

    server.abort();
    let json = rendered_json(&fault);
    assert_eq!(json["code"], 4021);
    assert_eq!(json["execution"], "rejected");
    assert_eq!(json["recovery"], "not_required");
    assert_eq!(json["retry"]["kind"], "after_condition");
    assert_eq!(json["target"]["id"], "lease");
    assert_eq!(json["target"]["field"], "token");
    assert_eq!(json["expected"]["value"], "有效且未过期的写权租约");
    assert_eq!(json["actual"]["value"], "lease_expired");
    assert_eq!(
        json["suggestions"][0],
        "重新申请写权租约；旧令牌不会自动恢复"
    );
    assert!(!rendered_diagnostic(&fault).auto_retry_allowed());
    assert_eq!(json["context"]["x-openape-reason"], "lease_expired");
    assert_eq!(json["context"]["x-openape-action"], "reacquire_lease");
    assert_eq!(json["hint"], "reacquire_lease");
    assert_eq!(
        mock.snapshot(),
        vec![Event::Acquire {
            kind: "cli".to_owned(),
            name: "expired-cli".to_owned(),
        }]
    );
}

#[test]
fn batch_response_rollback_failure_uses_metadata_diagnostic() {
    let diagnostic = Diagnostic::rollback_failed(
        FaultCode::from_const(Domain::Session, openape_session::seq::RESTORE),
        Severity::Error,
        "批量写入失败，回滚未完成",
        Some(Target::session("tx-7")),
        [
            "engine.speed_limit @ 0x00001000",
            "engine.limit @ 0x00002000",
        ],
        std::iter::empty::<openape_diag::Cause>(),
    )
    .with_detail(DetailLevel::Summary, "batch_no", || "tx-7".to_owned());
    let mut response = Response::new(proto::BatchWriteResult {
        committed: false,
        failure: "读取 /home/private/snapshot 失败".to_owned(),
        unrestored: vec![
            "engine.speed_limit @ 0x00001000: /home/private/snapshot denied".to_owned(),
        ],
        ..Default::default()
    });
    attach_diagnostic(response.metadata_mut(), &diagnostic, true);

    let fault = commands::daemon_batch_result(response).expect_err("未提交批次应转为故障");
    let rendered = output::render_fault(&fault, true);
    let json: serde_json::Value = serde_json::from_str(&rendered).expect("合法 JSON");
    assert_eq!(json["code"], 4013);
    assert_eq!(json["execution"], "partial");
    assert_eq!(json["recovery"], "failed");
    assert_eq!(json["retry"]["kind"], "manual");
    assert_eq!(json["target"]["kind"], "session");
    assert_eq!(json["target"]["id"], "tx-7");
    assert_eq!(json["expected"]["value"], "全部已写项恢复并完成读回核对");
    assert_eq!(
        json["actual"]["value"],
        "engine.speed_limit @ 0x00001000, engine.limit @ 0x00002000"
    );
    assert_eq!(
        json["details"]["unrestored"],
        "engine.speed_limit @ 0x00001000, engine.limit @ 0x00002000"
    );
    assert_eq!(json["details"]["batch_no"], "tx-7");
    assert_eq!(
        json["context"]["unrestored"],
        "engine.speed_limit @ 0x00001000, engine.limit @ 0x00002000"
    );
    assert!(!rendered_diagnostic(&fault).auto_retry_allowed());
    assert!(!rendered.contains("/home/private"));
}

#[test]
fn summary_only_batch_failure_keeps_state_without_empty_message() {
    let diagnostic = Diagnostic::rollback_failed(
        FaultCode::from_const(Domain::Session, openape_session::seq::RESTORE),
        Severity::Error,
        "批量写入失败，回滚未完成",
        None,
        ["symbol @ 0x1000"],
        std::iter::empty::<openape_diag::Cause>(),
    );
    let mut response = Response::new(proto::BatchWriteResult {
        committed: false,
        failure: "不得作为结构化消息的原始失败文本".to_owned(),
        unrestored: vec!["symbol @ 0x1000".to_owned()],
        ..Default::default()
    });
    attach_diagnostic(response.metadata_mut(), &diagnostic, false);

    let fault = commands::daemon_batch_result(response).expect_err("未提交批次应转为故障");
    let json = rendered_json(&fault);
    assert_eq!(json["code"], 4013);
    assert_eq!(json["message"], "批量写入失败");
    assert_eq!(json["execution"], "partial");
    assert_eq!(json["recovery"], "failed");
    assert_eq!(json["retry"]["kind"], "manual");
    assert!(!json.to_string().contains("原始失败文本"));
}

#[test]
fn batch_failure_without_metadata_is_not_mislabeled_as_rollback_failure() {
    let response = Response::new(proto::BatchWriteResult {
        committed: false,
        failure: "批次预检失败".to_owned(),
        ..Default::default()
    });

    let fault = commands::daemon_batch_result(response).expect_err("未提交批次应失败");
    let json = rendered_json(&fault);
    assert_eq!(json["code"], 4004);
    assert_eq!(json["message"], "批次预检失败");
    assert_eq!(json["execution"], "failed");
    assert_eq!(json["recovery"], "not_required");
    assert_eq!(json["retry"]["kind"], "never");
    assert!(json.get("details").is_none());
}

#[test]
fn committed_batch_response_preserves_success_metadata() {
    let mut response = Response::new(proto::BatchWriteResult {
        committed: true,
        ..Default::default()
    });
    response.metadata_mut().insert(
        proto::TRANSACTION_HEADER,
        MetadataValue::from_static("tx-9"),
    );

    let response = commands::daemon_batch_result(response).expect("已提交批次保持不变");
    assert_eq!(
        response
            .metadata()
            .get(proto::TRANSACTION_HEADER)
            .and_then(|value| value.to_str().ok()),
        Some("tx-9")
    );
}

#[tokio::test]
async fn contradictory_commit_receipts_require_review_and_never_retry() {
    type Alter = fn(&mut proto::BatchWriteResult);
    let cases: [Alter; 5] = [
        |r| {
            r.written.pop();
        },
        |r| r.written[1].symbol = "gain".into(),
        |r| r.written[1].address = "0x00001000".into(),
        |r| r.unrestored.push("bias".into()),
        |r| r.failure = "private-device-text".into(),
    ];
    for alter in cases {
        let mut mock = MockDaemon::new();
        mock.alter_receipt = Some(alter);
        let (url, server) = serve(mock.clone()).await;
        let output = run_batch_cli(&url, true).await;
        server.abort();
        assert!(!output.status.success());
        let diagnostic: Diagnostic = serde_json::from_slice(&output.stderr).expect("批写诊断");
        assert_eq!(
            diagnostic.execution(),
            openape_diag::ExecutionState::Unknown
        );
        assert!(diagnostic.detail("batch_no").is_some());
        assert!(!diagnostic.auto_retry_allowed());
        assert!(matches!(mock.snapshot().as_slice(), [
            Event::Acquire { .. }, Event::Write { lease: Some(write) }, Event::Release { lease: Some(release) }
        ] if write == "server-token" && release == write));
    }
}

async fn run_batch_cli(url: &str, json: bool) -> std::process::Output {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_openape"));
    command.kill_on_drop(true).env("TOKIO_WORKER_THREADS", "1");
    if json {
        command.arg("--json");
    }
    command.arg(format!("--via-daemon={url}")).args([
        "write-batch",
        "--actor",
        "fixture",
        "--set",
        "gain@0x1000=2",
        "--set",
        "bias@4100=-1",
    ]);
    tokio::time::timeout(std::time::Duration::from_secs(15), command.output())
        .await
        .expect("CLI 进程超时")
        .expect("运行 CLI")
}

async fn run_batch_mcp(diagnostic: &Diagnostic) -> serde_json::Value {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("监听");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .env("TOKIO_WORKER_THREADS", "1")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("地址").port().to_string(),
        )
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("启动 MCP");
    let request = serde_json::json!({"id":1,"method":"tools/call","params":{
    "name":"calibration_batch_write","arguments":{"changes":[
        {"symbol":"gain","shape":[],"expected":[1.0],"values":[2.0]},
        {"symbol":"bias","shape":[],"expected":[0.0],"values":[-1.0]}
    ]}}});
    child
        .stdin
        .take()
        .expect("输入")
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("请求");
    let (socket, _) = listener.accept().await.expect("接收");
    let mut socket = BufReader::new(socket);
    let mut line = String::new();
    socket.read_line(&mut line).await.expect("读取意图");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).expect("意图"),
        request["params"]
    );
    let probe = "OPENAPE-CHECK 0123456789abcdef\n";
    socket
        .get_mut()
        .write_all(probe.as_bytes())
        .await
        .expect("写前探测");
    line.clear();
    socket.read_line(&mut line).await.expect("探测回声");
    assert_eq!(line, probe);
    let reply = serde_json::json!({"Err":diagnostic});
    socket
        .get_mut()
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .expect("返回诊断");
    drop(socket);
    let output = child.wait_with_output().await.expect("MCP 结束");
    assert!(output.status.success());
    serde_json::from_slice::<serde_json::Value>(&output.stdout).expect("MCP 返回")["result"].clone()
}

#[tokio::test]
async fn batch_cli_and_mcp_processes_keep_four_faults_without_retry() {
    let target = Target::variable("gain").with_field("values[0]");
    let cases = [
        Diagnostic::out_of_range(
            FaultCode::from_const(Domain::Session, 15),
            Severity::Error,
            "越界",
            target.clone(),
            "0..=1".into(),
            "2".into(),
        ),
        Diagnostic::lease_expired(
            FaultCode::from_const(Domain::Session, 21),
            Severity::Error,
            "写权到期",
            Target::session("lease").with_field("token"),
            "lease_expired",
        ),
        Diagnostic::timeout(
            FaultCode::from_const(Domain::Xcp, 1),
            Severity::Error,
            "等待超时",
            Some(target.clone()),
            "无回执",
        ),
        Diagnostic::rollback_failed(
            FaultCode::from_const(Domain::Session, 13),
            Severity::Error,
            "恢复失败",
            Some(target),
            ["gain"],
            [openape_diag::Cause::new("未恢复")],
        )
        .with_detail(DetailLevel::Summary, "batch_no", || "tx-7".into()),
    ];
    for diagnostic in cases {
        let mut mock = MockDaemon::new();
        if diagnostic.code().get() == 4021 {
            let mut status = Status::failed_precondition("写权到期");
            attach_diagnostic(status.metadata_mut(), &diagnostic, true);
            mock.write_failure = Some(status);
        } else {
            mock.batch_failure = Some(diagnostic.clone());
        }
        let (url, server) = serve(mock.clone()).await;
        for json in [true, false] {
            let output = run_batch_cli(&url, json).await;
            assert_eq!(
                output.status.code(),
                Some(i32::from(diagnostic.exit_code()))
            );
            let text = String::from_utf8(output.stderr).expect("CLI 错误");
            assert!(!text.contains("private-device-text"));
            if json {
                assert_eq!(
                    serde_json::from_str::<Diagnostic>(&text).expect("CLI 诊断"),
                    diagnostic
                );
            } else {
                assert!(text.contains(&diagnostic.to_string()), "{text}");
            }
        }
        server.abort();
        let events = mock.snapshot();
        assert_eq!(events.len(), 6);
        for sequence in events.as_chunks::<3>().0 {
            assert_eq!(
                sequence.as_slice(),
                [
                    Event::Acquire {
                        kind: "cli".into(),
                        name: "fixture".into()
                    },
                    Event::Write {
                        lease: Some("server-token".into())
                    },
                    Event::Release {
                        lease: Some("server-token".into())
                    },
                ]
            );
        }
        let projected = diagnostic.for_assisted_batch(&["gain", "bias"]);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            run_batch_mcp(&projected),
        )
        .await
        .expect("MCP 限时");
        let fields = &result["structuredContent"];
        assert_eq!(result["isError"], true);
        assert_eq!(fields["auto_retry_allowed"], false);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .expect("提示")
                .contains(&projected.to_string())
        );
        assert_eq!(
            serde_json::from_value::<Diagnostic>(fields.clone()).expect("MCP 诊断"),
            projected
        );
        assert_eq!(projected.code(), diagnostic.code());
        assert_eq!(projected.execution(), diagnostic.execution());
        assert_eq!(projected.recovery(), diagnostic.recovery());
        assert_eq!(projected.retry().kind(), diagnostic.retry().kind());
    }
}

#[tokio::test]
async fn batch_cli_sends_one_rpc_and_treats_lost_receipt_as_unknown() {
    for fail in [false, true] {
        let mut mock = MockDaemon::new();
        if fail {
            mock.write_failure = Some(Status::unavailable("private-device-text"));
        }
        let (url, server) = serve(mock.clone()).await;
        let output = run_batch_cli(&url, true).await;
        server.abort();
        assert_eq!(mock.snapshot().len(), 3);
        assert_eq!(output.status.success(), !fail);
        if fail {
            let diagnostic: Diagnostic = serde_json::from_slice(&output.stderr).expect("故障");
            assert_eq!(
                diagnostic.execution(),
                openape_diag::ExecutionState::Unknown
            );
            assert!(diagnostic.detail("batch_no").is_some());
            assert!(!diagnostic.auto_retry_allowed());
        } else {
            let receipt: proto::BatchWriteResult =
                serde_json::from_slice(&output.stdout).expect("回执");
            assert!(receipt.committed);
            assert_eq!(receipt.written.len(), 2);
        }
    }
}
