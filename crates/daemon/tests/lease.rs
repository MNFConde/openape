//! 两个独立 gRPC 连接争用同一 UDP 会话。拒绝时直接读回核对 ECU 内存。
#![allow(clippy::expect_used)]
#[path = "support/test_server.rs"]
mod test_server;
use test_server::TestServer;

use clap::Parser;
use openape_daemon::{boot, server};
use openape_diag::Metrics;
use openape_proto::{
    self as p, control_client::ControlClient, interaction_client::InteractionClient,
    session_client::SessionClient, write_client::WriteClient, write_lease_client::WriteLeaseClient,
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
fn interactive<T>(msg: T, token: &str) -> Request<T> {
    let mut req = Request::new(msg);
    req.metadata_mut()
        .insert("x-openape-interaction", token.parse().expect("交互令牌"));
    req
}
fn interactive_signed<T>(msg: T, interaction: &str, lease: &str) -> Request<T> {
    let mut req = interactive(msg, interaction);
    req.metadata_mut()
        .insert("x-openape-lease", lease.parse().expect("写权令牌"));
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
    let task = TestServer::start(listener, app);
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
    drop((a, b, writer, reader, control));
    task.stop().await;
    slave.abort();
    let _ = slave.await;
    std::fs::remove_dir_all(dir).expect("清理");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interaction_lease_blocks_anonymous_operations_and_human_takeover_resets_write_lease() {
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
    let dir =
        std::env::temp_dir().join(format!("openape-lease-interaction-{}", std::process::id()));
    std::fs::create_dir(&dir).expect("独占临时目录");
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
    let active_addr = listener.local_addr().expect("地址");
    let url = format!("http://{active_addr}");
    let task = TestServer::start(listener, app);
    let mut cli_interaction = InteractionClient::connect(url.clone())
        .await
        .expect("CLI 交互");
    let mut human_interaction = InteractionClient::connect(url.clone())
        .await
        .expect("人工交互");
    let mut lease = WriteLeaseClient::connect(url.clone()).await.expect("写权");
    let mut writer = WriteClient::connect(url.clone()).await.expect("写");
    let mut reader = SessionClient::connect(url.clone()).await.expect("会话");
    let mut control = ControlClient::connect(url).await.expect("控制");
    let empty = p::Empty {};
    assert!(
        cli_interaction
            .get_holder(empty)
            .await
            .expect("初始持有者")
            .into_inner()
            .actor
            .is_empty()
    );
    let cli_grant = cli_interaction
        .acquire(actor("cli"))
        .await
        .expect("CLI 申请交互租约")
        .into_inner();
    let cli_token = cli_grant.token;
    let cli_holder = cli_grant.holder.expect("CLI 持有者").actor;
    assert!(cli_holder.starts_with("cli:same@"));
    let heartbeat = cli_interaction
        .heartbeat(interactive(empty, &cli_token))
        .await
        .expect("CLI 心跳")
        .into_inner();
    assert_eq!(heartbeat.actor, cli_holder);
    assert!(heartbeat.remaining_ms > 0);
    assert_eq!(
        cli_interaction
            .get_holder(interactive(empty, &cli_token))
            .await
            .expect("查询持有者")
            .into_inner()
            .actor,
        cli_holder
    );
    let err = control.disconnect(empty).await.expect_err("匿名断开");
    assert_eq!(err.code(), Code::PermissionDenied);
    let err = lease
        .take_over(actor("human"))
        .await
        .expect_err("匿名旧写权接管");
    assert_eq!(err.code(), Code::PermissionDenied);
    let health = reader.health(empty).await.expect("健康检查").into_inner();
    assert!(health.ok);
    assert!(!health.version.is_empty());
    let forged = lease
        .acquire(interactive(actor("human"), &cli_token))
        .await
        .expect_err("交互方不得伪造人工写权署名");
    assert_eq!(forged.code(), Code::PermissionDenied);
    let write_grant = lease
        .acquire(interactive(actor("cli"), &cli_token))
        .await
        .expect("同主申请写权")
        .into_inner();
    let write_token = write_grant.token;
    assert_ne!(write_token, cli_token);
    assert_eq!(write_grant.holder.expect("写权持有者").actor, cli_holder);
    let numbered = |write| {
        let mut req = interactive_signed(write, &cli_token, &write_token);
        req.metadata_mut()
            .insert("x-openape-request-id", 17u64.into());
        req
    };
    for _ in 0..2 {
        let written = writer
            .write_memory(numbered(write()))
            .await
            .expect("同号写入")
            .into_inner();
        assert_eq!(written.after_hex, "01 02");
    }
    let mut changed = write();
    changed.data_hex = "0304".into();
    assert_eq!(
        writer
            .write_memory(numbered(changed))
            .await
            .expect_err("同号异参")
            .code(),
        Code::AlreadyExists
    );
    assert_eq!(
        writer
            .list_audit(empty)
            .await
            .expect("审计")
            .into_inner()
            .entries
            .len(),
        1
    );
    let mut stale = Request::new(actor("human"));
    stale.metadata_mut().insert(
        "x-openape-expected-session",
        "expired-session".parse().expect("标识"),
    );
    assert_eq!(
        human_interaction
            .take_over(stale)
            .await
            .expect_err("过期确认")
            .code(),
        Code::Aborted
    );
    assert_eq!(
        cli_interaction
            .get_holder(empty)
            .await
            .expect("旧持有者未被抢占")
            .into_inner()
            .actor,
        cli_holder
    );
    let human_grant = human_interaction
        .take_over(actor("human"))
        .await
        .expect("人工交互接管")
        .into_inner();
    let human_token = human_grant.token;
    let human_holder = human_grant.holder.expect("人工持有者").actor;
    assert!(human_holder.starts_with("human:same@"));
    assert_ne!(human_token, cli_token);
    let err = cli_interaction
        .heartbeat(interactive(empty, &cli_token))
        .await
        .expect_err("旧交互令牌心跳");
    assert_eq!(err.code(), Code::PermissionDenied);
    assert_eq!(
        err.metadata().get("x-openape-reason").expect("原因"),
        "lease_taken_over"
    );
    let err = control
        .disconnect(interactive(empty, &cli_token))
        .await
        .expect_err("旧交互令牌断开");
    assert_eq!(err.code(), Code::PermissionDenied);
    assert_eq!(
        err.metadata().get("x-openape-reason").expect("原因"),
        "lease_taken_over"
    );
    assert!(
        lease
            .get_holder(interactive(empty, &human_token))
            .await
            .expect("写权持有者")
            .into_inner()
            .actor
            .is_empty()
    );
    let err = writer
        .write_memory(interactive_signed(write(), &human_token, &write_token))
        .await
        .expect_err("旧写权令牌");
    assert_eq!(err.code(), Code::PermissionDenied);
    assert_eq!(
        err.metadata().get("x-openape-reason").expect("原因"),
        "lease_invalid_token"
    );
    assert_eq!(
        reader
            .read_memory(interactive(
                p::ReadRequest {
                    address: "0x1000".into(),
                    len: 2,
                },
                &human_token,
            ))
            .await
            .expect("拒写后读回")
            .into_inner()
            .data_hex,
        "01 02"
    );
    assert_eq!(
        human_interaction
            .get_holder(interactive(empty, &human_token))
            .await
            .expect("接管后持有者")
            .into_inner()
            .actor,
        human_holder
    );
    let current_write = lease
        .acquire(interactive(actor("human"), &human_token))
        .await
        .expect("接管人申请写权")
        .into_inner();
    cli_interaction
        .release(interactive(empty, &cli_token))
        .await
        .expect_err("旧会话迟到释放不能清掉新持有者");
    assert_eq!(
        lease
            .get_holder(empty)
            .await
            .expect("新写权仍在")
            .into_inner()
            .actor,
        human_holder
    );
    control
        .disconnect(interactive(empty, &human_token))
        .await
        .expect("主动断链");
    assert!(
        lease
            .get_holder(empty)
            .await
            .expect("断链清写权")
            .into_inner()
            .actor
            .is_empty()
    );
    assert_eq!(
        human_interaction
            .heartbeat(interactive(empty, &human_token))
            .await
            .expect("断链保留交互心跳")
            .into_inner()
            .actor,
        human_holder
    );
    lease
        .release(interactive_signed(
            empty,
            &human_token,
            &current_write.token,
        ))
        .await
        .expect_err("断链前的写权失效");
    human_interaction
        .release(interactive(empty, &human_token))
        .await
        .expect("接管人释放");
    assert!(
        human_interaction
            .get_holder(empty)
            .await
            .expect("释放后持有者")
            .into_inner()
            .actor
            .is_empty()
    );
    drop((
        cli_interaction,
        human_interaction,
        lease,
        writer,
        reader,
        control,
    ));
    task.stop().await;
    slave.abort();
    let _ = slave.await;
    assert_listener_closed(active_addr).await;
    drop(
        tokio::net::UdpSocket::bind(addr)
            .await
            .expect("模拟端原址应可重绑"),
    );
    let interactions = std::fs::read_to_string(dir.join("interaction.jsonl")).expect("交互审计");
    assert_eq!(interactions.matches("rpc_ok").count(), 1);
    assert!(interactions.contains(&cli_holder) && interactions.contains(&human_holder));
    for secret in [&cli_token, &human_token, &write_token] {
        assert!(!interactions.contains(secret));
    }
    let audit = std::fs::read_to_string(dir.join("takeover.jsonl")).expect("接管审计");
    assert_eq!(audit.lines().count(), 1);
    assert!(!audit.contains(&cli_token) && !audit.contains(&human_token));
    assert!(!dir.join("takeover.pending").exists());

    // 启动恢复不能先发 CONNECT 再进入隔离。
    let probe = tokio::net::UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("隔离探针");
    std::fs::write(dir.join("takeover.pending"), "interrupted").expect("中断标记");
    let restart = boot::Args::parse_from([
        "openaped",
        "--xcp-udp",
        &probe.local_addr().expect("探针").to_string(),
        "--state-dir",
        dir.to_str().expect("目录"),
    ]);
    let isolated = boot::build_state(&restart, Arc::new(Metrics::new()))
        .await
        .expect("隔离启动");
    assert_eq!(
        probe.try_recv(&mut [0; 32]).expect_err("零下发").kind(),
        std::io::ErrorKind::WouldBlock
    );
    let isolated_app = server::build_router(isolated, &dir.join("empty"));
    let isolated_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("隔离绑定");
    let isolated_addr = isolated_listener.local_addr().expect("隔离地址");
    let isolated_url = format!("http://{isolated_addr}");
    let isolated_task = TestServer::start(isolated_listener, isolated_app);
    let mut isolated_session = SessionClient::connect(isolated_url.clone())
        .await
        .expect("隔离会话");
    let mut isolated_control = ControlClient::connect(isolated_url.clone())
        .await
        .expect("隔离控制");
    let mut isolated_write = WriteClient::connect(isolated_url.clone())
        .await
        .expect("隔离写入");
    let mut isolated_lease = WriteLeaseClient::connect(isolated_url.clone())
        .await
        .expect("隔离写权");
    let mut isolated_interaction = InteractionClient::connect(isolated_url)
        .await
        .expect("隔离交互");
    let health = isolated_session
        .health(p::Empty {})
        .await
        .expect("隔离期健康检查可查")
        .into_inner();
    assert!(health.ok);
    assert!(!health.version.is_empty());
    let audit = isolated_write
        .list_audit(p::Empty {})
        .await
        .expect("隔离期审计可查")
        .into_inner();
    assert_eq!(audit.entries.len(), 1);
    assert_eq!(audit.entries[0].actor, cli_holder);
    let err = isolated_control
        .connect_ecu(p::Empty {})
        .await
        .expect_err("隔离期禁止主动连接");
    assert_eq!(err.code(), Code::FailedPrecondition);
    let err = isolated_lease
        .take_over(signed(actor("human"), &write_token))
        .await
        .expect_err("隔离期拒绝旧写权接管");
    assert_eq!(err.code(), Code::FailedPrecondition);
    let err = isolated_interaction
        .acquire(actor("human"))
        .await
        .expect_err("隔离期拒绝交互申请");
    assert_eq!(err.code(), Code::FailedPrecondition);
    assert_eq!(
        probe.try_recv(&mut [0; 32]).expect_err("仍零下发").kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop((
        isolated_session,
        isolated_control,
        isolated_write,
        isolated_lease,
        isolated_interaction,
    ));
    isolated_task.stop().await;
    assert_listener_closed(isolated_addr).await;
    let probe_addr = probe.local_addr().expect("隔离探针地址");
    drop(probe);
    drop(
        tokio::net::UdpSocket::bind(probe_addr)
            .await
            .expect("隔离探针应释放端口"),
    );
    std::fs::remove_dir_all(dir).expect("清理");
}

// 短命服务可能在诊断监护两次采样之间完成，按实际绑定的端点分别核实。
async fn assert_listener_closed(addr: std::net::SocketAddr) {
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::net::TcpStream::connect(addr),
    )
    .await
    .expect("检查关闭不能超时")
    .expect_err("关闭后不得再接受连接");
    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionRefused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_rejects_old_interaction_and_write_tokens_without_device_writes() {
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
    let dir = std::env::temp_dir().join(format!("openape-lease-restart-{}", std::process::id()));
    std::fs::create_dir(&dir).expect("独占临时目录");
    let empty = p::Empty {};

    let (old_interaction, old_write, holder) = {
        let args = boot::Args::parse_from([
            "openaped",
            "--xcp-udp",
            &addr.to_string(),
            "--state-dir",
            dir.to_str().expect("目录"),
        ]);
        let state = boot::build_state(&args, Arc::new(Metrics::new()))
            .await
            .expect("首次启动");
        let app = server::build_router(state, &dir.join("empty"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定");
        let url = format!("http://{}", listener.local_addr().expect("地址"));
        let first_server = TestServer::start(listener, app);
        let mut interaction = InteractionClient::connect(url.clone()).await.expect("交互");
        let mut lease = WriteLeaseClient::connect(url.clone()).await.expect("写权");
        let mut writer = WriteClient::connect(url).await.expect("写");
        let interaction_grant = interaction
            .acquire(actor("cli"))
            .await
            .expect("交互租约")
            .into_inner();
        let write_grant = lease
            .acquire(interactive(actor("cli"), &interaction_grant.token))
            .await
            .expect("写权租约")
            .into_inner();
        let holder = interaction_grant.holder.expect("持有者").actor;
        assert_eq!(write_grant.holder.expect("写权持有者").actor, holder);
        assert_ne!(write_grant.token, interaction_grant.token);
        let baseline = writer
            .write_memory(interactive_signed(
                write(),
                &interaction_grant.token,
                &write_grant.token,
            ))
            .await
            .expect("重启前写入")
            .into_inner();
        assert_eq!(baseline.after_hex, "01 02");
        drop(writer);
        drop(lease);
        drop(interaction);
        first_server.stop().await;
        (interaction_grant.token, write_grant.token, holder)
    };

    let args = boot::Args::parse_from([
        "openaped",
        "--xcp-udp",
        &addr.to_string(),
        "--state-dir",
        dir.to_str().expect("目录"),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("真实重启");
    let app = server::build_router(state, &dir.join("empty"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("重启绑定");
    let url = format!("http://{}", listener.local_addr().expect("重启地址"));
    let restarted_server = TestServer::start(listener, app);
    let mut interaction = InteractionClient::connect(url.clone())
        .await
        .expect("重启交互");
    let mut writer = WriteClient::connect(url.clone()).await.expect("重启写");
    let mut reader = SessionClient::connect(url.clone()).await.expect("重启读");
    let mut control = ControlClient::connect(url).await.expect("重启控制");

    let err = interaction
        .heartbeat(interactive(empty, &old_interaction))
        .await
        .expect_err("旧交互令牌心跳必须拒绝");
    assert_eq!(err.code(), Code::PermissionDenied);
    assert_eq!(
        err.metadata().get("x-openape-reason").expect("原因"),
        "lease_invalid_token"
    );

    let err = control
        .disconnect(interactive(empty, &old_interaction))
        .await
        .expect_err("旧交互令牌操作必须拒绝");
    assert_eq!(err.code(), Code::PermissionDenied);
    assert_eq!(
        err.metadata().get("x-openape-reason").expect("原因"),
        "lease_invalid_token"
    );

    let fresh = interaction
        .acquire(actor("cli"))
        .await
        .expect("重启后申请")
        .into_inner();
    let mut overwrite = write();
    overwrite.data_hex = "0304".into();
    let err = writer
        .write_memory(interactive_signed(overwrite, &fresh.token, &old_write))
        .await
        .expect_err("旧写令牌必须拒绝");
    assert_eq!(err.code(), Code::PermissionDenied);
    assert_eq!(
        err.metadata().get("x-openape-reason").expect("原因"),
        "lease_invalid_token"
    );

    let read = reader
        .read_memory(interactive(
            p::ReadRequest {
                address: "0x1000".into(),
                len: 2,
            },
            &fresh.token,
        ))
        .await
        .expect("重启后读回")
        .into_inner();
    assert_eq!(read.data_hex, "01 02", "重启后旧令牌尝试不得写入设备");
    let audit = writer
        .list_audit(empty)
        .await
        .expect("重启后审计")
        .into_inner();
    assert_eq!(audit.entries.len(), 1, "重启后拒绝不得追加成功写审计");
    assert_eq!(audit.entries[0].actor, holder);

    drop((interaction, writer, reader, control));
    restarted_server.stop().await;
    slave.abort();
    let _ = slave.await;
    std::fs::remove_dir_all(dir).expect("清理");
}
