//! DAQ 样本的环形缓冲与扇出：采集侧推一条，多个消费者各取一条。
//!
//! 缓冲是环形队列，满时丢最旧。这不是省事而是选择——实时曲线要的是"现在
//! 的值"，卡住的消费者拿三秒前的数据只会让画面更假。但丢掉的量必须可见：
//! 慢消费者若只表现为"曲线不动"，排查方向会指向总线，而实际原因在消费者。
//!
//! 四个计数互不替代：
//!
//! - `produced`：写进缓冲的样本数
//! - `delivered`：被消费者取走的份数（两个消费者时每条样本计两次）
//! - `dropped_slow_consumer`：因消费者落后被跳过的份数
//! - `rejected`：到了但没进缓冲的帧数——档案不符或头长不足。配错
//!   `--dto-header` 时它会一直涨而 `produced` 不动，这就是"配错了"的信号
//!
//! 与 [`openape_diag::Metrics::record_dropped_frames`] 是两个口径：那是帧
//! 没到总线侧就丢了，这里是帧到了但没人及时取。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use openape_diag::Metrics;
use openape_xcp::DaqLayout;

// 不能在消费时查询当前布局，队列内可能同时存在重配前后的同号 PID。
type Packet = (DaqSample, Option<Arc<DaqLayout>>);
use tokio::sync::{broadcast, watch};

/// 默认容量（样本数）。20 帧/秒下约 50 秒，够 UI 断线重连一次。
pub const DEFAULT_CAPACITY: usize = 1024;

/// 一条 DAQ 样本：一帧 DTO 的载荷，按 ODT 编号归属。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaqSample {
    /// 绝对 ODT 编号。消费者用它查 [`openape_xcp::DaqLayout`] 切出各信号。
    pub pid: u8,
    /// 相对采集起点的单调时间戳（微秒）。不取墙钟，避免校时跳变把曲线拧断。
    pub timestamp_us: u64,
    /// DTO 载荷，不含帧首的 ODT 编号字节。
    pub payload: Vec<u8>,
}

/// 一次统计快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DaqStats {
    /// 写进缓冲的样本总数。
    pub produced: u64,
    /// 被消费者取走的份数。
    pub delivered: u64,
    /// 因消费者落后被跳过的份数。
    pub dropped_slow_consumer: u64,
    /// 到了总线但没进缓冲的帧数：DTO 头与所用档案不符，或帧短于档案声明
    /// 的头长。配错档案时它会一直涨而 [`Self::produced`] 不动。
    pub rejected: u64,
    /// 当前仍在缓冲里、尚未被取走的样本数——这就是背压的可观测量。
    pub backlog: usize,
}

/// 采集侧的出口。
///
/// 不实现 `Clone`：持有它的那一处关掉，消费者就该收到结束信号。要分发给多
/// 个写入方，由调用方套 `Arc<DaqStream>`，别在这里隐式共享发送端。
#[derive(Debug)]
pub struct DaqStream {
    tx: broadcast::Sender<Packet>,
    pub(crate) epoch: Instant,
    counters: Arc<Counters>,
    metrics: Option<Arc<Metrics>>,
    closed: Arc<AtomicBool>,
    closed_tx: watch::Sender<bool>,
}

/// 三个计数。消费者也要用，所以单独成块——让读者只拿到计数，不拿到发送端，
/// 否则读者自己就把流维持活着，采集侧关不干净。
#[derive(Debug, Default)]
struct Counters {
    produced: AtomicU64,
    delivered: AtomicU64,
    dropped: AtomicU64,
    rejected: AtomicU64,
}

impl DaqStream {
    /// 将同一进程的单调时刻换算到采集时间轴，与 CAN、DAQ 样本共用起点。
    pub fn time_us_at(&self, at: Instant) -> Option<u64> {
        u64::try_from(at.checked_duration_since(self.epoch)?.as_micros()).ok()
    }

    /// 建一条流。`capacity` 为 0 时用 [`DEFAULT_CAPACITY`]。
    pub fn new(capacity: usize) -> Self {
        Self::build(capacity, None)
    }

