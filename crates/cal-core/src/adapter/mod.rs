//! 统一适配模型：能力声明、来源标识与标准事件载荷。
//!
//! 本模块是跨 crate 的**轻量**契约：只放标识、标签与载荷的数据形状，不碰
//! 总线、SDK、协议栈或异步运行时（[D-17]）。原始帧怎么收、协议怎么对话归
//! `session` 与 `xcp`；运行时事件怎么组合、布局怎么随样本入队也归 `session`；
//! `proto` 只把这些形状翻译成线格式。
//!
//! 三类事件（原始 CAN 帧、XCP DTO、已解析信号）共用同一个 [`AdapterEvent`]，
//! 调用方只按 [`Capability`] 与 [`EventData`] 分支，不按后端名或厂商名分支。
//!
//! [D-17]: ../../../docs/decisions.md#d-17-crate-分档与依赖方向

pub mod fields;

use std::collections::BTreeSet;
use std::fmt;

use serde::Serialize;

use crate::ir::MeasurementId;

pub use fields::{
    AdapterProfile, FieldError, FieldId, FieldMap, FieldSpec, FieldSpecInput, FieldValue,
    MuxSelector, RawBits, ReconnectPolicy,
};

/// 一个来源声明的能力。
///
/// 能力表按来源逐项声明；没声明的能力一律拒绝调用，不拿"大概是空的"糊过去。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Capability {
    /// 能枚举出在线通道。
    Enumerate,
    /// 能收原始帧。
    RawReceive,
    /// 能发原始帧。
    RawTransmit,
    /// 能发 XCP 命令事务。
    XcpCommands,
    /// 能出 DTO 数据流。
    DtoStream,
    /// 能出已解析的信号值（带物理值与单位）。
    SignalValues,
    /// 能写 ECU 内存（并且有变量语义与审计）。
    Write,
}

impl Capability {
    /// 全部能力，顺序稳定：能力表的对外输出按它排列。
    pub const ALL: [Self; 7] = [
        Self::Enumerate,
        Self::RawReceive,
        Self::RawTransmit,
        Self::XcpCommands,
        Self::DtoStream,
        Self::SignalValues,
        Self::Write,
    ];

    /// 线格式与诊断用的稳定标签。一经发布不改名：持久配置按它引用能力。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Enumerate => "enumerate",
            Self::RawReceive => "raw_receive",
            Self::RawTransmit => "raw_transmit",
            Self::XcpCommands => "xcp_commands",
            Self::DtoStream => "dto_stream",
            Self::SignalValues => "signal_values",
            Self::Write => "write",
        }
    }

    /// 按标签解析。未知标签返回 `None`——调用方据此给明确诊断，不猜。
    pub fn parse(label: &str) -> Option<Self> {
        let key = label.trim();
        Self::ALL.into_iter().find(|cap| cap.label() == key)
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// 一组能力。
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct CapabilitySet {
    items: BTreeSet<Capability>,
}

impl CapabilitySet {
    /// 空集。
    pub fn new() -> Self {
        Self::default()
    }

    /// 逐项给。重复项自然去重。
    pub fn of(items: impl IntoIterator<Item = Capability>) -> Self {
        Self {
            items: items.into_iter().collect(),
        }
    }

    /// 加入一项能力。
    pub fn insert(&mut self, capability: Capability) {
        self.items.insert(capability);
    }

    /// 是否声明过这项能力。
    pub fn contains(&self, capability: Capability) -> bool {
        self.items.contains(&capability)
    }

    /// 是否一项都没有。
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 能力项数。
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// 按固定顺序遍历。
    pub fn iter(&self) -> impl Iterator<Item = Capability> + '_ {
        self.items.iter().copied()
    }

    /// 稳定标签列表，用于线格式与诊断。
    pub fn labels(&self) -> Vec<&'static str> {
        self.items.iter().map(|cap| cap.label()).collect()
    }

    /// 按标签列表解析。未知标签逐个点名，不静默丢弃。
    pub fn from_labels<'a>(
        labels: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, UnknownCapability> {
        let mut set = Self::new();
        for label in labels {
            let capability =
                Capability::parse(label).ok_or_else(|| UnknownCapability::new(label))?;
            set.insert(capability);
        }
        Ok(set)
    }

    /// 本集合是否被 `declared` 覆盖。
    pub fn is_subset_of(&self, declared: &Self) -> bool {
        self.items.is_subset(&declared.items)
    }

    /// 本集合里 `declared` 没有的项。
    pub fn missing_from(&self, declared: &Self) -> Self {
        Self {
            items: self
                .items
                .difference(&declared.items)
                .copied()
                .collect::<BTreeSet<_>>(),
        }
    }

    /// 并集。多个来源同时供给一条流时，能力就是它们的并集。
    pub fn union(&self, other: &Self) -> Self {
        Self {
            items: self.items.union(&other.items).copied().collect(),
        }
    }
}

impl FromIterator<Capability> for CapabilitySet {
    fn from_iter<T: IntoIterator<Item = Capability>>(items: T) -> Self {
        Self::of(items)
    }
}

impl fmt::Display for CapabilitySet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let labels: Vec<&str> = self.labels();
        if labels.is_empty() {
            formatter.write_str("（无）")
        } else {
            formatter.write_str(&labels.join(","))
        }
    }
}

/// 未知的能力标签。给明确诊断，不猜也不静默丢弃。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownCapability {
    label: String,
}

impl UnknownCapability {
    /// 记下不认识的标签。
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
        }
    }

    /// 不认识的标签原文。
    pub fn label(&self) -> &str {
        &self.label
    }
}

impl fmt::Display for UnknownCapability {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "能力标签 {} 不认识；可用：{}",
            self.label,
            Capability::ALL.map(Capability::label).join("、")
        )
    }
}

impl std::error::Error for UnknownCapability {}

/// 调用了一项来源没有声明的能力。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedCapability {
    source: SourceId,
    capability: Capability,
    declared: CapabilitySet,
}

