//! 显式人工批准后的只读协作事件 CLI 接收端。
//!
//! 客户端复用已经人工批准的同一条回环 `TcpStream`，发送水位请求、去重事件、
//! 补齐缺口、刷新空闲超时并消费脱敏帧。本模块不连接新端口，也不自动重连。

use openape_proto::assist_feed::{
    FeedEvent, FeedFrame, GapReason, JsonLine, MAX_FRAME_BYTES, MIN_FRAME_BYTES, SCHEMA_VERSION,
    SubscribeRequest, WireError, encode_json_line, validate_frame, validate_subscribe_request,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fmt;
use std::net::IpAddr;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::watch;

const MAX_TIMEOUT: Duration = Duration::from_secs(3600);

/// 接收端连接与传输限制。
#[derive(Debug, Clone)]
pub struct FeedConfig {
    /// 单帧写入与刷新时限。
    pub write_timeout: Duration,
    /// 客户端无任何帧时判定空闲超时的时限。
    pub idle_timeout: Duration,
    /// 单条 JSON Line 的最大字节数，包含换行符。
    pub max_frame_bytes: usize,
}

impl Default for FeedConfig {
    fn default() -> Self {
        Self {
            write_timeout: Duration::from_secs(2),
            idle_timeout: Duration::from_secs(15),
            max_frame_bytes: 64 * 1024,
        }
    }
}

impl FeedConfig {
    /// 校验所有时限与帧大小上限。
    pub fn validate(&self) -> Result<(), FeedError> {
        let positive = |duration: Duration| !duration.is_zero() && duration <= MAX_TIMEOUT;
        if !positive(self.write_timeout)
            || !positive(self.idle_timeout)
            || !(MIN_FRAME_BYTES..=MAX_FRAME_BYTES).contains(&self.max_frame_bytes)
        {
            return Err(FeedError::InvalidConfig);
        }
        Ok(())
    }
}

/// 不含底层输入、路径或原始帧内容的固定接收端错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedError {
    /// 配置中的时限或帧大小越界。
    InvalidConfig,
    /// 传入连接的本端或对端地址不是回环地址。
    NonLoopback,
    /// JSON Line 超过配置的大小上限。
    FrameTooLarge,
    /// 发送订阅请求超时。
    WriteTimeout,
    /// 客户端连续未收到事件、缺口或心跳。
    IdleTimeout,
    /// 对端关闭或底层读写失败。
    Disconnected,
    /// 对端帧不符合协议或不满足水位约束。
    Protocol,
    /// 客户端水位高于服务端，必须重新批准并重新建立基线。
    SequenceReset,
    /// 本地帧消费者写出失败。
    Output,
}

impl FeedError {
    /// 固定中文错误文案，不回显底层数据。
    pub const fn message(self) -> &'static str {
        match self {
            Self::InvalidConfig => "订阅配置无效",
            Self::NonLoopback => "只允许本机回环连接",
            Self::FrameTooLarge => "订阅帧超过大小上限",
            Self::WriteTimeout => "发送订阅请求超时",
            Self::IdleTimeout => "订阅空闲超时",
            Self::Disconnected => "订阅连接已断开",
            Self::Protocol => "订阅协议错误",
            Self::SequenceReset => "订阅序号已回退，需重新人工批准",
            Self::Output => "订阅帧输出失败",
        }
    }

    /// 供 CLI 或界面帧消费者报告本地写出失败。
    pub const fn output() -> Self {
        Self::Output
    }
}

impl fmt::Display for FeedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str((*self).message())
    }
}

impl std::error::Error for FeedError {}

/// 创建一次接收会话的停止信号。
#[must_use]
pub fn stop_channel() -> (FeedStopHandle, FeedStop) {
    let (handle, signal) = watch::channel(false);
    (FeedStopHandle { inner: handle }, FeedStop { inner: signal })
}

