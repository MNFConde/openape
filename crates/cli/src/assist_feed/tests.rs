use super::*;
use std::net::Ipv4Addr;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

fn event(seq: u64) -> FeedEvent {
    FeedEvent {
        seq,
        at_ms: seq.saturating_mul(10),
        source: openape_proto::assist_feed::EventSource::Human,
        action: openape_proto::assist_feed::EventAction::Observed,
        task: None,
        operation: None,
        progress: None,
    }
}

fn test_config() -> FeedConfig {
    FeedConfig {
        write_timeout: Duration::from_millis(100),
        idle_timeout: Duration::from_secs(2),
        max_frame_bytes: 64 * 1024,
    }
}

async fn approved_loopback_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("监听");
    let address = listener.local_addr().expect("地址");
    let client = TcpStream::connect(address).await.expect("连接");
    let (server, _) = listener.accept().await.expect("接受");
    drop(listener);
    (server, client)
}

fn snapshot(seqs: &[u64], truncated: bool) -> FeedFrame {
    FeedFrame::Snapshot {
        schema_version: SCHEMA_VERSION,
        watermark: seqs.last().copied().unwrap_or(0),
        truncated,
        events: seqs.iter().copied().map(event).collect(),
    }
}

fn update(seq: u64) -> FeedFrame {
    FeedFrame::Event {
        schema_version: SCHEMA_VERSION,
        watermark: seq,
        event: event(seq),
    }
}

fn gap(from_seq: u64, to_seq: u64, reason: GapReason) -> FeedFrame {
    FeedFrame::Gap {
        schema_version: SCHEMA_VERSION,
        from_seq,
        to_seq,
        watermark: to_seq,
        reason,
    }
}

#[test]
fn timeouts_and_frame_limit_are_checked_independently() {
    let config = FeedConfig {
        write_timeout: MAX_TIMEOUT,
        idle_timeout: MAX_TIMEOUT,
        max_frame_bytes: MAX_FRAME_BYTES,
    };
    assert_eq!(config.validate(), Ok(()));
    for invalid in [
        FeedConfig {
            write_timeout: Duration::ZERO,
            ..config
        },
        FeedConfig {
            idle_timeout: MAX_TIMEOUT + Duration::from_secs(1),
            ..config
        },
        FeedConfig {
            max_frame_bytes: MIN_FRAME_BYTES - 1,
            ..config
        },
    ] {
        assert_eq!(invalid.validate(), Err(FeedError::InvalidConfig));
    }
}

#[test]
fn initial_snapshot_is_delivered_once_and_older_snapshots_require_reapproval() {
    let mut state = ClientState::new(None);
    let initial = snapshot(&[1, 2], false);
    assert_eq!(
        state.consume(initial.clone()).unwrap(),
        std::slice::from_ref(&initial)
    );
    assert!(state.consume(initial).unwrap().is_empty());
    assert_eq!(
        state.consume(snapshot(&[1], false)),
        Err(FeedError::SequenceReset)
    );
    let summary = state.delivered;
    assert_eq!(summary.watermark, 2);
    assert_eq!(summary.frames, 1);
    assert_eq!(summary.events, 2);
    assert_eq!(summary.duplicates, 1);
    assert!(!summary.truncated);
}

#[test]
fn only_the_leading_gap_of_a_truncated_resume_is_truncated() {
    let mut state = ClientState::new(Some(5));
    assert_eq!(
        state.consume(snapshot(&[8, 11], true)).unwrap(),
        [
            gap(6, 7, GapReason::Truncated),
            update(8),
            gap(9, 10, GapReason::Missed),
            update(11),
        ]
    );
    assert!(state.consume(update(11)).unwrap().is_empty());
    let summary = state.delivered;
    assert_eq!(summary.watermark, 11);
    assert_eq!(summary.frames, 4);
    assert_eq!(summary.events, 2);
    assert_eq!(summary.gaps, 2);
    assert_eq!(summary.duplicates, 1);
    assert!(summary.truncated);
}

#[test]
fn initial_gap_establishes_resume_point_even_when_replayed() {
    let mut state = ClientState::new(None);
    let missing = gap(1, 3, GapReason::Missed);
    assert_eq!(
        state.consume(missing.clone()).unwrap(),
        std::slice::from_ref(&missing)
    );
    assert!(state.consume(missing).unwrap().is_empty());
    assert_eq!(
        state.consume(snapshot(&[5], false)).unwrap(),
        [gap(4, 4, GapReason::Missed), update(5)]
    );
    assert_eq!(state.delivered.duplicates, 1);
    assert_eq!(state.delivered.gaps, 2);
}

