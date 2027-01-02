use super::super::{
    AdapterEvent, Buffer, GapSample, Limits, Message, Payload, Semaphore, channel_with_limits,
    notice_reservation,
};
use tokio_stream::StreamExt as _;

pub(super) fn event(n: u64) -> AdapterEvent {
    AdapterEvent {
        delivery_seq: n,
        seq: n * 2,
        config_revision: 1,
        ..Default::default()
    }
}

fn notice(seq: u64, reason: &str, n: u64) -> AdapterEvent {
    AdapterEvent {
        payload: Some(Payload::Gap(GapSample {
            reason: reason.into(),
            skipped: n,
        })),
        ..event(seq)
    }
}

#[tokio::test]
async fn one_slot_in_flight_preserves_upstream_notice_without_false_rejection() {
    static SLOT: Semaphore = Semaphore::const_new(1);
    let (tx, mut rx) = channel_with_limits(
        &SLOT,
        Limits {
            items: 1,
            ..Limits::default()
        },
    )
    .expect("独立订阅");
    assert!(tx.send(event(1)));
    assert_eq!(rx.next().await.expect("第一项").expect("有效"), event(1));
    let upstream = notice(2, "upstream_lag_before_filter", 7);
    assert!(tx.send(upstream.clone()));
    {
        let q = tx.queue.lock().expect("状态");
        assert_eq!(
            (q.rejected, q.pending_upstream, q.upstream_skipped),
            (0, 1, 7)
        );
        assert!(q.items.is_empty());
    }
    assert!(tx.send(event(3)));
    assert_eq!(rx.next().await.expect("上游").expect("有效"), upstream);
    assert_eq!(
        rx.next().await.expect("慢端").expect("有效"),
        notice(3, "slow_consumer", 1)
    );
    let q = tx.queue.lock().expect("状态");
    assert_eq!(
        (q.produced, q.delivered, q.rejected, q.pending_upstream),
        (1, 1, 1, 0)
    );
}

#[test]
fn exact_data_and_notice_budgets_accept_first_loss_and_left_extension() {
    let mut q = Buffer::new(None, notice_reservation(&notice(1, "slow_consumer", 1)));
    let bytes = event(1).encoded_len();
    assert!(q.insert(event(1), 1, bytes));
    assert!(q.insert(event(2), 1, bytes));
    assert!(q.insert(event(3), 1, bytes));
    assert_eq!(
        q.pop().expect("摘要").expect("有效"),
        notice(1, "slow_consumer", 2)
    );
    assert_eq!(q.pop().expect("保留").expect("有效"), event(3));
    assert_eq!(
        (q.produced, q.delivered, q.dropped_slow_consumer),
        (3, 1, 2)
    );
    assert!(q.pop().is_none());
}

#[test]
fn right_merge_at_exact_budget_keeps_earliest_delivery_and_distinct_accounting() {
    let mut q = Buffer::new(None, notice_reservation(&notice(3, "slow_consumer", 1)));
    let small = event(1).encoded_len();
    let large = |seq| AdapterEvent {
        payload: Some(Payload::XcpDto(openape_proto::XcpDtoSample {
            payload: vec![1; 20],
            ..Default::default()
        })),
        ..event(seq)
    };
    let bytes = large(3).encoded_len();
    assert!(q.insert(event(1), 2, bytes));
    let sent = q.pop().expect("首项").expect("有效");
    q.in_flight = sent.encoded_len();
    assert_eq!(q.in_flight, small);
    assert!(q.insert(event(2), 2, bytes));
    assert!(q.insert(large(3), 2, bytes));
    q.in_flight = 0;
    assert!(q.insert(large(4), 2, bytes));
    assert_eq!(
        q.pop().expect("合并").expect("有效"),
        notice(2, "slow_consumer", 2)
    );
    assert_eq!(q.pop().expect("保留").expect("有效"), large(4));
    assert_eq!(
        (q.produced, q.delivered, q.dropped_slow_consumer, q.rejected),
        (3, 2, 1, 1)
    );
    assert_eq!((q.bytes, q.notice_bytes), (0, 0));
    assert!(q.pop().is_none());
}

#[tokio::test]
async fn alternating_polls_return_both_budgets_before_next_delivery() {
    static SLOT: Semaphore = Semaphore::const_new(1);
    let first_gap = notice(2, "slow_consumer", 1);
    let reserve = notice_reservation(&first_gap);
    let (tx, mut rx) = channel_with_limits(
        &SLOT,
        Limits {
            slots: 1,
            items: 1,
            bytes: 4 * reserve,
        },
    )
    .expect("独立配额");
    assert!(tx.send(event(1)));
    assert_eq!(rx.next().await.expect("数据").expect("有效"), event(1));
    assert!(tx.send(event(2)), "在途数据不应侵占通知预算");
    assert_eq!(rx.next().await.expect("摘要").expect("有效"), first_gap);
    assert!(tx.send(event(3)), "在途通知不应占用数据槽");
    drop(tx);
    assert_eq!(rx.next().await.expect("新数据").expect("有效"), event(3));
    assert!(rx.next().await.is_none());
    assert_eq!(SLOT.available_permits(), 1);
}
