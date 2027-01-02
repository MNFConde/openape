//! 批间授权和队列对账。
#![allow(clippy::expect_used)]
use openape_script::{
    engine::lua::LuaEngine,
    host::IntentGate,
    metrics::{LATENCY_CAPACITY, Latency, StageCounters},
    *,
};
const SOURCE: &str =
    "function init(c) return {fields=c.fields} end\nfunction step(s,b) return {},{} end";
fn batch(n: u64) -> BatchIn {
    BatchIn::empty(n, 4, 2, n)
}
#[test]
fn only_current_epoch_and_generation_enter_the_engine() {
    let cfg = HostConfig {
        stateful: true,
        ..HostConfig::default()
    };
    assert_eq!(cfg.max_pending, 1);
    let mut h = ScriptHost::new(Box::new(LuaEngine::new()), cfg, IntentGate::default());
    assert_eq!(
        (
            h.generation(),
            h.epoch(),
            h.cross_ticks(),
            h.paused(),
            h.peak_pending()
        ),
        (0, 0, 0, false, 0)
    );
    assert_eq!(h.state().version, 0);
    h.load(SOURCE, &LoadOptions::default()).expect("载入");
    assert_eq!(
        h.submit(batch(1)).expect_err("未初始化").code(),
        Code::NotCompiled
    );
    h.set_epoch(2);
    h.init("cfg", 4, 1).expect("初始化");
    for bad in [BatchIn::empty(1, 3, 2, 1), BatchIn::empty(1, 4, 1, 1)] {
        assert_eq!(
            h.submit(bad).expect_err("过时").code(),
            Code::StaleGeneration
        );
    }
    h.submit(batch(1)).expect("同代");
    assert_eq!(h.peak_pending(), 1);
    assert!(matches!(h.service()[..], [StepOutcome::Committed { .. }]));
    assert_eq!(
        h.submit(batch(1)).expect_err("重放").code(),
        Code::BadBatchNo
    );
    h.submit(batch(4)).expect("断层");
    assert!(matches!(
        h.service()[..],
        [StepOutcome::Paused { gap: 2, .. }]
    ));
    h.submit(batch(5)).expect("仍暂停");
    assert!(matches!(
        h.service()[..],
        [StepOutcome::Paused { gap: 3, .. }]
    ));
    assert_eq!(h.counters().gaps, 1);
    h.resume_at_safe_point(4, 6).expect("安全点");
    h.input_gap();
    h.input_gap();
    assert_eq!(h.counters().gaps, 2);
    h.disable(ScriptError::new(Phase::Host, Code::Busy, "停用"));
    assert_eq!(h.submit(batch(6)).expect_err("停用").code(), Code::Busy);
    let c = h.counters();
    assert_eq!((c.received, c.rejected, c.entered, c.dropped), (8, 5, 1, 2));
    assert!(c.balanced());
}
#[test]
fn paused_before_any_commit_does_not_invent_lost_batches() {
    let mut h = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig {
            stateful: true,
            ..HostConfig::default()
        },
        IntentGate::default(),
    );
    h.load(SOURCE, &LoadOptions::default()).expect("载入");
    h.init("cfg", 4, 1).expect("初始化");
    h.input_gap();
    h.submit(batch(99)).expect("待决");
    assert!(matches!(
        h.service()[..],
        [StepOutcome::Paused { gap: 0, .. }]
    ));
    assert_eq!(h.counters().entered, 0);
    assert!(h.paused());
    let counters = h.counters();
    assert_eq!(
        (
            counters.received,
            counters.rejected,
            counters.entered,
            counters.dropped
        ),
        (1, 0, 0, 1)
    );
    assert!(counters.balanced());
}
#[test]
fn latency_eviction_keeps_the_all_time_max_and_both_balance_equations() {
    let mut l = Latency::with_capacity(1);
    assert_eq!((l.max(), l.dropped()), (0, 0));
    l.record(999);
    for _ in 1..LATENCY_CAPACITY {
        l.record(3);
    }
    assert_eq!(l.dropped(), 0);
    l.record(4);
    assert_eq!(
        (l.max(), l.dropped(), l.len(), l.quantile(1.)),
        (999, 16384, 49153, 4)
    );
    assert!(
        !StageCounters {
            received: 1,
            ..Default::default()
        }
        .balanced()
    );
    assert!(
        !StageCounters {
            entered: 1,
            received: 1,
            ..Default::default()
        }
        .balanced()
    );
}
#[test]
fn latency_quantiles_use_nearest_rank_and_clamp() {
    let mut l = Latency::new();
    assert_eq!(l.quantile(0.9), 0);
    assert_eq!(metrics::ceil_index(0.5, 0), 0);
    assert_eq!(
        (metrics::ceil_index(-0.5, 4), metrics::ceil_index(2.0, 4)),
        (0, 3)
    );
    for us in [41, 11, 21, 31] {
        l.record(us);
    }
    assert_eq!(
        [-0.5, 0., 0.5, 0.51, 1., 2.].map(|p| l.quantile(p)),
        [11, 11, 21, 31, 41, 41]
    );
}
#[test]
fn stateless_replacement_and_unknown_step_location() {
    let mut h = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig::default(),
        IntentGate::default(),
    );
    h.load("function init() return {} end\nstep=function(s,b) return {},{{id=1,address=42,data='b'}} end",&LoadOptions::default()).expect("载入");
    h.init("cfg", 4, 0).expect("初始化");
    h.submit(batch(1)).expect("第一批");
    h.submit(batch(2)).expect("替换");
    assert_eq!(
        (h.peak_pending(), h.pending_len(), h.replaced_from()),
        (1, 1, Some(1))
    );
    let outcomes = h.service();
    let [StepOutcome::Rejected { error, .. }] = outcomes.as_slice() else {
        panic!("越权")
    };
    assert_eq!(
        (error.batch_no(), error.code(), error.location()),
        (Some(2), Code::UnauthorizedIntent, None)
    );
    assert!(h.counters().balanced());
}

