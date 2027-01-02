//! DBC 信号样本的环形缓冲与扇出。
//!
//! 这份流与 XCP 的 [`crate::daq_stream::DaqStream`] 并列，由采集泵用同一个
//! 时间基点驱动。每个样本都携带绑定元数据，其中稳定观测量 ID 由
//! `cal-core` 发放，消费者不需要再解析 DBC 或自行编号。
//!
//! 接入边界：
//! - 采集泵通过 crate 内推入口把已经映射好的信号值写进 [`CanSignalStream`]。
//! - 对外读取信号的消费者使用 [`CanSignalStream::subscribe`]，只看到订阅之后
//!   的样本，不补历史。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use openape_cal_core::MeasurementId;
use tokio::sync::broadcast;

use crate::daq_stream::DEFAULT_CAPACITY;
use crate::dbc_observer::{BoundSignal, BoundSignalId};

/// 一条 CAN 信号样本。
#[derive(Debug, Clone, PartialEq)]
pub struct CanSignalSample {
    signal: Arc<BoundSignal>,
    timestamp_us: u64,
    raw: i64,
    physical: f64,
}

impl CanSignalSample {
    /// 对应的绑定信号元数据。
    pub fn signal(&self) -> &BoundSignal {
        &self.signal
    }

    /// 由 `cal-core` 发放的稳定观测量 ID。
    pub fn measurement_id(&self) -> &MeasurementId {
        self.signal.measurement_id()
    }

    /// 绑定表内的本地编号。它不是跨重启或跨来源的全局观测编号。
    pub fn signal_id(&self) -> BoundSignalId {
        self.signal.id()
    }

    /// 相对采集起点的单调时间戳（微秒），与 DAQ 样本共用同一起点。
    pub fn timestamp_us(&self) -> u64 {
        self.timestamp_us
    }

    /// 符号扩展后的原始位。
    pub fn raw(&self) -> i64 {
        self.raw
    }

    /// 按 DBC 因子与偏移换算出的物理值。
    pub fn physical(&self) -> f64 {
        self.physical
    }
}

/// CAN 信号流的一次统计快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CanSignalStats {
    /// 写进缓冲的信号样本总数。
    pub produced: u64,
    /// 被消费者取走的份数。
    pub delivered: u64,
    /// 因消费者落后被跳过的份数。
    pub dropped_slow_consumer: u64,
    /// 匹配到绑定报文、但因帧长不足被拒的帧数。
    pub rejected: u64,
    /// 当前仍在缓冲里、尚未被取走的样本数。
    pub backlog: usize,
}

#[derive(Debug, Default)]
struct Counters {
    produced: AtomicU64,
    delivered: AtomicU64,
    dropped: AtomicU64,
    rejected: AtomicU64,
}

/// CAN 信号采集侧的出口。
///
/// 不实现 `Clone`，避免读者间接持有发送端而阻止关流。采集泵需要共享时由
/// 调用方持有 `Arc<CanSignalStream>`。
#[derive(Debug)]
pub struct CanSignalStream {
    tx: broadcast::Sender<CanSignalSample>,
    epoch: Instant,
    counters: Arc<Counters>,
}

impl CanSignalStream {
    /// 建一条与 DAQ 样本共用起点的 CAN 信号流。
    ///
    /// `capacity` 为 0 时使用 [`DEFAULT_CAPACITY`]。`epoch` 应从同一次采集的
    /// DAQ 流传入，保证两类样本的时间戳可直接比较。
    pub(crate) fn new(capacity: usize, epoch: Instant) -> Self {
        let capacity = if capacity == 0 {
            DEFAULT_CAPACITY
        } else {
            capacity
        };
        let (tx, _) = broadcast::channel(capacity);
        Self {
            tx,
            epoch,
            counters: Arc::new(Counters::default()),
        }
    }

