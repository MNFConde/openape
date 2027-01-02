use super::*;
use crate::{Actor, WriteLeaseBook};
use tokio::time::Instant as Clock;

const TTL: Duration = Duration::from_secs(30);

async fn scenario(
    replies: Vec<Response>,
    advance: Option<(usize, Duration)>,
) -> (Session, Arc<ScriptedBus>, WriteContext) {
    let mut script = ScriptedBus::new(replies);
    script.advance = advance;
    let bus = Arc::new(script);
    let mut config = SessionConfig::new("fake0");
    config.timeout = TTL + Duration::from_secs(1);
    let mut session = Session::open_with_bus(config, bus.clone()).expect("会话");
    session.connect(0).await.expect("建链");
    let mut book = WriteLeaseBook::new(TTL).expect("租约簿");
    let grant = book
        .acquire(Actor::cli("bench").expect("主体"), Clock::now().into_std())
        .expect("租约");
    let context = WriteContext::open(&tempdir(), "local", SourceMode::WithA2l)
        .expect("上下文")
        .with_lease(grant.view());
    (session, bus, context)
}

fn target(offset: u32) -> Variable {
    Variable::new(
        symbol(&format!("p{offset}")),
        Address::new(0x1000 + offset),
        ElemType::U8,
    )
}

#[tokio::test(start_paused = true)]
async fn revocation_at_set_mta_ack_never_dispatches_download() {
    let (mut session, bus, context) = scenario(write_dialog(&[1], &[2]), Some((3, TTL))).await;
    let seen = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = seen.clone();
    let err = session
        .write_one_observed(&target(0), &[2], &context, move || flag.set(true))
        .await
        .expect_err("到期拒绝");
    assert_eq!(
        err.code(),
        FaultCode::from_const(Domain::Session, seq::LEASE_EXPIRED)
    );
    assert!(!seen.get());
    assert_eq!(bus.sent_commands(), [0xff, 0xf4, 0xf6]);
    assert!(context.audit().records().expect("审计").is_empty());
    assert_eq!(
        std::fs::read_dir(context.snapshot_dir())
            .expect("快照")
            .count(),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn dispatch_one_nanosecond_before_deadline_finishes_verification() {
    let (mut session, bus, context) = scenario(
        write_dialog(&[1], &[2]),
        Some((3, TTL - Duration::from_nanos(1))),
    )
    .await;
    let mut observed = false;
    session
        .write_one_observed(&target(0), &[2], &context, || {
            assert_eq!(bus.sent_commands(), [0xff, 0xf4, 0xf6]);
            observed = true;
        })
        .await
        .expect("尚未到期");
    assert!(observed);
    assert_eq!(bus.sent_commands(), [0xff, 0xf4, 0xf6, 0xf0, 0xf4, 0xf4]);
    assert_eq!(context.audit().records().expect("审计")[0].after, [2]);
}

#[tokio::test(start_paused = true)]
async fn dispatch_failed_positioning_does_not_compensate_unattempted_item() {
    let (mut session, bus, context) = scenario(vec![connect_ok(), ok(vec![1])], None).await;
    let mut recovered = Vec::new();
    let mut fault = None;
    let failure = session
        .write_batch_with_originals(
            &[(target(0), vec![2])],
            &context,
            &mut recovered,
            None,
            &mut fault,
        )
        .await
        .expect_err("定位失败");
    assert_eq!(
        fault.expect("首错").code(),
        FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::TIMEOUT)
    );
    assert!(failure.unrestored.is_empty() && recovered.is_empty());
    assert_eq!(bus.sent_commands(), [0xff, 0xf4, 0xf6]);
    assert!(context.audit().records().expect("审计").is_empty());
}

#[tokio::test(start_paused = true)]
async fn dispatch_expiry_restores_only_started_items_in_reverse() {
    let mut replies = write_dialog(&[1], &[2]);
    replies.extend(write_dialog(&[3], &[4]).into_iter().skip(1));
    replies.extend([ok(vec![5]), ok(vec![])]);
    for (before, after) in [(4, 3), (2, 1)] {
        replies.extend(write_dialog(&[before], &[after]).into_iter().skip(1));
    }
    let (mut session, bus, context) = scenario(replies, Some((13, TTL))).await;
    let mut recovered = Vec::new();
    let mut fault = None;
    let writes = [
        (target(0), vec![2]),
        (target(1), vec![4]),
        (target(2), vec![6]),
    ];
    let failure = session
        .write_batch_with_originals(&writes, &context, &mut recovered, None, &mut fault)
        .await
        .expect_err("第三项到期");
    assert_eq!(
        fault.expect("首错").code(),
        FaultCode::from_const(Domain::Session, seq::LEASE_EXPIRED)
    );
    assert!(failure.unrestored.is_empty());
    assert_eq!(recovered, [(1, true), (0, true)]);
    let records = context.audit().records().expect("审计");
    assert_eq!(records.len(), 4);
    assert_eq!(
        records
            .iter()
            .map(|r| (r.address.get(), r.before[0], r.after[0]))
            .collect::<Vec<_>>(),
        [
            (0x1000, 1, 2),
            (0x1001, 3, 4),
            (0x1001, 4, 3),
            (0x1000, 2, 1)
        ]
    );
    assert!(records[2..].iter().all(|r| r.actor.ends_with(" (回滚)")));
    let frames = bus.sent.lock().expect("总线");
    assert_eq!(frames.len(), 23);
    assert_eq!(
        frames
            .iter()
            .filter(|f| f.data[0] == 0xf6)
            .map(|f| f.data[4])
            .collect::<Vec<_>>(),
        [0, 1, 2, 1, 0]
    );
    assert_eq!(
        frames
            .iter()
            .filter(|f| f.data[0] == 0xf0)
            .map(|f| f.data[2])
            .collect::<Vec<_>>(),
        [2, 4, 3, 1]
    );
}

#[tokio::test(start_paused = true)]
async fn failed_reverse_recovery_reports_item_and_continues_restoring_earlier_write() {
    let mut replies = write_dialog(&[1], &[2]);
    replies.extend(write_dialog(&[3], &[4]).into_iter().skip(1));
    replies[10] = ok(vec![9]);
    replies.extend([
        ok(vec![9]),
        ok(vec![]),
        ok(vec![]),
        ok(vec![3]),
        ok(vec![8]),
    ]);
    replies.extend(write_dialog(&[2], &[1]).into_iter().skip(1));

    let (mut session, bus, context) = scenario(replies, None).await;
    let writes = [(target(0), vec![2]), (target(1), vec![4])];
    let mut recovered = Vec::new();
    let mut fault = None;
    let failure = session
        .write_batch_with_originals(&writes, &context, &mut recovered, None, &mut fault)
        .await
        .expect_err("第二项写后读回及其恢复均失败");

    assert_eq!(
        fault.expect("保留首个写入失败").code(),
        FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::VERIFY)
    );
    assert_eq!(recovered, [(0, true)]);
    assert_eq!(failure.unrestored.len(), 1);
    assert!(failure.unrestored[0].contains("p1"));
    assert!(failure.unrestored[0].contains("0x00001001"));

    let records = context.audit().records().expect("审计");
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].symbol, symbol("p0"));
    assert_eq!(records[0].after, [2]);
    assert_eq!(records[1].symbol, symbol("p0"));
    assert_eq!(records[1].before, [2]);
    assert_eq!(records[1].after, [1]);
    assert!(records[1].actor.ends_with(" (回滚)"));
    assert_eq!(
        bus.sent_commands()
            .iter()
            .filter(|&&command| command == 0xf0)
            .count(),
        4,
        "第二项恢复失败后仍需下发第一项恢复"
    );
}

