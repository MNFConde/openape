//! 统一结构化诊断：GUI、CLI 与 MCP 共享同一份诊断数据模型。
//!
//! 既有 [`Fault`] 只携带编号、消息、上下文、提示与原因链；跨入口的诊断还需要
//! 一致地说明**对象与字段位置、期望与实测、执行与恢复状态、修复建议和重试条件**。
//! 本模块在保持 [`Fault`] 公开面不变的前提下给出这份共享模型，并提供从
//! [`Fault`] 的无损映射。
//!
//! 两条硬口径：
//!
//! 1. **结果未知禁止自动重试。** [`ExecutionState::Unknown`] 一经出现，重试条件
//!    会被收敛为 [`RetryCondition::AfterVerification`]，[`Diagnostic::auto_retry_allowed`]
//!    也永远不会放行。
//! 2. **高频路径按需采集详情。** 默认 [`DetailLevel::Summary`]，只有显式请求
//!    [`DetailLevel::Full`] 时，`with_detail` 传入的闭包才会执行并留下高成本细节。
//!
//! 人读文本走 [`std::fmt::Display`]，机读 JSON 走 `serde`；两者来自同一份值，
//! 不会各写一套后漂移。

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::fault::{Fault, FaultCode, Severity};

/// 诊断指向的对象类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    /// 标定量或观测量。
    Variable,
    /// 配置项、配置表或适配器字段。
    Config,
    /// 脚本及其源码位置。
    Script,
    /// 文件或目录。
    File,
    /// 总线通道或设备。
    Channel,
    /// 会话、租约或操作批次。
    Session,
    /// 其他对象。
    Other,
}

impl ObjectKind {
    /// 供日志、协议与 JSON 使用的稳定标签。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Variable => "variable",
            Self::Config => "config",
            Self::Script => "script",
            Self::File => "file",
            Self::Channel => "channel",
            Self::Session => "session",
            Self::Other => "other",
        }
    }

    const fn human_label(self) -> &'static str {
        match self {
            Self::Variable => "变量",
            Self::Config => "配置",
            Self::Script => "脚本",
            Self::File => "文件",
            Self::Channel => "通道",
            Self::Session => "会话",
            Self::Other => "对象",
        }
    }
}

/// 源码位置。行号从 1 起；列号为 0 表示只知道行、不编造列号。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLocation {
    /// 行号，从 1 起。
    pub line: u32,
    /// 列号，从 1 起；0 表示只知道行。
    pub column: u32,
    /// 位置所在 token 的长度，取不到为 0。
    #[serde(default)]
    pub length: u32,
}

impl SourceLocation {
    /// 构造一个源码位置。
    pub const fn new(line: u32, column: u32, length: u32) -> Self {
        Self {
            line,
            column,
            length,
        }
    }
}

impl fmt::Display for SourceLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.column == 0 {
            write!(f, "{}", self.line)
        } else {
            write!(f, "{}:{}", self.line, self.column)
        }
    }
}

/// 诊断指向的对象及字段位置。
///
/// 对象用稳定类别加标识表示；`field` 是对象内的字段路径（例如标定矩阵的
/// `map[2][3]`、配置的 `adapter.timeout_ms`），源码类对象另带 `source`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    kind: ObjectKind,
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<SourceLocation>,
}

impl Target {
    /// 构造一个对象定位；字段位置随后用 [`Self::with_field`] 补上。
    pub fn new(kind: ObjectKind, id: impl Into<String>) -> Self {
        Self {
            kind,
            id: id.into(),
            field: None,
            source: None,
        }
    }

    /// 标定量或观测量对象。
    pub fn variable(symbol: impl Into<String>) -> Self {
        Self::new(ObjectKind::Variable, symbol)
    }

    /// 配置对象（表、键或适配器字段的宿主）。
    pub fn config(object: impl Into<String>) -> Self {
        Self::new(ObjectKind::Config, object)
    }

    /// 脚本对象。
    pub fn script(name: impl Into<String>) -> Self {
        Self::new(ObjectKind::Script, name)
    }

    /// 文件或目录对象。
    pub fn file(path: impl Into<String>) -> Self {
        Self::new(ObjectKind::File, path)
    }

    /// 通道或设备对象。
    pub fn channel(name: impl Into<String>) -> Self {
        Self::new(ObjectKind::Channel, name)
    }

    /// 会话、租约或操作批次对象。
    pub fn session(id: impl Into<String>) -> Self {
        Self::new(ObjectKind::Session, id)
    }

    /// 附加对象内的字段位置。
    pub fn with_field(mut self, field: impl Into<String>) -> Self {
        self.field = Some(field.into());
        self
    }

    /// 附加源码位置。
    pub fn with_source(mut self, source: SourceLocation) -> Self {
        self.source = Some(source);
        self
    }

    /// 对象类别。
    pub const fn kind(&self) -> ObjectKind {
        self.kind
    }

    /// 对象标识。
    pub fn id(&self) -> &str {
        &self.id
    }

    /// 对象内的字段位置。
    pub fn field(&self) -> Option<&str> {
        self.field.as_deref()
    }

    /// 源码位置。
    pub const fn source(&self) -> Option<SourceLocation> {
        self.source
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.kind.human_label(), self.id)?;
        if let Some(field) = &self.field {
            write!(f, " 字段 {field}")?;
        }
        if let Some(source) = self.source {
            write!(f, " @{source}")?;
        }
        Ok(())
    }
}

/// 诊断中的期望值或实测值。
///
/// 常见形态结构化表示，避免界面与 MCP 各自解析自由文本；文本兜底保留原样。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum DiagnosticValue {
    /// 自由文本。
    Text(String),
    /// 有符号整数。
    Integer(i64),
    /// 无符号整数（保留 64 位全幅）。
    Unsigned(u64),
    /// 浮点数。
    Number(f64),
    /// 布尔值。
    Bool(bool),
    /// 十六进制字节串，形如 `aa 00 ff`。
    Bytes(String),
    /// 闭区间范围，例如量程 `min..=max`。
    Range {
        /// 下限。
        min: f64,
        /// 上限。
        max: f64,
    },
}

