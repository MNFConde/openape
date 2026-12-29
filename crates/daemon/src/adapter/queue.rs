//! 每订阅独占事件和字节预算。通知仅表示可能有数据，载荷不经过第二条队列。
use openape_proto::{AdapterEvent, GapSample, adapter_event::Payload};
use prost::Message;
use std::{
    collections::VecDeque,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::{Context, Poll},
};
use tokio::sync::{Semaphore, SemaphorePermit, mpsc};
use tonic::Status;

const LIMIT: usize = 16;
static SUBSCRIPTIONS: OnceLock<Semaphore> = OnceLock::new();
const BYTES: usize = 64 * 1024 * 1024 / LIMIT;
const ITEMS: usize = 1024;
// 为跨代次的缺口摘要保留独立空间，不能无限积攒或归到新配置。
const NOTICE_BYTES: usize = 16 * 1024;

// 部署期只能下调编译期默认值，进程首次使用时读取一次；0、非法值或高于
// 默认值均回退默认。
const SLOTS_ENV: &str = "OPENAPE_SUBSCRIPTION_SLOTS";
const SLOT_BYTES_ENV: &str = "OPENAPE_SUBSCRIPTION_SLOT_BYTES";
const SLOT_ITEMS_ENV: &str = "OPENAPE_SUBSCRIPTION_SLOT_ITEMS";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Limits {
    slots: usize,
    bytes: usize,
    items: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            slots: LIMIT,
            bytes: BYTES,
            items: ITEMS,
        }
    }
}

impl Limits {
    fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Self {
        let default = Self::default();
        Self {
            slots: lowered_limit(lookup(SLOTS_ENV), default.slots),
            bytes: lowered_limit(lookup(SLOT_BYTES_ENV), default.bytes),
            items: lowered_limit(lookup(SLOT_ITEMS_ENV), default.items),
        }
    }

    // 缺口摘要也计入每槽字节上限；小额槽位最多使用四分之一作为预留，
    // 不让通知额度反向突破部署上限。
    fn notice_bytes(self) -> usize {
        (self.bytes / 4).min(NOTICE_BYTES)
    }

    fn data_bytes(self) -> usize {
        self.bytes.saturating_sub(self.notice_bytes())
    }
}

fn lowered_limit(raw: Option<String>, default: usize) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| (1..=default).contains(value))
        .unwrap_or(default)
}

fn notice_reservation(item: &AdapterEvent) -> usize {
    item.encoded_len() + 20
}

fn matching_notice_skipped(
    notice: &AdapterEvent,
    item: &AdapterEvent,
    reason: &str,
) -> Option<u64> {
    if notice.instance_id != item.instance_id
        || notice.connection_epoch != item.connection_epoch
        || notice.config_revision != item.config_revision
        || notice.source_id != item.source_id
    {
        return None;
    }
    match &notice.payload {
        Some(Payload::Gap(gap)) if gap.reason == reason => Some(gap.skipped),
        _ => None,
    }
}

#[derive(Debug)]
struct Buffer {
    slot: Option<SemaphorePermit<'static>>,
    items: VecDeque<(AdapterEvent, usize)>,
    bytes: usize,
    // poll_next 交出的最后一条仍占用配额，直到传输层再次拉取。
    in_flight: usize,
    notice_in_flight: usize,
    notices: VecDeque<AdapterEvent>,
    notice_bytes: usize,
    notice_limit: usize,
    failure: Option<Status>,
    // 仅对账数据，缺口是通知，不计作样本或慢端丢弃。
    produced: u64,
    delivered: u64,
    dropped_slow_consumer: u64,
    rejected: u64,
    // 新代次订阅拒绝的旧实例/旧代次事件，不进投递队列与样本对账。
    stale: u64,
    // 旧包附带的原始上游 skipped；不归入当前代次缺口，无法送达也保留计数。
    stale_upstream_skipped: u64,
    // 只能按原始广播计数。即使对端先取消，也要能结算未交付的通知。
    upstream_skipped: u64,
    pending_upstream: u64,
}

#[cfg(test)]
impl Default for Buffer {
    fn default() -> Self {
        Self::new(None, NOTICE_BYTES)
    }
}

impl Buffer {
    fn new(slot: Option<SemaphorePermit<'static>>, notice_limit: usize) -> Self {
        Self {
            slot,
            items: VecDeque::new(),
            bytes: 0,
            in_flight: 0,
            notice_in_flight: 0,
            notices: VecDeque::new(),
            notice_bytes: 0,
            notice_limit,
            failure: None,
            produced: 0,
            delivered: 0,
            dropped_slow_consumer: 0,
            rejected: 0,
            stale: 0,
            stale_upstream_skipped: 0,
            upstream_skipped: 0,
            pending_upstream: 0,
        }
    }
}

impl Buffer {
    fn record_stale(&mut self, skipped: u64) {
        self.stale = self.stale.saturating_add(1);
        self.stale_upstream_skipped = self.stale_upstream_skipped.saturating_add(skipped);
    }

