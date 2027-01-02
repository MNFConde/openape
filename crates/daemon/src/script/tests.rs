use super::*;
use openape_cal_core::adapter::StreamMetadata;
use openape_cal_core::adapter::{
    ConfigRevision, ConnectionEpoch, DaemonInstanceId, EventIdentity, EventTime, Seq, SignalValue,
    SourceId, TimeOrigin,
};
use openape_cal_core::{
    Address, ElemType, MeasurementId, Role, SourceMode, Symbol, Variable, VariableTree,
};
use openape_script::engine::lua::LuaEngine;
use openape_session::EventStream;

/// 意图门只放可写目标：明确标成观测量的地址不进白名单。
#[test]
fn writable_ranges_skip_measurements() {
    let writable = Variable::new(
        Symbol::new("cal_kp").expect("符号"),
        Address::new(0x1000),
        ElemType::U16,
    )
    .with_role(Role::Characteristic);
    let read_only = Variable::new(
        Symbol::new("obs_rpm").expect("符号"),
        Address::new(0x2000),
        ElemType::U16,
    )
    .with_role(Role::Measurement);
    let tree = VariableTree::new(vec![writable, read_only]).expect("树");
    let state =
        AppState::idle(Arc::new(openape_diag::Metrics::new())).with_tree(tree, SourceMode::ElfOnly);
    let ranges = writable_ranges(&state);
    assert!(
        ranges.contains(&(0x1000, 2)),
        "可写量应进白名单：{ranges:?}"
    );
    assert!(
        !ranges.iter().any(|(address, _)| *address == 0x2000),
        "观测量不得进白名单：{ranges:?}"
    );
}

/// 映射摘要必须稳定，并把变量树与输入档纳入缓存键。
#[test]
fn mapping_digest_tracks_tree_and_mode() {
    let variable = Variable::new(
        Symbol::new("cal_kp").expect("符号"),
        Address::new(0x1000),
        ElemType::U16,
    )
    .with_role(Role::Characteristic);
    let tree = VariableTree::new(vec![variable]).expect("树");
    let empty = AppState::idle(Arc::new(openape_diag::Metrics::new()));
    let base = mapping_digest(&empty).expect("映射摘要");
    assert_eq!(
        base,
        mapping_digest(&empty).expect("映射摘要"),
        "同一映射必须得到同一摘要"
    );

    let elf = AppState::idle(Arc::new(openape_diag::Metrics::new()))
        .with_tree(tree.clone(), SourceMode::ElfOnly);
    let elf_digest = mapping_digest(&elf).expect("映射摘要");
    assert_ne!(base, elf_digest, "变量树变化必须换缓存键");

    let a2l =
        AppState::idle(Arc::new(openape_diag::Metrics::new())).with_tree(tree, SourceMode::WithA2l);
    assert_ne!(
        elf_digest,
        mapping_digest(&a2l).expect("映射摘要"),
        "输入档变化必须换缓存键"
    );
}

fn test_event(seq: u64, data: EventData) -> AdapterEvent {
    AdapterEvent::new(
        EventIdentity::new(
            DaemonInstanceId::new("capture-test").expect("实例标识"),
            SourceId::legacy_default(),
            ConnectionEpoch::new(1),
            Seq::new(seq),
        ),
        EventTime::new(1234, TimeOrigin::CaptureStart),
        ConfigRevision::INITIAL,
        data,
    )
}

fn test_pending(boundary: Option<(u64, u64)>) -> BatchBuilder {
    BatchBuilder {
        boundary,
        ..BatchBuilder::default()
    }
}

fn test_frame() -> RawFrameIn {
    RawFrameIn {
        id: 0x100,
        extended: false,
        data: vec![1],
    }
}

fn test_dto() -> DtoIn {
    DtoIn {
        odt: 0,
        data: vec![2],
    }
}

fn test_signal() -> SignalIn {
    SignalIn {
        key: "signal".into(),
        raw: 0,
        physical: 0.0,
    }
}

