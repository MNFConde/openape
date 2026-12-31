//! 显式人工批准后的只读操作事件发送端。
//!
//! 服务端只接受 [`HistorySnapshot`]，按共享线协议重建白名单事件，并直接复用
//! 已经人工批准的同一条回环 `TcpStream`。本模块不创建监听器，也不再次连接
//! 新端口。

use super::HistorySnapshot;
use openape_proto::assist_feed::{
    FeedEvent, FeedFrame, GapReason, MAX_EVENTS, MAX_FRAME_BYTES, MIN_FRAME_BYTES, SCHEMA_VERSION,
    SubscribeRequest, WireError, decode_json_line, encode_json_line, events_are_valid,
    validate_frame, validate_subscribe_request,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fmt;
use std::net::IpAddr;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, tcp::OwnedReadHalf, tcp::OwnedWriteHalf};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

const MAX_HISTORY_BYTES: usize = 256 * 1024;
const MAX_TIMEOUT: Duration = Duration::from_secs(3600);

/// 发送端连接与传输限制。
#[derive(Debug, Clone)]
pub struct FeedConfig {
    /// 服务端等待订阅请求的时限。
    pub request_timeout: Duration,
    /// 单帧写入与刷新时限。
    pub write_timeout: Duration,
    /// 服务端无事件时发送心跳的间隔。
    pub heartbeat: Duration,
    /// 单条 JSON Line 的最大字节数，包含换行符。
    pub max_frame_bytes: usize,
}

impl Default for FeedConfig {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(2),
            write_timeout: Duration::from_secs(2),
            heartbeat: Duration::from_secs(5),
            max_frame_bytes: 64 * 1024,
        }
    }
}

impl FeedConfig {
    /// 校验所有时限与帧大小上限。
    pub fn validate(&self) -> Result<(), FeedError> {
        let positive = |duration: Duration| !duration.is_zero() && duration <= MAX_TIMEOUT;
        if !positive(self.request_timeout)
            || !positive(self.write_timeout)
            || !positive(self.heartbeat)
            || !(MIN_FRAME_BYTES..=MAX_FRAME_BYTES).contains(&self.max_frame_bytes)
        {
            return Err(FeedError::InvalidConfig);
        }
        Ok(())
    }
}

/// 不含底层输入、路径或原始帧内容的固定发送端错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedError {
    /// 配置中的时限或帧大小越界。
    InvalidConfig,
    /// 传入连接的本端或对端地址不是回环地址。
    NonLoopback,
    /// 订阅请求为空、字段未知或版本不符。
    InvalidRequest,
    /// 传入的 [`HistorySnapshot`] 不符合当前白名单形状。
    InvalidSnapshot,
    /// JSON Line 超过配置的大小上限。
    FrameTooLarge,
    /// 等待订阅请求超时。
    RequestTimeout,
    /// 写出一帧超时。
    WriteTimeout,
    /// 对端关闭或底层读写失败。
    Disconnected,
    /// 对端帧不符合协议或不满足水位约束。
    Protocol,
    /// 客户端水位高于服务端，必须重新批准并重新建立基线。
    SequenceReset,
}

impl FeedError {
    /// 固定中文错误文案，不回显底层数据。
    pub const fn message(self) -> &'static str {
        match self {
            Self::InvalidConfig => "订阅配置无效",
            Self::NonLoopback => "只允许本机回环连接",
            Self::InvalidRequest => "订阅请求无效",
            Self::InvalidSnapshot => "操作历史摘要无效",
            Self::FrameTooLarge => "订阅帧超过大小上限",
            Self::RequestTimeout => "等待订阅请求超时",
            Self::WriteTimeout => "发送订阅帧超时",
            Self::Disconnected => "订阅连接已断开",
            Self::Protocol => "订阅协议错误",
            Self::SequenceReset => "订阅序号已回退，需重新人工批准",
        }
    }
}

impl fmt::Display for FeedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str((*self).message())
    }
}

impl std::error::Error for FeedError {}

/// 创建一次发送会话的停止信号。
#[must_use]
pub fn stop_channel() -> (FeedStopHandle, FeedStop) {
    let (handle, signal) = watch::channel(false);
    (FeedStopHandle { inner: handle }, FeedStop { inner: signal })
}

/// 只读停止端，可在服务端循环中等待。
#[derive(Debug, Clone)]
pub struct FeedStop {
    inner: watch::Receiver<bool>,
}