/// 只读停止端，可在客户端循环中等待。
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
    /// 请求客户端循环结束；重复调用无副作用。
    pub fn stop(&self) {
        let _ = self.inner.send(true);
    }

    /// 是否已经发出停止请求。
    pub fn is_stopped(&self) -> bool {
        *self.inner.borrow()
    }
}

/// 客户端长连接摘要。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientSummary {
    /// 结束时客户端水位，可在下一次人工批准后作续传起点。
    pub watermark: u64,
    /// 交给回调的帧数。
    pub frames: u64,
    /// 交给回调的事件条目数。
    pub events: u64,
    /// 被去重或忽略的重复事件与快照次数。
    pub duplicates: u64,
    /// 收到或本地合成的缺口次数。
    pub gaps: u64,
    /// 收到的心跳次数。
    pub heartbeats: u64,
    /// 是否收到截断快照。
    pub truncated: bool,
}

impl ClientSummary {
    fn stopped(after_seq: Option<u64>) -> Self {
        Self {
            watermark: after_seq.unwrap_or(0),
            frames: 0,
            events: 0,
            duplicates: 0,
            gaps: 0,
            heartbeats: 0,
            truncated: false,
        }
    }
}

/// 在已经人工批准的同一条回环连接上请求并消费一次只读订阅。
///
/// 调用方不得重新连接端口或创建第二条连接。`after_seq` 是上一次人工批准会话
/// 结束时的客户端水位。重复事件会被去重；留存窗口不足或更新跳号时，回调先收到
/// [`FeedFrame::Gap`]。断开、空闲超时、停止或 [`FeedError::SequenceReset`]
/// 都会结束本次调用，不自动重连。
pub async fn follow_approved<F>(
    stream: TcpStream,
    after_seq: Option<u64>,
    mut stop: FeedStop,
    config: FeedConfig,
    mut on_frame: F,
) -> Result<ClientSummary, FeedError>
where
    F: FnMut(&FeedFrame) -> Result<(), FeedError>,
{
    config.validate()?;
    validate_loopback_stream(&stream)?;
    let (read_half, mut write_half) = stream.into_split();
    let request = SubscribeRequest::new(after_seq);
    validate_subscribe_request(&request).map_err(|_| FeedError::Protocol)?;
    tokio::select! {
        biased;
        _ = stop.wait() => return Ok(ClientSummary::stopped(after_seq)),
        result = write_async_line(
            &mut write_half,
            &request,
            config.max_frame_bytes,
            config.write_timeout,
        ) => result?,
    }
    let _keep_write_half_open = write_half;
    let mut reader = BufReader::new(read_half);
    let mut state = ClientState::new(after_seq);
    loop {
        if stop.is_stopped() {
            return Ok(state.delivered);
        }
        let read = tokio::time::timeout(
            config.idle_timeout,
            read_json_line::<_, FeedFrame>(&mut reader, config.max_frame_bytes),
        );
        let frame = tokio::select! {
            biased;
            _ = stop.wait() => return Ok(state.delivered),
            result = read => match result {
                Err(_) => return Err(FeedError::IdleTimeout),
                Ok(Err(error)) => return Err(error),
                Ok(Ok(frame)) => frame,
            },
        };
        if let FeedFrame::Finished { watermark, .. } = &frame {
            validate_frame(&frame).map_err(|_| FeedError::Protocol)?;
            if !state.can_finish(*watermark) {
                return Err(FeedError::Protocol);
            }
            return Ok(state.delivered);
        }
        let emitted = state.accept(frame)?;
        for frame in emitted {
            if stop.is_stopped() {
                return Ok(state.delivered);
            }
            on_frame(&frame)?;
            state.delivered.record(&frame);
        }
    }
}

