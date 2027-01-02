//! M9-03.18 热替换生命周期补充回归：迁移失败、并发换版与切换排空时的迟到输出。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::Duration;

use openape_script::engine::lua::LuaEngine;
use openape_script::host::{HostConfig, IntentGate, StepOutcome, SwapOutcome, WarmupPlan};
use openape_script::{
    BatchIn, BatchOut, Code, Compiled, Engine, InitConfig, LoadOptions, ScriptError, ScriptHost,
    StateSnapshot,
};

use super::{Counting, SCRIPT_A, SCRIPT_B, SCRIPT_B_V2_STATE, compiled, host_with, state_number};

const SCRIPT_C: &str = r#"
state_version = 1
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "c", physical = state.n } }, {}
end
"#;

/// 统计 step 次数，用来证明迁移失败发生在预热样例之前。
struct StepCountingEngine {
    inner: LuaEngine,
    steps: Arc<AtomicUsize>,
}

impl Engine for StepCountingEngine {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn version(&self) -> &'static str {
        self.inner.version()
    }

    fn target(&self) -> &'static str {
        self.inner.target()
    }

    fn load(&mut self, source: &str, options: &LoadOptions) -> Result<Compiled, ScriptError> {
        self.inner.load(source, options)
    }

    fn init(
        &mut self,
        artifact: &Compiled,
        config: &InitConfig,
    ) -> Result<StateSnapshot, ScriptError> {
        self.inner.init(artifact, config)
    }

    fn step(
        &mut self,
        artifact: &Compiled,
        state: &StateSnapshot,
        batch: &BatchIn,
    ) -> Result<BatchOut, ScriptError> {
        self.steps.fetch_add(1, Ordering::SeqCst);
        self.inner.step(artifact, state, batch)
    }
}

pub(super) fn migration_failure_keeps_old_generation_and_does_not_run_warmup() {
    let steps = Arc::new(AtomicUsize::new(0));
    let mut host = ScriptHost::new(
        Box::new(StepCountingEngine {
            inner: LuaEngine::new(),
            steps: steps.clone(),
        }),
        HostConfig {
            stateful: true,
            ..HostConfig::default()
        },
        IntentGate::default(),
    );
    host.load(SCRIPT_A, &LoadOptions::default())
        .expect("编译旧版");
    host.init("cfg-a", 0, 0).expect("初始化旧版");
    host.submit(BatchIn::empty(1, 0, 1, 1_000))
        .expect("旧版首批");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));
    assert_eq!(steps.load(Ordering::SeqCst), 1);
    let old_digest = host.artifact().expect("旧版制品").artifact_digest.clone();

    let plan = WarmupPlan {
        samples: vec![BatchIn::empty(77, 0, 1, 1_500)],
        max_step_us: None,
    };
    match host.swap_with_warmup(compiled(SCRIPT_B_V2_STATE), "cfg-b", 0, true, &plan) {
        SwapOutcome::Rejected { error } => {
            assert_eq!(error.code(), Code::StateTooLarge);
            assert!(error.message().contains("状态版本"), "{error}");
        }
        other => panic!("状态版本不兼容必须拒绝迁移：{other:?}"),
    }
    assert_eq!(
        steps.load(Ordering::SeqCst),
        1,
        "迁移失败不得继续执行预热样例"
    );
    assert_eq!(state_number(host.state()), 1.0, "旧状态必须保持");
    assert_eq!(
        host.artifact().expect("旧版仍生效").artifact_digest,
        old_digest
    );
    assert!(host.disabled().is_none(), "旧版恢复成功时不得停用");

    // 仍用基线代次 0 重试：若被拒的迁移错误推进了代次，这里会报
    // StaleGeneration，而不是成功切到新代次 1。
    match host.swap_with_warmup(compiled(SCRIPT_B), "cfg-b", 0, true, &WarmupPlan::default()) {
        SwapOutcome::Switched {
            generation,
            carried_state,
        } => {
            assert_eq!(generation, 1);
            assert!(carried_state);
        }
        other => panic!("迁移失败后应可用原基线代次重试：{other:?}"),
    }
    host.submit(BatchIn::empty(2, 1, 1, 2_000))
        .expect("新版批次");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => {
            assert_eq!(out.outputs[0].key, "b");
            assert_eq!(out.outputs[0].physical, 2.0, "旧状态应迁移到新版");
        }
        other => panic!("兼容迁移后新版必须接上：{other:?}"),
    }
    assert_eq!(steps.load(Ordering::SeqCst), 2);
    assert!(
        host.counters().balanced(),
        "计数未对平：{:?}",
        host.counters()
    );
}