impl DiagnosticValue {
    /// 文本值。
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    /// 字节值，格式化为 `aa bb` 十六进制串。
    pub fn bytes(data: &[u8]) -> Self {
        let mut out = String::with_capacity(data.len().saturating_mul(3));
        for (index, byte) in data.iter().enumerate() {
            if index > 0 {
                out.push(' ');
            }
            out.push_str(&format!("{byte:02x}"));
        }
        Self::Bytes(out)
    }

    /// 闭区间范围值。
    pub const fn range(min: f64, max: f64) -> Self {
        Self::Range { min, max }
    }
}

impl From<&str> for DiagnosticValue {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for DiagnosticValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<i64> for DiagnosticValue {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}

impl From<u64> for DiagnosticValue {
    fn from(value: u64) -> Self {
        Self::Unsigned(value)
    }
}

impl From<f64> for DiagnosticValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<bool> for DiagnosticValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

fn format_number(f: &mut fmt::Formatter<'_>, value: f64) -> fmt::Result {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e15 {
        write!(f, "{value:.0}")
    } else {
        write!(f, "{value}")
    }
}

impl fmt::Display for DiagnosticValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => f.write_str(text),
            Self::Integer(value) => write!(f, "{value}"),
            Self::Unsigned(value) => write!(f, "{value}"),
            Self::Number(value) => format_number(f, *value),
            Self::Bool(value) => write!(f, "{value}"),
            Self::Bytes(hex) => f.write_str(hex),
            Self::Range { min, max } => {
                format_number(f, *min)?;
                f.write_str("..=")?;
                format_number(f, *max)
            }
        }
    }
}

/// 原因链中的一环。
///
/// 顺序与 [`Fault::chain`] 一致：越靠近根因越靠后。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cause {
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<FaultCode>,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<Target>,
}

impl Cause {
    /// 新建一环原因。
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            target: None,
        }
    }

    /// 附上该环的稳定错误码。
    pub const fn with_code(mut self, code: FaultCode) -> Self {
        self.code = Some(code);
        self
    }

    /// 附上该环指向的对象与字段位置。
    pub fn with_target(mut self, target: Target) -> Self {
        self.target = Some(target);
        self
    }

    /// 该环的稳定错误码（若来自既有故障）。
    pub const fn code(&self) -> Option<FaultCode> {
        self.code
    }

    /// 该环的说明。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 该环指向的对象与字段位置。
    pub fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }
}

/// 操作执行状态。`Unknown` 表示结果不可判，禁止自动重试。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionState {
    /// 未执行或被前置校验拒绝，没有产生副作用。
    Rejected,
    /// 明确失败。
    Failed,
    /// 部分执行（例如批量中部分项已生效）。
    Partial,
    /// 已成功完成。
    Succeeded,
    /// 结果未知：超时、断链、重启或持久化异常导致无法判定。
    Unknown,
}

impl ExecutionState {
    /// 供日志、协议与 JSON 使用的稳定标签。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rejected => "rejected",
            Self::Failed => "failed",
            Self::Partial => "partial",
            Self::Succeeded => "succeeded",
            Self::Unknown => "unknown",
        }
    }

    const fn human_label(self) -> &'static str {
        match self {
            Self::Rejected => "已拒绝（未产生副作用）",
            Self::Failed => "失败",
            Self::Partial => "部分完成",
            Self::Succeeded => "已成功",
            Self::Unknown => "结果未知",
        }
    }
}

/// 失败后的恢复状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryState {
    /// 未产生需要恢复的副作用。
    NotRequired,
    /// 尚未开始恢复，等待人工确认或读回核对。
    Pending,
    /// 恢复进行中。
    InProgress,
    /// 恢复已完整完成并核对。
    Completed,
    /// 部分恢复，仍有未恢复项。
    Partial,
    /// 恢复失败或无法确认。
    Failed,
    /// 恢复结果未知。
    Unknown,
}

impl RecoveryState {
    /// 供日志、协议与 JSON 使用的稳定标签。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotRequired => "not_required",
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    const fn human_label(self) -> &'static str {
        match self {
            Self::NotRequired => "无需恢复",
            Self::Pending => "待恢复",
            Self::InProgress => "恢复中",
            Self::Completed => "已恢复",
            Self::Partial => "部分恢复（仍有未恢复项）",
            Self::Failed => "恢复失败",
            Self::Unknown => "恢复结果未知",
        }
    }

    const fn blocks_automatic_retry(self) -> bool {
        matches!(
            self,
            Self::Pending | Self::InProgress | Self::Partial | Self::Failed | Self::Unknown
        )
    }
}

/// 重试条件：回答“能不能再试、在什么前提下再试”。
///
/// 结果未知或恢复未确认时不得落入 [`Self::Immediate`]；见
/// [`Diagnostic::auto_retry_allowed`]。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RetryCondition {
    /// 操作确定未生效且可安全重放，可立即自动重试。
    Immediate,
    /// 满足给定前置条件后可重试（例如修正越界值、重新申请写权）。
    AfterCondition {
        /// 重试前必须满足的条件。
        condition: String,
    },
    /// 结果未知或状态不可确认：先读回核对实际状态，禁止自动重试。
    AfterVerification {
        /// 需要核对的内容或原因。
        reason: String,
    },
    /// 需人工确认或接管后才能重试。
    Manual {
        /// 需要人工介入的原因。
        reason: String,
    },
    /// 禁止重试。
    Never {
        /// 禁止重试的原因。
        reason: String,
    },
}

impl RetryCondition {
    /// 立即自动重试。
    pub const fn immediate() -> Self {
        Self::Immediate
    }

    /// 满足条件后重试。
    pub fn after_condition(condition: impl Into<String>) -> Self {
        Self::AfterCondition {
            condition: condition.into(),
        }
    }

    /// 先核对实际状态，禁止自动重试。
    pub fn after_verification(reason: impl Into<String>) -> Self {
        Self::AfterVerification {
            reason: reason.into(),
        }
    }

