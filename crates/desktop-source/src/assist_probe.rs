//! P10.14 协作查询执行：适配配置探测、导出与通道探测。
//!
//! 三个入口都只连接固定回环地址 `127.0.0.1:{port}`，分别调用原生的
//! `AdapterConfig/Probe`、`AdapterConfig/Export` 与 `Session/ProbeChannel`。
//! 不申请写权、不发送 `Unlock`，也不把 gRPC 状态或服务端自由文本回显给调用方。
//!
//! 成功结果统一使用带 `schema_version`、`capability`、`truncated`、`redacted`
//! 和受限 `data` 的 JSON 信封。输入与输出均受固定大小限制；超出上限时返回固定
//! 错误码，不截断为不可读的配置或原始文本。

use crate::assist_read::{
    ERR_ARGUMENT, ERR_FAILED, ERR_TIMEOUT, ERR_TOO_LARGE, connect_loopback, map_status,
};
use openape_assembly::config::BootConfig;
use openape_proto as p;
use serde::Serialize;
use std::time::Duration;

/// 协作查询结果信封版本。
pub const SCHEMA_VERSION: u32 = 1;
/// 适配配置探测在能力清单中的稳定标识。
pub const CONFIG_PROBE_CAPABILITY: &str = "adapter.config_probe";
/// 适配配置导出在能力清单中的稳定标识。
pub const CONFIG_EXPORT_CAPABILITY: &str = "adapter.config_export";
/// 通道探测在能力清单中的稳定标识。
pub const CHANNEL_PROBE_CAPABILITY: &str = "session.channel.probe";
/// 通道输入的最大 ASCII 字节数。
pub const CHANNEL_MAX_BYTES: usize = 64;

const OVERALL_TIMEOUT: Duration = Duration::from_secs(7);

const MAX_RPC_MESSAGE_BYTES: usize = 2 << 20;
const MAX_RESULT_BYTES: usize = 480 * 1024;
const MAX_EXPORTED_CONFIG_BYTES: usize = p::CONFIG_CHECK_MAX_CHARS;
const REDACTED: &str = "[redacted]";

const TOP_LEVEL_KEYS: &[&str] = &[
    "schema_version",
    "channel",
    "replay",
    "xcp_udp",
    "xcp_udp_headered",
    "xcp_udp_global_ctr",
    "dto_header",
    "socketcand",
    "socketcand_channel",
    "tx_id",
    "rx_id",
    "daq_event",
    "address_extension",
    "daq_timestamp",
    "adapter",
];
const ADAPTER_KEYS: &[&str] = &[
    "source_id",
    "timeout_ms",
    "reconnect_attempts",
    "reconnect_delay_ms",
    "fields",
];
const FIELD_KEYS: &[&str] = &[
    "id",
    "can_id",
    "extended",
    "frame_len",
    "start_bit",
    "width",
    "endian",
    "signed",
    "scale",
    "offset",
    "mux_id",
    "mux_value",
];

/// 在人工批准后探测一份内联适配配置。
///
/// `port` 只能是当前回环 daemon 的端口，零端口会被拒绝。`toml` 必须满足
/// [`openape_proto::validate_config_check_input`] 的限制：非空、最多
/// [`openape_proto::CONFIG_CHECK_MAX_CHARS`] 个 Unicode 字符且 UTF-8 字节数
/// 同样不超过该上限，控制字符仅允许换行、回车和制表符。返回值不包含服务端
/// `message` 或其他自由文本，错误只返回固定的 `MCP_READ_*` 码。
pub async fn probe_config(port: u16, toml: &str) -> Result<String, String> {
    if port == 0 || p::validate_config_check_input(toml).is_err() {
        return Err(ERR_ARGUMENT.to_owned());
    }
    tokio::time::timeout(OVERALL_TIMEOUT, probe_config_inner(port, toml))
        .await
        .map_err(|_| ERR_TIMEOUT.to_owned())?
}

