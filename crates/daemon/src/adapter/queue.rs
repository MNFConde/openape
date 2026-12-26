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

#[derive(Debug, Default)]
struct Buffer {
    items: VecDeque<(AdapterEvent, usize)>,
    bytes: usize,
    lost: u64,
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
            let Some((_, removed)) = self.items.pop_front() else {
                return false;
            };
            self.bytes -= removed;
            self.lost = self.lost.saturating_add(1);
        }
        self.items.push_back((item, size));
        self.bytes += size;
        true
    }
    fn pop(&mut self) -> Option<Result<AdapterEvent, Status>> {
        if self.lost > 0
            && let Some((next, _)) = self.items.front()
        {
            let lost = std::mem::take(&mut self.lost);
            let mut gap = next.clone();
            gap.delivery_seq = next.delivery_seq.saturating_sub(lost);
            gap.payload = Some(Payload::Gap(GapSample {
                reason: "slow_consumer".into(),
                skipped: lost,
            }));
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
        let ok = self
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(item, ITEMS, BYTES);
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
    let slot = SUBSCRIPTIONS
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
    fn enforce_bytes_before_count() {
        let mut q = Buffer::default();
        let size = event(1).encoded_len();
        assert!(q.insert(event(1), ITEMS, size));
        assert!(q.insert(event(2), ITEMS, size));
        assert_eq!(q.lost, 1);
        assert!(!q.insert(event(3), ITEMS, size - 1));
        assert!(q.failure.is_some());
    }
}