    /// 建一条流，并让每次推入顺带更新指标出口。
    ///
    /// 由本类型记 `daq_frames` 而不是让采集侧另外记一笔：一帧 DTO 进缓冲就是
    /// 一条样本，两处都记会把这个数翻倍。
    pub fn with_metrics(capacity: usize, metrics: Arc<Metrics>) -> Self {
        Self::build(capacity, Some(metrics))
    }

    fn build(capacity: usize, metrics: Option<Arc<Metrics>>) -> Self {
        let capacity = if capacity == 0 {
            DEFAULT_CAPACITY
        } else {
            capacity
        };
        let (tx, _) = broadcast::channel(capacity);
        let (closed_tx, _) = watch::channel(false);
        Self {
            tx,
            epoch: Instant::now(),
            counters: Arc::new(Counters::default()),
            metrics,
            closed: Arc::new(AtomicBool::new(false)),
            closed_tx,
        }
    }

    /// 推入一条样本，时间戳取当前时刻。
    ///
    /// 返回是否有消费者接走；`false` 只表示当下无人订阅，不是错误。
    pub fn push(&self, pid: u8, payload: Vec<u8>) -> bool {
        self.push_at(pid, Instant::now(), payload)
    }

    /// 带帧时间戳推入。时间戳早于本流起点时按 0 计，不倒推出负值。
    ///
    /// 本方法不阻塞：缓冲满时丢最旧，慢消费者只丢自己那份，不回压采集侧。
    pub fn push_at(&self, pid: u8, at: Instant, payload: Vec<u8>) -> bool {
        self.push_packet(pid, at, payload, None)
    }

    pub(crate) fn push_packet(
        &self,
        pid: u8,
        at: Instant,
        payload: Vec<u8>,
        layout: Option<Arc<DaqLayout>>,
    ) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        let sample = DaqSample {
            pid,
            timestamp_us: u64::try_from(at.saturating_duration_since(self.epoch).as_micros())
                .unwrap_or(u64::MAX),
            payload,
        };
        self.counters.produced.fetch_add(1, Ordering::Relaxed);
        let taken = self.tx.send((sample, layout)).is_ok();
        if let Some(metrics) = self.metrics.as_ref() {
            metrics.record_daq_frames_at(1, at);
            metrics.set_queue_depth(self.tx.len() as u64);
        }
        taken
    }

    /// 新开一个消费者。只看到订阅之后的样本，不补历史。
    pub fn subscribe(&self) -> DaqStreamReader {
        DaqStreamReader {
            skipped: 0,
            rx: self.tx.subscribe(),
            counters: Arc::clone(&self.counters),
            closed: Arc::clone(&self.closed),
            closed_rx: self.closed_tx.subscribe(),
        }
    }

    /// 永久关闭本流；已有和后续订阅者都收到流结束。
    pub(crate) fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.closed_tx.send_replace(true);
    }

    /// 记一帧被拒：到了总线，但按当前档案解不成 DTO。
    ///
    /// 由采集侧调用。单独成方法而不是塞进 [`Self::push_at`]：这是"没成为
    /// 样本"的帧，混进产出计数会让 `produced == 0 但曲线在动` 这种矛盾
    /// 永远查不出来。
    pub fn record_rejected(&self) {
        self.counters.rejected.fetch_add(1, Ordering::Relaxed);
    }

    /// 取一份统计。
    pub fn stats(&self) -> DaqStats {
        DaqStats {
            produced: self.counters.produced.load(Ordering::Relaxed),
            delivered: self.counters.delivered.load(Ordering::Relaxed),
            dropped_slow_consumer: self.counters.dropped.load(Ordering::Relaxed),
            rejected: self.counters.rejected.load(Ordering::Relaxed),
            backlog: self.tx.len(),
        }
    }
}

/// 一个消费者的取数端。丢弃即退订。
#[derive(Debug)]
pub struct DaqStreamReader {
    skipped: u64,
    rx: broadcast::Receiver<Packet>,
    counters: Arc<Counters>,
    closed: Arc<AtomicBool>,
    closed_rx: watch::Receiver<bool>,
}

impl DaqStreamReader {
    /// 取走本读者已观察到的覆盖数，清零且不影响其他读者。
    pub fn take_skipped(&mut self) -> u64 {
        std::mem::take(&mut self.skipped)
    }

