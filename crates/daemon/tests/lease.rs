//! 两个独立 gRPC 连接争用同一 UDP 会话。拒绝时直接读回核对 ECU 内存。
#![allow(clippy::expect_used)]
use clap::Parser;
use openape_daemon::{boot, server};
use openape_diag::Metrics;
use openape_proto::{
    self as p, control_client::ControlClient, session_client::SessionClient,
    write_client::WriteClient, write_lease_client::WriteLeaseClient,
};
use openape_sim_ecu::{SimEcu, SimEcuConfig};
use std::sync::Arc;
use tonic::{Code, Request};
fn signed<T>(msg: T, token: &str) -> Request<T> {
    let mut req = Request::new(msg);
    req.metadata_mut()
        .insert("x-openape-lease", token.parse().expect("令牌"));
    req
}
fn actor(kind: &str) -> p::ActorRequest {
    p::ActorRequest {
        kind: kind.into(),
        name: "same".into(),
    }
}
fn write() -> p::WriteRequest {
    p::WriteRequest {
        actor: "伪造".into(),
        address: "0x1000".into(),
        len: 2,
        data_hex: "0102".into(),
        ..Default::default()
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn competing_clients_cannot_use_a_name_or_a_retired_token_to_write() {
    let socket = Arc::new(
        tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("端口"),
    );
    let addr = socket.local_addr().expect("地址");
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(0x1000, &[7, 8]);
    let slave = tokio::spawn(openape_sim_ecu::serve_udp(
        ecu,
        socket,
        Arc::new(Metrics::new()),
        openape_xcp::eth::HeaderMode::Headerless,
    ));
    let dir = std::env::temp_dir().join(format!("openape-lease-{}", std::process::id()));
    let args = boot::Args::parse_from([
        "openaped",
        "--xcp-udp",
        &addr.to_string(),
        "--state-dir",
        dir.to_str().expect("目录"),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("启动");
    let app = server::build_router(state, &dir.join("empty"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定");
    let url = format!("http://{}", listener.local_addr().expect("地址"));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.expect("服务") });
    let mut a = WriteLeaseClient::connect(url.clone()).await.expect("人");
    let mut b = WriteLeaseClient::connect(url.clone()).await.expect("AI");
    let mut writer = WriteClient::connect(url.clone()).await.expect("写");
    let mut reader = SessionClient::connect(url.clone()).await.expect("读");
    let mut control = ControlClient::connect(url).await.expect("连接");
    let empty = p::Empty {};
    assert!(
        a.get_holder(empty)
            .await
            .expect("初始")
            .into_inner()
            .actor
            .is_empty()
    );
    let grant = a.acquire(actor("human")).await.expect("申请").into_inner();
    let old = grant.token;
    let err = b.acquire(actor("human")).await.expect_err("同名");
    assert_eq!(
        err.metadata().get("x-openape-reason").expect("原因"),
        "lease_held"
    );
    assert!(err.metadata().get("x-openape-action").is_some());
    assert_eq!(
        b.take_over(actor("ai"))
            .await
            .expect_err("AI 不可强抢")
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        writer
            .write_memory(write())
            .await
            .expect_err("无令牌")
            .code(),
        Code::PermissionDenied
    );
    let next = b
        .take_over(actor("human"))
        .await
        .expect("接管")
        .into_inner();
    assert_ne!(grant.holder, next.holder);
    assert_eq!(
        writer
            .write_memory(signed(write(), &old))
            .await
            .expect_err("旧令牌")
            .metadata()
            .get("x-openape-reason")
            .expect("原因"),
        "lease_taken_over"
    );
    let read = p::ReadRequest {
        address: "0x1000".into(),
        len: 2,
    };
    assert_eq!(
        reader
            .read_memory(read)
            .await
            .expect("拒写后读回")
            .into_inner()
            .data_hex,
        "07 08"
    );
    assert!(
        writer
            .list_audit(empty)
            .await
            .expect("审计")
            .into_inner()
            .entries
            .is_empty()
    );
    let response = writer
        .write_memory(signed(write(), &next.token))
        .await
        .expect("写")
        .into_inner();
    assert_eq!(response.after_hex, "01 02");
    let audit = writer.list_audit(empty).await.expect("审计").into_inner();
    let holder = b.get_holder(empty).await.expect("持有者").into_inner();
    assert_eq!(audit.entries[0].actor, holder.actor);
    assert!(holder.actor.starts_with("human:same@"));
    b.release(signed(empty, &next.token)).await.expect("释放");
    assert!(
        writer
            .write_memory(signed(write(), &next.token))
            .await
            .is_err()
    );
    let ai = b.acquire(actor("ai")).await.expect("让位").into_inner();
    control.disconnect(empty).await.expect("断开");
    control.connect_ecu(empty).await.expect("重连");
    assert!(
        writer
            .write_memory(signed(write(), &ai.token))
            .await
            .is_err()
    );
    assert!(
        a.get_holder(empty)
            .await
            .expect("断开让位")
            .into_inner()
            .actor
            .is_empty()
    );
    task.abort();
    slave.abort();
    let _ = task.await;
    std::fs::remove_dir_all(dir).expect("清理");
}
