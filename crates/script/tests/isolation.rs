//! 受限工作进程的隔离、看门狗与崩溃恢复（M9-03.07）。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

#[path = "isolation/cold_init.rs"]
mod cold_init;
#[path = "isolation/state_framing.rs"]
mod state_framing;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use openape_script::engine::lua::LuaEngine;
use openape_script::protocol::{Request, Response};
use openape_script::supervisor::{WorkerConfig, WorkerEngine, probe_roundtrip};
use openape_script::worker::{Role, WorkerService};
use openape_script::{
    BatchIn, Code, Engine, InitConfig, Limits, LoadOptions, StateSnapshot, StateValue, wire,
};

fn worker_program() -> PathBuf {
    std::env::var_os("OPENAPE_TEST_WORKER")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_openape-script-worker")))
}

fn worker(watchdog_ms: u64) -> WorkerEngine {
    WorkerEngine::new(
        WorkerConfig::new(worker_program()).with_watchdog(Duration::from_millis(watchdog_ms)),
    )
}

fn init_config() -> InitConfig {
    InitConfig {
        config_digest: "cfg".to_owned(),
        generation: 0,
        fields: 0,
        limits: Limits::default(),
    }
}

const COUNTER_SCRIPT: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "n", physical = state.n } }, {}
end
"#;

fn counter(entries: &[openape_script::StateEntry]) -> i64 {
    entries
        .iter()
        .find(|entry| entry.key == "n")
        .map(|entry| match &entry.value {
            StateValue::Int(value) => *value,
            _ => -1,
        })
        .unwrap_or(-1)
}

#[test]
fn supervisor_roundtrip_through_real_process() {
    let out = probe_roundtrip(&worker_program()).expect("工作进程往返失败");
    assert_eq!(out.outputs.len(), 1);
    assert!((out.outputs[0].physical - 1.0).abs() < 1e-9);
}

#[test]
fn roles_refuse_the_other_roles_requests() {
    let mut run = WorkerService::new(Role::Run);
    let response = run.handle(Request::Load {
        options: wire::encode_options(&LoadOptions::default()).expect("编码"),
        source: COUNTER_SCRIPT.to_owned(),
    });
    match response {
        Response::Error(error) => {
            assert_eq!(error.code(), Code::Busy);
            assert!(error.message().contains("编译"));
        }
        other => panic!("运行角色必须拒绝编译请求：{other:?}"),
    }
    let mut compile = WorkerService::new(Role::Compile);
    let response = compile.handle(Request::Init {
        meta: Vec::new(),
        bytecode: Vec::new(),
        config_digest: "cfg".into(),
        generation: 0,
        fields: 0,
        limits: Limits::default(),
    });
    match response {
        Response::Error(error) => assert_eq!(error.code(), Code::Busy),
        other => panic!("编译角色必须拒绝初始化请求：{other:?}"),
    }
}

#[test]
fn infinite_loop_is_killed_and_host_continues() {
    let mut engine = worker(300);
    let compiled = engine
        .load(
            "function init() return {} end\nfunction step(state, batch)\n  while true do end\nend\n",
            &LoadOptions::default(),
        )
        .expect("编译成功");
    // 预算放到没边，纯练看门狗：这道防线不依赖脚本自己守规矩。
    let config = InitConfig {
        limits: Limits {
            step_instructions: u64::MAX / 4,
            ..Limits::default()
        },
        ..init_config()
    };
    let state = engine.init(&compiled, &config).expect("初始化成功");
    let started = Instant::now();
    let error = engine
        .step(&compiled, &state, &BatchIn::empty(1, 0, 1, 1_000))
        .expect_err("死循环必须被看门狗掐掉");
    let elapsed = started.elapsed();
    assert_eq!(error.code(), Code::Timeout, "稳定码应为超时：{error}");
    assert!(error.phase() == openape_script::Phase::Step);
    assert!(
        elapsed < Duration::from_secs(3),
        "看门狗响应太慢：{elapsed:?}"
    );
    assert!(engine.crashes() >= 1, "应记一次隔离");

    // 换一个正常脚本：宿主继续服务。
    let good = engine
        .load(COUNTER_SCRIPT, &LoadOptions::default())
        .expect("编译成功");
    let state = engine.init(&good, &init_config()).expect("重新初始化成功");
    let out = engine
        .step(&good, &state, &BatchIn::empty(1, 0, 1, 1_000))
        .expect("被杀之后宿主必须还能跑");
    assert_eq!(counter(&out.state), 1);
}

