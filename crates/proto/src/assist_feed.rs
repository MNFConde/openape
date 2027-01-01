//! 人工批准后的只读协作事件共享线协议。
//!
//! 本模块只定义两端共享的白名单类型、JSON Line 编解码和结构校验，不负责
//! 回环连接建立、人工批准、自动重连或停止控制。

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// 当前订阅请求与事件帧的协议版本。
pub const SCHEMA_VERSION: u32 = 1;

/// 单个快照最多包含的事件数。
pub const MAX_EVENTS: usize = 32;

/// 单帧配置的最小字节上限。
pub const MIN_FRAME_BYTES: usize = 16 * 1024;

/// 单帧配置的最大字节上限。
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// 共享线协议解析或编码失败原因。错误不携带原始帧或自由文本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// 帧大小上限为零或超过全局最大限制。
    InvalidLimit,
    /// JSON Line 超过配置上限。
    FrameTooLarge,
    /// 值无法序列化为协议 JSON。
    Serialization,
    /// JSON 格式无效或包含不允许的字段。
    InvalidJson,
    /// 订阅请求版本或类型不符合当前协议。
    InvalidRequest,
    /// 帧版本、序号、水位或缺口范围不合法。
    InvalidFrame,
}

fn valid_limit(max_frame_bytes: usize) -> bool {
    (1..=MAX_FRAME_BYTES).contains(&max_frame_bytes)
}

/// 将一条可序列化值编码成有界 JSON Line，并包含末尾换行符。
pub fn encode_json_line<T: Serialize>(
    value: &T,
    max_frame_bytes: usize,
) -> Result<Vec<u8>, WireError> {
    if !valid_limit(max_frame_bytes) {
        return Err(WireError::InvalidLimit);
    }
    let mut bytes = serde_json::to_vec(value).map_err(|_| WireError::Serialization)?;
    if bytes.len().saturating_add(1) > max_frame_bytes {
        return Err(WireError::FrameTooLarge);
    }
    bytes.push(b'\n');
    Ok(bytes)
}

/// 从单条 JSON Line 解码并拒绝超过上限的输入。
pub fn decode_json_line<T: DeserializeOwned>(
    line: &[u8],
    max_frame_bytes: usize,
) -> Result<T, WireError> {
    if !valid_limit(max_frame_bytes) {
        return Err(WireError::InvalidLimit);
    }
    if line.len() > max_frame_bytes {
        return Err(WireError::FrameTooLarge);
    }
    let mut end = line.len();
    if end > 0 && line[end - 1] == b'\n' {
        end -= 1;
    }
    if end > 0 && line[end - 1] == b'\r' {
        end -= 1;
    }
    if end == 0 {
        return Err(WireError::InvalidJson);
    }
    serde_json::from_slice(&line[..end]).map_err(|_| WireError::InvalidJson)
}

/// 按换行符切分协作帧。只保存尚未完成的一帧，传输端负责处理 EOF 和超时。
pub struct JsonLine {
    pending: Vec<u8>,
    limit: usize,
}

impl JsonLine {
    /// 校验包含换行符在内的帧大小上限。
    pub fn new(limit: usize) -> Result<Self, WireError> {
        if !valid_limit(limit) {
            return Err(WireError::InvalidLimit);
        }
        Ok(Self {
            pending: Vec::new(),
            limit,
        })
    }

    /// 返回消费的字节数和至多一条已解码的帧。超过限额时不追加当前片段。
    pub fn push<T: DeserializeOwned>(
        &mut self,
        input: &[u8],
    ) -> Result<(usize, Option<T>), WireError> {
        let end = input.iter().position(|byte| *byte == b'\n');
        let used = end.map_or(input.len(), |pos| pos + 1);
        if used > self.limit - self.pending.len() {
            return Err(WireError::FrameTooLarge);
        }
        self.pending.extend_from_slice(&input[..used]);
        if end.is_none() {
            return Ok((used, None));
        }
        let value = decode_json_line(&self.pending, self.limit);
        self.pending.clear();
        value.map(|frame| (used, Some(frame)))
    }
}

