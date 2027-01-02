//! 人工批准后的补充只读协作查询。
//!
//! 本模块复用父模块的固定时限、大小上限、稳定信封与脱敏器。输出只保留白名单
//! 标量和枚举；除 `memory_read` 返回人工确认的规范地址与有界原始字节外，不返回
//! 路径、凭据、地址、署名、原始值、令牌或恢复材料。

use super::{
    MAX_CATALOG_ITEMS, MAX_FAULT_ITEMS, MAX_IDENTIFIER_CHARS, MAX_LABEL_CHARS,
    MAX_RPC_MESSAGE_BYTES, MAX_SHORT_TEXT_CHARS, MAX_VALUE_LABELS, OutputFlags, REDACTED, ReadKind,
    Sanitizer, encode, map_status,
};
use openape_proto as p;
use serde::Serialize;

const MAX_CHANNELS: usize = MAX_CATALOG_ITEMS;
const MAX_AUDIT_ENTRIES: usize = MAX_FAULT_ITEMS;
const MAX_ADAPTER_VERSIONS: usize = MAX_VALUE_LABELS;
const MAX_ADAPTER_SOURCES: usize = MAX_CATALOG_ITEMS;
const MAX_SOURCE_CAPABILITIES: usize = MAX_VALUE_LABELS;
const MAX_SOURCE_CHANNELS: usize = MAX_CATALOG_ITEMS;
const MAX_CONFIG_FIELDS: usize = MAX_CATALOG_ITEMS;
const MAX_CONFIG_TRANSACTIONS: usize = MAX_FAULT_ITEMS;