    fn insert(&mut self, item: AdapterEvent, count: usize, bytes: usize) -> bool {
        let data = if let Some(Payload::Gap(gap)) = &item.payload {
            if gap.reason == "upstream_lag_before_filter" {
                self.upstream_skipped = self.upstream_skipped.saturating_add(gap.skipped);
                self.pending_upstream += 1;
            }
            false
        } else {
            true
        };
        let size = item.encoded_len();
        if size > bytes || count == 0 {
            self.rejected += 1;
            self.failure = Some(Status::resource_exhausted("单个事件超过本订阅的字节上限"));
            return false;
        }
        if self.in_flight + size > bytes || (self.in_flight != 0 && count == 1) {
            // 不能撤回已经交给传输层的事件，也不能因这条无法入队的新数据挤掉旧数据。
            let stored = self
                .store_notice(item, data.then_some("slow_consumer"))
                .is_ok();
            self.rejected += u64::from(data || !stored);
            return stored;
        }
        let available = count.saturating_sub(usize::from(self.in_flight != 0));
        while self.items.len() >= available || self.bytes + self.in_flight + size > bytes {
            let Some((evicted, removed)) = self.items.pop_front() else {
                return false;
            };
            let data = !matches!(evicted.payload, Some(Payload::Gap(_)));
            if let Err(original) = self.store_notice(evicted, data.then_some("slow_consumer")) {
                self.rejected += 1;
                self.items.push_front((*original, removed));
                return false;
            }
            self.bytes -= removed;
            self.dropped_slow_consumer += u64::from(data);
        }
        self.produced += u64::from(data);
        self.items.push_back((item, size));
        self.bytes += size;
        true
    }

    fn store_notice(
        &mut self,
        mut item: AdapterEvent,
        reason: Option<&str>,
    ) -> Result<(), Box<AdapterEvent>> {
        let position = self
            .notices
            .partition_point(|gap| gap.delivery_seq < item.delivery_seq);
        let merge_reason = if matches!(item.payload, Some(Payload::Gap(_))) {
            None
        } else {
            reason
        };
        let left = merge_reason.and_then(|reason| {
            let index = position.checked_sub(1)?;
            let notice = self.notices.get(index)?;
            let skipped = matching_notice_skipped(notice, &item, reason)?;
            (notice.delivery_seq.checked_add(skipped) == Some(item.delivery_seq))
                .then_some((index, skipped))
        });
        let right = merge_reason.and_then(|reason| {
            let notice = self.notices.get(position)?;
            let skipped = matching_notice_skipped(notice, &item, reason)?;
            (item.delivery_seq.checked_add(1) == Some(notice.delivery_seq))
                .then_some((position, skipped))
        });
        if let Some((left_index, left_skipped)) = left {
            let left_reservation = notice_reservation(&self.notices[left_index]);
            let right_reservation =
                right.map_or(0, |(index, _)| notice_reservation(&self.notices[index]));
            let right_skipped = right.map_or(0, |(_, skipped)| skipped);
            {
                let Some(Payload::Gap(gap)) = &mut self.notices[left_index].payload else {
                    unreachable!("已确认左侧通知是缺口");
                };
                gap.skipped = left_skipped.saturating_add(1).saturating_add(right_skipped);
            }
            let updated = self
                .notice_bytes
                .saturating_sub(left_reservation)
                .saturating_sub(right_reservation)
                .saturating_add(notice_reservation(&self.notices[left_index]));
            if updated.saturating_add(self.notice_in_flight) > self.notice_limit {
                if let Some(Payload::Gap(gap)) = &mut self.notices[left_index].payload {
                    gap.skipped = left_skipped;
                }
                self.failure = Some(Status::resource_exhausted("缺口摘要已满，请重新订阅"));
                return Err(Box::new(item));
            }
            if let Some((right_index, _)) = right {
                self.notices.remove(right_index);
            }
            self.notice_bytes = updated;
            return Ok(());
        }
        if let Some((right_index, right_skipped)) = right {
            let right_reservation = notice_reservation(&self.notices[right_index]);
            let original = reason.map(|reason| {
                item.payload.replace(Payload::Gap(GapSample {
                    reason: reason.into(),
                    skipped: right_skipped.saturating_add(1),
                }))
            });
            let reservation = notice_reservation(&item);
            let updated = self
                .notice_bytes
                .saturating_sub(right_reservation)
                .saturating_add(reservation);
            if updated.saturating_add(self.notice_in_flight) > self.notice_limit {
                if let Some(payload) = original {
                    item.payload = payload;
                }
                self.failure = Some(Status::resource_exhausted("缺口摘要已满，请重新订阅"));
                return Err(Box::new(item));
            }
            self.notices.remove(right_index);
            self.notice_bytes = updated;
            self.notices.insert(right_index, item);
            return Ok(());
        }
        let original = reason.map(|reason| {
            item.payload.replace(Payload::Gap(GapSample {
                reason: reason.into(),
                skipped: 1,
            }))
        });
        let reservation = notice_reservation(&item);
        if self
            .notice_bytes
            .saturating_add(self.notice_in_flight)
            .saturating_add(reservation)
            > self.notice_limit
        {
            if let Some(payload) = original {
                item.payload = payload;
            }
            self.failure = Some(Status::resource_exhausted("缺口摘要已满，请重新订阅"));
            return Err(Box::new(item));
        }
        self.notice_bytes += reservation;
        self.notices.insert(position, item);
        Ok(())
    }

    fn pop(&mut self) -> Option<Result<AdapterEvent, Status>> {
        if self.notices.front().is_some_and(|notice| {
            self.items
                .front()
                .is_none_or(|(item, _)| notice.delivery_seq <= item.delivery_seq)
        }) && let Some(gap) = self.notices.pop_front()
        {
            self.notice_bytes -= notice_reservation(&gap);
            if matches!(&gap.payload, Some(Payload::Gap(sample)) if sample.reason == "upstream_lag_before_filter")
            {
                self.pending_upstream = self.pending_upstream.saturating_sub(1);
            }
            return Some(Ok(gap));
        }
        if let Some((item, size)) = self.items.pop_front() {
            self.bytes -= size;
            if let Some(Payload::Gap(sample)) = &item.payload {
                if sample.reason == "upstream_lag_before_filter" {
                    self.pending_upstream -= 1;
                }
            } else {
                self.delivered += 1;
            }
            return Some(Ok(item));
        }
        self.failure.take().map(Err)
    }
}