impl UnsupportedCapability {
    /// 记下来源、被拒的能力与它实际声明的集合。
    pub fn new(source: SourceId, capability: Capability, declared: CapabilitySet) -> Self {
        Self {
            source,
            capability,
            declared,
        }
    }

    /// 来源。
    pub fn source(&self) -> &SourceId {
        &self.source
    }

    /// 被拒的能力。
    pub fn capability(&self) -> Capability {
        self.capability
    }

    /// 该来源实际声明过的能力。
    pub fn declared(&self) -> &CapabilitySet {
        &self.declared
    }
}

impl fmt::Display for UnsupportedCapability {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "来源 {} 没有声明 {} 能力（已声明：{}）",
            self.source, self.capability, self.declared
        )
    }
}

impl std::error::Error for UnsupportedCapability {}

/// 来源标识。v2 配置里的 `source_id` 就是它；旧单源用固定投影
/// [`SourceId::legacy_default`]。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct SourceId(String);

impl SourceId {
    /// 旧单源的固定投影名。改名即换源，不迁移旧计数。
    pub const LEGACY_DEFAULT_NAME: &'static str = "default";

    /// 名字长度上限。
    pub const MAX_LEN: usize = 64;

    /// 构造并校验。空名、空白、控制字符与超长一律拒绝。
    pub fn new(raw: &str) -> Result<Self, InvalidSourceId> {
        let name = raw.trim();
        if name.is_empty() {
            return Err(InvalidSourceId::new(raw, "来源标识不能为空"));
        }
        if name.len() > Self::MAX_LEN {
            return Err(InvalidSourceId::new(raw, "来源标识超过 64 字节"));
        }
        if name.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
            return Err(InvalidSourceId::new(raw, "来源标识不能含空白或控制字符"));
        }
        Ok(Self(name.to_owned()))
    }

    /// 旧单源的固定投影。
    pub fn legacy_default() -> Self {
        Self(Self::LEGACY_DEFAULT_NAME.to_owned())
    }

    /// 常量表用的构造：字面量不合法直接 panic。
    ///
    /// 只在编译期确定的常量上调用；单测覆盖全部常量。
    pub fn constant(raw: &'static str) -> Self {
        match Self::new(raw) {
            Ok(id) => id,
            Err(err) => panic!("来源标识常量不合法：{err}"),
        }
    }

    /// 文本形式。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// 来源标识不合法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidSourceId {
    raw: String,
    reason: &'static str,
}

impl InvalidSourceId {
    fn new(raw: &str, reason: &'static str) -> Self {
        Self {
            raw: raw.to_owned(),
            reason,
        }
    }

    /// 被拒绝的原文。
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// 拒绝原因。
    pub fn reason(&self) -> &'static str {
        self.reason
    }
}

impl fmt::Display for InvalidSourceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "来源标识 {:?} 不合法：{}", self.raw, self.reason)
    }
}

impl std::error::Error for InvalidSourceId {}

/// daemon 实例标识。进程启动时新建一次，放进流元数据与每条事件的身份里。
///
/// 它把"同一份配置重启后的两次运行"分开：来源、代次与 seq 都从 0 重来，
/// 只看这三样分不出重启前后的两段流。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct DaemonInstanceId(String);

impl DaemonInstanceId {
    /// 标识长度上限。
    pub const MAX_LEN: usize = 64;

    /// 构造并校验。空串与含空白、控制字符的名字一律拒绝。
    pub fn new(raw: &str) -> Result<Self, InvalidInstanceId> {
        let name = raw.trim();
        if name.is_empty() {
            return Err(InvalidInstanceId::new(raw, "实例标识不能为空"));
        }
        if name.len() > Self::MAX_LEN {
            return Err(InvalidInstanceId::new(raw, "实例标识超过 64 字节"));
        }
        if name.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
            return Err(InvalidInstanceId::new(raw, "实例标识不能含空白或控制字符"));
        }
        Ok(Self(name.to_owned()))
    }

    /// 启动时新建：时间、进程号与熵源拼成一个短标识。
    ///
    /// 熵从哪来由调用方决定——本 crate 不引入随机源依赖，也不把墙钟当熵。
    pub fn generate(unix_ms: u64, pid: u32, entropy: u64) -> Self {
        Self(format!("{unix_ms:016x}-{pid:08x}-{entropy:016x}"))
    }

    /// 文本形式。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DaemonInstanceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// 实例标识不合法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidInstanceId {
    raw: String,
    reason: &'static str,
}

impl InvalidInstanceId {
    fn new(raw: &str, reason: &'static str) -> Self {
        Self {
            raw: raw.to_owned(),
            reason,
        }
    }

    /// 被拒绝的原文。
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// 拒绝原因。
    pub fn reason(&self) -> &'static str {
        self.reason
    }
}

impl fmt::Display for InvalidInstanceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "实例标识 {:?} 不合法：{}", self.raw, self.reason)
    }
}

impl std::error::Error for InvalidInstanceId {}

/// 计数到顶。计数不落盘也不回绕：到顶就拒绝继续并报错。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CounterOverflow {
    counter: &'static str,
    value: u64,
}

impl CounterOverflow {
    /// 记下哪个计数到顶了。
    pub const fn new(counter: &'static str, value: u64) -> Self {
        Self { counter, value }
    }

    /// 计数名。
    pub const fn counter(self) -> &'static str {
        self.counter
    }

    /// 到顶时的值。
    pub const fn value(self) -> u64 {
        self.value
    }
}

impl fmt::Display for CounterOverflow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} 计数已到上限 {}，拒绝回绕：请重启会话",
            self.counter, self.value
        )
    }
}

impl std::error::Error for CounterOverflow {}

/// 建链代次。0 表示本实例还没建过链；每次建链成功加一。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ConnectionEpoch(u64);

impl ConnectionEpoch {
    /// 尚未建链。
    pub const UNLINKED: Self = Self(0);

    /// 按值构造。用于线格式与测试。
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// 裸值。
    pub const fn get(self) -> u64 {
        self.0
    }