async fn serve_frames(server: &mut TcpStream, after_seq: Option<u64>, frames: &[FeedFrame]) {
    let config = test_config();
    let request: SubscribeRequest =
        read_json_line(&mut BufReader::new(&mut *server), config.max_frame_bytes)
            .await
            .expect("订阅请求");
    assert_eq!(request, SubscribeRequest::new(after_seq));
    for frame in frames {
        write_async_line(server, frame, config.max_frame_bytes, config.write_timeout)
            .await
            .expect("写出测试帧");
    }
}

#[tokio::test]
async fn finish_requires_a_received_frame_and_matching_watermark() {
    let initial = snapshot(&[1], false);
    for (expected, watermark, valid) in [
        (vec![], 0, false),
        (vec![initial.clone()], 2, false),
        (vec![initial], 1, true),
    ] {
        let (mut server, client) = approved_loopback_pair().await;
        let mut frames = expected.clone();
        frames.push(FeedFrame::Finished {
            schema_version: SCHEMA_VERSION,
            watermark,
        });
        let (_handle, stop) = stop_channel();
        let mut received = Vec::new();
        let follow = follow_approved(client, None, stop, test_config(), |frame| {
            received.push(frame.clone());
            Ok(())
        });
        let (result, ()) = tokio::join!(follow, serve_frames(&mut server, None, &frames));
        assert_eq!(received, expected);
        if valid {
            let summary = result.expect("单帧后正常结束");
            assert_eq!(summary.watermark, 1);
            assert_eq!(summary.frames, 1);
        } else {
            assert_eq!(result, Err(FeedError::Protocol));
        }
    }
}

#[tokio::test]
async fn approved_client_streams_resume_gap_heartbeat_and_stops() {
    let (mut server_stream, client_stream) = approved_loopback_pair().await;
    let (done_tx, done_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let frames = [
            snapshot(&[1, 2], false),
            gap(3, 3, GapReason::Missed),
            update(4),
            FeedFrame::Heartbeat {
                schema_version: SCHEMA_VERSION,
                watermark: 4,
            },
        ];
        serve_frames(&mut server_stream, Some(1), &frames).await;
        let _ = done_rx.await;
    });

    let config = test_config();
    let (stop_tx, stop) = stop_channel();
    let stop_from_callback = stop_tx.clone();
    let (frame_tx, mut frame_rx) = mpsc::unbounded_channel();
    let client = tokio::spawn(follow_approved(
        client_stream,
        Some(1),
        stop,
        config,
        move |frame| {
            frame_tx
                .send(frame.clone())
                .map_err(|_| FeedError::Output)?;
            if matches!(frame, FeedFrame::Heartbeat { .. }) {
                stop_from_callback.stop();
            }
            Ok(())
        },
    ));
    let summary = tokio::time::timeout(Duration::from_secs(2), client)
        .await
        .expect("客户端停止")
        .expect("客户端任务")
        .expect("订阅成功");
    let _ = done_tx.send(());
    server.await.expect("服务端任务");

    let mut frames = Vec::new();
    while let Ok(frame) = frame_rx.try_recv() {
        frames.push(frame);
    }
    assert_eq!(
        frames,
        vec![
            update(2),
            gap(3, 3, GapReason::Missed),
            update(4),
            FeedFrame::Heartbeat {
                schema_version: SCHEMA_VERSION,
                watermark: 4,
            },
        ]
    );
    assert_eq!(summary.watermark, 4);
    assert_eq!(summary.frames, 4);
    assert_eq!(summary.events, 2);
    assert_eq!(summary.duplicates, 1);
    assert_eq!(summary.gaps, 1);
    assert_eq!(summary.heartbeats, 1);
}

#[tokio::test]
async fn idle_timeout_returns_fixed_error() {
    let (server_stream, client_stream) = approved_loopback_pair().await;
    let (done_tx, done_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (read_half, write_half) = server_stream.into_split();
        let mut reader = BufReader::new(read_half);
        let _request: SubscribeRequest = read_json_line(&mut reader, 4096).await.expect("请求");
        let _ = done_rx.await;
        drop(write_half);
    });

    let config = FeedConfig {
        idle_timeout: Duration::from_millis(30),
        ..test_config()
    };
    let (_stop_tx, stop) = stop_channel();
    let error = tokio::time::timeout(
        Duration::from_secs(2),
        follow_approved(client_stream, None, stop, config, |_| Ok(())),
    )
    .await
    .expect("外层超时")
    .expect_err("应空闲超时");
    assert_eq!(error, FeedError::IdleTimeout);
    let _ = done_tx.send(());
    server.await.expect("服务端任务");
}