fn test_inner_from(
    engine: Box<dyn openape_script::Engine>,
    script: &str,
    stateful: bool,
    gate: IntentGate,
) -> Inner {
    let mut host = ScriptHost::new(
        engine,
        HostConfig {
            stateful,
            period_us: 10_000,
            ..HostConfig::default()
        },
        gate,
    );
    host.load(script, &LoadOptions::default())
        .expect("装载测试脚本");
    host.init("startup", 1, 0).expect("初始化测试脚本");
    Inner {
        workflow: Default::default(),
        host,
        deploy_budget: Ok(1_000),
        options: ScriptOptions {
            path: PathBuf::from("capture.lua"),
            report: None,
            worker: None,
            lease: None,
            actor: "capture-test".into(),
            tick_us: 10_000,
            stateful,
        },
        generation: 1,
        config_generation: 1,
        config_digest: "startup".into(),
        epoch: Some(1),
        state_dir: None,
        rollback: None,
        report: ScriptReport::default(),
        started: Instant::now(),
        last_report: None,
        reports: None,
        tick_us: 10_000,
    }
}

fn test_inner(stateful: bool) -> Inner {
    const SCRIPT: &str = r#"
state_version = 1
function init(config) return { n = 0 } end
function step(state, batch)
state.n = state.n + 1
return {}, {}
end
"#;
    test_inner_from(
        Box::new(LuaEngine::new()),
        SCRIPT,
        stateful,
        IntentGate::default(),
    )
}

fn test_inner_with_intents() -> Inner {
    intent_runtime(Box::new(LuaEngine::new()))
}

fn intent_runtime(engine: Box<dyn openape_script::Engine>) -> Inner {
    const SCRIPT: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
state.n = state.n + 1
return {}, {
    { id = 1, address = 42, data = "a" },
    { id = 2, address = 42, data = "b" },
}
end
"#;
    test_inner_from(engine, SCRIPT, false, IntentGate::new(vec![(42, 1)]))
}

async fn test_flush(
    inner: Inner,
    state: &Weak<AppState>,
    pending: &mut BatchBuilder,
    cancel: &tokio::sync::watch::Receiver<bool>,
) -> (bool, Arc<tokio::sync::Mutex<Inner>>) {
    let inner = Arc::new(tokio::sync::Mutex::new(inner));
    let stopped = flush(state, &inner, pending, cancel).await;
    (stopped, inner)
}

fn test_state() -> (Arc<AppState>, Weak<AppState>) {
    let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
    let weak = Arc::downgrade(&state);
    (state, weak)
}

#[test]
fn batch_is_empty_requires_every_payload_vector_empty() {
    assert!(BatchBuilder::default().is_empty());
    assert!(
        !BatchBuilder {
            frames: vec![test_frame()],
            ..BatchBuilder::default()
        }
        .is_empty()
    );
    assert!(
        !BatchBuilder {
            dtos: vec![test_dto()],
            ..BatchBuilder::default()
        }
        .is_empty()
    );
    assert!(
        !BatchBuilder {
            signals: vec![test_signal()],
            ..BatchBuilder::default()
        }
        .is_empty()
    );
}

#[test]
fn batch_push_records_seen_and_defaults_absent_raw_to_zero() {
    let signal = SignalValue::new(
        MeasurementId::from_wire("xcp:rpm").expect("观测量 ID"),
        None,
        12.5,
        "rpm".into(),
    );
    let event = test_event(7, EventData::Signal(signal));
    let mut pending = BatchBuilder::default();
    pending.push(&event);
    assert_eq!(pending.seen, 1);
    assert_eq!(pending.seq, 7);
    assert_eq!(pending.first_seq, Some(7));
    assert_eq!(pending.last_seq, Some(7));
    assert_eq!(pending.time_us, 1234);
    assert_eq!(pending.signals.len(), 1);
    assert_eq!(pending.signals[0].key, "xcp:rpm");
    assert_eq!(pending.signals[0].raw, 0);
    assert_eq!(pending.signals[0].physical, 12.5);
}

#[tokio::test]
async fn flush_guards_cancelled_and_dead_state_at_entry() {
    let dead: Weak<AppState> = Weak::new();
    let (_dead_sender, cancel) = tokio::sync::watch::channel(false);
    let mut pending = test_pending(Some((1, 1)));
    let (stopped, inner) = test_flush(test_inner(false), &dead, &mut pending, &cancel).await;
    assert!(stopped, "失去状态必须停止");
    assert_eq!(inner.lock().await.report.batches, 0);

    let (state, weak) = test_state();
    let (_cancel_sender, cancel) = tokio::sync::watch::channel(true);
    let mut pending = test_pending(Some((1, 1)));
    let (stopped, inner) = test_flush(test_inner(false), &weak, &mut pending, &cancel).await;
    assert!(stopped, "取消必须停止");
    assert_eq!(inner.lock().await.report.batches, 0);

    let (_open_sender, cancel) = tokio::sync::watch::channel(false);
    let mut pending = test_pending(Some((1, 1)));
    let (stopped, inner) = test_flush(test_inner(false), &weak, &mut pending, &cancel).await;
    assert!(!stopped, "存活且未取消时应继续");
    assert_eq!(inner.lock().await.report.batches, 1);
    drop(state);
}