/// 脱敏事件来源，未知值按协议错误拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    /// AI 或 MCP。
    Ai,
    /// 人工操作。
    Human,
    /// 脚本。
    Script,
    /// 系统。
    System,
}

/// 脱敏协作动作，不携带参数、路径、设备值或自由文本。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventAction {
    /// 已连接。
    Connected,
    /// 已断开。
    Disconnected,
    /// 已重新同步。
    Resynced,
    /// 上游报告事件缺口。
    EventGap,
    /// 已观测到事件。
    Observed,
    /// 意图已展示。
    IntentShown,
    /// 意图已修订。
    Amended,
    /// 已确认。
    Confirmed,
    /// 已拒绝。
    Denied,
    /// 确认已失效。
    ConfirmationInvalidated,
    /// 已提升。
    Promoted,
    /// 步骤开始。
    StepStarted,
    /// 步骤完成。
    StepFinished,
    /// 已暂停。
    Paused,
    /// 已恢复。
    Resumed,
    /// 已取消。
    Cancelled,
    /// 已请求停止。
    StopRequested,
    /// 已紧急停止。
    EmergencyStopped,
    /// 已停止。
    Stopped,
    /// 回滚开始。
    RollbackStarted,
    /// 回滚结束。
    RollbackFinished,
    /// 已对账。
    Reconciled,
    /// 结果未知。
    UnknownResult,
    /// 已接管。
    TakenOver,
    /// AI 已获授权。
    AiAuthorized,
}

/// 脱敏进度计数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedProgress {
    /// 已完成步骤数。
    pub completed: u64,
    /// 总步骤数。
    pub total: u64,
    /// 已取消步骤数。
    pub cancelled: u64,
}

/// 白名单内的一条脱敏操作事件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedEvent {
    /// 协作审计序号，从 1 递增。
    pub seq: u64,
    /// 事件时刻，Unix 毫秒。
    pub at_ms: u64,
    /// 发起来源。
    pub source: EventSource,
    /// 固定动作类别。
    pub action: EventAction,
    /// 关联任务编号。
    pub task: Option<u64>,
    /// 关联操作编号。
    pub operation: Option<u64>,
    /// 进度计数。
    pub progress: Option<FeedProgress>,
}

/// 缺口原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapReason {
    /// 服务端仅保留最近 32 条，较早序号已截断。
    Truncated,
    /// 相邻更新之间缺少序号。
    Missed,
}

/// 服务端发送的脱敏订阅帧。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FeedFrame {
    /// 初始基线或续传时的最近窗口。
    Snapshot {
        /// 协议版本。
        schema_version: u32,
        /// 快照中最后一条事件的序号，空快照为 0。
        watermark: u64,
        /// 快照之前是否已截断更早事件。
        truncated: bool,
        /// 白名单内的事件。
        events: Vec<FeedEvent>,
    },
    /// 一条新增事件。
    Event {
        /// 协议版本。
        schema_version: u32,
        /// 本条事件序号。
        watermark: u64,
        /// 事件内容。
        event: FeedEvent,
    },
    /// 缺失的连续序号范围。
    Gap {
        /// 协议版本。
        schema_version: u32,
        /// 缺失范围首号。
        from_seq: u64,
        /// 缺失范围末号。
        to_seq: u64,
        /// 缺口之后的服务端水位。
        watermark: u64,
        /// 缺口原因。
        reason: GapReason,
    },
    /// 到达授权期限，正常结束。
    Finished {
        /// 协议版本。
        schema_version: u32,
        /// 结束水位。
        watermark: u64,
    },
    /// 空闲心跳，不推进客户端事件水位。
    Heartbeat {
        /// 协议版本。
        schema_version: u32,
        /// 服务端当前水位。
        watermark: u64,
    },
}