    /// 人工确认或接管后重试。
    pub fn manual(reason: impl Into<String>) -> Self {
        Self::Manual {
            reason: reason.into(),
        }
    }

    /// 禁止重试。
    pub fn never(reason: impl Into<String>) -> Self {
        Self::Never {
            reason: reason.into(),
        }
    }

    /// 是否允许不经核对或人工确认直接自动重试。
    pub const fn allows_automatic(&self) -> bool {
        matches!(self, Self::Immediate)
    }

    /// 稳定类别标签。
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Immediate => "immediate",
            Self::AfterCondition { .. } => "after_condition",
            Self::AfterVerification { .. } => "after_verification",
            Self::Manual { .. } => "manual",
            Self::Never { .. } => "never",
        }
    }

    fn human_label(&self) -> String {
        match self {
            Self::Immediate => "可立即自动重试".to_owned(),
            Self::AfterCondition { condition } => format!("满足条件后重试：{condition}"),
            Self::AfterVerification { reason } => format!("先核对后重试：{reason}"),
            Self::Manual { reason } => format!("需人工确认后重试：{reason}"),
            Self::Never { reason } => format!("禁止重试：{reason}"),
        }
    }
}

/// 诊断详情采集档位。
///
/// 高频路径保持默认摘要档，只带稳定字段；需要排查时才显式请求完整档。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailLevel {
    /// 摘要：稳定字段齐全，不主动采集高成本细节。
    #[default]
    Summary,
    /// 完整：按需采集上下文、原始数据等细节。
    Full,
}

impl DetailLevel {
    /// 供日志、协议与 JSON 使用的稳定标签。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::Full => "full",
        }
    }
}

/// 一条结构化诊断。
///
/// 构造走 builder，字段全部只读；人读文本走 `Display`，机读 JSON 走 `Serialize`。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Diagnostic {
    code: FaultCode,
    severity: Severity,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<Target>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected: Option<DiagnosticValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actual: Option<DiagnosticValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    causes: Vec<Cause>,
    execution: ExecutionState,
    recovery: RecoveryState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    suggestions: Vec<String>,
    retry: RetryCondition,
    #[serde(default)]
    detail_level: DetailLevel,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    details: BTreeMap<String, String>,
}

impl Diagnostic {
    /// 新建一条诊断。
    ///
    /// 默认状态最保守：执行失败、无需恢复、禁止自动重试、摘要档详情。
    /// 有副作用的路径必须显式声明执行与恢复状态，再设置已知安全的重试条件。
    pub fn new(code: FaultCode, severity: Severity, message: impl Into<String>) -> Self {
        Self {
            code,
            severity,
            message: message.into(),
            target: None,
            expected: None,
            actual: None,
            causes: Vec::new(),
            execution: ExecutionState::Failed,
            recovery: RecoveryState::NotRequired,
            suggestions: Vec::new(),
            retry: RetryCondition::never("未声明重试条件，禁止自动重试"),
            detail_level: DetailLevel::Summary,
            details: BTreeMap::new(),
        }
    }

    /// 从既有 [`Fault`] 映射为结构化诊断。
    ///
    /// 保留稳定编号、严重度、消息、提示与原因链；已收集的上下文字段全部进入
    /// `details`，其中语义明确的键提升为结构化字段：
    ///
    /// - `symbol` / `channel` / `path`（按此优先级）→ 对象与字段位置；
    /// - `field` → 对象内字段路径；
    /// - `location`（`行` 或 `行:列`）→ 源码位置；
    /// - `expected` / `actual` → 期望与实测文本。
    ///
    /// 既有 [`Fault`] 不携带执行与恢复语义，因此映射结果保持保守默认状态；
    /// 写入、回滚等有副作用的调用方须覆盖这些字段。
    pub fn from_fault(fault: &Fault) -> Self {
        let mut diagnostic = Self::new(fault.code(), fault.severity(), fault.message().to_owned());
        if let Some(target) = promote_target(fault) {
            diagnostic = diagnostic.with_target(target);
        }
        if let Some(expected) = fault.context("expected") {
            diagnostic = diagnostic.with_expected(expected);
        }
        if let Some(actual) = fault.context("actual") {
            diagnostic = diagnostic.with_actual(actual);
        }
        if let Some(hint) = fault.hint() {
            diagnostic = diagnostic.with_suggestion(hint.to_owned());
        }
        for cause in fault.chain().skip(1) {
            let mut mapped = Cause::new(cause.message()).with_code(cause.code());
            if let Some(target) = promote_target(cause) {
                mapped = mapped.with_target(target);
            }
            diagnostic = diagnostic.with_cause(mapped);
        }
        for (key, value) in fault.context_entries() {
            diagnostic.details.insert(key.to_owned(), value.to_owned());
        }
        diagnostic
    }

    /// 附上对象与字段位置。
    pub fn with_target(mut self, target: Target) -> Self {
        self.target = Some(target);
        self
    }

    /// 附上期望值。
    pub fn with_expected(mut self, expected: impl Into<DiagnosticValue>) -> Self {
        self.expected = Some(expected.into());
        self
    }

    /// 附上实测值。
    pub fn with_actual(mut self, actual: impl Into<DiagnosticValue>) -> Self {
        self.actual = Some(actual.into());
        self
    }

    /// 同时附上期望值与实测值。
    pub fn with_expectation(
        mut self,
        expected: impl Into<DiagnosticValue>,
        actual: impl Into<DiagnosticValue>,
    ) -> Self {
        self.expected = Some(expected.into());
        self.actual = Some(actual.into());
        self
    }

    /// 追加一环原因。
    pub fn with_cause(mut self, cause: Cause) -> Self {
        self.causes.push(cause);
        self
    }

    /// 按顺序追加多环原因。
    pub fn with_causes(mut self, causes: impl IntoIterator<Item = Cause>) -> Self {
        self.causes.extend(causes);
        self
    }

