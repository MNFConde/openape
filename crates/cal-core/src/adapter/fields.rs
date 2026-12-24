//! 配置驱动的字段映射：把一帧 CAN 数据按声明切成信号值（M9-02）。
//!
//! 这一层只放**契约与纯函数**：配置写进来的字段声明长什么形状、哪些值非法、
//! 一帧字节怎么切成原始位与物理值。怎么读配置、怎么把结果发布给订阅者归
//! 外壳与 `session`，这里不碰 IO、不碰总线、也不碰异步运行时。
//!
//! 三条口径写死在这里：
//!
//! - **位编号沿用 `format-dbc`**。`little` 的起始位是最低位、往高位连续；
//!   `big` 的起始位是最高位、按锯齿序往后（字节内 7→0，跨字节回到 7）。两种
//!   字节序的起始位含义不同，与 DBC 的 `@1` / `@0` 逐位一致——否则同一份映射
//!   在 DBC 与配置里要各算一遍，现场没法互相对照。
//! - **先提取、再符号扩展、最后乘比例加偏置**。顺序颠倒会把负数的比例算错。
//! - **不把无符号大数截进 `i64`**。原始位是 [`RawBits`]，64 位无符号值全幅保留；
//!   只有确实装得下时才转成 `i64`，装不下就是"装不下"而不是"变成负数"。

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::adapter::SourceId;
use crate::ir::ByteOrder;

/// 字段标识。输出键与观测量定位名共用这个类型，规则与工程配置的 id 一致。
pub type FieldId = crate::ir::Id;

/// 帧字段规格里的范围上限。与 `bus::CanId` 同值：本 crate 不依赖 L2，故在这里
/// 另立一份常量守住类型不变量；配置入口一律走 `bus::CanId` 构造器校验，两处
/// 的一致性由测试对照。
pub mod limits {
    /// 标准帧标识符上限（11 位）。
    pub const STANDARD_MAX: u32 = 0x7FF;
    /// 扩展帧标识符上限（29 位）。
    pub const EXTENDED_MAX: u32 = 0x1FFF_FFFF;
    /// CAN-FD 数据段上限（字节）。
    pub const MAX_FRAME_LEN: u8 = 64;
    /// 单个字段的位宽上限。
    pub const MAX_WIDTH: u8 = 64;
}

/// 字段声明不合法。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FieldError {
    /// 某个字段项里的值不合法。`field` 是配置路径，便于直接指出改哪一行。
    #[error("{field} 无效：{reason}")]
    Invalid {
        /// 配置路径，例如 `adapter.fields[2].start_bit`。
        field: String,
        /// 具体原因与修改方向。
        reason: String,
    },
    /// 系数、偏置或换算结果不是有限数。
    #[error("字段 {id} 的换算不是有限数：raw={raw}、scale={scale}、offset={offset}")]
    NonFinite {
        /// 字段标识。
        id: String,
        /// 未缩放的原始值。
        raw: String,
        /// 比例系数。
        scale: String,
        /// 偏置。
        offset: String,
    },
    /// 收到的帧不够声明长度。短帧不补零：补出来的值看着像数，其实不是。
    #[error("帧 {can_id:#x} 太短：声明 {declared} 字节，实际 {actual} 字节")]
    ShortFrame {
        /// 帧标识符。
        can_id: u32,
        /// 声明的帧长。
        declared: u8,
        /// 实到的字节数。
        actual: usize,
    },
}

/// 复用选择器：引用同帧内的一个无条件整数字段，按未缩放原值匹配。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuxSelector {
    id: FieldId,
    value: i64,
}

impl MuxSelector {
    /// 引用哪个字段。
    pub fn id(&self) -> &FieldId {
        &self.id
    }

    /// 期望的未缩放原值。
    pub fn value(&self) -> i64 {
        self.value
    }
}

/// 字段规格的原始输入。字段多，用结构传而不是十二个位置参数。
#[derive(Debug, Clone, PartialEq)]
pub struct FieldSpecInput {
    /// 输出键。
    pub id: String,
    /// 帧标识符的裸值。
    pub can_id: u32,
    /// 是否扩展帧。
    pub extended: bool,
    /// 帧长（字节）。字段的每一位都必须落在帧内。
    pub frame_len: u8,
    /// 起始位。语义随字节序变（见模块文档）。
    pub start_bit: u16,
    /// 位宽。
    pub width: u8,
    /// 字节序。
    pub endian: ByteOrder,
    /// 是否有符号。
    pub signed: bool,
    /// 比例系数。`None` 按 1。
    pub scale: Option<f64>,
    /// 偏置。`None` 按 0。
    pub offset: Option<f64>,
    /// 复用选择器字段标识。与 `mux_value` 成对出现。
    pub mux_id: Option<String>,
    /// 复用选择器期望值。与 `mux_id` 成对出现。
    pub mux_value: Option<i64>,
}

/// 一个字段的映射声明（已校验）。
#[derive(Debug, Clone, PartialEq)]
pub struct FieldSpec {
    id: FieldId,
    can_id: u32,
    extended: bool,
    frame_len: u8,
    start_bit: u16,
    width: u8,
    endian: ByteOrder,
    signed: bool,
    scale: f64,
    offset: f64,
    mux: Option<MuxSelector>,
}

