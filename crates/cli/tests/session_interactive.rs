//! 长会话编号、断流和退出回执与 daemon 独占状态联验。
#![allow(clippy::expect_used)]

#[path = "../../daemon/tests/support/test_server.rs"]
mod test_server;
use test_server::TestServer;

use openape_daemon::{server, service::AppState};
use openape_proto as p;
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::PathBuf,
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout},
};

struct Daemon {
    addr: SocketAddr,
    dir: PathBuf,
    server: TestServer,
}

impl Daemon {
    async fn start() -> Self {
        let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
        let dir = std::env::temp_dir().join(format!("openape-session-test-{}", state.instance()));
        std::fs::create_dir(&dir).expect("独占目录");
        state.bind_state_dir(&dir).expect("绑定目录");
        let router = server::build_router(Arc::new(state), &dir.join("missing"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定");
        let addr = listener.local_addr().expect("地址");
        let server = TestServer::start(listener, router);
        Self { addr, dir, server }
    }

    async fn stop(self) {
        self.server.stop().await;
        std::fs::remove_dir_all(self.dir).expect("清理");
    }

    fn audit(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join("interaction.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("交互审计 JSON"))
            .collect()
    }

    fn accepted(&self, id: u64) -> usize {
        self.audit()
            .iter()
            .filter(|row| row["action"] == "accepted" && row["request_id"].as_u64() == Some(id))
            .count()
    }

    fn released(&self, actor: &str) -> bool {
        self.audit()
            .iter()
            .any(|row| row["action"] == "release" && row["actor"].as_str() == Some(actor))
    }
}

struct Session {
    child: Child,
    input: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Session {
    fn start(addr: SocketAddr) -> Self {
        let executable = std::env::var_os("OPENAPE_TEST_CLI")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_openape").into());
        let mut child = tokio::process::Command::new(executable)
            .arg(format!("--via-daemon=http://{addr}"))
            .args(["session", "--actor", "session-test"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("CLI");
        let input = child.stdin.take().expect("输入");
        let lines = BufReader::new(child.stdout.take().expect("输出")).lines();
        Self {
            child,
            input,
            lines,
        }
    }

    async fn send(&mut self, request: Value) -> Value {
        self.input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .expect("写请求");
        let line = tokio::time::timeout(Duration::from_secs(15), self.lines.next_line())
            .await
            .expect("等待回执超时")
            .expect("读取 stdout")
            .expect("缺少回执");
        serde_json::from_str(&line).expect("回执 JSON")
    }

    async fn finish(mut self) -> ExitStatus {
        drop(self.input);
        tokio::time::timeout(Duration::from_secs(15), self.child.wait())
            .await
            .expect("等待 CLI 退出超时")
            .expect("等待 CLI")
    }
}

fn says(row: &Value, key: &str, needle: &str) {
    let value = row[key].as_str().unwrap_or_default();
    assert!(value.contains(needle), "{key} 缺少 {needle}: {row}");
}

async fn interaction(
    addr: SocketAddr,
) -> p::interaction_client::InteractionClient<tonic::transport::Channel> {
    p::interaction_client::InteractionClient::connect(format!("http://{addr}"))
        .await
        .expect("连接交互服务")
}

async fn holder(addr: SocketAddr) -> String {
    interaction(addr)
        .await
        .get_holder(p::Empty {})
        .await
        .expect("查询交互持有者")
        .into_inner()
        .actor
}

#[tokio::test]
async fn cli_numbering_disconnect_and_eof_release_are_auditable() {
    let daemon = Daemon::start().await;
    let addr = daemon.addr;
    let mut cli = Session::start(addr);

    for request in [
        json!({"op": "capabilities"}),
        json!({"request_id": "1", "op": "capabilities"}),
    ] {
        let row = cli.send(request).await;
        assert_eq!(row["status"], "error");
        assert_eq!(row["code"], "invalid_request_id");
    }
    let first = cli
        .send(json!({"request_id": 1, "op": "capabilities"}))
        .await;
    assert_eq!(first["status"], "ok", "{first}");
    let cli_holder = holder(addr).await;
    assert!(cli_holder.starts_with("cli:session-test@"), "{cli_holder}");

    // 观测结果不进回执缓存，同号再次提交应在 CLI 本地拒绝。
    let duplicate = cli
        .send(json!({"request_id": 1, "op": "capabilities"}))
        .await;
    assert_eq!(duplicate["code"], "invalid_request_id");

    let reused = cli.send(json!({"request_id": 1, "op": "disconnect"})).await;
    assert_eq!(reused["code"], "invalid_request_id");

    let disconnect = cli.send(json!({"request_id": 2, "op": "disconnect"})).await;
    assert_eq!(disconnect["status"], "ok", "{disconnect}");
    assert_eq!(holder(addr).await, cli_holder, "ECU 断链不释放交互权");

    // 同号同参重试复用 daemon 回执，不再次下发给设备。
    let retried = cli.send(json!({"request_id": 2, "op": "disconnect"})).await;
    assert_eq!(retried["status"], "ok", "{retried}");
    assert_eq!(retried["result"], disconnect["result"]);
    assert_eq!(daemon.accepted(2), 1, "同号同参重试不得再次执行断链");

    let toml = "schema_version = 2\n[adapter]\nsource_id = \"session-test\"\n";
    let apply = json!({
        "request_id": 3,
        "op": "apply",
        "revision": 0,
        "operation_id": "session-test-apply",
        "toml": toml,
    });
    let applied = cli.send(apply.clone()).await;
    assert_eq!(applied["status"], "ok", "{applied}");
    assert_eq!(applied["result"]["committed"], true);
    let replayed = cli.send(apply).await;
    assert_eq!(replayed["status"], "ok", "{replayed}");
    assert_eq!(
        replayed["result"]["revision"],
        applied["result"]["revision"]
    );
    assert_eq!(replayed["result"]["digest"], applied["result"]["digest"]);

    // 同号异参必须由 daemon 拒绝，且重试不得增加一次 accepted 审计。
    let changed = cli
        .send(json!({
            "request_id": 3,
            "op": "apply",
            "revision": 0,
            "operation_id": "session-test-other",
            "toml": toml,
        }))
        .await;
    assert_eq!(changed["status"], "error", "{changed}");
    assert_eq!(changed["code"], "AlreadyExists");
    says(&changed, "message", "参数不同");
    assert_eq!(daemon.accepted(3), 1);

    let bad_exit = cli.send(json!({"op": "exit"})).await;
    assert_eq!(bad_exit["code"], "invalid_request_id");
    assert_eq!(holder(addr).await, cli_holder, "无效 exit 不得释放会话");

    for (id, op, code) in [
        (4, "check", "invalid_config"),
        (5, "probe", "probe_unavailable"),
    ] {
        let rejected = cli
            .send(json!({"request_id":id, "op":op, "toml":"["}))
            .await;
        assert_eq!(rejected["status"], "error", "{rejected}");
        assert_eq!(rejected["code"], code, "{rejected}");
    }
    let exiting = cli.send(json!({"request_id": 6, "op": "exit"})).await;
    assert_eq!(exiting["status"], "ok");
    assert_eq!(exiting["result"], "exit");
    assert!(cli.finish().await.success());
    assert_eq!(holder(addr).await, "");
    assert!(daemon.released(&cli_holder));

    // 关闭标准输入同样释放交互权并成功退出。
    let mut eof = Session::start(addr);
    let ready = eof
        .send(json!({"request_id": 1, "op": "capabilities"}))
        .await;
    assert_eq!(ready["status"], "ok", "{ready}");
    let eof_holder = holder(addr).await;
    assert!(eof_holder.starts_with("cli:session-test@"), "{eof_holder}");
    assert!(eof.finish().await.success());
    assert_eq!(holder(addr).await, "");
    assert!(daemon.released(&eof_holder));

    daemon.stop().await;
}

#[tokio::test]
async fn stale_tracked_id_is_rejected_without_resend() {
    let daemon = Daemon::start().await;
    let mut cli = Session::start(daemon.addr);
    for id in 1..=257u64 {
        let row = cli
            .send(json!({"request_id": id, "op": "disconnect"}))
            .await;
        assert_eq!(row["status"], "ok", "第 {id} 个变更失败: {row}");
    }
    assert_eq!(daemon.accepted(1), 1);

    let oldest = cli.send(json!({"request_id": 2, "op": "disconnect"})).await;
    assert_eq!(oldest["status"], "ok", "{oldest}");
    assert_eq!(daemon.accepted(2), 1);
    let old_query = cli
        .send(json!({"request_id": 1, "op": "capabilities"}))
        .await;
    assert_eq!(old_query["code"], "invalid_request_id", "{old_query}");
    let stale = cli.send(json!({"request_id": 1, "op": "disconnect"})).await;
    assert_eq!(stale["status"], "error", "{stale}");
    assert_eq!(stale["code"], "OutOfRange", "{stale}");
    says(&stale, "message", "超出会话窗口");
    says(&stale, "next_action", "审计");
    says(&stale, "next_action", "读回");
    assert_eq!(daemon.accepted(1), 1, "过旧编号不得重发到 daemon");

    let exiting = cli.send(json!({"request_id": 258, "op": "exit"})).await;
    assert_eq!(exiting["status"], "ok", "{exiting}");
    assert!(cli.finish().await.success());
    daemon.stop().await;
}

#[tokio::test]
async fn exit_reports_release_failure_instead_of_success() {
    let daemon = Daemon::start().await;
    let addr = daemon.addr;
    let mut cli = Session::start(addr);
    let ready = cli
        .send(json!({"request_id": 1, "op": "capabilities"}))
        .await;
    assert_eq!(ready["status"], "ok", "{ready}");

    let mut interaction = interaction(addr).await;
    let human = interaction
        .take_over(p::ActorRequest {
            kind: "human".into(),
            name: "desk".into(),
        })
        .await
        .expect("人工接管")
        .into_inner();
    let human_holder = human.holder.expect("持有者").actor;
    assert!(human_holder.starts_with("human:desk@"), "{human_holder}");

    let exit = cli.send(json!({"request_id": 2, "op": "exit"})).await;
    assert_eq!(exit["status"], "error", "{exit}");
    assert_eq!(exit["code"], "lease_taken_over", "{exit}");
    says(&exit, "message", "已接管");
    assert!(!cli.finish().await.success(), "释放失败后不得以 0 退出");
    assert_eq!(holder(addr).await, human_holder, "迟到释放不得清掉新持有者");

    let mut release = tonic::Request::new(p::Empty {});
    release.metadata_mut().insert(
        "x-openape-interaction",
        human.token.parse().expect("人工令牌"),
    );
    interaction.release(release).await.expect("释放人工接管");
    drop(interaction);
    daemon.stop().await;
}
