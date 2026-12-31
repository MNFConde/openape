//! 制品缓存（M9-03.17）与批间策略、原子热替换（M9-03.13/14/18）。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

#[path = "lifecycle/m9_03_18.rs"]
mod m9_03_18;

use std::sync::Arc;
use std::sync::Barrier;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use openape_script::cache::{ArtifactCache, CacheKey, scratch_dir, sha256_hex};
use openape_script::engine::lua::LuaEngine;
use openape_script::host::{HostConfig, IntentGate, StepOutcome, SwapOutcome, WarmupPlan};
use openape_script::{
    BatchIn, Code, Compiled, Engine, InitConfig, LoadOptions, ScriptHost, StateSnapshot,
    StateValue, vectors, wire,
};

/// 记账引擎：统计真正编译了几次。
struct Counting {
    inner: LuaEngine,
    loads: Arc<AtomicUsize>,
    init_budget: Option<usize>,
    delay_step_generation: Option<(u64, Duration)>,
}

impl Engine for Counting {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn version(&self) -> &'static str {
        self.inner.version()
    }
    fn target(&self) -> &'static str {
        self.inner.target()
    }
    fn load(
        &mut self,
        source: &str,
        options: &LoadOptions,
    ) -> Result<Compiled, openape_script::ScriptError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        self.inner.load(source, options)
    }
    fn init(
        &mut self,
        artifact: &Compiled,
        config: &InitConfig,
    ) -> Result<StateSnapshot, openape_script::ScriptError> {
        if let Some(left) = &mut self.init_budget {
            if *left == 0 {
                return Err(openape_script::ScriptError::new(
                    openape_script::Phase::Init,
                    Code::RuntimeError,
                    "模拟工作进程初始化失败",
                ));
            }
            *left -= 1;
        }
        self.inner.init(artifact, config)
    }
    fn step(
        &mut self,
        artifact: &Compiled,
        state: &StateSnapshot,
        batch: &BatchIn,
    ) -> Result<openape_script::BatchOut, openape_script::ScriptError> {
        if let Some((generation, delay)) = self.delay_step_generation
            && batch.generation == generation
        {
            thread::sleep(delay);
        }
        self.inner.step(artifact, state, batch)
    }
}

const SCRIPT_A: &str = r#"
state_version = 1
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "a", physical = state.n } }, {}
end
"#;

const SCRIPT_B: &str = r#"
state_version = 1
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "b", physical = state.n } }, {}
end
"#;

const SCRIPT_B_V2_STATE: &str = r#"
state_version = 2
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "b", physical = state.n } }, {}
end
"#;

const SCRIPT_BAD_INIT: &str = r#"
state_version = 1
function init(config)
  error("候选 init 失败")
end
function step(state, batch)
  return {}, {}
end
"#;

const SCRIPT_WARM_FAIL: &str = r#"
state_version = 1
function init(config) return { n = 0 } end
function step(state, batch)
  error("候选样例失败")
end
"#;

const SCRIPT_WARM_PROBE: &str = r#"
local runs = 0
state_version = 1
function init(config) return { n = 10 } end
function step(state, batch)
  if batch.time_us == 1500 then
    if batch.generation ~= 1 then error("预热配置代次错误") end
    if batch.epoch ~= 42 then error("预热建链代次被改写") end
  end
  if state.n == 10 then error("预热未使用迁移后的状态") end
  runs = runs + 1
  state.n = state.n + 1
  return { { key = "runs", physical = runs }, { key = "n", physical = state.n } },
         { { id = batch.batch_no, address = 0x2000, data = "\xAA\xBB" } }
end
"#;

const SCRIPT_WARM_ESCALATE: &str = r#"
state_version = 1
function init(config) return {} end
function step(state, batch)
  return {}, { { id = 1, address = 0x9999, data = "\x01\x02" } }
end
"#;

const SLOW_SCRIPT: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
  local i = 0
  while i < 400000 do i = i + 1 end
  state.n = state.n + 1
  return { { key = "slow", physical = state.n } }, {}
end
"#;

fn key_of(source: &str, mapping: &str) -> CacheKey {
    CacheKey {
        source_digest: sha256_hex(source.as_bytes()),
        options_digest: sha256_hex(&wire::encode_options(&LoadOptions::default()).expect("选项")),
        engine_version: openape_script::engine::lua::VERSION.to_owned(),
        abi: openape_script::ABI_VERSION,
        target: openape_script::engine::target_tag().to_owned(),
        mapping_digest: mapping.to_owned(),
    }
}