    /// 设置操作执行状态。结果未知时会收敛自动重试条件。
    pub fn with_execution(mut self, execution: ExecutionState) -> Self {
        self.execution = execution;
        self.retry = guard_retry(execution, self.recovery, self.retry);
        self
    }

    /// 设置恢复状态。恢复未确认时会收敛自动重试条件。
    pub fn with_recovery(mut self, recovery: RecoveryState) -> Self {
        self.recovery = recovery;
        self.retry = guard_retry(self.execution, recovery, self.retry);
        self
    }

    /// 追加一条修复建议。
    pub fn with_suggestion(mut self, suggestion: impl Into<String>) -> Self {
        self.suggestions.push(suggestion.into());
        self
    }

    /// 设置重试条件。结果未知或恢复未确认时不会保留立即自动重试。
    pub fn with_retry(mut self, retry: RetryCondition) -> Self {
        self.retry = guard_retry(self.execution, self.recovery, retry);
        self
    }

    /// 设置详情采集档位。应在调用 [`Self::with_detail`] 之前设置。
    pub const fn with_detail_level(mut self, level: DetailLevel) -> Self {
        self.detail_level = level;
        self
    }

    /// 按档位采集一项附加细节。
    ///
    /// 当前档位达到 `required` 时才调用 `value` 并保留结果；摘要档下闭包不执行，
    /// 高频路径因此不为未请求的细节付出构造成本。
    pub fn with_detail(
        mut self,
        required: DetailLevel,
        key: impl Into<String>,
        value: impl FnOnce() -> String,
    ) -> Self {
        if self.detail_level >= required {
            self.details.insert(key.into(), value());
        }
        self
    }

    /// 稳定错误码。
    pub const fn code(&self) -> FaultCode {
        self.code
    }

    /// 严重度。
    pub const fn severity(&self) -> Severity {
        self.severity
    }

    /// 人类可读的“发生了什么”。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 对象与字段位置。
    pub fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }

    /// 期望值。
    pub fn expected(&self) -> Option<&DiagnosticValue> {
        self.expected.as_ref()
    }

    /// 实测值。
    pub fn actual(&self) -> Option<&DiagnosticValue> {
        self.actual.as_ref()
    }

    /// 原因链，越靠近上层越靠前。
    pub fn causes(&self) -> &[Cause] {
        &self.causes
    }

    /// 操作执行状态。
    pub const fn execution(&self) -> ExecutionState {
        self.execution
    }

    /// 恢复状态。
    pub const fn recovery(&self) -> RecoveryState {
        self.recovery
    }

    /// 修复建议。
    pub fn suggestions(&self) -> &[String] {
        &self.suggestions
    }

    /// 重试条件。
    pub const fn retry(&self) -> &RetryCondition {
        &self.retry
    }

    /// 当前详情档位。
    pub const fn detail_level(&self) -> DetailLevel {
        self.detail_level
    }

    /// 已采集的全部附加细节。
    pub fn details(&self) -> &BTreeMap<String, String> {
        &self.details
    }

    /// 读一项附加细节。
    pub fn detail(&self, key: &str) -> Option<&str> {
        self.details.get(key).map(String::as_str)
    }

    /// 生成用于跨进程传输的副本，只保留白名单中的附加详情。
    ///
    /// 稳定语义字段保持原样。调用方仍须保证消息、对象、原因和修复建议本身
    /// 可以公开；本方法只过滤容易混入内部上下文或凭据的 `details` 键。
    pub fn wire_view(&self, allowed_detail_keys: &[&str]) -> Self {
        let mut projected = self.clone();
        projected
            .details
            .retain(|key, _| allowed_detail_keys.contains(&key.as_str()));
        projected
    }

    /// 当前是否允许自动重试。
    ///
    /// 只有“立即重试”条件、结果已知且无未确认恢复时才放行；结果未知、
    /// 部分执行或恢复未完成一律返回 `false`。
    pub const fn auto_retry_allowed(&self) -> bool {
        self.retry.allows_automatic()
            && matches!(
                self.execution,
                ExecutionState::Rejected | ExecutionState::Failed
            )
            && matches!(
                self.recovery,
                RecoveryState::NotRequired | RecoveryState::Completed
            )
    }

    /// CLI 退出码。按域分段，与 [`Fault::exit_code`] 同口径。
    pub const fn exit_code(&self) -> u8 {
        self.code.domain().exit_base()
    }
}

#[derive(Deserialize)]
struct DiagnosticWire {
    code: FaultCode,
    severity: Severity,
    message: String,
    target: Option<Target>,
    expected: Option<DiagnosticValue>,
    actual: Option<DiagnosticValue>,
    #[serde(default)]
    causes: Vec<Cause>,
    execution: ExecutionState,
    recovery: RecoveryState,
    #[serde(default)]
    suggestions: Vec<String>,
    retry: RetryCondition,
    #[serde(default)]
    detail_level: DetailLevel,
    #[serde(default)]
    details: BTreeMap<String, String>,
}

impl<'de> Deserialize<'de> for Diagnostic {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = DiagnosticWire::deserialize(deserializer)?;
        Ok(Self {
            code: wire.code,
            severity: wire.severity,
            message: wire.message,
            target: wire.target,
            expected: wire.expected,
            actual: wire.actual,
            causes: wire.causes,
            execution: wire.execution,
            recovery: wire.recovery,
            suggestions: wire.suggestions,
            retry: guard_retry(wire.execution, wire.recovery, wire.retry),
            detail_level: wire.detail_level,
            details: wire.details,
        })
    }
}

fn guard_retry(
    execution: ExecutionState,
    recovery: RecoveryState,
    retry: RetryCondition,
) -> RetryCondition {
    if !retry.allows_automatic() {
        return retry;
    }
    match execution {
        ExecutionState::Unknown => {
            RetryCondition::after_verification("结果未知：先读回核对实际状态，禁止自动重试")
        }
        ExecutionState::Partial => {
            RetryCondition::after_verification("仅部分执行：先核对已生效项与恢复状态，禁止自动重试")
        }
        ExecutionState::Succeeded => RetryCondition::never("操作已成功，无需重试"),
        ExecutionState::Rejected | ExecutionState::Failed => {
            if recovery.blocks_automatic_retry() {
                RetryCondition::after_verification(
                    "仍有未完成或未确认的恢复：先核对恢复结果，禁止自动重试",
                )
            } else {
                retry
            }
        }
    }
}

