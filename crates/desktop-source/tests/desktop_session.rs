//! CLI 原进程与桌面使用同一生产路由，靠回执同步，不猜测启动时间。
#![allow(clippy::expect_used)]
#[path = "../../daemon/tests/support/test_server.rs"]
mod test_server;
use test_server::TestServer;

use openape_daemon::{server, service::AppState};
use openape_desktop_source::settings::{access, return_to_manual};
use openape_proto as p;
use openape_workbench::Access;
use serde_json::{Value, json};
use std::{net::SocketAddr, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tonic::Code;

#[path = "support/cli.rs"]
mod cli_binary;
use cli_binary::cli;

struct Daemon {
    addr: SocketAddr,
    dir: PathBuf,
    state: Arc<AppState>,
    server: TestServer,
}

impl Daemon {
    async fn start() -> Self {
        let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
        let dir =
            std::env::temp_dir().join(format!("openape-desktop-session-{}", state.instance()));
        std::fs::create_dir(&dir).expect("独占目录");
        state.bind_state_dir(&dir).expect("绑定目录");
        let state = Arc::new(state);
        let router = server::build_router(Arc::clone(&state), &dir.join("missing"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定");
        let addr = listener.local_addr().expect("地址");
        let server = TestServer::start(listener, router);
        Self {
            addr,
            dir,
            state,
            server,
        }
    }

    async fn stop(self) {
        self.server.stop().await;
        let state = Arc::try_unwrap(self.state).unwrap_or_else(|_| panic!("仍有路由持有状态"));
        drop(state);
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

/// 每项真实工具都经过 stdio、桌面解码、审批状态机与原连接回执。
/// 在发起设备操作前拒绝，用相同意图另验人工接管能使已确认命令失效。
#[tokio::test]
async fn all_desktop_tools_reconcile_manual_denial_and_takeover_with_mcp() {
    use openape_workbench::takeover::{Actor, AuditAction, OperationId, Safety, Source};
    use tokio::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("审批端口");
    let mut process = tokio::process::Command::new(cli())
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("端口").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("启动 MCP");
    let mut input = process.stdin.take().expect("stdin");
    let mut replies = BufReader::new(process.stdout.take().expect("stdout")).lines();
    let human = Actor::human("operator");
    let mut seen = std::collections::HashSet::new();
    let mut safety = Safety::new();
    safety.connect(0);
    safety.sync_local(1).expect("本机同步");
    for (index, line) in include_str!("support/approval.jsonl").lines().enumerate() {
        let case: Value = serde_json::from_str(line).expect("审批夹具");
        let name = case["name"].as_str().expect("工具");
        assert!(seen.insert(name.to_owned()));
        let id = index as u64 + 1;
        let op = OperationId::new(id);
        let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":case["arguments"]}});
        tokio::time::timeout(Duration::from_secs(8), async {
            input
                .write_all(format!("{request}\n").as_bytes())
                .await
                .expect("提交");
            let intent = tokio::select! {
                result=cli_binary::next_intent(&listener)=>result.unwrap_or_else(|err|panic!("{name} {err}")),
                early=replies.next_line()=>panic!("{name} 还未审批便返回 {early:?}"),
            };
            assert_eq!(intent.capability(), case["capability"], "{name}");
            let now = id * 10;
            safety.authorize_ai(&human, now).expect("人工邀请");
            let proposal = intent.operation_intent(id, intent.summary(), Vec::new());
            safety
                .propose(proposal, now + 1)
                .unwrap_or_else(|e| panic!("{name} {e}"));
            assert!(safety.begin_step(op, now + 2).is_err(), "{name}");
            assert!(safety.confirm(&Actor::ai("mcp"), op, now + 3).is_err());
            let mut takeover = safety.clone();
            takeover.confirm(&human, op, now + 4).expect("人工确认");
            takeover.takeover(&human, now + 5).expect("接管");
            assert!(!takeover.ai_allowed());
            assert!(takeover.begin_step(op, now + 6).is_err());
            safety.reject(&human, op, now + 4).expect("人工拒绝");
            let events = safety
                .audit()
                .iter()
                .filter(|e| e.operation == Some(op))
                .collect::<Vec<_>>();
            assert_eq!(events.len(), 3, "{name}: {events:?}");
            assert_eq!(
                (events[0].action, events[0].actor.source),
                (AuditAction::IntentShown, Source::Ai)
            );
            assert_eq!(
                (events[2].action, events[2].actor.source),
                (AuditAction::Denied, Source::Human)
            );
            assert_eq!(events[1].action, AuditAction::Promoted);
            assert!(events.windows(2).all(|pair| pair[0].seq + 1 == pair[1].seq));
            assert!(
                events
                    .iter()
                    .all(|e| e.capability == intent.capability() && !e.summary.is_empty())
            );
            intent.reject().await.expect_err("向原连接回报拒绝");
            let response: Value =
                serde_json::from_str(&replies.next_line().await.expect("读取").expect("回执"))
                    .expect("JSON");
            assert_eq!(response["id"], id);
            assert_eq!(
                response["result"]["structuredContent"]["mcp_code"], "MCP_DENIED",
                "{name}: {response}"
            );
        })
        .await
        .unwrap_or_else(|_| panic!("审批超时 {name}"));
    }
    drop(input);
    assert!(process.wait().await.expect("退出状态").success());
    let required: std::collections::HashSet<_> = openape_proto::registry::ALL
        .iter()
        .filter(|entry| entry.route.needs_approval())
        .map(|entry| entry.tool.expect("审批工具").to_owned())
        .collect();
    assert_eq!(seen, required);
}

#[tokio::test]
async fn task_timeline_agrees_across_desktop_cli_and_approved_mcp() {
    use openape_desktop_source::{
        assist::{Intent, assist_intent},
        history,
    };
    use openape_workbench::takeover::{Actor, OperationId, Safety};
    use tokio::net::{TcpListener, TcpStream};
    let daemon = Daemon::start().await;
    let port = daemon.addr.port();
    let mut safety = Safety::new();
    history::observe(&mut safety, &daemon.dir).expect("监听");
    let human = Actor::human("sensitive-name");
    safety.connect(0);
    safety.sync_local(1).expect("同步");
    safety.authorize_ai(&human, 2).expect("授权");
    safety
        .propose(
            assist_intent(
                42,
                "session.status",
                false,
                "secret-input".into(),
                vec![],
                None,
            ),
            3,
        )
        .expect("提议");
    let id = OperationId::new(42);
    safety.clone().confirm(&human, id, 4).expect("推演");
    safety.reject(&human, id, 8).expect("拒绝");
    drop(safety);
    let events = history::page(port, 0, String::new()).await.expect("桌面");
    let first = &events.events[0];
    assert_eq!(first.phase, "denied");
    assert_eq!(first.elapsed_us, 5000);
    let task = first.task.clone();
    let expected = history::page(port, 0, task.clone()).await.expect("按任务");
    assert!(!expected.history_loss);
    assert_eq!(expected.events.len(), 3);
    assert_eq!(expected.events[2].phase, "intent_shown");
    assert_eq!(expected.events[1].phase, "promoted");
    assert!(!expected.events[1].incomplete);
    let output = tokio::process::Command::new(cli())
        .arg(format!("--via-daemon=http://{}", daemon.addr))
        .args(["task-history", "--task", &task, "--json"])
        .output()
        .await
        .expect("CLI");
    assert!(
        output.status.success(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let page: p::TaskPage = serde_json::from_slice(&output.stdout).expect("CLI 任务页");
    assert_eq!(page, expected);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("审批");
    let mut client = TcpStream::connect(listener.local_addr().expect("地址"))
        .await
        .expect("连接");
    let request = json!({"name":"task_history","arguments":{"task":task}});
    client
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("请求");
    let intent = Intent::accept(listener).await.expect("意图");
    let (_stop, rx) = tokio::sync::oneshot::channel();
    intent.share_tasks(port, rx).await.expect("批准");
    let wire = BufReader::new(client)
        .lines()
        .next_line()
        .await
        .expect("读取")
        .expect("回执");
    assert!(!wire.contains("sensitive-name") && !wire.contains("secret-input"));
    let reply: Result<String, String> = serde_json::from_str(&wire).expect("MCP 外壳");
    let shared: p::TaskPage = serde_json::from_str(&reply.expect("MCP")).expect("事件");
    assert_eq!(shared, expected);
    daemon.stop().await;
}