fn engine(loads: Arc<AtomicUsize>) -> Counting {
    Counting {
        inner: LuaEngine::new(),
        loads,
        init_budget: None,
        delay_step_generation: None,
    }
}

#[test]
fn cache_hits_after_first_compile() {
    let dir = scratch_dir("cache-hit");
    let cache = ArtifactCache::open(&dir).expect("打开缓存");
    let loads = Arc::new(AtomicUsize::new(0));
    let key = key_of(SCRIPT_A, "map-1");
    let first = cache
        .compile(
            &key,
            SCRIPT_A,
            &LoadOptions::default(),
            &mut engine(loads.clone()),
        )
        .expect("首次编译");
    assert_eq!(loads.load(Ordering::SeqCst), 1);
    let second = cache
        .compile(
            &key,
            SCRIPT_A,
            &LoadOptions::default(),
            &mut engine(loads.clone()),
        )
        .expect("命中缓存");
    assert_eq!(loads.load(Ordering::SeqCst), 1, "命中不得重编");
    assert_eq!(first.meta, second.meta);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_cache_load_reuses_validated_artifact_and_recompiles_on_key_changes() {
    let dir = scratch_dir("host-cache-load");
    let cache = ArtifactCache::open(&dir).expect("打开缓存");
    let loads = Arc::new(AtomicUsize::new(0));

    let mut first = ScriptHost::new(
        Box::new(engine(loads.clone())),
        HostConfig::default(),
        IntentGate::default(),
    );
    let first_meta = first
        .load_cached(SCRIPT_A, &LoadOptions::default(), &cache, "map-1")
        .expect("首次缓存装载");
    assert_eq!(loads.load(Ordering::SeqCst), 1);

    let mut second = ScriptHost::new(
        Box::new(engine(loads.clone())),
        HostConfig::default(),
        IntentGate::default(),
    );
    let second_meta = second
        .load_cached(SCRIPT_A, &LoadOptions::default(), &cache, "map-1")
        .expect("命中缓存");
    assert_eq!(loads.load(Ordering::SeqCst), 1, "同键命中不得重编");
    assert_eq!(first_meta, second_meta);

    let entry = dir.join(key_of(SCRIPT_A, "map-1").digest());
    std::fs::write(entry.join("artifact.bin"), b"corrupted").expect("写坏制品");
    let mut repaired = ScriptHost::new(
        Box::new(engine(loads.clone())),
        HostConfig::default(),
        IntentGate::default(),
    );
    let repaired_meta = repaired
        .load_cached(SCRIPT_A, &LoadOptions::default(), &cache, "map-1")
        .expect("损坏后重编");
    assert_eq!(loads.load(Ordering::SeqCst), 2, "损坏制品不得交给宿主");
    assert_eq!(repaired_meta.artifact_digest, first_meta.artifact_digest);

    let mut changed_mapping = ScriptHost::new(
        Box::new(engine(loads.clone())),
        HostConfig::default(),
        IntentGate::default(),
    );
    changed_mapping
        .load_cached(SCRIPT_A, &LoadOptions::default(), &cache, "map-2")
        .expect("映射变化重编");
    assert_eq!(loads.load(Ordering::SeqCst), 3, "映射摘要变化必须重编");

    let mut changed_limits = ScriptHost::new(
        Box::new(engine(loads.clone())),
        HostConfig {
            limits: openape_script::Limits {
                memory_bytes: 16 * 1024 * 1024,
                ..openape_script::Limits::default()
            },
            ..HostConfig::default()
        },
        IntentGate::default(),
    );
    changed_limits
        .load_cached(SCRIPT_A, &LoadOptions::default(), &cache, "map-1")
        .expect("限额变化重编");
    assert_eq!(loads.load(Ordering::SeqCst), 4, "有效编译选项变化必须重编");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupted_artifact_is_recompiled_and_never_executed() {
    let dir = scratch_dir("cache-corrupt");
    let cache = ArtifactCache::open(&dir).expect("打开缓存");
    let loads = Arc::new(AtomicUsize::new(0));
    let key = key_of(SCRIPT_A, "map-1");
    let compiled = cache
        .compile(
            &key,
            SCRIPT_A,
            &LoadOptions::default(),
            &mut engine(loads.clone()),
        )
        .expect("编译");
    let entry = dir.join(key.digest());
    std::fs::write(entry.join("artifact.bin"), b"not a valid bytecode").expect("写坏制品");
    assert!(cache.lookup(&key).is_none(), "损坏制品不得命中");
    let recompiled = cache
        .compile(
            &key,
            SCRIPT_A,
            &LoadOptions::default(),
            &mut engine(loads.clone()),
        )
        .expect("重编");
    assert_eq!(loads.load(Ordering::SeqCst), 2, "损坏必须重编");
    assert_eq!(
        recompiled.meta.artifact_digest,
        compiled.meta.artifact_digest
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn version_platform_and_mapping_changes_recompile() {
    let dir = scratch_dir("cache-key");
    let cache = ArtifactCache::open(&dir).expect("打开缓存");
    let loads = Arc::new(AtomicUsize::new(0));
    let base = key_of(SCRIPT_A, "map-1");
    cache
        .compile(
            &base,
            SCRIPT_A,
            &LoadOptions::default(),
            &mut engine(loads.clone()),
        )
        .expect("编译");
    assert_eq!(loads.load(Ordering::SeqCst), 1);

    let mut new_version = base.clone();
    new_version.engine_version = "lua 5.5.0 假想版本".to_owned();
    cache
        .compile(
            &new_version,
            SCRIPT_A,
            &LoadOptions::default(),
            &mut engine(loads.clone()),
        )
        .expect("版本变化重编");
    assert_eq!(loads.load(Ordering::SeqCst), 2, "引擎版本变化必须重编");

    let mut other_target = base.clone();
    other_target.target = "aarch64-windows".to_owned();
    cache
        .compile(
            &other_target,
            SCRIPT_A,
            &LoadOptions::default(),
            &mut engine(loads.clone()),
        )
        .expect("错平台重编");
    assert_eq!(loads.load(Ordering::SeqCst), 3, "错平台必须重编");

    let mut other_mapping = base.clone();
    other_mapping.mapping_digest = "map-2".to_owned();
    cache
        .compile(
            &other_mapping,
            SCRIPT_A,
            &LoadOptions::default(),
            &mut engine(loads.clone()),
        )
        .expect("映射变化重编");
    assert_eq!(loads.load(Ordering::SeqCst), 4, "映射变化必须重编");

    // 源码变化同样重编（键里有源码摘要）。
    let other_source = key_of(SCRIPT_B, "map-1");
    cache
        .compile(
            &other_source,
            SCRIPT_B,
            &LoadOptions::default(),
            &mut engine(loads.clone()),
        )
        .expect("源码变化重编");
    assert_eq!(loads.load(Ordering::SeqCst), 5, "源码变化必须重编");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_same_key_compiles_once() {
    let dir = scratch_dir("cache-race");
    let cache = ArtifactCache::open(&dir).expect("打开缓存");
    let key = key_of(SCRIPT_A, "map-1");
    let loads = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let cache = cache.clone();
        let key = key.clone();
        let loads = loads.clone();
        let barrier = barrier.clone();
        handles.push(thread::spawn(move || {
            barrier.wait();
            cache
                .compile(&key, SCRIPT_A, &LoadOptions::default(), &mut engine(loads))
                .expect("并发编译")
        }));
    }
    let first = handles.remove(0).join().expect("线程一");
    let second = handles.remove(0).join().expect("线程二");
    assert_eq!(first.meta.artifact_digest, second.meta.artifact_digest);
    assert_eq!(loads.load(Ordering::SeqCst), 1, "同键并发只准编译一次");
    let _ = std::fs::remove_dir_all(&dir);
}

fn host_with(config: HostConfig) -> ScriptHost {
    ScriptHost::new(Box::new(LuaEngine::new()), config, IntentGate::default())
}

fn state_number(state: &StateSnapshot) -> f64 {
    state
        .entries
        .iter()
        .find(|entry| entry.key == "n")
        .map(|entry| match &entry.value {
            StateValue::Int(value) => *value as f64,
            _ => f64::NAN,
        })
        .unwrap_or(f64::NAN)
}

#[test]
fn deadline_drops_late_results_without_committing() {
    let mut host = host_with(HostConfig {
        deadline_us: Some(50),
        ..HostConfig::default()
    });
    host.load(SLOW_SCRIPT, &LoadOptions::default())
        .expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("入队");
    let outcomes = host.service();
    match &outcomes[0] {
        StepOutcome::Dropped { code, .. } => assert_eq!(*code, Code::DeadlineMissed),
        other => panic!("迟到结果必须丢弃：{other:?}"),
    }
    assert_eq!(state_number(host.state()), 0.0, "迟到结果不得提交状态");
    assert_eq!(host.counters().late, 1);
    assert!(host.counters().balanced());
}

#[test]
fn cross_tick_ratio_is_counted_without_a_deadline() {
    let mut host = host_with(HostConfig {
        period_us: 1,
        deadline_us: None,
        ..HostConfig::default()
    });
    host.load(SLOW_SCRIPT, &LoadOptions::default())
        .expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("入队");
    let outcomes = host.service();
    assert!(matches!(outcomes[0], StepOutcome::Committed { .. }));
    assert_eq!(host.counters().completed, 1, "没有正式 D 时不做硬超时");
    assert!(host.cross_tick_ratio() > 0.0, "跨拍必须被统计");
}

#[test]
fn stateless_keeps_only_the_latest_pending_batch() {
    let mut host = host_with(HostConfig::default());
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("入队一");
    host.submit(BatchIn::empty(2, 0, 1, 2_000)).expect("入队二");
    assert_eq!(host.counters().dropped, 1, "前一批应被替换");
    assert_eq!(host.replaced_from(), Some(1), "要记下被替换区间");
    let outcomes = host.service();
    match &outcomes[0] {
        StepOutcome::Committed { batch_no, .. } => assert_eq!(*batch_no, 2),
        other => panic!("只应跑最新批：{other:?}"),
    }
    assert_eq!(state_number(host.state()), 1.0);
    assert!(host.counters().balanced());
}

#[test]
fn stateful_pauses_on_gap_and_resumes_only_at_safe_point() {
    let mut host = host_with(HostConfig {
        stateful: true,
        ..HostConfig::default()
    });
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("入队");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));
    // 缺批：批 3 直接到来。
    host.submit(BatchIn::empty(3, 0, 1, 3_000)).expect("入队");
    let outcomes = host.service();
    match &outcomes[0] {
        StepOutcome::Paused { gap, .. } => assert_eq!(*gap, 1),
        other => panic!("缺批必须暂停：{other:?}"),
    }
    assert!(host.paused());
    assert_eq!(state_number(host.state()), 1.0, "暂停不得沿用旧状态跳批");
    // 显式安全重连点重建。
    host.resume_at_safe_point(0, 4).expect("安全重连点重建");
    assert!(!host.paused());
    host.submit(BatchIn::empty(4, 0, 1, 4_000)).expect("入队");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));
    assert!(
        host.counters().balanced(),
        "计数未对平：{:?}",
        host.counters()
    );
}

