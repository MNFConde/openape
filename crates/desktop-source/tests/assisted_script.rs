//! 脚本宿主协作的跨入口闭环：桌面 Intent 经人工审批后调用真实 daemon。
#![allow(clippy::expect_used)]

use openape_daemon::boot::{self, Args};
use openape_desktop_source::assist::Intent;
use openape_diag::Metrics;
use openape_proto::{self as p, script_runtime_client::ScriptRuntimeClient};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
};
use tonic::Request;

#[path = "support/cli.rs"]
mod cli_binary;
use cli_binary::cli;

static DIR_SERIAL: AtomicU64 = AtomicU64::new(0);

struct DemoHarness {
    port: u16,
    dir: PathBuf,
    server: Option<JoinHandle<()>>,
}

impl DemoHarness {
    async fn start() -> Self {
        let serial = DIR_SERIAL.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "openape-assisted-script-{}-{serial}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建临时状态目录");
        let initial = dir.join("initial.lua");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/script-tasks/link-adapter.lua"),
            &initial,
        )
        .expect("复制仓库 Lua 示例脚本");
        let args = demo_args(&dir, initial);
        let prepared = boot::prepare(&args, Arc::new(Metrics::new()))
            .await
            .expect("启动真实演示 daemon 与脚本宿主");
        let port = prepared.address.port();
        let server = tokio::spawn(async move {
            axum::serve(prepared.listener, prepared.app)
                .await
                .expect("演示 daemon 应正常服务");
        });
        Self {
            port,
            dir,
            server: Some(server),
        }
    }

    async fn stop(mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for DemoHarness {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
    }
}

fn demo_args(dir: &Path, script: PathBuf) -> Args {
    Args {
        backend: None,
        config: None,
        listen: "127.0.0.1:0".to_owned(),
        demo: true,
        dbc: None,
        channel: None,
        replay: None,
        xcp_udp: None,
        xcp_udp_headered: false,
        dto_header: None,
        socketcand: None,
        socketcand_channel: None,
        tx_id: None,
        rx_id: None,
        static_dir: dir.join("static"),
        daq_event: None,
        address_extension: None,
        daq_timestamp: false,
        samples: Vec::new(),
        script: Some(script),
        script_report: Some(dir.join("script-report.json")),
        script_worker: Some(script_worker()),
        script_tick_us: 1_000,
        script_stateful: false,
        script_lease: None,
        script_actor: "script:openape-assisted-test".to_owned(),
        elf: None,
        a2l: None,
        state_dir: Some(dir.to_owned()),
        quirk_file: None,
        print_config: false,
    }
}

fn script_worker() -> PathBuf {
    if let Some(path) = std::env::var_os("OPENAPE_TEST_SCRIPT_WORKER") {
        let path = PathBuf::from(path);
        assert!(
            path.is_file(),
            "指定的 script worker 不存在：{}",
            path.display()
        );
        return path;
    }
    let exe = std::env::current_exe().expect("读取测试进程路径");
    let profile = exe
        .ancestors()
        .skip(1)
        .find_map(|dir| {
            matches!(
                dir.file_name().and_then(|name| name.to_str()),
                Some("build" | "deps")
            )
            .then(|| dir.parent().map(Path::to_path_buf))
            .flatten()
            .or_else(|| dir.join(".cargo-lock").is_file().then(|| dir.to_path_buf()))
        })
        .expect("从测试进程路径定位 Cargo profile");
    let worker = profile.join(format!(
        "openape-script-worker{}",
        std::env::consts::EXE_SUFFIX
    ));
    assert!(
        worker.is_file(),
        "找不到真实 script worker：{}；构建该 binary 或设置 OPENAPE_TEST_SCRIPT_WORKER",
        worker.display()
    );
    worker
}