impl FeedStop {
    /// 是否已经显式停止，或停止句柄已全部丢弃。
    pub fn is_stopped(&self) -> bool {
        *self.inner.borrow() || self.inner.has_changed().is_err()
    }

    /// 等待显式停止；停止句柄被丢弃也会结束等待。
    pub async fn wait(&mut self) {
        loop {
            if *self.inner.borrow() {
                return;
            }
            if self.inner.changed().await.is_err() {
                return;
            }
        }
    }
}

/// 停止句柄；触发后不能恢复同一次会话。
#[derive(Debug, Clone)]
pub struct FeedStopHandle {
    inner: watch::Sender<bool>,
}

impl FeedStopHandle {
    /// 请求发送端循环结束；重复调用无副作用。
    pub fn stop(&self) {
        let _ = self.inner.send(true);
    }

    /// 是否已经发出停止请求。
    pub fn is_stopped(&self) -> bool {
        *self.inner.borrow()
    }
}

/// 服务端正常结束原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerEnd {
    /// 收到显式停止信号。
    Stopped,
    /// 摘要更新通道关闭。
    SourceClosed,
}

/// 服务端长连接摘要。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerSummary {
    /// 正常结束原因。
    pub end: ServerEnd,
    /// 结束时服务端水位，可用于下一次人工批准后的续传提示。
    pub watermark: u64,
    /// 成功写出的帧总数。
    pub frames: u64,
    /// 成功写出的增量事件帧数。
    pub events: u64,
    /// 成功写出的缺口帧数。
    pub gaps: u64,
    /// 成功写出的心跳帧数。
    pub heartbeats: u64,
    /// 被忽略的过期摘要次数。
    pub stale_snapshots: u64,
}

impl ServerSummary {
    fn stopped(watermark: u64, stale_snapshots: u64) -> Self {
        Self {
            end: ServerEnd::Stopped,
            watermark,
            frames: 0,
            events: 0,
            gaps: 0,
            heartbeats: 0,
            stale_snapshots,
        }
    }
}

/// 在已经人工批准并保持打开的同一条回环连接上提供只读事件订阅。
///
/// 调用方必须把用于本次批准请求的原始 `TcpStream` 直接移交进来，不得在批准后
/// 新建监听器、接受第二条连接或把连接替换为另一条回环连接。本函数只校验本端与
/// 对端地址都是回环地址，不会重新认证连接来源。`updates` 由桌面在
/// [`HistorySnapshot::capture`] 后持续送入，通道关闭会结束会话。
pub async fn serve_approved(
    stream: TcpStream,
    initial: HistorySnapshot,
    updates: mpsc::Receiver<HistorySnapshot>,
    stop: FeedStop,
    config: FeedConfig,
) -> Result<ServerSummary, FeedError> {
    config.validate()?;
    validate_loopback_stream(&stream)?;
    let state = FeedState::new(initial)?;
    let (read_half, write_half) = stream.into_split();
    serve_connected(
        BufReader::new(read_half),
        write_half,
        state,
        updates,
        stop,
        config,
    )
    .await
}