pub(super) async fn read(
    channel: tonic::transport::Channel,
    kind: super::ReadKind,
) -> Result<String, String> {
    match kind {
        ReadKind::SessionChannelsList => {
            let mut client = p::session_client::SessionClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .list_channels(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_channels(reply)
        }
        ReadKind::SessionReport => {
            let mut client = p::session_client::SessionClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .get_session(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_session(reply)
        }
        ReadKind::MemoryRead { address, len } => {
            let mut client = p::session_client::SessionClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .read_memory(p::ReadRequest {
                    address: format!("0x{address:08x}"),
                    len: u32::from(len),
                })
                .await
                .map_err(map_status)?
                .into_inner();
            render_memory(reply, address, len)
        }
        ReadKind::CalibrationAuditList => {
            let mut client = p::write_client::WriteClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .list_audit(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_audit(reply)
        }
        ReadKind::CalibrationPageGet => {
            let mut client = p::write_client::WriteClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .get_cal_page(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_page(reply)
        }
        ReadKind::AdapterCapabilities => {
            let mut client = p::adapter_client::AdapterClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .query_capabilities(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_capabilities(reply)
        }
        ReadKind::ConfigurationRead => {
            let mut client = p::configuration_client::ConfigurationClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .get_config(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_config(reply)
        }
        ReadKind::AdapterConfigEffective => {
            let mut client = p::adapter_config_client::AdapterConfigClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .effective(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_effective(reply)
        }
        ReadKind::AdapterConfigTransactions => {
            let mut client = p::adapter_config_client::AdapterConfigClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
            let reply = client
                .transactions(p::Empty {})
                .await
                .map_err(map_status)?
                .into_inner();
            render_transactions(reply)
        }
        _ => Err(super::ERR_FAILED.to_owned()),
    }
}

pub(super) async fn check_config(
    channel: tonic::transport::Channel,
    toml: &str,
) -> Result<String, String> {
    let mut client = p::adapter_config_client::AdapterConfigClient::new(channel)
        .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
    let reply = client
        .check(p::ConfigDocument {
            toml: toml.to_owned(),
        })
        .await
        .map_err(map_status)?
        .into_inner();
    render_config_check(reply)
}

pub(super) fn bounded_identifier(sanitizer: &mut Sanitizer, raw: &str, max_chars: usize) -> String {
    let text = sanitizer.text(raw, max_chars);
    let mut replaced = false;
    let output = text
        .split(' ')
        .map(|token| {
            let has_sensitive = exposes_address_or_identity(token)
                || token
                    .split(|character: char| {
                        matches!(
                            character,
                            '"' | '\''
                                | '`'
                                | '('
                                | ')'
                                | '['
                                | ']'
                                | '{'
                                | '}'
                                | ','
                                | ';'
                                | ':'
                                | '='
                        )
                    })
                    .any(exposes_address_or_identity);
            if has_sensitive {
                replaced = true;
                REDACTED.to_owned()
            } else {
                token.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    sanitizer.flags.redacted |= replaced;
    if output.contains(' ') {
        sanitizer.flags.redacted = true;
        REDACTED.to_owned()
    } else {
        output
    }
}

fn exposes_address_or_identity(token: &str) -> bool {
    looks_like_absolute_address(token)
        || token.contains('@')
        || token.parse::<std::net::IpAddr>().is_ok()
        || token.parse::<std::net::SocketAddr>().is_ok()
}

fn looks_like_absolute_address(token: &str) -> bool {
    let Some(digits) = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
    else {
        return false;
    };
    !digits.is_empty()
        && digits
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '…')
}

fn bounded_timestamp(sanitizer: &mut Sanitizer, raw: &str) -> String {
    let text = sanitizer.text(raw, MAX_SHORT_TEXT_CHARS);
    if is_utc_iso8601(&text) {
        text
    } else {
        String::new()
    }
}

fn is_utc_iso8601(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 24
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b'.'
        && bytes[23] == b'Z'
        && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18, 20, 21, 22]
            .into_iter()
            .all(|index| bytes[index].is_ascii_digit())
}

fn hex_changed(before: &str, after: &str) -> bool {
    normalized_hex(before) != normalized_hex(after)
}

fn normalized_hex(raw: &str) -> String {
    raw.chars()
        .filter(|character| !character.is_whitespace())
        .map(|character| character.to_ascii_lowercase())
        .collect()
}

fn memory_hex(raw: &str, expected: u16) -> Result<String, String> {
    let expected_bytes = usize::from(expected);
    if raw.len() > expected_bytes.saturating_mul(3) {
        return Err(super::ERR_FAILED.to_owned());
    }
    let compact: String = raw
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .map(|character| character.to_ascii_lowercase())
        .collect();
    if compact.len() != expected_bytes.saturating_mul(2)
        || !compact.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(super::ERR_FAILED.to_owned());
    }
    Ok(compact)
}

#[derive(Serialize)]
struct ChannelsData {
    total: usize,
    channels: Vec<String>,
}

fn render_channels(reply: p::ListChannelsResponse) -> Result<String, String> {
    let mut sanitizer = Sanitizer::default();
    let total = reply.channels.len();
    sanitizer.cap(total, MAX_CHANNELS);
    let channels = reply
        .channels
        .into_iter()
        .take(MAX_CHANNELS)
        .map(|channel| bounded_identifier(&mut sanitizer, &channel, MAX_IDENTIFIER_CHARS))
        .filter(|channel| !channel.is_empty())
        .collect();
    encode(
        ReadKind::SessionChannelsList.capability(),
        sanitizer.flags,
        ChannelsData { total, channels },
    )
}

#[derive(Serialize)]
struct ProtocolVersionData {
    major: u32,
    minor: u32,
}

#[derive(Serialize)]
struct SessionInfoData {
    resource: u32,
    comm_mode_basic: u32,
    max_cto: u32,
    max_dto: u32,
    protocol_version: Option<ProtocolVersionData>,
    transport_version: Option<ProtocolVersionData>,
}

#[derive(Serialize)]
struct SessionReportData {
    channel: String,
    linked: bool,
    capturing: bool,
    info: Option<SessionInfoData>,
}

fn render_session(report: p::SessionReport) -> Result<String, String> {
    let mut sanitizer = Sanitizer::default();
    let p::SessionReport {
        channel,
        linked,
        info,
        capturing,
    } = report;
    let channel = bounded_identifier(&mut sanitizer, &channel, MAX_IDENTIFIER_CHARS);
    let info = info.map(|info| {
        let p::ConnectInfo {
            resource,
            comm_mode_basic,
            max_cto,
            max_dto,
            protocol_version,
            transport_version,
        } = info;
        SessionInfoData {
            resource,
            comm_mode_basic,
            max_cto,
            max_dto,
            protocol_version: protocol_version.map(protocol_version_data),
            transport_version: transport_version.map(protocol_version_data),
        }
    });
    encode(
        ReadKind::SessionReport.capability(),
        sanitizer.flags,
        SessionReportData {
            channel,
            linked,
            capturing,
            info,
        },
    )
}

#[derive(Serialize)]
struct MemoryReadData {
    channel: String,
    address: String,
    len: u16,
    data_hex: String,
}

fn render_memory(reply: p::ReadResponse, address: u32, len: u16) -> Result<String, String> {
    if p::parse_memory_read_address(&reply.address) != Some(address) || reply.len != u32::from(len)
    {
        return Err(super::ERR_FAILED.to_owned());
    }
    let data_hex = memory_hex(&reply.data_hex, len)?;
    let mut sanitizer = Sanitizer::default();
    let channel = bounded_identifier(&mut sanitizer, &reply.channel, MAX_IDENTIFIER_CHARS);
    encode(
        (ReadKind::MemoryRead { address, len }).capability(),
        sanitizer.flags,
        MemoryReadData {
            channel,
            address: format!("0x{address:08x}"),
            len,
            data_hex,
        },
    )
}

fn protocol_version_data(version: p::ProtocolVersion) -> ProtocolVersionData {
    ProtocolVersionData {
        major: version.major,
        minor: version.minor,
    }
}

#[derive(Serialize)]
struct AuditItem {
    index: usize,
    at: String,
    symbol: String,
    changed: bool,
}

#[derive(Serialize)]
struct AuditData {
    total: usize,
    entries: Vec<AuditItem>,
}

fn render_audit(list: p::AuditList) -> Result<String, String> {
    let mut sanitizer = Sanitizer::default();
    let total = list.entries.len();
    let start = total.saturating_sub(MAX_AUDIT_ENTRIES);
    sanitizer.cap(total, MAX_AUDIT_ENTRIES);
    let entries = list
        .entries
        .into_iter()
        .enumerate()
        .skip(start)
        .take(MAX_AUDIT_ENTRIES)
        .map(|(index, entry)| {
            let p::AuditEntry {
                at,
                actor: _,
                symbol,
                address: _,
                before_hex,
                after_hex,
                mode: _,
            } = entry;
            AuditItem {
                index,
                at: bounded_timestamp(&mut sanitizer, &at),
                symbol: bounded_identifier(&mut sanitizer, &symbol, MAX_IDENTIFIER_CHARS),
                changed: hex_changed(&before_hex, &after_hex),
            }
        })
        .collect();
    encode(
        ReadKind::CalibrationAuditList.capability(),
        sanitizer.flags,
        AuditData { total, entries },
    )
}

#[derive(Serialize)]
struct CalibrationPageData {
    channel: String,
    page: u32,
}

fn render_page(reply: p::CalPageResponse) -> Result<String, String> {
    let mut sanitizer = Sanitizer::default();
    let p::CalPageResponse { channel, page } = reply;
    let channel = bounded_identifier(&mut sanitizer, &channel, MAX_IDENTIFIER_CHARS);
    encode(
        ReadKind::CalibrationPageGet.capability(),
        sanitizer.flags,
        CalibrationPageData { channel, page },
    )
}

#[derive(Serialize)]
struct AdapterSourceData {
    index: usize,
    source_id: String,
    active: bool,
    enumeration: &'static str,
    capabilities_total: usize,
    capabilities: Vec<&'static str>,
    channels_total: usize,
    channels: Vec<String>,
}

#[derive(Serialize)]
struct AdapterCapabilitiesData {
    config_revision: u32,
    connection_epoch: u64,
    versions_total: usize,
    versions: Vec<u32>,
    instance_present: bool,
    active_source: String,
    sources_total: usize,
    sources: Vec<AdapterSourceData>,
}

fn render_capabilities(capabilities: p::AdapterCapabilities) -> Result<String, String> {
    let mut sanitizer = Sanitizer::default();
    let p::AdapterCapabilities {
        instance_id,
        versions,
        config_revision,
        sources,
        active_source,
        connection_epoch,
    } = capabilities;
    let instance_present = !instance_id.is_empty();
    let versions_total = versions.len();
    sanitizer.cap(versions_total, MAX_ADAPTER_VERSIONS);
    let versions = versions.into_iter().take(MAX_ADAPTER_VERSIONS).collect();
    let sources_total = sources.len();
    sanitizer.cap(sources_total, MAX_ADAPTER_SOURCES);
    let sources = sources
        .into_iter()
        .take(MAX_ADAPTER_SOURCES)
        .enumerate()
        .map(|(index, source)| adapter_source(index, source, &mut sanitizer))
        .collect();
    let active_source = bounded_identifier(&mut sanitizer, &active_source, MAX_LABEL_CHARS);
    encode(
        ReadKind::AdapterCapabilities.capability(),
        sanitizer.flags,
        AdapterCapabilitiesData {
            config_revision,
            connection_epoch,
            versions_total,
            versions,
            instance_present,
            active_source,
            sources_total,
            sources,
        },
    )
}

fn adapter_source(
    index: usize,
    source: p::AdapterSource,
    sanitizer: &mut Sanitizer,
) -> AdapterSourceData {
    let p::AdapterSource {
        source_id,
        label: _,
        capabilities,
        active,
        enumeration,
        channels,
        diagnostic: _,
    } = source;
    let source_id = bounded_identifier(sanitizer, &source_id, MAX_LABEL_CHARS);
    let capabilities_total = capabilities.len();
    sanitizer.cap(capabilities_total, MAX_SOURCE_CAPABILITIES);
    let capabilities = capabilities
        .into_iter()
        .take(MAX_SOURCE_CAPABILITIES)
        .map(|capability| capability_label(&capability))
        .collect();
    let channels_total = channels.len();
    sanitizer.cap(channels_total, MAX_SOURCE_CHANNELS);
    let channels = channels
        .into_iter()
        .take(MAX_SOURCE_CHANNELS)
        .map(|channel| bounded_identifier(sanitizer, &channel, MAX_IDENTIFIER_CHARS))
        .filter(|channel| !channel.is_empty())
        .collect();
    AdapterSourceData {
        index,
        source_id,
        active,
        enumeration: enumeration_label(&enumeration),
        capabilities_total,
        capabilities,
        channels_total,
        channels,
    }
}

fn capability_label(raw: &str) -> &'static str {
    match raw.trim() {
        "enumerate" => "enumerate",
        "raw_receive" => "raw_receive",
        "raw_transmit" => "raw_transmit",
        "xcp_commands" => "xcp_commands",
        "dto_stream" => "dto_stream",
        "signal_values" => "signal_values",
        "write" => "write",
        _ => "unknown",
    }
}

fn enumeration_label(raw: &str) -> &'static str {
    match raw.trim() {
        "unsupported" => "unsupported",
        "empty" => "empty",
        "channels" => "channels",
        "failed" => "failed",
        _ => "unknown",
    }
}

#[derive(Serialize)]
struct LegacyConfigData {
    schema_version: u32,
    backend: &'static str,
    connection: &'static str,
    xcp_udp_headered: bool,
    dto_header: &'static str,
    tx_id: u32,
    rx_id: u32,
    daq_event: u32,
    address_extension: u32,
    daq_timestamp: bool,
}

fn render_config(config: p::EffectiveConfig) -> Result<String, String> {
    let connection = connection_kind(
        &config.channel,
        &config.replay,
        &config.xcp_udp,
        &config.socketcand,
        &config.socketcand_channel,
    );
    let data = LegacyConfigData {
        schema_version: config.schema_version,
        backend: backend_label(&config.backend),
        connection,
        xcp_udp_headered: config.xcp_udp_headered,
        dto_header: dto_header_label(&config.dto_header),
        tx_id: config.tx_id,
        rx_id: config.rx_id,
        daq_event: config.daq_event,
        address_extension: config.address_extension,
        daq_timestamp: config.daq_timestamp,
    };
    encode(
        ReadKind::ConfigurationRead.capability(),
        OutputFlags::default(),
        data,
    )
}

#[derive(Serialize)]
struct ConfigCheckData {
    valid: bool,
    change_class: &'static str,
    digest: String,
    origins_total: usize,
    notes_total: usize,
}

fn render_config_check(reply: p::ConfigCheck) -> Result<String, String> {
    // TOML 解析错误可能原样包含整行输入。只返回固定类别和计数。
    let mut sanitizer = Sanitizer::default();
    sanitizer.flags.redacted =
        !reply.message.is_empty() || !reply.origins.is_empty() || !reply.notes.is_empty();
    let data = ConfigCheckData {
        valid: reply.valid,
        change_class: config_check_change_class(&reply.change_class),
        digest: config_check_digest(&reply.digest, &mut sanitizer),
        origins_total: reply.origins.len(),
        notes_total: reply.notes.len(),
    };
    encode("adapter.config_check", sanitizer.flags, data)
}

fn config_check_change_class(raw: &str) -> &'static str {
    match raw.trim() {
        "unchanged" => "unchanged",
        "mapping" => "mapping",
        "reconnect" => "reconnect",
        _ => "unknown",
    }
}

fn config_check_digest(raw: &str, sanitizer: &mut Sanitizer) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if raw.len() == 64 && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return raw.to_owned();
    }
    sanitizer.flags.redacted = true;
    REDACTED.to_owned()
}

fn connection_kind(
    channel: &str,
    replay: &str,
    xcp_udp: &str,
    socketcand: &str,
    socketcand_channel: &str,
) -> &'static str {
    let mut count = 0usize;
    let mut kind: &'static str = "idle";
    for (present, candidate) in [
        (!channel.trim().is_empty(), "channel"),
        (!replay.trim().is_empty(), "replay"),
        (!xcp_udp.trim().is_empty(), "xcp_udp"),
        (
            !socketcand.trim().is_empty() || !socketcand_channel.trim().is_empty(),
            "socketcand",
        ),
    ] {
        if present {
            count += 1;
            kind = candidate;
        }
    }
    match count {
        0 => "idle",
        1 => kind,
        _ => "invalid",
    }
}

fn backend_label(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "socketcan" => "socketcan",
        "zlg" => "zlg",
        "udp" => "udp",
        "idle" => "idle",
        _ => "unknown",
    }
}

