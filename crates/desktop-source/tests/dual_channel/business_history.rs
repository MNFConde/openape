//! 同一模拟 ECU 业务经三个生产入口执行，历史查询只读，不能用查询回执代替写入证据。
use super::*;
use openape_desktop_source::{assist::Intent, history};
use openape_diag::{Diagnostic, ExecutionState};
use openape_workbench::takeover::{Actor, OperationId, Safety, StepOutcome};
use serde_json::{Value, json};
use std::process::{Output, Stdio};
use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command, sync::oneshot, time::timeout};

#[path = "../support/cli.rs"]
mod cli_binary;

fn command() -> Command {
    let mut cmd = Command::new(cli_binary::cli());
    cmd.kill_on_drop(true).env("TOKIO_WORKER_THREADS", "1");
    cmd
}

async fn cli(port: u16, args: &[&str]) -> Output {
    let mut cmd = command();
    cmd.arg("--json")
        .arg(format!("--via-daemon=http://127.0.0.1:{port}"))
        .args(args);
    timeout(Duration::from_secs(15), cmd.output())
        .await
        .expect("CLI 超时")
        .expect("CLI")
}

const WRITE: &[&str] = &["write-batch", "--set", "cal_kp@0x2090=2.5"];

async fn approve_write(daemon: &DemoHarness, intent: Intent) -> bool {
    assert_eq!(intent.scalar_change(), Some(("cal_kp", 1.5, 2.5)));
    let mut safety = Safety::new();
    history::observe(&mut safety, daemon.dir.as_deref().expect("状态目录")).expect("审批观察");
    let human = Actor::human("operator");
    let op = OperationId::new(1);
    let now = || openape_cal_core::Timestamp::now().unix_ms();
    safety.connect(now());
    safety.sync_local(now()).expect("同步");
    safety.authorize_ai(&human, now()).expect("邀请");
    safety
        .propose(intent.operation_intent(1, intent.summary(), vec![]), now())
        .expect("提议");
    safety.confirm(&human, op, now()).expect("确认");
    safety.begin_step(op, now()).expect("执行许可");

    // 审批与 daemon 分属两个 SQLite 写线程。先确认审批已入库，再检查其子 RPC。
    loop {
        let page = history::page(daemon.port, 0, String::new())
            .await
            .expect("审批历史");
        assert!(!page.history_loss);
        if page.events.iter().any(|e| e.phase == "confirmed") {
            break;
        }
        tokio::task::yield_now().await;
    }
    let (_stop, rx) = oneshot::channel();
    let result = history::approved(1, intent.approve(daemon.port, rx)).await;
    let outcome = match &result {
        Ok(_) => StepOutcome::Succeeded,
        Err(detail) => StepOutcome::Failed {
            detail: detail.clone(),
        },
    };
    safety
        .finish_step(op, outcome, now())
        .expect("按真实结果结束审批");
    result.is_ok()
}

async fn mcp(daemon: &DemoHarness, name: &str, arguments: Value) -> Value {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("审批监听");
    let mut child = command()
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("地址").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("MCP 进程");
    timeout(Duration::from_secs(20), async {
        let request = json!({
            "jsonrpc":"2.0", "id":1, "method":"tools/call",
            "params":{"name":name,"arguments":arguments}
        });
        child
            .stdin
            .take()
            .expect("输入")
            .write_all(format!("{request}\n").as_bytes())
            .await
            .expect("请求");
        let intent = cli_binary::next_intent(&listener)
            .await
            .expect("桌面收到请求");
        let ok = match name {
            "calibration_write" => approve_write(daemon, intent).await,
            "task_history" => {
                let (_stop, rx) = oneshot::channel();
                intent.share_tasks(daemon.port, rx).await.expect("批准本页");
                true
            }
            _ => panic!("未登记的测试操作"),
        };
        let output = child.wait_with_output().await.expect("MCP 退出");
        assert!(output.status.success());
        let reply: Value = serde_json::from_slice(&output.stdout).expect("MCP JSON-RPC");
        assert_eq!(reply["id"], 1);
        assert_eq!(reply["result"]["isError"], !ok, "{reply}");
        reply["result"].clone()
    })
    .await
    .expect("MCP 审批超时")
}

async fn mcp_write(daemon: &DemoHarness) -> Value {
    mcp(
        daemon,
        "calibration_write",
        json!({"symbol":"cal_kp","expected":1.5,"value":2.5}),
    )
    .await
}

async fn shared_steps(daemon: &DemoHarness, task: &str) -> Vec<p::TaskEvent> {
    let events = shared_history(daemon, task).await;
    assert!(events.iter().all(|e| !e.incomplete));
    events
}