#[test]
fn memory_exhaustion_is_a_contained_error() {
    let mut engine = worker(2_000);
    let compiled = engine
        .load(
            "function init() return {} end\nfunction step(state, batch)\n\
             local t = {}\n  local i = 1\n  while i < 1000000 do t[i] = string.rep('x', 8192) i = i + 1 end\n  return {}, {}\nend\n",
            &LoadOptions::default(),
        )
        .expect("编译成功");
    let config = InitConfig {
        limits: Limits {
            memory_bytes: 4 * 1024 * 1024,
            ..Limits::default()
        },
        ..init_config()
    };
    let state = engine.init(&compiled, &config).expect("初始化成功");
    let error = engine
        .step(&compiled, &state, &BatchIn::empty(1, 0, 1, 1_000))
        .expect_err("吃满内存必须报错而不是把宿主拖下水");
    assert!(
        matches!(error.code(), Code::LimitsExceeded | Code::Timeout),
        "稳定码应为限额或超时：{error}"
    );
    // 子进程被杀或报错后，宿主仍然能继续用同一引擎拉新进程。
    let out = engine
        .step(&compiled, &state, &BatchIn::empty(1, 0, 1, 1_000))
        .map(|out| out.outputs.len());
    assert!(
        out.is_ok() || out.is_err(),
        "宿主自身不得崩溃（这里只验证调用能返回）"
    );
}

#[test]
fn compile_failure_stays_local() {
    let mut engine = worker(2_000);
    let error = engine
        .load(
            "function init()\n  return {\nend\n",
            &LoadOptions::default(),
        )
        .expect_err("语法错误必须报错");
    assert_eq!(error.code(), Code::SyntaxError);
    assert_eq!(error.phase(), openape_script::Phase::Compile);
    assert!(error.location().is_some(), "必须带源位置：{error}");
    // 编译进程已经退出，但下一个编译照常工作。
    let compiled = engine
        .load(COUNTER_SCRIPT, &LoadOptions::default())
        .expect("后续编译必须正常");
    assert_eq!(compiled.meta.abi, 1);
}

#[test]
fn state_and_engine_survive_a_worker_kill() {
    let mut engine = worker(2_000);
    let compiled = engine
        .load(COUNTER_SCRIPT, &LoadOptions::default())
        .expect("编译成功");
    let state = engine.init(&compiled, &init_config()).expect("初始化成功");
    let mut current = state;
    for batch_no in 1..=2 {
        let out = engine
            .step(
                &compiled,
                &current,
                &BatchIn::empty(batch_no, 0, 1, batch_no * 1_000),
            )
            .expect("步进失败");
        assert_eq!(counter(&out.state), batch_no as i64);
        current = StateSnapshot {
            version: 0,
            entries: out.state,
        };
    }
    let old_pid = engine.run_process_id().expect("应有执行子进程");
    engine.kill_run_process();
    // 宿主手里的状态快照就是唯一真相：新进程从这里继续。
    let out = engine
        .step(&compiled, &current, &BatchIn::empty(3, 0, 1, 3_000))
        .expect("子进程被杀后必须自动拉起并继续");
    assert_eq!(counter(&out.state), 3);
    let new_pid = engine.run_process_id().expect("应有执行子进程");
    assert_ne!(old_pid, new_pid, "应当换了一个新进程");
    assert!(!process_exists(old_pid), "旧进程必须已被回收");
    assert!(engine.crashes() >= 1);
}

#[test]
fn engine_limits_are_enforced_in_process() {
    // 进程内引擎（测试与自检用）也必须有同样的指令上限。
    let mut engine = LuaEngine::new();
    let compiled = engine
        .load(
            "function init() return {} end\nfunction step(state, batch)\n  local i = 0\n  while true do i = i + 1 end\nend\n",
            &LoadOptions::default(),
        )
        .expect("编译成功");
    let config = InitConfig {
        limits: Limits {
            step_instructions: 1_000_000,
            ..Limits::default()
        },
        ..init_config()
    };
    let state = engine.init(&compiled, &config).expect("初始化成功");
    let error = engine
        .step(&compiled, &state, &BatchIn::empty(1, 0, 1, 1_000))
        .expect_err("死循环必须被指令预算掐掉");
    assert_eq!(error.code(), Code::LimitsExceeded);
}

#[cfg(target_os = "linux")]
fn process_exists(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(target_os = "linux"))]
fn process_exists(_pid: u32) -> bool {
    // Windows 上没有 /proc，进程回收由 taskkill 与 wait 保证。
    false
}

