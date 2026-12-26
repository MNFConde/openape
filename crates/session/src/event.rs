//! 统一事件流：三类采集数据与缺口进同一个标准模型。
//!
//! `cal-core` 给形状（身份、时间、载荷），这里把运行时事实补上：时间按流的
//! 原点换算、DTO 绑上采样那一刻的不可变布局、序号在扇出之前分配。扇出之后
//! 谁先看到都不影响顺序——顺序由序号定，不由到达时刻定。
//!
//! 三条口径写死在这里：
//!
//! - **时间**：实时采集取相对采集起点的单调微秒；总线提供了固定原点（回放，
//!   D-25）就用它，并把原点标成 `replay_origin`。绝不拿远端墙钟重算，重连也
//!   不重起表。时间倒退只标记异常，不改数值。
//! - **身份**：daemon 实例、来源、建链代次与源内序号。实例标识进程启动新建；
//!   代次每次建链加一；序号源内从 0 起、在扇出前分配。计数不落盘也不回绕：
//!   到顶就拒绝继续并报错。
//! - **缺口**：到了解不成的输入与建链断层各推一条 Gap 事件。慢消费者被覆盖
//!   的份数只进统计——读者不得自造序号，那会让两条流对不上。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use openape_cal_core::adapter::fields::FieldMap;
use openape_cal_core::adapter::{
    AdapterEvent, ConfigRevision, ConnectionEpoch, CounterOverflow, DaemonInstanceId,
    DeviceTimestamp, EventData, EventIdentity, EventTime, Seq, SourceId, StreamMetadata,
    TimeAnomaly, TimeOrigin,
};
use openape_diag::{Domain, Fault, FaultCode, Severity};
use openape_xcp::DaqLayout;
use tokio::sync::{broadcast, watch};

use crate::daq_stream::DEFAULT_CAPACITY;
use crate::seq;

/// 一条事件记录：标准事件加采样那一刻的不可变布局引用。
///
/// 布局引用只在记录里：同号 PID 在重配前后可能换布局，回头按"当前布局"查
/// 会解出别人的信号。没有 DAQ 语义的事件（原始帧、缺口）没有布局。
#[derive(Debug, Clone, PartialEq)]
pub struct EventRecord {
    event: AdapterEvent,
    layout: Option<Arc<DaqLayout>>,
}

impl EventRecord {
    /// 新建。
    pub fn new(event: AdapterEvent, layout: Option<Arc<DaqLayout>>) -> Self {
        Self { event, layout }
    }

    /// 标准事件。
    pub fn event(&self) -> &AdapterEvent {
        &self.event
    }

    /// 采样那一刻的不可变布局。
    pub fn layout(&self) -> Option<&DaqLayout> {
        self.layout.as_deref()
    }

    /// 拆成事件与布局。
    pub fn into_parts(self) -> (AdapterEvent, Option<Arc<DaqLayout>>) {
        (self.event, self.layout)
    }
}

/// 事件流的统计快照。口径与 [`crate::DaqStream`] 的四个计数对齐。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EventStreamStats {
    /// 写进缓冲的事件数。
    pub produced: u64,
    /// 被消费者取走的份数。
    pub delivered: u64,
    /// 因消费者落后被跳过的份数。
    pub dropped_slow_consumer: u64,
    /// 当前仍在缓冲里、尚未被取走的条数。
    pub backlog: usize,
}

#[derive(Debug, Default)]
struct Counters {
    produced: AtomicU64,
    delivered: AtomicU64,
    dropped: AtomicU64,
}

/// 统一事件流。
///
/// 与 [`crate::DaqStream`] 同一形态：不实现 `Clone`（谁关掉流，消费者就该收到
/// 结束信号），共享由调用方套 `Arc`。
#[derive(Debug)]
pub struct EventStream {
    tx: broadcast::Sender<EventRecord>,
    epoch: Instant,
    origin: TimeOrigin,
    metadata: StreamMetadata,
    counters: Arc<Counters>,
    closed: Arc<AtomicBool>,
    closed_tx: watch::Sender<bool>,
    last_timestamp: AtomicU64,
    seen: AtomicBool,
}

impl EventStream {
    /// 建一条事件流。`capacity` 为 0 时用 [`DEFAULT_CAPACITY`]。
    ///
    /// `epoch` 是时间原点：实时采集传采集开始时刻，回放传总线的固定原点
    /// （D-25），两者与 DAQ、CAN 信号流共用同一个值。
    pub fn new(
        capacity: usize,
        metadata: StreamMetadata,
        epoch: Instant,
        origin: TimeOrigin,
    ) -> Self {
        let capacity = if capacity == 0 {
            DEFAULT_CAPACITY
        } else {
            capacity
        };
        let (tx, _) = broadcast::channel(capacity);
        let (closed_tx, _) = watch::channel(false);
        Self {
            tx,
            epoch,
            origin,
            metadata,
            counters: Arc::new(Counters::default()),
            closed: Arc::new(AtomicBool::new(false)),
            closed_tx,
            last_timestamp: AtomicU64::new(0),
            seen: AtomicBool::new(false),
        }
    }