#[tokio::test(start_paused = true)]
async fn dispatch_started_download_verification_failure_still_compensates_current() {
    let mut replies = vec![
        connect_ok(),
        ok(vec![1]),
        ok(vec![]),
        ok(vec![]),
        ok(vec![9]),
    ];
    replies.extend(write_dialog(&[9], &[1]).into_iter().skip(1));
    let (mut session, bus, context) = scenario(replies, Some((4, TTL))).await;
    let mut recovered = Vec::new();
    let mut fault = None;
    let failure = session
        .write_batch_with_originals(
            &[(target(0), vec![2])],
            &context,
            &mut recovered,
            None,
            &mut fault,
        )
        .await
        .expect_err("发出后读回不一致");
    assert_eq!(
        fault.expect("保留首错").code(),
        FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::VERIFY)
    );
    assert!(failure.unrestored.is_empty());
    assert_eq!(recovered, [(0, true)]);
    assert_eq!(
        bus.sent_commands(),
        [0xff, 0xf4, 0xf6, 0xf0, 0xf4, 0xf4, 0xf6, 0xf0, 0xf4, 0xf4]
    );
    let records = context.audit().records().expect("审计");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].before, [9]);
    assert_eq!(records[0].after, [1]);
    assert!(records[0].actor.ends_with(" (回滚)"));
}

#[tokio::test(start_paused = true)]
async fn dispatch_started_item_finishes_remaining_fragment_after_expiry() {
    let mut replies = write_dialog(&[0; 7], &[7; 7]);
    replies.insert(4, ok(vec![]));
    let (mut session, bus, context) = scenario(replies, Some((4, TTL))).await;
    let block = target(0).with_dims(vec![7]).expect("跨两帧");
    session
        .write_one(&block, &[7; 7], &context)
        .await
        .expect("同项完整下发");
    assert_eq!(
        bus.sent_commands(),
        [0xff, 0xf4, 0xf6, 0xf0, 0xf0, 0xf4, 0xf4]
    );
    let records = context.audit().records().expect("审计");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].after, [7; 7]);
}

fn single_byte_snapshot() -> Dataset {
    Dataset::new(
        SourceMode::WithA2l,
        Timestamp::from_unix_ms(1),
        vec![Entry::new(symbol("p0"), Address::new(0x1000), vec![2]).unwrap()],
    )
    .unwrap()
}

#[tokio::test(start_paused = true)]
async fn manual_snapshot_needs_live_write_access_at_download() {
    let (mut session, bus, context) = scenario(write_dialog(&[1], &[2]), Some((3, TTL))).await;
    let error = session
        .restore_snapshot(&single_byte_snapshot(), &context)
        .await
        .expect_err("人工恢复也不能跨过租约期限");
    assert_eq!(
        error.code(),
        FaultCode::from_const(Domain::Session, seq::LEASE_EXPIRED)
    );
    assert_eq!(bus.sent_commands(), [0xff, 0xf4, 0xf6]);
    assert!(context.audit().records().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn manual_snapshot_requires_final_readback_to_match() {
    let mut replies = write_dialog(&[1], &[2]);
    replies[5] = ok(vec![3]);
    let (mut session, bus, context) = scenario(replies, None).await;
    let error = session
        .restore_snapshot(&single_byte_snapshot(), &context)
        .await
        .expect_err("设备在协议核验后自主改变了数值");
    assert_eq!(
        error.code(),
        FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::VERIFY)
    );
    assert_eq!(bus.sent_commands(), [0xff, 0xf4, 0xf6, 0xf0, 0xf4, 0xf4]);
    assert!(context.audit().records().unwrap().is_empty());
}