#[test]
fn intent_queue_never_replaces_older_intents() {
    let mut host = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig {
            max_intents: 1,
            ..HostConfig::default()
        },
        openape_script::host::vector_gate(),
    );
    host.load(vectors::VECTOR_SCRIPT, &LoadOptions::default())
        .expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    let case = vectors::cases()[0].clone();
    host.submit(vectors::batch_of(&case, 1, 0, 1))
        .expect("入队");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));
    assert_eq!(host.pending_intents(), 1);
    host.submit(vectors::batch_of(&case, 2, 0, 1))
        .expect("入队");
    let outcomes = host.service();
    match &outcomes[0] {
        StepOutcome::Busy { error, .. } => assert_eq!(error.code(), Code::Busy),
        other => panic!("意图队列满必须返回忙：{other:?}"),
    }
    let intents = host.take_intents();
    assert_eq!(intents.len(), 1, "旧意图不得被新意图换掉");
    assert_eq!(intents[0].0, 1, "留下的是旧意图");
}

fn compiled(script: &str) -> Compiled {
    LuaEngine::new()
        .load(script, &LoadOptions::default())
        .expect("编译")
}

#[test]
fn failed_vm_restore_disables_after_init_or_migration_failure() {
    for budget in [1, 2] {
        let mut worker = engine(Arc::new(AtomicUsize::new(0)));
        worker.init_budget = Some(budget);
        let mut host = ScriptHost::new(
            Box::new(worker),
            HostConfig {
                stateful: true,
                ..HostConfig::default()
            },
            IntentGate::default(),
        );
        host.install(compiled(SCRIPT_A));
        host.init("a", 0, 0).expect("启动");
        let outcome = host.swap(compiled(SCRIPT_B_V2_STATE), "b", 0, false);
        assert!(matches!(outcome, SwapOutcome::Disabled { .. }));
        assert!(
            host.disabled()
                .expect("停用")
                .message()
                .contains("旧版本恢复失败")
        );
        assert!(host.submit(BatchIn::empty(1, 0, 1, 1000)).is_err());
        assert!(matches!(
            host.swap(compiled(SCRIPT_B), "b", 0, true),
            SwapOutcome::Disabled { .. }
        ));
    }
}