    /// 流元数据：实例标识、来源、代次与有效配置代次。
    pub fn metadata(&self) -> &StreamMetadata {
        &self.metadata
    }

    /// 时间原点来源。
    pub fn origin(&self) -> TimeOrigin {
        self.origin
    }

    /// 新开一个消费者。只看到订阅之后的事件，不补历史。
    pub fn subscribe(&self) -> EventReader {
        EventReader {
            skipped: 0,
            rx: self.tx.subscribe(),
            counters: Arc::clone(&self.counters),
            closed: Arc::clone(&self.closed),
            closed_rx: self.closed_tx.subscribe(),
        }
    }

    /// 统计快照。
    pub fn stats(&self) -> EventStreamStats {
        EventStreamStats {
            produced: self.counters.produced.load(Ordering::Relaxed),
            delivered: self.counters.delivered.load(Ordering::Relaxed),
            dropped_slow_consumer: self.counters.dropped.load(Ordering::Relaxed),
            backlog: self.tx.len(),
        }
    }

    /// 推一条事件。返回是否有消费者接走；`false` 只表示当下无人订阅。
    pub(crate) fn push(
        &self,
        identity: EventIdentity,
        at: Instant,
        config_revision: ConfigRevision,
        device: Option<DeviceTimestamp>,
        data: EventData,
        layout: Option<Arc<DaqLayout>>,
    ) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        let mut time = self.time_of(&data, at);
        if let Some(device) = device {
            time = time.with_device(device);
        }
        let event = AdapterEvent::new(identity, time, config_revision, data);
        self.counters.produced.fetch_add(1, Ordering::Relaxed);
        self.tx.send(EventRecord::new(event, layout)).is_ok()
    }

    /// 把到达时刻换算成事件时间，并判时间倒退。
    ///
    /// 缺口事件不带时刻，取已见的最后一个时间：缺口不是数据，报一个"现在的
    /// 时刻"会让随后的日志时间帧看起来在倒退（D-25 的回放要按日志时间读）。
    fn time_of(&self, data: &EventData, at: Instant) -> EventTime {
        let last = self.last_timestamp.load(Ordering::Relaxed);
        if matches!(data, EventData::Gap(_)) {
            return EventTime::new(last, self.origin);
        }
        let timestamp_us =
            u64::try_from(at.saturating_duration_since(self.epoch).as_micros()).unwrap_or(u64::MAX);
        let seen = self.seen.load(Ordering::Relaxed);
        let previous = self
            .last_timestamp
            .fetch_max(timestamp_us, Ordering::Relaxed);
        self.seen.store(true, Ordering::Relaxed);
        let time = EventTime::new(timestamp_us, self.origin);
        if seen && timestamp_us < previous {
            return time.with_anomaly(TimeAnomaly::Regression {
                previous_us: previous,
                current_us: timestamp_us,
            });
        }
        time
    }

    /// 关流：已有与后续订阅者都收到流结束。
    pub(crate) fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.closed_tx.send_replace(true);
    }
}

/// 一个事件消费者的取数端。丢弃即退订。
#[derive(Debug)]
pub struct EventReader {
    skipped: u64,
    rx: broadcast::Receiver<EventRecord>,
    counters: Arc<Counters>,
    closed: Arc<AtomicBool>,
    closed_rx: watch::Receiver<bool>,
}

impl EventReader {
    /// 取走本读者在筛选之前被覆盖的事件数，不改动其他订阅的统计。
    pub fn take_skipped(&mut self) -> u64 {
        std::mem::take(&mut self.skipped)
    }

