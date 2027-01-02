//! 跨进程字节流：小端定宽整数、有限浮点、长度前缀 UTF-8。
//!
//! 三条纪律（M9-03.03）：
//!
//! 1. **先验长度再分配**——长度前缀先与 [`limits`](crate::abi::limits) 比，超限
//!    直接拒收，不按声明值 `Vec::with_capacity`。
//! 2. **整批拒绝**——任何一处越界、非有限数、重复键、未知标签，整条消息作废，
//!    不做"能读多少算多少"。
//! 3. **无歧义**——同一逻辑值只有一种字节表示；浮点非有限一律拒收，不携带
//!    NaN 载荷。

use std::io::{self, Read, Write};

use crate::abi::{
    ArtifactMeta, BatchIn, BatchOut, Code, DtoIn, Limits, LoadOptions, Phase, RawFrameIn, SignalIn,
    SignalOut, StateEntry, StateSnapshot, StateValue, TxIntent, limits, state_entry_bytes,
    state_payload_bytes,
};
use crate::error::ScriptError;

/// 字节流读写错误：统一按"格式不符"处理，阶段由调用方覆盖。
fn wire_error(message: impl Into<String>) -> ScriptError {
    ScriptError::new(Phase::Load, Code::OutOfRange, message)
}

/// `Result` 别名。
pub type WireResult<T> = Result<T, ScriptError>;

/// 小端写入器。
#[derive(Debug, Default)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    /// 新建写入器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 写 1 字节。
    pub fn u8(&mut self, value: u8) -> &mut Self {
        self.buf.push(value);
        self
    }

    /// 写布尔（按 0/1 编码，其它值解码时拒收）。
    pub fn bool(&mut self, value: bool) -> &mut Self {
        self.u8(u8::from(value))
    }

    fn append(&mut self, bytes: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(bytes);
        self
    }

    /// 写 2 字节小端。
    pub fn u16(&mut self, value: u16) -> &mut Self {
        self.append(&value.to_le_bytes())
    }

    /// 写 4 字节小端。
    pub fn u32(&mut self, value: u32) -> &mut Self {
        self.append(&value.to_le_bytes())
    }

    /// 写 8 字节小端。
    pub fn u64(&mut self, value: u64) -> &mut Self {
        self.append(&value.to_le_bytes())
    }

    /// 写 8 字节小端有符号整数。
    pub fn i64(&mut self, value: i64) -> &mut Self {
        self.append(&value.to_le_bytes())
    }

    /// 写有限浮点（8 字节小端）。非有限值在这里就拒收。
    pub fn f64(&mut self, value: f64) -> WireResult<&mut Self> {
        if !value.is_finite() {
            return Err(wire_error("浮点必须有限，收到非有限值"));
        }
        Ok(self.append(&value.to_le_bytes()))
    }

    /// 写长度前缀字节串。
    pub fn bytes(&mut self, data: &[u8], max: usize) -> WireResult<&mut Self> {
        let len = u32::try_from(data.len()).map_err(|_| wire_error("长度超出 32 位前缀"))?;
        if data.len() > max {
            return Err(wire_error(format!(
                "字节串长度 {} 超过上限 {max}",
                data.len()
            )));
        }
        Ok(self.u32(len).append(data))
    }

    /// 写长度前缀 UTF-8 字符串。
    pub fn text(&mut self, text: &str, max: usize) -> WireResult<&mut Self> {
        self.bytes(text.as_bytes(), max)
    }

    /// 取出字节。
    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }
}