#[test]
fn failed_candidate_init_restores_old_vm_and_current_state() {
    let mut host = host_with(HostConfig {
        stateful: true,
        ..HostConfig::default()
    });
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("a", 0, 0).expect("启动");
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("入队");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));
    let old_digest = host.artifact().expect("当前制品").artifact_digest.clone();

    let outcome = host.swap(compiled(SCRIPT_BAD_INIT), "b", 0, false);
    match outcome {
        SwapOutcome::Rejected { error } => {
            assert!(error.message().contains("候选 init 失败"), "{error}");
        }
        other => panic!("候选初始化失败必须拒绝并继续旧版：{other:?}"),
    }
    assert!(host.disabled().is_none(), "旧 VM 已恢复时不得停用");
    assert_eq!(host.artifact().expect("旧制品").artifact_digest, old_digest);
    assert_eq!(state_number(host.state()), 1.0, "当前已提交状态不得丢失");

    host.submit(BatchIn::empty(2, 0, 1, 2_000))
        .expect("旧版入队");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => {
            assert_eq!(out.outputs[0].key, "a");
            assert_eq!(out.outputs[0].physical, 2.0);
        }
        other => panic!("恢复后的旧版本必须继续服务：{other:?}"),
    }
}

#[test]
fn swap_warmup_failure_keeps_old_version_and_state() {
    let mut host = host_with(HostConfig {
        stateful: true,
        ..HostConfig::default()
    });
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("a", 0, 0).expect("启动");
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("入队");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));

    let plan = WarmupPlan {
        samples: vec![BatchIn::empty(77, 99, 42, 1_500)],
        max_step_us: None,
    };
    let outcome = host.swap_with_warmup(compiled(SCRIPT_WARM_FAIL), "b", 0, false, &plan);
    match outcome {
        SwapOutcome::Rejected { error } => {
            assert!(error.message().contains("候选样例失败"), "{error}");
        }
        other => panic!("候选样例失败必须保留旧版：{other:?}"),
    }
    assert!(host.disabled().is_none());
    assert_eq!(state_number(host.state()), 1.0);

    host.submit(BatchIn::empty(2, 0, 1, 2_000))
        .expect("旧版入队");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => {
            assert_eq!(out.outputs[0].key, "a");
            assert_eq!(out.outputs[0].physical, 2.0);
        }
        other => panic!("预热失败后旧版本必须继续服务：{other:?}"),
    }
}

