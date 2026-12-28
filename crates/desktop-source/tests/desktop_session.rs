//! CLI 原进程与桌面使用同一生产路由，靠回执同步，不猜测启动时间。
#![allow(clippy::expect_used)]
use openape_daemon::{server, service::AppState};
use openape_desktop_source::settings::{access, return_to_manual};
use openape_proto as p;
use openape_workbench::Access;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    net::SocketAddr,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    task::JoinHandle,
};
use tonic::Code;

fn cli() -> OsString {
    static CLI: OnceLock<OsString> = OnceLock::new();
    CLI.get_or_init(|| {
        std::env::var_os("OPENAPE_TEST_CLI").unwrap_or_else(|| {
            // 候选验收只执行包内 CLI。单独运行此 crate 时 Cargo 不会自动构建其他包的二进制。
            let output = std::process::Command::new(env!("CARGO"))
                .args([
                    "build",
                    "--locked",
                    "-p",
                    "openape-cli",
                    "--bin",
                    "openape",
                    "--message-format=json-render-diagnostics",
                ])
                .output()
                .expect("构建 CLI");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find_map(|row| {
                    (row["target"]["name"] == "openape")
                        .then(|| row["executable"].as_str().map(OsString::from))
                        .flatten()
                })
                .expect("CLI 构建产物")
        })
    })
    .clone()
}

struct Daemon {
    addr: SocketAddr,
    dir: PathBuf,
    task: JoinHandle<()>,
}

impl Daemon {
    async fn start() -> Self {
        let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
        let dir =
            std::env::temp_dir().join(format!("openape-desktop-session-{}", state.instance()));
        std::fs::create_dir(&dir).expect("独占目录");
        state.bind_state_dir(&dir).expect("绑定目录");
        let router = server::build_router(Arc::new(state), &dir.join("missing"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定");
        let addr = listener.local_addr().expect("地址");
        let task = tokio::spawn(async move { axum::serve(listener, router).await.expect("路由") });
        Self { addr, dir, task }
    }

    async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
        assert_eq!(access(self.addr.port()).await, Access::Unknown);
        std::fs::remove_dir_all(self.dir).expect("清理");
    }
}

#[tokio::test]
async fn desktop_takeover_revokes_cli_without_replaying_changes() {
    let daemon = Daemon::start().await;
    let addr = daemon.addr;
    let mut child = tokio::process::Command::new(cli())
        .arg(format!("--via-daemon=http://{addr}"))
        .arg("session")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("CLI");
    let mut input = child.stdin.take().expect("输入");
    let mut lines = BufReader::new(child.stdout.take().expect("输出")).lines();
    tokio::time::timeout(Duration::from_secs(15), async {
        for (i, request) in [
            json!({"request_id":1,"op":"effective"}),
            json!({"request_id":2,"op":"apply","revision":0,"operation_id":"old-session","toml":"schema_version = 2\n[adapter]\nsource_id = \"stale\"\n"}),
            json!({"request_id":3,"op":"effective"}),
        ].iter().enumerate() {
            input.write_all(format!("{request}\n").as_bytes()).await.expect("命令");
            let line = lines.next_line().await.expect("通信").expect("回执");
            let row: Value = serde_json::from_str(&line).expect("JSON");
            assert_eq!(row["request_id"], i + 1);
            if i == 1 {
                assert_eq!(row["status"], "error", "{row}");
                assert_eq!(row["code"], "lease_taken_over", "{row}");
                continue;
            }
            assert_eq!(row["status"], "ok");
            assert_eq!(row["result"]["config_revision"], 0);
            if i == 0 {
                let lock = access(addr.port()).await;
                assert!(lock.restriction().is_some());
                let Access::Held(owner, _) = lock else { panic!("应显示 CLI 持有者") };
                assert!(owner.starts_with("cli:"));
                return_to_manual(addr.port(), owner).await.expect("桌面确认接管");
                assert_eq!(access(addr.port()).await, Access::Free);
            }
        }
        drop(input);
        let output = child.wait_with_output().await.expect("等待 CLI 退出");
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("已接管"));
    }).await.expect("联动超时");
    daemon.stop().await;
}

#[tokio::test]
async fn force_killed_cli_blocks_desktop_until_production_expiry() {
    let daemon = Daemon::start().await;
    let addr = daemon.addr;
    let mut child = tokio::process::Command::new(cli())
        .arg(format!("--via-daemon=http://{addr}"))
        .arg("session")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("CLI");
    let mut input = child.stdin.take().expect("输入");
    let mut lines = BufReader::new(child.stdout.take().expect("输出")).lines();
    tokio::time::timeout(Duration::from_secs(50), async {
        input
            .write_all(b"{\"request_id\":1,\"op\":\"effective\"}\n")
            .await
            .expect("命令");
        let line = lines.next_line().await.expect("通信").expect("回执");
        let row: Value = serde_json::from_str(&line).expect("JSON");
        assert_eq!(row["status"], "ok", "{row}");
        let Access::Held(owner, remaining) = access(addr.port()).await else {
            panic!("强退前应显示 CLI 持有者");
        };
        assert!(owner.starts_with("cli:"));
        assert!(remaining > 0);

        child.kill().await.expect("强退 CLI");
        assert!(!child.wait().await.expect("等待 CLI 退出").success());
        drop(input);
        drop(lines);

        let lock = access(addr.port()).await;
        assert!(lock.restriction().is_some());
        let Access::Held(still, remaining) = lock else {
            panic!("强退后未到期的旧租约仍应独占");
        };
        assert_eq!(still, owner);
        assert!(remaining > 0);

        let mut interaction =
            p::interaction_client::InteractionClient::connect(format!("http://{addr}"))
                .await
                .expect("连接交互服务");
        let error = interaction
            .acquire(p::ActorRequest {
                kind: "human".into(),
                name: "desktop".into(),
            })
            .await
            .expect_err("桌面不得绕过未到期的旧客户端租约");
        assert_eq!(error.code(), Code::AlreadyExists);
        assert_eq!(
            error.metadata().get("x-openape-reason").expect("拒绝原因"),
            "lease_held"
        );

        // 生产租约自然到期。查询不续期，等待期间不得换成其他持有者。
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            match access(addr.port()).await {
                Access::Free => break,
                Access::Held(current, _) => assert_eq!(current, owner),
                Access::Unknown => panic!("等待租约到期期间失去连接"),
            }
        }
        let grant = interaction
            .acquire(p::ActorRequest {
                kind: "human".into(),
                name: "desktop".into(),
            })
            .await
            .expect("旧租约自然到期后可重新申请")
            .into_inner();
        let mut release = tonic::Request::new(p::Empty {});
        release
            .metadata_mut()
            .insert("x-openape-interaction", grant.token.parse().expect("令牌"));
        interaction.release(release).await.expect("桌面归还交互权");
        assert_eq!(access(addr.port()).await, Access::Free);
    })
    .await
    .expect("联动超时");
    daemon.stop().await;
}