#[tokio::test]
async fn flush_reinitializes_on_generation_or_epoch_mismatch() {
    let (state, weak) = test_state();
    for (boundary, config_generation, generation, epoch) in [((2, 1), 2, 2, 1), ((1, 2), 1, 1, 2)] {
        let (_sender, cancel) = tokio::sync::watch::channel(false);
        let mut pending = test_pending(Some(boundary));
        let (stopped, inner) = test_flush(test_inner(false), &weak, &mut pending, &cancel).await;
        assert!(!stopped);
        let inner = inner.lock().await;
        assert_eq!(
            (inner.config_generation, inner.generation, inner.epoch),
            (config_generation, generation, Some(epoch))
        );
        let (_, config) = inner.host.rollback_point().expect("初始化配置");
        assert_eq!((config.generation, config.fields), (generation, 0));
    }
    drop(state);
}

#[tokio::test]
async fn flush_tracks_one_gap_and_every_payload_unit() {
    let (state, weak) = test_state();
    let (_sender, cancel) = tokio::sync::watch::channel(false);
    let mut pending = test_pending(Some((1, 1)));
    pending.gap = 1;
    pending.frames = vec![test_frame(); 5];
    pending.dtos = vec![test_dto(); 2];
    pending.signals = vec![test_signal(); 3];
    let (stopped, inner) = test_flush(test_inner(true), &weak, &mut pending, &cancel).await;
    assert!(!stopped);
    let inner = inner.lock().await;
    assert_eq!(inner.report.units_in, 10);
    assert_eq!(inner.report.events_gap, 1);
    assert_eq!(inner.host.counters().gaps, 1);
    assert!(inner.host.paused());
    drop(state);
}

#[tokio::test]
async fn flush_skips_queued_intents_after_unconfirmed() {
    let (state, weak) = test_state();
    let (_sender, cancel) = tokio::sync::watch::channel(false);
    let mut pending = test_pending(Some((1, 1)));
    let mut inner = test_inner_with_intents();
    inner.report.intents_unconfirmed = 1;
    let inner = Arc::new(tokio::sync::Mutex::new(inner));

    let stopped = flush(&weak, &inner, &mut pending, &cancel).await;
    assert!(!stopped);
    let inner = inner.lock().await;
    assert_eq!(inner.report.intents_skipped, 2);
    assert_eq!(inner.report.intents_rejected, 0);
    assert_eq!(inner.report.intents_unconfirmed, 1);
    assert_eq!(inner.host.pending_intents(), 0);
    drop(state);
}

