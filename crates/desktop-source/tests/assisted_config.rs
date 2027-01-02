//! 受控配置 RPC 的 daemon 联测：审批撤回发生在提交前时，租约释放且配置不变。

use std::sync::Arc;

use openape_daemon::service::{AppState, OpenApeService};
use openape_desktop_source::assist_transaction::{self, ConfigTransactionBinding};
use openape_diag::Metrics;
use openape_proto as p;
use openape_proto::{
    adapter_config_server::AdapterConfigServer, interaction_server::InteractionServer,
};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;

const DRAFT: &str = r#"
schema_version = 2
channel = "vcan0"

[adapter]
source_id = "assisted-test"

[[adapter.fields]]
id = "rpm"
can_id = 0x123
extended = false
frame_len = 8
start_bit = 0
width = 16
endian = "little"
signed = false
scale = 0.5
"#;

#[tokio::test]
async fn takeover_guard_cancels_before_apply_and_releases_real_leases() {
    let mut state = AppState::idle(Arc::new(Metrics::new()));
    let dir = std::env::temp_dir().join(format!(
        "openape-assisted-config-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("测试状态目录");
    state.bind_state_dir(&dir).expect("绑定 daemon 状态目录");
    let service = OpenApeService::new(Arc::new(state));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("daemon 测试监听");
    let port = listener.local_addr().expect("daemon 测试地址").port();
    let (stop, stopped) = oneshot::channel::<()>();
    let shutdown = tokio::spawn(async move {
        Server::builder()
            .add_service(InteractionServer::new(service.clone()))
            .add_service(p::adapter_server::AdapterServer::new(service.clone()))
            .add_service(AdapterConfigServer::new(service))
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = stopped.await;
            })
            .await
            .expect("daemon 联测服务");
    });

    // 让 tonic listener 完成 accept 初始化，再确认人工撤回只阻止提交。
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let mut config =
        p::adapter_config_client::AdapterConfigClient::connect(format!("http://127.0.0.1:{port}"))
            .await
            .expect("连接 daemon");
    let before = config
        .effective(p::Empty {})
        .await
        .expect("读取初始有效配置")
        .into_inner();
    let mut binding = ConfigTransactionBinding::capture(port)
        .await
        .expect("配置事务联验");
    let result = assist_transaction::apply_config(
        port,
        "ai",
        "mcp",
        "guard-cancel",
        &binding,
        DRAFT,
        || async { Ok(false) },
    )
    .await;
    assert!(
        matches!(result, Err(ref error) if error.starts_with("MCP_STOP")),
        "{result:?}"
    );

    let after = config
        .effective(p::Empty {})
        .await
        .expect("回读有效配置")
        .into_inner();
    assert_eq!(
        after.config_revision, before.config_revision,
        "撤回不得改变配置代次"
    );
    assert_eq!(after.digest, before.digest, "撤回不得改变有效配置");

    // 预检须拒绝旧实例。
    binding.instance_id.push_str("-stale");
    let apply_denied = assist_transaction::apply_config(
        port,
        "ai",
        "mcp",
        "apply-stale-instance",
        &binding,
        DRAFT,
        || async { Ok(true) },
    )
    .await;
    assert!(apply_denied.is_err(), "旧实例 Apply 必须被 daemon 拒绝");
    let rollback_denied = assist_transaction::rollback_config(
        port,
        "ai",
        "mcp",
        "rollback-stale-instance",
        &binding,
        || async { Ok(true) },
    )
    .await;
    assert!(
        rollback_denied.is_err(),
        "旧实例 Rollback 必须被 daemon 拒绝"
    );
    let after_rejected_rpcs = config
        .effective(p::Empty {})
        .await
        .expect("拒绝后回读有效配置")
        .into_inner();
    assert_eq!(after_rejected_rpcs.config_revision, before.config_revision);
    assert_eq!(after_rejected_rpcs.digest, before.digest);

    let binding = ConfigTransactionBinding::capture(port)
        .await
        .expect("配置事务联验");
    let receipt = assist_transaction::apply_config(
        port,
        "ai",
        "mcp",
        "apply-ok",
        &binding,
        DRAFT,
        || async { Ok(true) },
    )
    .await
    .expect("配置事务联验");
    let applied = config
        .effective(p::Empty {})
        .await
        .expect("配置事务联验")
        .into_inner();
    assert!(applied.config_revision > before.config_revision);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&receipt).expect("配置事务联验")["digest"],
        applied.digest
    );
    let binding = ConfigTransactionBinding::capture(port)
        .await
        .expect("配置事务联验");
    assist_transaction::rollback_config(port, "ai", "mcp", "rollback-ok", &binding, || async {
        Ok(true)
    })
    .await
    .expect("配置事务联验");
    let restored = config
        .effective(p::Empty {})
        .await
        .expect("配置事务联验")
        .into_inner();
    assert!(restored.config_revision > applied.config_revision);
    assert_eq!(restored.digest, before.digest);
    let mut interaction =
        p::interaction_client::InteractionClient::connect(format!("http://127.0.0.1:{port}"))
            .await
            .expect("重新连接交互服务");
    let grant = interaction
        .acquire(p::ActorRequest {
            kind: "human".into(),
            name: "reviewer".into(),
        })
        .await
        .expect("交互租约应已释放")
        .into_inner();
    assert!(!grant.token.is_empty());

    let _ = stop.send(());
    shutdown.await.expect("daemon 联测任务");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn remote_path_text_is_rejected_as_non_config_input_before_guard() {
    let called = std::sync::atomic::AtomicBool::new(false);
    let binding = ConfigTransactionBinding {
        instance_id: "instance-test".into(),
        expected_revision: 0,
        expected_epoch: None,
    };
    let result = assist_transaction::apply_config(
        1,
        "ai",
        "mcp",
        "path-check",
        &binding,
        "https://example.invalid/config.toml",
        || {
            called.store(true, std::sync::atomic::Ordering::SeqCst);
            async { Ok(true) }
        },
    )
    .await;
    assert_eq!(result, Err("MCP_ARGUMENT".into()));
    assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
}