    /// 取一条样本。
    ///
    /// 落后超过缓冲容量时跳过被覆盖的最旧样本、记入丢帧，然后返回最新可取的
    /// 一条——跳过是静默的，但计数不静默。采集侧已全部关闭时返回 `None`。
    pub async fn recv(&mut self) -> Option<DaqSample> {
        self.recv_with_layout().await.map(|(sample, _)| sample)
    }

    /// 返回样本与其采集时的不可变布局。手工推入的样本没有布局。
    pub async fn recv_with_layout(&mut self) -> Option<Packet> {
        loop {
            // 回放 EOF 可能紧跟最后一帧。先交付队列中的尾帧，再报告结束。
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
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn queued_samples_retain_their_layout_after_pid_reuse() {
        let stream = DaqStream::new(4);
        let mut reader = stream.subscribe();
        for len in [
            openape_cal_core::ByteLen::TWO,
            openape_cal_core::ByteLen::FOUR,
        ] {
            let mut layout = DaqLayout::default();
            layout.insert_odt(0, &[len]);
            assert!(stream.push_packet(0, Instant::now(), vec![1; 4], Some(Arc::new(layout))));
        }
        for n in [2, 4] {
            let (sample, layout) = reader.recv_with_layout().await.unwrap();
            let map = layout.unwrap();
            assert_eq!(map.address(0, 0), None);
            assert_eq!(map.decode(0, &sample.payload).unwrap()[0].len(), n);
        }
    }

    #[test]
    fn rejected_frames_are_counted_apart_from_produced() {
        let stream = DaqStream::new(4);
        stream.record_rejected();
        stream.record_rejected();
        let stats = stream.stats();
        assert_eq!(stats.rejected, 2);
        assert_eq!(stats.produced, 0, "被拒的帧不算产出");
        assert_eq!(stats.dropped_slow_consumer, 0, "也不是慢消费者丢的");
    }

    #[tokio::test]
    async fn a_pushed_sample_comes_back_unchanged() {
        let stream = DaqStream::new(8);
        let mut reader = stream.subscribe();
        assert!(stream.push(3, vec![0xAA, 0xBB]), "有订阅者");
        let sample = reader.recv().await.expect("刚推过");
        assert_eq!(sample.pid, 3);
        assert_eq!(sample.payload, vec![0xAA, 0xBB]);
        assert_eq!(stream.stats().delivered, 1);
    }

    #[tokio::test]
    async fn a_slow_consumer_keeps_the_newest_and_counts_the_skipped() {
        let stream = DaqStream::new(4);
        let mut reader = stream.subscribe();
        for n in 0..10u8 {
            stream.push(0, vec![n]);
        }
        // 容量 4：前 6 条被挤出，留下第 6..10 条
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.push(reader.recv().await.expect("缓冲里还有").payload[0]);
        }
        assert_eq!(seen, vec![6, 7, 8, 9]);
        let stats = stream.stats();
        assert_eq!(stats.dropped_slow_consumer, 6);
        assert_eq!(stats.delivered, 4);
        assert_eq!(stats.produced, 10);
        assert_eq!(reader.take_skipped(), 6);
        assert_eq!(reader.take_skipped(), 0);
    }

    #[tokio::test]
    async fn a_full_ring_accounts_for_every_lost_sample() {
        const CAPACITY: usize = 4;
        const PUSHED: u8 = 10;

        let stream = DaqStream::new(CAPACITY);
        let mut reader = stream.subscribe();
        for n in 0..PUSHED {
            stream.push(0, vec![n]);
        }

        let full = stream.stats();
        assert_eq!(full.backlog, CAPACITY, "队列满后长度封顶");
        assert_eq!(
            full.dropped_slow_consumer, 0,
            "消费者还没取数时，丢弃数尚未被观测"
        );

        for expected in PUSHED - CAPACITY as u8..PUSHED {
            let sample = reader.recv().await.expect("缓冲里还留着最新样本");
            assert_eq!(sample.payload, vec![expected]);
            assert_ring_accounting(stream.stats());
            if expected == PUSHED - CAPACITY as u8 {
                let after_lag = stream.stats();
                assert_eq!(
                    after_lag.dropped_slow_consumer,
                    u64::from(PUSHED - CAPACITY as u8),
                    "首次取数时要把被覆盖的份数一次记账"
                );
                assert_eq!(after_lag.backlog, CAPACITY - 1);
            }
        }

        let drained = stream.stats();
        assert_eq!(drained.backlog, 0);
        assert_eq!(drained.delivered, CAPACITY as u64);
        assert_eq!(
            drained.dropped_slow_consumer,
            u64::from(PUSHED - CAPACITY as u8),
            "丢弃计数要等于实际没取到的份数"
        );
        assert_eq!(
            drained.dropped_slow_consumer,
            drained.produced - drained.delivered
        );
        assert_ring_accounting(drained);
    }

    fn assert_ring_accounting(stats: DaqStats) {
        let backlog = u64::try_from(stats.backlog).expect("测试容量远小于 u64");
        assert_eq!(
            stats.produced,
            stats.delivered + stats.dropped_slow_consumer + backlog,
            "产出必须等于已取走 + 已丢弃 + 仍在缓冲：{stats:?}"
        );
    }

    #[test]
    fn pushing_without_consumers_neither_blocks_nor_counts_as_drop() {
        let stream = DaqStream::new(4);
        for n in 0..1000u32 {
            assert!(!stream.push(0, vec![n as u8]), "没人订阅");
        }
        let stats = stream.stats();
        assert_eq!(stats.produced, 1000);
        assert_eq!(stats.delivered, 0);
        assert_eq!(stats.dropped_slow_consumer, 0, "没人订阅不算慢消费者");
    }

    #[tokio::test]
    async fn every_consumer_sees_the_same_sample() {
        let stream = DaqStream::new(8);
        let mut first = stream.subscribe();
        let mut second = stream.subscribe();
        stream.push(5, vec![0x11]);
        let a = first.recv().await.expect("有数据");
        let b = second.recv().await.expect("有数据");
        assert_eq!(a, b);
        assert_eq!(stream.stats().delivered, 2, "一份样本按消费者各计一次");
    }

    #[tokio::test]
    async fn dropping_the_stream_closes_readers() {
        let stream = DaqStream::new(4);
        let mut reader = stream.subscribe();
        drop(stream);
        assert!(reader.recv().await.is_none(), "采集侧没了就该结束");
    }

    #[tokio::test]
    async fn closing_drains_already_published_samples() {
        let stream = DaqStream::new(4);
        let mut reader = stream.subscribe();
        assert!(stream.push(1, vec![2]));
        stream.close();
        assert_eq!(reader.recv().await.expect("尾帧").payload, [2]);
        assert!(reader.recv().await.is_none());
    }

    #[tokio::test]
    async fn explicitly_closing_a_stream_wakes_existing_and_future_readers() {
        let stream = DaqStream::new(4);
        let mut existing = stream.subscribe();
        stream.close();

        let ended = tokio::time::timeout(Duration::from_millis(100), existing.recv())
            .await
            .expect("关闭必须主动唤醒订阅者");
        assert!(ended.is_none());
        assert!(
            stream.subscribe().recv().await.is_none(),
            "新订阅也立即结束"
        );
        assert!(!stream.push(0, vec![1]), "关闭后不能再产出样本");
        assert_eq!(stream.stats().produced, 0);
    }

    #[tokio::test]
    async fn timestamps_are_relative_to_the_stream_start() {
        let stream = DaqStream::new(4);
        let mut reader = stream.subscribe();
        stream.push_at(1, Instant::now() + Duration::from_millis(25), vec![7]);
        let sample = reader.recv().await.expect("有数据");
        assert!(sample.timestamp_us >= 25_000, "{}", sample.timestamp_us);
    }

    #[tokio::test]
    async fn backlog_shows_how_far_a_consumer_fell_behind() {
        let stream = DaqStream::new(8);
        let _reader = stream.subscribe();
        for n in 0..3u8 {
            stream.push(n, vec![n]);
        }
        assert_eq!(stream.stats().backlog, 3);
    }

    #[tokio::test]
    async fn zero_capacity_falls_back_to_the_default() {
        let stream = DaqStream::new(0);
        let mut reader = stream.subscribe();
        for _ in 0..=DEFAULT_CAPACITY {
            stream.push(0, vec![0]);
        }
        let _ = reader.recv().await.expect("有数据");
        assert_eq!(stream.stats().dropped_slow_consumer, 1, "只挤出最早一条");
    }

    #[test]
    fn pushes_feed_the_diag_metrics_without_touching_the_bus_drop_count() {
        let metrics = Arc::new(Metrics::new());
        let stream = DaqStream::with_metrics(4, Arc::clone(&metrics));
        stream.push(0, vec![1, 2]);
        let snapshot = metrics.snapshot();
        assert_eq!(snapshot.daq_frames_total, 1);
        assert_eq!(
            snapshot.dropped_frames_total, 0,
            "消费者丢帧不混进总线丢帧口径"
        );
    }

    fn sample_payload(n: usize) -> Vec<u8> {
        (n as u64).to_le_bytes().to_vec()
    }

    fn sample_number(sample: &DaqSample) -> usize {
        usize::try_from(u64::from_le_bytes(
            sample
                .payload
                .as_slice()
                .try_into()
                .expect("测试载荷固定为 8 字节"),
        ))
        .expect("测试序号在 usize 内")
    }

    fn effective_capacity(configured: usize) -> usize {
        if configured == 0 {
            DEFAULT_CAPACITY
        } else {
            configured
        }
    }

    #[tokio::test]
    async fn single_reader_delivery_balances_at_capacity_one_two_and_default() {
        for configured in [1, 2, 0] {
            let capacity = effective_capacity(configured);
            let total = capacity + 4;
            let stream = DaqStream::new(configured);
            let mut reader = stream.subscribe();

            for n in 0..total {
                assert!(stream.push(0, sample_payload(n)));
            }
            let full = stream.stats();
            assert_eq!(full.backlog, capacity, "缓冲必须恰好封顶");
            assert_eq!(full.dropped_slow_consumer, 0, "消费者取数前丢弃尚未被观察");
            assert_eq!(full.produced, total as u64);

            let first = reader.recv().await.expect("最新一段的最旧一条");
            assert_eq!(sample_number(&first), total - capacity);
            assert_eq!(
                stream.stats().dropped_slow_consumer,
                (total - capacity) as u64,
                "首次取数时一次记清被覆盖的份数"
            );
            assert_ring_accounting(stream.stats());

            for _ in 1..capacity {
                let _ = reader.recv().await.expect("缓冲里还有");
                assert_ring_accounting(stream.stats());
            }

            let drained = stream.stats();
            assert_eq!(drained.produced, total as u64);
            assert_eq!(drained.delivered, capacity as u64);
            assert_eq!(drained.dropped_slow_consumer, (total - capacity) as u64);
            assert_eq!(drained.backlog, 0, "排空后背压额度归零");
            assert_eq!(
                drained.dropped_slow_consumer,
                drained.produced - drained.delivered
            );
            assert_ring_accounting(drained);
        }
    }

    #[tokio::test]
    async fn fast_and_slow_readers_reconcile_for_capacity_one_two_and_default() {
        for configured in [1, 2, 0, DEFAULT_CAPACITY] {
            let capacity = effective_capacity(configured);
            let total = capacity + 5;
            let stream = DaqStream::new(configured);
            let mut fast_a = stream.subscribe();
            let mut fast_b = stream.subscribe();
            let mut slow = stream.subscribe();

            for n in 0..total {
                assert!(stream.push(0, sample_payload(n)), "有读者时应接走");
                for fast in [&mut fast_a, &mut fast_b] {
                    let sample = fast.recv().await.expect("快读者逐条取");
                    assert_eq!(sample.pid, 0);
                    assert_eq!(
                        sample_number(&sample),
                        n,
                        "快读者不能漏样或错序: configured={configured}"
                    );
                }
                assert!(
                    stream.stats().backlog <= capacity,
                    "背压队列不能越过配置容量: configured={configured}"
                );
            }

            let full = stream.stats();
            assert_eq!(full.produced, total as u64);
            assert_eq!(
                full.delivered,
                (2 * total) as u64,
                "只有两个快读者交付，慢读者尚未取数"
            );
            assert_eq!(full.dropped_slow_consumer, 0, "慢读者未取数前不结算丢弃");
            assert_eq!(full.backlog, capacity, "慢读者未读时缓冲恰好占满");
            assert_eq!(full.rejected, 0);

            let mut slow_seen = Vec::with_capacity(capacity);
            for _ in 0..capacity {
                let sample = slow.recv().await.expect("慢读者仍能拿到最新一段");
                slow_seen.push(sample_number(&sample));
            }
            assert_eq!(
                slow_seen,
                (total - capacity..total).collect::<Vec<_>>(),
                "慢读者只保留最新一段: configured={configured}"
            );

            let drained = stream.stats();
            assert_eq!(drained.produced, total as u64);
            assert_eq!(
                drained.delivered,
                (2 * total + capacity) as u64,
                "两个快读者各取全量，慢读者取最新一段"
            );
            assert_eq!(
                drained.dropped_slow_consumer,
                (total - capacity) as u64,
                "慢读者被覆盖的份数一次记账"
            );
            assert_eq!(
                drained.delivered + drained.dropped_slow_consumer,
                3 * total as u64,
                "三名全程读者把每条样本各自结算为交付或丢弃"
            );
            assert_eq!(drained.backlog, 0, "排空后背压额度归零");
            assert_eq!(fast_a.take_skipped(), 0);
            assert_eq!(fast_b.take_skipped(), 0);
            assert_eq!(slow.take_skipped(), (total - capacity) as u64);
            assert_eq!(slow.take_skipped(), 0);
        }
    }

    #[tokio::test]
    async fn cancelling_a_slow_reader_returns_backpressure_quota_without_touching_fast_reader() {
        for configured in [1, 2, 0] {
            let capacity = effective_capacity(configured);
            let total = capacity + 4;
            let stream = DaqStream::new(configured);
            let mut fast = stream.subscribe();
            let slow = stream.subscribe();

            for n in 0..total {
                assert!(stream.push(0, sample_payload(n)));
                let sample = fast.recv().await.expect("快读者持续取数");
                assert_eq!(sample_number(&sample), n);
            }
            let full = stream.stats();
            assert_eq!(full.delivered, total as u64);
            assert_eq!(full.dropped_slow_consumer, 0);
            assert_eq!(full.backlog, capacity);

            drop(slow);
            let cancelled = stream.stats();
            assert_eq!(
                cancelled.backlog, 0,
                "取消慢读者后未读占用立即释放: configured={configured}"
            );
            assert_eq!(cancelled.delivered, total as u64, "取消不追加交付");
            assert_eq!(cancelled.dropped_slow_consumer, 0, "未观察到丢弃就不记丢");

            for n in total..total + 3 {
                assert!(stream.push(0, sample_payload(n)));
                let sample = fast.recv().await.expect("快读者不受取消影响");
                assert_eq!(sample_number(&sample), n);
                assert_eq!(stream.stats().backlog, 0, "仅剩快读者时不再积压");
            }
            let drained = stream.stats();
            assert_eq!(drained.produced, (total + 3) as u64);
            assert_eq!(drained.delivered, (total + 3) as u64);
            assert_eq!(drained.dropped_slow_consumer, 0);
            assert_eq!(drained.backlog, 0, "背压额度保持归零");
        }
    }

    #[tokio::test]
    async fn aborting_a_blocked_reader_task_releases_its_subscription() {
        let stream = DaqStream::new(2);
        let mut fast = stream.subscribe();
        let mut blocked = stream.subscribe();
        let (started, ready) = tokio::sync::oneshot::channel();
        let waiting = tokio::spawn(async move {
            let _ = started.send(());
            blocked.recv().await
        });
        ready.await.expect("读者任务已启动");
        waiting.abort();
        assert!(
            waiting
                .await
                .expect_err("读者任务必须被取消")
                .is_cancelled(),
            "abort 后任务应处于取消状态"
        );

        for n in 0..5 {
            assert!(stream.push(0, sample_payload(n)), "快读者仍在");
            let sample = fast.recv().await.expect("快读者仍可用");
            assert_eq!(sample_number(&sample), n);
            assert_eq!(stream.stats().backlog, 0, "取消的读者不留未读占用");
        }
        let stats = stream.stats();
        assert_eq!(stats.produced, 5);
        assert_eq!(stats.delivered, 5, "被取消的任务没有交付");
        assert_eq!(stats.dropped_slow_consumer, 0);
        assert_eq!(stats.backlog, 0, "取消后额度归零且无残留");
    }

    #[tokio::test]
    async fn cancelling_a_lagging_reader_keeps_fast_reader_skipped_independent() {
        let stream = DaqStream::new(4);
        let mut fast = stream.subscribe();
        let slow = stream.subscribe();
        for n in 0..10 {
            assert!(stream.push(0, sample_payload(n)));
            let sample = fast.recv().await.expect("快读者持续取数");
            assert_eq!(sample_number(&sample), n);
        }
        assert_eq!(fast.take_skipped(), 0);
        assert_eq!(stream.stats().dropped_slow_consumer, 0);

        let (lagged_tx, lagged_rx) = tokio::sync::oneshot::channel();
        let slow_task = tokio::spawn(async move {
            let mut slow = slow;
            let first = slow.recv().await.expect("慢读者仍能拿到最新一段");
            assert_eq!(sample_number(&first), 6);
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

        for n in 10..12 {
            assert!(stream.push(0, sample_payload(n)));
            let sample = fast.recv().await.expect("取消后快读者仍可用");
            assert_eq!(sample_number(&sample), n);
        }
        let stats = stream.stats();
        assert_eq!(stats.produced, 12);
        assert_eq!(stats.dropped_slow_consumer, 6);
        assert_eq!(stats.backlog, 0, "取消后未读占用应释放");
        assert_eq!(fast.take_skipped(), 0);
    }

    #[tokio::test]
    async fn closing_the_stream_settles_each_reader_window_and_zeroes_backlog() {
        for configured in [1, 2, 0] {
            let capacity = effective_capacity(configured);
            let total = capacity + 3;
            let stream = DaqStream::new(configured);
            let mut fast = stream.subscribe();
            let mut slow = stream.subscribe();

            for n in 0..total {
                assert!(stream.push(0, sample_payload(n)));
                let sample = fast.recv().await.expect("快读者逐条取");
                assert_eq!(sample_number(&sample), n);
            }
            assert_eq!(stream.stats().backlog, capacity);

            stream.close();

            let fast_end = tokio::time::timeout(Duration::from_secs(1), fast.recv())
                .await
                .expect("关闭必须唤醒快读者");
            assert!(fast_end.is_none(), "快读者已取完，关闭后直接结束");

            let mut slow_seen = Vec::with_capacity(capacity);
            for _ in 0..capacity {
                let sample = tokio::time::timeout(Duration::from_secs(1), slow.recv())
                    .await
                    .expect("关闭后尾帧仍要送达")
                    .expect("尾帧");
                slow_seen.push(sample_number(&sample));
            }
            assert_eq!(
                slow_seen,
                (total - capacity..total).collect::<Vec<_>>(),
                "关闭前已发布的尾帧要按序交付"
            );
            let slow_end = tokio::time::timeout(Duration::from_secs(1), slow.recv())
                .await
                .expect("尾帧排空后必须结束");
            assert!(slow_end.is_none(), "关闭后不再返回新样本");

            let drained = stream.stats();
            assert_eq!(drained.produced, total as u64);
            assert_eq!(drained.delivered, (total + capacity) as u64);
            assert_eq!(drained.dropped_slow_consumer, (total - capacity) as u64);
            assert_eq!(
                drained.delivered + drained.dropped_slow_consumer,
                2 * total as u64,
                "两名全程读者的交付与丢弃合计等于各自窗口样本数之和"
            );
            assert_eq!(drained.backlog, 0, "关闭排空后额度归零");

            let mut future = stream.subscribe();
            let ended = tokio::time::timeout(Duration::from_secs(1), future.recv())
                .await
                .expect("关闭必须唤醒后续订阅者");
            assert!(ended.is_none(), "关闭后的新订阅立即结束");
            assert!(!stream.push(0, sample_payload(99)), "关闭后不能再产出");
            let after_close = stream.stats();
            assert_eq!(
                after_close.produced, total as u64,
                "关闭后拒收不增加产出，额度保持归零"
            );
            assert_eq!(after_close.backlog, 0);
        }
    }
}