async fn intent(port: u16, operation: &str, source: &str) -> (Intent, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("监听桌面协作入口");
    let mut peer = TcpStream::connect(listener.local_addr().expect("入口地址"))
        .await
        .expect("连接桌面协作入口");
    let action = p::AssistedAction::ScriptHostRuntime {
        operation: operation.to_owned(),
        source: source.to_owned(),
    };
    let mut wire = serde_json::to_vec(&action).expect("序列化协作请求");
    wire.push(b'\n');
    peer.write_all(&wire).await.expect("发送协作请求");
    let intent = Intent::accept(listener)
        .await
        .expect("桌面生产 Intent 接收请求")
        .bind_config(port)
        .await
        .expect("审批时冻结脚本版本");
    (intent, peer)
}

async fn approve(intent: Intent, mut peer: TcpStream, port: u16) -> Result<String, String> {
    let (_stop, stop) = oneshot::channel();
    let approval = intent.approve(port, stop);
    let acknowledge = async {
        let mut probe = Vec::new();
        loop {
            let mut byte = [0];
            peer.read_exact(&mut byte)
                .await
                .expect("读取执行前确认探测");
            probe.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
            assert!(probe.len() <= 128, "执行前探测长度有界");
        }
        assert!(probe.starts_with(b"OPENAPE-CHECK "), "确认探测格式");
        peer.write_all(&probe).await.expect("回送执行前确认");
    };
    let (result, ()) = tokio::join!(approval, acknowledge);
    result
}

async fn inspect(port: u16) -> p::ScriptVersion {
    ScriptRuntimeClient::connect(format!("http://127.0.0.1:{port}"))
        .await
        .expect("连接真实 ScriptRuntime")
        .inspect(Request::new(p::Empty {}))
        .await
        .expect("读取宿主版本")
        .into_inner()
}

const CANDIDATE: &str = r#"
state_version = 1
function init(config) return { generation = config.generation } end
function step(state, batch)
  return { { key = "assisted_trial", physical = state.generation } }, {}
end
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_intent_approves_script_lifecycle_and_rejects_stale_versions() {
    let daemon = DemoHarness::start().await;
    let initial = ready_version(daemon.port).await;
    assert!(
        !initial.source_digest.is_empty() && !initial.artifact_digest.is_empty(),
        "真实脚本宿主已启动"
    );

    let (rejected, _peer) = intent(daemon.port, "trial", CANDIDATE).await;
    assert!(rejected.reject().await.is_err(), "人工拒绝应回传拒绝结果");
    assert_eq!(inspect(daemon.port).await, initial, "拒绝不得改变宿主版本");

    let (inspect_intent, peer) = intent(daemon.port, "inspect", "").await;
    assert!(approve(inspect_intent, peer, daemon.port).await.is_ok());
    assert_eq!(inspect(daemon.port).await, initial, "inspect 只读");

    let (trial, peer) = intent(daemon.port, "trial", CANDIDATE).await;
    let trial_receipt = approve(trial, peer, daemon.port).await.expect("隔离试运行");
    assert!(
        trial_receipt.contains("trial_outputs"),
        "应返回试运行回执：{trial_receipt}"
    );
    assert_eq!(
        inspect(daemon.port).await,
        initial,
        "trial 不得替换生产脚本"
    );

    let (stale, stale_peer) = intent(daemon.port, "inspect", "").await;
    let (deploy, peer) = intent(daemon.port, "deploy", CANDIDATE).await;
    approve(deploy, peer, daemon.port)
        .await
        .expect("部署候选脚本");
    let deployed = inspect(daemon.port).await;
    assert_eq!(deployed.generation, initial.generation + 1);
    assert_ne!(deployed.source_digest, initial.source_digest);
    let stale_error = approve(stale, stale_peer, daemon.port)
        .await
        .expect_err("旧审批版本必须冲突");
    assert!(
        stale_error.contains("MCP_CONFLICT"),
        "版本冲突诊断：{stale_error}"
    );

    let (rollback, peer) = intent(daemon.port, "rollback", "").await;
    approve(rollback, peer, daemon.port)
        .await
        .expect("回退到先前脚本");
    let restored = inspect(daemon.port).await;
    assert_eq!(restored.generation, deployed.generation + 1);
    assert_eq!(
        restored.source_digest, initial.source_digest,
        "回退恢复原脚本"
    );
    daemon.stop().await;
}