#[test]
fn swap_warmup_discards_sample_outputs_state_intents_and_vm_globals() {
    let mut host = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig {
            stateful: true,
            ..HostConfig::default()
        },
        IntentGate::new(vec![(0x2000, 2)]),
    );
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("a", 0, 0).expect("启动");
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("入队");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));

    let plan = WarmupPlan {
        samples: vec![BatchIn::empty(77, 99, 42, 1_500)],
        max_step_us: None,
    };
    let outcome = host.swap_with_warmup(compiled(SCRIPT_WARM_PROBE), "cfg-b", 0, true, &plan);
    match outcome {
        SwapOutcome::Switched {
            generation,
            carried_state,
        } => {
            assert_eq!(generation, 1);
            assert!(carried_state);
        }
        other => panic!("候选预热通过后应切换：{other:?}"),
    }
    assert_eq!(host.pending_intents(), 0, "样例意图不得入队");
    assert_eq!(state_number(host.state()), 1.0, "样例推进的状态不得提交");

    host.submit(BatchIn::empty(1, 1, 1, 2_000))
        .expect("新代次入队");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => {
            let runs = out
                .outputs
                .iter()
                .find(|signal| signal.key == "runs")
                .map(|signal| signal.physical)
                .expect("runs 输出");
            let n = out
                .outputs
                .iter()
                .find(|signal| signal.key == "n")
                .map(|signal| signal.physical)
                .expect("n 输出");
            assert_eq!(runs, 1.0, "样例不能污染候选 VM 的全局量");
            assert_eq!(n, 2.0, "真实批次应从迁移后的状态继续");
        }
        other => panic!("新版本必须接上：{other:?}"),
    }
    assert_eq!(host.pending_intents(), 1, "只有真实批次可以留下意图");
}