/// 小端读取器。
#[derive(Debug)]
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// 新建读取器。
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// 剩余字节数。
    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    fn take(&mut self, n: usize) -> WireResult<&'a [u8]> {
        if self.remaining() < n {
            return Err(wire_error(format!(
                "数据不足：还需要 {n} 字节，只剩 {}",
                self.remaining()
            )));
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    /// 读 1 字节。
    pub fn u8(&mut self) -> WireResult<u8> {
        Ok(self.take(1)?[0])
    }

    /// 读布尔：只接受 0 与 1。
    pub fn bool(&mut self) -> WireResult<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(wire_error(format!("布尔字段只接受 0/1，收到 {other}"))),
        }
    }

    /// 读 2 字节小端。
    pub fn u16(&mut self) -> WireResult<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    /// 读 4 字节小端。
    pub fn u32(&mut self) -> WireResult<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// 读 8 字节小端。
    pub fn u64(&mut self) -> WireResult<u64> {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(raw))
    }

    /// 读 8 字节小端有符号整数。
    pub fn i64(&mut self) -> WireResult<i64> {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(self.take(8)?);
        Ok(i64::from_le_bytes(raw))
    }

    /// 读有限浮点。
    pub fn f64(&mut self) -> WireResult<f64> {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(self.take(8)?);
        let value = f64::from_le_bytes(raw);
        if !value.is_finite() {
            return Err(wire_error("浮点必须有限，收到非有限值"));
        }
        Ok(value)
    }

    /// 读长度前缀字节串：先比上限再分配。
    pub fn bytes(&mut self, max: usize) -> WireResult<Vec<u8>> {
        let len = self.u32()? as usize;
        if len > max {
            return Err(wire_error(format!("长度前缀 {len} 超过上限 {max}")));
        }
        if len > self.remaining() {
            return Err(wire_error(format!(
                "长度前缀 {len} 超过剩余字节 {}",
                self.remaining()
            )));
        }
        Ok(self.take(len)?.to_vec())
    }

    /// 读长度前缀 UTF-8 字符串。
    pub fn text(&mut self, max: usize) -> WireResult<String> {
        let raw = self.bytes(max)?;
        String::from_utf8(raw).map_err(|_| wire_error("文本不是合法 UTF-8"))
    }

    /// 确认已读到底。尾随字节一律视为格式不符。
    pub fn finish(self) -> WireResult<()> {
        if self.remaining() != 0 {
            return Err(wire_error(format!(
                "消息尾部多出 {} 字节",
                self.remaining()
            )));
        }
        Ok(())
    }
}

/// 编码输入批。
pub fn encode_batch(batch: &BatchIn) -> WireResult<Vec<u8>> {
    let mut w = Writer::new();
    w.u64(batch.batch_no)
        .u64(batch.generation)
        .u64(batch.epoch)
        .u64(batch.time_us)
        .u64(batch.seq);
    w.u32(batch.frames.len() as u32);
    for frame in &batch.frames {
        w.u32(frame.id).bool(frame.extended);
        w.bytes(&frame.data, limits::FRAME_BYTES)?;
    }
    w.u32(batch.dtos.len() as u32);
    for dto in &batch.dtos {
        w.u16(dto.odt);
        w.bytes(&dto.data, limits::DTO_BYTES)?;
    }
    w.u32(batch.signals.len() as u32);
    for signal in &batch.signals {
        w.text(&signal.key, limits::KEY_BYTES)?;
        w.i64(signal.raw);
        w.f64(signal.physical)?;
    }
    Ok(w.into_vec())
}

