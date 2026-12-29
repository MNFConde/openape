//! M9-03.04 脚本事务意图：四道复核 + 既有写入口 + 零设备调用凭据。
//!
//! 用真实 UDP 模拟 ECU（无 Bus）跑 daemon 状态：四条拒绝路径必须**一条设备命令
//! 都不发**（用 sim 的命令计数核对），成功路径走既有 `Session::write_one` 留下
//! 快照与审计，应答不明的路径按未确认处理且不重放。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

use clap::Parser;
use openape_cal_core::Role;
use openape_daemon::service::AppState;
use openape_daemon::{boot, script};
use openape_diag::Metrics;
use openape_script::TxIntent;
use openape_sim_ecu::{SimEcu, SimEcuConfig};
use std::env;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

mod support;
use support::TestDir;

const ELF: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/elf/test.elf");
const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/script-tasks/link-adapter.lua"
);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

struct Fixture {
    state: Arc<AppState>,
    metrics: Arc<Metrics>,
    slave: tokio::task::JoinHandle<Result<(), openape_diag::Fault>>,
    target: u64,
    length: usize,
    /// 建链完成时的设备命令基线（CONNECT 算一条）。
    baseline_commands: u64,
    _dir: TestDir,
}

impl Fixture {
    /// 把模拟 ECU 拉起来、装好变量树，返回一条可写特征量的地址。
    async fn start() -> Self {
        let socket = Arc::new(
            tokio::net::UdpSocket::bind("127.0.0.1:0")
                .await
                .expect("端口"),
        );
        let addr = socket.local_addr().expect("地址");
        let ecu = SimEcu::new(SimEcuConfig::default_ids());
        let metrics = Arc::new(Metrics::new());
        let slave = tokio::spawn(openape_sim_ecu::serve_udp(
            ecu,
            socket,
            Arc::clone(&metrics),
            openape_xcp::eth::HeaderMode::Headerless,
        ));
        let dir = TestDir::create("script-intent");
        let args = boot::Args::parse_from([
            "openaped",
            "--xcp-udp",
            &addr.to_string(),
            "--state-dir",
            dir.path().to_str().expect("目录"),
            "--elf",
            ELF,
        ]);
        let state = boot::build_state(&args, Arc::new(Metrics::new()))
            .await
            .expect("启动");
        let tree = state.tree().cloned().expect("--elf 应加载变量树");
        let target = tree
            .iter()
            .find(|variable| {
                variable.role() != Some(Role::Measurement)
                    && variable.byte_len().map(|len| len.get()) == Some(2)
                    && variable.address().get() < 0x10000
            })
            .cloned()
            .expect("fixtures/elf/test.elf 里应有 2 字节标定量");
        let baseline_commands = metrics.snapshot().latency_samples;
        Self {
            state,
            metrics,
            slave,
            target: u64::from(target.address().get()),
            length: 2,
            baseline_commands,
            _dir: dir,
        }
    }

    /// 建链之后设备侧处理过的命令条数。
    fn commands(&self) -> u64 {
        self.metrics.snapshot().latency_samples - self.baseline_commands
    }

    fn intent(&self, data: &[u8]) -> TxIntent {
        TxIntent {
            id: 1,
            address: self.target,
            data: data.to_vec(),
        }
    }

    async fn audit_count(&self) -> usize {
        use openape_proto as p;
        use openape_proto::write_server::Write as _;
        use tonic::Request;
        let service = openape_daemon::service::OpenApeService::new(Arc::clone(&self.state));
        service
            .list_audit(Request::new(p::Empty {}))
            .await
            .expect("审计可查")
            .into_inner()
            .entries
            .len()
    }
}

fn script_args(dir: &TestDir, report: &Path) -> boot::Args {
    let worker = script_worker();
    boot::Args::parse_from([
        "openaped",
        "--script",
        SCRIPT,
        "--script-report",
        report.to_str().expect("报告路径可转"),
        "--script-worker",
        worker.to_str().expect("worker 路径可转"),
        "--state-dir",
        dir.path().to_str().expect("状态目录可转"),
    ])
}

fn script_worker() -> PathBuf {
    static WORKER: OnceLock<PathBuf> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            if let Some(path) = env::var_os("OPENAPE_TEST_SCRIPT_WORKER") {
                let path = PathBuf::from(path);
                assert!(
                    path.is_file(),
                    "OPENAPE_TEST_SCRIPT_WORKER 指向的文件不存在：{}",
                    path.display()
                );
                return path;
            }
            let exe = env::current_exe().expect("读取当前测试进程路径");
            let profile = profile_dir(&exe).unwrap_or_else(|| {
                panic!(
                    "无法从测试进程路径推导 Cargo profile 目录：{}",
                    exe.display()
                )
            });
            let worker = profile.join(format!(
                "openape-script-worker{}",
                env::consts::EXE_SUFFIX
            ));
            assert!(
                worker.is_file(),
                "找不到当前构建的 openape-script-worker：{}；请在仓库根目录运行 `cargo test --workspace --locked`，或用 OPENAPE_TEST_SCRIPT_WORKER 指定",
                worker.display()
            );
            worker
        })
        .clone()
}

