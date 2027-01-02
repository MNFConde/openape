//! `session.dual_channel` 人工批准后的独立回环双通道查询。
#![allow(clippy::expect_used)]

use openape_desktop_source::assist_dual::run;
use openape_proto as p;
use openape_proto::session_server::{Session, SessionServer};
use serde_json::Value;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    net::TcpListener,
    sync::{Barrier, oneshot},
    task::JoinHandle,
    time::{Duration, timeout},
};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

struct HealthStub {
    ok: bool,
    version: String,
    barrier: Option<Arc<Barrier>>,
    failure: Option<tonic::Code>,
    calls: Arc<AtomicUsize>,
}

impl HealthStub {
    fn healthy(version: &str, calls: Arc<AtomicUsize>) -> Self {
        Self {
            ok: true,
            version: version.to_owned(),
            barrier: None,
            failure: None,
            calls,
        }
    }
}

#[tonic::async_trait]
impl Session for HealthStub {
    async fn list_channels(
        &self,
        _request: Request<p::Empty>,
    ) -> Result<Response<p::ListChannelsResponse>, Status> {
        Err(Status::unimplemented("unused"))
    }

    async fn probe_channel(
        &self,
        _request: Request<p::ProbeChannelRequest>,
    ) -> Result<Response<p::ChannelProbe>, Status> {
        Err(Status::unimplemented("unused"))
    }

    async fn read_memory(
        &self,
        _request: Request<p::ReadRequest>,
    ) -> Result<Response<p::ReadResponse>, Status> {
        Err(Status::unimplemented("unused"))
    }

    async fn get_session(
        &self,
        _request: Request<p::Empty>,
    ) -> Result<Response<p::SessionReport>, Status> {
        Err(Status::unimplemented("unused"))
    }

    async fn health(
        &self,
        _request: Request<p::Empty>,
    ) -> Result<Response<p::HealthStatus>, Status> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(barrier) = &self.barrier {
            barrier.wait().await;
        }
        if let Some(code) = self.failure {
            return Err(Status::new(code, "server secret"));
        }
        Ok(Response::new(p::HealthStatus {
            ok: self.ok,
            version: self.version.clone(),
        }))
    }
}

struct StubServer {
    port: u16,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl StubServer {
    async fn start(stub: HealthStub) -> Self {
        Self::start_with(|_| stub).await
    }

    async fn start_with(build: impl FnOnce(u16) -> HealthStub) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定回环模拟服务");
        let port = listener.local_addr().expect("读取回环模拟服务地址").port();
        let stub = build(port);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            Server::builder()
                .add_service(SessionServer::new(stub))
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = stopped.await;
                })
                .await
                .expect("回环模拟服务应正常服务");
        });
        Self {
            port,
            stop: Some(stop),
            task: Some(task),
        }
    }

    async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            task.await.expect("回环模拟服务应正常退出");
        }
    }
}

impl Drop for StubServer {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn parse(raw: &str) -> Value {
    serde_json::from_str(raw).expect("双通道结果应为 JSON")
}

fn assert_no_port_exposure(raw: &str, value: &Value, ports: &[u16]) {
    for port in ports {
        assert!(
            !raw.contains(&port.to_string()),
            "结果不得包含输入端口 {port}: {raw}"
        );
    }
    fn inspect(value: &Value) {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    assert!(
                        !key.to_ascii_lowercase().contains("port"),
                        "结果不得暴露端口字段 {key}"
                    );
                    inspect(child);
                }
            }
            Value::Array(items) => {
                for item in items {
                    inspect(item);
                }
            }
            _ => {}
        }
    }
    inspect(value);
}

#[tokio::test]
async fn independent_loopback_channels_are_queried_once_in_parallel() {
    let barrier = Arc::new(Barrier::new(2));
    let primary_calls = Arc::new(AtomicUsize::new(0));
    let secondary_calls = Arc::new(AtomicUsize::new(0));
    let primary = StubServer::start_with(|port| HealthStub {
        ok: true,
        version: format!("primary-{port}"),
        barrier: Some(Arc::clone(&barrier)),
        failure: None,
        calls: Arc::clone(&primary_calls),
    })
    .await;
    let secondary = StubServer::start(HealthStub {
        ok: true,
        version: "secondary-2 token=season /home/alice/secret".to_owned(),
        barrier: Some(barrier),
        failure: None,
        calls: Arc::clone(&secondary_calls),
    })
    .await;

    let raw = timeout(Duration::from_secs(2), run(primary.port, secondary.port))
        .await
        .expect("两会话应并行到达屏障")
        .expect("独立有效端口应返回结构化结果");
    let value = parse(&raw);

    assert_eq!(primary_calls.load(Ordering::SeqCst), 1);
    assert_eq!(secondary_calls.load(Ordering::SeqCst), 1);
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["capability"], "session.dual_channel");
    assert_eq!(value["truncated"], false);
    assert_eq!(value["redacted"], true);
    assert_eq!(value["data"]["ok"], true);
    assert_eq!(value["data"]["a"]["ok"], true);
    assert_eq!(value["data"]["a"]["status"], "ok");
    assert_eq!(value["data"]["b"]["ok"], true);
    assert_eq!(value["data"]["b"]["status"], "ok");
    assert_eq!(value["data"]["a"]["version"], "[redacted]");
    let secondary_version = value["data"]["b"]["version"].as_str().expect("次通道版本");
    assert!(secondary_version.contains("[redacted]"));
    assert!(!raw.contains("season"));
    assert!(!raw.contains("/home/alice"));
    assert_no_port_exposure(&raw, &value, &[primary.port, secondary.port]);

    primary.stop().await;
    secondary.stop().await;
}