/// 解码输入批。超限、越界、非有限一律整批拒绝。
pub fn decode_batch(bytes: &[u8]) -> WireResult<BatchIn> {
    let mut r = Reader::new(bytes);
    let batch_no = r.u64()?;
    let generation = r.u64()?;
    let epoch = r.u64()?;
    let time_us = r.u64()?;
    let seq = r.u64()?;
    let frame_count = r.u32()? as usize;
    if frame_count > limits::BATCH_FRAMES {
        return Err(wire_error(format!(
            "帧条数 {frame_count} 超过上限 {}",
            limits::BATCH_FRAMES
        )));
    }
    let mut frames = Vec::new();
    for _ in 0..frame_count {
        let id = r.u32()?;
        let extended = r.bool()?;
        let data = r.bytes(limits::FRAME_BYTES)?;
        frames.push(RawFrameIn { id, extended, data });
    }
    let dto_count = r.u32()? as usize;
    if dto_count > limits::BATCH_DTOS {
        return Err(wire_error(format!(
            "DTO 条数 {dto_count} 超过上限 {}",
            limits::BATCH_DTOS
        )));
    }
    let mut dtos = Vec::new();
    for _ in 0..dto_count {
        let odt = r.u16()?;
        let data = r.bytes(limits::DTO_BYTES)?;
        dtos.push(DtoIn { odt, data });
    }
    let signal_count = r.u32()? as usize;
    if signal_count > limits::BATCH_SIGNALS {
        return Err(wire_error(format!(
            "信号条数 {signal_count} 超过上限 {}",
            limits::BATCH_SIGNALS
        )));
    }
    let mut signals = Vec::new();
    for _ in 0..signal_count {
        let key = r.text(limits::KEY_BYTES)?;
        let raw = r.i64()?;
        let physical = r.f64()?;
        signals.push(SignalIn { key, raw, physical });
    }
    r.finish()?;
    Ok(BatchIn {
        batch_no,
        generation,
        epoch,
        time_us,
        seq,
        frames,
        dtos,
        signals,
    })
}

/// 编码输出批。
pub fn encode_out(out: &BatchOut) -> WireResult<Vec<u8>> {
    let mut w = Writer::new();
    w.u32(out.outputs.len() as u32);
    for signal in &out.outputs {
        w.text(&signal.key, limits::KEY_BYTES)?;
        w.f64(signal.physical)?;
    }
    encode_state_entries(&mut w, &out.state)?;
    w.u32(out.intents.len() as u32);
    for intent in &out.intents {
        w.u32(intent.id).u64(intent.address);
        w.bytes(&intent.data, limits::INTENT_BYTES)?;
    }
    Ok(w.into_vec())
}

/// 解码输出批。重复键与越界整批拒绝。
pub fn decode_out(bytes: &[u8]) -> WireResult<BatchOut> {
    let mut r = Reader::new(bytes);
    let output_count = r.u32()? as usize;
    if output_count > limits::OUTPUTS {
        return Err(wire_error(format!(
            "输出条数 {output_count} 超过上限 {}",
            limits::OUTPUTS
        )));
    }
    let mut outputs = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..output_count {
        let key = r.text(limits::KEY_BYTES)?;
        if seen.iter().any(|k| k == &key) {
            return Err(ScriptError::new(
                Phase::Step,
                Code::DuplicateKey,
                format!("输出键重复：{key}"),
            ));
        }
        seen.push(key.clone());
        outputs.push(SignalOut {
            key,
            physical: r.f64()?,
        });
    }
    let entries = decode_state_entries(&mut r)?;
    let intent_count = r.u32()? as usize;
    if intent_count > limits::INTENTS {
        return Err(wire_error(format!(
            "意图条数 {intent_count} 超过上限 {}",
            limits::INTENTS
        )));
    }
    let mut intents = Vec::new();
    for _ in 0..intent_count {
        let id = r.u32()?;
        let address = r.u64()?;
        let data = r.bytes(limits::INTENT_BYTES)?;
        intents.push(TxIntent { id, address, data });
    }
    r.finish()?;
    Ok(BatchOut {
        outputs,
        state: entries,
        intents,
    })
}

fn encode_state_entries(w: &mut Writer, entries: &[StateEntry]) -> WireResult<()> {
    check_state_budget(entries)?;
    w.u32(entries.len() as u32);
    for entry in entries {
        w.text(&entry.key, limits::KEY_BYTES)?;
        match &entry.value {
            StateValue::Int(v) => {
                w.u8(1).i64(*v);
            }
            StateValue::Float(v) => {
                w.u8(2);
                w.f64(*v)?;
            }
            StateValue::Text(v) => {
                w.u8(3);
                w.text(v, limits::TEXT_BYTES)?;
            }
        }
    }
    Ok(())
}

