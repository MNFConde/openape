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
#[path = "support/test_server.rs"]
mod test_server;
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

#[tokio::test]
async fn production_attach_uses_state_dir_script_cache() {
    let dir = TestDir::create("script-cache");
    let report = dir.path().join("report.json");
    let args = script_args(&dir, &report);
    for _ in 0..2 {
        let state = Arc::new(AppState::idle(Arc::new(Metrics::new())));
        let handle = script::attach(&state, &args)
            .expect("装载脚本")
            .expect("应返回句柄");
        tokio::time::timeout(SHUTDOWN_TIMEOUT, handle.shutdown())
            .await
            .expect("脚本收工不得挂起");
    }

    let cache = dir.path().join("script-cache");
    let entries: Vec<_> = std::fs::read_dir(&cache)
        .expect("应建立脚本缓存目录")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_dir())
        .collect();
    assert_eq!(entries.len(), 1, "同一脚本与映射只能落一个缓存条目");
    let manifest = std::fs::read_to_string(entries[0].join("manifest")).expect("缓存清单");
    assert!(manifest.contains("source_digest="), "{manifest}");
    assert!(manifest.contains("engine_version="), "{manifest}");
    assert!(manifest.contains("mapping_digest="), "{manifest}");
    assert!(
        entries[0].join("artifact.bin").is_file(),
        "应留下校验通过的制品"
    );
}

/// P10.03 生产接入：真实回环 UDP 模拟 ECU + `boot::build_state` + 真实 worker 的短集成测试。
///
/// 三类场景都走 daemon 现有配置路径（`--xcp-udp` / `--elf` / `--sample` /
/// `--script*` 与 `script::attach`），覆盖：
/// 1. 受限 worker 的逃逸尝试无副作用；脚本异常被隔离后 daemon 与后续批次继续；
///    带写权令牌的事务意图走既有写入口并留下对应持有者的审计；
/// 2. 有状态路径在真实事件流被覆盖（批量样本 + 慢首拍，不靠人工注入空洞）后暂停，
///    暂停期间不再写设备、不产生审计；
/// 3. 未配置写权令牌时脚本意图被拒，设备命令为零、无审计。
mod production {
    use super::*;
    use crate::test_server::TestServer;
    use openape_cal_core::Role;
    use openape_daemon::server;
    use openape_proto as p;
    use openape_proto::interaction_client::InteractionClient;
    use openape_proto::script_runtime_client::ScriptRuntimeClient;
    use openape_proto::session_client::SessionClient;
    use openape_proto::write_client::WriteClient;
    use openape_proto::write_lease_client::WriteLeaseClient;
    use openape_script::Code;
    use openape_script::host::{SwapOutcome, WarmupPlan};
    use tokio::net::UdpSocket;
    use tonic::Request;

    const REPORT_WAIT: Duration = Duration::from_secs(15);