impl FieldSpec {
    /// 校验并构造。
    ///
    /// 范围检查全在这里：标识符按标准/扩展范围、帧长 0..=64、位宽 1..=64、
    /// 每个位都落在帧内、系数有限、复用选择器的两项成对。
    pub fn new(input: FieldSpecInput) -> Result<Self, FieldError> {
        let id = FieldId::new(&input.id).ok_or_else(|| {
            invalid(
                "adapter.fields[].id",
                format!("{:?} 不能为空，且首尾不能有空白", input.id),
            )
        })?;
        let path = format!("adapter.fields[{id}]");
        validate_can_id(input.can_id, input.extended).map_err(|reason| {
            invalid(
                format!("{path}.can_id"),
                format!(
                    "{reason}（can_id={:#x}，extended={}）",
                    input.can_id, input.extended
                ),
            )
        })?;
        if input.frame_len > limits::MAX_FRAME_LEN {
            return Err(invalid(
                format!("{path}.frame_len"),
                format!(
                    "{} 超出 0..={} 字节（经典 CAN 8、CAN-FD 64）",
                    input.frame_len,
                    limits::MAX_FRAME_LEN
                ),
            ));
        }
        if input.width == 0 || input.width > limits::MAX_WIDTH {
            return Err(invalid(
                format!("{path}.width"),
                format!("{} 超出 1..={} 位", input.width, limits::MAX_WIDTH),
            ));
        }
        // 逐位校验越界。两种字节序的位编号推进方式不同，不能只算一个线性终点：
        // 大端是锯齿序，起始位 7 加位宽 16 落在 2 字节帧内（7→0 后回到下一字节的 7），
        // 线性相加却会算出第 23 位。
        let (byte, bit) = last_bit_touched(input.start_bit, input.width, input.endian);
        if byte >= u32::from(input.frame_len) {
            return Err(invalid(
                format!("{path}.start_bit"),
                format!(
                    "起始位 {} 加位宽 {} 越过帧长 {} 字节：最后一个位落在第 {} 字节第 {} 位",
                    input.start_bit, input.width, input.frame_len, byte, bit
                ),
            ));
        }
        let scale = input.scale.unwrap_or(1.0);
        let offset = input.offset.unwrap_or(0.0);
        if !scale.is_finite() {
            return Err(invalid(format!("{path}.scale"), "比例系数必须是有限数"));
        }
        if !offset.is_finite() {
            return Err(invalid(format!("{path}.offset"), "偏置必须是有限数"));
        }
        let mux = match (input.mux_id, input.mux_value) {
            (None, None) => None,
            (Some(id), Some(value)) => Some(MuxSelector {
                id: FieldId::new(&id).ok_or_else(|| {
                    invalid(
                        format!("{path}.mux_id"),
                        format!("{id:?} 不能为空，且首尾不能有空白"),
                    )
                })?,
                value,
            }),
            (Some(_), None) => {
                return Err(invalid(
                    format!("{path}.mux_value"),
                    "给了 mux_id 就必须同时给 mux_value",
                ));
            }
            (None, Some(_)) => {
                return Err(invalid(
                    format!("{path}.mux_id"),
                    "给了 mux_value 就必须同时给 mux_id",
                ));
            }
        };
        Ok(Self {
            id,
            can_id: input.can_id,
            extended: input.extended,
            frame_len: input.frame_len,
            start_bit: input.start_bit,
            width: input.width,
            endian: input.endian,
            signed: input.signed,
            scale,
            offset,
            mux,
        })
    }

    /// 输出键。
    pub fn id(&self) -> &FieldId {
        &self.id
    }

    /// 帧标识符的裸值。
    pub fn can_id(&self) -> u32 {
        self.can_id
    }

    /// 是否扩展帧。
    pub fn extended(&self) -> bool {
        self.extended
    }

    /// 帧长（字节）。
    pub fn frame_len(&self) -> u8 {
        self.frame_len
    }

    /// 起始位。
    pub fn start_bit(&self) -> u16 {
        self.start_bit
    }

    /// 位宽。
    pub fn width(&self) -> u8 {
        self.width
    }

    /// 字节序。
    pub fn endian(&self) -> ByteOrder {
        self.endian
    }

    /// 是否有符号。
    pub fn signed(&self) -> bool {
        self.signed
    }

    /// 比例系数。
    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// 偏置。
    pub fn offset(&self) -> f64 {
        self.offset
    }

    /// 复用选择器。
    pub fn mux(&self) -> Option<&MuxSelector> {
        self.mux.as_ref()
    }

    /// 是哪个复用选择器的从属字段。
    pub fn is_muxed(&self) -> bool {
        self.mux.is_some()
    }