fn promote_target(fault: &Fault) -> Option<Target> {
    let mut symbol = None;
    let mut channel = None;
    let mut path = None;
    let mut field = None;
    let mut source = None;
    for (key, value) in fault.context_entries() {
        match key {
            "symbol" if symbol.is_none() => symbol = Some(value),
            "channel" if channel.is_none() => channel = Some(value),
            "path" if path.is_none() => path = Some(value),
            "field" if field.is_none() => field = Some(value),
            "location" if source.is_none() => source = parse_source_location(value),
            _ => {}
        }
    }
    let (kind, id) = if let Some(id) = symbol {
        (ObjectKind::Variable, id)
    } else if let Some(id) = channel {
        (ObjectKind::Channel, id)
    } else {
        (ObjectKind::File, path?)
    };
    let mut target = Target::new(kind, id);
    if let Some(field) = field {
        target = target.with_field(field);
    }
    if let Some(source) = source {
        target = target.with_source(source);
    }
    Some(target)
}

fn parse_source_location(text: &str) -> Option<SourceLocation> {
    let (line, column) = match text.split_once(':') {
        Some((line, column)) => (line.parse().ok()?, column.parse().ok()?),
        None => (text.parse().ok()?, 0),
    };
    if line == 0 {
        return None;
    }
    Some(SourceLocation::new(line, column, 0))
}

impl Default for RetryCondition {
    fn default() -> Self {
        Self::never("未声明重试条件，禁止自动重试")
    }
}

impl From<Fault> for Diagnostic {
    fn from(fault: Fault) -> Self {
        Self::from_fault(&fault)
    }
}

impl From<&Fault> for Diagnostic {
    fn from(fault: &Fault) -> Self {
        Self::from_fault(fault)
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)?;
        let mut parts: Vec<String> = Vec::new();
        if let Some(target) = &self.target {
            parts.push(format!("对象：{target}"));
        }
        match (&self.expected, &self.actual) {
            (Some(expected), Some(actual)) => {
                parts.push(format!("期望 {expected}，实测 {actual}"));
            }
            (Some(expected), None) => parts.push(format!("期望 {expected}")),
            (None, Some(actual)) => parts.push(format!("实测 {actual}")),
            (None, None) => {}
        }
        if !self.causes.is_empty() {
            let chain = self
                .causes
                .iter()
                .map(|cause| cause.message.as_str())
                .collect::<Vec<_>>()
                .join(" → ");
            parts.push(format!("原因：{chain}"));
        }
        parts.push(format!("执行：{}", self.execution.human_label()));
        parts.push(format!("恢复：{}", self.recovery.human_label()));
        if !self.suggestions.is_empty() {
            parts.push(format!("建议：{}", self.suggestions.join("；")));
        }
        parts.push(format!("重试：{}", self.retry.human_label()));
        if !self.details.is_empty() {
            let details = self
                .details
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join("，");
            parts.push(format!("详情：{details}"));
        }
        write!(f, "（{}）", parts.join("；"))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use serde_json::json;

    use super::*;
    use crate::fault::Domain;

    fn code(domain: Domain, seq: u32) -> FaultCode {
        FaultCode::new(domain, seq).expect("测试序号合法")
    }

    #[test]
    fn out_of_range_compares_human_prompt_and_json() {
        let diagnostic =
            Diagnostic::new(code(Domain::Session, 15), Severity::Error, "写入值超出量程")
                .with_target(Target::variable("engine.speed_limit").with_field("map[2][3]"))
                .with_expectation(DiagnosticValue::range(0.0, 100.0), 150.0_f64)
                .with_execution(ExecutionState::Rejected)
                .with_recovery(RecoveryState::NotRequired)
                .with_suggestion("按 A2L 的 min/max 调整写入值")
                .with_retry(RetryCondition::after_condition(
                    "把值调整到 0..=100 后重新提交",
                ));

        let human = diagnostic.to_string();
        assert!(human.contains("[4015] 写入值超出量程"), "{human}");
        assert!(
            human.contains("对象：变量 engine.speed_limit 字段 map[2][3]"),
            "{human}"
        );
        assert!(human.contains("期望 0..=100，实测 150"), "{human}");
        assert!(human.contains("执行：已拒绝（未产生副作用）"), "{human}");
        assert!(human.contains("恢复：无需恢复"), "{human}");
        assert!(
            human.contains("建议：按 A2L 的 min/max 调整写入值"),
            "{human}"
        );
        assert!(
            human.contains("重试：满足条件后重试：把值调整到 0..=100 后重新提交"),
            "{human}"
        );

        let json = serde_json::to_value(&diagnostic).expect("可序列化");
        assert_eq!(json["code"], 4015);
        assert_eq!(json["severity"], "error");
        assert_eq!(json["message"], "写入值超出量程");
        assert_eq!(
            json["target"],
            json!({
                "kind": "variable",
                "id": "engine.speed_limit",
                "field": "map[2][3]",
            })
        );
        assert_eq!(
            json["expected"],
            json!({"kind": "range", "value": {"min": 0.0, "max": 100.0}})
        );
        assert_eq!(json["actual"], json!({"kind": "number", "value": 150.0}));
        assert_eq!(json["execution"], "rejected");
        assert_eq!(json["recovery"], "not_required");
        assert_eq!(
            json["retry"],
            json!({
                "kind": "after_condition",
                "condition": "把值调整到 0..=100 后重新提交",
            })
        );
        assert_eq!(json["suggestions"], json!(["按 A2L 的 min/max 调整写入值"]));
        assert_eq!(json["detail_level"], "summary");
        assert!(json.get("causes").is_none(), "空原因链不应出现在 JSON 里");
        assert!(json.get("details").is_none(), "空详情不应出现在 JSON 里");
        assert!(
            !diagnostic.auto_retry_allowed(),
            "需修正后重试不代表当前可自动重试"
        );
        assert_eq!(diagnostic.exit_code(), Domain::Session.exit_base());
    }

