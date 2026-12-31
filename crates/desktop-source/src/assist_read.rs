//! 人工批准后的本机只读协作查询。
//!
//! 本模块只连接固定回环地址 `127.0.0.1:{port}`，不接受 URL、主机名或文件路径。
//! 调用方必须已完成人工批准并核对断连/接管状态，再把有限的 [`ReadKind`] 交给
//! [`read`]。`memory_read` 仅发送受限地址和长度的 `ReadRequest`，流查询使用固定订阅参数，其他无参调用发送
//! `Empty`，均不申请写权或交互租约。
//!
//! 成功结果使用固定白名单字段的 JSON 信封，并对自由文本、路径、凭据样式文本做
//! 稳定脱敏与截断。协议错误只返回固定错误码，不透传原始 gRPC 状态消息。

mod extra;
mod snapshots;
use openape_proto as p;
use serde::Serialize;
use std::time::Duration;
use tonic::transport::{Channel, Endpoint};

/// 当前只读结果格式版本。
pub const SCHEMA_VERSION: u32 = 1;

/// 端口为零，无法连接当前回环 daemon。
pub const ERR_ARGUMENT: &str = "MCP_READ_ARGUMENT";
/// 查询超出固定总时限。
pub const ERR_TIMEOUT: &str = "MCP_READ_TIMEOUT";
/// 当前回环 daemon 不可达或连接中断。
pub const ERR_UNAVAILABLE: &str = "MCP_READ_UNAVAILABLE";
/// daemon 拒绝查询，例如交互独占、工程未装载或权限不足。
pub const ERR_REJECTED: &str = "MCP_READ_REJECTED";
/// 请求或响应超出固定大小上限。
pub const ERR_TOO_LARGE: &str = "MCP_READ_TOO_LARGE";
/// 其余固定脱敏失败。
pub const ERR_FAILED: &str = "MCP_READ_FAILED";

const LOOPBACK_HOST: &str = "127.0.0.1";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const RPC_TIMEOUT: Duration = Duration::from_secs(3);
const OVERALL_TIMEOUT: Duration = Duration::from_secs(7);

const MAX_RPC_MESSAGE_BYTES: usize = 2 << 20;
const MAX_RESULT_BYTES: usize = 480 * 1024;
const MAX_SHORT_TEXT_CHARS: usize = 64;
const MAX_IDENTIFIER_CHARS: usize = 128;
const MAX_FREE_TEXT_CHARS: usize = 256;
const MAX_LABEL_CHARS: usize = 64;
const MAX_FAULT_ITEMS: usize = 32;
const MAX_CATALOG_ITEMS: usize = 32;
const MAX_AXIS_NAMES: usize = 8;
const MAX_SHAPE_DIMS: usize = 8;
const MAX_VALUE_LABELS: usize = 32;
const MAX_CATALOG_NOTES: usize = 16;
const MAX_EVENT_OPTIONS: usize = 64;
const MAX_LIST_EVENTS: usize = 32;

const REDACTED: &str = "[redacted]";
const SENSITIVE_KEYS: &[&str] = &[
    "access_key",
    "api_key",
    "apikey",
    "authorization",
    "cookie",
    "credential",
    "device_serial",
    "passwd",
    "password",
    "secret",
    "serial",
    "session_token",
    "token",
    "vin",
    "x-openape-interaction",
    "x-openape-lease",
];

/// 人工批准后可执行的固定只读查询。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadKind {
    /// 人工明确授权后导出有效文档，包含连接信息。
    AdapterConfigExport,
    /// 健康状态。
    SessionHealth,
    /// 主通道 · 录制样本，共享DAQ 时间、PID 与帧长度，订阅最多 1 秒、8 帧。
    RecordingSampleStream,
    /// 主通道 · 版本订阅，共享版本、代次、序号、信号物理值与缺口，订阅最多 1 秒、8 帧。
    AdapterVersionedSubscription,
    /// 主通道 · 桌面观测，共享每帧最多 16 个信号物理值和帧摘要，订阅最多 1 秒、8 帧。
    TelemetryStreamValues,
    /// 主通道 · 混合观测，共享DAQ 帧长度和 CAN 物理值，订阅最多 1 秒、8 帧。
    ObservationStreamMixed,
    /// 配置事务。
    AdapterConfigTransactions,
    /// 适配有效值。
    AdapterConfigEffective,
    /// 配置摘要。
    ConfigurationRead,
    /// 适配能力。
    AdapterCapabilities,
    /// 当前标定页。
    CalibrationPageGet,
    /// 写入审计摘要。
    CalibrationAuditList,
    /// 会话参数。
    SessionReport,
    /// 通道列表。
    SessionChannelsList,
    /// `Metrics/GetMetrics`。
    DiagnosticsMetrics,
    /// `Project/ListFaults`。
    DiagnosticsFaults,
    /// `Catalog/ListMeasurements` 与 `Catalog/ListCharacteristics`。
    ProjectCatalog,
    /// `DaqEvents/Query`。
    DaqEventsQuery,
    /// `Session/ReadMemory`，仅执行经人工确认的地址与长度。
    MemoryRead {
        /// 已通过协议校验的 32 位地址。
        address: u32,
        /// 已通过协议校验的 1～256 字节长度。
        len: u16,
    },
}