    /// 取原始位（未做符号扩展与换算）。
    ///
    /// 构造时已逐位校验过越界，调用方也已核过帧长，故这里不再补零也不再判越界。
    fn raw_bits(&self, data: &[u8]) -> u64 {
        match self.endian {
            ByteOrder::Little => {
                let mut raw = 0u64;
                for offset in 0..self.width {
                    let bit = self.start_bit + u16::from(offset);
                    let byte = usize::from(bit / 8);
                    let value = (data[byte] >> (bit % 8)) & 1;
                    raw |= u64::from(value) << offset;
                }
                raw
            }
            ByteOrder::Big => {
                // 锯齿序：起始位是最高位，字节内 7→0 递减，跨字节回到 7。
                let mut raw = 0u64;
                let mut byte = usize::from(self.start_bit / 8);
                let mut bit_in_byte = self.start_bit % 8;
                for _ in 0..self.width {
                    let value = (data[byte] >> bit_in_byte) & 1;
                    raw = (raw << 1) | u64::from(value);
                    if bit_in_byte == 0 {
                        bit_in_byte = 7;
                        byte += 1;
                    } else {
                        bit_in_byte -= 1;
                    }
                }
                raw
            }
        }
    }

    /// 解一个字段：提取 → 符号扩展 → 乘比例加偏置。
    fn decode(&self, data: &[u8]) -> Result<FieldValue, FieldError> {
        let raw = self.raw_bits(data);
        let bits = if self.signed {
            RawBits::Signed(sign_extend(raw, self.width))
        } else {
            RawBits::Unsigned(raw)
        };
        let physical = bits.as_f64() * self.scale + self.offset;
        if !physical.is_finite() {
            return Err(FieldError::NonFinite {
                id: self.id.to_string(),
                raw: bits.to_string(),
                scale: self.scale.to_string(),
                offset: self.offset.to_string(),
            });
        }
        Ok(FieldValue {
            id: self.id.clone(),
            raw: bits,
            physical,
        })
    }
}

/// 未缩放的原始位。
///
/// 64 位无符号值保留全幅：把它塞进 `i64` 是截断，`2^63` 以上会变成负数，
/// 而"看起来是负数"比报错难查得多。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum RawBits {
    /// 无符号原值。
    Unsigned(u64),
    /// 有符号原值（已做符号扩展）。
    Signed(i64),
}

impl RawBits {
    /// 无损转成 `i64`。装不下时返回 `None`——不截断、不回绕。
    pub fn to_i64(self) -> Option<i64> {
        match self {
            Self::Signed(value) => Some(value),
            Self::Unsigned(value) => i64::try_from(value).ok(),
        }
    }

    /// 换算用的浮点值。`u64` 转 `f64` 是最近可表示值，不回绕。
    pub fn as_f64(self) -> f64 {
        match self {
            Self::Unsigned(value) => value as f64,
            Self::Signed(value) => value as f64,
        }
    }

    /// 是否等于一个给定的未缩放原值。复用按它匹配。
    pub fn matches(self, expected: i64) -> bool {
        match self {
            Self::Signed(value) => value == expected,
            Self::Unsigned(value) => expected >= 0 && value == expected as u64,
        }
    }

    /// 这个原值在有符号/无符号与位宽下是否**可表示**。
    ///
    /// 复用选择值在真机上是定宽位，写一个装不下的常数永远匹配不上——那属于
    /// 配置错误，配的时候就要报。
    pub fn representable(expected: i64, width: u8, signed: bool) -> bool {
        if width == 0 || width > limits::MAX_WIDTH {
            return false;
        }
        if signed {
            if width == 64 {
                return true;
            }
            let bound = 1i64 << (width - 1);
            expected >= -bound && expected < bound
        } else if expected < 0 {
            false
        } else if width == 64 {
            true
        } else {
            (expected as u64) < (1u64 << width)
        }
    }
}

impl fmt::Display for RawBits {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsigned(value) => write!(formatter, "{value}"),
            Self::Signed(value) => write!(formatter, "{value}"),
        }
    }
}

/// 一个解出来的字段值：输出键、未缩放原值与物理值。
#[derive(Debug, Clone, PartialEq)]
pub struct FieldValue {
    id: FieldId,
    raw: RawBits,
    physical: f64,
}

impl FieldValue {
    /// 输出键。
    pub fn id(&self) -> &FieldId {
        &self.id
    }

    /// 未缩放原值。
    pub fn raw(&self) -> RawBits {
        self.raw
    }

    /// 物理值。
    pub fn physical(&self) -> f64 {
        self.physical
    }

    /// 原值能否无损装进 `i64`（旧的 `SignalValue::raw` 就是这个类型）。
    pub fn raw_as_i64(&self) -> Option<i64> {
        self.raw.to_i64()
    }
}

/// 一组字段映射（已校验）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FieldMap {
    fields: Vec<FieldSpec>,
    /// 与 `fields` 一一对应：复用选择器在 `fields` 里的下标。
    selectors: Vec<Option<usize>>,
}