    /// 下一次代次。到顶即拒绝。
    pub fn checked_next(self) -> Result<Self, CounterOverflow> {
        match self.0.checked_add(1) {
            Some(next) => Ok(Self(next)),
            None => Err(CounterOverflow::new("connection_epoch", self.0)),
        }
    }
}

impl fmt::Display for ConnectionEpoch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// 事件序号。源内从 0 开始，在扇出之前分配。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Seq(u64);

impl Seq {
    /// 第一条事件的序号。
    pub const FIRST: Self = Self(0);

    /// 按值构造。用于线格式与测试。
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// 裸值。
    pub const fn get(self) -> u64 {
        self.0
    }

    /// 下一条序号。到顶返回 `None`——调用方据此停止出流。
    pub const fn checked_next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(next) => Some(Self(next)),
            None => None,
        }
    }
}

impl fmt::Display for Seq {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// 有效配置代次。启动为 0，成功变更加一；不因重连重置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ConfigRevision(u64);

impl ConfigRevision {
    /// 启动时的代次。
    pub const INITIAL: Self = Self(0);

    /// 按值构造。用于线格式与测试。
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// 裸值。
    pub const fn get(self) -> u64 {
        self.0
    }

    /// 下一次代次。到顶即拒绝。
    pub fn checked_next(self) -> Result<Self, CounterOverflow> {
        match self.0.checked_add(1) {
            Some(next) => Ok(Self(next)),
            None => Err(CounterOverflow::new("config_revision", self.0)),
        }
    }
}

impl fmt::Display for ConfigRevision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// 事件时间戳的原点来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TimeOrigin {
    /// 实时采集：相对采集起点的单调微秒。
    CaptureStart,
    /// 回放：沿用日志时间轴（D-25），与实时采集共用同一换算。
    ReplayOrigin,
}

impl TimeOrigin {
    /// 线格式与诊断用的稳定标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::CaptureStart => "capture_start",
            Self::ReplayOrigin => "replay_origin",
        }
    }

    /// 按标签解析。
    pub fn parse(label: &str) -> Option<Self> {
        match label.trim() {
            "capture_start" => Some(Self::CaptureStart),
            "replay_origin" => Some(Self::ReplayOrigin),
            _ => None,
        }
    }
}

impl fmt::Display for TimeOrigin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// 设备原始时间。与流的相对时间分开携带并附来源，不混进主时间轴。
///
/// 单位由来源声明：从站计数器就是 `raw`，不假设它是微秒——换算口径属于对端
/// 语义（[D-27]），猜错比不解释更糟。
///
/// [D-27]: ../../../docs/decisions.md#d-27-对端私有-dto-布局的适配层次标准--描述式配置--脚本
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceTimestamp {
    source: String,
    unit: String,
    value: u64,
}

impl DeviceTimestamp {
    /// 记下来源、单位与原始值。
    pub fn new(source: impl Into<String>, unit: impl Into<String>, value: u64) -> Self {
        Self {
            source: source.into(),
            unit: unit.into(),
            value,
        }
    }

    /// 来源标签（哪个从站、哪种时基）。
    pub fn source(&self) -> &str {
        &self.source
    }

    /// 单位标签。未解释的从站计数器记 `raw`。
    pub fn unit(&self) -> &str {
        &self.unit
    }

    /// 原始值。
    pub fn value(&self) -> u64 {
        self.value
    }
}

/// 时间异常。值照常带上，异常显式标记，不悄悄改数值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
#[non_exhaustive]
pub enum TimeAnomaly {
    /// 时间倒退：本帧时间早于同源已见的最大时间。
    Regression {
        /// 已见的最大时间（微秒）。
        previous_us: u64,
        /// 本帧时间（微秒）。
        current_us: u64,
    },
}

impl TimeAnomaly {
    /// 稳定标签。
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Regression { .. } => "regression",
        }
    }
}

impl fmt::Display for TimeAnomaly {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Regression {
                previous_us,
                current_us,
            } => write!(
                formatter,
                "时间倒退：本帧 {current_us}µs 早于已见的 {previous_us}µs"
            ),
        }
    }
}

/// 事件时间。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventTime {
    timestamp_us: u64,
    origin: TimeOrigin,
    device: Option<DeviceTimestamp>,
    anomaly: Option<TimeAnomaly>,
}

impl EventTime {
    /// 新建：相对原点的单调微秒。
    pub fn new(timestamp_us: u64, origin: TimeOrigin) -> Self {
        Self {
            timestamp_us,
            origin,
            device: None,
            anomaly: None,
        }
    }

    /// 相对原点的微秒值。
    pub fn timestamp_us(&self) -> u64 {
        self.timestamp_us
    }

    /// 原点来源。
    pub fn origin(&self) -> TimeOrigin {
        self.origin
    }

    /// 设备原始时间。缺证据就是 `None`，不编造。
    pub fn device(&self) -> Option<&DeviceTimestamp> {
        self.device.as_ref()
    }

    /// 时间异常标记。
    pub fn anomaly(&self) -> Option<&TimeAnomaly> {
        self.anomaly.as_ref()
    }

    /// 附上设备原始时间。
    pub fn with_device(mut self, device: DeviceTimestamp) -> Self {
        self.device = Some(device);
        self
    }

    /// 附上异常标记。
    pub fn with_anomaly(mut self, anomaly: TimeAnomaly) -> Self {
        self.anomaly = Some(anomaly);
        self
    }
}

/// CAN 帧格式。
///
/// `bus::CanFrame` 没有独立的 FD 位，通道能力（`BusCapabilities::can_fd`）说的是
/// 通道不是帧，因此**缺证据只能记 [`FrameFormat::Unknown`]**：载荷超过经典
/// CAN 的 8 字节才算有据可依的 FD。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FrameFormat {
    /// 经典 CAN（8 字节以内且有据可依）。
    Classic,
    /// CAN-FD。
    Fd,
    /// 没有证据，只能是未知。
    Unknown,
}