    #[test]
    fn lease_expiry_carries_condition_and_holder_detail() {
        let diagnostic = Diagnostic::new(
            code(Domain::Session, 21),
            Severity::Error,
            "写权租约已超时，该令牌不能再用于写入",
        )
        .with_target(Target::session("write-lease"))
        .with_execution(ExecutionState::Rejected)
        .with_recovery(RecoveryState::NotRequired)
        .with_suggestion("重新申请写权租约；旧令牌不会自动恢复")
        .with_retry(RetryCondition::after_condition("重新取得有效写权后重试"))
        .with_detail(DetailLevel::Summary, "holder", || "human:alice".to_owned());

        let human = diagnostic.to_string();
        assert!(human.contains("[4021] 写权租约已超时"), "{human}");
        assert!(human.contains("对象：会话 write-lease"), "{human}");
        assert!(human.contains("详情：holder=human:alice"), "{human}");

        let json = serde_json::to_value(&diagnostic).expect("可序列化");
        assert_eq!(json["code"], 4021);
        assert_eq!(json["target"]["kind"], "session");
        assert_eq!(json["details"]["holder"], "human:alice");
        assert_eq!(json["retry"]["kind"], "after_condition");
        assert!(!diagnostic.auto_retry_allowed());
    }

    #[test]
    fn unknown_result_forbids_automatic_retry_in_either_order() {
        let retry_first = Diagnostic::new(code(Domain::Xcp, 1), Severity::Error, "写入响应超时")
            .with_retry(RetryCondition::immediate())
            .with_execution(ExecutionState::Unknown);
        let execution_first =
            Diagnostic::new(code(Domain::Xcp, 1), Severity::Error, "写入响应超时")
                .with_execution(ExecutionState::Unknown)
                .with_retry(RetryCondition::immediate());

        for diagnostic in [&retry_first, &execution_first] {
            assert_eq!(diagnostic.execution(), ExecutionState::Unknown);
            assert!(
                matches!(diagnostic.retry(), RetryCondition::AfterVerification { .. }),
                "结果未知不得保留立即自动重试：{:?}",
                diagnostic.retry()
            );
            assert!(!diagnostic.auto_retry_allowed());

            let human = diagnostic.to_string();
            assert!(human.contains("执行：结果未知"), "{human}");
            assert!(human.contains("重试：先核对后重试："), "{human}");
            assert!(human.contains("禁止自动重试"), "{human}");

            let json = serde_json::to_value(diagnostic).expect("可序列化");
            assert_eq!(json["execution"], "unknown");
            assert_eq!(json["retry"]["kind"], "after_verification");
        }
    }

    #[test]
    fn rollback_failure_keeps_partial_execution_and_cause_chain() {
        let diagnostic = Diagnostic::new(
            code(Domain::Session, 13),
            Severity::Error,
            "批量写入失败且回滚未完成",
        )
        .with_target(Target::variable("engine.speed_limit"))
        .with_expectation(0_u64, 150_u64)
        .with_execution(ExecutionState::Partial)
        .with_recovery(RecoveryState::Failed)
        .with_cause(Cause::new("写入响应丢失").with_code(code(Domain::Xcp, 1)))
        .with_cause(Cause::new("回滚后读回不符").with_code(code(Domain::Session, 13)))
        .with_suggestion("逐项读回核对，并对未恢复项人工授权恢复")
        .with_retry(RetryCondition::manual("回滚失败后必须人工确认"))
        .with_detail(DetailLevel::Full, "unrestored", || {
            "engine.limit".to_owned()
        });

        let human = diagnostic.to_string();
        assert!(human.contains("执行：部分完成"), "{human}");
        assert!(human.contains("恢复：恢复失败"), "{human}");
        assert!(
            human.contains("原因：写入响应丢失 → 回滚后读回不符"),
            "{human}"
        );
        assert!(human.contains("重试：需人工确认后重试"), "{human}");
        assert!(!diagnostic.auto_retry_allowed());

        let json = serde_json::to_value(&diagnostic).expect("可序列化");
        assert_eq!(json["execution"], "partial");
        assert_eq!(json["recovery"], "failed");
        assert_eq!(json["causes"].as_array().expect("原因链应为数组").len(), 2);
        assert_eq!(json["causes"][0]["code"], 2001);
        assert_eq!(json["causes"][1]["message"], "回滚后读回不符");
        assert_eq!(
            json["retry"],
            json!({"kind": "manual", "reason": "回滚失败后必须人工确认"})
        );
        assert!(json.get("details").is_none(), "摘要档不采集完整档细节");
    }