#[test]
fn swap_warmup_rejects_sample_over_performance_gate() {
    let worker = Counting {
        inner: LuaEngine::new(),
        loads: Arc::new(AtomicUsize::new(0)),
        init_budget: None,
        delay_step_generation: Some((1, Duration::from_millis(10))),
    };
    let mut host = ScriptHost::new(
        Box::new(worker),
        HostConfig::default(),
        IntentGate::default(),
    );
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("a", 0, 0).expect("启动");

    let plan = WarmupPlan {
        samples: vec![BatchIn::empty(1, 0, 1, 1_000)],
        max_step_us: Some(500),
    };
    let outcome = host.swap_with_warmup(compiled(SCRIPT_B), "cfg-b", 0, false, &plan);
    match outcome {
        SwapOutcome::Rejected { error } => {
            assert_eq!(error.code(), Code::DeadlineMissed);
            assert!(error.message().contains("性能门"), "{error}");
        }
        other => panic!("超预算样例必须拒绝：{other:?}"),
    }
    assert!(host.disabled().is_none());
    host.submit(BatchIn::empty(1, 0, 1, 2_000))
        .expect("旧版入队");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => assert_eq!(out.outputs[0].key, "a"),
        other => panic!("性能门拒绝后旧版本必须继续服务：{other:?}"),
    }
}

#[test]
fn swap_warmup_rejects_unauthorized_sample_intent_without_queueing() {
    let mut host = host_with(HostConfig::default());
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("a", 0, 0).expect("启动");

    let plan = WarmupPlan {
        samples: vec![BatchIn::empty(1, 0, 1, 1_000)],
        max_step_us: None,
    };
    let outcome = host.swap_with_warmup(compiled(SCRIPT_WARM_ESCALATE), "cfg-b", 0, false, &plan);
    match outcome {
        SwapOutcome::Rejected { error } => {
            assert_eq!(error.code(), Code::UnauthorizedIntent);
        }
        other => panic!("越权样例意图必须拒绝：{other:?}"),
    }
    assert_eq!(host.pending_intents(), 0);
    assert!(host.disabled().is_none());
    host.submit(BatchIn::empty(1, 0, 1, 2_000))
        .expect("旧版入队");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));
}

#[test]
fn swap_warmup_rejects_empty_performance_gate_and_oversized_plans() {
    let mut host = host_with(HostConfig::default());
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("a", 0, 0).expect("启动");
    let old_digest = host.artifact().expect("当前制品").artifact_digest.clone();

    let empty_gate = WarmupPlan {
        samples: Vec::new(),
        max_step_us: Some(500),
    };
    match host.swap_with_warmup(compiled(SCRIPT_B), "cfg-b", 0, false, &empty_gate) {
        SwapOutcome::Rejected { error } => {
            assert_eq!(error.code(), Code::LimitsExceeded);
            assert!(error.message().contains("预热样例为空"), "{error}");
        }
        other => panic!("空样例不能冒充性能门通过：{other:?}"),
    }

    let zero_gate = WarmupPlan {
        samples: vec![BatchIn::empty(1, 0, 1, 1_000)],
        max_step_us: Some(0),
    };
    match host.swap_with_warmup(compiled(SCRIPT_B), "cfg-b", 0, false, &zero_gate) {
        SwapOutcome::Rejected { error } => assert_eq!(error.code(), Code::LimitsExceeded),
        other => panic!("零预算必须在候选执行前拒绝：{other:?}"),
    }

    let oversized = WarmupPlan {
        samples: (1..=17)
            .map(|batch_no| BatchIn::empty(batch_no, 0, 1, batch_no * 1_000))
            .collect(),
        max_step_us: None,
    };
    match host.swap_with_warmup(compiled(SCRIPT_B), "cfg-b", 0, false, &oversized) {
        SwapOutcome::Rejected { error } => {
            assert_eq!(error.code(), Code::LimitsExceeded);
            assert!(error.message().contains("超过上限"), "{error}");
        }
        other => panic!("超量样例必须拒绝：{other:?}"),
    }
    assert!(host.disabled().is_none());
    assert_eq!(
        host.artifact().expect("当前制品").artifact_digest,
        old_digest
    );
    host.submit(BatchIn::empty(1, 0, 1, 2_000))
        .expect("旧版入队");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => assert_eq!(out.outputs[0].key, "a"),
        other => panic!("无效预热计划不得影响旧版：{other:?}"),
    }
}