impl FrameFormat {
    /// 稳定标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Fd => "fd",
            Self::Unknown => "unknown",
        }
    }

    /// 按标签解析。
    pub fn parse(label: &str) -> Option<Self> {
        match label.trim() {
            "classic" => Some(Self::Classic),
            "fd" => Some(Self::Fd),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// 一帧原始 CAN 事件的载荷：标准/扩展标识符与实际字节。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RawCanFrame {
    id: u32,
    extended: bool,
    data: Vec<u8>,
    format: FrameFormat,
}

impl RawCanFrame {
    /// 新建。标识符范围与长度上限由各层自己的类型把关，这里只承载。
    pub fn new(id: u32, extended: bool, data: Vec<u8>, format: FrameFormat) -> Self {
        Self {
            id,
            extended,
            data,
            format,
        }
    }

    /// 裸标识符。
    pub fn id(&self) -> u32 {
        self.id
    }

    /// 是否扩展帧。
    pub fn extended(&self) -> bool {
        self.extended
    }

    /// 实际字节。
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// 帧格式。缺证据时是 [`FrameFormat::Unknown`]。
    pub fn format(&self) -> FrameFormat {
        self.format
    }

    /// 数据长度。
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// 是否零长度帧。
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

/// 一条已归一的 XCP DTO 载荷：绝对 ODT 编号与剥头后的字节。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct XcpDto {
    pid: u8,
    payload: Vec<u8>,
}

impl XcpDto {
    /// 新建。编号必须是绝对 ODT 编号，载荷必须已经剥掉头。
    pub fn new(pid: u8, payload: Vec<u8>) -> Self {
        Self { pid, payload }
    }

    /// 绝对 ODT 编号。
    pub fn pid(&self) -> u8 {
        self.pid
    }

    /// 载荷。
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

/// 一个已解析的信号值。
///
/// 物理值与单位必带、原始值可缺：换算链断掉时（例如只有物理量没有原始位）
/// 不拿 0 冒充原值。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SignalValue {
    measurement: MeasurementId,
    raw: Option<i64>,
    physical: f64,
    unit: String,
}

impl SignalValue {
    /// 新建。
    pub fn new(measurement: MeasurementId, raw: Option<i64>, physical: f64, unit: String) -> Self {
        Self {
            measurement,
            raw,
            physical,
            unit,
        }
    }

    /// 由 `cal-core` 发放的稳定观测量 ID。
    pub fn measurement(&self) -> &MeasurementId {
        &self.measurement
    }

    /// 原始位。缺证据时是 `None`。
    pub fn raw(&self) -> Option<i64> {
        self.raw
    }

    /// 物理值。
    pub fn physical(&self) -> f64 {
        self.physical
    }

    /// 单位。空串表示没有单位。
    pub fn unit(&self) -> &str {
        &self.unit
    }
}

/// 缺段原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GapReason {
    /// 到了但解不成数据（例如按 DTO 档案剥头失败），这一段没有值。
    RejectedInput,
    /// 消费者落后。缺口沿用首个被覆盖或拒收项的交付序号，不补造源序号。
    SlowConsumer,
    /// 订阅筛选前的广播缓冲发生覆盖，数量包含未必匹配的事件。
    UpstreamLagBeforeFilter,
    /// 建链代次变化造成的界面断层。
    Discontinuity,
}

impl GapReason {
    /// 稳定标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::RejectedInput => "rejected_input",
            Self::SlowConsumer => "slow_consumer",
            Self::UpstreamLagBeforeFilter => "upstream_lag_before_filter",
            Self::Discontinuity => "discontinuity",
        }
    }

    /// 按标签解析。
    pub fn parse(label: &str) -> Option<Self> {
        match label.trim() {
            "rejected_input" => Some(Self::RejectedInput),
            "slow_consumer" => Some(Self::SlowConsumer),
            "upstream_lag_before_filter" => Some(Self::UpstreamLagBeforeFilter),
            "discontinuity" => Some(Self::Discontinuity),
            _ => None,
        }
    }
}

/// 一段缺口。缺了多少写在里面，不靠"没收到"暗示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gap {
    reason: GapReason,
    skipped: u64,
}

impl Gap {
    /// 新建。
    pub fn new(reason: GapReason, skipped: u64) -> Self {
        Self { reason, skipped }
    }

    /// 原因。
    pub fn reason(&self) -> GapReason {
        self.reason
    }

    /// 这一段缺了多少（份）。
    pub fn skipped(&self) -> u64 {
        self.skipped
    }
}

/// 事件载荷。三类采集数据与缺口共用同一个包络。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
#[non_exhaustive]
pub enum EventData {
    /// 一帧原始 CAN 帧。
    RawCan(RawCanFrame),
    /// 一条 XCP DTO。
    XcpDto(XcpDto),
    /// 一个已解析信号值。
    Signal(SignalValue),
    /// 一段缺口。
    Gap(Gap),
}

impl EventData {
    /// 稳定标签：诊断与线格式共用。
    pub const fn label(&self) -> &'static str {
        match self {
            Self::RawCan(_) => "raw_can",
            Self::XcpDto(_) => "xcp_dto",
            Self::Signal(_) => "signal",
            Self::Gap(_) => "gap",
        }
    }
}

/// 事件身份：daemon 实例、来源、建链代次与源内序号。
///
/// 四样一起才唯一：实例分重启，来源分同一进程里的多个来源，代次分重连，
/// 序号分同一次建链内的顺序。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventIdentity {
    instance: DaemonInstanceId,
    source: SourceId,
    epoch: ConnectionEpoch,
    seq: Seq,
}

impl EventIdentity {
    /// 新建。
    pub fn new(
        instance: DaemonInstanceId,
        source: SourceId,
        epoch: ConnectionEpoch,
        seq: Seq,
    ) -> Self {
        Self {
            instance,
            source,
            epoch,
            seq,
        }
    }

    /// daemon 实例。
    pub fn instance(&self) -> &DaemonInstanceId {
        &self.instance
    }

    /// 来源。
    pub fn source(&self) -> &SourceId {
        &self.source
    }