async fn serve_connected(
    mut reader: BufReader<OwnedReadHalf>,
    mut writer: OwnedWriteHalf,
    mut state: FeedState,
    mut updates: mpsc::Receiver<HistorySnapshot>,
    mut stop: FeedStop,
    config: FeedConfig,
) -> Result<ServerSummary, FeedError> {
    let request: SubscribeRequest = tokio::select! {
        biased;
        _ = stop.wait() => {
            return Ok(ServerSummary::stopped(state.watermark, state.stale_snapshots));
        }
        result = tokio::time::timeout(
            config.request_timeout,
            read_json_line(
                &mut reader,
                config.max_frame_bytes,
                FeedError::InvalidRequest,
            ),
        ) => match result {
            Err(_) => return Err(FeedError::RequestTimeout),
            Ok(Err(error)) => return Err(error),
            Ok(Ok(request)) => request,
        },
    };
    validate_subscribe_request(&request).map_err(|_| FeedError::InvalidRequest)?;

    let mut counts = SentCounts::default();
    let snapshot = state.snapshot_frame();
    send_server_frame(&mut writer, &snapshot, &config, &mut counts).await?;
    if request
        .after_seq
        .is_some_and(|after| after > state.watermark)
    {
        return Err(FeedError::SequenceReset);
    }

    let mut heartbeat_at = Instant::now() + config.heartbeat;
    loop {
        tokio::select! {
            biased;
            _ = stop.wait() => {
                return Ok(counts.summary(
                    ServerEnd::Stopped,
                    state.watermark,
                    state.stale_snapshots,
                ));
            }
            _ = reader.fill_buf() => return Err(FeedError::Disconnected),
            _ = tokio::time::sleep_until(heartbeat_at) => {
                let frame = FeedFrame::Heartbeat {
                    schema_version: SCHEMA_VERSION,
                    watermark: state.watermark,
                };
                send_server_frame(&mut writer, &frame, &config, &mut counts).await?;
                heartbeat_at = Instant::now() + config.heartbeat;
            }
            update = updates.recv() => match update {
                Some(snapshot) => {
                    let frames = state.publish(snapshot)?;
                    if !frames.is_empty() {
                        for frame in frames {
                            send_server_frame(&mut writer, &frame, &config, &mut counts).await?;
                            // 缺口后的事件不能作为连续观察结果交给 AI。以缺口末尾关闭本次授权。
                            if let FeedFrame::Gap { watermark, .. } = frame {
                                let finished = FeedFrame::Finished { schema_version: SCHEMA_VERSION, watermark };
                                send_server_frame(&mut writer, &finished, &config, &mut counts).await?;
                                return Ok(counts.summary(ServerEnd::Stopped, watermark, state.stale_snapshots));
                            }
                        }
                        heartbeat_at = Instant::now() + config.heartbeat;
                    }
                }
                None => {
                    let frame = FeedFrame::Finished { schema_version: SCHEMA_VERSION, watermark: state.watermark };
                    send_server_frame(&mut writer, &frame, &config, &mut counts).await?;
                    return Ok(counts.summary(
                        ServerEnd::SourceClosed,
                        state.watermark,
                        state.stale_snapshots,
                    ));
                }
            },
        }
    }
}

fn validate_loopback_stream(stream: &TcpStream) -> Result<(), FeedError> {
    let local = stream.local_addr().map_err(|_| FeedError::Disconnected)?;
    let peer = stream.peer_addr().map_err(|_| FeedError::Disconnected)?;
    if !is_loopback(local.ip()) || !is_loopback(peer.ip()) {
        return Err(FeedError::NonLoopback);
    }
    Ok(())
}