#[tokio::test]
async fn either_unavailable_channel_never_reports_an_all_ok_result() {
    let healthy_calls = Arc::new(AtomicUsize::new(0));
    let unavailable_calls = Arc::new(AtomicUsize::new(0));
    let healthy =
        StubServer::start(HealthStub::healthy("healthy-3", Arc::clone(&healthy_calls))).await;
    let unavailable = StubServer::start(HealthStub {
        ok: true,
        version: "unavailable-hidden".to_owned(),
        barrier: None,
        failure: Some(tonic::Code::Unavailable),
        calls: Arc::clone(&unavailable_calls),
    })
    .await;

    let raw = run(healthy.port, unavailable.port)
        .await
        .expect("单路不可用仍应返回 A/B 结构化状态");
    let value = parse(&raw);
    assert_eq!(value["data"]["ok"], false);
    assert_eq!(value["data"]["a"]["ok"], true);
    assert_eq!(value["data"]["a"]["status"], "ok");
    assert_eq!(value["data"]["b"]["ok"], false);
    assert_eq!(value["data"]["b"]["status"], "error");
    assert_eq!(value["data"]["b"]["error"], "MCP_READ_UNAVAILABLE");
    assert!(value["data"]["b"].get("version").is_none());
    assert_no_port_exposure(&raw, &value, &[healthy.port, unavailable.port]);

    let raw = run(unavailable.port, healthy.port)
        .await
        .expect("反向单路不可用仍应返回 A/B 结构化状态");
    let value = parse(&raw);
    assert_eq!(value["data"]["ok"], false);
    assert_eq!(value["data"]["a"]["ok"], false);
    assert_eq!(value["data"]["a"]["status"], "error");
    assert_eq!(value["data"]["a"]["error"], "MCP_READ_UNAVAILABLE");
    assert_eq!(value["data"]["b"]["ok"], true);
    assert_eq!(value["data"]["b"]["status"], "ok");
    assert_no_port_exposure(&raw, &value, &[healthy.port, unavailable.port]);

    assert_eq!(healthy_calls.load(Ordering::SeqCst), 2);
    assert_eq!(unavailable_calls.load(Ordering::SeqCst), 2);
    healthy.stop().await;
    unavailable.stop().await;
}

#[tokio::test]
async fn unhealthy_and_rejected_channels_keep_distinct_status_and_hide_server_text() {
    let primary_calls = Arc::new(AtomicUsize::new(0));
    let secondary_calls = Arc::new(AtomicUsize::new(0));
    let primary = StubServer::start(HealthStub {
        ok: false,
        version: "primary-unhealthy".to_owned(),
        barrier: None,
        failure: None,
        calls: primary_calls,
    })
    .await;
    let secondary = StubServer::start(HealthStub {
        ok: true,
        version: "secondary-hidden".to_owned(),
        barrier: None,
        failure: Some(tonic::Code::PermissionDenied),
        calls: secondary_calls,
    })
    .await;

    let raw = run(primary.port, secondary.port)
        .await
        .expect("服务端拒绝应映射到结构化通道错误");
    let value = parse(&raw);
    assert_eq!(value["data"]["ok"], false);
    assert_eq!(value["data"]["a"]["ok"], false);
    assert_eq!(value["data"]["a"]["status"], "unhealthy");
    assert_eq!(value["data"]["a"]["version"], "primary-unhealthy");
    assert!(value["data"]["a"].get("error").is_none());
    assert_eq!(value["data"]["b"]["ok"], false);
    assert_eq!(value["data"]["b"]["status"], "error");
    assert_eq!(value["data"]["b"]["error"], "MCP_READ_REJECTED");
    assert!(value["data"]["b"].get("version").is_none());
    assert!(!raw.contains("server secret"));
    assert_no_port_exposure(&raw, &value, &[primary.port, secondary.port]);

    primary.stop().await;
    secondary.stop().await;
}

#[tokio::test]
async fn zero_or_duplicate_ports_are_rejected_before_connecting() {
    for (primary, secondary) in [(0, 1), (1, 0), (u16::MAX, u16::MAX)] {
        let error = run(primary, secondary)
            .await
            .expect_err("无效双通道端口应拒绝");
        assert_eq!(error, "MCP_READ_ARGUMENT");
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let server = StubServer::start(HealthStub::healthy("duplicate", Arc::clone(&calls))).await;
    let error = run(server.port, server.port)
        .await
        .expect_err("同端口不能冒充独立双通道");
    assert_eq!(error, "MCP_READ_ARGUMENT");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    server.stop().await;
}