#[test]
fn first_line_step_and_resume_without_prior_fields() {
    let mut h = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig::default(),
        IntentGate::default(),
    );
    h.load("function step() return {},{{id=1,address=1,data='a'}} end\nfunction init(c) return {fields=c.fields} end",&LoadOptions::default()).expect("载入");
    h.resume_at_safe_point(4, 1).expect("安全点");
    assert_eq!(h.state().entries[0].value, StateValue::Int(0));
    h.submit(batch(1)).expect("入队");
    let outcomes = h.service();
    assert!(
        matches!(outcomes.as_slice(),[StepOutcome::Rejected{error,..}] if error.code()==Code::UnauthorizedIntent && error.location()==Some(SourceLocation::new(1,0,0)))
    );
}

#[test]
fn queued_batch_cannot_be_replayed_or_displaced_by_an_older_one() {
    for stateful in [false, true] {
        let mut host = ScriptHost::new(
            Box::new(LuaEngine::new()),
            HostConfig {
                stateful,
                ..HostConfig::default()
            },
            IntentGate::default(),
        );
        host.load(SOURCE, &LoadOptions::default()).expect("载入");
        host.init("cfg", 4, 1).expect("初始化");
        host.submit(batch(8)).expect("排队");
        for no in [8, 7] {
            assert_eq!(
                host.submit(batch(no))
                    .expect_err("排队批号不可回退或重放")
                    .code(),
                Code::BadBatchNo
            );
        }
        assert!(!host.paused());
        assert_eq!(host.replaced_from(), None);
        assert!(matches!(
            host.service()[..],
            [StepOutcome::Committed { batch_no: 8, .. }]
        ));
        assert_eq!(host.counters().rejected, 2);
        assert!(host.counters().balanced());
    }
}

#[test]
fn an_explicit_zero_safe_point_requires_batch_zero_and_detects_a_gap() {
    let mut host = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig {
            stateful: true,
            ..HostConfig::default()
        },
        IntentGate::default(),
    );
    host.load(SOURCE, &LoadOptions::default()).expect("载入");
    host.init("cfg", 4, 1).expect("初始化");
    host.resume_at_safe_point(4, 0).expect("从零恢复");
    host.submit(batch(1)).expect("排队");
    assert!(matches!(
        host.service()[..],
        [StepOutcome::Paused {
            batch_no: 1,
            gap: 1
        }]
    ));
    assert!(host.paused());
    assert!(host.counters().balanced());
    host.resume_at_safe_point(4, u64::MAX)
        .expect("最后一个合法批号");
    host.submit(batch(u64::MAX)).expect("末批");
    assert!(matches!(
        host.service()[..],
        [StepOutcome::Committed {
            batch_no: u64::MAX,
            ..
        }]
    ));
    for no in [0, u64::MAX] {
        assert_eq!(
            host.submit(batch(no)).expect_err("批号耗尽").code(),
            Code::BadBatchNo
        );
    }
}
