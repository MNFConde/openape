//! 宿主批次身份与可配置状态预算回归。
#![allow(clippy::expect_used)]

use openape_script::{
    BatchIn, BatchOut, Code, Compiled, Engine, HostConfig, InitConfig, Limits, LoadOptions,
    ScriptError, ScriptHost, StateEntry, StateSnapshot, StateValue, StepOutcome, TxIntent,
    engine::lua::LuaEngine, host::IntentGate,
};

const INTENT_SCRIPT: &str = r#"function init() return { n = 0 } end
function step(state, batch)
    state.n = state.n + 1
    return {}, { { id = 1, address = 42, data = "a" } }
end"#;

fn batch(batch_no: u64, generation: u64, epoch: u64) -> BatchIn {
    BatchIn::empty(batch_no, generation, epoch, batch_no * 1_000)
}

fn host_with(limits: Limits) -> ScriptHost {
    ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig {
            limits,
            ..HostConfig::default()
        },
        IntentGate::new(vec![(42, 1)]),
    )
}

fn assert_stale_rejected(host: &mut ScriptHost, expected_batch: u64) {
    let before = host.state().clone();
    let outcomes = host.service();
    assert!(matches!(
        outcomes.as_slice(),
        [StepOutcome::Rejected { batch_no, error }]
            if *batch_no == expected_batch
                && error.code() == Code::StaleGeneration
                && error.batch_no() == Some(expected_batch)
    ));
    assert_eq!(host.state(), &before);
    assert_eq!(host.pending_intents(), 0);
    assert_eq!(host.counters().entered, 0);
    assert_eq!(host.counters().rejected, 1);
    assert!(host.counters().balanced());
}

#[test]
fn reinit_with_new_epoch_rejects_queued_batch_before_engine() {
    let mut host = host_with(Limits::default());
    host.load(INTENT_SCRIPT, &LoadOptions::default())
        .expect("编译");
    host.set_epoch(1);
    host.init("cfg", 1, 0).expect("初始化");
    host.submit(batch(1, 1, 1)).expect("入队");

    host.set_epoch(2);
    host.init("cfg", 1, 0).expect("重连后重新初始化");
    assert_stale_rejected(&mut host, 1);

    host.submit(batch(2, 1, 2)).expect("新批入队");
    assert!(matches!(
        host.service().as_slice(),
        [StepOutcome::Committed { batch_no: 2, .. }]
    ));
    let intents = host.take_intents();
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].0, 2);
}

#[test]
fn reinit_with_new_generation_rejects_queued_batch_before_engine() {
    let mut host = host_with(Limits::default());
    host.load(INTENT_SCRIPT, &LoadOptions::default())
        .expect("编译");
    host.set_epoch(1);
    host.init("cfg", 4, 0).expect("初始化");
    host.submit(batch(1, 4, 1)).expect("入队");

    host.init("next", 5, 0).expect("换代");
    assert_stale_rejected(&mut host, 1);

    host.submit(batch(2, 5, 1)).expect("新代次批次");
    assert!(matches!(
        host.service().as_slice(),
        [StepOutcome::Committed { batch_no: 2, .. }]
    ));
    let intents = host.take_intents();
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].0, 2);
}

#[test]
fn same_generation_reinit_with_same_epoch_rejects_queued_batch() {
    let mut host = host_with(Limits::default());
    host.load(INTENT_SCRIPT, &LoadOptions::default())
        .expect("编译");
    host.set_epoch(1);
    host.init("cfg-a", 1, 0).expect("初始化");
    host.submit(batch(1, 1, 1)).expect("入队");

    host.init("cfg-b", 1, 0).expect("同代重新初始化");
    assert_stale_rejected(&mut host, 1);
}

#[test]
fn same_generation_artifact_install_rejects_queued_batch() {
    let replacement = LuaEngine::new()
        .load(
            r#"function init() return { n = 7 } end
function step(state, batch)
    state.n = state.n + 1
    return {}, { { id = 1, address = 42, data = "b" } }
end"#,
            &LoadOptions::default(),
        )
        .expect("编译替代制品");
    let mut host = host_with(Limits::default());
    host.load(INTENT_SCRIPT, &LoadOptions::default())
        .expect("编译");
    host.set_epoch(1);
    host.init("cfg", 1, 0).expect("初始化");
    host.submit(batch(1, 1, 1)).expect("入队");

    host.install(replacement);
    assert_stale_rejected(&mut host, 1);
}

#[test]
fn configured_state_budget_rejects_candidate_before_intent_publication() {
    let mut host = host_with(Limits {
        state_bytes: 9,
        ..Limits::default()
    });
    host.load(
        r#"function init() return { n = 1 } end
function step(state, batch)
    state.m = 1
    return {}, { { id = 1, address = 42, data = "x" } }
end"#,
        &LoadOptions::default(),
    )
    .expect("编译");
    host.init("cfg", 1, 0).expect("恰好 9 字节");
    let before = host.state().clone();
    host.submit(batch(1, 1, 1)).expect("入队");

    let outcomes = host.service();
    assert!(matches!(
        outcomes.as_slice(),
        [StepOutcome::Rejected { batch_no: 1, error }]
            if error.code() == Code::StateTooLarge && error.batch_no() == Some(1)
    ));
    assert_eq!(host.state(), &before);
    assert_eq!(host.pending_intents(), 0);
    let counters = host.counters();
    assert_eq!(
        (counters.entered, counters.rejected, counters.failed),
        (1, 1, 1)
    );
    assert!(counters.balanced());
}

struct OversizedOutput {
    count: usize,
    inner: LuaEngine,
}

