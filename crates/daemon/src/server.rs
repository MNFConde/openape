//! 单端口托管：同一个监听口同时服务 gRPC、grpc-web 与静态页。
//!
//! D-05 的三条约束都落在这里：
//!
//! 1. `GrpcWebLayer` —— 浏览器只会发 HTTP/1.1 的 grpc-web，服务端要能翻译；
//! 2. `accept_http1` —— 用 axum 的 `serve`（hyper 自动协商 h1/h2）而不是
//!    `tonic::transport::Server`，否则 HTTP/1.1 请求在协议层就被拒；
//! 3. Body 双向转换 —— grpc-web 的请求/响应体与 hyper 的 `Body` 不是同一个
//!    类型，交给 tonic-web 适配。
//!
//! 静态页与 API 同源是前端纪律的前提（[13-deployment]）：前端只写相对路径，
//! 才不会在浏览器里撞上跨域预检。
//!
//! [13-deployment]: ../../docs/13-deployment.md

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use openape_proto as proto;
use tonic::service::Routes;
use tonic_web::GrpcWebLayer;
use tower::ServiceBuilder;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

use crate::service::{AppState, OpenApeService};

/// 按域拆分的 gRPC service 路径前缀。网关按这些前缀授予只读、可写与可录制权限。
///
/// 不按前缀 strip 路由：gRPC 的路径就是方法全名，剥掉前缀服务端就认不出了。
const GRPC_PREFIXES: [&str; 21] = [
    "/openape.v1.Interaction",
    "/openape.v1.TaskHistory",
    "/openape.v1.ScriptRuntime",
    "/openape.v1.CheckedCalibration",
    "/openape.v1.Session",
    "/openape.v1.Write",
    "/openape.v1.Calibration",
    "/openape.v1.CalibrationView",
    "/openape.v1.Recording",
    "/openape.v1.Observation",
    "/openape.v1.Telemetry",
    "/openape.v1.Adapter",
    "/openape.v1.AdapterConfig",
    "/openape.v1.Project",
    "/openape.v1.ProjectLoader",
    "/openape.v1.Catalog",
    "/openape.v1.Configuration",
    "/openape.v1.Control",
    "/openape.v1.DaqEvents",
    "/openape.v1.WriteLease",
    "/openape.v1.Metrics",
];

/// 组装整个应用。
///
/// `static_dir` 不存在时不报错：API 照常可用，静态路由返回一句人话提示。
pub fn build_router(state: Arc<AppState>, static_dir: &Path) -> Router {
    let service = OpenApeService::new(Arc::clone(&state));
    let routes = Routes::new(proto::session_server::SessionServer::new(service.clone()))
        .add_service(proto::task_history_server::TaskHistoryServer::new(
            service.clone(),
        ))
        .add_service(proto::interaction_server::InteractionServer::new(
            service.clone(),
        ))
        .add_service(proto::script_runtime_server::ScriptRuntimeServer::new(
            service.clone(),
        ))
        .add_service(
            proto::checked_calibration_server::CheckedCalibrationServer::new(service.clone()),
        )
        .add_service(proto::write_server::WriteServer::new(service.clone()))
        .add_service(proto::recording_server::RecordingServer::new(
            service.clone(),
        ))
        .add_service(proto::project_loader_server::ProjectLoaderServer::new(
            service.clone(),
        ))
        .add_service(proto::catalog_server::CatalogServer::new(service.clone()))
        .add_service(proto::project_server::ProjectServer::new(service.clone()))
        .add_service(proto::configuration_server::ConfigurationServer::new(
            service.clone(),
        ))
        .add_service(proto::daq_events_server::DaqEventsServer::new(
            service.clone(),
        ))
        .add_service(proto::control_server::ControlServer::new(service.clone()))
        .add_service(proto::write_lease_server::WriteLeaseServer::new(
            service.clone(),
        ))
        .add_service(proto::telemetry_server::TelemetryServer::new(
            service.clone(),
        ))
        .add_service(proto::observation_server::ObservationServer::new(
            service.clone(),
        ))
        .add_service(proto::adapter_config_server::AdapterConfigServer::new(
            service.clone(),
        ))
        .add_service(proto::adapter_server::AdapterServer::new(service.clone()))
        .add_service(proto::calibration_view_server::CalibrationViewServer::new(
            service.clone(),
        ))
        .add_service(proto::calibration_server::CalibrationServer::new(
            service.clone(),
        ))
        .add_service(proto::metrics_server::MetricsServer::new(service));
    let grpc = ServiceBuilder::new()
        .layer(GrpcWebLayer::new())
        .service(routes);

    let mut router = Router::new().route("/healthz", get(healthz));
    for prefix in GRPC_PREFIXES {
        router = router.route_service(&format!("{prefix}/{{*rest}}"), grpc.clone());
    }
    router
        .route_layer(axum::middleware::from_fn_with_state(
            state,
            crate::interaction::guard,
        ))
        .fallback_service(static_files(static_dir))
        .layer(TraceLayer::new_for_http())
}

/// 存活探针。不碰硬件、不读指标，网关与运维只关心进程还在不在。
async fn healthz() -> &'static str {
    "ok\n"
}

fn static_files(static_dir: &Path) -> Router {
    if static_dir.is_dir() {
        let index = static_dir.join("index.html");
        Router::new()
            .fallback_service(ServeDir::new(static_dir).not_found_service(ServeFile::new(index)))
    } else {
        // 前端还没构建：给一句可操作的提示，而不是 404。
        let hint = format!(
            "前端未构建：{} 不存在。先在 ui/ 下运行 npm run build。\n",
            static_dir.display()
        );
        Router::new().fallback(move || {
            let hint = hint.clone();
            async move { hint }
        })
    }
}