fn decode_state_entries(r: &mut Reader<'_>) -> WireResult<Vec<StateEntry>> {
    let count = r.u32()? as usize;
    if count > limits::STATE_ENTRIES {
        return Err(wire_error(format!(
            "状态条目 {count} 超过上限 {}",
            limits::STATE_ENTRIES
        )));
    }
    let mut entries = Vec::new();
    let mut total = 0usize;
    for _ in 0..count {
        let key = r.text(limits::KEY_BYTES)?;
        let tag = r.u8()?;
        let value = match tag {
            1 => StateValue::Int(r.i64()?),
            2 => StateValue::Float(r.f64()?),
            3 => StateValue::Text(r.text(limits::TEXT_BYTES)?),
            other => {
                return Err(ScriptError::new(
                    Phase::Step,
                    Code::TypeError,
                    format!("状态值标签 {other} 未知（只接受 1/2/3）"),
                ));
            }
        };
        total += state_entry_bytes(&key, &value);
        check_state_bytes(total)?;
        entries.push(StateEntry { key, value });
    }
    Ok(entries)
}

/// 编码状态快照。超长状态在编码阶段就拒收，不写进任何通道。
pub fn encode_state(state: &StateSnapshot) -> WireResult<Vec<u8>> {
    let mut w = Writer::new();
    w.u32(state.version);
    encode_state_entries(&mut w, &state.entries)?;
    Ok(w.into_vec())
}

/// 解码状态快照。超长状态整条拒绝。
pub fn decode_state(bytes: &[u8]) -> WireResult<StateSnapshot> {
    let mut r = Reader::new(bytes);
    let version = r.u32()?;
    let entries = decode_state_entries(&mut r)?;
    r.finish()?;
    Ok(StateSnapshot { version, entries })
}

/// 状态预算校验：条目数与字节总量两条都查。
fn check_state_budget(entries: &[StateEntry]) -> WireResult<()> {
    if entries.len() > limits::STATE_ENTRIES {
        return Err(ScriptError::new(
            Phase::Step,
            Code::StateTooLarge,
            format!(
                "状态条目 {} 超过上限 {}",
                entries.len(),
                limits::STATE_ENTRIES
            ),
        ));
    }
    check_state_bytes(state_payload_bytes(entries))
}

fn check_state_bytes(total: usize) -> WireResult<()> {
    if total > limits::STATE_BYTES {
        return Err(ScriptError::new(
            Phase::Step,
            Code::StateTooLarge,
            format!("状态字节总量 {total} 超过上限 {}", limits::STATE_BYTES),
        ));
    }
    Ok(())
}

/// 编码编译选项。
pub fn encode_options(options: &LoadOptions) -> WireResult<Vec<u8>> {
    let mut w = Writer::new();
    w.u16(options.abi);
    w.text(&options.entry, limits::KEY_BYTES)?;
    w.u64(options.limits.step_instructions)
        .u64(options.limits.load_instructions)
        .u64(options.limits.memory_bytes as u64)
        .u64(options.limits.state_bytes as u64);
    Ok(w.into_vec())
}

/// 解码编译选项。
pub fn decode_options(bytes: &[u8]) -> WireResult<LoadOptions> {
    let mut r = Reader::new(bytes);
    let abi = r.u16()?;
    let entry = r.text(limits::KEY_BYTES)?;
    let step_instructions = r.u64()?;
    let load_instructions = r.u64()?;
    let memory_bytes = r.u64()? as usize;
    let state_bytes = r.u64()? as usize;
    r.finish()?;
    Ok(LoadOptions {
        abi,
        entry,
        limits: Limits {
            step_instructions,
            load_instructions,
            memory_bytes,
            state_bytes,
        },
    })
}