/// 订阅请求类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscribeTag {
    /// 请求建立一次只读事件订阅。
    Subscribe,
}

/// 客户端在已批准连接上发送的订阅请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscribeRequest {
    /// 固定请求类型。
    #[serde(rename = "type")]
    pub kind: SubscribeTag,
    /// 协议版本。
    pub schema_version: u32,
    /// 上一次人工批准会话结束时的客户端水位。
    pub after_seq: Option<u64>,
}

impl SubscribeRequest {
    /// 使用当前协议版本构造订阅请求。
    pub const fn new(after_seq: Option<u64>) -> Self {
        Self {
            kind: SubscribeTag::Subscribe,
            schema_version: SCHEMA_VERSION,
            after_seq,
        }
    }
}

/// 判断事件序号是否从正值开始并严格递增，且数量不超过上限。
pub fn events_are_valid(events: &[FeedEvent], max: usize) -> bool {
    if events.len() > max {
        return false;
    }
    let mut previous = 0;
    for event in events {
        if event.seq == 0 || event.seq <= previous {
            return false;
        }
        previous = event.seq;
    }
    true
}

/// 校验订阅请求的类型和协议版本。
pub fn validate_subscribe_request(request: &SubscribeRequest) -> Result<(), WireError> {
    if request.kind != SubscribeTag::Subscribe || request.schema_version != SCHEMA_VERSION {
        return Err(WireError::InvalidRequest);
    }
    Ok(())
}