/// 在人工批准后导出当前有效适配配置。
///
/// 服务端返回的 TOML 必须不超过
/// [`openape_proto::CONFIG_CHECK_MAX_CHARS`] 个字符和 UTF-8 字节，且必须能重建为
/// 有效的 v2 配置。输出只保留 v2 白名单字段，未知顶层字段、敏感字段和注释不会
/// 进入结果；合法的连接、适配和字段映射值会原样保留，使结果可再次读取使用。
pub async fn export_config(port: u16) -> Result<String, String> {
    if port == 0 {
        return Err(ERR_ARGUMENT.to_owned());
    }
    tokio::time::timeout(OVERALL_TIMEOUT, export_config_inner(port))
        .await
        .map_err(|_| ERR_TIMEOUT.to_owned())?
}

/// 在人工批准后探测一个已知 CAN 通道。
///
/// `channel` 必须为 1～[`CHANNEL_MAX_BYTES`] 个 ASCII 字节，只允许字母、数字、
/// 下划线、连字符、点和冒号，因此不会接受 URL、路径、空白或凭据样式文本。
/// 返回的通道与后端同样经过固定白名单归一，错误不回显输入或 gRPC 状态消息。
pub async fn probe_channel(port: u16, channel: &str) -> Result<String, String> {
    if port == 0 || !valid_channel(channel) {
        return Err(ERR_ARGUMENT.to_owned());
    }
    tokio::time::timeout(OVERALL_TIMEOUT, probe_channel_inner(port, channel))
        .await
        .map_err(|_| ERR_TIMEOUT.to_owned())?
}

async fn probe_config_inner(port: u16, toml: &str) -> Result<String, String> {
    let channel = connect_loopback(port).await?;
    let mut client = p::adapter_config_client::AdapterConfigClient::new(channel)
        .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
    let reply = client
        .probe(p::ConfigDocument {
            toml: toml.to_owned(),
        })
        .await
        .map_err(map_status)?
        .into_inner();
    render_config_probe(reply)
}

async fn export_config_inner(port: u16) -> Result<String, String> {
    let channel = connect_loopback(port).await?;
    let mut client = p::adapter_config_client::AdapterConfigClient::new(channel)
        .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
    let reply = client
        .export(p::Empty {})
        .await
        .map_err(map_status)?
        .into_inner();
    render_config_export(reply)
}

async fn probe_channel_inner(port: u16, channel: &str) -> Result<String, String> {
    let grpc_channel = connect_loopback(port).await?;
    let mut client = p::session_client::SessionClient::new(grpc_channel)
        .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
    let reply = client
        .probe_channel(p::ProbeChannelRequest {
            channel: channel.to_owned(),
        })
        .await
        .map_err(map_status)?
        .into_inner();
    render_channel_probe(reply)
}

#[derive(Serialize)]
struct Envelope<T> {
    schema_version: u32,
    capability: &'static str,
    truncated: bool,
    redacted: bool,
    data: T,
}

fn encode<T: Serialize>(
    capability: &'static str,
    redacted: bool,
    data: T,
) -> Result<String, String> {
    let result = serde_json::to_string(&Envelope {
        schema_version: SCHEMA_VERSION,
        capability,
        truncated: false,
        redacted,
        data,
    })
    .map_err(|_| ERR_FAILED.to_owned())?;
    if result.len() > MAX_RESULT_BYTES {
        return Err(ERR_TOO_LARGE.to_owned());
    }
    Ok(result)
}

#[derive(Serialize)]
struct ConfigProbeData {
    ok: bool,
    outcome: &'static str,
    channel: String,
    backend: &'static str,
    elapsed_ms: u64,
    device_lock: &'static str,
}

