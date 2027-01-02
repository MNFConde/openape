//! 工程配置与控制动作的真实回环契约。
#![allow(clippy::expect_used)]

use openape_desktop_source::settings::{Action, Snapshot, execute};
use openape_proto::{
    self as p,
    catalog_server::{Catalog, CatalogServer},
    configuration_server::{Configuration, ConfigurationServer},
    control_server::{Control, ControlServer},
    project_loader_server::{ProjectLoader, ProjectLoaderServer},
};
use std::{
    net::TcpListener,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

#[derive(Clone, Copy, Default)]
struct Faults {
    load_project: Option<&'static str>,
    connect: Option<&'static str>,
    disconnect: Option<&'static str>,
    set_config: Option<&'static str>,
    set_capture: Option<&'static str>,
    get_config: Option<&'static str>,
    list_measurements: Option<&'static str>,
}

#[derive(Clone)]
struct Mock {
    faults: Faults,
    calls: Arc<Mutex<Vec<String>>>,
}

impl Mock {
    fn new(faults: Faults) -> Self {
        Self {
            faults,
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn record(&self, call: impl Into<String>) {
        self.calls.lock().expect("调用记录锁").push(call.into());
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("调用记录锁").clone()
    }

    fn configuration() -> p::EffectiveConfig {
        p::EffectiveConfig {
            schema_version: 1,
            backend: "udp".to_owned(),
            channel: "demo".to_owned(),
            xcp_udp: "127.0.0.1:5555".to_owned(),
            daq_event: 7,
            address_extension: 2,
            ..Default::default()
        }
    }

    fn project_items() -> p::ProjectItems {
        p::ProjectItems {
            items: vec![
                p::ProjectItem {
                    id: "xcp:obs_flags".to_owned(),
                    alias: "Flags".to_owned(),
                    unit: "bit".to_owned(),
                    meaning: "状态位".to_owned(),
                    default_period_us: 10_000,
                    values: vec![
                        p::ValueLabel {
                            raw: 0,
                            label: "off".to_owned(),
                        },
                        p::ValueLabel {
                            raw: 1,
                            label: "on".to_owned(),
                        },
                    ],
                    ..Default::default()
                },
                p::ProjectItem {
                    id: "xcp:obs_rpm".to_owned(),
                    alias: "转速".to_owned(),
                    unit: "rpm".to_owned(),
                    meaning: "发动机转速".to_owned(),
                    default_period_us: 20_000,
                    ..Default::default()
                },
            ],
            notes: vec!["示例".to_owned()],
        }
    }
}

#[tonic::async_trait]
impl Configuration for Mock {
    async fn get_config(
        &self,
        _: Request<p::Empty>,
    ) -> Result<Response<p::EffectiveConfig>, Status> {
        self.record("get_config");
        if let Some(message) = self.faults.get_config {
            return Err(Status::unavailable(message));
        }
        Ok(Response::new(Self::configuration()))
    }

    async fn set_config(
        &self,
        request: Request<p::ConfigDocument>,
    ) -> Result<Response<p::EffectiveConfig>, Status> {
        self.record(format!("set_config:{}", request.into_inner().toml));
        if let Some(message) = self.faults.set_config {
            return Err(Status::unavailable(message));
        }
        Ok(Response::new(Self::configuration()))
    }
}

#[tonic::async_trait]
impl Control for Mock {
    async fn connect_ecu(
        &self,
        _: Request<p::Empty>,
    ) -> Result<Response<p::SessionReport>, Status> {
        self.record("connect");
        if let Some(message) = self.faults.connect {
            return Err(Status::unavailable(message));
        }
        Ok(Response::new(p::SessionReport::default()))
    }

    async fn disconnect(&self, _: Request<p::Empty>) -> Result<Response<p::SessionReport>, Status> {
        self.record("disconnect");
        if let Some(message) = self.faults.disconnect {
            return Err(Status::unavailable(message));
        }
        Ok(Response::new(p::SessionReport::default()))
    }

    async fn set_capture(
        &self,
        request: Request<p::CaptureRequest>,
    ) -> Result<Response<p::SessionReport>, Status> {
        let request = request.into_inner();
        let lists = request
            .lists
            .iter()
            .map(|list| {
                format!(
                    "{}:{}:{}",
                    list.event,
                    list.prescaler,
                    list.measurement_ids.join(",")
                )
            })
            .collect::<Vec<_>>()
            .join("|");
        self.record(format!("set_capture:{lists}"));
        if let Some(message) = self.faults.set_capture {
            return Err(Status::unavailable(message));
        }
        Ok(Response::new(p::SessionReport::default()))
    }
}

#[tonic::async_trait]
impl ProjectLoader for Mock {
    async fn load_project(
        &self,
        _: Request<p::Empty>,
    ) -> Result<Response<p::VariableList>, Status> {
        self.record("load_project");
        if let Some(message) = self.faults.load_project {
            return Err(Status::unavailable(message));
        }
        Ok(Response::new(p::VariableList {
            loaded: true,
            ..Default::default()
        }))
    }
}

#[tonic::async_trait]
impl Catalog for Mock {
    async fn list_measurements(
        &self,
        _: Request<p::Empty>,
    ) -> Result<Response<p::ProjectItems>, Status> {
        self.record("list_measurements");
        if let Some(message) = self.faults.list_measurements {
            return Err(Status::unavailable(message));
        }
        Ok(Response::new(Self::project_items()))
    }

    async fn list_characteristics(
        &self,
        _: Request<p::Empty>,
    ) -> Result<Response<p::ProjectItems>, Status> {
        self.record("list_characteristics");
        Ok(Response::new(Self::project_items()))
    }
}

struct Harness {
    port: u16,
    mock: Mock,
    server: JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn start(faults: Faults) -> Harness {
    let mock = Mock::new(faults);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定回环端口");
    let port = listener.local_addr().expect("读取回环端口").port();
    let service = mock.clone();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(ConfigurationServer::new(service.clone()))
            .add_service(ControlServer::new(service.clone()))
            .add_service(ProjectLoaderServer::new(service.clone()))
            .add_service(CatalogServer::new(service))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .expect("tonic 回环服务应正常结束");
    });
    Harness { port, mock, server }
}

async fn call(port: u16, action: Action) -> Result<Snapshot, String> {
    tokio::time::timeout(Duration::from_secs(10), execute(port, action))
        .await
        .expect("桌面操作应在限时内返回")
}

fn assert_snapshot(snapshot: &Snapshot, result: &str) {
    assert_eq!(
        snapshot.summary,
        format!("{result}  udp demo 127.0.0.1:5555 · 默认事件 7 · 地址扩展 2  ·  工程观测量 2")
    );
    assert_eq!(snapshot.signals.len(), 2);
    assert_eq!(snapshot.characteristics.len(), 2);
    assert_eq!(snapshot.event, Some(7));

    let flags = snapshot.signals.get("xcp:obs_flags").expect("标志位");
    assert_eq!(flags.alias, "Flags");
    assert_eq!(flags.unit, "bit");
    assert_eq!(flags.meaning, "状态位");
    assert_eq!(flags.period_us, 10_000);
    assert_eq!(flags.labels.get(&0).map(String::as_str), Some("off"));
    assert_eq!(flags.labels.get(&1).map(String::as_str), Some("on"));

    let rpm = snapshot.signals.get("xcp:obs_rpm").expect("转速");
    assert_eq!(rpm.alias, "转速");
    assert_eq!(rpm.unit, "rpm");
    assert_eq!(rpm.meaning, "发动机转速");
    assert_eq!(rpm.period_us, 20_000);
    assert!(rpm.labels.is_empty());
}

#[tokio::test]
async fn every_action_uses_the_expected_loopback_rpc_and_returns_project_details() {
    let harness = start(Faults::default()).await;

    let inspected = call(harness.port, Action::Inspect)
        .await
        .expect("检查应成功");
    assert_snapshot(&inspected, "");

    let loaded = call(harness.port, Action::Load).await.expect("装载应成功");
    assert_snapshot(&loaded, "工程已装载");

    let connected = call(harness.port, Action::Connect)
        .await
        .expect("连接应成功");
    assert_snapshot(&connected, "已连接");

    let disconnected = call(harness.port, Action::Disconnect)
        .await
        .expect("断开应成功");
    assert_snapshot(&disconnected, "已断开");

    let configured = call(
        harness.port,
        Action::Configure("schema_version = 1\n".to_owned()),
    )
    .await
    .expect("配置应成功");
    assert_snapshot(&configured, "配置已替换");

    let captured = call(
        harness.port,
        Action::Capture {
            event: 3,
            divider: 5,
            ids: vec!["xcp:obs_flags".to_owned(), "xcp:obs_rpm".to_owned()],
        },
    )
    .await
    .expect("采集配置应成功");
    assert_snapshot(&captured, "采集列表已替换");

    assert_eq!(
        harness.mock.calls(),
        vec![
            "get_config",
            "list_measurements",
            "list_characteristics",
            "load_project",
            "get_config",
            "list_measurements",
            "list_characteristics",
            "connect",
            "get_config",
            "list_measurements",
            "list_characteristics",
            "disconnect",
            "get_config",
            "list_measurements",
            "list_characteristics",
            "set_config:schema_version = 1\n",
            "get_config",
            "list_measurements",
            "list_characteristics",
            "set_capture:3:5:xcp:obs_flags,xcp:obs_rpm",
            "get_config",
            "list_measurements",
            "list_characteristics",
        ]
    );
}

#[tokio::test]
async fn invalid_config_and_capture_inputs_fail_without_sending_rpcs() {
    let harness = start(Faults::default()).await;

    let empty_config = match call(harness.port, Action::Configure(" \n\t".to_owned())).await {
        Ok(_) => panic!("空白配置不能成功"),
        Err(error) => error,
    };
    assert_eq!(empty_config, "配置内容为空");

    let zero_divider = match call(
        harness.port,
        Action::Capture {
            event: 1,
            divider: 0,
            ids: vec!["xcp:obs_flags".to_owned()],
        },
    )
    .await
    {
        Ok(_) => panic!("零预分频不能成功"),
        Err(error) => error,
    };
    assert_eq!(zero_divider, "请选量并指定非零预分频");

    let empty_selection = match call(
        harness.port,
        Action::Capture {
            event: 1,
            divider: 1,
            ids: Vec::new(),
        },
    )
    .await
    {
        Ok(_) => panic!("空采集列表不能成功"),
        Err(error) => error,
    };
    assert_eq!(empty_selection, "请选量并指定非零预分频");
    assert!(harness.mock.calls().is_empty());
}

async fn expect_action_error(action: Action, faults: Faults, expected_call: &str, message: &str) {
    let harness = start(faults).await;
    let error = match call(harness.port, action).await {
        Ok(_) => panic!("服务端错误不能被吞掉"),
        Err(error) => error,
    };
    assert!(error.contains(message), "{error}");
    assert_eq!(harness.mock.calls(), vec![expected_call.to_owned()]);
}

#[tokio::test]
async fn every_action_rpc_error_is_returned_without_retry_or_follow_up_reads() {
    expect_action_error(
        Action::Load,
        Faults {
            load_project: Some("load failed"),
            ..Faults::default()
        },
        "load_project",
        "load failed",
    )
    .await;
    expect_action_error(
        Action::Connect,
        Faults {
            connect: Some("connect failed"),
            ..Faults::default()
        },
        "connect",
        "connect failed",
    )
    .await;
    expect_action_error(
        Action::Disconnect,
        Faults {
            disconnect: Some("disconnect failed"),
            ..Faults::default()
        },
        "disconnect",
        "disconnect failed",
    )
    .await;
    expect_action_error(
        Action::Configure("schema_version = 1".to_owned()),
        Faults {
            set_config: Some("set config failed"),
            ..Faults::default()
        },
        "set_config:schema_version = 1",
        "set config failed",
    )
    .await;
    expect_action_error(
        Action::Capture {
            event: 2,
            divider: 4,
            ids: vec!["xcp:obs_rpm".to_owned()],
        },
        Faults {
            set_capture: Some("set capture failed"),
            ..Faults::default()
        },
        "set_capture:2:4:xcp:obs_rpm",
        "set capture failed",
    )
    .await;
}

#[tokio::test]
async fn read_failures_are_reported_in_the_summary_without_failing_the_action() {
    let harness = start(Faults {
        get_config: Some("config unavailable"),
        list_measurements: Some("catalog unavailable"),
        ..Faults::default()
    })
    .await;

    let snapshot = call(harness.port, Action::Inspect)
        .await
        .expect("后续读取失败不应抹掉已完成的操作");
    assert_eq!(
        snapshot.summary,
        "  无法读取配置：config unavailable  ·  无法读取工程：catalog unavailable"
    );
    assert!(snapshot.signals.is_empty());
    assert_eq!(snapshot.characteristics.len(), 2);
    assert_eq!(snapshot.event, None);
    assert_eq!(
        harness.mock.calls(),
        vec!["get_config", "list_measurements", "list_characteristics"]
    );
}

#[tokio::test]
async fn an_unreachable_loopback_port_is_returned_as_an_error() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("保留临时端口");
    let port = listener.local_addr().expect("读取临时端口").port();
    drop(listener);

    let error = match call(port, Action::Inspect).await {
        Ok(_) => panic!("没有服务监听时不应成功"),
        Err(error) => error,
    };
    assert!(
        error.contains(&format!("无法连接本机服务 127.0.0.1:{port}")),
        "错误应来自连接阶段：{error}"
    );
}