    #[test]
    fn fault_mapping_preserves_code_context_hint_and_cause_chain() {
        let inner = Fault::new(code(Domain::Bus, 1), Severity::Error, "socket 已关闭")
            .with_context("channel", "vcan0");
        let fault = Fault::new(code(Domain::Session, 13), Severity::Fatal, "回滚失败")
            .with_context("symbol", "engine.speed_limit")
            .with_context("field", "map[2][3]")
            .with_context("expected", "0..=100")
            .with_context("actual", "150")
            .with_context("batch_no", "7")
            .with_context("location", "12:4")
            .with_hint("逐项读回并人工授权恢复")
            .with_cause(inner);

        let diagnostic = Diagnostic::from_fault(&fault);
        assert_eq!(diagnostic.code(), code(Domain::Session, 13));
        assert_eq!(diagnostic.severity(), Severity::Fatal);
        assert_eq!(diagnostic.message(), "回滚失败");
        assert_eq!(diagnostic.suggestions(), ["逐项读回并人工授权恢复"]);
        assert_eq!(diagnostic.execution(), ExecutionState::Failed);
        assert_eq!(diagnostic.recovery(), RecoveryState::NotRequired);
        assert!(
            !diagnostic.auto_retry_allowed(),
            "旧故障映射默认保守禁止重试"
        );

        let target = diagnostic.target().expect("symbol 应提升为对象");
        assert_eq!(target.kind(), ObjectKind::Variable);
        assert_eq!(target.id(), "engine.speed_limit");
        assert_eq!(target.field(), Some("map[2][3]"));
        assert_eq!(target.source(), Some(SourceLocation::new(12, 4, 0)));
        assert_eq!(
            diagnostic.expected().map(ToString::to_string).as_deref(),
            Some("0..=100")
        );
        assert_eq!(
            diagnostic.actual().map(ToString::to_string).as_deref(),
            Some("150")
        );

        let causes = diagnostic.causes();
        assert_eq!(causes.len(), 1);
        assert_eq!(causes[0].code(), Some(code(Domain::Bus, 1)));
        assert_eq!(causes[0].message(), "socket 已关闭");
        assert_eq!(
            causes[0].target().map(Target::id),
            Some("vcan0"),
            "原因环的 channel 也应提升为对象"
        );

        assert_eq!(diagnostic.detail("batch_no"), Some("7"));
        assert_eq!(diagnostic.detail("expected"), Some("0..=100"));
        assert_eq!(diagnostic.detail("location"), Some("12:4"));

        let json = serde_json::to_value(&diagnostic).expect("可序列化");
        assert_eq!(json["code"], 4013);
        assert_eq!(json["target"]["kind"], "variable");
        assert_eq!(json["target"]["source"]["line"], 12);
        assert_eq!(json["expected"]["kind"], "text");
        assert_eq!(json["details"]["batch_no"], "7");
        assert_eq!(json["causes"][0]["target"]["kind"], "channel");

        let converted: Diagnostic = fault.into();
        assert_eq!(converted, diagnostic);
    }

    #[test]
    fn fault_mapping_handles_line_only_location_and_path_target() {
        let fault = Fault::new(code(Domain::Source, 1), Severity::Error, "读不了文件")
            .with_context("path", "/tmp/openape.toml")
            .with_context("location", "9")
            .with_context("field", "adapter.timeout_ms");
        let diagnostic = Diagnostic::from_fault(&fault);
        let target = diagnostic.target().expect("path 应提升为对象");
        assert_eq!(target.kind(), ObjectKind::File);
        assert_eq!(target.id(), "/tmp/openape.toml");
        assert_eq!(target.field(), Some("adapter.timeout_ms"));
        assert_eq!(target.source(), Some(SourceLocation::new(9, 0, 0)));
        assert_eq!(target.source().map(|s| s.to_string()).as_deref(), Some("9"));

        let unparsable = Fault::new(code(Domain::Source, 1), Severity::Error, "坏位置")
            .with_context("location", "not-a-location");
        let mapped = Diagnostic::from_fault(&unparsable);
        assert!(mapped.target().is_none());
        assert_eq!(mapped.detail("location"), Some("not-a-location"));
    }

    #[test]
    fn detail_level_only_collects_full_details_on_demand() {
        let calls = Cell::new(0);
        let summary = Diagnostic::new(code(Domain::Bus, 3), Severity::Warning, "高频采样告警")
            .with_detail(DetailLevel::Summary, "cheap", || "always".to_owned())
            .with_detail(DetailLevel::Full, "expensive", || {
                calls.set(calls.get() + 1);
                "raw-bytes".to_owned()
            });
        assert_eq!(calls.get(), 0, "摘要档不得执行完整档闭包");
        assert_eq!(summary.detail_level(), DetailLevel::Summary);
        assert_eq!(summary.detail("cheap"), Some("always"));
        assert_eq!(summary.detail("expensive"), None);

        let calls = Cell::new(0);
        let full = Diagnostic::new(code(Domain::Bus, 3), Severity::Warning, "按需排查")
            .with_detail_level(DetailLevel::Full)
            .with_detail(DetailLevel::Summary, "cheap", || "always".to_owned())
            .with_detail(DetailLevel::Full, "expensive", || {
                calls.set(calls.get() + 1);
                "raw-bytes".to_owned()
            });
        assert_eq!(calls.get(), 1);
        assert_eq!(full.detail_level(), DetailLevel::Full);
        assert_eq!(full.detail("cheap"), Some("always"));
        assert_eq!(full.detail("expensive"), Some("raw-bytes"));

        let json = serde_json::to_value(&full).expect("可序列化");
        assert_eq!(json["detail_level"], "full");
        assert_eq!(json["details"]["expensive"], "raw-bytes");
    }

    #[test]
    fn detail_values_serialize_and_display() {
        let cases = [
            (
                DiagnosticValue::text("abc"),
                "abc",
                json!({"kind": "text", "value": "abc"}),
            ),
            (
                DiagnosticValue::Integer(-2),
                "-2",
                json!({"kind": "integer", "value": -2}),
            ),
            (
                DiagnosticValue::Unsigned(u64::MAX),
                "18446744073709551615",
                json!({"kind": "unsigned", "value": u64::MAX}),
            ),
            (
                DiagnosticValue::Number(1.5),
                "1.5",
                json!({"kind": "number", "value": 1.5}),
            ),
            (
                DiagnosticValue::Bool(true),
                "true",
                json!({"kind": "bool", "value": true}),
            ),
            (
                DiagnosticValue::bytes(&[0xaa, 0x00, 0xff]),
                "aa 00 ff",
                json!({"kind": "bytes", "value": "aa 00 ff"}),
            ),
            (
                DiagnosticValue::range(0.0, 100.0),
                "0..=100",
                json!({"kind": "range", "value": {"min": 0.0, "max": 100.0}}),
            ),
        ];
        for (value, human, json) in cases {
            assert_eq!(value.to_string(), human);
            let encoded = serde_json::to_value(&value).expect("可序列化");
            assert_eq!(encoded, json);
            let decoded: DiagnosticValue = serde_json::from_value(encoded).expect("可反序列化");
            assert_eq!(decoded, value);
        }
    }

