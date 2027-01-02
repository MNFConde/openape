//! 协作订阅的行预算、断帧、水位和缺口。
use openape_proto::assist_feed::*;
fn event(seq: u64) -> FeedEvent {
    FeedEvent {
        seq,
        at_ms: 0,
        source: EventSource::Human,
        action: EventAction::Confirmed,
        task: None,
        operation: None,
        progress: None,
    }
}
#[test]
fn exactly_one_line_counts_terminator_and_preserves_partial_input() {
    assert_eq!(encode_json_line(&12, 3), Ok(b"12\n".to_vec()));
    assert_eq!(encode_json_line(&12, 2), Err(WireError::FrameTooLarge));
    for line in [b"".as_slice(), b"\n", b"\r", b"\r\n"] {
        assert_eq!(decode_json_line::<u8>(line, 3), Err(WireError::InvalidJson));
    }
    assert_eq!(decode_json_line::<u8>(b"12", 2), Ok(12));
    assert_eq!(decode_json_line::<u8>(b"7\r\n", 3), Ok(7));
    let mut reader = JsonLine::new(3).expect("容量");
    assert_eq!(reader.push::<u8>(b"1"), Ok((1, None)));
    assert_eq!(reader.push::<u8>(b"23\n"), Err(WireError::FrameTooLarge));
    assert_eq!(reader.push::<u8>(b"2\n"), Ok((2, Some(12))));
}
#[test]
fn only_strictly_ordered_snapshots_end_at_the_declared_watermark() {
    for (seqs, watermark, ok) in [
        (vec![], 0, true),
        (vec![], 1, false),
        (vec![1, 1], 1, false),
        (vec![0], 0, false),
        (vec![1, 3], 2, false),
        ((1..=32).collect(), 32, true),
        ((1..=33).collect(), 33, false),
    ] {
        let frame = FeedFrame::Snapshot {
            schema_version: SCHEMA_VERSION,
            watermark,
            truncated: false,
            events: seqs.into_iter().map(event).collect(),
        };
        assert_eq!(
            validate_frame(&frame),
            if ok {
                Ok(())
            } else {
                Err(WireError::InvalidFrame)
            }
        );
    }
}
#[test]
fn subscription_and_live_boundaries() {
    use FeedFrame::*;
    let v = SCHEMA_VERSION;
    validate_subscribe_request(&SubscribeRequest::new(None)).expect("订阅");
    for (schema_version, ok) in [(v, true), (v + 1, false)] {
        for frame in [
            Event {
                schema_version,
                event: event(1),
                watermark: 1,
            },
            Snapshot {
                schema_version,
                watermark: 1,
                truncated: false,
                events: vec![event(1)],
            },
            Gap {
                schema_version,
                from_seq: 1,
                to_seq: 1,
                watermark: 1,
                reason: GapReason::Missed,
            },
            Heartbeat {
                schema_version,
                watermark: 0,
            },
            Finished {
                schema_version,
                watermark: 1,
            },
        ] {
            let line = encode_json_line(&frame, 1024).expect("编码");
            let decoded = decode_json_line::<FeedFrame>(&line, 1024).expect("解码");
            assert_eq!(
                validate_frame(&decoded),
                if ok {
                    Ok(())
                } else {
                    Err(WireError::InvalidFrame)
                }
            );
        }
    }
    for frame in [
        Event {
            schema_version: v,
            event: event(0),
            watermark: 0,
        },
        Gap {
            schema_version: v,
            from_seq: 0,
            to_seq: 1,
            watermark: 1,
            reason: GapReason::Missed,
        },
        Gap {
            schema_version: v,
            from_seq: 1,
            to_seq: 2,
            watermark: 1,
            reason: GapReason::Missed,
        },
    ] {
        assert_eq!(validate_frame(&frame), Err(WireError::InvalidFrame));
    }
}