/// 加帧：4 字节小端长度前缀。
pub fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 4);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// 从缓冲区取一整帧。返回 `None` 表示还不完整。
///
/// 长度前缀超过 [`limits::WIRE_MESSAGE_BYTES`] 时拒收——不按声明值分配内存。
pub fn take_frame(buffer: &mut Vec<u8>) -> WireResult<Option<Vec<u8>>> {
    if buffer.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_le_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]) as usize;
    if len > limits::WIRE_MESSAGE_BYTES {
        return Err(wire_error(format!(
            "消息长度 {len} 超过上限 {}",
            limits::WIRE_MESSAGE_BYTES
        )));
    }
    if buffer.len() < 4 + len {
        return Ok(None);
    }
    let payload = buffer[4..4 + len].to_vec();
    buffer.drain(..4 + len);
    Ok(Some(payload))
}

/// 编码制品元信息。
pub fn encode_meta(meta: &ArtifactMeta) -> WireResult<Vec<u8>> {
    let mut w = Writer::new();
    w.text(&meta.engine, limits::KEY_BYTES)?;
    w.text(&meta.engine_version, limits::TEXT_BYTES)?;
    w.text(&meta.target, limits::TEXT_BYTES)?;
    w.u16(meta.abi);
    w.text(&meta.source_digest, limits::KEY_BYTES)?;
    w.text(&meta.options_digest, limits::KEY_BYTES)?;
    w.text(&meta.artifact_digest, limits::KEY_BYTES)?;
    w.u64(meta.artifact_bytes as u64);
    Ok(w.into_vec())
}

/// 解码制品元信息。
pub fn decode_meta(bytes: &[u8]) -> WireResult<ArtifactMeta> {
    let mut r = Reader::new(bytes);
    let engine = r.text(limits::KEY_BYTES)?;
    let engine_version = r.text(limits::TEXT_BYTES)?;
    let target = r.text(limits::TEXT_BYTES)?;
    let abi = r.u16()?;
    let source_digest = r.text(limits::KEY_BYTES)?;
    let options_digest = r.text(limits::KEY_BYTES)?;
    let artifact_digest = r.text(limits::KEY_BYTES)?;
    let artifact_bytes = r.u64()? as usize;
    r.finish()?;
    Ok(ArtifactMeta {
        engine,
        engine_version,
        target,
        abi,
        source_digest,
        options_digest,
        artifact_digest,
        artifact_bytes,
    })
}

/// 读一帧：4 字节小端长度 + 载荷。超限即拒（不按声明长度分配）。
pub(crate) fn read_frame(reader: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let len = u32::from_le_bytes(header) as usize;
    if len > limits::WIRE_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "消息长度超过上限",
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    Ok(Some(payload))
}

/// 写一帧并立刻刷出。
pub(crate) fn write_frame(writer: &mut (impl Write + ?Sized), payload: &[u8]) -> io::Result<()> {
    let header = (payload.len() as u32).to_le_bytes();
    writer.write_all(&header)?;
    writer.write_all(payload)?;
    writer.flush()
}

#[cfg(test)]
mod pipe_tests {
    use super::*;

    #[test]
    fn exact_frame_limit_is_accepted_and_excess_rejected_before_reading_payload() {
        let max = 16 * 1024 * 1024_u32;
        let mut at_limit = io::Cursor::new(max.to_le_bytes()).chain(io::repeat(0x51));
        let data = read_frame(&mut at_limit).expect("读帧").expect("完整帧");
        assert_eq!(data.len(), max as usize);
        assert_eq!(data.last(), Some(&0x51));

        let mut over = (max + 1).to_le_bytes().to_vec();
        over.push(0x42);
        let mut input = over.as_slice();
        assert_eq!(
            read_frame(&mut input).expect_err("超限").kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(input, &[0x42]);
    }
}