    /// 建链代次。
    pub fn epoch(&self) -> ConnectionEpoch {
        self.epoch
    }

    /// 源内序号。
    pub fn seq(&self) -> Seq {
        self.seq
    }
}

/// 一条适配事件：身份 + 时间 + 有效配置代次 + 载荷。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdapterEvent {
    identity: EventIdentity,
    time: EventTime,
    config_revision: ConfigRevision,
    data: EventData,
}

impl AdapterEvent {
    /// 新建。
    pub fn new(
        identity: EventIdentity,
        time: EventTime,
        config_revision: ConfigRevision,
        data: EventData,
    ) -> Self {
        Self {
            identity,
            time,
            config_revision,
            data,
        }
    }

    /// 事件身份。
    pub fn identity(&self) -> &EventIdentity {
        &self.identity
    }

    /// 时间。
    pub fn time(&self) -> &EventTime {
        &self.time
    }

    /// 相对原点的微秒时间戳。
    pub fn timestamp_us(&self) -> u64 {
        self.time.timestamp_us()
    }

    /// 有效配置代次。
    pub fn config_revision(&self) -> ConfigRevision {
        self.config_revision
    }

    /// 载荷。
    pub fn data(&self) -> &EventData {
        &self.data
    }

    /// 排序键：先按时间，同一时间按序号。
    ///
    /// 同一拍里的多帧常常时间相同，这时它们的相对顺序只由序号决定——序号在
    /// 扇出前分配，所以各消费者的顺序一致。
    pub fn order_key(&self) -> (u64, u64) {
        (self.time.timestamp_us(), self.identity.seq.get())
    }
}

/// 流元数据：实例标识只在流的开头出现一次。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StreamMetadata {
    instance: DaemonInstanceId,
    source: SourceId,
    epoch: ConnectionEpoch,
    config_revision: ConfigRevision,
}

impl StreamMetadata {
    /// 新建。
    pub fn new(
        instance: DaemonInstanceId,
        source: SourceId,
        epoch: ConnectionEpoch,
        config_revision: ConfigRevision,
    ) -> Self {
        Self {
            instance,
            source,
            epoch,
            config_revision,
        }
    }

    /// daemon 实例。
    pub fn instance(&self) -> &DaemonInstanceId {
        &self.instance
    }

    /// 来源。
    pub fn source(&self) -> &SourceId {
        &self.source
    }

    /// 建链代次。
    pub fn epoch(&self) -> ConnectionEpoch {
        self.epoch
    }

    /// 有效配置代次。
    pub fn config_revision(&self) -> ConfigRevision {
        self.config_revision
    }
}

/// 一个来源声明出来的能力。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDescriptor {
    id: SourceId,
    label: String,
    capabilities: CapabilitySet,
}

impl SourceDescriptor {
    /// 新建。
    pub fn new(id: SourceId, label: impl Into<String>, capabilities: CapabilitySet) -> Self {
        Self {
            id,
            label: label.into(),
            capabilities,
        }
    }

    /// 来源标识。
    pub fn id(&self) -> &SourceId {
        &self.id
    }

    /// 给界面看的名字。界面按它显示，代码按 [`SourceId`] 判别。
    pub fn label(&self) -> &str {
        &self.label
    }

    /// 声明的能力。
    pub fn capabilities(&self) -> &CapabilitySet {
        &self.capabilities
    }
}

/// 能力表：每个来源一组声明，按标识查。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilityTable {
    sources: BTreeSet<SourceId>,
    by_id: std::collections::BTreeMap<SourceId, SourceDescriptor>,
}

impl CapabilityTable {
    /// 空表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一个来源。重复登记同一个标识会被拒绝，不覆盖。
    pub fn declare(&mut self, descriptor: SourceDescriptor) -> Result<(), DuplicateSource> {
        if let Some(existing) = self.by_id.get(descriptor.id()) {
            return Err(DuplicateSource::new(
                descriptor.id().clone(),
                existing.label().to_owned(),
                descriptor.label().to_owned(),
            ));
        }
        self.sources.insert(descriptor.id().clone());
        self.by_id.insert(descriptor.id().clone(), descriptor);
        Ok(())
    }

    /// 按标识查声明。
    pub fn get(&self, source: &SourceId) -> Option<&SourceDescriptor> {
        self.by_id.get(source)
    }

    /// 某来源声明的能力集合；未登记的来源是空集。
    pub fn capabilities(&self, source: &SourceId) -> CapabilitySet {
        self.by_id
            .get(source)
            .map(|descriptor| descriptor.capabilities().clone())
            .unwrap_or_default()
    }

    /// 要求某来源具备一项能力；没有声明就拒绝。
    pub fn require(
        &self,
        source: &SourceId,
        capability: Capability,
    ) -> Result<(), UnsupportedCapability> {
        let declared = self.capabilities(source);
        if declared.contains(capability) {
            Ok(())
        } else {
            Err(UnsupportedCapability::new(
                source.clone(),
                capability,
                declared,
            ))
        }
    }

    /// 全部来源，顺序稳定。
    pub fn iter(&self) -> impl Iterator<Item = &SourceDescriptor> + '_ {
        self.sources.iter().filter_map(|id| self.by_id.get(id))
    }

    /// 来源条数。
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    /// 是否一个来源都没有。
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

/// 同一来源标识登记了两次。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateSource {
    id: SourceId,
    first: String,
    second: String,
}

impl DuplicateSource {
    /// 记下冲突的来源与被拒的名字。
    pub fn new(id: SourceId, first: String, second: String) -> Self {
        Self { id, first, second }
    }

    /// 冲突的来源标识。
    pub fn id(&self) -> &SourceId {
        &self.id
    }

    /// 先登记的名字。
    pub fn first(&self) -> &str {
        &self.first
    }

    /// 再次登记的名字。
    pub fn second(&self) -> &str {
        &self.second
    }
}

impl fmt::Display for DuplicateSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "来源标识 {} 重复登记：{} 已占用，本次是 {}",
            self.id, self.first, self.second
        )
    }
}