fn dto_header_label(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" => "none",
        "standard" => "standard",
        "xcplite" => "xcplite",
        _ => "unknown",
    }
}

#[derive(Serialize)]
struct AdapterFieldData {
    index: usize,
    can_id: u32,
    extended: bool,
    frame_len: u32,
    start_bit: u32,
    width: u32,
    endian: &'static str,
    signed: bool,
    scale: Option<f64>,
    offset: Option<f64>,
    has_mux: bool,
    mux_value: Option<i64>,
}

#[derive(Serialize)]
struct EffectiveAdapterConfigData {
    schema_version: u32,
    config_revision: u64,
    backend: &'static str,
    channel_present: bool,
    timeout_ms: Option<u32>,
    reconnect_attempts: u32,
    reconnect_delay_ms: u32,
    fields_total: usize,
    fields: Vec<AdapterFieldData>,
}

fn render_effective(config: p::EffectiveAdapterConfig) -> Result<String, String> {
    let p::EffectiveAdapterConfig {
        schema_version,
        toml: _,
        config_revision,
        digest: _,
        source_id: _,
        timeout_ms,
        reconnect_attempts,
        reconnect_delay_ms,
        fields,
        backend,
        channel,
    } = config;
    let mut sanitizer = Sanitizer::default();
    let fields_total = fields.len();
    sanitizer.cap(fields_total, MAX_CONFIG_FIELDS);
    let fields = fields
        .into_iter()
        .take(MAX_CONFIG_FIELDS)
        .enumerate()
        .map(|(index, field)| adapter_field(index, field))
        .collect();
    let data = EffectiveAdapterConfigData {
        schema_version,
        config_revision,
        backend: backend_label(&backend),
        channel_present: !channel.trim().is_empty(),
        timeout_ms,
        reconnect_attempts,
        reconnect_delay_ms,
        fields_total,
        fields,
    };
    encode(
        ReadKind::AdapterConfigEffective.capability(),
        sanitizer.flags,
        data,
    )
}