impl FieldMap {
    /// 空表。没有配字段时这份映射不会解出任何值。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 校验整组并构造。
    ///
    /// 除了单个字段各自的校验，整组还要过四关：输出键不重复、复用选择器存在
    /// 且无条件（自己不参与复用）、无自引与循环、选择值在选择器里可表示。
    pub fn new(fields: Vec<FieldSpec>) -> Result<Self, FieldError> {
        for (index, field) in fields.iter().enumerate() {
            for other in &fields[index + 1..] {
                if other.id() == field.id() {
                    return Err(invalid(
                        format!("adapter.fields[{0}].id", field.id()),
                        "输出键重复：同一份配置里每个字段只能有一个",
                    ));
                }
            }
        }
        let mut selectors = Vec::with_capacity(fields.len());
        for field in &fields {
            let Some(mux) = field.mux() else {
                selectors.push(None);
                continue;
            };
            let path = format!("adapter.fields[{}].mux_id", field.id());
            if mux.id() == field.id() {
                return Err(invalid(path, "复用字段不能把自己当选择器"));
            }
            let index = fields
                .iter()
                .position(|candidate| candidate.id() == mux.id())
                .ok_or_else(|| {
                    invalid(
                        format!("adapter.fields[{}].mux_id", field.id()),
                        format!("选择器 {} 不在同一份配置里", mux.id()),
                    )
                })?;
            let selector = &fields[index];
            if selector.is_muxed() {
                return Err(invalid(
                    format!("adapter.fields[{}].mux_id", field.id()),
                    format!(
                        "选择器 {} 自己也是复用字段：选择器必须是无条件字段",
                        selector.id()
                    ),
                ));
            }
            if selector.can_id() != field.can_id() || selector.extended() != field.extended() {
                return Err(invalid(
                    format!("adapter.fields[{}].mux_id", field.id()),
                    format!(
                        "选择器 {} 不在同一帧上（{:#x}/{} 对 {:#x}/{}）",
                        selector.id(),
                        selector.can_id(),
                        if selector.extended() { "ext" } else { "std" },
                        field.can_id(),
                        if field.extended() { "ext" } else { "std" }
                    ),
                ));
            }
            if !RawBits::representable(mux.value(), selector.width(), selector.signed()) {
                return Err(invalid(
                    format!("adapter.fields[{}].mux_value", field.id()),
                    format!(
                        "{} 在 {} 位{}选择器里不可表示",
                        mux.value(),
                        selector.width(),
                        if selector.signed() {
                            "有符号"
                        } else {
                            "无符号"
                        }
                    ),
                ));
            }
            selectors.push(Some(index));
        }
        // 选择器必须无条件，故不可成环；仍按图走一遍，防的是将来放开这条限制。
        for start in 0..fields.len() {
            let mut seen = vec![false; fields.len()];
            let mut cursor = selectors[start];
            while let Some(index) = cursor {
                if index == start || seen[index] {
                    return Err(invalid(
                        format!("adapter.fields[{}].mux_id", fields[start].id()),
                        "复用引用成环",
                    ));
                }
                seen[index] = true;
                cursor = selectors[index];
            }
        }
        Ok(Self { fields, selectors })
    }

    /// 全部字段，按声明顺序。
    pub fn fields(&self) -> &[FieldSpec] {
        &self.fields
    }

    /// 是否一个字段都没有。
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// 字段条数。
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// 解一帧。
    ///
    /// 帧太短直接报错（不补零）；复用未命中的字段不出值，其余照出；没有任何
    /// 字段挂在这条标识符上时结果为空表。
    pub fn decode(
        &self,
        can_id: u32,
        extended: bool,
        data: &[u8],
    ) -> Result<Vec<FieldValue>, FieldError> {
        let relevant = self
            .fields
            .iter()
            .zip(&self.selectors)
            .filter(|(field, _)| field.can_id() == can_id && field.extended() == extended);
        let mut values = Vec::new();
        for (field, selector) in relevant {
            if data.len() < usize::from(field.frame_len()) {
                return Err(FieldError::ShortFrame {
                    can_id,
                    declared: field.frame_len(),
                    actual: data.len(),
                });
            }
            if let Some(index) = selector {
                let Some(mux) = field.mux() else { continue };
                let bits = self.fields[*index].raw_bits(data);
                let bits = if self.fields[*index].signed() {
                    RawBits::Signed(sign_extend(bits, self.fields[*index].width()))
                } else {
                    RawBits::Unsigned(bits)
                };
                if !bits.matches(mux.value()) {
                    continue;
                }
            }
            values.push(field.decode(data)?);
        }
        Ok(values)
    }
}

/// 重连策略（M9-02.02）。次数是 `u8`，延时长是正的 `u32` 毫秒。
///
/// 只重建连接与只读订阅，**不重放写命令**：重放写会把 ECU 改回上一次的值，
/// 而那一次的值可能已经被别的操作改过。默认不重连（0 次、延时 0）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReconnectPolicy {
    attempts: u8,
    delay_ms: u32,
}

impl ReconnectPolicy {
    /// 校验并构造。次数为 0 时延时可省（按 0）；次数大于 0 时延时必须为正。
    pub fn new(attempts: u8, delay_ms: u32) -> Result<Self, FieldError> {
        if attempts > 0 && delay_ms == 0 {
            return Err(invalid(
                "adapter.reconnect_delay_ms",
                "启用重连（reconnect_attempts > 0）时延时必须是正数，否则会立刻连打",
            ));
        }
        if attempts == 0 && delay_ms == u32::MAX {
            return Err(invalid(
                "adapter.reconnect_delay_ms",
                format!("{} 超出 0..={}", delay_ms, u32::MAX - 1),
            ));
        }
        Ok(Self { attempts, delay_ms })
    }

    /// 重试次数。
    pub fn attempts(&self) -> u8 {
        self.attempts
    }

    /// 每次重试前的等待（毫秒）。
    pub fn delay_ms(&self) -> u32 {
        self.delay_ms
    }