#[test]
fn stateless_swap_does_not_clear_pending_intents() {
    let mut host = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig::default(),
        openape_script::host::vector_gate(),
    );
    host.install(compiled(vectors::VECTOR_SCRIPT));
    host.init("a", 0, 0).expect("启动");
    host.submit(vectors::batch_of(&vectors::cases()[0], 1, 0, 1))
        .expect("提交");
    assert!(matches!(
        host.swap(compiled(SCRIPT_B), "b", 0, false),
        SwapOutcome::Rejected { .. }
    ));
    assert_eq!(host.pending_intents(), 1);
}

#[test]
fn hot_swap_switches_stateless_between_batches() {
    let mut host = host_with(HostConfig::default());
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("入队");
    let _ = host.service();
    let outcome = host.swap(compiled(SCRIPT_B), "cfg-b", 0, false);
    match outcome {
        SwapOutcome::Switched {
            generation,
            carried_state,
        } => {
            assert_eq!(generation, 1);
            assert!(!carried_state, "无状态路径不带状态");
        }
        other => panic!("应切换成功：{other:?}"),
    }
    host.submit(BatchIn::empty(1, 1, 1, 2_000))
        .expect("新代次入队");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => {
            assert_eq!(out.outputs[0].key, "b", "应跑新版本");
        }
        other => panic!("新版本必须接上：{other:?}"),
    }
}

#[test]
fn hot_swap_stateful_rejects_incompatible_state_and_keeps_old() {
    let mut host = host_with(HostConfig {
        stateful: true,
        ..HostConfig::default()
    });
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("入队");
    let _ = host.service();
    let outcome = host.swap(compiled(SCRIPT_B_V2_STATE), "cfg-b", 0, true);
    match outcome {
        SwapOutcome::Rejected { error } => {
            assert_eq!(error.code(), Code::StateTooLarge);
            assert!(error.message().contains("状态版本"));
        }
        other => panic!("状态版本不兼容必须拒绝：{other:?}"),
    }
    // 旧版本继续服务，代次不变。
    host.submit(BatchIn::empty(2, 0, 1, 2_000)).expect("入队");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => assert_eq!(out.outputs[0].key, "a"),
        other => panic!("旧版本必须继续服务：{other:?}"),
    }
}

#[test]
fn concurrent_swaps_only_one_wins() {
    let mut host = host_with(HostConfig::default());
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    let first = host.swap(compiled(SCRIPT_B), "cfg-b", 0, false);
    assert!(matches!(first, SwapOutcome::Switched { .. }));
    // 第二个请求仍以旧代次为基线：必须被拒，不覆盖别人的切换。
    let second = host.swap(compiled(SCRIPT_A), "cfg-c", 0, false);
    match second {
        SwapOutcome::Rejected { error } => assert_eq!(error.code(), Code::StaleGeneration),
        other => panic!("并发换版只准成一个：{other:?}"),
    }
    host.submit(BatchIn::empty(1, 1, 1, 2_000)).expect("入队");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => assert_eq!(out.outputs[0].key, "b"),
        other => panic!("应仍是第一次切换后的版本：{other:?}"),
    }
}

#[test]
fn rollback_with_open_intents_disables_pending_review() {
    let mut host = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig::default(),
        openape_script::host::vector_gate(),
    );
    let previous_artifact = compiled(vectors::VECTOR_SCRIPT);
    host.install(previous_artifact.clone());
    host.init("cfg", 0, 0).expect("初始化");
    host.submit(vectors::batch_of(&vectors::cases()[0], 1, 0, 1))
        .expect("入队");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));
    assert_eq!(host.pending_intents(), 1);
    let previous_config = InitConfig {
        config_digest: "cfg".to_owned(),
        generation: 0,
        fields: 0,
        limits: openape_script::Limits::default(),
    };
    let outcome = host.rollback(previous_artifact, previous_config);
    match outcome {
        SwapOutcome::Disabled { error } => {
            assert!(error.message().contains("未知副作用"), "{error}");
        }
        other => panic!("有未确认意图时回退必须停用待核查：{other:?}"),
    }
    assert!(host.disabled().is_some());
    let error = host
        .submit(BatchIn::empty(2, 0, 1, 2_000))
        .expect_err("停用后必须拒收");
    assert_eq!(error.code(), Code::Busy);
}