    /// 新开一个消费者。只看到订阅之后的样本，不补历史。
    pub fn subscribe(&self) -> CanSignalReader {
        CanSignalReader {
            skipped: 0,
            rx: self.tx.subscribe(),
            counters: Arc::clone(&self.counters),
        }
    }

    /// 取一份统计。
    pub fn stats(&self) -> CanSignalStats {
        CanSignalStats {
            produced: self.counters.produced.load(Ordering::Relaxed),
            delivered: self.counters.delivered.load(Ordering::Relaxed),
            dropped_slow_consumer: self.counters.dropped.load(Ordering::Relaxed),
            rejected: self.counters.rejected.load(Ordering::Relaxed),
            backlog: self.tx.len(),
        }
    }

    /// 按帧时间戳推入一条已经映射的信号样本。
    ///
    /// 时间戳早于采集起点时按 0 计。本方法不阻塞，缓冲满时只覆盖慢消费者
    /// 尚未取走的最旧样本。
    pub(crate) fn push_at(
        &self,
        signal: Arc<BoundSignal>,
        raw: i64,
        physical: f64,
        at: Instant,
    ) -> bool {
        let sample = CanSignalSample {
            signal,
            timestamp_us: u64::try_from(at.saturating_duration_since(self.epoch).as_micros())
                .unwrap_or(u64::MAX),
            raw,
            physical,
        };
        self.counters.produced.fetch_add(1, Ordering::Relaxed);
        self.tx.send(sample).is_ok()
    }

    /// 记一帧已匹配绑定报文、但无法产出信号的拒绝帧。
    pub(crate) fn record_rejected(&self) {
        self.counters.rejected.fetch_add(1, Ordering::Relaxed);
    }
}

/// 一个 CAN 信号消费者的取数端。丢弃即退订。
#[derive(Debug)]
pub struct CanSignalReader {
    skipped: u64,
    rx: broadcast::Receiver<CanSignalSample>,
    counters: Arc<Counters>,
}

impl CanSignalReader {
    /// 取走本读者已观察到的覆盖数，清零且不影响其他读者。
    pub fn take_skipped(&mut self) -> u64 {
        std::mem::take(&mut self.skipped)
    }