fn adapter_field(index: usize, field: p::AdapterField) -> AdapterFieldData {
    let p::AdapterField {
        id: _,
        can_id,
        extended,
        frame_len,
        start_bit,
        width,
        endian,
        signed,
        scale,
        offset,
        mux_id,
        mux_value,
    } = field;
    AdapterFieldData {
        index,
        can_id,
        extended,
        frame_len,
        start_bit,
        width,
        endian: endian_label(&endian),
        signed,
        scale: finite(scale),
        offset: finite(offset),
        has_mux: mux_id.is_some() || mux_value.is_some(),
        mux_value,
    }
}

fn endian_label(raw: &str) -> &'static str {
    match raw.trim() {
        "little" => "little",
        "big" => "big",
        _ => "unknown",
    }
}

fn finite(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

#[derive(Serialize)]
struct ConfigTransactionData {
    index: usize,
    kind: &'static str,
    outcome: &'static str,
    device_state: &'static str,
    open: bool,
    reviewed: bool,
    disconnect_required: bool,
}

#[derive(Serialize)]
struct ConfigTransactionsData {
    config_revision: u64,
    frozen: bool,
    transactions_total: usize,
    transactions: Vec<ConfigTransactionData>,
}

fn render_transactions(list: p::ConfigTransactionList) -> Result<String, String> {
    let p::ConfigTransactionList {
        transactions,
        config_revision,
        digest: _,
        frozen,
        frozen_reason: _,
    } = list;
    let mut sanitizer = Sanitizer::default();
    let total = transactions.len();
    let start = total.saturating_sub(MAX_CONFIG_TRANSACTIONS);
    sanitizer.cap(total, MAX_CONFIG_TRANSACTIONS);
    let transactions = transactions
        .into_iter()
        .enumerate()
        .skip(start)
        .take(MAX_CONFIG_TRANSACTIONS)
        .map(|(index, transaction)| {
            let p::ConfigTransaction {
                operation_id: _,
                actor: _,
                kind,
                outcome,
                device_state,
                snapshot: _,
                snapshot_digest: _,
                open,
                reviewed,
                disconnect_required,
            } = transaction;
            ConfigTransactionData {
                index,
                kind: transaction_kind(&kind),
                outcome: transaction_outcome(&outcome),
                device_state: device_state_label(&device_state),
                open,
                reviewed,
                disconnect_required,
            }
        })
        .collect();
    encode(
        ReadKind::AdapterConfigTransactions.capability(),
        sanitizer.flags,
        ConfigTransactionsData {
            config_revision,
            frozen,
            transactions_total: total,
            transactions,
        },
    )
}

fn transaction_kind(raw: &str) -> &'static str {
    match raw.trim() {
        "software" => "software",
        "device" => "device",
        _ => "unknown",
    }
}