/// 校验一个脱敏帧的协议版本、事件顺序、水位和缺口范围。
pub fn validate_frame(frame: &FeedFrame) -> Result<(), WireError> {
    match frame {
        FeedFrame::Snapshot {
            schema_version,
            watermark,
            events,
            ..
        } => {
            if *schema_version != SCHEMA_VERSION || !events_are_valid(events, MAX_EVENTS) {
                return Err(WireError::InvalidFrame);
            }
            if *watermark != events.last().map_or(0, |event| event.seq) {
                return Err(WireError::InvalidFrame);
            }
        }
        FeedFrame::Event {
            schema_version,
            watermark,
            event,
        } => {
            if *schema_version != SCHEMA_VERSION || event.seq == 0 || *watermark != event.seq {
                return Err(WireError::InvalidFrame);
            }
        }
        FeedFrame::Gap {
            schema_version,
            from_seq,
            to_seq,
            watermark,
            ..
        } => {
            if *schema_version != SCHEMA_VERSION
                || *from_seq == 0
                || from_seq > to_seq
                || to_seq > watermark
            {
                return Err(WireError::InvalidFrame);
            }
        }
        FeedFrame::Finished { schema_version, .. }
        | FeedFrame::Heartbeat { schema_version, .. } => {
            if *schema_version != SCHEMA_VERSION {
                return Err(WireError::InvalidFrame);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(seq: u64) -> FeedEvent {
        FeedEvent {
            seq,
            at_ms: seq.saturating_mul(10),
            source: EventSource::Human,
            action: EventAction::Observed,
            task: None,
            operation: None,
            progress: None,
        }
    }

    #[test]
    fn fragmented_json_counts_the_newline_and_leaves_the_next_frame() {
        for split in 0..=3 {
            let mut frame = JsonLine::new(4).expect("有效上限");
            let bytes = b"42\r\n73\n";
            if split != 0 {
                assert_eq!(frame.push::<u32>(&bytes[..split]), Ok((split, None)));
            }
            assert_eq!(
                frame.push::<u32>(&bytes[split..]),
                Ok((4 - split, Some(42)))
            );
            assert_eq!(frame.push::<u32>(&bytes[4..]), Ok((3, Some(73))));
        }
    }

    #[test]
    fn oversized_fragments_fail_before_being_appended() {
        assert!(matches!(JsonLine::new(0), Err(WireError::InvalidLimit)));
        assert!(matches!(
            JsonLine::new(MAX_FRAME_BYTES + 1),
            Err(WireError::InvalidLimit)
        ));
        let mut frame = JsonLine::new(3).expect("有效上限");
        assert_eq!(frame.push::<u32>(b"123"), Ok((3, None)));
        assert_eq!(frame.push::<u32>(b"\n"), Err(WireError::FrameTooLarge));
        let mut frame = JsonLine::new(3).expect("有效上限");
        assert_eq!(frame.push::<u32>(b"123456"), Err(WireError::FrameTooLarge));
        assert_eq!(frame.push::<u32>(b"12\n"), Ok((3, Some(12))));
        assert_eq!(frame.push::<u32>(b"x\n"), Err(WireError::InvalidJson));
        assert_eq!(frame.push::<u32>(b"5\n"), Ok((2, Some(5))));
    }

    #[test]
    fn json_lines_round_trip_and_are_bounded() {
        let request = SubscribeRequest::new(Some(42));
        let encoded = encode_json_line(&request, MIN_FRAME_BYTES).expect("编码请求");
        assert_eq!(
            serde_json::to_value(&request).expect("请求 JSON"),
            json!({"type": "subscribe", "schema_version": 1, "after_seq": 42})
        );
        let decoded: SubscribeRequest =
            decode_json_line(&encoded, MIN_FRAME_BYTES).expect("解码请求");
        assert_eq!(decoded, request);

        let frame = FeedFrame::Gap {
            schema_version: SCHEMA_VERSION,
            from_seq: 44,
            to_seq: 45,
            watermark: 45,
            reason: GapReason::Missed,
        };
        let encoded = encode_json_line(&frame, MIN_FRAME_BYTES).expect("编码帧");
        let decoded: FeedFrame = decode_json_line(&encoded, MIN_FRAME_BYTES).expect("解码帧");
        assert_eq!(decoded, frame);
        assert_eq!(encode_json_line(&frame, 0), Err(WireError::InvalidLimit));
        assert_eq!(
            encode_json_line(&frame, MAX_FRAME_BYTES + 1),
            Err(WireError::InvalidLimit)
        );
        assert_eq!(encode_json_line(&frame, 1), Err(WireError::FrameTooLarge));
        assert_eq!(
            decode_json_line::<FeedFrame>(b"{}\n", MIN_FRAME_BYTES),
            Err(WireError::InvalidJson)
        );
    }

    #[test]
    fn validation_rejects_bad_sequences_and_requests() {
        assert_eq!(
            validate_frame(&FeedFrame::Snapshot {
                schema_version: SCHEMA_VERSION,
                watermark: 1,
                truncated: false,
                events: vec![event(2), event(1)],
            }),
            Err(WireError::InvalidFrame)
        );
        assert_eq!(
            validate_frame(&FeedFrame::Event {
                schema_version: SCHEMA_VERSION,
                watermark: 5,
                event: event(4),
            }),
            Err(WireError::InvalidFrame)
        );
        assert_eq!(
            validate_frame(&FeedFrame::Gap {
                schema_version: SCHEMA_VERSION,
                from_seq: 5,
                to_seq: 4,
                watermark: 4,
                reason: GapReason::Missed,
            }),
            Err(WireError::InvalidFrame)
        );
        assert_eq!(
            validate_subscribe_request(&SubscribeRequest {
                kind: SubscribeTag::Subscribe,
                schema_version: SCHEMA_VERSION + 1,
                after_seq: None,
            }),
            Err(WireError::InvalidRequest)
        );
        let error = decode_json_line::<SubscribeRequest>(
            b"{\"type\":\"subscribe\",\"schema_version\":1,\"after_seq\":null,\"path\":\"/secret\"}\n",
            MIN_FRAME_BYTES,
        )
        .expect_err("额外字段必须拒绝");
        assert_eq!(error, WireError::InvalidJson);
        assert!(!format!("{error:?}").contains("/secret"));
    }
}