// 最后一方退出时结算一次，读端提前取消留下的排队数据与慢端驱逐分列。
impl Drop for Buffer {
    fn drop(&mut self) {
        tracing::info!(
            produced = self.produced,
            delivered = self.delivered,
            dropped_slow_consumer = self.dropped_slow_consumer,
            rejected = self.rejected,
            stale = self.stale,
            stale_upstream_skipped = self.stale_upstream_skipped,
            upstream_skipped = self.upstream_skipped,
            pending_upstream_notices = self.pending_upstream,
            abandoned = self
                .produced
                .saturating_sub(self.delivered)
                .saturating_sub(self.dropped_slow_consumer),
            "版本化订阅结束"
        );
    }
}

pub(super) struct Sender {
    queue: Arc<Mutex<Buffer>>,
    notify: mpsc::Sender<()>,
    max_items: usize,
    max_bytes: usize,
}
impl Sender {
    pub(super) async fn closed(&self) {
        self.notify.closed().await;
    }
    pub(super) fn record_stale(&self, skipped: u64) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_stale(skipped);
    }
    pub(super) fn send(&self, item: AdapterEvent) -> bool {
        let ok = self.queue.lock().unwrap_or_else(|e| e.into_inner()).insert(
            item,
            self.max_items,
            self.max_bytes,
        );
        let _ = self.notify.try_send(());
        ok
    }
}

/// 版本化订阅的有界流。排空或取消后释放缓冲区时归还名额。
#[derive(Debug)]
pub struct Subscription {
    queue: Arc<Mutex<Buffer>>,
    wake: mpsc::Receiver<()>,
}

impl Subscription {
    /// 订阅建立后按固定实例与建链代次拒收的旧事件数。
    ///
    /// 旧事件不进入有界缓冲，不计入 produced/delivered/rejected 对账。
    pub fn stale_events(&self) -> u64 {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).stale
    }

    /// 旧事件附带的原始上游 skipped 总数。
    ///
    /// 这些计数不并入当前代次的 upstream 缺口，避免把无法归属的损失猜给新订阅；
    /// 即使缺口没有送达，也保留在服务端供对账。
    pub fn stale_upstream_skipped(&self) -> u64 {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stale_upstream_skipped
    }
}

pub(super) fn channel() -> Result<(Sender, Subscription), Status> {
    channel_with_limits(subscription_slots(), global_limits())
}

fn global_limits() -> Limits {
    static LIMITS: OnceLock<Limits> = OnceLock::new();
    *LIMITS.get_or_init(Limits::from_env)
}

fn subscription_slots() -> &'static Semaphore {
    SUBSCRIPTIONS.get_or_init(|| Semaphore::new(global_limits().slots))
}

fn channel_with_limits(
    slots: &'static Semaphore,
    limits: Limits,
) -> Result<(Sender, Subscription), Status> {
    let slot = slots
        .try_acquire()
        .map_err(|_| Status::resource_exhausted("订阅已满，请先关闭闲置订阅"))?;
    let (notify, wake) = mpsc::channel(1);
    let queue = Arc::new(Mutex::new(Buffer::new(Some(slot), limits.notice_bytes())));
    Ok((
        Sender {
            queue: queue.clone(),
            notify,
            max_items: limits.items,
            max_bytes: limits.data_bytes(),
        },
        Subscription { queue, wake },
    ))
}

#[cfg(test)]
fn channel_from(slots: &'static Semaphore) -> Result<(Sender, Subscription), Status> {
    channel_with_limits(slots, Limits::default())
}