/// 将单个脱敏帧写成一行 JSON，供 CLI 标准输出等同步 `std::io::Write` 使用。
///
/// 不要求启用 Tokio 的 `io-std` 特性。`max_frame_bytes` 必须位于
/// [`FeedConfig::validate`] 接受的范围内；内容或写出失败只返回固定错误。
pub fn write_frame_line<W: std::io::Write>(
    writer: &mut W,
    frame: &FeedFrame,
    max_frame_bytes: usize,
) -> Result<(), FeedError> {
    if !(MIN_FRAME_BYTES..=MAX_FRAME_BYTES).contains(&max_frame_bytes) {
        return Err(FeedError::InvalidConfig);
    }
    let bytes = encode_json_line(frame, max_frame_bytes).map_err(map_wire_error)?;
    writer.write_all(&bytes).map_err(|_| FeedError::Output)?;
    writer.flush().map_err(|_| FeedError::Output)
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

struct ClientState {
    initialized: bool,
    watermark: u64,
    delivered: ClientSummary,
}

impl ClientSummary {
    // 只有成功交付的帧才能推进续传水位。心跳和缺口可能携带更高的服务端水位。
    fn record(&mut self, frame: &FeedFrame) {
        match frame {
            FeedFrame::Snapshot {
                watermark, events, ..
            } => {
                self.watermark = *watermark;
                self.events = self
                    .events
                    .saturating_add(u64::try_from(events.len()).unwrap_or(u64::MAX));
            }
            FeedFrame::Event { event, .. } => {
                self.watermark = event.seq;
                self.events = self.events.saturating_add(1);
            }
            FeedFrame::Gap { to_seq, .. } => {
                self.watermark = *to_seq;
                self.gaps = self.gaps.saturating_add(1);
            }
            FeedFrame::Heartbeat { .. } => self.heartbeats = self.heartbeats.saturating_add(1),
            FeedFrame::Finished { .. } => return,
        }
        self.frames = self.frames.saturating_add(1);
    }
}

impl ClientState {
    fn new(after_seq: Option<u64>) -> Self {
        let watermark = after_seq.unwrap_or(0);
        Self {
            initialized: watermark > 0,
            watermark,
            delivered: ClientSummary::stopped(after_seq),
        }
    }

    fn can_finish(&self, watermark: u64) -> bool {
        watermark == self.watermark && (self.delivered.frames > 0 || self.delivered.duplicates > 0)
    }

    fn accept(&mut self, frame: FeedFrame) -> Result<Vec<FeedFrame>, FeedError> {
        validate_frame(&frame).map_err(|_| FeedError::Protocol)?;
        match frame {
            FeedFrame::Snapshot {
                watermark,
                truncated,
                events,
                ..
            } => self.accept_snapshot(watermark, truncated, events),
            FeedFrame::Event {
                watermark, event, ..
            } => self.accept_event(watermark, event),
            FeedFrame::Gap {
                to_seq,
                watermark,
                reason,
                ..
            } => self.accept_gap(to_seq, watermark, reason),
            FeedFrame::Finished { .. } => Err(FeedError::Protocol),
            FeedFrame::Heartbeat { watermark, .. } => self.accept_heartbeat(watermark),
        }
    }

    fn accept_snapshot(
        &mut self,
        watermark: u64,
        truncated: bool,
        events: Vec<FeedEvent>,
    ) -> Result<Vec<FeedFrame>, FeedError> {
        if !self.initialized {
            self.initialized = true;
            self.watermark = watermark;
            self.delivered.truncated |= truncated;
            return Ok(vec![FeedFrame::Snapshot {
                schema_version: SCHEMA_VERSION,
                watermark,
                truncated,
                events,
            }]);
        }
        if watermark < self.watermark {
            return Err(FeedError::SequenceReset);
        }
        self.delivered.truncated |= truncated;
        if watermark == self.watermark {
            self.delivered.duplicates = self.delivered.duplicates.saturating_add(1);
            return Ok(Vec::new());
        }

        let mut emitted = Vec::new();
        let mut first_new = true;
        for event in events {
            if event.seq <= self.watermark {
                self.delivered.duplicates = self.delivered.duplicates.saturating_add(1);
                continue;
            }
            let expected = self.watermark.checked_add(1).ok_or(FeedError::Protocol)?;
            if event.seq > expected {
                let reason = if first_new && truncated {
                    GapReason::Truncated
                } else {
                    GapReason::Missed
                };
                emitted.push(FeedFrame::Gap {
                    schema_version: SCHEMA_VERSION,
                    from_seq: expected,
                    to_seq: event.seq - 1,
                    watermark: event.seq - 1,
                    reason,
                });
            }
            first_new = false;
            self.watermark = event.seq;
            emitted.push(FeedFrame::Event {
                schema_version: SCHEMA_VERSION,
                watermark: event.seq,
                event,
            });
        }
        if self.watermark != watermark {
            return Err(FeedError::Protocol);
        }
        Ok(emitted)
    }

    fn accept_event(
        &mut self,
        watermark: u64,
        event: FeedEvent,
    ) -> Result<Vec<FeedFrame>, FeedError> {
        if watermark != event.seq {
            return Err(FeedError::Protocol);
        }
        self.initialized = true;
        if event.seq <= self.watermark {
            self.delivered.duplicates = self.delivered.duplicates.saturating_add(1);
            return Ok(Vec::new());
        }
        let expected = self.watermark.checked_add(1).ok_or(FeedError::Protocol)?;
        let mut emitted = Vec::new();
        if event.seq > expected {
            emitted.push(FeedFrame::Gap {
                schema_version: SCHEMA_VERSION,
                from_seq: expected,
                to_seq: event.seq - 1,
                watermark: event.seq - 1,
                reason: GapReason::Missed,
            });
        }
        self.watermark = event.seq;
        emitted.push(FeedFrame::Event {
            schema_version: SCHEMA_VERSION,
            watermark: event.seq,
            event,
        });
        Ok(emitted)
    }

    fn accept_gap(
        &mut self,
        to_seq: u64,
        watermark: u64,
        reason: GapReason,
    ) -> Result<Vec<FeedFrame>, FeedError> {
        if to_seq <= self.watermark {
            self.delivered.duplicates = self.delivered.duplicates.saturating_add(1);
            return Ok(Vec::new());
        }
        let expected = self.watermark.checked_add(1).ok_or(FeedError::Protocol)?;
        self.initialized = true;
        self.watermark = to_seq;
        Ok(vec![FeedFrame::Gap {
            schema_version: SCHEMA_VERSION,
            from_seq: expected,
            to_seq,
            watermark: watermark.max(to_seq),
            reason,
        }])
    }

    fn accept_heartbeat(&mut self, watermark: u64) -> Result<Vec<FeedFrame>, FeedError> {
        if watermark < self.watermark {
            return Err(FeedError::SequenceReset);
        }
        Ok(vec![FeedFrame::Heartbeat {
            schema_version: SCHEMA_VERSION,
            watermark,
        }])
    }
}

fn map_wire_error(error: WireError) -> FeedError {
    match error {
        WireError::InvalidLimit => FeedError::InvalidConfig,
        WireError::FrameTooLarge => FeedError::FrameTooLarge,
        _ => FeedError::Protocol,
    }
}

async fn read_json_line<R, T>(reader: &mut R, limit: usize) -> Result<T, FeedError>
where
    R: AsyncBufRead + Unpin,
    T: DeserializeOwned,
{
    let mut line = JsonLine::new(limit).map_err(map_wire_error)?;
    loop {
        let input = reader
            .fill_buf()
            .await
            .map_err(|_| FeedError::Disconnected)?;
        if input.is_empty() {
            return Err(FeedError::Disconnected);
        }
        let (used, value) = line.push(input).map_err(map_wire_error)?;
        reader.consume(used);
        if let Some(value) = value {
            return Ok(value);
        }
    }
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
    let bytes = encode_json_line(value, max_frame_bytes).map_err(map_wire_error)?;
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
mod tests;