#[test]
fn upstream_loss_pauses_stateful_scripts_even_when_local_batch_ids_are_contiguous() {
    for stateful in [true, false] {
        let mut host = host_with(HostConfig {
            stateful,
            ..HostConfig::default()
        });
        host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
        host.init("cfg", 0, 0).expect("初始化");
        host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("首批");
        assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));
        host.input_gap();
        host.submit(BatchIn::empty(2, 0, 1, 2_000)).expect("第二批");
        let outcome = host.service();
        assert_eq!(matches!(outcome[0], StepOutcome::Paused { .. }), stateful);
        assert_eq!(host.paused(), stateful);
        assert!(host.counters().balanced());
    }
}

#[test]
fn rollback_preserves_compatible_state_and_rejects_pending_or_disabled() {
    let mut host = host_with(HostConfig {
        stateful: true,
        ..HostConfig::default()
    });
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    let config = InitConfig {
        config_digest: "cfg".into(),
        generation: 0,
        fields: 0,
        limits: openape_script::Limits::default(),
    };
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("入队");
    assert!(matches!(
        host.rollback(compiled(SCRIPT_B), config.clone()),
        SwapOutcome::Rejected { .. }
    ));
    let _ = host.service();
    assert!(matches!(
        host.rollback(compiled(SCRIPT_B), config.clone()),
        SwapOutcome::RolledBack { .. }
    ));
    assert_eq!(state_number(host.state()), 1.0);
    assert!(matches!(
        host.rollback(compiled(SCRIPT_B_V2_STATE), config.clone()),
        SwapOutcome::Disabled { .. }
    ));
    assert!(matches!(
        host.rollback(compiled(SCRIPT_A), config),
        SwapOutcome::Disabled { .. }
    ));
}

#[test]
fn swap_then_rollback_preserves_compatible_state_and_advances_generation() {
    let mut host = host_with(HostConfig {
        stateful: true,
        ..HostConfig::default()
    });
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    host.submit(BatchIn::empty(1, 0, 1, 1_000)).expect("首批");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));
    let (previous, previous_config) = host.rollback_point().expect("回退点");
    let previous_digest = previous.meta.artifact_digest.clone();

    assert!(matches!(
        host.swap(compiled(SCRIPT_B), "cfg-b", 0, true),
        SwapOutcome::Switched { generation: 1, .. }
    ));
    host.submit(BatchIn::empty(1, 1, 1, 2_000))
        .expect("新版本首批");
    assert!(matches!(host.service()[0], StepOutcome::Committed { .. }));
    assert_eq!(state_number(host.state()), 2.0);

    assert!(matches!(
        host.rollback(previous, previous_config),
        SwapOutcome::RolledBack { .. }
    ));
    assert_eq!(
        host.artifact().expect("回退制品").artifact_digest,
        previous_digest
    );
    assert_eq!(state_number(host.state()), 2.0, "兼容状态应保留");
    host.submit(BatchIn::empty(1, 2, 1, 3_000))
        .expect("回退后新代次");
    match &host.service()[0] {
        StepOutcome::Committed { out, .. } => {
            assert_eq!(out.outputs[0].key, "a");
            assert_eq!(out.outputs[0].physical, 3.0);
        }
        other => panic!("回退后的旧版本必须继续服务：{other:?}"),
    }
}

#[test]
fn rollback_initialization_failure_disables_for_review() {
    let mut host = host_with(HostConfig::default());
    host.load(SCRIPT_A, &LoadOptions::default()).expect("编译");
    host.init("cfg", 0, 0).expect("初始化");
    let (_, previous_config) = host.rollback_point().expect("回退点");

    match host.rollback(compiled(SCRIPT_BAD_INIT), previous_config) {
        SwapOutcome::Disabled { error } => {
            assert!(error.message().contains("候选 init 失败"), "{error}");
        }
        other => panic!("回退初始化失败必须停用：{other:?}"),
    }
    assert!(host.disabled().is_some());
    assert!(host.submit(BatchIn::empty(1, 0, 1, 1_000)).is_err());
    assert_eq!(host.pending_intents(), 0);
}

#[test]
fn migration_failure_keeps_old_generation_and_does_not_run_warmup() {
    m9_03_18::migration_failure_keeps_old_generation_and_does_not_run_warmup()
}

#[test]
fn concurrent_swaps_from_the_same_generation_have_one_winner() {
    m9_03_18::concurrent_swaps_from_the_same_generation_have_one_winner()
}

#[test]
fn swap_drains_pending_batch_and_discards_its_late_output() {
    m9_03_18::swap_drains_pending_batch_and_discards_its_late_output()
}