impl std::error::Error for DuplicateSource {}

/// 枚举通道的结果。
///
/// 三种结果不可合并：不支持枚举不是"空列表"，打开失败也不是；调用方按变体
/// 分支，界面与脚本给出的下一步也不同。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnumerationOutcome {
    /// 来源不支持枚举。此时"没有通道"无从谈起。
    Unsupported {
        /// 来源。
        source: String,
        /// 为什么不支持。
        reason: String,
    },
    /// 枚举成功且给出通道。空列表也是一种成功——来源确实没有在线通道。
    Channels {
        /// 来源。
        source: String,
        /// 在线通道。可以是空列表。
        channels: Vec<String>,
    },
    /// 打开或枚举失败。
    Failed {
        /// 来源。
        source: String,
        /// 失败原因，须可操作。
        reason: String,
    },
}

impl EnumerationOutcome {
    /// 稳定标签：四种状态各自可辨（成功空列表单独成 `empty`）。
    pub fn label(&self) -> &'static str {
        match self {
            Self::Unsupported { .. } => "unsupported",
            Self::Channels { channels, .. } if channels.is_empty() => "empty",
            Self::Channels { .. } => "channels",
            Self::Failed { .. } => "failed",
        }
    }

    /// 来源名。
    pub fn source(&self) -> &str {
        match self {
            Self::Unsupported { source, .. }
            | Self::Channels { source, .. }
            | Self::Failed { source, .. } => source,
        }
    }

    /// 成功枚举时的通道列表。不支持与失败都是 `None`——不是空列表。
    pub fn channels(&self) -> Option<&[String]> {
        match self {
            Self::Channels { channels, .. } => Some(channels),
            Self::Unsupported { .. } | Self::Failed { .. } => None,
        }
    }

    /// 不支持或失败时的原因。
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Unsupported { reason, .. } | Self::Failed { reason, .. } => Some(reason),
            Self::Channels { .. } => None,
        }
    }

    /// 失败构造。
    pub fn failed(source: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::Failed {
            source: source.into(),
            reason: reason.into(),
        }
    }

    /// 不支持构造。
    pub fn unsupported(source: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::Unsupported {
            source: source.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for EnumerationOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported { source, reason } => {
                write!(formatter, "{source} 不支持枚举通道：{reason}")
            }
            Self::Channels { source, channels } if channels.is_empty() => {
                write!(formatter, "{source} 枚举成功，但在线通道为空")
            }
            Self::Channels { source, channels } => {
                write!(formatter, "{source} 枚举到 {} 条通道", channels.len())
            }
            Self::Failed { source, reason } => write!(formatter, "{source} 枚举失败：{reason}"),
        }
    }
}

/// 适配事件流模型的版本。协商取两端交集里的最高项。
pub const ADAPTER_MODEL_VERSIONS: [u32; 1] = [1];

/// 版本协商失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NegotiationError {
    /// 两端没有共同版本。
    NoCommonVersion {
        /// 服务端支持的版本。
        server: Vec<u32>,
        /// 客户端支持的版本。
        client: Vec<u32>,
    },
    /// 有一端（或两端）没声明任何版本。空不是"随便"。
    EmptyVersions {
        /// 哪一端是空的。
        side: &'static str,
    },
}

impl fmt::Display for NegotiationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCommonVersion { server, client } => write!(
                formatter,
                "没有共同的流模型版本：服务端支持 {server:?}，客户端支持 {client:?}"
            ),
            Self::EmptyVersions { side } => {
                write!(formatter, "{side}没有声明任何流模型版本")
            }
        }
    }
}

impl std::error::Error for NegotiationError {}

/// 协商版本：取两端交集里的最高项。任一端为空或交集为空都拒绝。
pub fn negotiate_version(server: &[u32], client: &[u32]) -> Result<u32, NegotiationError> {
    if server.is_empty() {
        return Err(NegotiationError::EmptyVersions { side: "服务端" });
    }
    if client.is_empty() {
        return Err(NegotiationError::EmptyVersions { side: "客户端" });
    }
    server
        .iter()
        .filter(|version| client.contains(version))
        .max()
        .copied()
        .ok_or_else(|| NegotiationError::NoCommonVersion {
            server: server.to_vec(),
            client: client.to_vec(),
        })
}

/// 请求的能力里有服务端没声明的项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityGap {
    requested: CapabilitySet,
    declared: CapabilitySet,
    missing: CapabilitySet,
}

impl CapabilityGap {
    /// 记下请求、声明与缺失三项。
    pub fn new(requested: CapabilitySet, declared: CapabilitySet) -> Self {
        let missing = requested.missing_from(&declared);
        Self {
            requested,
            declared,
            missing,
        }
    }

    /// 请求的集合。
    pub fn requested(&self) -> &CapabilitySet {
        &self.requested
    }

    /// 服务端声明的集合。
    pub fn declared(&self) -> &CapabilitySet {
        &self.declared
    }

    /// 缺的那几项。
    pub fn missing(&self) -> &CapabilitySet {
        &self.missing
    }
}

impl fmt::Display for CapabilityGap {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "请求的能力 {} 超出服务端声明 {}；缺 {}",
            self.requested, self.declared, self.missing
        )
    }
}

impl std::error::Error for CapabilityGap {}

/// 请求的能力必须是声明能力的子集。
pub fn require_subset(
    requested: &CapabilitySet,
    declared: &CapabilitySet,
) -> Result<(), CapabilityGap> {
    if requested.is_subset_of(declared) {
        Ok(())
    } else {
        Err(CapabilityGap::new(requested.clone(), declared.clone()))
    }
}

/// 旧服务（没有新 RPC）还能提供的只读投影。
///
/// 只有两类，且各自明确等价：`DtoStream` 等价于 v1 的 DTO 流（`Recording.
/// StreamSamples`），`MixedObservation` 等价于 v1 的混合观测（`Observation.
/// StreamMixed`，DTO 加已解析 CAN 信号）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LegacyProjection {
    /// 旧 DTO 流：载荷、绝对 ODT 编号与相对时间戳。
    DtoStream,
    /// 旧混合观测：DTO 加已解析 CAN 信号。
    MixedObservation,
}