async fn shared_history(daemon: &DemoHarness, task: &str) -> Vec<p::TaskEvent> {
    assert!(!task.is_empty());
    let mut page = history::page(daemon.port, 0, task.to_owned())
        .await
        .expect("桌面任务页");
    assert!(!page.history_loss);
    let output = cli(daemon.port, &["task-history", "--task", task]).await;
    assert!(output.status.success(), "{output:?}");
    let cli_page: p::TaskPage = serde_json::from_slice(&output.stdout).expect("CLI 任务页");
    assert_eq!(cli_page, page);
    let result = mcp(daemon, "task_history", json!({"task":task})).await;
    let text = result["content"][0]["text"].as_str().expect("MCP 任务页");
    assert_eq!(
        serde_json::from_str::<p::TaskPage>(text).expect("任务页"),
        page
    );
    page.events.reverse();
    assert!(!page.events.is_empty());
    for (index, event) in page.events.iter().enumerate() {
        assert_eq!(event.task, task);
        assert_eq!(event.step, index as u64 + 1);
    }
    assert!(
        page.events
            .windows(2)
            .all(|w| w[0].seq < w[1].seq && w[0].elapsed_us <= w[1].elapsed_us)
    );
    page.events
}

async fn check_write(daemon: &DemoHarness, source: &str) -> Vec<p::TaskEvent> {
    let page = history::page(daemon.port, 0, String::new())
        .await
        .expect("定位批次");
    let end = page
        .events
        .iter()
        .find(|e| e.method == "Calibration/WriteBatch" && e.phase == "done")
        .expect("批写成功终态");
    let steps = shared_steps(daemon, &end.task).await;
    assert!(
        steps
            .iter()
            .all(|e| e.source == source && e.method == end.method)
    );
    let phases = steps.iter().map(|e| e.phase.as_str()).collect::<Vec<_>>();
    assert_eq!(
        phases,
        [
            "received",
            "authorized",
            "dispatch",
            "input",
            "execute",
            "readback",
            "output",
            "done"
        ]
    );
    assert_eq!(steps[5].summary, "items=1 changed=1 audited");
    assert_eq!(
        steps[6].summary,
        "committed=true written=1 recovered=0 unresolved=0"
    );
    assert!(!end.transaction.is_empty());
    assert!(steps[4..].iter().all(|e| e.transaction == end.transaction));
    if source == "mcp" {
        let parent = shared_steps(daemon, &end.parent).await;
        assert_eq!(parent[0].phase, "intent_shown");
        assert!(
            parent
                .iter()
                .any(|e| e.phase == "confirmed" && e.seq < steps[0].seq)
        );
        assert_eq!(parent.last().expect("审批终态").phase, "done");
    }
    let mut req = Request::new(p::Empty {});
    req.metadata_mut().insert(
        p::TRANSACTION_HEADER,
        end.transaction.parse().expect("批次号"),
    );
    let records = WriteClient::new(channel(daemon.port).await)
        .list_audit(req)
        .await
        .expect("按事务查审计")
        .into_inner()
        .entries;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].symbol, "cal_kp");
    assert_eq!(compact_hex(&records[0].before_hex), "0000c03f");
    assert_eq!(compact_hex(&records[0].after_hex), "00002040");
    assert_eq!(audits(daemon.port).await, records, "查询历史不得再次写入");
    steps
}

async fn reopen_and_check(mut daemon: DemoHarness, steps: &[p::TaskEvent]) {
    // 保留原状态目录，重建路由和模拟 ECU。重开后设备回到默认值，不能从历史重发写入。
    daemon.server.stop().await;
    let args = demo_args(daemon.dir.as_deref().expect("原状态目录"));
    daemon.metrics = Arc::new(Metrics::new());
    let prepared = boot::prepare(&args, Arc::clone(&daemon.metrics))
        .await
        .expect("重开演示 daemon");
    daemon.port = prepared.address.port();
    daemon.server = TestServer::start(prepared.listener, prepared.app);
    let before = audits(daemon.port).await;
    assert_eq!(shared_steps(&daemon, &steps[0].task).await, steps);
    assert_eq!(audits(daemon.port).await, before);
    let mut editor = acquired(&daemon).await;
    assert_eq!(
        call(&mut editor, Action::Read("cal_kp".into()))
            .await
            .expect("重开后读设备"),
        "cal_kp = 1.5"
    );
    call(&mut editor, Action::Release).await.expect("释放");
    daemon.stop().await;
}