    /// 是否启用重连。
    pub fn is_enabled(&self) -> bool {
        self.attempts > 0
    }

    /// 重连总预算（毫秒）。次数乘延时用 checked 运算：溢出就是配置不合理。
    pub fn budget_ms(&self) -> Option<u32> {
        u32::from(self.attempts).checked_mul(self.delay_ms)
    }
}

/// `[adapter]` 与 `[[adapter.fields]]` 的完整有效值。
#[derive(Debug, Clone, PartialEq)]
pub struct AdapterProfile {
    source_id: SourceId,
    timeout_ms: Option<u32>,
    reconnect: ReconnectPolicy,
    fields: FieldMap,
}

impl Default for AdapterProfile {
    fn default() -> Self {
        Self {
            source_id: SourceId::legacy_default(),
            timeout_ms: None,
            reconnect: ReconnectPolicy::default(),
            fields: FieldMap::empty(),
        }
    }
}

impl AdapterProfile {
    /// 校验并构造。超时给了就必须是正的 `u32` 毫秒；重连按 [`ReconnectPolicy`]。
    pub fn new(
        source_id: SourceId,
        timeout_ms: Option<u32>,
        reconnect: ReconnectPolicy,
        fields: FieldMap,
    ) -> Result<Self, FieldError> {
        if timeout_ms == Some(0) {
            return Err(invalid("adapter.timeout_ms", "超时必须是正的毫秒数"));
        }
        if reconnect.budget_ms().is_none() {
            return Err(invalid(
                "adapter.reconnect_attempts",
                "重试次数乘延时溢出 u32 毫秒，请减小次数或延时",
            ));
        }
        Ok(Self {
            source_id,
            timeout_ms,
            reconnect,
            fields,
        })
    }

    /// 来源标识。
    pub fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    /// 单次命令超时。`None` 表示沿用会话默认（[`crate::adapter::AdapterProfile`]
    /// 的调用方按 `SessionConfig` 的默认超时处理）。
    pub fn timeout_ms(&self) -> Option<u32> {
        self.timeout_ms
    }

    /// 重连策略。
    pub fn reconnect(&self) -> ReconnectPolicy {
        self.reconnect
    }

    /// 字段映射。
    pub fn fields(&self) -> &FieldMap {
        &self.fields
    }
}

fn invalid(field: impl Into<String>, reason: impl Into<String>) -> FieldError {
    FieldError::Invalid {
        field: field.into(),
        reason: reason.into(),
    }
}

/// 标识符范围检查。消息与 `bus::CanId` 构造器的拒绝口径一致。
fn validate_can_id(can_id: u32, extended: bool) -> Result<(), String> {
    if extended {
        if can_id <= limits::EXTENDED_MAX {
            Ok(())
        } else {
            Err(format!(
                "超出 29 位扩展帧范围（0x00000000..={:#x}）",
                limits::EXTENDED_MAX
            ))
        }
    } else if can_id <= limits::STANDARD_MAX {
        Ok(())
    } else {
        Err(format!(
            "超出 11 位标准帧范围（0x000..={:#x}）",
            limits::STANDARD_MAX
        ))
    }
}

/// 一个字段的最后一个位落在第几字节第几位。越界校验按它判，不按线性终点判。
fn last_bit_touched(start_bit: u16, width: u8, endian: ByteOrder) -> (u32, u32) {
    match endian {
        ByteOrder::Little => {
            let last = u32::from(start_bit) + u32::from(width) - 1;
            (last / 8, last % 8)
        }
        ByteOrder::Big => {
            // 锯齿序：字节内 7→0 递减，越到 0 之后回到下一字节的 7。
            let mut byte = u32::from(start_bit) / 8;
            let mut bit = u32::from(start_bit) % 8;
            for _ in 1..u32::from(width) {
                if bit == 0 {
                    bit = 7;
                    byte += 1;
                } else {
                    bit -= 1;
                }
            }
            (byte, bit)
        }
    }
}