#[tokio::test(flavor = "current_thread")]
async fn flush_reports_state_loss_after_entry() {
    let (state, weak) = test_state();
    let inner = Arc::new(tokio::sync::Mutex::new(test_inner_with_intents()));
    let guard = inner.lock().await;
    let (_sender, cancel) = tokio::sync::watch::channel(false);
    let mut pending = test_pending(Some((1, 1)));
    let mut task = std::pin::pin!(flush(&weak, &inner, &mut pending, &cancel));
    // 持锁轮询一次，确定入口已通过且尚未取到执行锁。
    std::future::poll_fn(|cx| {
        assert!(task.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    drop(state);
    drop(guard);
    assert!(task.await, "入口后状态消失仍须停止");
    assert_eq!(inner.lock().await.report.intents_skipped, 2);
}

#[test]
fn cancellation_checks_flag_and_closed_channel_independently() {
    let (open, receiver) = tokio::sync::watch::channel(false);
    assert!(!is_cancelled(&receiver));
    drop(open);
    assert!(is_cancelled(&receiver));

    let (open, receiver) = tokio::sync::watch::channel(true);
    assert!(is_cancelled(&receiver));
    drop(open);
}

#[tokio::test]
async fn wait_or_cancel_distinguishes_timeout_from_notification() {
    let (_sender, mut receiver) = tokio::sync::watch::channel(false);
    assert!(!wait_or_cancel(&mut receiver, Duration::ZERO).await);

    let (sender, mut receiver) = tokio::sync::watch::channel(false);
    let (release, held) = tokio::sync::oneshot::channel();
    let notify = tokio::spawn(async move {
        tokio::task::yield_now().await;
        sender.send_replace(false);
        let _ = held.await;
    });
    assert!(wait_or_cancel(&mut receiver, Duration::from_secs(2)).await);
    let _ = release.send(());
    notify.await.expect("通知任务");
}

fn detached_reader(open: bool) -> (Option<EventStream>, EventReader) {
    let metadata = StreamMetadata::new(
        openape_session::fresh_instance_id(),
        SourceId::legacy_default(),
        ConnectionEpoch::UNLINKED,
        ConfigRevision::INITIAL,
    );
    let stream = EventStream::new(4, metadata, Instant::now(), TimeOrigin::CaptureStart);
    let reader = stream.subscribe();
    (open.then_some(stream), reader)
}

#[tokio::test]
async fn consume_checks_cancel_and_dead_state_independently() {
    let inner = Arc::new(tokio::sync::Mutex::new(test_inner(false)));
    let (_stream, mut reader) = detached_reader(false);
    let (_sender, mut cancel) = tokio::sync::watch::channel(false);
    let dead: Weak<AppState> = Weak::new();
    assert!(consume(&dead, &inner, &mut reader, &mut cancel).await);

    let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
    let (_stream, mut reader) = detached_reader(false);
    let (_sender, mut cancel) = tokio::sync::watch::channel(false);
    let weak_state = Arc::downgrade(&state);
    assert!(!consume(&weak_state, &inner, &mut reader, &mut cancel).await);
}

#[tokio::test]
async fn consume_reports_cancellation_from_select() {
    let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
    let inner = Arc::new(tokio::sync::Mutex::new(test_inner(false)));
    let (_stream, mut reader) = detached_reader(true);
    let (sender, mut cancel) = tokio::sync::watch::channel(false);
    let notify = tokio::spawn(async move {
        tokio::task::yield_now().await;
        sender.send_replace(true);
    });
    let weak_state = Arc::downgrade(&state);
    assert!(
        tokio::time::timeout(
            Duration::from_secs(2),
            consume(&weak_state, &inner, &mut reader, &mut cancel)
        )
        .await
        .expect("取消应结束读取")
    );
    notify.await.expect("取消任务");
}

#[tokio::test]
async fn cancellation_during_step_prevents_dispatch_of_both_intents() {
    use openape_script::{BatchOut, Compiled, Engine, InitConfig, ScriptError, StateSnapshot};
    struct CancelAfterStep(LuaEngine, tokio::sync::watch::Sender<bool>);
    impl Engine for CancelAfterStep {
        fn name(&self) -> &'static str {
            self.0.name()
        }
        fn target(&self) -> &'static str {
            self.0.target()
        }
        fn version(&self) -> &'static str {
            self.0.version()
        }
        fn load(&mut self, source: &str, options: &LoadOptions) -> Result<Compiled, ScriptError> {
            self.0.load(source, options)
        }
        fn init(
            &mut self,
            artifact: &Compiled,
            config: &InitConfig,
        ) -> Result<StateSnapshot, ScriptError> {
            self.0.init(artifact, config)
        }
        fn step(
            &mut self,
            artifact: &Compiled,
            state: &StateSnapshot,
            batch: &BatchIn,
        ) -> Result<BatchOut, ScriptError> {
            let output = self.0.step(artifact, state, batch)?;
            self.1.send_replace(true);
            Ok(output)
        }
    }
    let (state, weak) = test_state();
    let (sender, cancel) = tokio::sync::watch::channel(false);
    let inner = intent_runtime(Box::new(CancelAfterStep(LuaEngine::new(), sender)));
    let mut pending = test_pending(Some((1, 1)));
    let (stopped, inner) = test_flush(inner, &weak, &mut pending, &cancel).await;
    assert!(stopped);
    let inner = inner.lock().await;
    assert_eq!(inner.host.counters().completed, 1);
    assert_eq!(inner.report.intents_skipped, 2);
    assert_eq!(inner.report.intents_rejected, 0);
    assert_eq!(inner.report.intents_executed, 0);
    assert_eq!(inner.host.pending_intents(), 0);
    drop(state);
}