#[tokio::test]
async fn desktop_cli_and_approved_mcp_commit_same_demo_change_and_share_history() {
    for source in ["desktop", "cli", "mcp"] {
        let daemon = DemoHarness::start(&format!("history-{source}")).await;
        match source {
            "desktop" => {
                let mut editor = acquired(&daemon).await;
                assert_eq!(
                    call(&mut editor, Action::Read("cal_kp".into()))
                        .await
                        .expect("基线"),
                    "cal_kp = 1.5"
                );
                call(&mut editor, Action::Commit("cal_kp = 2.5".into()))
                    .await
                    .expect("人工提交");
                call(&mut editor, Action::Release).await.expect("释放");
            }
            "cli" => {
                let output = cli(daemon.port, WRITE).await;
                assert!(output.status.success(), "{output:?}");
                let receipt: p::BatchWriteResult =
                    serde_json::from_slice(&output.stdout).expect("批写结果");
                assert!(receipt.committed);
                assert_eq!(receipt.written.len(), 1);
            }
            "mcp" => assert_eq!(mcp_write(&daemon).await["isError"], false),
            _ => unreachable!(),
        }
        let steps = check_write(&daemon, source).await;
        let mut editor = acquired(&daemon).await;
        assert_eq!(
            call(&mut editor, Action::Read("cal_kp".into()))
                .await
                .expect("独立回读"),
            "cal_kp = 2.5"
        );
        call(&mut editor, Action::Release).await.expect("释放");
        reopen_and_check(daemon, &steps).await;
    }
}

#[tokio::test]
async fn occupied_demo_lease_rejects_all_three_sources_with_same_diagnostic_and_history() {
    // 在持有短租约前解析 CLI 路径，避免首次构建时间计入租期。
    let _ = cli_binary::cli();
    let daemon = DemoHarness::start("history-held").await;
    let mut owner = acquired(&daemon).await;
    let error = Editor::new(daemon.port)
        .run_detailed(Action::Acquire)
        .await
        .expect_err("第二个编辑器");
    let manual = error.diagnostic().expect("人工诊断");
    assert_eq!(manual.code().get(), 4020);
    assert_eq!(manual.execution(), ExecutionState::Rejected);
    let output = cli(daemon.port, WRITE).await;
    assert!(!output.status.success());
    let cli_error: Diagnostic = serde_json::from_slice(&output.stderr).expect("CLI 诊断");
    let result = mcp_write(&daemon).await;
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["mcp_code"], "MCP_REJECTED");
    let public: Diagnostic =
        serde_json::from_value(result["structuredContent"].clone()).expect("MCP 诊断");
    assert_eq!(public, manual.for_assisted_scalar("cal_kp"));
    for diagnostic in [&cli_error, &public] {
        assert_eq!(diagnostic.code(), manual.code());
        assert_eq!(diagnostic.execution(), manual.execution());
        assert_eq!(diagnostic.recovery(), manual.recovery());
        assert!(!diagnostic.auto_retry_allowed());
    }
    let page = history::page(daemon.port, 0, String::new())
        .await
        .expect("写权历史");
    assert!(!page.history_loss);
    assert_eq!(
        call(&mut owner, Action::Read("cal_kp".into()))
            .await
            .expect("原持有者仍可读"),
        "cal_kp = 1.5"
    );
    call(&mut owner, Action::Release).await.expect("释放");
    let denied = page
        .events
        .iter()
        .filter(|e| e.method == "WriteLease/Acquire" && e.phase == "failed")
        .collect::<Vec<_>>();
    assert_eq!(denied.len(), 3, "{page:?}");
    for (event, source) in denied.into_iter().zip(["mcp", "cli", "desktop"]) {
        assert_eq!(event.source, source);
        if source == "mcp" {
            // 写步骤开始后即使申请租约失败，审批状态机也要等待人工核对。
            // 子 RPC 已失败，不能据此替父任务生成恢复或成功回执。
            let approval = shared_history(&daemon, &event.parent).await;
            assert!(approval.iter().all(|e| e.incomplete));
            assert_eq!(approval.last().expect("待核对").phase, "step_finished");
        }
        let steps = shared_steps(&daemon, &event.task).await;
        assert_eq!(steps.last(), Some(event));
        assert_eq!(event.diagnostic, manual.code().to_string());
        assert!(!steps.iter().any(|e| e.phase == "execute"));
    }
    assert!(
        !page
            .events
            .iter()
            .any(|e| e.method == "Calibration/WriteBatch")
    );
    assert!(audits(daemon.port).await.is_empty());
    daemon.stop().await;
}