impl LegacyProjection {
    /// 旧 RPC 的方法名，诊断用。
    pub const fn rpc(self) -> &'static str {
        match self {
            Self::DtoStream => "openape.v1.Recording/StreamSamples",
            Self::MixedObservation => "openape.v1.Observation/StreamMixed",
        }
    }
}

/// 不接受旧投影的理由。缺控制、写入或原始帧能力直接拒绝。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LegacyRefusal {
    /// 一项能力都没要。空不是"随便给点什么"。
    NothingRequested,
    /// 旧只读投影给不出这项能力（控制、写入或原始帧）。
    Missing {
        /// 缺的能力。
        capability: Capability,
    },
    /// 调用方要事件身份，旧投影给不出——拒绝，而不是静默丢字段。
    IdentityNotProjectable,
}

impl fmt::Display for LegacyRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NothingRequested => formatter.write_str("没有请求任何能力：空选择不接受旧投影"),
            Self::Missing { capability } => write!(
                formatter,
                "旧服务只提供只读投影，给不出 {capability} 能力：请升级服务端"
            ),
            Self::IdentityNotProjectable => formatter.write_str(
                "旧服务的只读投影不带事件身份（实例、代次、序号）：要身份就只能升级服务端，不静默丢字段",
            ),
        }
    }
}

impl std::error::Error for LegacyRefusal {}