fn render_config_probe(reply: p::ConfigProbe) -> Result<String, String> {
    let p::ConfigProbe {
        ok,
        message,
        channel,
        backend,
        elapsed_ms,
        device_lock,
    } = reply;
    let mut redacted = !message.is_empty();
    let channel = optional_channel(&channel, &mut redacted);
    let backend = backend_label(&backend, &mut redacted);
    let device_lock = device_lock_label(&device_lock, &mut redacted);
    let outcome = if ok {
        "available"
    } else if device_lock == "busy" {
        "busy"
    } else {
        "unavailable"
    };
    encode(
        CONFIG_PROBE_CAPABILITY,
        redacted,
        ConfigProbeData {
            ok,
            outcome,
            channel,
            backend,
            elapsed_ms,
            device_lock,
        },
    )
}

#[derive(Serialize)]
struct ChannelCapabilitiesData {
    classic_can: bool,
    can_fd: bool,
    hardware_timestamp: bool,
}

#[derive(Serialize)]
struct ChannelProbeData {
    channel: String,
    backend: &'static str,
    capabilities: Option<ChannelCapabilitiesData>,
}

fn render_channel_probe(reply: p::ChannelProbe) -> Result<String, String> {
    let p::ChannelProbe {
        channel,
        backend,
        capabilities,
    } = reply;
    let mut redacted = false;
    let channel = required_channel(&channel, &mut redacted);
    let backend = backend_label(&backend, &mut redacted);
    let capabilities = capabilities.map(|capabilities| ChannelCapabilitiesData {
        classic_can: capabilities.classic_can,
        can_fd: capabilities.can_fd,
        hardware_timestamp: capabilities.hardware_timestamp,
    });
    encode(
        CHANNEL_PROBE_CAPABILITY,
        redacted,
        ChannelProbeData {
            channel,
            backend,
            capabilities,
        },
    )
}

#[derive(Serialize)]
struct ConfigExportData {
    config_schema_version: u32,
    bytes: usize,
    toml: String,
}

fn render_config_export(reply: p::ConfigDocument) -> Result<String, String> {
    let (toml, redacted) = sanitize_exported_config(&reply.toml)?;
    let bytes = toml.len();
    encode(
        CONFIG_EXPORT_CAPABILITY,
        redacted,
        ConfigExportData {
            config_schema_version: 2,
            bytes,
            toml,
        },
    )
}

fn sanitize_exported_config(raw: &str) -> Result<(String, bool), String> {
    if raw.is_empty() {
        return Err(ERR_FAILED.to_owned());
    }
    if raw.len() > MAX_EXPORTED_CONFIG_BYTES {
        return Err(ERR_TOO_LARGE.to_owned());
    }
    let mut table: toml::Table = toml::from_str(raw).map_err(|_| ERR_FAILED.to_owned())?;
    let mut redacted = filter_keys(&mut table, TOP_LEVEL_KEYS);
    if let Some(adapter) = table.get_mut("adapter") {
        let adapter = adapter
            .as_table_mut()
            .ok_or_else(|| ERR_FAILED.to_owned())?;
        redacted |= filter_keys(adapter, ADAPTER_KEYS);
        if let Some(fields) = adapter.get_mut("fields") {
            let fields = fields.as_array_mut().ok_or_else(|| ERR_FAILED.to_owned())?;
            for field in fields {
                let field = field.as_table_mut().ok_or_else(|| ERR_FAILED.to_owned())?;
                redacted |= filter_keys(field, FIELD_KEYS);
            }
        }
    }
    if table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        != Some(2)
    {
        return Err(ERR_FAILED.to_owned());
    }
    let filtered = toml::to_string(&table).map_err(|_| ERR_FAILED.to_owned())?;
    let config = BootConfig::from_toml(&filtered).map_err(|_| ERR_FAILED.to_owned())?;
    let toml = config.to_toml();
    if toml.len() > MAX_EXPORTED_CONFIG_BYTES {
        return Err(ERR_TOO_LARGE.to_owned());
    }
    if BootConfig::from_toml(&toml).is_err() {
        return Err(ERR_FAILED.to_owned());
    }
    Ok((toml, redacted))
}