impl ReadKind {
    /// 能力清单中的稳定 ID，不接受调用方传入任意字符串。
    #[must_use]
    pub const fn capability(self) -> &'static str {
        match self {
            Self::SessionChannelsList => "session.channels.list",
            Self::SessionReport => "session.report",
            Self::CalibrationAuditList => "calibration.audit_list",
            Self::CalibrationPageGet => "calibration.page_get",
            Self::AdapterCapabilities => "adapter.capabilities",
            Self::ConfigurationRead => "configuration.read",
            Self::AdapterConfigEffective => "adapter.config_effective",
            Self::AdapterConfigTransactions => "adapter.config_transactions",
            Self::AdapterConfigExport => "adapter.config_export",
            Self::SessionHealth => "session.health",
            Self::RecordingSampleStream => "recording.sample_stream",
            Self::AdapterVersionedSubscription => "adapter.versioned_subscription",
            Self::TelemetryStreamValues => "telemetry.stream_values",
            Self::ObservationStreamMixed => "observation.stream_mixed",
            Self::DiagnosticsMetrics => "diagnostics.metrics",
            Self::DiagnosticsFaults => "diagnostics.faults",
            Self::ProjectCatalog => "project.catalog",
            Self::DaqEventsQuery => "daq.events.query",
            Self::MemoryRead { .. } => "memory.read",
        }
    }
}

/// 在人工批准后读取当前回环 daemon 的一项只读数据。
///
/// `port` 只用于拼接固定回环地址。返回值是稳定字段顺序的脱敏 JSON 字符串；
/// 错误只返回本模块的 `MCP_READ_*` 固定码。
pub async fn read(port: u16, kind: ReadKind) -> Result<String, String> {
    if port == 0
        || matches!(
            kind,
            ReadKind::MemoryRead { address, len }
                if len == 0
                    || len > p::MEMORY_READ_MAX_BYTES
                    || address.checked_add(u32::from(len - 1)).is_none()
        )
    {
        return Err(ERR_ARGUMENT.to_owned());
    }
    if kind == ReadKind::AdapterConfigExport {
        return crate::assist_probe::export_config(port).await;
    }
    tokio::time::timeout(OVERALL_TIMEOUT, read_inner(port, kind))
        .await
        .map_err(|_| ERR_TIMEOUT.to_owned())?
}

/// 在人工批准后向当前回环 daemon 发送一次内联配置 dry-run 校验。
///
/// 不接受文件路径或 URL；错误只返回固定的 `MCP_READ_*` 码，不回显 TOML。
pub async fn check_config(port: u16, toml: &str) -> Result<String, String> {
    if port == 0 || p::validate_config_check_input(toml).is_err() {
        return Err(ERR_ARGUMENT.to_owned());
    }
    tokio::time::timeout(OVERALL_TIMEOUT, check_config_inner(port, toml))
        .await
        .map_err(|_| ERR_TIMEOUT.to_owned())?
}

async fn check_config_inner(port: u16, toml: &str) -> Result<String, String> {
    let channel = connect_loopback(port).await?;
    extra::check_config(channel, toml).await
}