impl tokio_stream::Stream for Subscription {
    type Item = Result<AdapterEvent, Status>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            {
                let mut buffer = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                buffer.in_flight = 0;
                buffer.notice_in_flight = 0;
                let notices = buffer.notices.len();
                if let Some(item) = buffer.pop() {
                    if let Ok(message) = &item {
                        if notices == buffer.notices.len() {
                            buffer.in_flight = message.encoded_len();
                        } else {
                            buffer.notice_in_flight = notice_reservation(message);
                        }
                    }
                    return Poll::Ready(Some(item));
                }
            }
            match self.wake.poll_recv(cx) {
                Poll::Ready(Some(())) => continue,
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => {
                    self.queue
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .slot
                        .take();
                    return Poll::Ready(None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(n: u64) -> AdapterEvent {
        AdapterEvent {
            delivery_seq: n,
            seq: n * 2,
            config_revision: 1,
            ..Default::default()
        }
    }
    #[test]
    fn overflow_only_evicts_the_oldest_and_reports_one_gap() {
        for capacity in [1, 2, ITEMS] {
            let mut q = Buffer::default();
            for n in 1..=capacity + 3 {
                assert!(q.insert(event(n as u64), capacity, BYTES));
            }
            let gap = q.pop().expect("缺口").expect("有效");
            assert_eq!(gap.delivery_seq, 1);
            assert_eq!((gap.seq, gap.config_revision), (2, 1));
            assert!(matches!(
                gap.payload,
                Some(Payload::Gap(GapSample { skipped: 3, .. }))
            ));
            for n in 4..=capacity + 3 {
                assert_eq!(q.pop().expect("事件").expect("有效").delivery_seq, n as u64);
            }
            assert_eq!(q.bytes, 0);
            assert!(q.pop().is_none());
        }
    }
    #[test]
    fn upstream_loss_is_accounted_even_if_reader_cancels_before_notice() {
        let mut q = Buffer::default();
        let mut upstream = event(1);
        upstream.seq = 0;
        upstream.payload = Some(Payload::Gap(GapSample {
            reason: "upstream_lag_before_filter".into(),
            skipped: 177,
        }));
        assert!(q.insert(upstream, 1, BYTES));
        assert!(q.insert(event(2), 1, BYTES));
        assert!(q.insert(event(3), 1, BYTES));
        assert_eq!((q.upstream_skipped, q.pending_upstream), (177, 1));
        let gap = q.pop().expect("上游缺口").expect("有效");
        assert_eq!((gap.seq, gap.delivery_seq), (0, 1));
        assert_eq!((q.upstream_skipped, q.pending_upstream), (177, 0));
        let slow = q.pop().expect("慢端缺口").expect("有效");
        assert_eq!(slow.delivery_seq, 2);
        assert_eq!(q.dropped_slow_consumer, 1);
        assert_eq!(q.produced, 2);
    }

    #[tokio::test]
    async fn stale_events_and_attached_skipped_stay_outside_delivery_balance() {
        use tokio_stream::StreamExt as _;
        static SLOTS: Semaphore = Semaphore::const_new(1);
        let (tx, mut rx) = channel_from(&SLOTS).expect("订阅");
        tx.record_stale(5);
        tx.record_stale(3);
        assert_eq!(rx.stale_events(), 2);
        assert_eq!(rx.stale_upstream_skipped(), 8);
        let mut upstream = event(1);
        upstream.seq = 0;
        upstream.payload = Some(Payload::Gap(GapSample {
            reason: "upstream_lag_before_filter".into(),
            skipped: 4,
        }));
        assert!(tx.send(upstream));
        assert!(tx.send(event(2)));
        let gap = rx.next().await.expect("缺口").expect("有效");
        assert!(matches!(
            gap.payload,
            Some(Payload::Gap(GapSample { skipped: 4, .. }))
        ));
        assert_eq!(
            rx.next().await.expect("事件").expect("有效").delivery_seq,
            2
        );
        {
            let q = tx.queue.lock().expect("队列");
            assert_eq!(q.stale, 2);
            assert_eq!(q.stale_upstream_skipped, 8);
            assert_eq!(
                (q.upstream_skipped, q.pending_upstream),
                (4, 0),
                "旧包 skipped 与当前代次缺口必须分开计数"
            );
            assert_eq!(
                (q.produced, q.delivered, q.rejected, q.dropped_slow_consumer),
                (1, 1, 0, 0)
            );
            assert_eq!(
                q.produced,
                q.delivered + q.dropped_slow_consumer,
                "旧包不得改写样本对账"
            );
        }
        drop(tx);
        assert!(rx.next().await.is_none());
        assert_eq!(SLOTS.available_permits(), 1);
    }

    #[test]
    fn notices_do_not_cross_revision_boundaries() {
        let mut q = Buffer::default();
        for n in 1..=3 {
            let mut item = event(n);
            item.config_revision = n;
            assert!(q.insert(item, 1, BYTES));
        }
        for n in 1..=3 {
            let item = q.pop().expect("仍有数据").expect("有效");
            assert_eq!((item.delivery_seq, item.config_revision), (n, n));
            assert_eq!(matches!(item.payload, Some(Payload::Gap(_))), n < 3);
        }
        assert_eq!(q.notice_bytes, 0);
    }

    #[tokio::test]
    async fn cancelled_reader_holds_budget_until_sender_releases_buffer() {
        static SLOTS: Semaphore = Semaphore::const_new(1);
        let (tx, rx) = channel_from(&SLOTS).expect("订阅");
        assert!(tx.send(event(1)));
        drop(rx);
        tx.closed().await;
        assert_eq!(SLOTS.available_permits(), 0);
        drop(tx);
        assert_eq!(SLOTS.available_permits(), 1);
    }

    #[tokio::test]
    async fn stalled_subscriptions_never_consume_the_fast_slot() {
        use tokio_stream::StreamExt as _;
        static SLOTS: Semaphore = Semaphore::const_new(LIMIT);
        let slow = (1..LIMIT)
            .map(|_| channel_from(&SLOTS).expect("订阅"))
            .collect::<Vec<_>>();
        let (tx, mut rx) = channel_from(&SLOTS).expect("快端");
        assert!(
            matches!(channel_from(&SLOTS), Err(e) if e.code() == tonic::Code::ResourceExhausted)
        );
        for n in 1..=ITEMS as u64 + 2 {
            for (sender, _) in &slow {
                assert!(sender.send(event(n)));
            }
            assert!(tx.send(event(n)));
            assert_eq!(
                rx.next().await.expect("快端").expect("成功").delivery_seq,
                n
            );
        }
        drop(tx);
        assert!(rx.next().await.is_none());
        assert_eq!(SLOTS.available_permits(), 1);
        for (sender, mut slow_rx) in slow {
            let gap = slow_rx.next().await.expect("缺口").expect("成功");
            assert!(matches!(
                gap.payload,
                Some(Payload::Gap(GapSample { skipped: 2, .. }))
            ));
            drop(slow_rx);
            sender.closed().await;
        }
        assert_eq!(SLOTS.available_permits(), LIMIT);
    }

    #[test]
    fn drained_data_balances_across_reconfiguration_and_gap_eviction() {
        for capacity in [1, 2, ITEMS] {
            let mut q = Buffer::default();
            let mut upstream = event(1);
            upstream.payload = Some(Payload::Gap(GapSample {
                reason: "upstream_lag_before_filter".into(),
                skipped: 12,
            }));
            assert!(q.insert(upstream, capacity, BYTES));
            for n in 2..=capacity as u64 + 4 {
                let mut item = event(n);
                item.config_revision = u64::from(n > 3);
                assert!(q.insert(item, capacity, BYTES));
                assert!(q.items.len() <= capacity && q.bytes <= BYTES);
            }
            assert!(!q.insert(event(10), capacity, 0));
            let first = q.pop().expect("首项").expect("缺口");
            assert!(matches!(
                first.payload,
                Some(Payload::Gap(GapSample { skipped: 12, .. }))
            ));
            while q.pop().is_some() {}
            assert_eq!(q.produced, q.delivered + q.dropped_slow_consumer);
            assert_eq!(
                (q.delivered, q.dropped_slow_consumer, q.rejected),
                (capacity as u64, 3, 1)
            );
            assert_eq!((q.bytes, q.notice_bytes), (0, 0));
        }
    }

    #[test]
    fn notice_overflow_keeps_the_unreported_event_until_drained() {
        let mut q = Buffer::default();
        for n in 1..=1024 {
            let mut item = event(n);
            item.config_revision = n;
            if !q.insert(item, 1, BYTES) {
                break;
            }
        }
        assert!(q.failure.is_some());
        let mut expected = 1;
        while let Some(Ok(item)) = q.pop() {
            assert_eq!(item.delivery_seq, expected);
            expected += 1;
        }
        assert_eq!(q.produced, expected - 1);
        assert_eq!(q.delivered, 1);
        assert_eq!(q.rejected, 1);
    }

    #[test]
    fn enforce_bytes_before_count() {
        let mut q = Buffer::default();
        let size = event(1).encoded_len();
        assert!(q.insert(event(1), ITEMS, size));
        assert!(q.insert(event(2), ITEMS, size));
        assert_eq!(q.notices.len(), 1);
        assert!(!q.insert(event(3), ITEMS, size - 1));
        assert!(q.failure.is_some());
    }
    #[test]
    fn full_capacity_slow_and_fast_buffers_preserve_fast_data_and_reset_budget() {
        let budget = BYTES - NOTICE_BYTES;
        for capacity in [1, 2, ITEMS] {
            let mut slow = Buffer::default();
            let mut fast = Buffer::default();
            let total = capacity + 3;
            for n in 1..=total {
                let delivery_seq = n as u64;
                assert!(
                    slow.insert(event(delivery_seq), capacity, budget),
                    "慢端容量 {capacity} 满负荷插入不得拒绝"
                );
                assert!(
                    fast.insert(event(delivery_seq), capacity, budget),
                    "快端容量 {capacity} 插入不得拒绝"
                );
                assert!(slow.items.len() <= capacity, "慢端条数越界");
                assert!(slow.bytes <= budget, "慢端字节越界");
                assert!(fast.items.len() <= capacity, "快端条数越界");
                assert!(fast.bytes <= budget, "快端字节越界");
                if n <= capacity {
                    assert_eq!(slow.items.len(), n);
                    assert!(slow.notices.is_empty(), "未溢出前不应生成缺口");
                    assert_eq!(slow.dropped_slow_consumer, 0);
                } else {
                    assert_eq!(slow.items.len(), capacity, "慢端应保持满载");
                    assert_eq!(slow.notices.len(), 1, "同代缺口应合并");
                    assert!(slow.notice_bytes > 0, "慢端缺口应计入独立额度");
                    assert_eq!(
                        slow.dropped_slow_consumer,
                        (n - capacity) as u64,
                        "慢端驱逐应逐条可见"
                    );
                }
                assert!(slow.bytes > 0, "慢端仍有排队数据");
                assert_eq!(fast.items.len(), 1, "快端逐条取走");
                let item = fast.pop().expect("快端有事件").expect("快端事件有效");
                assert_eq!(item.delivery_seq, delivery_seq, "快端不得丢序");
                assert!(
                    !matches!(item.payload, Some(Payload::Gap(_))),
                    "快端不得出现慢端缺口"
                );
                assert_eq!(fast.delivered, delivery_seq);
                assert_eq!((fast.bytes, fast.notice_bytes), (0, 0));
                assert!(fast.items.is_empty() && fast.notices.is_empty());
            }

            let gap = slow.pop().expect("慢端缺口").expect("慢端缺口有效");
            assert_eq!(gap.delivery_seq, 1);
            assert_eq!((gap.seq, gap.config_revision), (2, 1));
            match gap.payload {
                Some(Payload::Gap(sample)) => {
                    assert_eq!(sample.reason, "slow_consumer");
                    assert_eq!(sample.skipped, 3);
                }
                other => panic!("慢端应报告缺口，实际 {other:?}"),
            }
            for n in 4..=total {
                let item = slow.pop().expect("慢端保留最新事件").expect("事件有效");
                assert_eq!(item.delivery_seq, n as u64);
                assert!(
                    !matches!(item.payload, Some(Payload::Gap(_))),
                    "缺口摘要后的数据不得再伪造缺口"
                );
            }
            assert!(slow.pop().is_none());
            assert!(fast.pop().is_none());
            assert_eq!(
                (slow.bytes, slow.notice_bytes),
                (0, 0),
                "慢端排空后额度必须归零"
            );
            assert_eq!(
                (fast.bytes, fast.notice_bytes),
                (0, 0),
                "快端排空后额度必须归零"
            );
            assert!(slow.items.is_empty() && slow.notices.is_empty());
            assert!(fast.items.is_empty() && fast.notices.is_empty());
            assert_eq!(slow.produced, total as u64);
            assert_eq!(slow.delivered, capacity as u64);
            assert_eq!(slow.dropped_slow_consumer, 3);
            assert_eq!(slow.rejected, 0);
            assert_eq!(slow.produced, slow.delivered + slow.dropped_slow_consumer);
            assert_eq!(fast.produced, total as u64);
            assert_eq!(fast.delivered, total as u64);
            assert_eq!(fast.dropped_slow_consumer, 0);
            assert_eq!(fast.rejected, 0);
            assert_eq!(fast.produced, fast.delivered);
        }
    }

    #[tokio::test]
    async fn full_slot_quota_cancel_close_and_drain_restore_permits_and_budget() {
        use tokio_stream::StreamExt as _;
        static ONE: Semaphore = Semaphore::const_new(1);
        static TWO: Semaphore = Semaphore::const_new(2);
        static DEFAULT: Semaphore = Semaphore::const_new(LIMIT);
        let cases: [(usize, &'static Semaphore); 3] = [(1, &ONE), (2, &TWO), (LIMIT, &DEFAULT)];

        for (capacity, slots) in cases {
            let mut channels = Vec::new();
            for n in 0..capacity {
                let (tx, rx) = channel_from(slots).expect("订阅未满");
                assert!(tx.send(event((n + 1) as u64)));
                assert!(tx.send(event((n + 101) as u64)));
                channels.push((tx, rx));
            }
            assert_eq!(slots.available_permits(), 0, "全部订阅名额应已占满");
            assert!(
                matches!(
                    channel_from(slots),
                    Err(err) if err.code() == tonic::Code::ResourceExhausted
                ),
                "名额耗尽必须拒绝"
            );

            let (cancelled_tx, cancelled_rx) = channels.pop().expect("已占满名额");
            drop(cancelled_rx);
            cancelled_tx.closed().await;
            assert_eq!(
                slots.available_permits(),
                0,
                "读端取消但发送端未退出时不得提前归还名额"
            );
            {
                let queue = cancelled_tx.queue.lock().expect("取消队列");
                assert_eq!(queue.items.len(), 2, "取消时排队数据仍由发送端持有");
                assert!(queue.bytes > 0, "取消时字节额度未提前释放");
                assert!(queue.slot.is_some(), "发送端存活时名额仍在队列中");
            }
            drop(cancelled_tx);
            assert_eq!(slots.available_permits(), 1, "发送端退出后归还取消名额");

            let (closed_tx, mut closed_rx) = channel_from(slots).expect("复用归还名额");
            assert_eq!(slots.available_permits(), 0, "归还名额应可立即复用");
            assert!(closed_tx.send(event(9)));
            drop(closed_tx);
            assert_eq!(slots.available_permits(), 0, "未排空关闭前仍占名额");
            let item = closed_rx
                .next()
                .await
                .expect("关闭前数据")
                .expect("事件有效");
            assert_eq!(item.delivery_seq, 9);
            assert!(closed_rx.next().await.is_none(), "排空后应观察到流结束");
            assert_eq!(slots.available_permits(), 1, "排空并观察关闭后名额应归还");
            {
                let queue = closed_rx.queue.lock().expect("关闭队列");
                assert_eq!((queue.bytes, queue.notice_bytes), (0, 0));
                assert_eq!(
                    queue.produced,
                    queue.delivered + queue.dropped_slow_consumer
                );
                assert!(queue.slot.is_none(), "流结束后队列不再持有名额");
            }
            drop(closed_rx);

            for (tx, mut rx) in channels {
                drop(tx);
                while let Some(item) = rx.next().await {
                    item.expect("排空有效事件");
                }
                {
                    let queue = rx.queue.lock().expect("排空队列");
                    assert_eq!(
                        (queue.bytes, queue.notice_bytes),
                        (0, 0),
                        "排空后字节与缺口额度必须归零"
                    );
                    assert_eq!(
                        queue.produced,
                        queue.delivered + queue.dropped_slow_consumer,
                        "正常排空计数必须守恒"
                    );
                    assert!(queue.slot.is_none(), "关闭排空后队列不再持有名额");
                }
                drop(rx);
            }
            assert_eq!(
                slots.available_permits(),
                capacity,
                "全部取消与关闭后额度应回零"
            );
        }
    }

    #[tokio::test]
    async fn in_flight_payload_is_charged_until_next_poll_without_evicting_older_data() {
        use tokio_stream::StreamExt as _;
        static SLOT: Semaphore = Semaphore::const_new(1);
        let (tx, mut rx) = channel_from(&SLOT).expect("订阅");
        let mut large = event(1);
        large.payload = Some(Payload::XcpDto(openape_proto::XcpDtoSample {
            payload: vec![0; BYTES / 2],
            ..Default::default()
        }));
        let size = large.encoded_len();
        assert!(tx.send(large.clone()));
        assert_eq!(
            rx.next().await.expect("首条").expect("有效").delivery_seq,
            1
        );
        assert!(tx.send(event(2)));
        for seq in 3..=4 {
            large.delivery_seq = seq;
            assert!(tx.send(large.clone()));
        }
        {
            let q = tx.queue.lock().expect("订阅");
            assert_eq!(q.in_flight, size);
            assert!(q.bytes + q.in_flight + q.notice_bytes <= BYTES);
            assert_eq!((q.produced, q.rejected, q.dropped_slow_consumer), (2, 2, 0));
        }
        assert_eq!(
            rx.next().await.expect("保留项").expect("有效").delivery_seq,
            2
        );
        let gap = rx.next().await.expect("拒收提示").expect("有效");
        assert_eq!(gap.delivery_seq, 3);
        assert!(matches!(
            gap.payload,
            Some(Payload::Gap(GapSample { skipped: 2, .. }))
        ));
        drop(tx);
        assert!(rx.next().await.is_none());
        assert_eq!(SLOT.available_permits(), 1);
    }

    #[test]
    fn slow_consumer_notices_merge_both_neighbors_and_release_budget() {
        let mut q = Buffer::default();
        q.store_notice(event(1), Some("slow_consumer"))
            .expect("左侧通知");
        q.store_notice(event(4), Some("slow_consumer"))
            .expect("右侧通知");
        assert_eq!(q.notices.len(), 2);
        assert_eq!(
            q.notice_bytes,
            q.notices.iter().map(notice_reservation).sum::<usize>()
        );

        q.store_notice(event(3), Some("slow_consumer"))
            .expect("并入右侧通知");
        assert_eq!(q.notices.len(), 2, "右邻并入后仍为两条");
        assert_eq!(
            q.notices
                .iter()
                .map(|item| item.delivery_seq)
                .collect::<Vec<_>>(),
            vec![1, 3]
        );
        let Some(Payload::Gap(right_merged)) = &q.notices[1].payload else {
            panic!("右邻合并应保留缺口");
        };
        assert_eq!(right_merged.reason, "slow_consumer");
        assert_eq!(right_merged.skipped, 2);
        assert_eq!(
            q.notice_bytes,
            q.notices.iter().map(notice_reservation).sum::<usize>(),
            "右邻合并后预算应与现存通知一致"
        );
        let before_bridge = q.notice_bytes;

        q.store_notice(event(2), Some("slow_consumer"))
            .expect("并入左右两侧通知");
        assert_eq!(q.notices.len(), 1, "双向相邻应合并为一条通知");
        assert_eq!(q.notices[0].delivery_seq, 1);
        let Some(Payload::Gap(merged)) = &q.notices[0].payload else {
            panic!("双向合并不应丢失缺口");
        };
        assert_eq!(merged.reason, "slow_consumer");
        assert_eq!(merged.skipped, 4);
        assert_eq!(
            q.notice_bytes,
            notice_reservation(&q.notices[0]),
            "右侧通知被移除后必须减账"
        );
        assert!(q.notice_bytes < before_bridge, "双向合并后摘要预算必须减少");

        let gap = q.pop().expect("合并缺口").expect("有效缺口");
        assert_eq!(gap.delivery_seq, 1);
        assert_eq!(gap.seq, 2);
        match gap.payload {
            Some(Payload::Gap(sample)) => {
                assert_eq!(sample.reason, "slow_consumer");
                assert_eq!(sample.skipped, 4);
            }
            other => panic!("合并结果应为 slow_consumer 缺口，实际 {other:?}"),
        }
        assert_eq!((q.notice_bytes, q.notices.len()), (0, 0));
    }

    #[test]
    fn deployment_limits_only_lower_and_ignore_invalid_environment_values() {
        let mut lookups = Vec::new();
        let lowered = Limits::from_lookup(|name| {
            lookups.push(name.to_owned());
            match name {
                SLOTS_ENV => Some(" 4 ".to_owned()),
                SLOT_BYTES_ENV => Some((NOTICE_BYTES + 4096).to_string()),
                SLOT_ITEMS_ENV => Some("32".to_owned()),
                _ => None,
            }
        });
        assert_eq!(
            lowered,
            Limits {
                slots: 4,
                bytes: NOTICE_BYTES + 4096,
                items: 32,
            }
        );
        assert_eq!(lookups.len(), 3, "每个部署变量只在初始化时读取一次");
        for name in [SLOTS_ENV, SLOT_BYTES_ENV, SLOT_ITEMS_ENV] {
            assert_eq!(
                lookups.iter().filter(|seen| seen.as_str() == name).count(),
                1,
                "{name} 应恰好读取一次"
            );
        }
        assert_eq!(lowered.notice_bytes(), 5120);
        assert_eq!(lowered.data_bytes(), 15360);

        for raw in ["0", "-1", "abc", "1.5", ""] {
            let fallback = Limits::from_lookup(|name| match name {
                SLOTS_ENV | SLOT_BYTES_ENV | SLOT_ITEMS_ENV => Some(raw.to_owned()),
                _ => None,
            });
            assert_eq!(fallback, Limits::default(), "{raw:?} 应回退默认值");
        }

        let raised = Limits::from_lookup(|name| match name {
            SLOTS_ENV => Some((LIMIT + 1).to_string()),
            SLOT_BYTES_ENV => Some((BYTES + 1).to_string()),
            SLOT_ITEMS_ENV => Some((ITEMS + 1).to_string()),
            _ => None,
        });
        assert_eq!(raised, Limits::default(), "部署变量不得放大编译期默认上限");
    }

    #[test]
    fn lowered_slot_bytes_shrink_notice_reserve_without_underflow() {
        let tiny = Limits {
            slots: 1,
            bytes: 16,
            items: 1,
        };
        assert_eq!(tiny.notice_bytes(), 4);
        assert_eq!(tiny.data_bytes(), 12);
        let mut q = Buffer::new(None, tiny.notice_bytes());
        assert!(q.store_notice(event(1), Some("slow_consumer")).is_err());
        assert!(q.failure.is_some());

        let normal = Limits {
            slots: 1,
            bytes: NOTICE_BYTES + 1024,
            items: 1,
        };
        assert_eq!(normal.notice_bytes(), 4352);
        assert_eq!(normal.data_bytes(), 13056);
    }

    #[tokio::test]
    async fn lowered_subscription_and_item_limits_are_enforced() {
        use tokio_stream::StreamExt as _;
        static SLOTS: Semaphore = Semaphore::const_new(2);
        let limits = Limits {
            slots: 2,
            bytes: BYTES,
            items: 2,
        };
        let (tx, mut rx) = channel_with_limits(&SLOTS, limits).expect("第一路");
        let (tx2, rx2) = channel_with_limits(&SLOTS, limits).expect("第二路");
        assert!(matches!(
            channel_with_limits(&SLOTS, limits),
            Err(error) if error.code() == tonic::Code::ResourceExhausted
        ));
        for n in 1..=4 {
            assert!(tx.send(event(n)));
        }
        let gap = rx.next().await.expect("缺口").expect("缺口有效");
        assert_eq!(gap.delivery_seq, 1);
        match gap.payload {
            Some(Payload::Gap(sample)) => {
                assert_eq!(sample.reason, "slow_consumer");
                assert_eq!(sample.skipped, 2);
            }
            other => panic!("应为慢端缺口，实际 {other:?}"),
        }
        for n in 3..=4 {
            let item = rx.next().await.expect("保留项").expect("有效");
            assert_eq!(item.delivery_seq, n);
        }
        drop(tx);
        assert!(rx.next().await.is_none());
        drop(tx2);
        drop(rx2);
        assert_eq!(SLOTS.available_permits(), 2);
    }

    #[tokio::test]
    async fn lowered_slot_byte_limit_evicts_at_serialized_budget() {
        use tokio_stream::StreamExt as _;
        static SLOT: Semaphore = Semaphore::const_new(1);
        let mut sample = event(1);
        sample.payload = Some(Payload::XcpDto(openape_proto::XcpDtoSample {
            payload: vec![0; 32768],
            ..Default::default()
        }));
        let event_bytes = sample.encoded_len();
        let limits = Limits {
            slots: 1,
            bytes: NOTICE_BYTES + event_bytes * 2,
            items: ITEMS,
        };
        assert_eq!(limits.notice_bytes(), NOTICE_BYTES);
        assert_eq!(limits.data_bytes(), event_bytes * 2);
        let (tx, mut rx) = channel_with_limits(&SLOT, limits).expect("订阅");
        for n in 1..=4 {
            let mut item = sample.clone();
            item.delivery_seq = n;
            assert!(tx.send(item));
        }
        {
            let q = tx.queue.lock().expect("队列");
            assert_eq!(q.bytes, event_bytes * 2);
            assert!(q.bytes + q.notice_bytes <= limits.bytes);
            assert!(q.notice_bytes <= limits.notice_bytes());
        }
        let gap = rx.next().await.expect("缺口").expect("缺口有效");
        assert_eq!(gap.delivery_seq, 1);
        assert!(matches!(
            gap.payload,
            Some(Payload::Gap(GapSample { skipped: 2, .. }))
        ));
        for n in 3..=4 {
            let item = rx.next().await.expect("保留项").expect("有效");
            assert_eq!(item.delivery_seq, n);
        }
        drop(tx);
        assert!(rx.next().await.is_none());
    }

    #[test]
    fn slow_consumer_merge_respects_reason_and_generation_on_both_sides() {
        let mut cases = Vec::new();
        cases.push((event(4), "upstream_lag_before_filter"));
        let mut epoch = event(4);
        epoch.connection_epoch = 9;
        cases.push((epoch, "slow_consumer"));
        let mut revision = event(4);
        revision.config_revision = 2;
        cases.push((revision, "slow_consumer"));
        let mut source = event(4);
        source.source_id = "other".into();
        cases.push((source, "slow_consumer"));

        for (right, right_reason) in cases {
            let mut q = Buffer::default();
            q.store_notice(right, Some(right_reason)).expect("右侧通知");
            q.store_notice(event(3), Some("slow_consumer"))
                .expect("左侧通知");
            assert_eq!(q.notices.len(), 2, "原因或代次不同不得合并");
            assert_eq!(
                (q.notices[0].delivery_seq, q.notices[1].delivery_seq),
                (3, 4)
            );
            assert_eq!(
                q.notice_bytes,
                q.notices.iter().map(notice_reservation).sum::<usize>()
            );
        }

        let mut left_cases = Vec::new();
        left_cases.push((event(1), "upstream_lag_before_filter"));
        let mut epoch = event(1);
        epoch.connection_epoch = 9;
        left_cases.push((epoch, "slow_consumer"));
        let mut revision = event(1);
        revision.config_revision = 2;
        left_cases.push((revision, "slow_consumer"));
        let mut source = event(1);
        source.source_id = "other".into();
        left_cases.push((source, "slow_consumer"));

        for (left, left_reason) in left_cases {
            let mut q = Buffer::default();
            q.store_notice(left, Some(left_reason)).expect("左侧通知");
            q.store_notice(event(3), Some("slow_consumer"))
                .expect("右侧通知");
            q.store_notice(event(2), Some("slow_consumer"))
                .expect("只并入右邻");
            assert_eq!(q.notices.len(), 2, "原因或代次不同不得合并");
            assert_eq!(
                (q.notices[0].delivery_seq, q.notices[1].delivery_seq),
                (1, 2)
            );
            let Some(Payload::Gap(merged)) = &q.notices[1].payload else {
                panic!("右邻并入后应保留缺口");
            };
            assert_eq!(merged.reason, "slow_consumer");
            assert_eq!(merged.skipped, 2);
            assert_eq!(
                q.notice_bytes,
                q.notices.iter().map(notice_reservation).sum::<usize>()
            );
        }

        let mut q = Buffer::default();
        q.store_notice(event(1), Some("slow_consumer"))
            .expect("左邻通知");
        let mut right = event(3);
        right.connection_epoch = 9;
        q.store_notice(right, Some("slow_consumer"))
            .expect("异代右邻通知");
        q.store_notice(event(2), Some("slow_consumer"))
            .expect("只并左邻");
        assert_eq!(q.notices.len(), 2);
        assert_eq!(
            (q.notices[0].delivery_seq, q.notices[1].delivery_seq),
            (1, 3)
        );
        assert_eq!(q.notices[1].connection_epoch, 9);
        assert_eq!(
            q.notice_bytes,
            q.notices.iter().map(notice_reservation).sum::<usize>()
        );
    }
}