    /// 取一条事件。
    ///
    /// 落后超过缓冲容量时跳过被覆盖的最旧事件并记入丢弃——读者不自造缺口
    /// 事件，因为序号只能在扇出前分配，补一个"本地序号"会让两条流对不上。
    /// 流关闭时返回 `None`。
    pub async fn recv(&mut self) -> Option<EventRecord> {
        loop {
            if self.closed.load(Ordering::Acquire) && self.rx.is_empty() {
                return None;
            }
            let result = {
                let rx = &mut self.rx;
                let closed_rx = &mut self.closed_rx;
                tokio::select! {
                    biased;
                    result = rx.recv() => result,
                    _ = closed_rx.changed() => continue,
                }
            };
            match result {
                Ok(record) => {
                    self.counters.delivered.fetch_add(1, Ordering::Relaxed);
                    return Some(record);
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    self.skipped = self.skipped.saturating_add(skipped);
                    self.counters.dropped.fetch_add(skipped, Ordering::Relaxed);
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

/// 事件身份的发放器。
///
/// 一个来源一个发放器：实例标识在构造时给定（进程启动新建），代次每次建链
/// 加一，有效配置代次每次成功变更加一，序号按事件逐条递增。三样都不落盘、
/// 不回绕——到顶就拒绝继续并报错。
#[derive(Debug, Clone)]
pub struct EventSequencer {
    inner: Arc<SequencerInner>,
}

#[derive(Debug)]
struct SequencerInner {
    instance: DaemonInstanceId,
    source: SourceId,
    counters: Mutex<IdentityCounters>,
}

#[derive(Debug)]
struct IdentityCounters {
    epoch: ConnectionEpoch,
    next_seq: Option<u64>,
    revision: ConfigRevision,
    fields: Arc<FieldMap>,
}

impl EventSequencer {
    /// 为某个来源新建发放器。代次与配置代次从 0 起，序号从 0 起。
    pub fn new(instance: DaemonInstanceId, source: SourceId) -> Self {
        Self {
            inner: Arc::new(SequencerInner {
                instance,
                source,
                counters: Mutex::new(IdentityCounters {
                    epoch: ConnectionEpoch::UNLINKED,
                    next_seq: Some(Seq::FIRST.get()),
                    revision: ConfigRevision::INITIAL,
                    fields: Arc::default(),
                }),
            }),
        }
    }

    /// daemon 实例。
    pub fn instance(&self) -> &DaemonInstanceId {
        &self.inner.instance
    }

    /// 来源。
    pub fn source(&self) -> &SourceId {
        &self.inner.source
    }

    /// 当前建链代次。
    pub fn epoch(&self) -> ConnectionEpoch {
        self.lock().epoch
    }

    /// 当前有效配置代次。
    pub fn config_revision(&self) -> ConfigRevision {
        self.lock().revision
    }

    /// 流元数据快照。
    pub fn metadata(&self) -> StreamMetadata {
        let counters = self.lock();
        StreamMetadata::new(
            self.inner.instance.clone(),
            self.inner.source.clone(),
            counters.epoch,
            counters.revision,
        )
    }

    /// 建链成功：代次加一。不重置序号，也不动有效配置代次。
    pub fn connect(&self) -> Result<ConnectionEpoch, CounterOverflow> {
        let mut counters = self.lock();
        counters.epoch = counters.epoch.checked_next()?;
        Ok(counters.epoch)
    }

    /// 有效配置成功变更：代次加一。不因重连重置，也不重置序号。
    pub fn apply_config(&self) -> Result<ConfigRevision, CounterOverflow> {
        let mut counters = self.lock();
        counters.revision = counters.revision.checked_next()?;
        Ok(counters.revision)
    }

    /// 将已提交的字段表与代次作为一个快照发布。正在解码的帧保留原表。
    pub fn publish_fields(&self, revision: ConfigRevision, fields: Arc<FieldMap>) {
        let mut counters = self.lock();
        counters.fields = fields;
        counters.revision = revision;
    }

    /// 发放下一条事件的身份。序号在扇出之前分配；到顶即拒绝。
    pub fn allocate(&self) -> Result<EventIdentity, CounterOverflow> {
        let mut counters = self.lock();
        let seq = counters
            .next_seq
            .ok_or_else(|| CounterOverflow::new("seq", u64::MAX))?;
        counters.next_seq = Seq::new(seq).checked_next().map(Seq::get);
        Ok(EventIdentity::new(
            self.inner.instance.clone(),
            self.inner.source.clone(),
            counters.epoch,
            Seq::new(seq),
        ))
    }

    /// 计数互斥。中毒时按原值继续——这不是数据，锁中毒只意味着别的线程
    /// panic 过，计数仍在内存里。
    fn lock(&self) -> std::sync::MutexGuard<'_, IdentityCounters> {
        match self.inner.counters.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// 当前工程登记的来源。
///
/// 作用域限当前工程：同一标识重复登记拒绝，改名视为换源（新标识一条新账，
/// 不从旧来源继承计数）。旧单源以固定 `default` 投影登记。
#[derive(Debug)]
pub struct SourceRegistry {
    instance: DaemonInstanceId,
    entries: Mutex<BTreeMap<SourceId, EventSequencer>>,
}

impl SourceRegistry {
    /// 为某个 daemon 实例新建登记表。
    pub fn new(instance: DaemonInstanceId) -> Self {
        Self {
            instance,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// daemon 实例。
    pub fn instance(&self) -> &DaemonInstanceId {
        &self.instance
    }

    /// 旧单源的固定投影。已经登记过就是同一条，不重建。
    pub fn legacy_default(&self) -> EventSequencer {
        self.register(SourceId::legacy_default())
            .unwrap_or_else(|existing| existing)
    }

    /// 登记一个来源。重复登记返回已有的那条，调用方能据此区分"新来源"与
    /// "重名"——要不要拒绝由调用方决定（配置提交路径会拒绝）。
    pub fn register(&self, source: SourceId) -> Result<EventSequencer, EventSequencer> {
        let mut entries = self.lock();
        if let Some(existing) = entries.get(&source) {
            return Err(existing.clone());
        }
        let sequencer = EventSequencer::new(self.instance.clone(), source.clone());
        entries.insert(source, sequencer.clone());
        Ok(sequencer)
    }

    /// 已登记的来源，顺序稳定。
    pub fn sources(&self) -> Vec<SourceId> {
        self.lock().keys().cloned().collect()
    }

    /// 按标识取发放器。
    pub fn get(&self, source: &SourceId) -> Option<EventSequencer> {
        self.lock().get(source).cloned()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<SourceId, EventSequencer>> {
        match self.entries.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// 采集泵的产出口：流与身份发放器。由装配侧给，泵不自己造实例标识。
#[derive(Debug, Clone)]
pub struct EventSink {
    stream: Arc<EventStream>,
    sequencer: EventSequencer,
}

impl EventSink {
    /// 新建。
    pub fn new(stream: Arc<EventStream>, sequencer: EventSequencer) -> Self {
        Self { stream, sequencer }
    }

    /// 事件流。
    pub fn stream(&self) -> &Arc<EventStream> {
        &self.stream
    }

    /// 推一条事件。返回 `false` 表示身份计数到顶——泵据此停机并报错。
    ///
    /// 建链代次变化时先补一条断层缺口：界面看到代次跳了，同时知道中间有断，
    /// 不必从序号空缺里猜。`device` 是设备自己的原始时间（带了就附在事件上，
    /// 不动主时间轴）。
    pub(crate) fn emit(
        &self,
        last_epoch: &mut Option<ConnectionEpoch>,
        at: Instant,
        device: Option<DeviceTimestamp>,
        data: EventData,
        layout: Option<Arc<DaqLayout>>,
    ) -> bool {
        // 先取号再判代次：缺口必须拿到比随后那条数据更小的序号，否则流里会
        // 出现"序号 2 的记录排在序号 1 前面"——顺序是按序号读的。
        let Ok(mut candidate) = self.sequencer.allocate() else {
            return false;
        };
        let epoch = candidate.epoch();
        if let Some(previous) = *last_epoch
            && previous != epoch
        {
            self.push(
                candidate,
                at,
                None,
                EventData::Gap(openape_cal_core::adapter::Gap::new(
                    openape_cal_core::adapter::GapReason::Discontinuity,
                    0,
                )),
                None,
            );
            *last_epoch = Some(epoch);
            let Ok(identity) = self.sequencer.allocate() else {
                return false;
            };
            candidate = identity;
        }
        *last_epoch = Some(epoch);
        let EventData::RawCan(frame) = &data else {
            self.push(candidate, at, device, data, layout);
            return true;
        };
        let (revision, fields) = {
            let counters = self.sequencer.lock();
            (counters.revision, Arc::clone(&counters.fields))
        };
        let id = frame.id();
        let decoded = fields.decode(id, frame.extended(), frame.data());
        self.stream
            .push(candidate, at, revision, device, data, layout);
        let emit = |data| {
            let Ok(identity) = self.sequencer.allocate() else {
                return false;
            };
            self.stream.push(identity, at, revision, None, data, None);
            true
        };
        let Ok(values) = decoded else {
            return emit(EventData::Gap(openape_cal_core::adapter::Gap::new(
                openape_cal_core::adapter::GapReason::RejectedInput,
                1,
            )));
        };
        for value in values {
            let key = openape_cal_core::MeasurementKey::can(id, value.id().to_string());
            if !emit(EventData::Signal(
                openape_cal_core::adapter::SignalValue::new(
                    key.id(),
                    value.raw_as_i64(),
                    value.physical(),
                    String::new(),
                ),
            )) {
                return false;
            }
        }
        true
    }

    /// 推一条事件。无人订阅不是错误——`push` 的返回值说的是"有没有人接走"，
    /// 与"身份计数还能不能发"是两件事，泵按后者决定停不停。
    fn push(
        &self,
        identity: EventIdentity,
        at: Instant,
        device: Option<DeviceTimestamp>,
        data: EventData,
        layout: Option<Arc<DaqLayout>>,
    ) {
        let revision = self.sequencer.config_revision();
        let _ = self
            .stream
            .push(identity, at, revision, device, data, layout);
    }
}

/// 启动时新建的 daemon 实例标识。
///
/// 熵来自系统随机源（与写权令牌同一处），时间与进程号一并混进去：三者任一
/// 不同就不会撞，重启也一定是新实例。
pub fn fresh_instance_id() -> DaemonInstanceId {
    let mut entropy = [0_u8; 8];
    let fallback = {
        let now = openape_cal_core::Timestamp::now().unix_ms();
        now ^ u64::from(std::process::id())
    };
    let value = match getrandom::fill(&mut entropy) {
        Ok(()) => u64::from_le_bytes(entropy),
        // 随机源不可用时退到时间与进程号：实例标识只用来区分两次运行，
        // 不是凭据，不必因为熵源缺失就让 daemon 起不来。
        Err(_) => fallback,
    };
    DaemonInstanceId::generate(
        openape_cal_core::Timestamp::now().unix_ms(),
        std::process::id(),
        value,
    )
}

/// 身份计数到顶时的故障。到顶就拒绝继续，不回绕。
pub fn identity_fault(err: CounterOverflow) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Session, seq::IDENTITY),
        Severity::Error,
        err.to_string(),
    )
    .with_hint("重启 daemon 即从 0 重新计数：计数不落盘也不回绕")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use openape_cal_core::adapter::{
        FrameFormat, Gap as GapEvent, GapReason, RawCanFrame, Seq as SeqValue, SignalValue, XcpDto,
    };

    use super::*;

    fn metadata() -> StreamMetadata {
        StreamMetadata::new(
            DaemonInstanceId::new("instance-a").expect("合法"),
            SourceId::legacy_default(),
            ConnectionEpoch::new(1),
            ConfigRevision::INITIAL,
        )
    }

    fn dto() -> EventData {
        EventData::XcpDto(XcpDto::new(0, vec![0xAA, 0xBB]))
    }

    fn identity(seq: u64) -> EventIdentity {
        EventIdentity::new(
            DaemonInstanceId::new("instance-a").expect("合法"),
            SourceId::legacy_default(),
            ConnectionEpoch::new(1),
            SeqValue::new(seq),
        )
    }

    #[tokio::test]
    async fn events_carry_identity_time_and_revision_and_keep_the_layout() {
        let start = Instant::now();
        let stream = EventStream::new(8, metadata(), start, TimeOrigin::CaptureStart);
        let mut reader = stream.subscribe();
        let mut layout = DaqLayout::default();
        layout.insert_odt(0, &[openape_cal_core::ByteLen::TWO]);
        let shared = Arc::new(layout);
        assert!(stream.push(
            identity(0),
            start + Duration::from_millis(3),
            ConfigRevision::new(2),
            None,
            dto(),
            Some(Arc::clone(&shared)),
        ));

        let record = reader.recv().await.expect("刚推过");
        let event = record.event();
        assert_eq!(event.identity().instance().as_str(), "instance-a");
        assert_eq!(event.identity().source().as_str(), "default");
        assert_eq!(event.identity().epoch().get(), 1);
        assert_eq!(event.identity().seq().get(), 0);
        assert_eq!(event.config_revision().get(), 2);
        assert!(event.timestamp_us() >= 3_000, "{}", event.timestamp_us());
        assert_eq!(event.time().origin(), TimeOrigin::CaptureStart);
        assert!(event.time().anomaly().is_none());
        assert!(
            record.layout().is_some(),
            "布局随记录一起走，回头查当前布局会解出别人的信号"
        );
        assert_eq!(stream.stats().produced, 1);
        assert_eq!(stream.stats().delivered, 1);
    }

    #[tokio::test]
    async fn a_regressed_timestamp_is_marked_not_rewritten() {
        let start = Instant::now();
        let stream = EventStream::new(8, metadata(), start, TimeOrigin::CaptureStart);
        let mut reader = stream.subscribe();
        stream.push(
            identity(0),
            start + Duration::from_millis(10),
            ConfigRevision::INITIAL,
            None,
            dto(),
            None,
        );
        let kept = start + Duration::from_millis(4);
        stream.push(
            identity(1),
            kept,
            ConfigRevision::INITIAL,
            None,
            dto(),
            None,
        );

        let _first = reader.recv().await.expect("第一条");
        let second = reader.recv().await.expect("第二条").event().clone();
        assert_eq!(
            second.timestamp_us(),
            4_000,
            "值照原样保留：异常只标记，不修数"
        );
        match second.time().anomaly() {
            Some(TimeAnomaly::Regression {
                previous_us,
                current_us,
            }) => {
                assert!(*previous_us >= 10_000);
                assert_eq!(*current_us, 4_000);
            }
            other => panic!("应标成时间倒退，实际 {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_sequence_keeps_the_same_tick_frames_in_allocation_order() {
        let start = Instant::now();
        let stream = EventStream::new(8, metadata(), start, TimeOrigin::CaptureStart);
        let mut reader = stream.subscribe();
        // 同一拍进来三帧：时间相同，顺序只由序号定。
        for (seq, pid) in [(0u64, 0u8), (1, 1), (2, 2)] {
            stream.push(
                identity(seq),
                start,
                ConfigRevision::INITIAL,
                None,
                EventData::XcpDto(XcpDto::new(pid, vec![pid])),
                None,
            );
        }
        let mut seen = Vec::new();
        for _ in 0..3 {
            let record = reader.recv().await.expect("三条都在");
            seen.push((
                record.event().timestamp_us(),
                record.event().identity().seq().get(),
            ));
        }
        assert_eq!(seen, vec![(0, 0), (0, 1), (0, 2)]);
    }

    #[tokio::test]
    async fn a_gap_takes_the_last_known_time_instead_of_the_wall_clock() {
        let start = Instant::now();
        let stream = EventStream::new(8, metadata(), start, TimeOrigin::ReplayOrigin);
        let mut reader = stream.subscribe();
        stream.push(
            identity(0),
            start + Duration::from_millis(7),
            ConfigRevision::INITIAL,
            None,
            dto(),
            None,
        );
        // 缺口报的是"已见到的时刻"，否则随后的日志时间帧会被判成倒退。
        stream.push(
            identity(1),
            start + Duration::from_secs(30),
            ConfigRevision::INITIAL,
            None,
            EventData::Gap(GapEvent::new(GapReason::RejectedInput, 1)),
            None,
        );
        let _first = reader.recv().await.expect("第一条");
        let gap = reader.recv().await.expect("缺口").event().clone();
        assert_eq!(gap.timestamp_us(), 7_000);
        assert_eq!(gap.data().label(), "gap");
        assert!(gap.time().anomaly().is_none());
    }

    #[test]
    fn a_sequencer_increments_per_connect_and_never_resets_the_sequence() {
        let instance = DaemonInstanceId::new("instance-b").expect("合法");
        let source = SourceId::new("ecu-main").expect("合法");
        let sequencer = EventSequencer::new(instance.clone(), source.clone());
        assert_eq!(sequencer.epoch(), ConnectionEpoch::UNLINKED);
        assert_eq!(sequencer.config_revision(), ConfigRevision::INITIAL);

        let first_epoch = sequencer.connect().expect("首次建链");
        assert_eq!(first_epoch.get(), 1);
        let zero = sequencer.allocate().expect("第一条");
        assert_eq!(zero.seq().get(), 0);
        assert_eq!(zero.epoch().get(), 1);
        let one = sequencer.allocate().expect("第二条");
        assert_eq!(one.seq().get(), 1);

        // 重连：代次加一，序号与配置代次都不重置。
        assert_eq!(sequencer.connect().expect("再次建链").get(), 2);
        let two = sequencer.allocate().expect("重连后的第一条");
        assert_eq!(two.seq().get(), 2, "重连不重置序号");
        assert_eq!(two.epoch().get(), 2);
        assert_eq!(sequencer.config_revision().get(), 0, "重连不动配置代次");

        // 成功变更配置：配置代次加一，序号继续。
        assert_eq!(sequencer.apply_config().expect("配置生效").get(), 1);
        let three = sequencer.allocate().expect("第四条");
        assert_eq!(three.seq().get(), 3);
        assert_eq!(three.source(), &source);
        assert_eq!(three.instance(), &instance);
    }

    #[test]
    fn a_sequencer_refuses_to_wrap_when_a_counter_is_full() {
        let sequencer = EventSequencer::new(
            DaemonInstanceId::new("instance-c").expect("合法"),
            SourceId::legacy_default(),
        );
        {
            let mut counters = sequencer.lock();
            counters.next_seq = Some(u64::MAX);
        }
        assert_eq!(
            sequencer.allocate().expect("可以交出最后一条").seq().get(),
            u64::MAX
        );
        let err = sequencer.allocate().expect_err("到顶就拒绝继续");
        assert_eq!(err.counter(), "seq");
        assert!(err.to_string().contains("seq"), "{err}");

        {
            let mut counters = sequencer.lock();
            counters.epoch = ConnectionEpoch::new(u64::MAX);
            counters.revision = ConfigRevision::new(u64::MAX);
        }
        assert_eq!(
            sequencer.connect().expect_err("代次不回绕").counter(),
            "connection_epoch"
        );
        assert_eq!(
            sequencer
                .apply_config()
                .expect_err("配置代次不回绕")
                .counter(),
            "config_revision"
        );
    }

    #[test]
    fn the_registry_rejects_a_duplicate_source_and_treats_a_rename_as_a_new_source() {
        let registry = SourceRegistry::new(DaemonInstanceId::new("instance-d").expect("合法"));
        let legacy = registry.legacy_default();
        assert_eq!(legacy.source().as_str(), "default");
        assert_eq!(
            registry.legacy_default().source(),
            legacy.source(),
            "旧单源是固定投影，重复取到同一条"
        );

        let first = registry
            .register(SourceId::new("ecu-a").expect("合法"))
            .expect("首次登记");
        assert_eq!(first.connect().expect("建链").get(), 1);
        assert_eq!(first.allocate().expect("一条事件").seq().get(), 0);

        // 同名再登记：拿到的是已有的那条，计数不重置。
        let existing = registry
            .register(SourceId::new("ecu-a").expect("合法"))
            .expect_err("重复登记拒绝");
        assert_eq!(existing.epoch().get(), 1);

        // 改名视为换源：新账从 0 起，不继承旧来源的代次与序号。
        let renamed = registry
            .register(SourceId::new("ecu-b").expect("合法"))
            .expect("换名是新来源");
        assert_eq!(renamed.epoch(), ConnectionEpoch::UNLINKED);
        assert_eq!(renamed.allocate().expect("一条事件").seq().get(), 0);

        let names: Vec<String> = registry
            .sources()
            .into_iter()
            .map(|source| source.as_str().to_owned())
            .collect();
        assert_eq!(names, vec!["default", "ecu-a", "ecu-b"]);
    }

    #[test]
    fn a_restarted_daemon_is_a_different_instance_on_the_same_source() {
        let source = SourceId::new("ecu-a").expect("合法");
        let first = EventSequencer::new(
            DaemonInstanceId::generate(1_700_000_000_000, 7, 1),
            source.clone(),
        );
        let second = EventSequencer::new(
            DaemonInstanceId::generate(1_700_000_000_500, 8, 2),
            source.clone(),
        );
        first.connect().expect("建链");
        first.allocate().expect("两条");
        first.allocate().expect("两条");
        second.connect().expect("建链");

        let restarted = second.allocate().expect("重启后的第一条");
        assert_eq!(restarted.seq().get(), 0, "重启后序号从 0 重来");
        assert_ne!(
            restarted.instance(),
            first.instance(),
            "只有实例标识能区分重启前后两段流"
        );
        assert_eq!(restarted.source(), &source, "来源不变");
    }

    #[tokio::test]
    async fn queued_frames_keep_their_mapping_and_revision() {
        use openape_cal_core::adapter::fields::{FieldSpec, FieldSpecInput};
        let start = Instant::now();
        let sequencer = EventSequencer::new(
            DaemonInstanceId::new("mapped").expect("实例"),
            SourceId::legacy_default(),
        );
        sequencer.connect().expect("连接");
        let stream = Arc::new(EventStream::new(
            8,
            sequencer.metadata(),
            start,
            TimeOrigin::CaptureStart,
        ));
        let sink = EventSink::new(Arc::clone(&stream), sequencer.clone());
        let mut reader = stream.subscribe();
        let mut epoch = None;
        for (revision, scale) in [(1, 0.5), (2, 2.0)] {
            let field = FieldSpec::new(FieldSpecInput {
                id: "rpm".into(),
                can_id: 123,
                extended: false,
                frame_len: 2,
                start_bit: 0,
                width: 16,
                endian: openape_cal_core::ByteOrder::Little,
                signed: false,
                scale: Some(scale),
                offset: Some(1.0),
                mux_id: None,
                mux_value: None,
            })
            .expect("字段");
            sequencer.publish_fields(
                ConfigRevision::new(revision),
                Arc::new(FieldMap::new(vec![field]).expect("映射")),
            );
            let raw = RawCanFrame::new(123, false, vec![0x34, 0x12], FrameFormat::Unknown);
            assert!(sink.emit(&mut epoch, start, None, EventData::RawCan(raw), None));
        }
        stream.close();
        for (revision, expected) in [(1, 2331.0), (2, 9321.0)] {
            let raw = reader.recv().await.expect("原始帧");
            assert_eq!(raw.event().config_revision().get(), revision);
            let mapped = reader.recv().await.expect("映射值");
            assert_eq!(mapped.event().config_revision().get(), revision);
            let EventData::Signal(signal) = mapped.event().data() else {
                panic!("缺少信号")
            };
            assert_eq!(signal.raw(), Some(4660));
            assert!((signal.physical() - expected).abs() < f64::EPSILON);
        }
    }

    #[tokio::test]
    async fn a_sink_announces_a_discontinuity_when_the_epoch_moves() {
        let start = Instant::now();
        let sequencer = EventSequencer::new(
            DaemonInstanceId::new("instance-e").expect("合法"),
            SourceId::legacy_default(),
        );
        let epoch = sequencer.connect().expect("建链");
        let stream = Arc::new(EventStream::new(
            8,
            sequencer.metadata(),
            start,
            TimeOrigin::CaptureStart,
        ));
        let sink = EventSink::new(Arc::clone(&stream), sequencer.clone());
        let mut reader = stream.subscribe();
        let mut last_epoch = None;
        assert!(sink.emit(&mut last_epoch, start, None, dto(), None));
        assert_eq!(last_epoch, Some(epoch));

        // 泵运行中重连：代次变了，流上先补一条断层缺口。
        let next = sequencer.connect().expect("重连");
        assert!(sink.emit(&mut last_epoch, start, None, dto(), None));
        assert_eq!(last_epoch, Some(next));

        let first = reader.recv().await.expect("第一条").event().clone();
        let gap = reader.recv().await.expect("断层").event().clone();
        let after = reader.recv().await.expect("重连后的数据").event().clone();
        assert_eq!(first.identity().epoch().get(), 1);
        assert_eq!(gap.identity().epoch().get(), 2);
        assert_eq!(gap.data().label(), "gap");
        match gap.data() {
            EventData::Gap(payload) => assert_eq!(payload.reason(), GapReason::Discontinuity),
            other => panic!("应是缺口，实际 {}", other.label()),
        }
        assert_eq!(after.identity().epoch().get(), 2);
        assert_eq!(after.identity().seq().get(), 2, "序号跨重连继续");
    }

    #[tokio::test]
    async fn slow_consumers_are_counted_and_the_stream_stays_in_order() {
        let start = Instant::now();
        let stream = EventStream::new(4, metadata(), start, TimeOrigin::CaptureStart);
        let mut reader = stream.subscribe();
        for seq in 0..10u64 {
            stream.push(
                identity(seq),
                start,
                ConfigRevision::INITIAL,
                None,
                EventData::RawCan(RawCanFrame::new(
                    0x601,
                    false,
                    vec![seq as u8],
                    FrameFormat::Unknown,
                )),
                None,
            );
        }
        let stats = stream.stats();
        assert_eq!(stats.produced, 10);
        assert_eq!(stats.backlog, 4);
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.push(
                reader
                    .recv()
                    .await
                    .expect("缓冲里还有")
                    .event()
                    .identity()
                    .seq()
                    .get(),
            );
        }
        assert_eq!(seen, vec![6, 7, 8, 9], "慢消费者丢掉最旧的一段");
        assert_eq!(reader.take_skipped(), 6);
        assert_eq!(reader.take_skipped(), 0);
        assert_eq!(stream.stats().dropped_slow_consumer, 6);
    }

    #[tokio::test]
    async fn closing_the_stream_ends_readers_after_the_tail() {
        let start = Instant::now();
        let stream = EventStream::new(4, metadata(), start, TimeOrigin::CaptureStart);
        let mut reader = stream.subscribe();
        stream.push(
            identity(0),
            start,
            ConfigRevision::INITIAL,
            None,
            dto(),
            None,
        );
        stream.close();
        assert!(reader.recv().await.is_some(), "尾帧要交出去");
        assert!(reader.recv().await.is_none(), "然后才是结束");
    }

    #[tokio::test]
    async fn queued_events_keep_the_layout_and_revision_of_their_own_moment() {
        // 同号 PID 在重配前后可能换布局、也换有效配置代次。积压里的两条各带
        // 各的那一份，消费时按"当前布局"查会解出别人的信号。
        let start = Instant::now();
        let stream = EventStream::new(8, metadata(), start, TimeOrigin::CaptureStart);
        let mut reader = stream.subscribe();
        let mut first = DaqLayout::default();
        first.insert_odt(0, &[openape_cal_core::ByteLen::TWO]);
        let mut second = DaqLayout::default();
        second.insert_odt(0, &[openape_cal_core::ByteLen::FOUR]);

        stream.push(
            identity(0),
            start,
            ConfigRevision::new(0),
            None,
            EventData::XcpDto(XcpDto::new(0, vec![1, 2, 3, 4])),
            Some(Arc::new(first)),
        );
        stream.push(
            identity(1),
            start,
            ConfigRevision::new(1),
            None,
            EventData::XcpDto(XcpDto::new(0, vec![1, 2, 3, 4])),
            Some(Arc::new(second)),
        );

        let one = reader.recv().await.expect("重配前那条");
        let two = reader.recv().await.expect("重配后那条");
        assert_eq!(one.event().config_revision().get(), 0);
        assert_eq!(two.event().config_revision().get(), 1);
        let decode_len = |record: &EventRecord| match record.event().data() {
            EventData::XcpDto(dto) => record
                .layout()
                .expect("DAT 样本带布局")
                .decode(dto.pid(), dto.payload())
                .expect("布局对得上")
                .first()
                .map(|slice| slice.len()),
            other => panic!("应是 DTO，实际 {}", other.label()),
        };
        assert_eq!(decode_len(&one), Some(2));
        assert_eq!(decode_len(&two), Some(4));
        assert_eq!(stream.stats().backlog, 0);
    }

    #[tokio::test]
    async fn signals_keep_their_source_in_the_id_and_may_have_no_raw_value() {
        let start = Instant::now();
        let stream = EventStream::new(8, metadata(), start, TimeOrigin::CaptureStart);
        let mut reader = stream.subscribe();
        let can = SignalValue::new(
            openape_cal_core::MeasurementKey::can(256, "EngineSpeed").id(),
            Some(0x2710),
            2500.0,
            "rpm".to_owned(),
        );
        let xcp = SignalValue::new(
            openape_cal_core::MeasurementKey::xcp(
                openape_cal_core::Symbol::new("EngineSpeed").expect("符号合法"),
            )
            .id(),
            None,
            2500.0,
            "rpm".to_owned(),
        );
        stream.push(
            identity(0),
            start,
            ConfigRevision::INITIAL,
            None,
            EventData::Signal(can),
            None,
        );
        stream.push(
            identity(1),
            start,
            ConfigRevision::INITIAL,
            None,
            EventData::Signal(xcp),
            None,
        );

        let first = reader.recv().await.expect("CAN 那条");
        let second = reader.recv().await.expect("XCP 那条");
        let ids: Vec<&str> = [first.event(), second.event()]
            .into_iter()
            .map(|event| match event.data() {
                EventData::Signal(value) => value.measurement().as_str(),
                other => panic!("应是信号，实际 {}", other.label()),
            })
            .collect();
        assert_eq!(
            ids,
            vec!["can:00000100:EngineSpeed", "xcp:EngineSpeed"],
            "同名不同来源是两条观测量，不合并"
        );
        match second.event().data() {
            EventData::Signal(value) => {
                assert_eq!(value.raw(), None, "没有原始位时不拿 0 冒充");
                assert!((value.physical() - 2500.0).abs() < 1e-9);
                assert_eq!(value.unit(), "rpm");
            }
            other => panic!("应是信号，实际 {}", other.label()),
        }
    }

    #[test]
    fn a_fresh_instance_id_differs_between_calls() {
        let first = fresh_instance_id();
        let second = fresh_instance_id();
        assert!(!first.as_str().is_empty());
        assert_ne!(first, second, "每次启动都是新实例");
    }
}