fn transaction_outcome(raw: &str) -> &'static str {
    match raw.trim() {
        "" => "pending",
        "applied" => "applied",
        "restored" => "restored",
        "failed" => "failed",
        "unknown" => "unknown",
        "aborted" => "aborted",
        "expired_on_restart" => "expired_on_restart",
        _ => "unknown",
    }
}

fn device_state_label(raw: &str) -> &'static str {
    match raw.trim() {
        "" => "unspecified",
        "not_dispatched" => "not_dispatched",
        "confirmed" => "confirmed",
        "restored" => "restored",
        "unknown" => "unknown",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_json(result: Result<String, String>) -> serde_json::Value {
        serde_json::from_str(&result.expect("渲染结果")).expect("有效 JSON")
    }

    #[test]
    fn channels_are_bounded_and_redact_paths_tokens_and_addresses() {
        let mut channels = (0..(MAX_CHANNELS + 4))
            .map(|index| format!("vcan{index}"))
            .collect::<Vec<_>>();
        channels[0] = "/home/alice/vcan0 token=CHANNEL_SECRET".to_owned();
        channels[1] = "0x00001000".to_owned();
        channels[2] = "127.0.0.1:5555".to_owned();
        channels[3] = "operator@host".to_owned();
        let rendered = render_channels(p::ListChannelsResponse { channels });
        let raw = rendered.expect("通道列表");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["schema_version"], 1);
        assert_eq!(
            json["capability"],
            ReadKind::SessionChannelsList.capability()
        );
        assert_eq!(json["truncated"], true);
        assert_eq!(json["redacted"], true);
        assert_eq!(json["data"]["total"], MAX_CHANNELS + 4);
        assert_eq!(
            json["data"]["channels"].as_array().expect("通道").len(),
            MAX_CHANNELS
        );
        assert_eq!(json["data"]["channels"][0], REDACTED);
        assert_eq!(json["data"]["channels"][1], REDACTED);
        assert_eq!(json["data"]["channels"][2], REDACTED);
        assert_eq!(json["data"]["channels"][3], REDACTED);
        assert!(!raw.contains("alice"));
        assert!(!raw.contains("CHANNEL_SECRET"));
        assert!(!raw.contains("0x00001000"));
        assert!(!raw.contains("127.0.0.1"));
        assert!(!raw.contains("operator@"));
    }

    #[test]
    fn session_report_is_numeric_and_redacts_channel() {
        let rendered = render_session(p::SessionReport {
            channel: "/home/alice/ecu token=SESSION_SECRET".to_owned(),
            linked: true,
            info: Some(p::ConnectInfo {
                resource: 7,
                comm_mode_basic: 1,
                max_cto: 8,
                max_dto: 8,
                protocol_version: Some(p::ProtocolVersion { major: 1, minor: 2 }),
                transport_version: None,
            }),
            capturing: true,
        });
        let raw = rendered.expect("会话报告");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["capability"], ReadKind::SessionReport.capability());
        assert_eq!(json["data"]["channel"], REDACTED);
        assert_eq!(json["data"]["linked"], true);
        assert_eq!(json["data"]["capturing"], true);
        assert_eq!(json["data"]["info"]["resource"], 7);
        assert_eq!(json["data"]["info"]["max_cto"], 8);
        assert_eq!(json["data"]["info"]["protocol_version"]["major"], 1);
        assert_eq!(json["data"]["info"]["protocol_version"]["minor"], 2);
        assert!(json["data"]["info"]["transport_version"].is_null());
        assert!(!raw.contains("alice"));
        assert!(!raw.contains("SESSION_SECRET"));
    }

    #[test]
    fn audit_keeps_stable_indices_and_omits_actor_address_values_and_mode() {
        let mut entries = (0..(MAX_AUDIT_ENTRIES + 8))
            .map(|index| p::AuditEntry {
                at: "2026-12-31T00:00:00.000Z".to_owned(),
                actor: format!("actor-SECRET-{index}"),
                symbol: format!("cal.symbol{index}"),
                address: format!("0x{:08x}", 0x1000 + index as u32),
                before_hex: "aa bb".to_owned(),
                after_hex: if index % 2 == 0 {
                    "AA BB".to_owned()
                } else {
                    "cc dd".to_owned()
                },
                mode: "elf_only".to_owned(),
            })
            .collect::<Vec<_>>();
        entries[8].symbol = "0x00001000".to_owned();
        let last = entries.len() - 1;
        entries[last].at = "/home/alice/audit token=TIME_SECRET".to_owned();

        let rendered = render_audit(p::AuditList { entries });
        let raw = rendered.expect("审计列表");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["truncated"], true);
        assert_eq!(json["redacted"], true);
        assert_eq!(json["data"]["total"], MAX_AUDIT_ENTRIES + 8);
        let items = json["data"]["entries"].as_array().expect("审计项");
        assert_eq!(items.len(), MAX_AUDIT_ENTRIES);
        assert_eq!(items[0]["index"], 8);
        assert_eq!(items[0]["symbol"], REDACTED);
        assert_eq!(items[0]["changed"], false);
        assert_eq!(items[0]["at"], "2026-12-31T00:00:00.000Z");
        assert_eq!(items[31]["index"], 39);
        assert_eq!(items[31]["changed"], true);
        assert_eq!(items[31]["at"], "");
        assert_eq!(
            items[0].as_object().expect("审计字段").len(),
            4,
            "审计只包含稳定索引、时间、符号与变化标记"
        );
        assert!(!raw.contains("actor-SECRET"));
        assert!(!raw.contains("0x000010"));
        assert!(!raw.contains("aa bb"));
        assert!(!raw.contains("cc dd"));
        assert!(!raw.contains("elf_only"));
        assert!(!raw.contains("alice"));
        assert!(!raw.contains("TIME_SECRET"));
    }

    #[test]
    fn calibration_page_keeps_page_and_sanitizes_channel() {
        let rendered = render_page(p::CalPageResponse {
            channel: "/dev/vcan0 token=PAGE_SECRET".to_owned(),
            page: 3,
        });
        let raw = rendered.expect("标定页");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(
            json["capability"],
            ReadKind::CalibrationPageGet.capability()
        );
        assert_eq!(json["data"]["channel"], REDACTED);
        assert_eq!(json["data"]["page"], 3);
        assert_eq!(json["data"].as_object().expect("标定页字段").len(), 2);
        assert!(!raw.contains("/dev/"));
        assert!(!raw.contains("PAGE_SECRET"));
    }

    #[test]
    fn adapter_capabilities_drop_free_text_and_bound_nested_lists() {
        let versions = (0..(MAX_ADAPTER_VERSIONS + 4) as u32).collect::<Vec<_>>();
        let sources = (0..(MAX_ADAPTER_SOURCES + 2))
            .map(|index| {
                let mut capabilities = (0..(MAX_SOURCE_CAPABILITIES + 2))
                    .map(|_| "enumerate".to_owned())
                    .collect::<Vec<_>>();
                capabilities[0] = "dto_stream".to_owned();
                capabilities[1] = "CAPABILITY_SECRET".to_owned();
                let mut channels = (0..(MAX_SOURCE_CHANNELS + 2))
                    .map(|channel| format!("can{channel}"))
                    .collect::<Vec<_>>();
                channels[0] = "vcan0".to_owned();
                channels[1] = "/home/alice/source token=CHANNEL_SECRET".to_owned();
                channels[2] = "0x00001000".to_owned();
                p::AdapterSource {
                    source_id: format!("source-{index}"),
                    label: "LABEL_SECRET free text".to_owned(),
                    capabilities,
                    active: index == 0,
                    enumeration: if index == 0 {
                        "channels".to_owned()
                    } else {
                        "ENUM_SECRET".to_owned()
                    },
                    channels,
                    diagnostic: "/home/alice/diagnostic DIAG_SECRET".to_owned(),
                }
            })
            .collect::<Vec<_>>();
        let rendered = render_capabilities(p::AdapterCapabilities {
            instance_id: "INSTANCE_SECRET".to_owned(),
            versions,
            config_revision: 5,
            sources,
            active_source: "source-0".to_owned(),
            connection_epoch: 9,
        });
        let raw = rendered.expect("适配能力");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["truncated"], true);
        assert_eq!(json["redacted"], true);
        assert_eq!(
            json["capability"],
            ReadKind::AdapterCapabilities.capability()
        );
        assert_eq!(json["data"]["config_revision"], 5);
        assert_eq!(json["data"]["connection_epoch"], 9);
        assert_eq!(json["data"]["instance_present"], true);
        assert_eq!(json["data"]["versions_total"], MAX_ADAPTER_VERSIONS + 4);
        assert_eq!(
            json["data"]["versions"].as_array().expect("版本").len(),
            MAX_ADAPTER_VERSIONS
        );
        assert_eq!(json["data"]["sources_total"], MAX_ADAPTER_SOURCES + 2);
        let items = json["data"]["sources"].as_array().expect("来源");
        assert_eq!(items.len(), MAX_ADAPTER_SOURCES);
        assert_eq!(items[0]["enumeration"], "channels");
        assert_eq!(items[0]["capabilities"][0], "dto_stream");
        assert_eq!(items[0]["capabilities"][1], "unknown");
        assert_eq!(items[0]["channels"][0], "vcan0");
        assert_eq!(items[0]["channels"][1], REDACTED);
        assert_eq!(items[0]["channels"][2], REDACTED);
        assert_eq!(items[1]["enumeration"], "unknown");
        assert!(items[0].get("label").is_none());
        assert!(items[0].get("diagnostic").is_none());
        assert!(json["data"].get("instance_id").is_none());
        assert!(!raw.contains("SECRET"));
        assert!(!raw.contains("alice"));
        assert!(!raw.contains("0x00001000"));
    }

    #[test]
    fn legacy_configuration_emits_only_whitelisted_numbers_and_enums() {
        let rendered = render_config(p::EffectiveConfig {
            schema_version: 2,
            backend: "BACKEND_SECRET".to_owned(),
            channel: "/home/alice/channel SECRET".to_owned(),
            replay: "C:\\Users\\alice\\replay SECRET".to_owned(),
            xcp_udp: "127.0.0.1:5555 SECRET".to_owned(),
            xcp_udp_headered: true,
            dto_header: "DTO_SECRET".to_owned(),
            socketcand: "host:1234 SECRET".to_owned(),
            socketcand_channel: "CAN_SECRET".to_owned(),
            tx_id: 0x600,
            rx_id: 0x601,
            daq_event: 2,
            address_extension: 1,
            daq_timestamp: true,
        });
        let raw = rendered.expect("旧配置");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["capability"], ReadKind::ConfigurationRead.capability());
        assert_eq!(json["data"]["backend"], "unknown");
        assert_eq!(json["data"]["connection"], "invalid");
        assert_eq!(json["data"]["dto_header"], "unknown");
        assert_eq!(json["data"]["tx_id"], 0x600);
        assert_eq!(json["data"]["rx_id"], 0x601);
        assert_eq!(json["data"]["daq_event"], 2);
        assert_eq!(json["data"]["address_extension"], 1);
        assert_eq!(json["data"].as_object().expect("配置字段").len(), 10);
        assert!(!raw.contains("SECRET"));
        assert!(!raw.contains("alice"));
        assert!(!raw.contains("127.0.0.1"));

        let normal = parse_json(render_config(p::EffectiveConfig {
            schema_version: 2,
            backend: "udp".to_owned(),
            xcp_udp: "127.0.0.1:5555".to_owned(),
            xcp_udp_headered: true,
            dto_header: "xcplite".to_owned(),
            ..Default::default()
        }));
        assert_eq!(normal["data"]["backend"], "udp");
        assert_eq!(normal["data"]["connection"], "xcp_udp");
        assert_eq!(normal["data"]["dto_header"], "xcplite");
    }

    #[test]
    fn effective_adapter_config_omits_documents_identifiers_and_field_names() {
        let mut fields = vec![
            p::AdapterField {
                id: "FIELD_SECRET".to_owned(),
                can_id: 0x123,
                extended: true,
                frame_len: 8,
                start_bit: 3,
                width: 16,
                endian: "big".to_owned(),
                signed: true,
                scale: f64::INFINITY,
                offset: -1.5,
                mux_id: Some("MUX_SECRET".to_owned()),
                mux_value: Some(7),
            },
            p::AdapterField {
                id: "FIELD_SECRET_2".to_owned(),
                can_id: 0x124,
                extended: false,
                frame_len: 8,
                start_bit: 0,
                width: 8,
                endian: "ENDIAN_SECRET".to_owned(),
                signed: false,
                scale: 0.25,
                offset: 0.0,
                mux_id: Some("MUX_SECRET_2".to_owned()),
                mux_value: None,
            },
        ];
        for index in 2..(MAX_CONFIG_FIELDS + 4) {
            fields.push(p::AdapterField {
                id: format!("field-{index}"),
                can_id: index as u32,
                extended: false,
                frame_len: 8,
                start_bit: 0,
                width: 8,
                endian: "little".to_owned(),
                signed: false,
                scale: 1.0,
                offset: 0.0,
                mux_id: None,
                mux_value: None,
            });
        }
        let rendered = render_effective(p::EffectiveAdapterConfig {
            schema_version: 2,
            toml: "TOML_SECRET /home/alice/secret".to_owned(),
            config_revision: 9,
            digest: "DIGEST_SECRET".to_owned(),
            source_id: "SOURCE_SECRET".to_owned(),
            timeout_ms: Some(250),
            reconnect_attempts: 3,
            reconnect_delay_ms: 500,
            fields,
            backend: "zlg".to_owned(),
            channel: "CHANNEL_SECRET".to_owned(),
        });
        let raw = rendered.expect("有效配置");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["truncated"], true);
        assert_eq!(
            json["capability"],
            ReadKind::AdapterConfigEffective.capability()
        );
        assert_eq!(json["data"]["schema_version"], 2);
        assert_eq!(json["data"]["config_revision"], 9);
        assert_eq!(json["data"]["backend"], "zlg");
        assert_eq!(json["data"]["channel_present"], true);
        assert_eq!(json["data"]["timeout_ms"], 250);
        assert_eq!(json["data"]["reconnect_attempts"], 3);
        assert_eq!(json["data"]["reconnect_delay_ms"], 500);
        assert_eq!(json["data"]["fields_total"], MAX_CONFIG_FIELDS + 4);
        let items = json["data"]["fields"].as_array().expect("字段映射");
        assert_eq!(items.len(), MAX_CONFIG_FIELDS);
        assert_eq!(items[0]["index"], 0);
        assert_eq!(items[0]["can_id"], 0x123);
        assert_eq!(items[0]["endian"], "big");
        assert!(items[0]["scale"].is_null());
        assert_eq!(items[0]["offset"], -1.5);
        assert_eq!(items[0]["has_mux"], true);
        assert_eq!(items[0]["mux_value"], 7);
        assert_eq!(items[1]["endian"], "unknown");
        assert_eq!(items[1]["has_mux"], true);
        assert!(items[1]["mux_value"].is_null());
        assert!(items[0].get("id").is_none());
        assert!(items[0].get("mux_id").is_none());
        for key in ["toml", "digest", "source_id", "channel"] {
            assert!(json["data"].get(key).is_none(), "不应输出 {key}");
        }
        assert!(!raw.contains("SECRET"));
        assert!(!raw.contains("alice"));
    }

    #[test]
    fn config_transactions_emit_enums_and_omit_actors_snapshots_and_operations() {
        let transactions = (0..(MAX_CONFIG_TRANSACTIONS + 8))
            .map(|index| {
                let (kind, outcome, device_state, open, reviewed, disconnect_required) =
                    match index % 4 {
                        0 => ("software", "applied", "confirmed", false, true, false),
                        1 => ("device", "", "", true, false, true),
                        2 => (
                            "TRANSACTION_SECRET",
                            "OUTCOME_SECRET",
                            "STATE_SECRET",
                            false,
                            false,
                            false,
                        ),
                        _ => ("device", "unknown", "unknown", false, false, false),
                    };
                p::ConfigTransaction {
                    operation_id: format!("OPERATION_SECRET-{index}"),
                    actor: format!("ACTOR_SECRET-{index}"),
                    kind: kind.to_owned(),
                    outcome: outcome.to_owned(),
                    device_state: device_state.to_owned(),
                    snapshot: format!("/home/alice/SNAPSHOT_SECRET-{index}"),
                    snapshot_digest: format!("SNAPSHOT_DIGEST_SECRET-{index}"),
                    open,
                    reviewed,
                    disconnect_required,
                }
            })
            .collect();
        let rendered = render_transactions(p::ConfigTransactionList {
            transactions,
            config_revision: 11,
            digest: "LIST_DIGEST_SECRET".to_owned(),
            frozen: true,
            frozen_reason: "FROZEN_REASON_SECRET /home/alice/reason".to_owned(),
        });
        let raw = rendered.expect("配置事务");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["truncated"], true);
        assert_eq!(
            json["capability"],
            ReadKind::AdapterConfigTransactions.capability()
        );
        assert_eq!(json["data"]["config_revision"], 11);
        assert_eq!(json["data"]["frozen"], true);
        assert_eq!(
            json["data"]["transactions_total"],
            MAX_CONFIG_TRANSACTIONS + 8
        );
        let items = json["data"]["transactions"].as_array().expect("配置事务");
        assert_eq!(items.len(), MAX_CONFIG_TRANSACTIONS);
        assert_eq!(items[0]["index"], 8);
        assert_eq!(items[0]["kind"], "software");
        assert_eq!(items[0]["outcome"], "applied");
        assert_eq!(items[0]["device_state"], "confirmed");
        assert_eq!(items[1]["index"], 9);
        assert_eq!(items[1]["kind"], "device");
        assert_eq!(items[1]["outcome"], "pending");
        assert_eq!(items[1]["device_state"], "unspecified");
        assert_eq!(items[1]["open"], true);
        assert_eq!(items[2]["kind"], "unknown");
        assert_eq!(items[2]["outcome"], "unknown");
        assert_eq!(items[2]["device_state"], "unknown");
        assert_eq!(items[0].as_object().expect("事务字段").len(), 7);
        for key in [
            "digest",
            "frozen_reason",
            "operation_id",
            "actor",
            "snapshot",
            "snapshot_digest",
        ] {
            assert!(items[0].get(key).is_none(), "不应输出 {key}");
            assert!(json["data"].get(key).is_none(), "不应输出 {key}");
        }
        assert!(!raw.contains("SECRET"));
        assert!(!raw.contains("alice"));
    }

    #[test]
    fn config_check_render_is_whitelisted_bounded_and_redacted() {
        let raw = render_config_check(p::ConfigCheck {
            valid: false,
            message: "invalid field PRIVATE_NAME".to_owned(),
            change_class: "PRIVATE_NAME".to_owned(),
            digest: "ab".repeat(32),
            origins: vec!["PRIVATE_NAME".into()],
            notes: vec!["PRIVATE_NAME".into()],
        })
        .expect("配置校验");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["capability"], "adapter.config_check");
        assert_eq!(json["redacted"], true);
        assert_eq!(json["data"]["valid"], false);
        assert_eq!(json["data"]["change_class"], "unknown");
        assert_eq!(json["data"]["digest"], "ab".repeat(32));
        assert_eq!(json["data"]["origins_total"], 1);
        assert_eq!(json["data"]["notes_total"], 1);
        assert_eq!(json["data"].as_object().expect("数据字段").len(), 5);
        assert!(!raw.contains("PRIVATE_NAME"));
        let bad_digest = render_config_check(p::ConfigCheck {
            valid: true,
            message: String::new(),
            change_class: "mapping".to_owned(),
            digest: "/home/alice/digest token=DIGEST_SECRET".to_owned(),
            origins: Vec::new(),
            notes: Vec::new(),
        })
        .expect("摘要校验");
        let json: serde_json::Value = serde_json::from_str(&bad_digest).expect("有效 JSON");
        assert_eq!(json["redacted"], true);
        assert_eq!(json["data"]["digest"], REDACTED);
        assert_eq!(json["data"]["change_class"], "mapping");
        assert!(!bad_digest.contains("DIGEST_SECRET"));
        assert!(!bad_digest.contains("alice"));
    }

    #[test]
    fn memory_read_render_normalizes_bounds_and_rejects_mismatch() {
        let reply = |address: &str, len: u32, data_hex: &str| p::ReadResponse {
            channel: "vcan0".to_owned(),
            address: address.to_owned(),
            len,
            data_hex: data_hex.to_owned(),
        };
        let raw =
            render_memory(reply("0X00001000", 4, "00 aA FF 7f"), 0x1000, 4).expect("内存读取");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["capability"], "memory.read");
        assert_eq!(json["truncated"], false);
        assert_eq!(json["redacted"], false);
        assert_eq!(
            json["data"],
            serde_json::json!({
                "channel": "vcan0",
                "address": "0x00001000",
                "len": 4,
                "data_hex": "00aaff7f"
            })
        );

        for (address, len, data_hex) in [
            ("0x00002000", 4, "00 aa ff 7f"),
            ("0x00001000", 3, "00 aa ff 7f"),
            ("0x00001000", 4, "00 aa zz 7f"),
            ("0x00001000", 4, "00 aa ff"),
            ("0x00001000", 4, "00 aa ff 7f 00"),
        ] {
            assert_eq!(
                render_memory(reply(address, len, data_hex), 0x1000, 4),
                Err(crate::assist_read::ERR_FAILED.to_owned())
            );
        }

        let raw = render_memory(
            p::ReadResponse {
                channel: "/home/alice/can token=MEM_SECRET".into(),
                ..reply("0x1000", 4, "00 aa ff 7f")
            },
            0x1000,
            4,
        )
        .expect("脱敏通道");
        let json: serde_json::Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["redacted"], true);
        assert_eq!(json["data"]["channel"], REDACTED);
        assert_eq!(json["data"].as_object().expect("内存字段").len(), 4);
        assert!(!raw.contains("alice"));
        assert!(!raw.contains("MEM_SECRET"));
    }
}