#[tokio::test]
async fn client_stop_before_request_returns_summary() {
    for after_seq in [None, Some(7)] {
        let (server, client) = approved_loopback_pair().await;
        let (handle, stop) = stop_channel();
        assert!(!stop.is_stopped());
        if after_seq.is_some() {
            handle.stop();
        } else {
            drop(handle);
        }
        assert!(stop.is_stopped());
        let summary = follow_approved(client, after_seq, stop, test_config(), |_| {
            Err(FeedError::Output)
        })
        .await
        .expect("停止应正常返回");
        assert_eq!(
            summary,
            ClientSummary {
                watermark: after_seq.unwrap_or(0),
                frames: 0,
                events: 0,
                duplicates: 0,
                gaps: 0,
                heartbeats: 0,
                truncated: false,
            }
        );
        assert!(BufReader::new(server).fill_buf().await.unwrap().is_empty());
    }
}

#[test]
fn cli_line_writer_is_bounded_and_emits_only_sanitized_frame() {
    let frame = FeedFrame::Snapshot {
        schema_version: SCHEMA_VERSION,
        watermark: 1,
        truncated: false,
        events: vec![event(1)],
    };
    let mut output = Vec::new();
    write_frame_line(&mut output, &frame, MIN_FRAME_BYTES).expect("写出 JSON Line");
    assert_eq!(output.last(), Some(&b'\n'));
    let parsed: FeedFrame = serde_json::from_slice(&output[..output.len() - 1]).expect("可解析");
    assert_eq!(parsed, frame);
    assert_eq!(
        write_frame_line(&mut output, &frame, 1),
        Err(FeedError::InvalidConfig)
    );
    assert!(is_loopback(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert!(!is_loopback(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1))));
}

impl ClientState {
    fn consume(&mut self, frame: FeedFrame) -> Result<Vec<FeedFrame>, FeedError> {
        let frames = self.accept(frame)?;
        for frame in &frames {
            self.delivered.record(frame);
        }
        Ok(frames)
    }
}

#[tokio::test]
async fn stop_mid_snapshot_resumes_after_only_the_delivered_gap() {
    let mut after = Some(1);
    for expected in [gap(2, 3, GapReason::Missed), update(4), update(5)] {
        let (mut server, client) = approved_loopback_pair().await;
        let (handle, stop) = stop_channel();
        let send = async {
            serve_frames(&mut server, after, &[snapshot(&[4, 5], false)]).await;
        };
        let receive = follow_approved(client, after, stop, test_config(), |frame| {
            assert_eq!(frame, &expected);
            handle.stop();
            Ok(())
        });
        let ((), result) = tokio::join!(send, receive);
        let summary = result.unwrap();
        let is_gap = matches!(expected, FeedFrame::Gap { .. });
        assert_eq!(summary.frames, 1);
        assert_eq!(summary.gaps, u64::from(is_gap));
        assert_eq!(summary.events, u64::from(!is_gap));
        assert_eq!(
            summary.watermark,
            if is_gap { 3 } else { after.unwrap() + 1 }
        );
        after = Some(summary.watermark);
    }
}

#[tokio::test]
async fn unchanged_truncated_snapshot_can_finish_without_heartbeat() {
    let (mut server, client) = approved_loopback_pair().await;
    let (_handle, stop) = stop_channel();
    let frames = [
        snapshot(&[4], true),
        FeedFrame::Finished {
            schema_version: SCHEMA_VERSION,
            watermark: 4,
        },
    ];
    let follow = follow_approved(client, Some(4), stop, test_config(), |_| {
        Err(FeedError::Output)
    });
    let (result, ()) = tokio::join!(follow, serve_frames(&mut server, Some(4), &frames));
    let summary = result.expect("同水位快照允许正常结束");
    assert_eq!(summary.watermark, 4);
    assert_eq!(summary.frames, 0);
    assert_eq!(summary.duplicates, 1);
    assert!(summary.truncated);
}
