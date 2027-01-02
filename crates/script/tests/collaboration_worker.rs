//! 本机协作执行使用真实双角色 worker 的换版与回退回归。

#![allow(clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use openape_script::host::{HostConfig, IntentGate, StepOutcome, SwapOutcome, WarmupPlan};
use openape_script::supervisor::{WorkerConfig, WorkerEngine};
use openape_script::{BatchIn, LoadOptions, ScriptHost};

fn worker_program() -> PathBuf {
    std::env::var_os("OPENAPE_TEST_WORKER")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_openape-script-worker")))
}

const OLD: &str = r#"
state_version = 1
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "old", physical = state.n } },
         { { id = 1, address = 4096, data = "\x11" } }
end
"#;

const NEW: &str = r#"
state_version = 1
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "new", physical = state.n } }, {}
end
"#;

fn host() -> ScriptHost {
    let engine = WorkerEngine::new(
        WorkerConfig::new(worker_program()).with_watchdog(Duration::from_secs(2)),
    );
    ScriptHost::new(
        Box::new(engine),
        HostConfig {
            stateful: true,
            ..HostConfig::default()
        },
        IntentGate::new(vec![(0x1000, 1)]),
    )
}

#[test]
fn worker_warmup_does_not_enqueue_candidate_intents_and_explicit_swap_rolls_back() {
    let mut host = host();
    host.load(OLD, &LoadOptions::default()).expect("编译旧版");
    host.init("cfg", 0, 0).expect("初始化旧版");

    let sample = BatchIn::empty(999, 0, 1, 1_000);
    // 旧版作为候选会在样例中产生一条合法意图；预热只校验，不提交或执行它。
    let candidate = host
        .compile(OLD, &LoadOptions::default())
        .expect("编译候选");
    let outcome = host.swap_with_warmup(
        candidate,
        "cfg-next",
        0,
        true,
        &WarmupPlan {
            samples: vec![sample],
            max_step_us: None,
        },
    );
    assert!(matches!(
        &outcome,
        SwapOutcome::Switched { generation: 1, .. }
    ));
    assert_eq!(host.pending_intents(), 0, "候选预热意图不得入正式队列");

    // 正式批次明确提交后，脚本意图才进入宿主待复核队列。
    host.submit(BatchIn::empty(1, 1, 1, 2_000))
        .expect("显式提交正式批次");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));
    assert_eq!(host.pending_intents(), 1);
    let _ = host.take_intents(); // 模拟上层接走并交给现有授权/审计路径。

    let (previous, previous_config) = host.rollback_point().expect("回退点");
    let candidate = host
        .compile(NEW, &LoadOptions::default())
        .expect("编译新版");
    assert!(matches!(
        host.swap(candidate, "cfg-new", 1, true),
        SwapOutcome::Switched { generation: 2, .. }
    ));
    assert!(matches!(
        host.rollback(previous, previous_config),
        SwapOutcome::RolledBack { .. }
    ));
    assert_eq!(host.generation(), 3, "回退必须单调推进代次");
    assert_eq!(host.pending_intents(), 0);

    host.submit(BatchIn::empty(1, 3, 1, 3_000))
        .expect("回退后提交新代次批次");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => assert_eq!(out.outputs[0].key, "old"),
        other => panic!("回退后的脚本应继续工作：{other:?}"),
    }
}

#[test]
fn worker_candidate_compile_failure_keeps_active_script_and_generation() {
    let mut host = host();
    host.load(OLD, &LoadOptions::default()).expect("编译旧版");
    host.init("cfg", 7, 0).expect("初始化旧版");
    let error = host
        .compile("function step(", &LoadOptions::default())
        .expect_err("坏候选必须拒绝");
    assert_eq!(error.code(), openape_script::Code::SyntaxError);
    assert_eq!(host.generation(), 7);
    host.submit(BatchIn::empty(1, 7, 1, 1_000))
        .expect("旧版仍可接收批次");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => assert_eq!(out.outputs[0].key, "old"),
        other => panic!("编译失败后旧版必须继续服务：{other:?}"),
    }
}