/// 旧服务返回 `Unimplemented` 时，判断能否退到明确等价的旧只读投影。
///
/// 判定顺序：空请求拒绝 → 缺能力拒绝（控制、写入、原始帧在旧投影里都没有）
/// → 要身份就拒绝 → 只剩 DTO 流与已解析信号，两者都有等价旧 RPC。
pub fn legacy_projection(
    required: &CapabilitySet,
    needs_identity: bool,
) -> Result<LegacyProjection, LegacyRefusal> {
    if required.is_empty() {
        return Err(LegacyRefusal::NothingRequested);
    }
    for capability in required.iter() {
        match capability {
            Capability::DtoStream | Capability::SignalValues => {}
            other => return Err(LegacyRefusal::Missing { capability: other }),
        }
    }
    if needs_identity {
        return Err(LegacyRefusal::IdentityNotProjectable);
    }
    if required.contains(Capability::SignalValues) {
        Ok(LegacyProjection::MixedObservation)
    } else {
        Ok(LegacyProjection::DtoStream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MeasurementKey;

    fn instance() -> DaemonInstanceId {
        DaemonInstanceId::new("test-instance").expect("合法")
    }

    fn source() -> SourceId {
        SourceId::legacy_default()
    }

    #[test]
    fn capability_labels_round_trip_and_unknown_tags_are_named() {
        for capability in Capability::ALL {
            assert_eq!(Capability::parse(capability.label()), Some(capability));
        }
        assert_eq!(Capability::parse("nope"), None);
        let err = CapabilitySet::from_labels(["dto_stream", "nope"]).expect_err("未知标签要报错");
        assert_eq!(err.label(), "nope");
        assert!(err.to_string().contains("dto_stream"), "{err}");
    }

    #[test]
    fn capability_sets_tell_which_item_is_missing() {
        let declared = CapabilitySet::of([Capability::RawReceive, Capability::DtoStream]);
        let requested = CapabilitySet::of([Capability::DtoStream, Capability::Write]);
        let gap = require_subset(&requested, &declared).expect_err("写入没声明");
        assert_eq!(gap.missing().labels(), vec!["write"], "只报缺的那一项");
        assert!(require_subset(&CapabilitySet::of([Capability::DtoStream]), &declared).is_ok());
    }

    #[test]
    fn a_table_refuses_undeclared_capabilities_and_duplicate_sources() {
        let mut table = CapabilityTable::new();
        table
            .declare(SourceDescriptor::new(
                SourceId::constant("socketcan"),
                "SocketCAN",
                CapabilitySet::of([
                    Capability::RawReceive,
                    Capability::RawTransmit,
                    Capability::XcpCommands,
                    Capability::DtoStream,
                ]),
            ))
            .expect("首次登记");

        let source = SourceId::constant("socketcan");
        assert!(table.require(&source, Capability::RawTransmit).is_ok());
        let err = table
            .require(&source, Capability::Write)
            .expect_err("未声明能力要拒绝");
        assert_eq!(err.capability(), Capability::Write);
        assert_eq!(err.source(), &source);

        let duplicate = table
            .declare(SourceDescriptor::new(
                SourceId::constant("socketcan"),
                "另一个名字",
                CapabilitySet::new(),
            ))
            .expect_err("重复登记要拒绝");
        assert_eq!(duplicate.id(), &source);
        assert_eq!(duplicate.first(), "SocketCAN");

        // 没登记过的来源是空集：任何能力都不成立。
        let unknown = SourceId::constant("nope");
        assert!(table.capabilities(&unknown).is_empty());
        assert!(table.require(&unknown, Capability::RawReceive).is_err());
    }

    #[test]
    fn source_ids_reject_empty_whitespace_and_overlong_names() {
        assert!(SourceId::new("").is_err());
        assert!(SourceId::new("   ").is_err());
        assert!(SourceId::new("a b").is_err());
        assert!(SourceId::new("a\u{7}b").is_err());
        assert!(SourceId::new(&"x".repeat(SourceId::MAX_LEN + 1)).is_err());
        assert_eq!(
            SourceId::new("  ecu-main ").expect("trim 后合法").as_str(),
            "ecu-main"
        );
        assert_eq!(
            SourceId::legacy_default().as_str(),
            SourceId::LEGACY_DEFAULT_NAME
        );
    }

    #[test]
    fn enumeration_outcomes_never_collapse_into_an_empty_list() {
        let unsupported = EnumerationOutcome::unsupported("zlg", "SDK 没有非侵入发现接口");
        let empty = EnumerationOutcome::Channels {
            source: "socketcan".to_owned(),
            channels: Vec::new(),
        };
        let failed = EnumerationOutcome::failed("socketcan", "netlink 打不开");
        let channels = EnumerationOutcome::Channels {
            source: "socketcan".to_owned(),
            channels: vec!["can0".to_owned()],
        };
        assert_eq!(unsupported.label(), "unsupported");
        assert_eq!(empty.label(), "empty");
        assert_eq!(failed.label(), "failed");
        assert_eq!(channels.label(), "channels");
        assert!(unsupported.channels().is_none(), "不支持不是空列表");
        assert_eq!(empty.channels(), Some(&[][..]), "成功但空列表");
        assert!(failed.channels().is_none());
        assert!(failed.reason().is_some());
    }

    #[test]
    fn counters_refuse_to_wrap() {
        assert_eq!(
            ConnectionEpoch::UNLINKED
                .checked_next()
                .expect("加一")
                .get(),
            1
        );
        assert!(
            ConnectionEpoch::new(u64::MAX).checked_next().is_err(),
            "代次到顶要报错，不回绕"
        );
        assert!(ConfigRevision::new(u64::MAX).checked_next().is_err());
        assert_eq!(Seq::new(u64::MAX).checked_next(), None);
        assert_eq!(Seq::FIRST.checked_next(), Some(Seq::new(1)));
    }

    #[test]
    fn order_key_sorts_same_tick_events_by_seq() {
        let event = |seq: u64, timestamp_us: u64| {
            AdapterEvent::new(
                EventIdentity::new(instance(), source(), ConnectionEpoch::new(1), Seq::new(seq)),
                EventTime::new(timestamp_us, TimeOrigin::CaptureStart),
                ConfigRevision::INITIAL,
                EventData::Gap(Gap::new(GapReason::RejectedInput, 1)),
            )
        };
        let mut events = [event(7, 1000), event(2, 1000), event(9, 999)];
        events.sort_by_key(AdapterEvent::order_key);
        let seqs: Vec<u64> = events
            .iter()
            .map(|event| event.identity().seq().get())
            .collect();
        assert_eq!(seqs, vec![9, 2, 7], "先按时间，同一时间按序号");
        assert_eq!(events[0].timestamp_us(), 999);
        assert_eq!(events[0].config_revision(), ConfigRevision::INITIAL);
    }

    #[test]
    fn frame_format_is_unknown_without_evidence() {
        let frame = RawCanFrame::new(0x601, false, vec![1, 2], FrameFormat::Unknown);
        assert_eq!(frame.format(), FrameFormat::Unknown);
        assert_eq!(frame.format().label(), "unknown");
        assert!(FrameFormat::parse("fd").is_some());
        assert!(FrameFormat::parse("canxl").is_none());
    }

    #[test]
    fn signal_values_keep_physical_and_allow_a_missing_raw() {
        let value = SignalValue::new(
            MeasurementKey::can(256, "EngineSpeed").id(),
            None,
            2500.0,
            "rpm".to_owned(),
        );
        assert_eq!(value.raw(), None);
        assert!((value.physical() - 2500.0).abs() < 1e-9);
        assert_eq!(value.unit(), "rpm");
        assert_eq!(value.measurement().as_str(), "can:00000100:EngineSpeed");
    }

    #[test]
    fn version_negotiation_takes_the_highest_common_entry() {
        assert_eq!(
            negotiate_version(&[1, 2, 3], &[2, 3, 4]).expect("有交集"),
            3
        );
        assert_eq!(
            negotiate_version(&ADAPTER_MODEL_VERSIONS, &[1]).expect("本版"),
            1
        );
        let none = negotiate_version(&[1], &[2]).expect_err("没有交集");
        assert!(matches!(none, NegotiationError::NoCommonVersion { .. }));
        let empty = negotiate_version(&[1], &[]).expect_err("空版本不是随便");
        assert!(matches!(
            empty,
            NegotiationError::EmptyVersions { side: "客户端" }
        ));
    }

    #[test]
    fn legacy_fallback_is_only_the_two_equivalent_read_only_projections() {
        let dto = CapabilitySet::of([Capability::DtoStream]);
        assert_eq!(
            legacy_projection(&dto, false).expect("等价投影"),
            LegacyProjection::DtoStream
        );
        assert_eq!(
            LegacyProjection::DtoStream.rpc(),
            "openape.v1.Recording/StreamSamples"
        );
        let mixed = CapabilitySet::of([Capability::DtoStream, Capability::SignalValues]);
        assert_eq!(
            legacy_projection(&mixed, false).expect("等价投影"),
            LegacyProjection::MixedObservation
        );

        // 要身份就是不接受旧投影：不静默丢字段。
        assert_eq!(
            legacy_projection(&dto, true),
            Err(LegacyRefusal::IdentityNotProjectable)
        );
        // 控制、写入、原始帧直接拒绝。
        for capability in [
            Capability::XcpCommands,
            Capability::Write,
            Capability::RawTransmit,
            Capability::RawReceive,
            Capability::Enumerate,
        ] {
            assert_eq!(
                legacy_projection(&CapabilitySet::of([capability]), false),
                Err(LegacyRefusal::Missing { capability }),
                "{capability} 不该被旧只读投影接住"
            );
        }
        // 空选择拒绝。
        assert_eq!(
            legacy_projection(&CapabilitySet::new(), false),
            Err(LegacyRefusal::NothingRequested)
        );
    }

    #[test]
    fn instance_id_is_new_per_start_and_carries_no_whitespace() {
        let first = DaemonInstanceId::generate(1_700_000_000_000, 42, 7);
        let second = DaemonInstanceId::generate(1_700_000_000_000, 42, 8);
        assert_ne!(first, second, "熵不同即不同实例");
        assert!(!first.as_str().contains(char::is_whitespace));
        assert_eq!(
            DaemonInstanceId::new(first.as_str()).expect("可回读"),
            first
        );
        assert!(DaemonInstanceId::new("").is_err());
    }
}
