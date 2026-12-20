//! CLI 写权租约回归：申请、携带、成功/失败释放，以及绝不自动接管。
#![allow(clippy::expect_used)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use openape_cli::calibration::{self, SessionOptions, WriteOptions};
use openape_diag::Fault;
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
    fail_write: bool,
}

impl MockDaemon {
    fn new() -> Self {
        Self {
            events: Arc::new(Mutex::new(Vec::new())),
            deny_acquire: false,
            fail_write: false,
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
