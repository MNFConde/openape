use super::*;

#[tokio::test(start_paused = true)]
async fn first_gap_is_zero_and_equal_sample_times_are_not_regressions() {
    let start = Instant::now();
    let stream = EventStream::new(0, metadata(), start, TimeOrigin::CaptureStart);
    let mut reader = stream.subscribe();
    for (n, us) in [99, 0, 12, 12].into_iter().enumerate() {
        let data = if n == 0 {
            EventData::Gap(GapEvent::new(GapReason::RejectedInput, 1))
        } else {
            dto()
        };
        assert!(stream.push(
            identity(n as u64),
            start + Duration::from_micros(us),
            ConfigRevision::INITIAL,
            None,
            data,
            None
        ));
    }
    assert_eq!(stream.stats().backlog, 4);
    for expected in [0, 0, 12, 12] {
        let got = tokio::time::timeout(Duration::from_secs(1), reader.recv())
            .await
            .expect("不能阻塞")
            .expect("记录");
        assert_eq!(got.event().timestamp_us(), expected);
        assert!(got.event().time().anomaly().is_none());
    }
    let single = EventStream::new(1, metadata(), start, TimeOrigin::CaptureStart);
    let mut late = single.subscribe();
    for n in 0..2 {
        assert!(single.push(
            identity(n),
            start,
            ConfigRevision::INITIAL,
            None,
            dto(),
            None
        ));
    }
    single.close();
    let got = tokio::time::timeout(Duration::from_secs(1), late.recv())
        .await
        .expect("读尾帧")
        .expect("最新事件");
    assert_eq!(got.event().identity().seq().get(), 1);
    assert_eq!(late.take_skipped(), 1);
}