pub(super) fn concurrent_swaps_from_the_same_generation_have_one_winner() {
    let mut host = host_with(HostConfig::default());
    host.load(SCRIPT_A, &LoadOptions::default())
        .expect("编译旧版");
    host.init("cfg-a", 0, 0).expect("初始化旧版");
    let host = Arc::new(Mutex::new(host));
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();

    for (source, config_digest, output_key) in [(SCRIPT_B, "cfg-b", "b"), (SCRIPT_C, "cfg-c", "c")]
    {
        let candidate = compiled(source);
        let candidate_digest = candidate.meta.artifact_digest.clone();
        let host = host.clone();
        let barrier = barrier.clone();
        handles.push(thread::spawn(move || {
            barrier.wait();
            let outcome = host
                .lock()
                .expect("宿主互斥")
                .swap(candidate, config_digest, 0, false);
            (output_key, candidate_digest, outcome)
        }));
    }

    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("换版线程"))
        .collect();
    let mut winner: Option<(&str, &str)> = None;
    let mut stale = 0;
    for (output_key, digest, outcome) in &results {
        match outcome {
            SwapOutcome::Switched {
                generation,
                carried_state,
            } => {
                assert_eq!(*generation, 1);
                assert!(!*carried_state);
                assert!(winner.replace((*output_key, digest.as_str())).is_none());
            }
            SwapOutcome::Rejected { error } => {
                assert_eq!(error.code(), Code::StaleGeneration);
                stale += 1;
            }
            other => panic!("同一基线的并发换版只能成功或过期：{other:?}"),
        }
    }
    assert_eq!(stale, 1, "必须恰有一个调用因基线过期被拒");
    let (winner_key, winner_digest) = winner.expect("应有一个成功换版");

    let mut host = host.lock().expect("宿主互斥");
    assert_eq!(
        host.artifact().expect("当前制品").artifact_digest,
        winner_digest
    );
    host.submit(BatchIn::empty(1, 1, 1, 2_000))
        .expect("赢家新代次批次");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => {
            assert_eq!(out.outputs[0].key, winner_key, "必须运行赢家脚本");
        }
        other => panic!("并发换版后赢家必须继续服务：{other:?}"),
    }
}

pub(super) fn swap_drains_pending_batch_and_discards_its_late_output() {
    let mut host = ScriptHost::new(
        Box::new(Counting {
            inner: LuaEngine::new(),
            loads: Arc::new(AtomicUsize::new(0)),
            init_budget: None,
            delay_step_generation: Some((0, Duration::from_millis(200))),
        }),
        HostConfig {
            stateful: true,
            deadline_us: Some(100_000),
            ..HostConfig::default()
        },
        IntentGate::default(),
    );
    host.load(SCRIPT_A, &LoadOptions::default())
        .expect("编译旧版");
    host.init("cfg-a", 0, 0).expect("初始化旧版");
    let candidate = compiled(SCRIPT_B);
    host.submit(BatchIn::empty(1, 0, 1, 1_000))
        .expect("待排空旧批");

    match host.swap(candidate, "cfg-b", 0, true) {
        SwapOutcome::Switched {
            generation,
            carried_state,
        } => {
            assert_eq!(generation, 1);
            assert!(carried_state);
        }
        other => panic!("排空迟到旧批后仍应切换：{other:?}"),
    }
    assert_eq!(host.counters().entered, 1);
    assert_eq!(host.counters().completed, 0, "迟到结果不得提交");
    assert_eq!(host.counters().late, 1);
    assert_eq!(host.counters().dropped, 0);
    assert_eq!(
        state_number(host.state()),
        0.0,
        "旧版迟到输出不得污染新代次状态"
    );

    host.submit(BatchIn::empty(1, 1, 1, 2_000))
        .expect("新版首批");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => {
            assert_eq!(out.outputs[0].key, "b");
            assert_eq!(out.outputs[0].physical, 1.0, "应从旧版已提交状态继续");
        }
        other => panic!("新版必须从未被迟到输出污染的状态继续：{other:?}"),
    }
    assert!(
        host.counters().balanced(),
        "计数未对平：{:?}",
        host.counters()
    );
}