fn profile_dir(exe: &Path) -> Option<PathBuf> {
    exe.ancestors().skip(1).find_map(|dir| {
        if matches!(
            dir.file_name().and_then(|name| name.to_str()),
            Some("build" | "deps")
        ) {
            return dir.parent().map(Path::to_path_buf);
        }
        dir.join(".cargo-lock").is_file().then(|| dir.to_path_buf())
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejections_never_touch_the_device() {
    let fixture = Fixture::start().await;
    let generation = script::generation_of(&fixture.state).await;
    let intent = fixture.intent(&[0xAA, 0xBB]);
    let token = script::grant_lease(&fixture.state, "human", "alice")
        .await
        .expect("申请写权");

    // 1. 没有写权令牌：拒。
    let outcome = script::execute_intent(&fixture.state, None, generation, &intent).await;
    assert!(
        matches!(&outcome, script::IntentOutcome::Rejected { code, .. } if *code == "lease_required"),
        "{outcome:?}"
    );
    // 2. 代次不符：拒。
    let outcome =
        script::execute_intent(&fixture.state, Some(&token), generation + 1, &intent).await;
    assert!(
        matches!(&outcome, script::IntentOutcome::Rejected { code, .. } if *code == "stale_generation"),
        "{outcome:?}"
    );
    // 3. 地址上没有被声明的可写量：拒。
    let stray = TxIntent {
        id: 2,
        address: fixture.target + 0x400,
        data: vec![0x01, 0x02],
    };
    let outcome = script::execute_intent(&fixture.state, Some(&token), generation, &stray).await;
    assert!(
        matches!(&outcome, script::IntentOutcome::Rejected { code, .. } if *code == "address_out_of_range"),
        "{outcome:?}"
    );
    // 4. 长度不符（同一地址但字节数不对）：同样拒。
    let wrong_len = TxIntent {
        id: 3,
        address: fixture.target,
        data: vec![0x01, 0x02, 0x03, 0x04],
    };
    let outcome =
        script::execute_intent(&fixture.state, Some(&token), generation, &wrong_len).await;
    assert!(
        matches!(&outcome, script::IntentOutcome::Rejected { code, .. } if *code == "address_out_of_range"),
        "{outcome:?}"
    );

    // 四条拒绝路径一条设备命令都没发，审计也没动。
    assert_eq!(fixture.commands(), 0, "拒收路径不得发任何设备命令");
    assert_eq!(fixture.audit_count().await, 0, "拒收路径不得留下审计");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn accepted_intent_goes_through_the_write_entry_and_leaves_audit() {
    let fixture = Fixture::start().await;
    let generation = script::generation_of(&fixture.state).await;
    let token = script::grant_lease(&fixture.state, "human", "alice")
        .await
        .expect("申请写权");
    let intent = fixture.intent(&[0xBE, 0xEF]);
    let outcome = script::execute_intent(&fixture.state, Some(&token), generation, &intent).await;
    match &outcome {
        script::IntentOutcome::Executed {
            symbol,
            address,
            bytes,
        } => {
            assert!(!symbol.is_empty(), "要报出写到了哪个符号");
            assert_eq!(*address, fixture.target);
            assert_eq!(*bytes, fixture.length);
        }
        other => panic!("成功路径应执行：{other:?}"),
    }
    // 既有写入口做的事：先读原值、写、再读回（三条设备命令）。
    assert!(
        fixture.commands() >= 3,
        "设备侧至少应看到读-写-读回三条命令，实测 {}",
        fixture.commands()
    );
    // 审计留痕，actor 来自写权持有者而不是脚本自报。
    assert_eq!(fixture.audit_count().await, 1, "一次成功写入留一条审计");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_device_outcome_is_unconfirmed_and_not_replayed() {
    let mut fixture = Fixture::start().await;
    let generation = script::generation_of(&fixture.state).await;
    let token = script::grant_lease(&fixture.state, "human", "alice")
        .await
        .expect("申请写权");
    // 从站退场：写入发出去也没有应答，属于"应答不明"。
    fixture.slave.abort();
    assert!(
        (&mut fixture.slave)
            .await
            .expect_err("从站应被取消")
            .is_cancelled()
    );
    let intent = fixture.intent(&[0x01, 0x02]);
    let outcome = script::execute_intent(&fixture.state, Some(&token), generation, &intent).await;
    assert!(
        matches!(outcome, script::IntentOutcome::Unconfirmed { .. }),
        "应答不明必须按未确认处理：{outcome:?}"
    );
    assert_eq!(fixture.audit_count().await, 0, "未确认不得留下成功审计");
    // 调用方即使再问一次，也不会自动重放：第二次是调用方自己的新请求，这里只核
    // 对"第一次调用没有产生任何成功痕迹"，重放门在会话层（批号单调）。
    assert_eq!(fixture.commands(), 0, "从站已退场，不该再有任何应答");
}

#[test]
fn script_audits_are_private_to_each_fixture() {
    let writer = TestDir::create("script-intent");
    let reader = TestDir::create("script-intent");
    let audit = writer.path().join("audit.jsonl");
    std::fs::write(&audit, b"writer").expect("写入标记");
    assert!(!reader.path().join("audit.jsonl").exists());
    reader.cleanup().expect("清理独立目录");
    assert_eq!(std::fs::read(&audit).expect("标记仍在"), b"writer");
}

#[tokio::test]
async fn idle_state_release_does_not_retain_app_state() {
    let state = Arc::new(AppState::idle(Arc::new(Metrics::new())));
    let weak_state = Arc::downgrade(&state);
    let dir = TestDir::create("script-idle");
    let report = dir.path().join("report.json");
    let handle = script::attach(&state, &script_args(&dir, &report))
        .expect("空闲状态也能装载脚本")
        .expect("应返回脚本句柄");

    drop(state);
    assert!(
        weak_state.upgrade().is_none(),
        "喂流任务不得强持 AppState，否则空闲状态无法释放"
    );

    tokio::time::timeout(SHUTDOWN_TIMEOUT, handle.shutdown())
        .await
        .expect("空闲脚本收工不得挂起");
}

#[tokio::test]
async fn duplicate_attach_is_rejected() {
    let state = Arc::new(AppState::idle(Arc::new(Metrics::new())));
    let dir = TestDir::create("script-duplicate");
    let report = dir.path().join("report.json");
    let first = script::attach(&state, &script_args(&dir, &report))
        .expect("首次装载应成功")
        .expect("首次装载应返回句柄");

    let duplicate = script::attach(&state, &script_args(&dir, &report));
    assert!(duplicate.is_err(), "同一状态重复 attach 必须拒绝");

    tokio::time::timeout(SHUTDOWN_TIMEOUT, first.shutdown())
        .await
        .expect("原脚本收工不得挂起");
    script::shutdown(&state).await;
}

#[tokio::test]
async fn shutdown_is_idempotent() {
    let state = Arc::new(AppState::idle(Arc::new(Metrics::new())));
    let dir = TestDir::create("script-shutdown");
    let report = dir.path().join("report.json");
    let handle = script::attach(&state, &script_args(&dir, &report))
        .expect("装载脚本")
        .expect("应返回句柄");

    tokio::time::timeout(SHUTDOWN_TIMEOUT, async {
        handle.shutdown().await;
        handle.shutdown().await;
        script::shutdown(&state).await;
        script::shutdown(&state).await;
    })
    .await
    .expect("重复 shutdown 不得挂起");

    assert!(
        report.is_file(),
        "收工后应留下最终报告：{}",
        report.display()
    );
}

#[tokio::test]
async fn shutdown_flushes_final_report() {
    let state = Arc::new(AppState::idle(Arc::new(Metrics::new())));
    let dir = TestDir::create("script-report");
    let report = dir.path().join("script-report.json");
    let handle = script::attach(&state, &script_args(&dir, &report))
        .expect("装载脚本")
        .expect("应返回句柄");

    tokio::time::timeout(SHUTDOWN_TIMEOUT, handle.shutdown())
        .await
        .expect("收工写报告不得挂起");

    assert!(
        report.is_file(),
        "shutdown 必须强制落盘最终报告：{}",
        report.display()
    );
    let raw = std::fs::read_to_string(&report).expect("读最终报告");
    let json: serde_json::Value = serde_json::from_str(&raw).expect("最终报告应是完整 JSON");
    assert!(
        json["script"]
            .as_str()
            .is_some_and(|path| path.ends_with("link-adapter.lua")),
        "最终报告应指向实际脚本：{}",
        json["script"]
    );
    assert_eq!(json["batches"].as_u64(), Some(0));
    assert_eq!(json["counters"]["received"].as_u64(), Some(0));
    assert_eq!(json["intents"]["pending"].as_u64(), Some(0));
    assert_eq!(json["consistent"].as_bool(), Some(true));
    assert!(
        !report.with_extension("tmp").exists(),
        "原子替换后不应残留临时文件"
    );
}