fn is_loopback(ip: IpAddr) -> bool {
    ip.is_loopback()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotWire {
    schema_version: u32,
    truncated: bool,
    last_seq: Option<u64>,
    events: Vec<FeedEvent>,
}

#[derive(Debug)]
struct ParsedSnapshot {
    truncated: bool,
    watermark: u64,
    events: Vec<FeedEvent>,
}

impl ParsedSnapshot {
    fn from_history(snapshot: &HistorySnapshot) -> Result<Self, FeedError> {
        if snapshot.0.len() > MAX_HISTORY_BYTES {
            return Err(FeedError::InvalidSnapshot);
        }
        let wire: SnapshotWire =
            serde_json::from_str(&snapshot.0).map_err(|_| FeedError::InvalidSnapshot)?;
        if wire.schema_version != SCHEMA_VERSION || !events_are_valid(&wire.events, MAX_EVENTS) {
            return Err(FeedError::InvalidSnapshot);
        }
        match (wire.last_seq, wire.events.last()) {
            (None, None) => {}
            (Some(last), Some(event)) if last == event.seq => {}
            _ => return Err(FeedError::InvalidSnapshot),
        }
        let watermark = wire.events.last().map_or(0, |event| event.seq);
        Ok(Self {
            truncated: wire.truncated,
            watermark,
            events: wire.events,
        })
    }
}

#[derive(Debug)]
struct FeedState {
    watermark: u64,
    truncated: bool,
    retained: VecDeque<FeedEvent>,
    stale_snapshots: u64,
}

impl FeedState {
    fn new(initial: HistorySnapshot) -> Result<Self, FeedError> {
        let parsed = ParsedSnapshot::from_history(&initial)?;
        let retained = parsed.events.into_iter().collect::<VecDeque<_>>();
        Ok(Self {
            watermark: parsed.watermark,
            truncated: parsed.truncated,
            retained,
            stale_snapshots: 0,
        })
    }

    fn snapshot_frame(&self) -> FeedFrame {
        FeedFrame::Snapshot {
            schema_version: SCHEMA_VERSION,
            watermark: self.watermark,
            truncated: self.truncated,
            events: self.retained.iter().cloned().collect(),
        }
    }

    fn publish(&mut self, snapshot: HistorySnapshot) -> Result<Vec<FeedFrame>, FeedError> {
        let next = ParsedSnapshot::from_history(&snapshot)?;
        if next.watermark <= self.watermark {
            self.stale_snapshots = self.stale_snapshots.saturating_add(1);
            return Ok(Vec::new());
        }

        let next_truncated = next.truncated;
        self.truncated |= next_truncated;
        let new_events = next
            .events
            .into_iter()
            .filter(|event| event.seq > self.watermark)
            .collect::<Vec<_>>();
        if new_events.is_empty() {
            return Err(FeedError::Protocol);
        }

        let mut frames = Vec::new();
        let mut first_new = true;
        for event in new_events {
            let expected = self.watermark.checked_add(1).ok_or(FeedError::Protocol)?;
            if event.seq > expected {
                let reason = if first_new && next_truncated {
                    GapReason::Truncated
                } else {
                    GapReason::Missed
                };
                frames.push(FeedFrame::Gap {
                    schema_version: SCHEMA_VERSION,
                    from_seq: expected,
                    to_seq: event.seq - 1,
                    watermark: event.seq - 1,
                    reason,
                });
            }
            first_new = false;
            self.watermark = event.seq;
            self.retain(event.clone());
            frames.push(FeedFrame::Event {
                schema_version: SCHEMA_VERSION,
                watermark: event.seq,
                event,
            });
        }
        Ok(frames)
    }

    fn retain(&mut self, event: FeedEvent) {
        if self.retained.len() >= MAX_EVENTS {
            self.retained.pop_front();
            self.truncated = true;
        }
        self.retained.push_back(event);
    }
}

#[derive(Default)]
struct SentCounts {
    frames: u64,
    events: u64,
    gaps: u64,
    heartbeats: u64,
}

impl SentCounts {
    fn record(&mut self, frame: &FeedFrame) {
        self.frames = self.frames.saturating_add(1);
        match frame {
            FeedFrame::Event { .. } => {
                self.events = self.events.saturating_add(1);
            }
            FeedFrame::Gap { .. } => {
                self.gaps = self.gaps.saturating_add(1);
            }
            FeedFrame::Heartbeat { .. } => {
                self.heartbeats = self.heartbeats.saturating_add(1);
            }
            FeedFrame::Snapshot { .. } | FeedFrame::Finished { .. } => {}
        }
    }

    const fn summary(self, end: ServerEnd, watermark: u64, stale_snapshots: u64) -> ServerSummary {
        ServerSummary {
            end,
            watermark,
            frames: self.frames,
            events: self.events,
            gaps: self.gaps,
            heartbeats: self.heartbeats,
            stale_snapshots,
        }
    }
}

async fn send_server_frame(
    writer: &mut OwnedWriteHalf,
    frame: &FeedFrame,
    config: &FeedConfig,
    counts: &mut SentCounts,
) -> Result<(), FeedError> {
    validate_frame(frame).map_err(|_| FeedError::Protocol)?;
    write_async_line(writer, frame, config.max_frame_bytes, config.write_timeout).await?;
    counts.record(frame);
    Ok(())
}

fn map_write_error(error: WireError) -> FeedError {
    match error {
        WireError::InvalidLimit => FeedError::InvalidConfig,
        WireError::FrameTooLarge => FeedError::FrameTooLarge,
        _ => FeedError::Protocol,
    }
}

fn map_read_error(error: WireError, parse_error: FeedError) -> FeedError {
    match error {
        WireError::InvalidLimit => FeedError::InvalidConfig,
        WireError::FrameTooLarge => FeedError::FrameTooLarge,
        _ => parse_error,
    }
}

enum LineError {
    Eof,
    Incomplete,
    TooLarge,
    Io,
}

async fn read_line_bounded<R>(reader: &mut R, limit: usize) -> Result<Vec<u8>, LineError>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(|_| LineError::Io)?;
        if available.is_empty() {
            return if line.is_empty() {
                Err(LineError::Eof)
            } else {
                Err(LineError::Incomplete)
            };
        }
        if let Some(position) = available.iter().position(|byte| *byte == b'\n') {
            let count = position + 1;
            if line.len().saturating_add(count) > limit {
                return Err(LineError::TooLarge);
            }
            line.extend_from_slice(&available[..count]);
            reader.consume(count);
            return Ok(line);
        }
        let count = available.len();
        if line.len().saturating_add(count) > limit {
            return Err(LineError::TooLarge);
        }
        line.extend_from_slice(available);
        reader.consume(count);
    }
}