fn filter_keys(table: &mut toml::Table, allowed: &[&str]) -> bool {
    let original = std::mem::take(table);
    let mut kept = toml::Table::new();
    let mut dropped = false;
    for (key, value) in original {
        if allowed.contains(&key.as_str()) {
            kept.insert(key, value);
        } else {
            dropped = true;
        }
    }
    *table = kept;
    dropped
}

fn valid_channel(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= CHANNEL_MAX_BYTES
        && raw != "."
        && raw != ".."
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
}

fn optional_channel(raw: &str, redacted: &mut bool) -> String {
    if raw.is_empty() {
        String::new()
    } else {
        required_channel(raw, redacted)
    }
}

fn required_channel(raw: &str, redacted: &mut bool) -> String {
    if valid_channel(raw) {
        raw.to_owned()
    } else {
        *redacted = true;
        REDACTED.to_owned()
    }
}

fn backend_label(raw: &str, redacted: &mut bool) -> &'static str {
    let raw = raw.trim();
    if raw.is_empty() {
        return "unknown";
    }
    for label in ["socketcan", "zlg", "udp", "socketcand", "replay"] {
        if raw.eq_ignore_ascii_case(label) {
            return label;
        }
    }
    *redacted = true;
    "unknown"
}

fn device_lock_label(raw: &str, redacted: &mut bool) -> &'static str {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("released") {
        "released"
    } else if raw.eq_ignore_ascii_case("busy") {
        "busy"
    } else {
        if !raw.is_empty() {
            *redacted = true;
        }
        "unknown"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assist_read::{ERR_REJECTED, ERR_UNAVAILABLE};
    use serde_json::Value;

    const VALID_EXPORT: &str = r#"# TOPSECRET_COMMENT
schema_version = 2
channel = "vcan0"
tx_id = 0x600
rx_id = 0x601
password = "TOPSECRET_PASSWORD"

[adapter]
source_id = "adapter-a"
timeout_ms = 120
reconnect_attempts = 3
reconnect_delay_ms = 50
api_key = "TOPSECRET_API_KEY"

[[adapter.fields]]
id = "rpm"
can_id = 0x123
extended = false
frame_len = 8
start_bit = 0
width = 16
endian = "little"
signed = false
scale = 0.5
offset = -10.0
authorization = "TOPSECRET_AUTHORIZATION"

[secrets]
token = "TOPSECRET_TOKEN"
"#;

    fn parse_json(result: Result<String, String>) -> Value {
        serde_json::from_str(&result.expect("渲染结果")).expect("有效 JSON")
    }

    #[test]
    fn capability_ids_and_schema_are_fixed() {
        assert_eq!(SCHEMA_VERSION, 1);
        assert_eq!(CONFIG_PROBE_CAPABILITY, "adapter.config_probe");
        assert_eq!(CONFIG_EXPORT_CAPABILITY, "adapter.config_export");
        assert_eq!(CHANNEL_PROBE_CAPABILITY, "session.channel.probe");
    }

    #[test]
    fn config_probe_json_is_whitelisted_and_never_echoes_message() {
        let raw = render_config_probe(p::ConfigProbe {
            ok: false,
            message: "invalid value /home/alice/secret token=TOPSECRET".to_owned(),
            channel: "vcan0".to_owned(),
            backend: "socketcan".to_owned(),
            elapsed_ms: 17,
            device_lock: "busy".to_owned(),
        })
        .expect("配置探测结果");
        let json = parse_json(Ok(raw.clone()));
        assert_eq!(json["schema_version"], SCHEMA_VERSION);
        assert_eq!(json["capability"], CONFIG_PROBE_CAPABILITY);
        assert_eq!(json["truncated"], false);
        assert_eq!(json["redacted"], true);
        assert_eq!(json["data"]["ok"], false);
        assert_eq!(json["data"]["outcome"], "busy");
        assert_eq!(json["data"]["channel"], "vcan0");
        assert_eq!(json["data"]["backend"], "socketcan");
        assert_eq!(json["data"]["elapsed_ms"], 17);
        assert_eq!(json["data"]["device_lock"], "busy");
        assert_eq!(json["data"].as_object().expect("对象").len(), 6);
        assert!(json["data"].get("message").is_none());
        assert!(!raw.contains("TOPSECRET"));
        assert!(!raw.contains("alice"));
    }

    #[test]
    fn config_probe_redacts_untrusted_channel_backend_and_lock() {
        let raw = render_config_probe(p::ConfigProbe {
            ok: false,
            message: String::new(),
            channel: "/home/alice/can0 token=CHANNEL_SECRET".to_owned(),
            backend: "vendor-secret".to_owned(),
            elapsed_ms: 0,
            device_lock: "LOCK_SECRET".to_owned(),
        })
        .expect("配置探测结果");
        let json = parse_json(Ok(raw.clone()));
        assert_eq!(json["redacted"], true);
        assert_eq!(json["data"]["channel"], REDACTED);
        assert_eq!(json["data"]["backend"], "unknown");
        assert_eq!(json["data"]["device_lock"], "unknown");
        assert!(!raw.contains("SECRET"));
        assert!(!raw.contains("alice"));
    }

    #[test]
    fn channel_probe_json_is_versioned_bounded_and_whitelisted() {
        let raw = render_channel_probe(p::ChannelProbe {
            channel: "vcan0".to_owned(),
            backend: "socketcan".to_owned(),
            capabilities: Some(p::BusCapabilities {
                classic_can: true,
                can_fd: true,
                hardware_timestamp: false,
            }),
        })
        .expect("通道探测结果");
        let json = parse_json(Ok(raw.clone()));
        assert_eq!(json["schema_version"], SCHEMA_VERSION);
        assert_eq!(json["capability"], CHANNEL_PROBE_CAPABILITY);
        assert_eq!(json["truncated"], false);
        assert_eq!(json["redacted"], false);
        assert_eq!(json["data"]["channel"], "vcan0");
        assert_eq!(json["data"]["backend"], "socketcan");
        assert_eq!(json["data"]["capabilities"]["classic_can"], true);
        assert_eq!(json["data"]["capabilities"]["can_fd"], true);
        assert_eq!(json["data"]["capabilities"]["hardware_timestamp"], false);
        assert_eq!(json["data"].as_object().expect("对象").len(), 3);
    }

    #[test]
    fn channel_probe_hides_paths_urls_and_unknown_backends() {
        for channel in [
            "/home/alice/can0",
            "http://127.0.0.1:29536",
            "operator@host",
            "can 0",
        ] {
            let raw = render_channel_probe(p::ChannelProbe {
                channel: channel.to_owned(),
                backend: "vendor-secret".to_owned(),
                capabilities: None,
            })
            .expect("通道探测结果");
            let json = parse_json(Ok(raw.clone()));
            assert_eq!(json["redacted"], true);
            assert_eq!(json["data"]["channel"], REDACTED);
            assert_eq!(json["data"]["backend"], "unknown");
            assert!(json["data"]["capabilities"].is_null());
            assert!(!raw.contains("SECRET"));
            assert!(!raw.contains("alice"));
            assert!(!raw.contains("operator"));
            assert!(!raw.contains("127.0.0.1"));
        }
    }

    #[test]
    fn export_is_valid_reusable_v2_and_drops_sensitive_fields() {
        let raw = render_config_export(p::ConfigDocument {
            toml: VALID_EXPORT.to_owned(),
        })
        .expect("导出结果");
        let json = parse_json(Ok(raw.clone()));
        assert_eq!(json["schema_version"], SCHEMA_VERSION);
        assert_eq!(json["capability"], CONFIG_EXPORT_CAPABILITY);
        assert_eq!(json["truncated"], false);
        assert_eq!(json["redacted"], true);
        assert_eq!(json["data"]["config_schema_version"], 2);
        let toml = json["data"]["toml"].as_str().expect("配置文本");
        assert_eq!(json["data"]["bytes"], toml.len());
        assert!(toml.starts_with("schema_version = 2\n"), "{toml}");
        assert!(!raw.contains("TOPSECRET"));
        for forbidden in ["password", "api_key", "authorization", "token", "secrets"] {
            assert!(!toml.contains(forbidden), "不应输出 {forbidden}：{toml}");
        }

        let parsed: toml::Value = toml::from_str(toml).expect("导出必须可解析");
        assert_eq!(
            parsed
                .get("schema_version")
                .and_then(toml::Value::as_integer),
            Some(2)
        );
        assert_eq!(
            parsed.get("channel").and_then(toml::Value::as_str),
            Some("vcan0")
        );
        let adapter = parsed
            .get("adapter")
            .and_then(toml::Value::as_table)
            .expect("adapter 表");
        assert_eq!(
            adapter.get("source_id").and_then(toml::Value::as_str),
            Some("adapter-a")
        );
        assert_eq!(
            adapter
                .get("fields")
                .and_then(toml::Value::as_array)
                .expect("字段列表")
                .len(),
            1
        );
        BootConfig::from_toml(toml).expect("导出契约");
    }

    #[test]
    fn export_without_unknown_fields_is_not_marked_redacted() {
        let toml = VALID_EXPORT
            .lines()
            .filter(|line| {
                !line.contains("TOPSECRET")
                    && !line.starts_with("password")
                    && !line.starts_with("api_key")
                    && !line.starts_with("authorization")
                    && !line.starts_with("[secrets]")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let raw = render_config_export(p::ConfigDocument { toml }).expect("导出结果");
        let json = parse_json(Ok(raw));
        assert_eq!(json["redacted"], false);
    }

    #[test]
    fn export_rejects_invalid_or_inexact_v2_documents_without_echo() {
        let invalid = [
            "schema_version = 1\nchannel = \"vcan0\"\n",
            "schema_version = 3\nchannel = \"vcan0\"\n",
            "schema_version = 2\nchannel = \"vcan0\"\nxcp_udp = \"127.0.0.1:5555\"\n",
            "schema_version = 2\nxcp_udp = \"TOPSECRET_NOT_AN_ADDRESS\"\n",
            "schema_version = 2\nschema_version = 2\n",
            "schema_version = 2\n[adapter]\ntimeout_ms = 0\n",
            "schema_version = 2\n[adapter]\nsource_id = \"TOPSECRET BAD\"\n",
            "schema_version = 2\n[[adapter.fields]]\nid = \"rpm\"\ncan_id = 0x123\n\
             extended = false\nframe_len = 1\nstart_bit = 0\nwidth = 16\n\
             endian = \"little\"\nsigned = false\n",
        ];
        for text in invalid {
            let error = sanitize_exported_config(text).expect_err("必须拒绝");
            assert_eq!(error, ERR_FAILED);
            assert!(!error.contains("TOPSECRET"));
            assert!(!error.contains("vcan0"));
        }
        assert_eq!(sanitize_exported_config(""), Err(ERR_FAILED.to_owned()));
        assert_eq!(
            sanitize_exported_config(&"x".repeat(MAX_EXPORTED_CONFIG_BYTES + 1)),
            Err(ERR_TOO_LARGE.to_owned())
        );
    }

    #[test]
    fn probe_limits_are_inclusive_and_count_utf8_bytes() {
        let base = encode(CONFIG_PROBE_CAPABILITY, false, "").unwrap().len();
        let mut data = "x".repeat(MAX_RESULT_BYTES - base);
        assert_eq!(
            encode(CONFIG_PROBE_CAPABILITY, false, &data).unwrap().len(),
            MAX_RESULT_BYTES
        );
        data.push('x');
        assert_eq!(
            encode(CONFIG_PROBE_CAPABILITY, false, data).unwrap_err(),
            ERR_TOO_LARGE
        );

        let mut raw = format!("{VALID_EXPORT}\n#");
        raw.push_str(&"x".repeat(MAX_EXPORTED_CONFIG_BYTES - raw.len()));
        sanitize_exported_config(&raw).expect("恰好达到字节上限");
        raw.pop();
        raw.push('界');
        assert_eq!(sanitize_exported_config(&raw).unwrap_err(), ERR_TOO_LARGE);
    }

    #[test]
    fn channel_and_lock_redaction_flags_are_independent() {
        let mut redacted = false;
        let channel = "a".repeat(CHANNEL_MAX_BYTES);
        assert_eq!(required_channel(&channel, &mut redacted), channel);
        assert!(!redacted);
        assert_eq!(required_channel(&(channel + "b"), &mut redacted), REDACTED);
        assert!(redacted);
        for (label, expected) in [("", false), ("private", true)] {
            let mut flag = false;
            assert_eq!(device_lock_label(label, &mut flag), "unknown");
            assert_eq!(flag, expected);
        }
    }

    #[test]
    fn channel_input_is_strict_and_never_echoed() {
        for valid in [
            "vcan0",
            "can0",
            "zlg:0",
            "zlgbus01",
            "can0.100",
            "ecu-main_1",
        ] {
            assert!(valid_channel(valid), "应接受 {valid}");
        }
        for invalid in [
            "",
            ".",
            "..",
            "/home/alice/vcan0",
            "http://127.0.0.1:29536",
            "operator@host",
            "can 0",
            "can0\n",
            "can0=TOPSECRET",
        ] {
            assert!(!valid_channel(invalid), "应拒绝 {invalid:?}");
        }
        let oversized = "a".repeat(CHANNEL_MAX_BYTES + 1);
        assert!(!valid_channel(&oversized));
    }

    #[tokio::test]
    async fn public_entrypoints_reject_invalid_inputs_before_connecting() {
        assert_eq!(
            probe_config(0, "schema_version = 2\n").await,
            Err(ERR_ARGUMENT.to_owned())
        );
        assert_eq!(probe_config(1, "").await, Err(ERR_ARGUMENT.to_owned()));
        assert_eq!(
            probe_config(1, "schema_version = 2\n\u{1b}TOPSECRET").await,
            Err(ERR_ARGUMENT.to_owned())
        );
        let oversized = "x".repeat(p::CONFIG_CHECK_MAX_CHARS + 1);
        assert_eq!(
            probe_config(1, &oversized).await,
            Err(ERR_ARGUMENT.to_owned())
        );
        assert_eq!(export_config(0).await, Err(ERR_ARGUMENT.to_owned()));
        assert_eq!(
            probe_channel(0, "vcan0").await,
            Err(ERR_ARGUMENT.to_owned())
        );
        assert_eq!(
            probe_channel(1, "/home/alice/TOPSECRET").await,
            Err(ERR_ARGUMENT.to_owned())
        );
    }

    #[test]
    fn status_mapping_never_returns_original_message() {
        for (status, expected) in [
            (tonic::Status::deadline_exceeded("TOPSECRET"), ERR_TIMEOUT),
            (tonic::Status::unavailable("TOPSECRET"), ERR_UNAVAILABLE),
            (tonic::Status::permission_denied("TOPSECRET"), ERR_REJECTED),
            (tonic::Status::invalid_argument("TOPSECRET"), ERR_ARGUMENT),
            (
                tonic::Status::resource_exhausted("TOPSECRET"),
                ERR_TOO_LARGE,
            ),
            (tonic::Status::internal("TOPSECRET"), ERR_FAILED),
        ] {
            let mapped = map_status(status);
            assert_eq!(mapped, expected);
            assert!(!mapped.contains("TOPSECRET"));
        }
    }
}