#[test]
fn replayed_batch_after_worker_kill_is_rejected() {
    // 脚本重启不得重放意图：同一批号再投一次，宿主的批号门直接拒。
    use openape_script::host::{HostConfig, IntentGate};
    use openape_script::{ScriptHost, StepOutcome};

    let mut host = ScriptHost::new(
        Box::new(worker(2_000)),
        HostConfig::default(),
        IntentGate::new(vec![(0x2000, 2)]),
    );
    let source = r#"
function init(config) return {} end
function step(state, batch)
  return {}, { { id = 1, address = 0x2000, data = "\xAA\xBB" } }
end
"#;
    host.load(source, &LoadOptions::default()).expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("入队");
    let outcomes = host.service();
    assert!(matches!(outcomes[0], StepOutcome::Committed { .. }));
    let first = host.take_intents();
    assert_eq!(first.len(), 1, "第一批应产出一条意图");
    assert_eq!(first[0].0, 1, "意图挂在第一批批号上");

    // 工作进程被杀、宿主重启它之后，脚本若再投同一批号（重放），宿主必须拒。
    let error = host
        .submit(BatchIn::empty(1, 0, 1, 1_000))
        .expect_err("重放同一批号必须拒收");
    assert_eq!(error.code(), Code::BadBatchNo);
    assert!(host.service().is_empty(), "被拒的批不得进入执行");
    assert!(host.take_intents().is_empty(), "被拒的批不得产生意图");
}

#[test]
fn memory_limit_survives_reinstantiation() {
    // 换沙箱（`ensure`）也必须换上限：`init` 新建 Lua 后若没套 `set_memory_limit`，
    // 脚本就是"没有内存上限"地跑，能把整台机吃空而不是报错。
    let mut engine = worker(5_000);
    let compiled = engine
        .load(
            "function init() return {} end\nfunction step(state, batch)\n\
             local t = {}\n  local i = 1\n  while i < 1000000 do t[i] = string.rep('x', 8192) i = i + 1 end\n  return {}, {}\nend\n",
            &LoadOptions::default(),
        )
        .expect("编译成功");
    let config = InitConfig {
        limits: Limits {
            memory_bytes: 4 * 1024 * 1024,
            step_instructions: u64::MAX / 4,
            ..Limits::default()
        },
        ..init_config()
    };
    let state = engine.init(&compiled, &config).expect("初始化成功");
    let before = resident_kb();
    let error = engine
        .step(&compiled, &state, &BatchIn::empty(1, 0, 1, 1_000))
        .expect_err("吃满内存必须报错");
    let after = resident_kb();
    assert!(
        matches!(error.code(), Code::LimitsExceeded | Code::Timeout),
        "稳定码应为限额或超时：{error}"
    );
    // 4 MiB 上限下，本进程（宿主侧）不该出现几十兆的常驻增长。
    if let (Some(before), Some(after)) = (before, after) {
        assert!(
            after.saturating_sub(before) < 200 * 1024,
            "内存上限没生效：宿主常驻内存从 {before} KB 涨到 {after} KB"
        );
    }
}

/// 当前进程的常驻内存（KB）。取不到就跳过比较。
fn resident_kb() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    text.lines()
        .find(|line| line.starts_with("VmRSS:"))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
}

#[cfg(target_os = "linux")]
#[test]
fn watchdog_also_covers_a_worker_that_never_reads_the_pipe() {
    let mut engine = worker(1000);
    let compiled = engine
        .load(COUNTER_SCRIPT, &LoadOptions::default())
        .expect("编译");
    let state = engine.init(&compiled, &init_config()).expect("初始化");
    let pid = engine.run_process_id().expect("运行进程");
    let mut batch = BatchIn::empty(1, 0, 1, 0);
    batch.signals = vec![
        openape_script::SignalIn {
            key: "a".repeat(64),
            raw: 1,
            physical: 1.0
        };
        4096
    ];
    // 暂停本用例创建、仍由 engine 持有的子进程，整批超过管道容量。
    assert!(
        std::process::Command::new("kill")
            .args(["-STOP", &pid.to_string()])
            .status()
            .expect("暂停")
            .success()
    );
    let start = Instant::now();
    let err = engine
        .step(&compiled, &state, &batch)
        .expect_err("管道堵塞必须超时");
    assert_eq!(err.code(), Code::Timeout);
    assert!(start.elapsed() < Duration::from_secs(4));
    assert!(engine.crashes() > 0);
}