async fn read_json_line<R, T>(
    reader: &mut R,
    limit: usize,
    parse_error: FeedError,
) -> Result<T, FeedError>
where
    R: AsyncBufRead + Unpin,
    T: DeserializeOwned,
{
    let line = read_line_bounded(reader, limit)
        .await
        .map_err(|error| match error {
            LineError::TooLarge => FeedError::FrameTooLarge,
            LineError::Eof | LineError::Incomplete | LineError::Io => FeedError::Disconnected,
        })?;
    decode_json_line(&line, limit).map_err(|error| map_read_error(error, parse_error))
}

async fn write_async_line<W, T>(
    writer: &mut W,
    value: &T,
    max_frame_bytes: usize,
    write_timeout: Duration,
) -> Result<(), FeedError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = encode_json_line(value, max_frame_bytes).map_err(map_write_error)?;
    match tokio::time::timeout(write_timeout, async {
        writer.write_all(&bytes).await?;
        writer.flush().await
    })
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(FeedError::Disconnected),
        Err(_) => Err(FeedError::WriteTimeout),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::net::Ipv4Addr;
    use tokio::net::TcpListener;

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

    fn history(events: Vec<FeedEvent>, last_seq: Option<u64>, truncated: bool) -> HistorySnapshot {
        let raw = json!({
            "schema_version": SCHEMA_VERSION,
            "truncated": truncated,
            "last_seq": last_seq,
            "events": events,
        });
        HistorySnapshot(raw.to_string())
    }

    fn test_config() -> FeedConfig {
        FeedConfig {
            request_timeout: Duration::from_millis(200),
            write_timeout: Duration::from_millis(100),
            heartbeat: Duration::from_millis(15),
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

    async fn next_frame(
        reader: &mut BufReader<OwnedReadHalf>,
        max_frame_bytes: usize,
    ) -> FeedFrame {
        tokio::time::timeout(
            Duration::from_secs(2),
            read_json_line::<_, FeedFrame>(reader, max_frame_bytes, FeedError::Protocol),
        )
        .await
        .expect("等待测试帧")
        .expect("测试帧")
    }

    #[test]
    fn history_whitelist_rejects_sensitive_fields_and_real_snapshot_is_safe() {
        let raw = json!({
            "schema_version": SCHEMA_VERSION,
            "truncated": false,
            "last_seq": 1,
            "events": [{
                "seq": 1,
                "at_ms": 10,
                "source": "human",
                "action": "connected",
                "task": null,
                "operation": null,
                "progress": null,
                "path": "/secret",
            }],
        });
        let error = FeedState::new(HistorySnapshot(raw.to_string())).expect_err("额外字段必须拒绝");
        assert_eq!(error, FeedError::InvalidSnapshot);
        assert!(!error.message().contains("/secret"));

        let mut safety = openape_workbench::takeover::Safety::new();
        safety.connect(1);
        let state = FeedState::new(HistorySnapshot::capture(&safety)).expect("摘要应可解析");
        let encoded = serde_json::to_string(&state.snapshot_frame()).expect("可序列化");
        assert!(encoded.contains("\"action\":\"connected\""));
        for forbidden in ["detail", "summary", "path", "targets", "result", "name"] {
            assert!(!encoded.contains(forbidden), "不应出现 {forbidden}");
        }
    }

    #[test]
    fn server_state_dedupes_watermarks_gaps_and_retains_bounded_window() {
        let mut state =
            FeedState::new(history(vec![event(1), event(2)], Some(2), false)).expect("初始摘要");
        let pushed = state
            .publish(history(vec![event(1), event(2), event(4)], Some(4), false))
            .expect("更新摘要");
        assert_eq!(
            pushed,
            vec![
                FeedFrame::Gap {
                    schema_version: SCHEMA_VERSION,
                    from_seq: 3,
                    to_seq: 3,
                    watermark: 3,
                    reason: GapReason::Missed,
                },
                FeedFrame::Event {
                    schema_version: SCHEMA_VERSION,
                    watermark: 4,
                    event: event(4),
                },
            ]
        );
        assert!(
            state
                .publish(history(vec![event(1), event(2)], Some(2), false))
                .expect("过期摘要")
                .is_empty()
        );
        assert_eq!(state.stale_snapshots, 1);

        let mut bounded = FeedState::new(history((19..=50).map(event).collect(), Some(50), true))
            .expect("截断摘要");
        bounded
            .publish(history((20..=51).map(event).collect(), Some(51), true))
            .expect("推进摘要");
        let FeedFrame::Snapshot {
            watermark,
            truncated,
            events,
            ..
        } = bounded.snapshot_frame()
        else {
            panic!("应为快照");
        };
        assert_eq!(watermark, 51);
        assert!(truncated);
        assert_eq!(events.len(), MAX_EVENTS);
        assert_eq!(events.first().map(|event| event.seq), Some(20));
        assert_eq!(events.last().map(|event| event.seq), Some(51));
    }

    #[tokio::test]
    async fn approved_server_stops_at_gap_before_sending_later_events() {
        let (server_stream, client_stream) = approved_loopback_pair().await;
        let (updates_tx, updates_rx) = mpsc::channel(4);
        let (_server_stop_tx, server_stop) = stop_channel();
        let config = test_config();
        let server = tokio::spawn(serve_approved(
            server_stream,
            history(vec![event(1), event(2)], Some(2), false),
            updates_rx,
            server_stop,
            config.clone(),
        ));

        let (read_half, mut write_half) = client_stream.into_split();
        write_async_line(
            &mut write_half,
            &SubscribeRequest::new(Some(1)),
            config.max_frame_bytes,
            config.write_timeout,
        )
        .await
        .expect("订阅请求");
        let mut reader = BufReader::new(read_half);
        let snapshot = next_frame(&mut reader, config.max_frame_bytes).await;
        assert_eq!(
            snapshot,
            FeedFrame::Snapshot {
                schema_version: SCHEMA_VERSION,
                watermark: 2,
                truncated: false,
                events: vec![event(1), event(2)],
            }
        );

        updates_tx
            .send(history(vec![event(1), event(2), event(4)], Some(4), false))
            .await
            .expect("发送更新");
        loop {
            match next_frame(&mut reader, config.max_frame_bytes).await {
                FeedFrame::Heartbeat { watermark: 2, .. } => continue,
                FeedFrame::Gap {
                    from_seq: 3,
                    to_seq: 3,
                    watermark: 3,
                    reason: GapReason::Missed,
                    ..
                } => break,
                other => panic!("缺口前不得发出后续事件 {other:?}"),
            }
        }
        assert!(matches!(
            next_frame(&mut reader, config.max_frame_bytes).await,
            FeedFrame::Finished { watermark: 3, .. }
        ));
        let summary = tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .expect("服务端停止")
            .expect("服务端任务")
            .expect("服务成功");
        assert_eq!(summary.end, ServerEnd::Stopped);
        assert_eq!(summary.watermark, 3);
        assert_eq!(summary.gaps, 1);
    }

    #[tokio::test]
    async fn server_rejects_higher_client_watermark() {
        let (server_stream, client_stream) = approved_loopback_pair().await;
        let (_updates_tx, updates_rx) = mpsc::channel(1);
        let (_stop_tx, stop) = stop_channel();
        let config = test_config();
        let server = tokio::spawn(serve_approved(
            server_stream,
            history(vec![event(1), event(2)], Some(2), false),
            updates_rx,
            stop,
            config.clone(),
        ));

        let (read_half, mut write_half) = client_stream.into_split();
        write_async_line(
            &mut write_half,
            &SubscribeRequest::new(Some(3)),
            config.max_frame_bytes,
            config.write_timeout,
        )
        .await
        .expect("订阅请求");
        let mut reader = BufReader::new(read_half);
        let snapshot = next_frame(&mut reader, config.max_frame_bytes).await;
        assert!(matches!(snapshot, FeedFrame::Snapshot { watermark: 2, .. }));
        let error = tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .expect("服务端结束")
            .expect("服务端任务")
            .expect_err("应拒绝高水位");
        assert_eq!(error, FeedError::SequenceReset);
    }

    #[tokio::test]
    async fn approved_server_honors_stop_before_request() {
        let (server_stream, _client_stream) = approved_loopback_pair().await;
        let (_updates_tx, updates_rx) = mpsc::channel(1);
        let (stop_tx, stop) = stop_channel();
        stop_tx.stop();
        let summary = serve_approved(
            server_stream,
            history(vec![event(1)], Some(1), false),
            updates_rx,
            stop,
            test_config(),
        )
        .await
        .expect("停止应正常返回");
        assert_eq!(summary.end, ServerEnd::Stopped);
        assert_eq!(summary.watermark, 1);
    }
}
