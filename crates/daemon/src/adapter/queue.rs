//! 每订阅独占事件和字节预算。通知仅表示可能有数据，载荷不经过第二条队列。
use openape_proto::{AdapterEvent, GapSample, adapter_event::Payload};
use prost::Message;
use std::{
    collections::VecDeque,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
use tokio::sync::{Semaphore, SemaphorePermit, mpsc};
use tonic::Status;

const LIMIT: usize = 16;
static SUBSCRIPTIONS: Semaphore = Semaphore::const_new(LIMIT);
const BYTES: usize = 64 * 1024 * 1024 / LIMIT;
const ITEMS: usize = 1024;
// 为跨代次的缺口摘要保留独立空间，不能无限积攒或归到新配置。
const NOTICE_BYTES: usize = 16 * 1024;

#[derive(Debug, Default)]
struct Buffer {
    items: VecDeque<(AdapterEvent, usize)>,
    bytes: usize,
    notices: VecDeque<AdapterEvent>,
    notice_bytes: usize,
    failure: Option<Status>,
}

impl Buffer {
    fn insert(&mut self, item: AdapterEvent, count: usize, bytes: usize) -> bool {
        let size = item.encoded_len();
        if size > bytes {
            self.failure = Some(Status::resource_exhausted("单个事件超过本订阅的字节上限"));
            return false;
        }
        while self.items.len() >= count || self.bytes + size > bytes {
            let Some((mut evicted, removed)) = self.items.pop_front() else {
                return false;
            };
            self.bytes -= removed;
            if let Some(last) = self.notices.back_mut()
                && last.connection_epoch == evicted.connection_epoch
                && last.config_revision == evicted.config_revision
                && last.source_id == evicted.source_id
                && let Some(Payload::Gap(gap)) = &mut last.payload
                && gap.reason == "slow_consumer"
                && !matches!(evicted.payload, Some(Payload::Gap(_)))
                && last.delivery_seq.checked_add(gap.skipped) == Some(evicted.delivery_seq)
            {
                gap.skipped = gap.skipped.saturating_add(1);
                continue;
            }
            if !matches!(evicted.payload, Some(Payload::Gap(_))) {
                evicted.payload = Some(Payload::Gap(GapSample {
                    reason: "slow_consumer".into(),
                    skipped: 1,
                }));
            }
            // 合并时计数及嵌套消息长度的 varint 都可能扩宽。
            let reservation = evicted.encoded_len() + 20;
            if self.notice_bytes + reservation > NOTICE_BYTES {
                self.failure = Some(Status::resource_exhausted("缺口摘要已满，请重新订阅"));
                return false;
            }
            self.notice_bytes += reservation;
            self.notices.push_back(evicted);
        }
        self.items.push_back((item, size));
        self.bytes += size;
        true
    }
    fn pop(&mut self) -> Option<Result<AdapterEvent, Status>> {
        if let Some(gap) = self.notices.pop_front() {
            self.notice_bytes = self
                .notices
                .iter()
                .map(|item| item.encoded_len() + 20)
                .sum();
            return Some(Ok(gap));
        }
        if let Some((item, size)) = self.items.pop_front() {
            self.bytes -= size;
            return Some(Ok(item));
        }
        self.failure.take().map(Err)
    }
}

pub(super) struct Sender {
    queue: Arc<Mutex<Buffer>>,
    notify: mpsc::Sender<()>,
}
impl Sender {
    pub(super) async fn closed(&self) {
        self.notify.closed().await;
    }
    pub(super) fn send(&self, item: AdapterEvent) -> bool {
        let ok = self.queue.lock().unwrap_or_else(|e| e.into_inner()).insert(
            item,
            ITEMS,
            BYTES - NOTICE_BYTES,
        );
        let _ = self.notify.try_send(());
        ok
    }
}

/// 版本化订阅的有界流。丢弃流时名额随缓冲区一起归还。
#[derive(Debug)]
pub struct Subscription {
    queue: Arc<Mutex<Buffer>>,
    wake: mpsc::Receiver<()>,
    slot: Option<SemaphorePermit<'static>>,
}

pub(super) fn channel() -> Result<(Sender, Subscription), Status> {
    channel_from(&SUBSCRIPTIONS)
}

fn channel_from(slots: &'static Semaphore) -> Result<(Sender, Subscription), Status> {
    let slot = slots
        .try_acquire()
        .map_err(|_| Status::resource_exhausted("订阅已满，请先关闭闲置订阅"))?;
    let (notify, wake) = mpsc::channel(1);
    let queue = Arc::new(Mutex::new(Buffer::default()));
    Ok((
        Sender {
            queue: queue.clone(),
            notify,
        },
        Subscription {
            queue,
            wake,
            slot: Some(slot),
        },
    ))
}

impl tokio_stream::Stream for Subscription {
    type Item = Result<AdapterEvent, Status>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Some(item) = self.queue.lock().unwrap_or_else(|e| e.into_inner()).pop() {
                return Poll::Ready(Some(item));
            }
            match self.wake.poll_recv(cx) {
                Poll::Ready(Some(())) => continue,
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => {
                    self.slot.take();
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
    fn enforce_bytes_before_count() {
        let mut q = Buffer::default();
        let size = event(1).encoded_len();
        assert!(q.insert(event(1), ITEMS, size));
        assert!(q.insert(event(2), ITEMS, size));
        assert_eq!(q.notices.len(), 1);
        assert!(!q.insert(event(3), ITEMS, size - 1));
        assert!(q.failure.is_some());
    }
}