    /// 取一条样本；落后超过缓冲容量时跳过最旧样本并记入丢帧。
    pub async fn recv(&mut self) -> Option<CanSignalSample> {
        loop {
            match self.rx.recv().await {
                Ok(sample) => {
                    self.counters.delivered.fetch_add(1, Ordering::Relaxed);
                    return Some(sample);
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use openape_bus::{CanFrame, CanId};
    use openape_format_dbc::load_str;

    use crate::dbc_observer::{DbcBinding, SignalSelector};

    use super::*;

    const TEXT: &str = r#"
BO_ 256 EngineData: 8 ECU
 SG_ EngineSpeed : 0|16@1+ (0.25,0) [0|16383.75] "rpm" TESTER
"#;

    fn bound_signal() -> Arc<BoundSignal> {
        let database = load_str(TEXT).expect("夹具必须能解析");
        let binding = DbcBinding::select(
            &database,
            &[SignalSelector::new("EngineData", "EngineSpeed")],
        )
        .expect("信号在");
        let frame = CanFrame::new(
            CanId::standard(256).expect("合法标准帧"),
            [0x10, 0x27, 0, 0, 0, 0, 0, 0],
        )
        .expect("8 字节合法");
        let mapped = binding
            .decode_frame(&frame)
            .expect("帧长够")
            .expect("报文已绑定");
        mapped.first().expect("至少映射一个信号").signal_arc()
    }

    #[tokio::test]
    async fn mapped_signal_reaches_subscriber_with_stable_id_and_timestamp() {
        let epoch = Instant::now();
        let stream = CanSignalStream::new(8, epoch);
        let mut reader = stream.subscribe();
        let signal = bound_signal();

        assert!(stream.push_at(
            Arc::clone(&signal),
            0x2710,
            2500.0,
            epoch + Duration::from_millis(25),
        ));

        let sample = reader.recv().await.expect("刚推过");
        assert_eq!(sample.signal_id().get(), 0);
        assert_eq!(sample.measurement_id().as_str(), "can:00000100:EngineSpeed");
        assert_eq!(sample.signal().signal_name(), "EngineSpeed");
        assert_eq!(sample.raw(), 0x2710);
        assert!((sample.physical() - 2500.0).abs() < 1e-9);
        assert!(
            sample.timestamp_us() >= 25_000,
            "实为 {}",
            sample.timestamp_us()
        );

        let stats = stream.stats();
        assert_eq!(stats.produced, 1);
        assert_eq!(stats.delivered, 1);
        assert_eq!(stats.backlog, 0);
    }

    #[tokio::test]
    async fn every_consumer_sees_the_same_sample() {
        let epoch = Instant::now();
        let stream = CanSignalStream::new(8, epoch);
        let mut first = stream.subscribe();
        let mut second = stream.subscribe();
        let signal = bound_signal();

        assert!(stream.push_at(signal, 7, 1.75, epoch));
        let a = first.recv().await.expect("有数据");
        let b = second.recv().await.expect("有数据");
        assert_eq!(a, b);
        assert_eq!(stream.stats().delivered, 2, "每个消费者各计一次");
    }

    #[tokio::test]
    async fn a_slow_consumer_keeps_newest_and_counts_every_skipped_sample() {
        let epoch = Instant::now();
        let stream = CanSignalStream::new(4, epoch);
        let mut reader = stream.subscribe();
        let signal = bound_signal();
        for value in 0..10 {
            assert!(stream.push_at(Arc::clone(&signal), value, value as f64, epoch));
        }

        let full = stream.stats();
        assert_eq!(full.backlog, 4);
        assert_eq!(
            full.dropped_slow_consumer, 0,
            "消费者还没取数时，丢弃数尚未被观测"
        );

        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.push(reader.recv().await.expect("缓冲里还有").raw());
        }
        assert_eq!(seen, vec![6, 7, 8, 9]);

        let drained = stream.stats();
        assert_eq!(drained.produced, 10);
        assert_eq!(drained.delivered, 4);
        assert_eq!(drained.dropped_slow_consumer, 6);
        assert_eq!(drained.backlog, 0);
        assert_eq!(reader.take_skipped(), 6);
        assert_eq!(reader.take_skipped(), 0);
    }

    #[tokio::test]
    async fn fast_and_slow_readers_keep_independent_skipped_counts() {
        let epoch = Instant::now();
        let stream = CanSignalStream::new(4, epoch);
        let mut fast = stream.subscribe();
        let mut slow = stream.subscribe();
        let signal = bound_signal();

        for value in 0..10 {
            assert!(stream.push_at(Arc::clone(&signal), value, value as f64, epoch,));
            let sample = fast.recv().await.expect("快读者持续取数");
            assert_eq!(sample.raw(), value);
        }
        assert_eq!(fast.take_skipped(), 0);

        let mut slow_seen = Vec::new();
        for _ in 0..4 {
            slow_seen.push(slow.recv().await.expect("慢读者取最新一段").raw());
        }
        assert_eq!(slow_seen, vec![6, 7, 8, 9]);
        assert_eq!(slow.take_skipped(), 6);
        assert_eq!(slow.take_skipped(), 0);
        assert_eq!(fast.take_skipped(), 0);
        assert_eq!(stream.stats().dropped_slow_consumer, 6);
        assert_eq!(stream.stats().backlog, 0);
    }

    #[tokio::test]
    async fn cancelling_a_lagging_reader_keeps_fast_reader_skipped_independent() {
        let epoch = Instant::now();
        let stream = CanSignalStream::new(4, epoch);
        let mut fast = stream.subscribe();
        let slow = stream.subscribe();
        let signal = bound_signal();

        for value in 0..10 {
            assert!(stream.push_at(Arc::clone(&signal), value, value as f64, epoch,));
            let sample = fast.recv().await.expect("快读者持续取数");
            assert_eq!(sample.raw(), value);
        }
        assert_eq!(fast.take_skipped(), 0);
        assert_eq!(stream.stats().dropped_slow_consumer, 0);

        let (lagged_tx, lagged_rx) = tokio::sync::oneshot::channel();
        let slow_task = tokio::spawn(async move {
            let mut slow = slow;
            let first = slow.recv().await.expect("慢读者仍能拿到最新一段");
            assert_eq!(first.raw(), 6);
            let _ = lagged_tx.send(());
            std::future::pending::<()>().await;
        });
        lagged_rx.await.expect("慢读者应观察到 lag");
        assert_eq!(stream.stats().dropped_slow_consumer, 6);

        slow_task.abort();
        assert!(
            slow_task
                .await
                .expect_err("慢读者任务必须被取消")
                .is_cancelled(),
            "abort 后任务应处于取消状态"
        );
        assert_eq!(fast.take_skipped(), 0, "取消慢读者不得污染快读者计数");

        for value in 10..12 {
            assert!(stream.push_at(Arc::clone(&signal), value, value as f64, epoch,));
            let sample = fast.recv().await.expect("取消后快读者仍可用");
            assert_eq!(sample.raw(), value);
        }
        let stats = stream.stats();
        assert_eq!(stats.produced, 12);
        assert_eq!(stats.dropped_slow_consumer, 6);
        assert_eq!(stats.backlog, 0, "取消后未读占用应释放");
        assert_eq!(fast.take_skipped(), 0);
    }

    #[test]
    fn pushing_without_consumers_counts_as_produced_not_dropped() {
        let epoch = Instant::now();
        let stream = CanSignalStream::new(4, epoch);
        let signal = bound_signal();
        for value in 0..10 {
            assert!(!stream.push_at(Arc::clone(&signal), value, value as f64, epoch));
        }
        let stats = stream.stats();
        assert_eq!(stats.produced, 10);
        assert_eq!(stats.delivered, 0);
        assert_eq!(stats.dropped_slow_consumer, 0);
    }

    #[test]
    fn rejected_frames_are_counted_apart_from_produced() {
        let stream = CanSignalStream::new(4, Instant::now());
        stream.record_rejected();
        stream.record_rejected();
        let stats = stream.stats();
        assert_eq!(stats.rejected, 2);
        assert_eq!(stats.produced, 0);
    }

    #[tokio::test]
    async fn dropping_the_stream_closes_readers() {
        let stream = CanSignalStream::new(4, Instant::now());
        let mut reader = stream.subscribe();
        drop(stream);
        assert!(reader.recv().await.is_none(), "采集侧没了就该结束");
    }

    #[tokio::test(start_paused = true)]
    async fn zero_uses_default_but_one_retains_only_the_last_signal() {
        let epoch = Instant::now();
        let signal = bound_signal();
        for (capacity, retained) in [(0, DEFAULT_CAPACITY), (1, 1)] {
            let stream = CanSignalStream::new(capacity, epoch);
            let mut reader = stream.subscribe();
            for n in 0..=DEFAULT_CAPACITY {
                assert!(stream.push_at(
                    signal.clone(),
                    n as i64,
                    n as f64 * 0.25,
                    epoch + Duration::from_micros(n as u64)
                ));
            }
            let lost = DEFAULT_CAPACITY + 1 - retained;
            assert_eq!(stream.stats().backlog, retained);
            for n in lost..=DEFAULT_CAPACITY {
                let got = tokio::time::timeout(Duration::from_secs(1), reader.recv())
                    .await
                    .expect("读者不可挂起")
                    .expect("队列有信号");
                assert_eq!((got.raw(), got.timestamp_us()), (n as i64, n as u64));
            }
            assert_eq!(reader.take_skipped(), lost as u64);
            assert_eq!(stream.stats().dropped_slow_consumer, lost as u64);
            assert_eq!(stream.stats().delivered, retained as u64);
        }
    }
}