impl Engine for OversizedOutput {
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
        let out = self.inner.step(artifact, state, batch)?;
        Ok(BatchOut {
            outputs: out.outputs,
            state: (0..self.count)
                .map(|index| StateEntry {
                    key: index.to_string(),
                    value: StateValue::Int(1),
                })
                .collect(),
            intents: vec![TxIntent {
                id: 1,
                address: 42,
                data: vec![b'x'],
            }],
        })
    }
}

#[test]
fn host_rechecks_candidate_state_budget_before_intent_queue() {
    assert_candidate_rejected(2, 9);
    assert_candidate_rejected(257, 65536);
}

fn assert_candidate_rejected(count: usize, state_bytes: usize) {
    let mut host = ScriptHost::new(
        Box::new(OversizedOutput {
            count,
            inner: LuaEngine::new(),
        }),
        HostConfig {
            limits: Limits {
                state_bytes,
                ..Limits::default()
            },
            ..HostConfig::default()
        },
        IntentGate::new(vec![(42, 1)]),
    );
    host.load(
        "function init() return {} end\nfunction step() return {}, {} end",
        &LoadOptions::default(),
    )
    .expect("编译");
    host.init("cfg", 1, 0).expect("初始化");
    let before = host.state().clone();
    host.submit(batch(1, 1, 1)).expect("入队");

    let outcomes = host.service();
    assert!(matches!(
        outcomes.as_slice(),
        [StepOutcome::Rejected { error, .. }] if error.code() == Code::StateTooLarge
    ));
    assert_eq!(host.state(), &before);
    assert_eq!(host.pending_intents(), 0);
    assert!(host.counters().balanced());
}

#[test]
fn configured_state_budget_rejects_oversized_input_snapshot() {
    let mut engine = LuaEngine::new();
    let artifact = engine
        .load(
            "function init() return {} end\nfunction step() return {}, {} end",
            &LoadOptions::default(),
        )
        .expect("编译");
    let config = InitConfig {
        config_digest: "cfg".to_owned(),
        generation: 0,
        fields: 0,
        limits: Limits {
            state_bytes: 9,
            ..Limits::default()
        },
    };
    engine.init(&artifact, &config).expect("初始化");
    let state = StateSnapshot {
        version: 0,
        entries: vec![
            StateEntry {
                key: "n".to_owned(),
                value: StateValue::Int(1),
            },
            StateEntry {
                key: "m".to_owned(),
                value: StateValue::Int(1),
            },
        ],
    };

    let error = engine
        .step(&artifact, &state, &batch(1, 0, 1))
        .expect_err("18 字节超过配置的 9 字节");
    assert_eq!(error.code(), Code::StateTooLarge);
}

#[test]
fn same_artifact_reinit_applies_lowered_memory_limit() {
    let mut engine = LuaEngine::new();
    let artifact = engine
        .load(
            r#"local held = ""
function init() return {} end
function step(_, batch)
    if batch.batch_no == 1 then
        held = string.rep("x", 2 * 1024 * 1024)
    elseif batch.batch_no == 2 then
        held = held .. string.rep("y", 3 * 1024 * 1024)
    end
    return {}, {}
end"#,
            &LoadOptions::default(),
        )
        .expect("编译");
    let base = InitConfig {
        config_digest: "cfg".to_owned(),
        generation: 0,
        fields: 0,
        limits: Limits {
            memory_bytes: 16 * 1024 * 1024,
            ..Limits::default()
        },
    };
    let low = InitConfig {
        limits: Limits {
            memory_bytes: 4 * 1024 * 1024,
            ..Limits::default()
        },
        ..base.clone()
    };
    let state = engine.init(&artifact, &base).expect("高限额初始化");
    engine
        .step(&artifact, &state, &batch(1, 0, 1))
        .expect("高限额下分配成功");
    let state = engine.init(&artifact, &low).expect("同制品降限额初始化");

    let error = engine
        .step(&artifact, &state, &batch(2, 0, 1))
        .expect_err("降限额必须约束后续分配");
    assert_eq!(error.code(), Code::LimitsExceeded);
}

#[test]
fn first_batch_after_reconnect_does_not_pause_on_expired_queue_slot() {
    for stateful in [false, true] {
        let mut host = ScriptHost::new(
            Box::new(LuaEngine::new()),
            HostConfig {
                stateful,
                ..HostConfig::default()
            },
            IntentGate::new(vec![(42, 1)]),
        );
        host.load(INTENT_SCRIPT, &LoadOptions::default())
            .expect("装载");
        host.init("old", 1, 0).expect("原配置");
        host.submit(batch(1, 1, 1)).expect("旧批");
        host.set_epoch(2);
        host.init("new", 2, 0).expect("新配置");
        host.submit(batch(2, 2, 2)).expect("新批");
        assert!(matches!(
            host.service().as_slice(),
            [StepOutcome::Committed { batch_no: 2, .. }]
        ));
        assert!(!host.paused());
        assert_eq!(host.counters().gaps, 0);
        assert_eq!(host.counters().dropped, 1);
        assert_eq!(host.replaced_from(), Some(1));
        assert!(host.counters().balanced());
        assert_eq!(
            host.take_intents()
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            vec![2]
        );
    }
}

#[test]
fn safe_point_at_zero_does_not_invent_a_maximum_previous_number() {
    let mut host = host_with(Limits::default());
    host.load(INTENT_SCRIPT, &LoadOptions::default())
        .expect("装载");
    host.init("cfg", 1, 0).expect("初始化");
    host.resume_at_safe_point(1, 0).expect("从头恢复");
    host.submit(batch(0, 1, 1)).expect("首批");
    assert!(matches!(
        host.service().as_slice(),
        [StepOutcome::Committed { batch_no: 0, .. }]
    ));
    assert_eq!(
        host.submit(batch(0, 1, 1)).expect_err("重复首批").code(),
        Code::BadBatchNo
    );
}
