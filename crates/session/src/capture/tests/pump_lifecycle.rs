use super::*;
use openape_cal_core::adapter::{DaemonInstanceId, SourceId};
use std::sync::Mutex;

fn sequence() -> crate::EventSequencer {
    crate::EventSequencer::new(
        DaemonInstanceId::new("capture-rejected").expect("实例"),
        SourceId::legacy_default(),
    )
}

async fn next_event(events: &mut crate::EventReader) -> crate::EventRecord {
    tokio::time::timeout(Duration::from_secs(1), events.recv())
        .await
        .expect("事件必须到达")
        .expect("事件流仍在")
}

async fn rejected(events: &mut crate::EventReader) {
    let record = next_event(events).await;
    let EventData::Gap(gap) = record.event().data() else {
        panic!("拒绝输入只能发布缺口")
    };
    assert_eq!(gap.reason(), GapReason::RejectedInput);
    assert_eq!(gap.skipped(), 1);
    assert!(record.layout().is_none());
}

#[tokio::test(start_paused = true)]
async fn native_stale_pid_reports_one_gap_before_valid_sample() {
    let (source, input) = native_source();
    let cap = spawn(
        source,
        layout_with(3, 1),
        &CaptureConfig::default(),
        Some(sequence()),
    )
    .expect("原生泵");
    let mut events = cap.events().expect("事件").subscribe();
    for pid in [7, 3] {
        input
            .send(Received::Data(Captured::Dto(NativeDto {
                pid,
                payload: vec![9],
                at: None,
            })))
            .expect("输入");
    }
    rejected(&mut events).await;
    assert!(matches!(
        next_event(&mut events).await.event().data(),
        EventData::XcpDto(_)
    ));
    assert_eq!((cap.stats().rejected, cap.stats().produced), (1, 1));
    cap.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn dbc_only_pump_publishes_the_same_physical_value_on_both_streams() {
    let db = openape_format_dbc::load_str(
        "BO_ 256 Engine: 8 ECU\n SG_ RPM : 0|16@1+ (0.25,0) [0|16383.75] \"rpm\" TESTER\n",
    )
    .expect("DBC");
    let config = CaptureConfig {
        dbc: Some(Arc::new(crate::DbcBinding::all(&db).expect("绑定"))),
        ..CaptureConfig::default()
    };
    let frame =
        CanFrame::new(CanId::standard_const(256), [0x10, 0x27, 0, 0, 0, 0, 0, 0]).expect("数据帧");
    let bus = Arc::new(ScriptedBus::new(vec![frame]));
    let cap = spawn(
        frame_source(bus),
        DaqLayout::default(),
        &config,
        Some(sequence()),
    )
    .expect("仅 CAN");
    let mut events = cap.events().expect("事件").subscribe();
    let mut can = cap.subscribe_can().expect("CAN 订阅");
    assert!(cap.is_active());
    assert!(matches!(
        next_event(&mut events).await.event().data(),
        EventData::RawCan(_)
    ));
    let record = next_event(&mut events).await;
    let EventData::Signal(signal) = record.event().data() else {
        panic!("缺少映射信号")
    };
    let sample = tokio::time::timeout(Duration::from_secs(1), can.recv())
        .await
        .expect("事件不能吞掉信号")
        .expect("CAN 样本");
    assert_eq!(sample.raw(), 10000);
    assert_eq!(signal.raw(), Some(sample.raw()));
    assert!((sample.physical() - 2500.0).abs() < f64::EPSILON);
    assert!((signal.physical() - sample.physical()).abs() < f64::EPSILON);
    assert_eq!(signal.unit(), "rpm");
    assert_eq!(cap.stats().produced, 0);
    cap.shutdown().await;
    assert!(
        tokio::time::timeout(Duration::from_secs(1), can.recv())
            .await
            .expect("停泵")
            .is_none()
    );
}

#[tokio::test(start_paused = true)]
async fn stopped_daq_is_inactive_and_rejects_new_exclusive_access() {
    let (source, _input) = native_source();
    let cap = spawn(source, layout_with(3, 1), &CaptureConfig::default(), None).expect("泵");
    let mut lease = cap.exclusive().await.expect("独占");
    assert!(cap.is_active());
    lease.stop().await.expect("停泵");
    assert!(!cap.is_active());
    assert!(cap.exclusive().await.is_err());
    cap.shutdown().await;
}

#[derive(Default, Clone)]
struct PumpLogs(Arc<Mutex<Vec<tracing::Level>>>);
impl tracing::Subscriber for PumpLogs {
    fn enabled(&self, meta: &tracing::Metadata<'_>) -> bool {
        meta.module_path() == Some(concat!(env!("CARGO_CRATE_NAME"), "::capture"))
            && *meta.level() <= tracing::Level::WARN
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if self.enabled(event.metadata()) {
            self.0.lock().expect("日志").push(*event.metadata().level());
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[test]
fn repeated_short_headers_warn_once_but_every_rejection_has_a_gap() {
    let logs = PumpLogs::default();
    tracing::subscriber::with_default(logs.clone(), || {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("单线程")
            .block_on(async {
                let frame = |pid, list| raw(&[pid, 0xaa, list, 0, 3, 2, 1, 0, 0x44, 0x55]);
                let bus = Arc::new(ScriptedBus::new(vec![
                    raw(&[1]),
                    raw(&[2]),
                    frame(0, 7),
                    frame(1, 0),
                    frame(0, 0),
                ]));
                let mut layout = layout_with(4, 2);
                layout.insert_list(0, 4);
                let config = CaptureConfig::default().with_dto(&dto_profile::XCPLITE);
                let cap = spawn(frame_source(bus), layout, &config, Some(sequence())).expect("泵");
                let mut events = cap.events().expect("事件").subscribe();
                for _ in 0..4 {
                    rejected(&mut events).await;
                }
                assert!(matches!(
                    next_event(&mut events).await.event().data(),
                    EventData::RawCan(_)
                ));
                assert!(matches!(
                    next_event(&mut events).await.event().data(),
                    EventData::XcpDto(_)
                ));
                assert_eq!((cap.stats().rejected, cap.stats().produced), (4, 1));
                cap.shutdown().await;
            })
    });
    assert_eq!(*logs.0.lock().expect("日志"), [tracing::Level::WARN]);
}

#[tokio::test(start_paused = true)]
async fn daq_is_inactive_as_soon_as_stop_ack_wakes_its_receiver() {
    use std::task::{Context, Wake, Waker};

    struct AtAck {
        active: Arc<AtomicBool>,
        inactive: AtomicBool,
    }

    impl Wake for AtAck {
        fn wake(self: Arc<Self>) {
            self.inactive
                .store(!self.active.load(Ordering::Acquire), Ordering::Release);
        }
    }

    let (source, _input) = native_source();
    let cap = spawn(source, layout_with(3, 1), &CaptureConfig::default(), None).expect("泵");
    let mut lease = cap.exclusive().await.expect("独占");
    assert!(cap.is_active());
    let probe = Arc::new(AtAck {
        active: Arc::clone(&cap.active),
        inactive: AtomicBool::new(false),
    });
    let (done, mut ack) = oneshot::channel();
    // 先登记接收者，在发送回执唤醒它的当下观察状态，避免被循环尾部的清理掩盖。
    {
        let waker = Waker::from(Arc::clone(&probe));
        let mut cx = Context::from_waker(&waker);
        assert!(std::pin::Pin::new(&mut ack).poll(&mut cx).is_pending());
    }
    lease
        .control
        .take()
        .expect("独占控制权")
        .send(PumpControl::Stop { done })
        .await
        .expect("投递停泵");
    cap.shutdown().await;
    assert_eq!(ack.try_recv(), Ok(()));
    assert!(probe.inactive.load(Ordering::Acquire), "停泵回执先于失活");
}