async fn ready_version(port: u16) -> p::ScriptVersion {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let version = inspect(port).await;
            if version.epoch.is_some() {
                break version;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("等待演示 ECU 建链后再冻结审批版本")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_stdio_script_session_rejects_bad_candidates_and_restores_source() {
    use std::{process::Stdio, time::Duration};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let daemon = DemoHarness::start().await;
    let port = daemon.port;
    let initial = ready_version(port).await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("协作端口");
    listener.set_nonblocking(true).expect("非阻塞");
    let mut child = tokio::process::Command::new(cli())
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("地址").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("启动 MCP");
    let mut input = child.stdin.take().expect("stdin");
    let mut output = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let mut previous = initial.clone();
    let invalid = "state_version=1\nfunction step(";
    for (id, (op, source, approve)) in [
        ("inspect", "", true),
        ("trial", invalid, true),
        ("deploy", invalid, true),
        ("trial", CANDIDATE, true),
        ("deploy", CANDIDATE, false),
        ("inspect", "", true),
        ("deploy", CANDIDATE, true),
        ("rollback", "", true),
        ("inspect", "", true),
    ]
    .into_iter()
    .enumerate()
    {
        let line = serde_json::json!({"jsonrpc":"2.0","method":"tools/call","id":id,"params":{"name":"script_host_runtime","arguments":{"operation":op,"source":source}}});
        tokio::time::timeout(Duration::from_secs(15), async {
            input
                .write_all(format!("{line}\n").as_bytes())
                .await
                .expect("请求");
            let one = TcpListener::from_std(listener.try_clone().expect("邀请")).expect("协作监听");
            let intent = Intent::accept(one)
                .await
                .expect("收到请求")
                .bind_config(port)
                .await
                .expect("冻结脚本版本");
            assert!(intent.summary().contains(op));
            let (_keep, stop) = oneshot::channel();
            if !approve {
                assert!(
                    intent
                        .reject()
                        .await
                        .expect_err("人工拒绝")
                        .contains("MCP_DENIED")
                );
            } else {
                let receipt = intent.approve(port, stop).await;
                if source == invalid {
                    receipt.expect_err("错误脚本不得通过");
                } else {
                    let receipt = receipt.expect("有效候选");
                    if op == "trial" {
                        assert!(receipt.contains("trial_outputs"));
                    }
                }
            }
            let response = output.next_line().await.expect("读取").expect("回执");
            let value: serde_json::Value = serde_json::from_str(&response).expect("JSON");
            assert_eq!(value["id"], id);
            assert_eq!(
                value["result"]["isError"],
                !approve || source == invalid,
                "{value}"
            );
            if !approve {
                assert_eq!(
                    value["result"]["structuredContent"]["mcp_code"],
                    "MCP_DENIED"
                );
            }
            let current = inspect(port).await;
            match op {
                "deploy" if approve && source == CANDIDATE => {
                    assert_ne!(current.source_digest, initial.source_digest);
                    assert_eq!(current.generation, initial.generation + 1);
                }
                "rollback" => {
                    assert_eq!(current.source_digest, initial.source_digest);
                    assert_eq!(current.generation, initial.generation + 2);
                }
                _ => assert_eq!(current, previous),
            }
            previous = current;
        })
        .await
        .unwrap_or_else(|_| panic!("MCP 请求 {id} {op} 超时"));
    }
    drop(input);
    assert!(
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("关闭 stdin 后应退出")
            .expect("退出状态")
            .success()
    );
    daemon.stop().await;
}