async fn read_inner(port: u16, kind: ReadKind) -> Result<String, String> {
    let channel = connect_loopback(port).await?;
    match kind {
        ReadKind::SessionHealth => {
            let mut client = p::session_client::SessionClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .health(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_health(reply)
        }
        ReadKind::DiagnosticsMetrics => {
            let mut client = p::metrics_client::MetricsClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .get_metrics(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_metrics(reply)
        }
        ReadKind::DiagnosticsFaults => {
            let mut client = p::project_client::ProjectClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .list_faults(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_faults(reply)
        }
        ReadKind::ProjectCatalog => {
            let mut client = p::catalog_client::CatalogClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let measurements = client
                .list_measurements(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            let characteristics = client
                .list_characteristics(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_catalog(measurements, characteristics)
        }
        ReadKind::DaqEventsQuery => {
            let mut client = p::daq_events_client::DaqEventsClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .query(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_events(reply)
        }
        ReadKind::ObservationStreamMixed
        | ReadKind::TelemetryStreamValues
        | ReadKind::AdapterVersionedSubscription
        | ReadKind::RecordingSampleStream => snapshots::read(channel, kind).await,
        other => extra::read(channel, other).await,
    }
}

async fn connect_loopback(port: u16) -> Result<Channel, String> {
    let endpoint = Endpoint::from_shared(format!("http://{LOOPBACK_HOST}:{port}"))
        .map_err(|_| ERR_FAILED.to_owned())?;
    endpoint
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(RPC_TIMEOUT)
        .connect()
        .await
        .map_err(|_| ERR_UNAVAILABLE.to_owned())
}

fn map_status(status: tonic::Status) -> String {
    match status.code() {
        tonic::Code::DeadlineExceeded => ERR_TIMEOUT,
        tonic::Code::Unavailable => ERR_UNAVAILABLE,
        tonic::Code::PermissionDenied
        | tonic::Code::Unauthenticated
        | tonic::Code::FailedPrecondition
        | tonic::Code::NotFound => ERR_REJECTED,
        tonic::Code::InvalidArgument | tonic::Code::OutOfRange => ERR_ARGUMENT,
        tonic::Code::ResourceExhausted => ERR_TOO_LARGE,
        _ => ERR_FAILED,
    }
    .to_owned()
}

#[derive(Clone, Copy, Default)]
pub(crate) struct OutputFlags {
    truncated: bool,
    redacted: bool,
}

#[derive(Default)]
struct Sanitizer {
    flags: OutputFlags,
}

impl Sanitizer {
    fn text(&mut self, input: &str, max_chars: usize) -> String {
        let normalized = normalize_text(input);
        let (redacted, did_redact) = redact_sensitive(&normalized);
        self.flags.redacted |= did_redact;
        let (bounded, did_truncate) = truncate_chars(&redacted, max_chars);
        self.flags.truncated |= did_truncate;
        bounded
    }

    fn cap(&mut self, actual: usize, limit: usize) {
        self.flags.truncated |= actual > limit;
    }
}

#[derive(Serialize)]
struct Envelope<T> {
    schema_version: u32,
    capability: &'static str,
    truncated: bool,
    redacted: bool,
    data: T,
}

pub(crate) fn encode<T: Serialize>(
    capability: &'static str,
    flags: OutputFlags,
    data: T,
) -> Result<String, String> {
    let result = serde_json::to_string(&Envelope {
        schema_version: SCHEMA_VERSION,
        capability,
        truncated: flags.truncated,
        redacted: flags.redacted,
        data,
    })
    .map_err(|_| ERR_FAILED.to_owned())?;
    if result.len() > MAX_RESULT_BYTES {
        return Err(ERR_TOO_LARGE.to_owned());
    }
    Ok(result)
}

fn normalize_text(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut pending_space = false;
    for character in input.chars() {
        if character.is_whitespace() || character.is_control() || is_hidden_format(character) {
            pending_space = !output.is_empty();
            continue;
        }
        if pending_space {
            output.push(' ');
            pending_space = false;
        }
        output.push(character);
    }
    output
}

fn is_hidden_format(character: char) -> bool {
    matches!(
        character,
        '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
    )
}

fn redact_sensitive(input: &str) -> (String, bool) {
    let tokens: Vec<&str> = input.split(' ').collect();
    let mut output = Vec::with_capacity(tokens.len());
    let mut redacted = false;
    let mut redact_following = 0usize;
    let mut index = 0usize;

    while index < tokens.len() {
        let token = tokens[index];
        if redact_following > 0 {
            output.push(REDACTED.to_owned());
            redact_following -= 1;
            redacted = true;
            index += 1;
            continue;
        }

        if let Some((prefix, value)) = sensitive_assignment(token) {
            output.push(format!("{prefix}{REDACTED}"));
            redacted = true;
            let value = trim_value_delimiters(value);
            if value.is_empty() {
                redact_following = if authorization_key(prefix.trim_end_matches([':', '='])) {
                    2
                } else {
                    1
                };
            } else if is_auth_scheme(value) {
                redact_following = 1;
            }
            index += 1;
            continue;
        }

        if is_private_location(token) {
            output.push(REDACTED.to_owned());
            redacted = true;
            index += 1;
            continue;
        }

        if sensitive_key(token)
            && index + 1 < tokens.len()
            && matches!(tokens[index + 1], "=" | ":")
        {
            output.push(token.to_owned());
            output.push(tokens[index + 1].to_owned());
            output.push(REDACTED.to_owned());
            redacted = true;
            let extra = if index + 2 < tokens.len() && is_auth_scheme(tokens[index + 2]) {
                1
            } else if authorization_key(token) && index + 2 >= tokens.len() {
                2
            } else {
                0
            };
            for _ in 0..extra {
                output.push(REDACTED.to_owned());
            }
            index += 3 + extra;
            continue;
        }

        output.push(token.to_owned());
        index += 1;
    }

    (output.join(" "), redacted)
}

fn sensitive_assignment(token: &str) -> Option<(&str, &str)> {
    let (position, _) = token
        .char_indices()
        .find(|&(_, character)| matches!(character, '=' | ':'))?;
    let key = &token[..position];
    if !sensitive_key(key) {
        return None;
    }
    Some((&token[..position + 1], &token[position + 1..]))
}

fn sensitive_key(raw: &str) -> bool {
    let key = raw.trim_matches(|character: char| {
        character.is_whitespace() || matches!(character, '"' | '\'' | '`' | '(' | '[' | '{')
    });
    let lower = key.to_ascii_lowercase();
    SENSITIVE_KEYS.contains(&lower.as_str())
        || lower.ends_with("_token")
        || lower.ends_with("-token")
        || lower.ends_with("_secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("credential")
}

fn authorization_key(raw: &str) -> bool {
    let key = raw.trim_matches(|character: char| {
        character.is_whitespace() || matches!(character, '"' | '\'' | '`' | '(' | '[' | '{')
    });
    key.eq_ignore_ascii_case("authorization") || key.eq_ignore_ascii_case("cookie")
}

fn trim_value_delimiters(raw: &str) -> &str {
    raw.trim_matches(|character: char| {
        character.is_whitespace()
            || matches!(character, '"' | '\'' | '`' | ',' | ';' | ')' | ']' | '}')
    })
}

fn is_auth_scheme(raw: &str) -> bool {
    let value = trim_value_delimiters(raw);
    value.eq_ignore_ascii_case("bearer") || value.eq_ignore_ascii_case("basic")
}

fn is_private_location(token: &str) -> bool {
    let trimmed = token.trim_matches(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                '"' | '\'' | '`' | '(' | '[' | '{' | ')' | ']' | '}' | ',' | ';'
            )
    });
    if trimmed.contains("://") {
        return true;
    }
    if has_windows_path(trimmed) || trimmed.contains("\\\\") {
        return true;
    }
    let candidate = trimmed
        .split_once(['=', ':'])
        .map_or(trimmed, |(_, value)| trim_value_delimiters(value));
    if candidate.len() > 1
        && (candidate.starts_with('/')
            || candidate.starts_with("./")
            || candidate.starts_with("../")
            || candidate.starts_with("~/")
            || candidate.starts_with(".\\")
            || candidate.starts_with("..\\")
            || candidate.starts_with("~\\"))
    {
        return true;
    }
    candidate.char_indices().any(|(position, character)| {
        character == '/'
            && candidate[position + 1..].chars().next().is_some()
            && candidate[..position]
                .chars()
                .next_back()
                .is_some_and(|previous| matches!(previous, '(' | '[' | '{' | '=' | ':' | ',' | ';'))
    })
}

fn has_windows_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.windows(3).enumerate().any(|(position, window)| {
        window[0].is_ascii_alphabetic()
            && window[1] == b':'
            && matches!(window[2], b'\\' | b'/')
            && (position == 0 || !bytes[position - 1].is_ascii_alphanumeric())
    })
}

fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() <= max_chars {
        return (text.to_owned(), false);
    }
    if max_chars == 0 {
        return (String::new(), true);
    }
    let mut output: String = text.chars().take(max_chars - 1).collect();
    output.push('…');
    (output, true)
}

#[derive(Serialize)]
struct HealthData {
    ok: bool,
    version: String,
}

fn render_health(health: p::HealthStatus) -> Result<String, String> {
    let mut sanitizer = Sanitizer::default();
    let data = HealthData {
        ok: health.ok,
        version: sanitizer.text(&health.version, MAX_SHORT_TEXT_CHARS),
    };
    encode(ReadKind::SessionHealth.capability(), sanitizer.flags, data)
}

#[derive(Serialize)]
struct MetricsData {
    daq_fps: Option<f64>,
    daq_frames_total: u64,
    dropped_frames_total: u64,
    latency_p50_us: u32,
    latency_p99_us: u32,
    latency_samples: u64,
    queue_depth: u64,
    rss_bytes: u64,
}

fn render_metrics(metrics: p::MetricsSnapshot) -> Result<String, String> {
    let data = MetricsData {
        daq_fps: metrics.daq_fps.is_finite().then_some(metrics.daq_fps),
        daq_frames_total: metrics.daq_frames_total,
        dropped_frames_total: metrics.dropped_frames_total,
        latency_p50_us: metrics.latency_p50_us,
        latency_p99_us: metrics.latency_p99_us,
        latency_samples: metrics.latency_samples,
        queue_depth: metrics.queue_depth,
        rss_bytes: metrics.rss_bytes,
    };
    encode(
        ReadKind::DiagnosticsMetrics.capability(),
        OutputFlags::default(),
        data,
    )
}

#[derive(Serialize)]
struct FaultItem {
    code: String,
    severity: String,
    message: String,
    hint: String,
    occurred_at_us: u64,
}

#[derive(Serialize)]
struct FaultsData {
    total: usize,
    faults: Vec<FaultItem>,
}

fn render_faults(faults: p::FaultList) -> Result<String, String> {
    let total = faults.faults.len();
    let start = total.saturating_sub(MAX_FAULT_ITEMS);
    let mut sanitizer = Sanitizer::default();
    sanitizer.cap(total, MAX_FAULT_ITEMS);
    let items = faults
        .faults
        .into_iter()
        .skip(start)
        .take(MAX_FAULT_ITEMS)
        .map(|fault| FaultItem {
            code: sanitizer.text(&fault.code, MAX_SHORT_TEXT_CHARS),
            severity: sanitizer.text(&fault.severity, 32),
            message: sanitizer.text(&fault.message, MAX_FREE_TEXT_CHARS),
            hint: sanitizer.text(&fault.hint, MAX_FREE_TEXT_CHARS),
            occurred_at_us: fault.occurred_at_us,
        })
        .collect();
    encode(
        ReadKind::DiagnosticsFaults.capability(),
        sanitizer.flags,
        FaultsData {
            total,
            faults: items,
        },
    )
}

#[derive(Serialize)]
struct CatalogLabel {
    raw: i64,
    label: String,
}

#[derive(Serialize)]
struct CatalogItem {
    id: String,
    name: String,
    alias: String,
    address: String,
    data_type: String,
    conversion: String,
    unit: String,
    meaning: String,
    axis_names: Vec<String>,
    shape: Vec<u32>,
    default_period_us: u32,
    values: Vec<CatalogLabel>,
}

#[derive(Serialize)]
struct CatalogSection {
    total: usize,
    items: Vec<CatalogItem>,
    notes_total: usize,
    notes: Vec<String>,
}

#[derive(Serialize)]
struct CatalogData {
    measurements: CatalogSection,
    characteristics: CatalogSection,
}

fn render_catalog(
    measurements: p::ProjectItems,
    characteristics: p::ProjectItems,
) -> Result<String, String> {
    let mut sanitizer = Sanitizer::default();
    let measurements = catalog_section(measurements, &mut sanitizer);
    let characteristics = catalog_section(characteristics, &mut sanitizer);
    let data = CatalogData {
        measurements,
        characteristics,
    };
    encode(ReadKind::ProjectCatalog.capability(), sanitizer.flags, data)
}

fn catalog_section(section: p::ProjectItems, sanitizer: &mut Sanitizer) -> CatalogSection {
    let total = section.items.len();
    let notes_total = section.notes.len();
    sanitizer.cap(total, MAX_CATALOG_ITEMS);
    sanitizer.cap(notes_total, MAX_CATALOG_NOTES);
    let items = section
        .items
        .into_iter()
        .take(MAX_CATALOG_ITEMS)
        .map(|item| catalog_item(item, sanitizer))
        .collect();
    let notes = section
        .notes
        .into_iter()
        .take(MAX_CATALOG_NOTES)
        .map(|note| sanitizer.text(&note, MAX_FREE_TEXT_CHARS))
        .collect();
    CatalogSection {
        total,
        items,
        notes_total,
        notes,
    }
}

fn catalog_item(item: p::ProjectItem, sanitizer: &mut Sanitizer) -> CatalogItem {
    let axis_total = item.axis_names.len();
    let shape_total = item.shape.len();
    let value_total = item.values.len();
    sanitizer.cap(axis_total, MAX_AXIS_NAMES);
    sanitizer.cap(shape_total, MAX_SHAPE_DIMS);
    sanitizer.cap(value_total, MAX_VALUE_LABELS);

    let values = item
        .values
        .into_iter()
        .take(MAX_VALUE_LABELS)
        .map(|value| CatalogLabel {
            raw: value.raw,
            label: sanitizer.text(&value.label, MAX_LABEL_CHARS),
        })
        .collect();
    let axis_names = item
        .axis_names
        .into_iter()
        .take(MAX_AXIS_NAMES)
        .map(|name| sanitizer.text(&name, MAX_IDENTIFIER_CHARS))
        .collect();
    let shape = item.shape.into_iter().take(MAX_SHAPE_DIMS).collect();

    CatalogItem {
        id: sanitizer.text(&item.id, MAX_IDENTIFIER_CHARS),
        name: sanitizer.text(&item.name, MAX_IDENTIFIER_CHARS),
        alias: sanitizer.text(&item.alias, MAX_IDENTIFIER_CHARS),
        address: if item.address.is_empty() {
            String::new()
        } else {
            sanitizer.flags.redacted = true;
            REDACTED.to_owned()
        },
        data_type: sanitizer.text(&item.data_type, MAX_SHORT_TEXT_CHARS),
        conversion: sanitizer.text(&item.conversion, MAX_IDENTIFIER_CHARS),
        unit: sanitizer.text(&item.unit, MAX_SHORT_TEXT_CHARS),
        meaning: sanitizer.text(&item.meaning, MAX_FREE_TEXT_CHARS),
        axis_names,
        shape,
        default_period_us: item.default_period_us,
        values,
    }
}

#[derive(Serialize)]
struct EventOption {
    index: u32,
    name: String,
    properties: u32,
    max_lists: u32,
}

#[derive(Serialize)]
struct EventsData {
    events_total: usize,
    events_filtered: usize,
    events: Vec<EventOption>,
    list_events_total: usize,
    list_events: Vec<u32>,
    layout_token_present: bool,
}

fn render_events(directory: p::EventDirectory) -> Result<String, String> {
    let raw_total = directory.events.len();
    let mut sanitizer = Sanitizer::default();
    let mut events = Vec::new();
    let mut events_total = 0usize;
    for event in directory.events {
        if event.properties & 4 == 0 || event.max_lists == 0 || event.name.is_empty() {
            continue;
        }
        let name = sanitizer.text(&event.name, MAX_IDENTIFIER_CHARS);
        if name.is_empty() {
            continue;
        }
        events_total += 1;
        if events.len() == MAX_EVENT_OPTIONS {
            sanitizer.flags.truncated = true;
            continue;
        }
        events.push(EventOption {
            index: event.index,
            name,
            properties: event.properties,
            max_lists: event.max_lists,
        });
    }

    let list_events_total = directory.list_events.len();
    sanitizer.cap(list_events_total, MAX_LIST_EVENTS);
    let list_events = directory
        .list_events
        .into_iter()
        .take(MAX_LIST_EVENTS)
        .collect();
    let data = EventsData {
        events_total,
        events_filtered: raw_total.saturating_sub(events_total),
        events,
        list_events_total,
        list_events,
        layout_token_present: !directory.layout_token.is_empty(),
    };
    encode(ReadKind::DaqEventsQuery.capability(), sanitizer.flags, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_json(result: Result<String, String>) -> serde_json::Value {
        serde_json::from_str(&result.expect("渲染结果")).expect("有效 JSON")
    }

    #[test]
    fn extra_query_ids_match_the_desktop_contract() {
        assert_eq!(
            ReadKind::SessionChannelsList.capability(),
            "session.channels.list"
        );
        assert_eq!(ReadKind::SessionReport.capability(), "session.report");
        assert_eq!(
            ReadKind::CalibrationAuditList.capability(),
            "calibration.audit_list"
        );
        assert_eq!(
            ReadKind::CalibrationPageGet.capability(),
            "calibration.page_get"
        );
        assert_eq!(
            ReadKind::AdapterCapabilities.capability(),
            "adapter.capabilities"
        );
        assert_eq!(
            ReadKind::ConfigurationRead.capability(),
            "configuration.read"
        );
        assert_eq!(
            ReadKind::AdapterConfigEffective.capability(),
            "adapter.config_effective"
        );
        assert_eq!(
            ReadKind::AdapterConfigTransactions.capability(),
            "adapter.config_transactions"
        );
        assert_eq!(
            (ReadKind::MemoryRead {
                address: 0x1000,
                len: 16,
            })
            .capability(),
            "memory.read"
        );
    }

    #[test]
    fn capability_ids_are_fixed() {
        assert_eq!(
            [
                ReadKind::SessionHealth.capability(),
                ReadKind::DiagnosticsMetrics.capability(),
                ReadKind::DiagnosticsFaults.capability(),
                ReadKind::ProjectCatalog.capability(),
                ReadKind::DaqEventsQuery.capability(),
            ],
            [
                "session.health",
                "diagnostics.metrics",
                "diagnostics.faults",
                "project.catalog",
                "daq.events.query",
            ]
        );
    }

    #[test]
    fn health_json_is_whitelisted_stable_and_redacted() {
        let json = parse_json(render_health(p::HealthStatus {
            ok: true,
            version: "1.2.3 /home/alice/secret token=abc\u{1b}[31m".to_owned(),
        }));
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["capability"], "session.health");
        assert_eq!(json["truncated"], false);
        assert_eq!(json["redacted"], true);
        assert_eq!(json["data"]["ok"], true);
        let version = json["data"]["version"].as_str().expect("版本文本");
        assert!(!version.contains("/home/alice"));
        assert!(!version.contains("token=abc"));
        assert!(!version.chars().any(char::is_control));
        assert_eq!(json["data"].as_object().expect("数据对象").len(), 2);
    }

    #[test]
    fn metrics_replaces_non_finite_fps_with_null() {
        for (fps, expected_null) in [
            (f64::NAN, true),
            (f64::INFINITY, true),
            (f64::NEG_INFINITY, true),
            (12.5, false),
        ] {
            let json = parse_json(render_metrics(p::MetricsSnapshot {
                daq_fps: fps,
                daq_frames_total: 7,
                dropped_frames_total: 2,
                latency_p50_us: 30,
                latency_p99_us: 90,
                latency_samples: 11,
                queue_depth: 4,
                rss_bytes: 512,
            }));
            assert_eq!(json["data"]["daq_fps"].is_null(), expected_null);
            assert_eq!(json["data"]["daq_frames_total"], 7);
            assert_eq!(json["data"]["latency_p99_us"], 90);
            assert_eq!(json["truncated"], false);
            assert_eq!(json["redacted"], false);
        }
    }

    #[test]
    fn faults_keep_latest_half_and_redact_free_text() {
        let faults: Vec<p::FaultEvent> = (0..40u64)
            .map(|index| p::FaultEvent {
                code: format!("D-{index}"),
                severity: "ERROR".to_owned(),
                message: if index == 39 {
                    format!("failed /root/calibration token=s3cr3t {}", "x".repeat(600))
                } else {
                    format!("fault {index}")
                },
                hint: "C:\\Users\\alice\\secret Authorization: Bearer topsecret".to_owned(),
                occurred_at_us: index,
            })
            .collect();
        let json = parse_json(render_faults(p::FaultList { faults }));
        assert_eq!(json["data"]["total"], 40);
        let items = json["data"]["faults"].as_array().expect("故障列表");
        assert_eq!(items.len(), MAX_FAULT_ITEMS);
        assert_eq!(items[0]["occurred_at_us"], 8);
        assert_eq!(items[31]["occurred_at_us"], 39);
        assert_eq!(json["truncated"], true);
        assert_eq!(json["redacted"], true);
        let message = items[31]["message"].as_str().expect("故障消息");
        assert!(!message.contains("/root/"));
        assert!(!message.contains("s3cr3t"));
        assert!(message.chars().count() <= MAX_FREE_TEXT_CHARS);
        assert!(message.ends_with('…'));
        let hint = items[31]["hint"].as_str().expect("故障提示");
        assert!(!hint.contains("Users"));
        assert!(!hint.contains("topsecret"));
    }

    #[test]
    fn catalog_enforces_limits_and_redacts_every_text_field() {
        let mut items = Vec::new();
        for index in 0..(MAX_CATALOG_ITEMS + 4) {
            items.push(p::ProjectItem {
                id: format!("id-{index}"),
                name: format!("name-{index}"),
                alias: format!("alias-{index}"),
                address: format!("0x{index:08x}"),
                data_type: "f64".to_owned(),
                conversion: "raw * 1.5 / 2".to_owned(),
                unit: "km/h".to_owned(),
                meaning: if index == 0 {
                    "/home/alice/cal password=hidden".to_owned()
                } else {
                    "meaning".to_owned()
                },
                axis_names: (0..(MAX_AXIS_NAMES + 2))
                    .map(|axis| format!("axis-{axis}"))
                    .collect(),
                shape: (0..(MAX_SHAPE_DIMS + 2)).map(|axis| axis as u32).collect(),
                default_period_us: 10_000,
                values: (0..(MAX_VALUE_LABELS + 5))
                    .map(|raw| p::ValueLabel {
                        raw: raw as i64,
                        label: "x".repeat(MAX_LABEL_CHARS + 5),
                    })
                    .collect(),
            });
        }
        let section = p::ProjectItems {
            items,
            notes: (0..(MAX_CATALOG_NOTES + 3))
                .map(|_| "y".repeat(MAX_FREE_TEXT_CHARS + 5))
                .collect(),
        };
        let json = parse_json(render_catalog(section.clone(), section));
        assert_eq!(json["truncated"], true);
        assert_eq!(json["redacted"], true);
        assert_eq!(json["data"]["measurements"]["total"], MAX_CATALOG_ITEMS + 4);
        let measurements = json["data"]["measurements"]["items"]
            .as_array()
            .expect("观测量");
        assert_eq!(measurements.len(), MAX_CATALOG_ITEMS);
        assert!(measurements.iter().all(|item| item["address"] == REDACTED));
        assert!(!json.to_string().contains("0x000000"));
        assert_eq!(
            measurements[0]["axis_names"]
                .as_array()
                .expect("轴名")
                .len(),
            MAX_AXIS_NAMES
        );
        assert_eq!(
            measurements[0]["shape"].as_array().expect("形状").len(),
            MAX_SHAPE_DIMS
        );
        assert_eq!(
            measurements[0]["values"].as_array().expect("枚举").len(),
            MAX_VALUE_LABELS
        );
        assert_eq!(measurements[0]["conversion"], "raw * 1.5 / 2");
        assert!(
            !measurements[0]["meaning"]
                .as_str()
                .expect("说明")
                .contains("/home/alice")
        );
        assert_eq!(
            json["data"]["measurements"]["notes"]
                .as_array()
                .expect("备注")
                .len(),
            MAX_CATALOG_NOTES
        );
    }

    #[test]
    fn events_filter_options_bound_lists_and_never_emit_layout_token() {
        let token = b"TOPSECRET-LAYOUT-TOKEN";
        let mut events = (0..(MAX_EVENT_OPTIONS + 3))
            .map(|index| p::EventOption {
                index: index as u32,
                name: format!("event-{index}"),
                properties: 4,
                max_lists: 2,
            })
            .collect::<Vec<_>>();
        events.push(p::EventOption {
            index: 999,
            name: "not-queryable".to_owned(),
            properties: 0,
            max_lists: 2,
        });
        events.push(p::EventOption {
            index: 1000,
            name: "/home/alice/event token=hidden".to_owned(),
            properties: 4,
            max_lists: 1,
        });
        let list_events: Vec<u32> = (0..(MAX_LIST_EVENTS + 5) as u32).collect();
        let rendered = render_events(p::EventDirectory {
            events,
            list_events,
            layout_token: token.to_vec(),
        });
        let raw = rendered.expect("事件目录");
        assert!(!raw.contains("TOPSECRET-LAYOUT-TOKEN"));
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["truncated"], true);
        assert_eq!(json["redacted"], true);
        assert_eq!(
            json["data"]["events"].as_array().expect("事件").len(),
            MAX_EVENT_OPTIONS
        );
        assert_eq!(json["data"]["events_filtered"], 1);
        assert_eq!(
            json["data"]["list_events"]
                .as_array()
                .expect("当前列表")
                .len(),
            MAX_LIST_EVENTS
        );
        assert_eq!(json["data"]["layout_token_present"], true);
        assert!(json["data"].get("layout_token").is_none());
    }

    #[test]
    fn sanitizer_removes_paths_credentials_and_hidden_controls() {
        let (text, redacted) = redact_sensitive(&normalize_text(
            "see /home/alice/ecu.a2l C:\\Users\\alice\\secret \
             https://user:pass@example.invalid/data token=abc \
             Authorization: Bearer topsecret raw * 1.5 / 2\u{202e}\u{1b}[0m",
        ));
        assert!(redacted);
        assert!(!text.contains("/home/alice"));
        assert!(!text.contains("Users"));
        assert!(!text.contains("user:pass"));
        assert!(!text.contains("abc"));
        assert!(!text.contains("topsecret"));
        assert!(!text.chars().any(char::is_control));
        assert!(!text.contains('\u{202e}'));
        assert!(text.contains("raw * 1.5 / 2"));
    }

    #[test]
    fn status_errors_are_fixed_and_do_not_forward_messages() {
        let cases = [
            (tonic::Status::deadline_exceeded("secret"), ERR_TIMEOUT),
            (tonic::Status::unavailable("secret"), ERR_UNAVAILABLE),
            (tonic::Status::permission_denied("secret"), ERR_REJECTED),
            (tonic::Status::failed_precondition("secret"), ERR_REJECTED),
            (tonic::Status::invalid_argument("secret"), ERR_ARGUMENT),
            (tonic::Status::resource_exhausted("secret"), ERR_TOO_LARGE),
            (tonic::Status::internal("secret"), ERR_FAILED),
        ];
        for (status, expected) in cases {
            let error = map_status(status);
            assert_eq!(error, expected);
            assert!(!error.contains("secret"));
        }
    }

    #[tokio::test]
    async fn port_zero_is_rejected_without_a_connection_attempt() {
        assert_eq!(
            read(0, ReadKind::SessionHealth).await,
            Err(ERR_ARGUMENT.to_owned())
        );
    }

    #[tokio::test]
    async fn config_check_rejects_invalid_input_before_connecting() {
        assert_eq!(
            check_config(0, "schema_version = 2\n").await,
            Err(ERR_ARGUMENT.to_owned())
        );
        assert_eq!(check_config(1, "").await, Err(ERR_ARGUMENT.to_owned()));
        assert_eq!(
            check_config(1, "schema_version = 2\n\u{1b}TOPSECRET").await,
            Err(ERR_ARGUMENT.to_owned())
        );
    }

    #[tokio::test]
    async fn memory_read_rejects_invalid_bounds_before_connecting() {
        for kind in [
            ReadKind::MemoryRead {
                address: 0x1000,
                len: 0,
            },
            ReadKind::MemoryRead {
                address: 0x1000,
                len: p::MEMORY_READ_MAX_BYTES + 1,
            },
            ReadKind::MemoryRead {
                address: u32::MAX,
                len: 2,
            },
        ] {
            assert_eq!(read(1, kind).await, Err(ERR_ARGUMENT.to_owned()));
        }
    }
}