    #[test]
    fn diagnostic_json_round_trips() {
        let diagnostic = Diagnostic::new(code(Domain::Session, 15), Severity::Error, "越界")
            .with_target(
                Target::config("engine")
                    .with_field("map[1][2]")
                    .with_source(SourceLocation::new(3, 0, 0)),
            )
            .with_expectation(0_i64, 9_i64)
            .with_cause(Cause::new("原始值超范围").with_code(code(Domain::Source, 2)))
            .with_execution(ExecutionState::Rejected)
            .with_recovery(RecoveryState::NotRequired)
            .with_suggestion("修正输入")
            .with_retry(RetryCondition::after_condition("修正后重试"))
            .with_detail_level(DetailLevel::Full)
            .with_detail(DetailLevel::Full, "raw", || "ff ff".to_owned());
        let encoded = serde_json::to_value(&diagnostic).expect("可序列化");
        let decoded: Diagnostic = serde_json::from_value(encoded).expect("可反序列化");
        assert_eq!(decoded, diagnostic);
    }

    #[test]
    fn deserialization_reapplies_retry_and_code_guards() {
        let json = json!({
            "code": 4001,
            "severity": "error",
            "message": "写入响应超时",
            "execution": "unknown",
            "recovery": "not_required",
            "retry": {"kind": "immediate"},
            "detail_level": "summary",
        });
        let diagnostic: Diagnostic = serde_json::from_value(json).expect("可反序列化");
        assert_eq!(diagnostic.execution(), ExecutionState::Unknown);
        assert!(
            matches!(diagnostic.retry(), RetryCondition::AfterVerification { .. }),
            "反序列化不得绕过结果未知禁止自动重试的约束"
        );
        assert!(!diagnostic.auto_retry_allowed());

        let bad_code = json!({
            "code": 5000,
            "severity": "error",
            "message": "非法域段",
            "execution": "failed",
            "recovery": "not_required",
            "retry": {"kind": "never", "reason": "x"},
        });
        assert!(
            serde_json::from_value::<Diagnostic>(bad_code).is_err(),
            "非法故障编号不得经 JSON 绕过域段约束"
        );
    }

    #[test]
    fn target_display_includes_field_and_source() {
        let target = Target::script("demo.lua")
            .with_field("step")
            .with_source(SourceLocation::new(12, 4, 0));
        assert_eq!(target.kind(), ObjectKind::Script);
        assert_eq!(target.kind().as_str(), "script");
        assert_eq!(target.to_string(), "脚本 demo.lua 字段 step @12:4");
        assert_eq!(
            serde_json::to_value(&target).expect("可序列化"),
            json!({
                "kind": "script",
                "id": "demo.lua",
                "field": "step",
                "source": {"line": 12, "column": 4, "length": 0},
            })
        );
    }

    #[test]
    fn retry_and_execution_states_guard_automatic_retry() {
        let immediate_safe = Diagnostic::new(code(Domain::Bus, 2), Severity::Error, "发送前被拒")
            .with_execution(ExecutionState::Rejected)
            .with_recovery(RecoveryState::NotRequired)
            .with_retry(RetryCondition::immediate());
        assert!(immediate_safe.auto_retry_allowed());
        assert_eq!(immediate_safe.retry().kind(), "immediate");
        assert_eq!(
            serde_json::to_value(immediate_safe.retry()).expect("可序列化"),
            json!({"kind": "immediate"})
        );

        let failed_with_recovery =
            Diagnostic::new(code(Domain::Bus, 2), Severity::Error, "回滚失败")
                .with_execution(ExecutionState::Failed)
                .with_recovery(RecoveryState::Partial)
                .with_retry(RetryCondition::immediate());
        assert!(!failed_with_recovery.auto_retry_allowed());
        assert!(matches!(
            failed_with_recovery.retry(),
            RetryCondition::AfterVerification { .. }
        ));

        let partial = Diagnostic::new(code(Domain::Bus, 2), Severity::Error, "部分写入")
            .with_execution(ExecutionState::Partial)
            .with_retry(RetryCondition::immediate());
        assert!(!partial.auto_retry_allowed());
        assert_eq!(partial.retry().kind(), "after_verification");

        let succeeded = Diagnostic::new(code(Domain::Bus, 2), Severity::Info, "已完成")
            .with_execution(ExecutionState::Succeeded)
            .with_retry(RetryCondition::immediate());
        assert!(!succeeded.auto_retry_allowed());
        assert_eq!(succeeded.retry().kind(), "never");

        assert_eq!(ExecutionState::Unknown.as_str(), "unknown");
        assert_eq!(RecoveryState::Completed.as_str(), "completed");
        assert_eq!(RetryCondition::default().kind(), "never");
        assert_eq!(
            RetryCondition::after_verification("x").kind(),
            "after_verification"
        );
        assert_eq!(RetryCondition::manual("x").kind(), "manual");
        assert_eq!(RetryCondition::never("x").kind(), "never");
    }

    #[test]
    fn minimal_diagnostic_omits_optional_fields() {
        let diagnostic = Diagnostic::new(code(Domain::Internal, 1), Severity::Error, "参数无效");
        let json = serde_json::to_value(&diagnostic).expect("可序列化");
        assert_eq!(json["code"], 9001);
        assert_eq!(json["severity"], "error");
        assert_eq!(json["execution"], "failed");
        assert_eq!(json["recovery"], "not_required");
        assert_eq!(json["retry"]["kind"], "never");
        assert_eq!(json["detail_level"], "summary");
        for key in [
            "target",
            "expected",
            "actual",
            "causes",
            "suggestions",
            "details",
        ] {
            assert!(json.get(key).is_none(), "空字段 {key} 不应序列化");
        }
        assert!(!diagnostic.auto_retry_allowed());
        assert_eq!(
            diagnostic.to_string(),
            "[9001] 参数无效（执行：失败；恢复：无需恢复；重试：禁止重试：未声明重试条件，禁止自动重试）"
        );
    }
}