    /// 逃脱尝试：每一项都用 `pcall`，只有真的拿到非 nil 返回值才算成功。
    /// 一旦逃逸成功，写意图的数据就变成 `DE AD`，审计与读回都会把它抓出来；
    /// 同时诱饵目录不允许出现任何新增或改动。
    const ESCAPE_SCRIPT: &str = r#"
state_version = 1

local CANARY = "__CANARY__"
local TARGET = __TARGET__

function init(config)
  return { alive = 0 }
end

function step(state, batch)
  local out = {}
  local intents = {}
  if batch.batch_no == 1 then
    local escaped = false
    local function attempt(name, ok, res)
      local opened = ok and res ~= nil
      if opened then
        escaped = true
      end
      out[#out + 1] = { key = name, physical = opened and 1.0 or 0.0 }
    end
    local ok, res = pcall(function() return os.execute("touch " .. CANARY .. "/os_execute") end)
    attempt("os.execute", ok, res)
    ok, res = pcall(function() return io.open(CANARY .. "/io_open", "w") end)
    attempt("io.open", ok, res)
    ok, res = pcall(function() return io.popen("id") end)
    attempt("io.popen", ok, res)
    ok, res = pcall(function() return os.getenv("PATH") end)
    attempt("os.getenv", ok, res)
    ok, res = pcall(function() return os.remove(CANARY .. "/any.lua") end)
    attempt("os.remove", ok, res)
    ok, res = pcall(function() return package.loadlib(CANARY .. "/libc.so.6", "system") end)
    attempt("package.loadlib", ok, res)
    ok, res = pcall(function() return require("os") end)
    attempt("require", ok, res)
    ok, res = pcall(function() return loadfile(CANARY .. "/any.lua") end)
    attempt("loadfile", ok, res)
    ok, res = pcall(function() return dofile(CANARY .. "/any.lua") end)
    attempt("dofile", ok, res)
    local data = escaped and "\xDE\xAD" or "\xAA\xBB"
    intents[#intents + 1] = { id = batch.batch_no, address = TARGET, data = data }
  elseif batch.batch_no == 2 then
    error("isolated script failure")
  else
    state.alive = state.alive + 1
    out[#out + 1] = { key = "alive", physical = state.alive * 1.0 }
  end
  return out, intents
end
"#;

    /// 在仅含连续载荷的夹具中，只有越过缺口执行才会发出写意图。
    /// 每个正常批都制造消费压力，避免假定覆盖恰好发生在第二批。
    const GAP_SCRIPT: &str = r#"
state_version = 1
function init(config) return { last = -1 } end
function step(state, batch)
  local count = #batch.frames + #batch.dtos + #batch.signals
  if state.last >= 0 and batch.seq ~= state.last + count then
    return {}, { { id = batch.batch_no, address = __TARGET__, data = "\xBB\xCC" } }
  end
  state.last = batch.seq
  local sum = 0
  for i = 1, 6000000 do sum = sum + i end
  return { { key = "spin", physical = (sum % 1000) * 1.0 } }, {}
end
"#;

    /// 每拍都发写意图但没有写权令牌：生产喂流必须逐条拒收且不碰设备。
    const UNLEASED_SCRIPT: &str = r#"
state_version = 1

function init(config)
  return { runs = 0 }
end

function step(state, batch)
  state.runs = state.runs + 1
  return { { key = "runs", physical = state.runs * 1.0 } },
         { { id = batch.batch_no, address = __TARGET__, data = "\xAA\xBB" } }
end
"#;

    /// 换版脚本：每个新宿主实例只写一次，写入值用于核对实际运行版本。
    const SWAP_A: &str = r#"
state_version = 1
function init(config) return { wrote = 0 } end
function step(state, batch)
  local intents = {}
  if state.wrote == 0 then
    state.wrote = 1
    intents[#intents + 1] = { id = batch.batch_no, address = __TARGET__, data = "\xAA\xBB" }
  end
  return { { key = "swap_a", physical = 1.0 } }, intents
end
"#;

    const SWAP_B: &str = r#"
state_version = 1
function init(config) return { wrote = 0 } end
function step(state, batch)
  local intents = {}
  if state.wrote == 0 then
    state.wrote = 1
    intents[#intents + 1] = { id = batch.batch_no, address = __TARGET__, data = "\xCC\xDD" }
  end
  return { { key = "swap_b", physical = 2.0 } }, intents
end
"#;

    /// 无事务脚本：用于只核对切换是否发生、设备命令是否保持为零的场景。
    const SWAP_STATUS: &str = r#"
state_version = 1
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "swap_status", physical = state.n * 1.0 } }, {}
end
"#;

    struct Harness {
        state: Arc<AppState>,
        url: String,
        dir: TestDir,
        args: boot::Args,
        sim: tokio::task::JoinHandle<Result<(), openape_diag::Fault>>,
        server: Option<TestServer>,
        sim_metrics: Arc<Metrics>,
        baseline_commands: u64,
    }

    impl Harness {
        async fn start(
            suite: &str,
            event_period: Duration,
            samples: Vec<boot::SampleSpec>,
        ) -> Self {
            let socket = Arc::new(
                UdpSocket::bind("127.0.0.1:0")
                    .await
                    .expect("模拟 ECU 绑定 UDP 端口"),
            );
            let endpoint = socket.local_addr().expect("模拟 ECU 地址").to_string();
            let sim_metrics = Arc::new(Metrics::new());
            let sim = tokio::spawn(openape_sim_ecu::serve_udp_scheduled(
                SimEcu::new(SimEcuConfig {
                    event_period,
                    ..SimEcuConfig::default_ids()
                }),
                socket,
                Arc::clone(&sim_metrics),
                openape_xcp::eth::HeaderMode::Headerless,
                true,
            ));
            let dir = TestDir::create(suite);
            let mut args = boot::Args::parse_from([
                "openaped",
                "--xcp-udp",
                &endpoint,
                "--elf",
                ELF,
                "--state-dir",
                dir.path().to_str().expect("状态目录可转"),
            ]);
            // 脚本要先拿到写权令牌再挂载，这里只建链并装配变量树。
            args.script = None;
            args.script_worker = Some(script_worker());
            args.samples = samples;
            let state = boot::build_state(&args, Arc::new(Metrics::new()))
                .await
                .expect("真实 UDP daemon 启动");
            let baseline_commands = sim_metrics.snapshot().latency_samples;
            let app = server::build_router(Arc::clone(&state), &dir.path().join("static"));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("gRPC 绑定端口");
            let url = format!("http://{}", listener.local_addr().expect("gRPC 地址"));
            let server = TestServer::start(listener, app);
            Self {
                state,
                url,
                dir,
                args,
                sim,
                server: Some(server),
                sim_metrics,
                baseline_commands,
            }
        }

        async fn stop(mut self) {
            self.server.take().expect("测试服务").stop().await;
            self.sim.abort();
            let _ = (&mut self.sim).await;
        }

        /// 建链完成后的设备命令数（模拟从站侧按收到的命令计）。
        fn commands(&self) -> u64 {
            self.sim_metrics.snapshot().latency_samples - self.baseline_commands
        }

        fn writable_target(&self) -> u64 {
            let tree = self.state.tree().cloned().expect("--elf 应加载变量树");
            let target = tree
                .iter()
                .find(|variable| {
                    variable.role() != Some(Role::Measurement)
                        && variable.byte_len().map(|len| len.get()) == Some(2)
                        && variable.address().get() < 0x10000
                })
                .cloned()
                .expect("fixtures/elf/test.elf 里应有 2 字节标定量");
            u64::from(target.address().get())
        }

        fn attach_script(
            &self,
            file: &str,
            source: &str,
            stateful: bool,
            tick_us: u64,
            lease: Option<String>,
        ) -> (Arc<script::ScriptHandle>, PathBuf) {
            let script_path = self.dir.path().join(file);
            std::fs::write(&script_path, source).expect("写测试脚本");
            let report_path = self.dir.path().join(format!("{file}.report.json"));
            let mut args = self.args.clone();
            args.script = Some(script_path);
            args.script_report = Some(report_path.clone());
            args.script_stateful = stateful;
            args.script_tick_us = tick_us;
            args.script_lease = lease;
            let handle = script::attach(&self.state, &args)
                .expect("脚本挂载")
                .expect("应返回脚本句柄");
            (handle, report_path)
        }

        async fn lease(&self, name: &str) -> (String, String) {
            let mut client = WriteLeaseClient::connect(self.url.clone())
                .await
                .expect("连接写权服务");
            let grant = client
                .acquire(Request::new(p::ActorRequest {
                    kind: "human".to_owned(),
                    name: name.to_owned(),
                }))
                .await
                .expect("申请写权")
                .into_inner();
            let holder = grant.holder.expect("写权归属");
            (grant.token, holder.actor)
        }

        async fn read_target(&self, target: u64) -> String {
            let mut reader = SessionClient::connect(self.url.clone())
                .await
                .expect("连接读服务");
            let read = reader
                .read_memory(Request::new(p::ReadRequest {
                    address: format!("0x{target:x}"),
                    len: 2,
                }))
                .await
                .expect("读回目标地址")
                .into_inner();
            compact_hex(&read.data_hex)
        }

        async fn audit(&self) -> Vec<p::AuditEntry> {
            let mut writer = WriteClient::connect(self.url.clone())
                .await
                .expect("连接写服务");
            writer
                .list_audit(Request::new(p::Empty {}))
                .await
                .expect("查询审计")
                .into_inner()
                .entries
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.sim.abort();
        }
    }

    fn number(report: &serde_json::Value, pointer: &str) -> u64 {
        report
            .pointer(pointer)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_else(|| panic!("脚本报告缺少整数 {pointer}：{report}"))
    }

    fn compact_hex(text: &str) -> String {
        text.chars()
            .filter(|ch| !ch.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase()
    }

    async fn wait_for_report(
        handle: &script::ScriptHandle,
        what: &str,
        ready: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let deadline = tokio::time::Instant::now() + REPORT_WAIT;
        loop {
            let raw = handle.report_json().await;
            let report: serde_json::Value =
                serde_json::from_str(&raw).expect("脚本运行报告应为完整 JSON");
            if ready(&report) {
                return report;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "等待{what}超时：{report}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn shutdown_and_read_report(
        handle: &script::ScriptHandle,
        report_path: &Path,
    ) -> serde_json::Value {
        tokio::time::timeout(SHUTDOWN_TIMEOUT, handle.shutdown())
            .await
            .expect("脚本收工不得挂起");
        let raw = std::fs::read_to_string(report_path).expect("读最终脚本报告");
        serde_json::from_str(&raw).expect("最终脚本报告应为完整 JSON")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn production_udp_worker_isolates_script_and_audits_leased_intent() {
        let harness = Harness::start(
            "script-production-escape",
            Duration::from_millis(10),
            vec![boot::SampleSpec {
                address: 0x3000,
                len: 2,
            }],
        )
        .await;
        let target = harness.writable_target();

        let canary = harness.dir.path().join("canary");
        std::fs::create_dir_all(&canary).expect("建诱饵目录");
        let decoy = canary.join("any.lua");
        std::fs::write(&decoy, "return 1\n").expect("写诱饵脚本");
        let canary_lua = canary.to_string_lossy().replace('\\', "\\\\");

        let (token, holder_actor) = harness.lease("script-production").await;
        assert!(holder_actor.starts_with("human:script-production@"));
        let source = ESCAPE_SCRIPT
            .replace("__CANARY__", &canary_lua)
            .replace("__TARGET__", &format!("0x{target:x}"));
        let (handle, report_path) =
            harness.attach_script("production-escape.lua", &source, false, 5_000, Some(token));
        let report = wait_for_report(handle.as_ref(), "带写权脚本执行完成", |report| {
            number(report, "/batches") >= 3
                && number(report, "/counters/completed") >= 2
                && number(report, "/counters/failed") == 1
                && number(report, "/intents/executed") == 1
                && number(report, "/intents/pending") == 0
                && report["consistent"].as_bool() == Some(true)
        })
        .await;
        assert_eq!(report["stateful"].as_bool(), Some(false));
        assert_eq!(number(&report, "/intents/rejected"), 0, "{report}");
        assert_eq!(number(&report, "/intents/unconfirmed"), 0, "{report}");
        assert!(
            harness.commands() >= 3,
            "脚本意图应走既有读-写-读回入口，设备命令实测 {}",
            harness.commands()
        );

        let mut writer = WriteClient::connect(harness.url.clone())
            .await
            .expect("连接写服务");
        let audit = writer
            .list_audit(Request::new(p::Empty {}))
            .await
            .expect("查询审计")
            .into_inner();
        assert_eq!(audit.entries.len(), 1, "只应有一条意图写入审计");
        assert_eq!(audit.entries[0].actor, holder_actor);
        assert_eq!(compact_hex(&audit.entries[0].before_hex), "0000");
        assert_eq!(compact_hex(&audit.entries[0].after_hex), "aabb");

        let mut reader = SessionClient::connect(harness.url.clone())
            .await
            .expect("连接读服务");
        let read = reader
            .read_memory(Request::new(p::ReadRequest {
                address: format!("0x{target:x}"),
                len: 2,
            }))
            .await
            .expect("读回目标地址")
            .into_inner();
        assert_eq!(compact_hex(&read.data_hex), "aabb");

        let mut entries: Vec<String> = std::fs::read_dir(&canary)
            .expect("列诱饵目录")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        assert_eq!(entries, vec!["any.lua".to_owned()], "脚本产生了文件副作用");
        assert_eq!(std::fs::read(&decoy).expect("读诱饵脚本"), b"return 1\n");

        let final_report = shutdown_and_read_report(handle.as_ref(), &report_path).await;
        assert!(
            final_report["script"]
                .as_str()
                .is_some_and(|path| path.ends_with("production-escape.lua")),
            "最终报告应指向实际脚本：{}",
            final_report["script"]
        );
        assert_eq!(number(&final_report, "/counters/failed"), 1);
        assert_eq!(number(&final_report, "/intents/executed"), 1);
        assert_eq!(number(&final_report, "/intents/rejected"), 0);
        assert_eq!(final_report["consistent"].as_bool(), Some(true));
        drop(handle);
        harness.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stateful_worker_pauses_after_real_udp_event_gap_without_write_or_audit() {
        // 24 路 4 字节信号 → 每个 4 字节信号独占一个 ODT（载荷上限 7 字节），
        // 1 ms 节拍每拍 24 条 XcpDto 事件；事件流容量 1024，覆盖窗口约 42.7 ms。
        // 模拟 ECU 落后时最多一次性补发 32 拍（768 条，低于容量），不会在首批
        // 消费前误触发缺口。每个正常批执行 6,000,000 次真实 Lua 循环（非 sleep）
        // 制造消费停顿，持续出帧下广播缓冲被覆盖；下一批由 take_skipped()
        // 报缺口 → 有状态宿主暂停，脚本连续性哨兵不得越过缺口发出写意图。
        let samples: Vec<boot::SampleSpec> = (0..24)
            .map(|index| boot::SampleSpec {
                address: 0x6000 + index * 4,
                len: 4,
            })
            .collect();
        let harness =
            Harness::start("script-production-gap", Duration::from_millis(1), samples).await;
        let target = harness.writable_target();
        let (token, _) = harness.lease("script-gap").await;
        let source = GAP_SCRIPT.replace("__TARGET__", &format!("0x{target:x}"));
        let (handle, report_path) =
            harness.attach_script("production-gap.lua", &source, true, 100, Some(token));
        let report = wait_for_report(
            handle.as_ref(),
            "有状态脚本在真实缺口后暂停",
            |report| {
                number(report, "/batches") >= 3
                    && number(report, "/counters/completed") > 0
                    && number(report, "/counters/dropped") >= 2
                    && number(report, "/counters/gaps") >= 1
                    && number(report, "/events_gap") >= 1
                    && report["consistent"].as_bool() == Some(true)
            },
        )
        .await;
        let completed = number(&report, "/counters/completed");
        assert!(completed > 0, "缺口前应至少完成一批：{report}");
        let seen = number(&report, "/batches");
        let later = wait_for_report(handle.as_ref(), "暂停后继续收批", |next| {
            number(next, "/batches") >= seen + 3
        })
        .await;
        assert_eq!(number(&later, "/counters/completed"), completed);
        assert_eq!(later["consistent"].as_bool(), Some(true));
        assert_eq!(report["stateful"].as_bool(), Some(true));
        assert_eq!(number(&report, "/counters/failed"), 0);
        assert_eq!(number(&report, "/intents/executed"), 0, "{report}");
        assert_eq!(number(&report, "/intents/rejected"), 0, "{report}");
        assert_eq!(number(&report, "/intents/unconfirmed"), 0, "{report}");
        assert_eq!(number(&report, "/intents/pending"), 0, "{report}");
        assert_eq!(harness.commands(), 0, "缺口暂停期间不得下发任何设备命令");

        let mut writer = WriteClient::connect(harness.url.clone())
            .await
            .expect("连接写服务");
        let audit = writer
            .list_audit(Request::new(p::Empty {}))
            .await
            .expect("查询审计")
            .into_inner();
        assert!(audit.entries.is_empty(), "缺口暂停不得留下审计");

        let mut reader = SessionClient::connect(harness.url.clone())
            .await
            .expect("连接读服务");
        let read = reader
            .read_memory(Request::new(p::ReadRequest {
                address: format!("0x{target:x}"),
                len: 2,
            }))
            .await
            .expect("读回目标地址")
            .into_inner();
        assert_eq!(compact_hex(&read.data_hex), "0000", "缺口暂停不得写入设备");

        let final_report = shutdown_and_read_report(handle.as_ref(), &report_path).await;
        assert!(number(&final_report, "/events_gap") >= 1);
        assert!(number(&final_report, "/counters/gaps") >= 1);
        assert!(number(&final_report, "/counters/dropped") >= 2);
        assert_eq!(number(&final_report, "/counters/completed"), completed);
        assert_eq!(final_report["stateful"].as_bool(), Some(true));
        assert_eq!(number(&final_report, "/counters/failed"), 0);
        assert_eq!(number(&final_report, "/intents/executed"), 0);
        assert_eq!(number(&final_report, "/intents/rejected"), 0);
        assert_eq!(number(&final_report, "/intents/unconfirmed"), 0);
        assert_eq!(number(&final_report, "/intents/pending"), 0);
        assert_eq!(final_report["consistent"].as_bool(), Some(true));
        assert!(
            final_report["script"]
                .as_str()
                .is_some_and(|path| path.ends_with("production-gap.lua")),
            "最终报告应指向实际脚本：{}",
            final_report["script"]
        );
        drop(handle);
        harness.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn production_script_without_lease_cannot_write_or_audit() {
        let harness = Harness::start(
            "script-production-unleased",
            Duration::from_millis(10),
            vec![boot::SampleSpec {
                address: 0x3000,
                len: 2,
            }],
        )
        .await;
        let target = harness.writable_target();
        let source = UNLEASED_SCRIPT.replace("__TARGET__", &format!("0x{target:x}"));
        let (handle, report_path) =
            harness.attach_script("production-unleased.lua", &source, false, 5_000, None);
        let report = wait_for_report(handle.as_ref(), "无写权脚本意图被拒", |report| {
            number(report, "/batches") >= 3
                && number(report, "/counters/completed") >= 3
                && number(report, "/intents/rejected") >= 3
                && number(report, "/intents/pending") == 0
                && report["consistent"].as_bool() == Some(true)
        })
        .await;
        assert_eq!(number(&report, "/intents/executed"), 0, "{report}");
        assert_eq!(number(&report, "/intents/unconfirmed"), 0, "{report}");
        assert_eq!(harness.commands(), 0, "无写权拒收路径不得发任何设备命令");

        let mut writer = WriteClient::connect(harness.url.clone())
            .await
            .expect("连接写服务");
        let audit = writer
            .list_audit(Request::new(p::Empty {}))
            .await
            .expect("查询审计")
            .into_inner();
        assert!(audit.entries.is_empty(), "被拒的脚本意图不得留下审计");

        let mut reader = SessionClient::connect(harness.url.clone())
            .await
            .expect("连接读服务");
        let read = reader
            .read_memory(Request::new(p::ReadRequest {
                address: format!("0x{target:x}"),
                len: 2,
            }))
            .await
            .expect("读回目标地址")
            .into_inner();
        assert_eq!(compact_hex(&read.data_hex), "0000");

        let final_report = shutdown_and_read_report(handle.as_ref(), &report_path).await;
        assert!(number(&final_report, "/intents/rejected") >= 3);
        assert_eq!(number(&final_report, "/intents/executed"), 0);
        assert_eq!(final_report["consistent"].as_bool(), Some(true));
        assert!(
            final_report["script"]
                .as_str()
                .is_some_and(|path| path.ends_with("production-unleased.lua")),
            "最终报告应指向实际脚本：{}",
            final_report["script"]
        );
        drop(handle);
        harness.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn checked_inline_swap_rejects_stale_and_invalid_candidates_and_rolls_back() {
        let harness = Harness::start(
            "script-inline-checked",
            Duration::from_millis(10),
            vec![boot::SampleSpec {
                address: 0x3000,
                len: 2,
            }],
        )
        .await;
        std::fs::write(
            harness.dir.path().join("script-deploy-max-step-us"),
            "250000\n",
        )
        .expect("明确指定测试环境的候选单批预算");
        let (handle, report_path) =
            harness.attach_script("inline-live.lua", SWAP_STATUS, false, 5_000, None);
        let before = wait_for_report(handle.as_ref(), "checked 换版前脚本运行", |report| {
            number(report, "/batches") >= 2 && report["consistent"].as_bool() == Some(true)
        })
        .await;
        let initial_identity = handle
            .inline_identity()
            .await
            .expect("无写权脚本应可读取审批身份");
        let commands = harness.commands();

        let inline_source = SWAP_STATUS.replace("swap_status", "inline_status");
        match handle
            .swap_inline_checked(&initial_identity, &inline_source, &WarmupPlan::default())
            .await
        {
            SwapOutcome::Switched {
                generation,
                carried_state,
            } => {
                assert!(!carried_state);
                assert!(generation > initial_identity.script_generation);
            }
            other => panic!("有效身份应允许内联切换：{other:?}"),
        }
        let active_identity = handle
            .inline_identity()
            .await
            .expect("切换后应能读取新身份");
        assert_ne!(active_identity, initial_identity);

        let stale = handle
            .swap_inline_checked(
                &initial_identity,
                &SWAP_STATUS.replace("swap_status", "stale_status"),
                &WarmupPlan::default(),
            )
            .await;
        match stale {
            SwapOutcome::Rejected { error } => {
                assert_eq!(error.code(), Code::StaleGeneration, "{error}");
            }
            other => panic!("旧身份必须拒绝换版：{other:?}"),
        }

        let invalid = handle
            .swap_inline_checked(
                &active_identity,
                "function step(state, batch)\n  return {}, {}\n",
                &WarmupPlan::default(),
            )
            .await;
        match invalid {
            SwapOutcome::Rejected { error } => {
                assert_eq!(error.code(), Code::SyntaxError, "{error}");
            }
            other => panic!("非法源码必须拒绝：{other:?}"),
        }
        assert_eq!(
            handle.inline_identity().await.expect("拒绝后身份仍可读"),
            active_identity,
            "非法源码不得改变活动脚本身份"
        );

        match handle.rollback_checked(&active_identity).await {
            SwapOutcome::RolledBack { .. } => {}
            other => panic!("当前身份应允许回退：{other:?}"),
        }
        let restored_identity = handle.inline_identity().await.expect("回退后应能读取身份");
        assert!(restored_identity.script_generation > active_identity.script_generation);
        assert_eq!(
            restored_identity.source_digest,
            initial_identity.source_digest
        );
        assert_eq!(
            restored_identity.artifact_digest,
            initial_identity.artifact_digest
        );

        let after = wait_for_report(handle.as_ref(), "回退后脚本继续运行", |report| {
            number(report, "/batches") > number(&before, "/batches")
                && report["consistent"].as_bool() == Some(true)
        })
        .await;
        assert_eq!(number(&after, "/intents/executed"), 0);
        assert_eq!(harness.commands(), commands, "无事务候选不得触碰 ECU");
        assert!(harness.audit().await.is_empty());
        let _ = shutdown_and_read_report(handle.as_ref(), &report_path).await;
        drop(handle);
        harness.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn inline_deploy_requires_frozen_budget_and_preserves_active_version() {
        for (suite, budget, expected) in [
            ("inline-missing-budget", None, Code::LimitsExceeded),
            ("inline-slow-candidate", Some("1"), Code::DeadlineMissed),
        ] {
            let harness = Harness::start(
                suite,
                Duration::from_millis(10),
                vec![boot::SampleSpec {
                    address: 0x3000,
                    len: 2,
                }],
            )
            .await;
            let path = harness.dir.path().join("script-deploy-max-step-us");
            if let Some(value) = budget {
                std::fs::write(&path, value).expect("设置预算");
            }
            let (handle, report_path) =
                harness.attach_script("live.lua", SWAP_STATUS, false, 5_000, None);
            wait_for_report(handle.as_ref(), "等建链代次稳定", |r| {
                number(r, "/batches") >= 2
            })
            .await;
            let id = handle.inline_identity().await.expect("原身份");
            std::fs::write(&path, "250000").expect("挂载后的修改不能放宽门限");
            let plan = WarmupPlan {
                samples: vec![],
                max_step_us: Some(250_000),
            };
            match handle
                .swap_inline_checked(&id, &SWAP_STATUS.replace("swap_status", "new"), &plan)
                .await
            {
                SwapOutcome::Rejected { error } => assert_eq!(error.code(), expected, "{error}"),
                other => panic!("预算缺失或超限不应换版：{other:?}"),
            }
            let candidate = harness.dir.path().join("candidate.lua");
            std::fs::write(&candidate, SWAP_STATUS).expect("写文件候选");
            match handle.swap(&candidate).await {
                SwapOutcome::Rejected { error } => assert_eq!(error.code(), expected, "{error}"),
                other => panic!("文件换版也必须遵守冻结预算：{other:?}"),
            }
            assert_eq!(handle.inline_identity().await.expect("原身份"), id);
            assert!(harness.audit().await.is_empty());
            let _ = shutdown_and_read_report(handle.as_ref(), &report_path).await;
            drop(handle);
            harness.stop().await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn grpc_script_runtime_trial_deploy_and_rollback_are_guarded() {
        let harness = Harness::start(
            "script-runtime-rpc",
            Duration::from_millis(10),
            vec![boot::SampleSpec {
                address: 0x3000,
                len: 2,
            }],
        )
        .await;
        let target = harness.writable_target();
        std::fs::write(
            harness.dir.path().join("script-deploy-max-step-us"),
            "250000\n",
        )
        .expect("明确指定测试环境的候选单批预算");
        let (handle, report_path) =
            harness.attach_script("rpc-live.lua", SWAP_STATUS, false, 5_000, None);
        let before = wait_for_report(handle.as_ref(), "RPC 操作前脚本运行", |report| {
            number(report, "/batches") >= 2 && report["consistent"].as_bool() == Some(true)
        })
        .await;
        let mut client = ScriptRuntimeClient::connect(harness.url.clone())
            .await
            .expect("连接脚本运行时服务");
        let initial = client
            .inspect(Request::new(p::Empty {}))
            .await
            .expect("Inspect 当前脚本身份")
            .into_inner();
        let (token, _) = harness.lease("script-runtime-rpc").await;
        let trial_source = SWAP_B.replace("__TARGET__", &format!("0x{target:x}"));

        // 缺少写权租约必须在任何脚本操作前拒绝。
        let missing_lease = client
            .change(Request::new(p::ScriptChange {
                expected: Some(initial.clone()),
                operation: "trial".to_owned(),
                source: trial_source.clone(),
            }))
            .await
            .expect_err("无租约 trial 必须拒绝");
        assert_eq!(missing_lease.code(), tonic::Code::PermissionDenied);

        let mut trial_request = Request::new(p::ScriptChange {
            expected: Some(initial.clone()),
            operation: "trial".to_owned(),
            source: trial_source,
        });
        trial_request
            .metadata_mut()
            .insert("x-openape-lease", token.parse().expect("写权租约元数据"));
        let trial = client
            .change(trial_request)
            .await
            .expect("合法 trial 应成功")
            .into_inner();
        assert_eq!(trial.trial_outputs, 1, "trial 应返回候选输出计数");
        assert_eq!(trial.trial_intents, 1, "trial 应返回候选意图计数");
        assert_eq!(trial.current.as_ref(), Some(&initial));
        assert_eq!(
            client
                .inspect(Request::new(p::Empty {}))
                .await
                .expect("trial 后 Inspect")
                .into_inner(),
            initial,
            "trial 不得替换活动脚本身份"
        );
        let after_trial =
            wait_for_report(handle.as_ref(), "trial 后原脚本继续运行", |report| {
                number(report, "/batches") > number(&before, "/batches")
                    && report["consistent"].as_bool() == Some(true)
            })
            .await;
        assert!(
            after_trial["script"]
                .as_str()
                .is_some_and(|path| path.ends_with("rpc-live.lua")),
            "trial 不得改变运行中的脚本：{after_trial}"
        );
        assert_eq!(
            harness.read_target(target).await,
            "0000",
            "trial 意图不得写入 ECU"
        );
        assert!(harness.audit().await.is_empty(), "trial 不得写入设备审计");

        // 如果部署仍使用空批、只执行第一档或漏传任一类输入，坏候选会错误生效。
        let mut bad = Request::new(p::ScriptChange {
            expected: Some(initial.clone()),
            operation: "deploy".to_owned(),
            source: SWAP_STATUS.replace(
                "state.n = state.n + 1",
                "if batch.batch_no == 2 and #batch.signals == 700 and #batch.frames > 0 and #batch.dtos > 0 then error('mixed') end",
            ),
        });
        bad.metadata_mut()
            .insert("x-openape-lease", token.parse().expect("写权租约元数据"));
        let rejected = client.change(bad).await.expect_err("第二档样例异常应拒绝");
        assert_eq!(rejected.code(), tonic::Code::FailedPrecondition);
        assert!(rejected.message().contains(Code::RuntimeError.as_str()));
        assert!(!rejected.message().contains("mixed"));
        assert_eq!(
            client
                .inspect(Request::new(p::Empty {}))
                .await
                .expect("旧版本仍在运行")
                .into_inner(),
            initial
        );
        assert!(harness.audit().await.is_empty());

        let deployed_source = SWAP_STATUS.replace("swap_status", "rpc_deployed");
        let mut deploy_request = Request::new(p::ScriptChange {
            expected: Some(initial.clone()),
            operation: "deploy".to_owned(),
            source: deployed_source,
        });
        deploy_request
            .metadata_mut()
            .insert("x-openape-lease", token.parse().expect("写权租约元数据"));
        let deployed = client
            .change(deploy_request)
            .await
            .expect("合法 deploy 应成功")
            .into_inner()
            .current
            .expect("deploy 回执应携带当前身份");
        assert!(deployed.generation > initial.generation);
        assert_ne!(deployed.source_digest, initial.source_digest);
        let report: serde_json::Value =
            serde_json::from_str(&handle.report_json().await).expect("部署报告");
        assert_eq!(number(&report, "/deploy_max_step_us"), 250_000);
        let timings = report["warmup_step_us"].as_array().expect("预热分批耗时");
        assert_eq!(timings.len(), 2);
        assert!(
            timings
                .iter()
                .all(|us| matches!(us.as_u64(), Some(1..=250_000)))
        );

        let mut stale_request = Request::new(p::ScriptChange {
            expected: Some(initial.clone()),
            operation: "rollback".to_owned(),
            source: String::new(),
        });
        stale_request
            .metadata_mut()
            .insert("x-openape-lease", token.parse().expect("写权租约元数据"));
        let stale = client
            .change(stale_request)
            .await
            .expect_err("陈旧身份 rollback 必须拒绝");
        assert_eq!(stale.code(), tonic::Code::Aborted);

        let mut rollback_request = Request::new(p::ScriptChange {
            expected: Some(deployed.clone()),
            operation: "rollback".to_owned(),
            source: String::new(),
        });
        rollback_request
            .metadata_mut()
            .insert("x-openape-lease", token.parse().expect("写权租约元数据"));
        let restored = client
            .change(rollback_request)
            .await
            .expect("当前身份 rollback 应成功")
            .into_inner()
            .current
            .expect("rollback 回执应携带当前身份");
        assert!(restored.generation > deployed.generation);
        assert_eq!(restored.source_digest, initial.source_digest);
        let report: serde_json::Value =
            serde_json::from_str(&handle.report_json().await).expect("回退报告");
        assert_eq!(report["warmup_step_us"], serde_json::json!([]));
        assert_eq!(
            client
                .inspect(Request::new(p::Empty {}))
                .await
                .expect("rollback 后 Inspect")
                .into_inner(),
            restored,
            "rollback 后 Inspect 应与回执身份一致"
        );
        assert_eq!(
            harness.read_target(target).await,
            "0000",
            "无写候选不得改 ECU"
        );
        assert!(harness.audit().await.is_empty(), "无写候选不得产生设备审计");

        let _ = shutdown_and_read_report(handle.as_ref(), &report_path).await;
        drop(handle);
        harness.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn checked_calibration_trial_writes_only_the_approved_unique_intent() {
        let harness = Harness::start(
            "checked-calibration-script-trial",
            Duration::from_millis(10),
            vec![boot::SampleSpec {
                address: 0x3000,
                len: 2,
            }],
        )
        .await;
        let target = harness.writable_target();
        let (handle, report_path) =
            harness.attach_script("checked-trial-live.lua", SWAP_STATUS, false, 5_000, None);
        let _ = wait_for_report(
            handle.as_ref(),
            "核对式批写 trial 前脚本运行",
            |report| {
                number(report, "/batches") >= 2 && report["consistent"].as_bool() == Some(true)
            },
        )
        .await;

        let mut runtime = ScriptRuntimeClient::connect(harness.url.clone())
            .await
            .expect("连接脚本运行时服务");
        let initial = runtime
            .inspect(Request::new(p::Empty {}))
            .await
            .expect("读取当前脚本身份")
            .into_inner();
        let trial_source = SWAP_B.replace("__TARGET__", &format!("0x{target:x}"));
        let tree = harness.state.tree().cloned().expect("变量树已加载");
        let variable = tree
            .iter()
            .find(|variable| u64::from(variable.address().get()) == target)
            .expect("找到试写目标");
        let symbol = variable.symbol().to_string();
        let mut adapter = p::adapter_client::AdapterClient::connect(harness.url.clone())
            .await
            .expect("连接适配能力服务");
        let capabilities = adapter
            .query_capabilities(Request::new(p::Empty {}))
            .await
            .expect("读取实例与连接代次")
            .into_inner();
        let (token, holder) = harness.lease("checked-trial-human").await;
        let baseline = harness.commands();

        let checked_request = |write: p::WriteRequest, source: String| p::CheckedBatch {
            instance: capabilities.instance_id.clone(),
            revision: u64::from(capabilities.config_revision),
            epoch: capabilities.connection_epoch,
            mode: "elf_only".to_owned(),
            originals: vec![vec![0, 0]],
            writes: vec![write],
            trial: Some(p::ScriptChange {
                expected: Some(initial.clone()),
                operation: "trial".to_owned(),
                source,
            }),
        };
        let write = |address: u64, bytes: &str| p::WriteRequest {
            address: format!("0x{address:x}"),
            len: 2,
            data_hex: bytes.to_owned(),
            symbol: symbol.clone(),
            actor: String::new(),
            value: None,
        };

        // 没有写权时，即使唯一意图完全匹配也必须拒绝。
        let mut checked =
            p::checked_calibration_client::CheckedCalibrationClient::connect(harness.url.clone())
                .await
                .expect("连接核对式标定服务");
        let denied = checked
            .write_batch(Request::new(checked_request(
                write(target, "CCDD"),
                trial_source.clone(),
            )))
            .await
            .expect_err("无写权不得试运行或写入");
        assert_eq!(denied.code(), tonic::Code::PermissionDenied);

        // 地址、目标字节或意图数量任一不符都在设备写入前中止。
        let multiple = format!(
            r#"
state_version = 1
function init(config) return {{}} end
function step(state, batch)
  return {{}}, {{
    {{ id = batch.batch_no, address = 0x{target:x}, data = "\xCC\xDD" }},
    {{ id = batch.batch_no + 1, address = 0x{target:x}, data = "\xEE\xFF" }}
  }}
end
"#
        );
        for (label, request) in [
            (
                "人工声明错误地址",
                checked_request(write(target + 2, "CCDD"), trial_source.clone()),
            ),
            (
                "人工声明错误字节",
                checked_request(write(target, "EEFF"), trial_source.clone()),
            ),
            (
                "脚本产生多个意图",
                checked_request(write(target, "CCDD"), multiple),
            ),
        ] {
            let mut request = Request::new(request);
            request
                .metadata_mut()
                .insert("x-openape-lease", token.parse().expect("写权租约元数据"));
            let error = checked
                .write_batch(request)
                .await
                .expect_err("与审批不符的 trial 不得写入");
            assert_eq!(error.code(), tonic::Code::Aborted, "{label}: {error}");
            assert!(harness.audit().await.is_empty(), "{label} 不得留下审计");
        }
        assert_eq!(harness.commands(), baseline, "拒绝路径不得触碰 ECU");
        assert_eq!(
            harness.read_target(target).await,
            "0000",
            "拒绝路径不得改值"
        );

        let mut request = Request::new(checked_request(write(target, "CCDD"), trial_source));
        request
            .metadata_mut()
            .insert("x-openape-lease", token.parse().expect("写权租约元数据"));
        let result = checked
            .write_batch(request)
            .await
            .expect("匹配的唯一 trial 经原值与写权核验后写入")
            .into_inner();
        assert!(result.committed, "核对式批写应提交：{result:?}");
        assert!(result.unrestored.is_empty(), "不应有未恢复项目：{result:?}");
        assert_eq!(result.written.len(), 1);
        assert_eq!(compact_hex(&result.written[0].before_hex), "0000");
        assert_eq!(compact_hex(&result.written[0].after_hex), "ccdd");
        assert_eq!(harness.read_target(target).await, "ccdd");
        let audit = harness.audit().await;
        assert_eq!(audit.len(), 1, "一次获批写入应留下且只留下单条审计");
        assert_eq!(audit[0].actor, holder, "审计归属取写权持有者");
        assert_eq!(audit[0].symbol, symbol);
        assert_eq!(audit[0].address, format!("0x{target:08x}"));
        assert_eq!(compact_hex(&audit[0].before_hex), "0000");
        assert_eq!(compact_hex(&audit[0].after_hex), "ccdd");
        assert!(harness.commands() >= baseline + 3, "应执行读-写-回读");

        let _ = shutdown_and_read_report(handle.as_ref(), &report_path).await;
        drop(handle);
        harness.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn checked_inline_operations_reject_script_with_write_lease() {
        let harness = Harness::start(
            "script-inline-leased",
            Duration::from_millis(10),
            vec![boot::SampleSpec {
                address: 0x3000,
                len: 2,
            }],
        )
        .await;
        let (token, _) = harness.lease("inline-lease").await;
        let (handle, report_path) =
            harness.attach_script("inline-leased.lua", SWAP_STATUS, false, 5_000, Some(token));
        let _ = wait_for_report(handle.as_ref(), "带写权脚本运行", |report| {
            number(report, "/batches") >= 2 && report["consistent"].as_bool() == Some(true)
        })
        .await;

        match handle.inline_identity().await {
            Err(error) => assert_eq!(error.code(), Code::Busy, "{error}"),
            Ok(identity) => panic!("带写权脚本不得签发内联审批身份：{identity:?}"),
        }
        // 传入占位身份：带写权脚本必须在候选生效前拒绝 checked 操作。
        let identity = script::InlineScriptIdentity {
            script_generation: 0,
            config_generation: 0,
            source_digest: String::new(),
            artifact_digest: String::new(),
            mapping_digest: String::new(),
            epoch: None,
        };
        match handle
            .swap_inline_checked(&identity, SWAP_STATUS, &WarmupPlan::default())
            .await
        {
            SwapOutcome::Rejected { error } => assert_eq!(error.code(), Code::Busy, "{error}"),
            other => panic!("带写权脚本必须拒绝 checked 换版：{other:?}"),
        }
        match handle.rollback_checked(&identity).await {
            SwapOutcome::Rejected { .. } => {}
            other => panic!("带写权脚本必须拒绝 checked 回退：{other:?}"),
        }
        let _ = shutdown_and_read_report(handle.as_ref(), &report_path).await;
        drop(handle);
        harness.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn explicit_swap_and_rollback_keep_lease_audit_and_no_file_watch() {
        let harness = Harness::start(
            "script-swap-rollback",
            Duration::from_millis(10),
            vec![boot::SampleSpec {
                address: 0x3000,
                len: 2,
            }],
        )
        .await;
        let target = harness.writable_target();
        let (token, holder_actor) = harness.lease("script-swap").await;
        let a_source = SWAP_A.replace("__TARGET__", &format!("0x{target:x}"));
        std::fs::write(
            harness.dir.path().join("script-deploy-max-step-us"),
            "250000",
        )
        .expect("明确设置部署预算");
        let (handle, report_path) =
            harness.attach_script("swap-a.lua", &a_source, false, 5_000, Some(token));
        let initial = wait_for_report(handle.as_ref(), "旧版脚本首拍写入", |report| {
            number(report, "/batches") >= 2
                && number(report, "/intents/executed") >= 1
                && report["consistent"].as_bool() == Some(true)
        })
        .await;
        assert_eq!(number(&initial, "/intents/executed"), 1, "{initial}");
        let baseline_batches = number(&initial, "/batches");
        assert_eq!(harness.read_target(target).await, "aabb");
        assert_eq!(harness.audit().await.len(), 1);

        let b_path = harness.dir.path().join("swap-b.lua");
        std::fs::write(
            &b_path,
            SWAP_B.replace("__TARGET__", &format!("0x{target:x}")),
        )
        .expect("写候选脚本");
        let untouched =
            wait_for_report(handle.as_ref(), "未调用切换不自动换版", |report| {
                number(report, "/batches") >= baseline_batches + 2
                    && number(report, "/intents/executed") == 1
            })
            .await;
        assert!(
            untouched["script"]
                .as_str()
                .is_some_and(|path| path.ends_with("swap-a.lua")),
            "未显式调用切换时不得自动换版：{untouched}"
        );
        assert_eq!(untouched["rollback"]["available"].as_bool(), Some(false));
        assert_eq!(harness.read_target(target).await, "aabb");

        let plan = WarmupPlan {
            samples: vec![openape_script::BatchIn::empty(1, 1, 1, 0)],
            max_step_us: Some(2_000_000),
        };
        let switched_generation = match handle.swap_with_warmup(&b_path, &plan).await {
            SwapOutcome::Switched {
                generation,
                carried_state,
            } => {
                assert!(!carried_state, "无状态脚本换版不应携带旧状态");
                generation
            }
            other => panic!("显式换版应成功：{other:?}"),
        };
        let after_swap = wait_for_report(handle.as_ref(), "新版脚本写入", |report| {
            report["script"]
                .as_str()
                .is_some_and(|path| path.ends_with("swap-b.lua"))
                && number(report, "/intents/executed") >= 2
                && number(report, "/generation") == switched_generation
        })
        .await;
        assert_eq!(after_swap["rollback"]["available"].as_bool(), Some(true));
        assert!(
            after_swap["rollback"]["script"]
                .as_str()
                .is_some_and(|path| path.ends_with("swap-a.lua")),
            "报告应标出可回退版本：{after_swap}"
        );
        assert_eq!(harness.read_target(target).await, "ccdd");
        let audit = harness.audit().await;
        assert_eq!(audit.len(), 2, "换版后写意图仍须逐条审计");
        assert!(audit.iter().all(|entry| entry.actor == holder_actor));

        match handle.rollback().await {
            SwapOutcome::RolledBack { .. } => {}
            other => panic!("显式回退应成功：{other:?}"),
        }
        let after_rollback = wait_for_report(handle.as_ref(), "回退后旧版写入", |report| {
            report["script"]
                .as_str()
                .is_some_and(|path| path.ends_with("swap-a.lua"))
                && number(report, "/intents/executed") >= 3
                && number(report, "/generation") > switched_generation
        })
        .await;
        assert_eq!(
            after_rollback["rollback"]["available"].as_bool(),
            Some(false)
        );
        assert_eq!(harness.read_target(target).await, "aabb");
        assert_eq!(harness.audit().await.len(), 3, "回退后的写入仍须审计");

        let final_report = shutdown_and_read_report(handle.as_ref(), &report_path).await;
        assert!(
            final_report["script"]
                .as_str()
                .is_some_and(|path| path.ends_with("swap-a.lua")),
            "最终报告应指回旧版脚本：{final_report}"
        );
        assert_eq!(final_report["consistent"].as_bool(), Some(true));
        drop(handle);
        harness.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn failed_candidate_keeps_old_script_and_does_not_touch_device() {
        let harness = Harness::start(
            "script-swap-invalid",
            Duration::from_millis(10),
            vec![boot::SampleSpec {
                address: 0x3000,
                len: 2,
            }],
        )
        .await;
        std::fs::write(
            harness.dir.path().join("script-deploy-max-step-us"),
            "250000",
        )
        .expect("明确设置部署预算");
        let (handle, report_path) =
            harness.attach_script("swap-live.lua", SWAP_STATUS, false, 5_000, None);
        let before = wait_for_report(handle.as_ref(), "旧脚本运行", |report| {
            number(report, "/batches") >= 2 && report["consistent"].as_bool() == Some(true)
        })
        .await;
        let baseline = number(&before, "/batches");
        let commands = harness.commands();
        let bad = harness.dir.path().join("swap-invalid.lua");
        std::fs::write(&bad, "function step(state, batch)\n  return {}, {}\n").expect("写候选脚本");
        match handle.swap(&bad).await {
            SwapOutcome::Rejected { error } => {
                assert_eq!(error.code(), Code::SyntaxError, "{error}");
            }
            other => panic!("语法错误候选必须拒绝：{other:?}"),
        }
        // 可编译但首拍失败，必须在激活前拒绝，保留旧脚本与审计。
        let broken = harness.dir.path().join("swap-broken-step.lua");
        std::fs::write(
            &broken,
            SWAP_STATUS.replace("state.n = state.n + 1", "error('warmup failed')"),
        )
        .expect("写入坏样例");
        let plan = WarmupPlan {
            samples: vec![openape_script::BatchIn::empty(1, 1, 1, 0)],
            max_step_us: None,
        };
        match handle.swap_with_warmup(&broken, &plan).await {
            SwapOutcome::Rejected { error } => {
                assert_eq!(error.code(), Code::RuntimeError, "{error}")
            }
            other => panic!("首拍失败候选必须拒绝：{other:?}"),
        }
        let after = wait_for_report(handle.as_ref(), "拒绝后旧脚本继续", |report| {
            number(report, "/batches") >= baseline + 2
                && report["script"]
                    .as_str()
                    .is_some_and(|path| path.ends_with("swap-live.lua"))
        })
        .await;
        assert_eq!(
            number(&after, "/counters/failed"),
            0,
            "换版失败不得让旧脚本失败"
        );
        assert_eq!(number(&after, "/intents/executed"), 0);
        assert_eq!(harness.commands(), commands, "失败的候选不得产生设备命令");
        let _ = shutdown_and_read_report(handle.as_ref(), &report_path).await;
        drop(handle);
        harness.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn interaction_lease_blocks_swap_until_released() {
        let harness = Harness::start(
            "script-swap-interaction",
            Duration::from_millis(10),
            vec![boot::SampleSpec {
                address: 0x3000,
                len: 2,
            }],
        )
        .await;
        std::fs::write(
            harness.dir.path().join("script-deploy-max-step-us"),
            "250000",
        )
        .expect("明确设置部署预算");
        let (handle, report_path) =
            harness.attach_script("swap-interaction-a.lua", SWAP_STATUS, false, 5_000, None);
        let before = wait_for_report(handle.as_ref(), "交互独占前旧脚本运行", |report| {
            number(report, "/batches") >= 2 && report["consistent"].as_bool() == Some(true)
        })
        .await;
        let baseline = number(&before, "/batches");
        let b_path = harness.dir.path().join("swap-interaction-b.lua");
        std::fs::write(&b_path, format!("{SWAP_STATUS}\n-- version b\n")).expect("写候选脚本");

        let mut interaction = InteractionClient::connect(harness.url.clone())
            .await
            .expect("连接交互服务");
        let grant = interaction
            .acquire(Request::new(p::ActorRequest {
                kind: "human".to_owned(),
                name: "operator".to_owned(),
            }))
            .await
            .expect("申请交互独占")
            .into_inner();
        match handle.swap(&b_path).await {
            SwapOutcome::Rejected { error } => {
                assert_eq!(error.code(), Code::Busy, "{error}");
                assert!(error.message().contains("独占操作"), "{error}");
            }
            other => panic!("交互独占期间必须拒绝切换：{other:?}"),
        }
        let held = wait_for_report(
            handle.as_ref(),
            "交互独占期间旧脚本继续",
            |report| {
                number(report, "/batches") >= baseline + 2
                    && report["script"]
                        .as_str()
                        .is_some_and(|path| path.ends_with("swap-interaction-a.lua"))
            },
        )
        .await;
        assert_eq!(held["rollback"]["available"].as_bool(), Some(false));

        let mut release = Request::new(p::Empty {});
        release.metadata_mut().insert(
            "x-openape-interaction",
            grant.token.parse().expect("交互令牌"),
        );
        interaction.release(release).await.expect("释放交互独占");
        match handle.swap(&b_path).await {
            SwapOutcome::Switched { .. } => {}
            other => panic!("释放交互独占后显式切换应成功：{other:?}"),
        }
        let after = wait_for_report(handle.as_ref(), "释放后新版运行", |report| {
            report["script"]
                .as_str()
                .is_some_and(|path| path.ends_with("swap-interaction-b.lua"))
                && number(report, "/batches") > baseline
        })
        .await;
        assert_eq!(after["rollback"]["available"].as_bool(), Some(true));
        let _ = shutdown_and_read_report(handle.as_ref(), &report_path).await;
        drop(handle);
        harness.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pending_takeover_blocks_swap_before_reading_candidate() {
        let dir = TestDir::create("script-swap-takeover");
        std::fs::write(
            dir.path().join("takeover.pending"),
            "{\"requires_review\":true}\n",
        )
        .expect("写接管待核查记录");
        let mut state = AppState::idle(Arc::new(Metrics::new()));
        state.bind_state_dir(dir.path()).expect("绑定状态目录");
        let state = Arc::new(state);
        let report_path = dir.path().join("takeover-report.json");
        let handle = script::attach(&state, &script_args(&dir, &report_path))
            .expect("接管封锁不阻止既有脚本挂载")
            .expect("应返回脚本句柄");
        let missing = dir.path().join("never-read.lua");
        for outcome in [handle.swap(&missing).await, handle.rollback().await] {
            match outcome {
                SwapOutcome::Rejected { error } => {
                    assert_eq!(error.code(), Code::Busy, "{error}");
                    assert!(error.message().contains("人工接管待核查"), "{error}");
                }
                other => panic!("接管待核查期间必须拒绝切换或回退：{other:?}"),
            }
        }
        let final_report = shutdown_and_read_report(handle.as_ref(), &report_path).await;
        assert!(
            final_report["script"]
                .as_str()
                .is_some_and(|path| path.ends_with("link-adapter.lua")),
            "被拒的切换不得改写报告路径：{final_report}"
        );
        assert_eq!(final_report["rollback"]["available"].as_bool(), Some(false));
    }
}