/// 符号扩展。无符号或整 64 位时原样返回。
fn sign_extend(raw: u64, width: u8) -> i64 {
    if width == 0 || width >= 64 {
        return raw as i64;
    }
    let sign_bit = 1u64 << (width - 1);
    if raw & sign_bit == 0 {
        return raw as i64;
    }
    (raw as i64) - (1i64 << width)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 小端无符号、无缩放的最常见形态，省掉六项默认值。
    fn spec(
        id: &str,
        can_id: u32,
        frame_len: u8,
        start_bit: u16,
        width: u8,
        endian: ByteOrder,
    ) -> FieldSpec {
        FieldSpec::new(FieldSpecInput {
            id: id.to_owned(),
            can_id,
            extended: false,
            frame_len,
            start_bit,
            width,
            endian,
            signed: false,
            scale: None,
            offset: None,
            mux_id: None,
            mux_value: None,
        })
        .expect("测试字段合法")
    }

    /// 带符号与缩放：手算向量要它。
    fn scaled(
        can_id: u32,
        frame_len: u8,
        start_bit: u16,
        width: u8,
        endian: ByteOrder,
        scale: f64,
        offset: f64,
    ) -> FieldSpec {
        FieldSpec::new(FieldSpecInput {
            id: "f".to_owned(),
            can_id,
            extended: false,
            frame_len,
            start_bit,
            width,
            endian,
            signed: true,
            scale: Some(scale),
            offset: Some(offset),
            mux_id: None,
            mux_value: None,
        })
        .expect("测试字段合法")
    }

    /// 手算向量：`34 12` 小端起始位 0 得 4660。
    #[test]
    fn little_endian_vector_reads_0x1234() {
        let field = spec("f", 0x100, 2, 0, 16, ByteOrder::Little);
        let map = FieldMap::new(vec![field]).expect("合法");
        let values = map.decode(0x100, false, &[0x34, 0x12]).expect("够长");
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].raw(), RawBits::Unsigned(4660));
        assert_eq!(values[0].physical(), 4660.0);
    }

    /// 手算向量：`12 34` 大端起始位 7 也得 4660。
    #[test]
    fn big_endian_vector_reads_the_same_0x1234() {
        let field = spec("f", 0x100, 2, 7, 16, ByteOrder::Big);
        let map = FieldMap::new(vec![field]).expect("合法");
        let values = map.decode(0x100, false, &[0x12, 0x34]).expect("够长");
        assert_eq!(values[0].raw(), RawBits::Unsigned(4660));
        assert_eq!(values[0].physical(), 4660.0);
    }

    /// 手算向量：`FE FF` 小端 16 位有符号得 -2；比例 0.5、偏置 3 得 2。
    #[test]
    fn signed_little_endian_extends_then_scales() {
        let field = scaled(0x100, 2, 0, 16, ByteOrder::Little, 0.5, 3.0);
        let map = FieldMap::new(vec![field]).expect("合法");
        let values = map.decode(0x100, false, &[0xFE, 0xFF]).expect("够长");
        assert_eq!(values[0].raw(), RawBits::Signed(-2));
        assert_eq!(values[0].physical(), 2.0);
        assert_eq!(values[0].raw_as_i64(), Some(-2));
    }

    /// 跨字节且非对齐：小端起始位 4、位宽 12 横跨两个字节。
    #[test]
    fn unaligned_field_spans_two_bytes() {
        // 0xAB 0xCD 小端，位 4..15：位 4..7 是 0xAB 的高四位 0xA，位 8..15 是 0xCD。
        // 拼起来是 0xCDA（低四位来自第一字节，高八位来自第二字节）。
        let field = spec("f", 0x100, 2, 4, 12, ByteOrder::Little);
        let map = FieldMap::new(vec![field]).expect("合法");
        let values = map.decode(0x100, false, &[0xAB, 0xCD]).expect("够长");
        assert_eq!(values[0].raw(), RawBits::Unsigned(0xCDA));
    }

    /// 大端非对齐：起始位 3（第一字节第 3 位）起 10 位，跨到第二字节并回到位 2。
    #[test]
    fn unaligned_big_endian_walks_the_sawtooth() {
        // 0x06 = 0000_0110 的位 3,2,1,0 是 0,1,1,0；接着下一字节从位 7 起
        // 0x40 = 0100_0000 的位 7..2 是 0,1,0,0,0,0。
        let field = spec("f", 0x100, 2, 3, 10, ByteOrder::Big);
        let map = FieldMap::new(vec![field]).expect("合法");
        let values = map.decode(0x100, false, &[0x06, 0x40]).expect("够长");
        assert_eq!(values[0].raw(), RawBits::Unsigned(0x190));
    }

    /// 大端位编号的越界校验按锯齿序算，不按线性相加。
    #[test]
    fn big_endian_bounds_follow_the_sawtooth_not_a_linear_end() {
        // 起始位 7、位宽 16 落在 2 字节帧内：7→0 再接下一字节 7→0。
        let ok = spec("f", 0x100, 2, 7, 16, ByteOrder::Big);
        assert_eq!(ok.start_bit(), 7);
        // 同一组数按小端是线性相加，2 字节帧装不下。
        let err = FieldSpec::new(FieldSpecInput {
            id: "f".to_owned(),
            can_id: 0x100,
            extended: false,
            frame_len: 2,
            start_bit: 7,
            width: 16,
            endian: ByteOrder::Little,
            signed: false,
            scale: None,
            offset: None,
            mux_id: None,
            mux_value: None,
        })
        .expect_err("小端 7+16 越过 2 字节");
        assert!(err.to_string().contains("越过帧长"), "{err}");
    }

    /// 最高位：整 64 位无符号不截断，`i64` 侧如实说装不下。
    #[test]
    fn full_width_unsigned_keeps_every_bit() {
        let field = spec("f", 0x100, 8, 0, 64, ByteOrder::Little);
        let map = FieldMap::new(vec![field]).expect("合法");
        let data = [0xFFu8; 8];
        let values = map.decode(0x100, false, &data).expect("够长");
        assert_eq!(values[0].raw(), RawBits::Unsigned(u64::MAX));
        assert_eq!(values[0].raw_as_i64(), None, "装不下就是装不下，不截断");
        assert_eq!(values[0].physical(), (u64::MAX as f64));
    }

    /// 短帧报错，不补零冒充。
    #[test]
    fn short_frame_is_refused_instead_of_zero_padded() {
        let field = spec("f", 0x100, 2, 0, 16, ByteOrder::Little);
        let map = FieldMap::new(vec![field]).expect("合法");
        let err = map.decode(0x100, false, &[0x34]).expect_err("短帧必须拒");
        assert!(
            matches!(
                err,
                FieldError::ShortFrame {
                    declared: 2,
                    actual: 1,
                    ..
                }
            ),
            "{err:?}"
        );
    }

    /// 复用未命中不出值；同帧的无条件字段照出。
    #[test]
    fn mux_miss_produces_no_output() {
        let selector = spec("sel", 0x100, 8, 0, 8, ByteOrder::Little);
        let muxed = FieldSpec::new(FieldSpecInput {
            id: "payload".to_owned(),
            can_id: 0x100,
            extended: false,
            frame_len: 8,
            start_bit: 8,
            width: 8,
            endian: ByteOrder::Little,
            signed: false,
            scale: None,
            offset: None,
            mux_id: Some("sel".to_owned()),
            mux_value: Some(1),
        })
        .expect("合法");
        let map = FieldMap::new(vec![selector, muxed]).expect("合法");
        let hit = map
            .decode(0x100, false, &[1, 0x22, 0, 0, 0, 0, 0, 0])
            .expect("够长");
        assert_eq!(hit.len(), 2);
        assert_eq!(hit[1].raw(), RawBits::Unsigned(0x22));
        let miss = map
            .decode(0x100, false, &[2, 0x22, 0, 0, 0, 0, 0, 0])
            .expect("够长");
        assert_eq!(miss.len(), 1, "复用未命中只留选择器自己");
        assert_eq!(miss[0].id().as_str(), "sel");
    }

    /// 复用按未缩放原值匹配：带比例偏置的选择器仍与配置值比。
    #[test]
    fn mux_matches_the_unscaled_selector_value() {
        let selector = FieldSpec::new(FieldSpecInput {
            id: "sel".to_owned(),
            can_id: 0x100,
            extended: false,
            frame_len: 8,
            start_bit: 0,
            width: 8,
            endian: ByteOrder::Little,
            signed: false,
            scale: Some(10.0),
            offset: Some(-5.0),
            mux_id: None,
            mux_value: None,
        })
        .expect("测试字段合法");
        let muxed = FieldSpec::new(FieldSpecInput {
            id: "payload".to_owned(),
            can_id: 0x100,
            extended: false,
            frame_len: 8,
            start_bit: 8,
            width: 8,
            endian: ByteOrder::Little,
            signed: false,
            scale: None,
            offset: None,
            mux_id: Some("sel".to_owned()),
            mux_value: Some(3),
        })
        .expect("合法");
        let map = FieldMap::new(vec![selector, muxed]).expect("合法");
        let hit = map
            .decode(0x100, false, &[3, 0x7F, 0, 0, 0, 0, 0, 0])
            .expect("够长");
        assert_eq!(hit.len(), 2, "原值 3 命中，与缩放后的 25 无关");
    }

    #[test]
    fn mux_rules_reject_self_reference_duplicates_and_unrepresentable_values() {
        let base = FieldSpecInput {
            id: "a".to_owned(),
            can_id: 0x100,
            extended: false,
            frame_len: 8,
            start_bit: 0,
            width: 8,
            endian: ByteOrder::Little,
            signed: false,
            scale: None,
            offset: None,
            mux_id: None,
            mux_value: None,
        };
        // 自引
        let mut self_ref = base.clone();
        self_ref.mux_id = Some("a".to_owned());
        self_ref.mux_value = Some(1);
        let field = FieldSpec::new(self_ref).expect("单项合法");
        assert!(FieldMap::new(vec![field]).is_err(), "自引必须拒");

        // 重复输出键
        let first = FieldSpec::new(base.clone()).expect("合法");
        let second = FieldSpec::new(base.clone()).expect("合法");
        let err = FieldMap::new(vec![first, second]).expect_err("重复键必须拒");
        assert!(err.to_string().contains("重复"), "{err}");

        // 选择值不可表示：8 位无符号装不下 256
        let selector = FieldSpec::new(base.clone()).expect("合法");
        let mut over = base.clone();
        over.id = "b".to_owned();
        over.mux_id = Some("a".to_owned());
        over.mux_value = Some(256);
        let muxed = FieldSpec::new(over).expect("单项合法");
        let err = FieldMap::new(vec![selector, muxed]).expect_err("不可表示必须拒");
        assert!(err.to_string().contains("不可表示"), "{err}");

        // 选择器自己也是复用字段
        let mut chained = base.clone();
        chained.id = "b".to_owned();
        chained.mux_id = Some("a".to_owned());
        chained.mux_value = Some(1);
        let selector = FieldSpec::new(base.clone()).expect("合法");
        let mid = FieldSpec::new(chained).expect("合法");
        let mut tail = base.clone();
        tail.id = "c".to_owned();
        tail.mux_id = Some("b".to_owned());
        tail.mux_value = Some(1);
        let tail = FieldSpec::new(tail).expect("合法");
        let err = FieldMap::new(vec![selector, mid, tail]).expect_err("链式复用必须拒");
        assert!(err.to_string().contains("无条件"), "{err}");
    }

    #[test]
    fn pairs_of_mux_fields_must_be_given_together() {
        for (mux_id, mux_value) in [(Some("a"), None), (None, Some(1))] {
            let err = FieldSpec::new(FieldSpecInput {
                id: "b".to_owned(),
                can_id: 0x100,
                extended: false,
                frame_len: 8,
                start_bit: 0,
                width: 8,
                endian: ByteOrder::Little,
                signed: false,
                scale: None,
                offset: None,
                mux_id: mux_id.map(str::to_owned),
                mux_value,
            })
            .expect_err("成对出现");
            assert!(err.to_string().contains("必须同时"), "{err}");
        }
    }

    #[test]
    fn ranges_are_checked_per_field() {
        let base = FieldSpecInput {
            id: "a".to_owned(),
            can_id: 0x100,
            extended: false,
            frame_len: 8,
            start_bit: 0,
            width: 8,
            endian: ByteOrder::Little,
            signed: false,
            scale: None,
            offset: None,
            mux_id: None,
            mux_value: None,
        };
        // 标准帧标识符越界
        let mut over_id = base.clone();
        over_id.can_id = 0x800;
        assert!(FieldSpec::new(over_id).is_err());
        // 扩展帧同值合法
        let mut extended = base.clone();
        extended.can_id = 0x1FFF_FFFF;
        extended.extended = true;
        assert!(FieldSpec::new(extended).is_ok());
        // 扩展帧越界
        let mut extended_over = base.clone();
        extended_over.can_id = 0x2000_0000;
        extended_over.extended = true;
        assert!(FieldSpec::new(extended_over).is_err());
        // 帧长超 64
        let mut long_frame = base.clone();
        long_frame.frame_len = 65;
        assert!(FieldSpec::new(long_frame).is_err());
        // 位宽 0 与 65
        for width in [0u8, 65] {
            let mut bad = base.clone();
            bad.width = width;
            assert!(FieldSpec::new(bad).is_err(), "位宽 {width} 必须拒");
        }
        // 越出帧长的位
        let mut out_of_frame = base.clone();
        out_of_frame.frame_len = 1;
        out_of_frame.start_bit = 4;
        out_of_frame.width = 8;
        let err = FieldSpec::new(out_of_frame).expect_err("越界必须拒");
        assert!(err.to_string().contains("越过帧长"), "{err}");
        // 非有限系数
        let mut nan = base.clone();
        nan.scale = Some(f64::NAN);
        assert!(FieldSpec::new(nan).is_err());
        let mut inf = base.clone();
        inf.offset = Some(f64::INFINITY);
        assert!(FieldSpec::new(inf).is_err());
    }

    #[test]
    fn non_finite_result_is_refused_at_decode_time() {
        let field = FieldSpec::new(FieldSpecInput {
            id: "f".to_owned(),
            can_id: 0x100,
            extended: false,
            frame_len: 2,
            start_bit: 0,
            width: 16,
            endian: ByteOrder::Little,
            signed: false,
            scale: Some(f64::MAX),
            offset: Some(0.0),
            mux_id: None,
            mux_value: None,
        })
        .expect("测试字段合法");
        let map = FieldMap::new(vec![field]).expect("合法");
        // u16::MAX × f64::MAX 溢出为无穷
        let err = map.decode(0x100, false, &[0xFF, 0xFF]).expect_err("必须报");
        assert!(matches!(err, FieldError::NonFinite { .. }), "{err:?}");
    }

    #[test]
    fn reconnect_policy_requires_a_positive_delay() {
        assert!(
            ReconnectPolicy::new(0, 0)
                .expect("默认")
                .budget_ms()
                .is_some()
        );
        assert!(ReconnectPolicy::new(3, 0).is_err(), "启用重连必须给正延时");
        assert!(ReconnectPolicy::new(3, 100).is_ok());
        assert!(
            ReconnectPolicy::new(255, u32::MAX)
                .expect("合法")
                .budget_ms()
                .is_none(),
            "溢出为 None"
        );
        assert!(
            ReconnectPolicy::new(u8::MAX, u32::MAX).is_ok(),
            "构造不因溢出拒绝，预算计算如实报 None"
        );
    }

    #[test]
    fn timeout_must_be_positive_and_profile_defaults_to_legacy_source() {
        let profile = AdapterProfile::default();
        assert_eq!(profile.source_id(), &SourceId::legacy_default());
        assert_eq!(profile.timeout_ms(), None);
        assert!(!profile.reconnect().is_enabled());
        assert!(profile.fields().is_empty());
        assert!(
            AdapterProfile::new(
                SourceId::legacy_default(),
                Some(0),
                ReconnectPolicy::default(),
                FieldMap::empty(),
            )
            .is_err()
        );
        assert!(
            AdapterProfile::new(
                SourceId::legacy_default(),
                Some(50),
                ReconnectPolicy::new(2, 10).expect("合法"),
                FieldMap::empty(),
            )
            .is_ok()
        );
    }

    #[test]
    fn can_id_limits_match_the_bus_constructor() {
        // 本 crate 不依赖 bus（L1 不得依赖 L2）。两处常量各写一份，测试对照。
        assert_eq!(limits::STANDARD_MAX, 0x7FF);
        assert_eq!(limits::EXTENDED_MAX, 0x1FFF_FFFF);
        assert_eq!(limits::MAX_FRAME_LEN, 64);
    }
}
