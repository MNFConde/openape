//! Rust 对照映射（M9-03.05）。
//!
//! 同一组字段映射与同一批输入，用 `cal-core` 的位提取直接算一遍：既当期望值
//! 的独立来源，也当性能对照的基线——脚本慢多少要有个数，而不是感觉。

use openape_cal_core::ByteOrder;
use openape_cal_core::adapter::fields::{FieldError, FieldMap, FieldSpecInput};

/// 对照映射：复用 `cal-core` 的字段契约，不另写一套位提取。
#[derive(Debug, Clone)]
pub struct RustMapping {
    map: FieldMap,
}

impl RustMapping {
    /// 按声明构造。全部声明一起校验（位越界、复用选择器等）。
    pub fn new(fields: Vec<FieldSpecInput>) -> Result<Self, FieldError> {
        Ok(Self {
            map: FieldMap::new(
                fields
                    .into_iter()
                    .map(openape_cal_core::adapter::fields::FieldSpec::new)
                    .collect::<Result<Vec<_>, _>>()?,
            )?,
        })
    }

    /// 解一帧，返回（键，物理值）序列。复用未命中的字段不出值。
    pub fn decode(
        &self,
        can_id: u32,
        extended: bool,
        data: &[u8],
    ) -> Result<Vec<(String, f64)>, FieldError> {
        let values = self.map.decode(can_id, extended, data)?;
        Ok(values
            .into_iter()
            .map(|value| (value.id().to_string(), value.physical()))
            .collect())
    }

    /// 字段映射本身。
    pub fn fields(&self) -> &FieldMap {
        &self.map
    }
}

/// 基准负载用的单字段规格：两字节小端、比例 0.5、偏置 3。
pub fn bench_field(index: usize, frame_id: u32) -> FieldSpecInput {
    FieldSpecInput {
        id: format!("sig_{index}"),
        can_id: frame_id,
        extended: false,
        frame_len: 8,
        start_bit: 0,
        width: 16,
        endian: ByteOrder::Little,
        signed: false,
        scale: Some(0.5),
        offset: Some(3.0),
        mux_id: None,
        mux_value: None,
    }
}

/// 一拍的 Rust 对照计算：与脚本向量同语义（`raw * 0.5 + 3.0`，按
/// `raw & 0xFF == tick & 3` 做复用选择），返回校验和。
pub fn baseline_step(buffer: &[u8], tick: u64) -> f64 {
    let sel = (tick & 3) as u16;
    let mut sum = 0.0f64;
    let (pairs, _) = buffer.as_chunks::<2>();
    for chunk in pairs {
        let raw = u16::from_le_bytes(*chunk);
        if raw & 0xFF == sel {
            sum += f64::from(raw) * 0.5 + 3.0;
        }
    }
    sum
}

/// 与 [`baseline_step`] 对应的输入缓冲生成器（与探针同式）。
pub fn baseline_buffer(signals: usize, tick: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(signals * 2);
    for index in 0..signals {
        let raw = ((index as u64 * 37 + tick * 11) % 65_536) as u16;
        out.extend_from_slice(&raw.to_le_bytes());
    }
    out
}
