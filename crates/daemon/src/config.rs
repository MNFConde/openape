//! daemon 启动配置：TOML 文件与显式命令行覆盖。
//!
//! 生效顺序固定为：内置默认值 < 配置文件 < 显式命令行参数。文件只承载
//! 连接来源与 XCP 装配参数，不承载工程文件与采样列表（它们属于工程/采集面）。
//!
//! 文件格式沿用工程配置的三条约定：必填 `schema_version`、高于本软件支持的
//! 版本拒绝、未知字段容忍。连接源互斥；`dto_header` / `xcp_udp_headered`
//! 只在 UDP 模式有意义，`socketcand_channel` 只在 socketcand 模式有意义。
//!
//! 生效边界：连接源、CAN 标识符与传输开关变更需要重连；DAQ 事件、地址扩展、
//! 时间戳位与 DTO 档案属于采集装配，待 M5-22 接入后可在不断链的前提下重建
//! DAQ/解码器在线应用。本轮只做启动装载，所有字段在 boot 时一次解析。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// 当前配置文件 schema 版本。
pub const SCHEMA_VERSION: u32 = 1;
/// 未配置时的 XCP 命令帧标识符。
pub const DEFAULT_TX_ID: u32 = 0x600;
/// 未配置时的 XCP 响应帧标识符。
pub const DEFAULT_RX_ID: u32 = 0x601;
/// socketcand 模式下未显式指定远端接口时的默认值。
pub const DEFAULT_SOCKETCAND_CHANNEL: &str = "vcan0";

/// DTO 头布局档案的可选项（D-27）。配置文件与命令行共用同一组名字。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum DtoHeader {
    /// 标准 `[PID][数据]`。
    #[default]
    Standard,
    /// XCPlite 的私有头：相对 ODT、0xAA 标记、DAQ list、32 位时间戳。
    Xcplite,
}

/// DAQ 配置里那些「随 ECU 而定」的参数。默认值就是规范默认，改它们是为了
/// 适配具体从站——事件号按 A2L 取，地址扩展按该 ECU 的段约定取。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DaqOptions {
    /// 事件通道号。
    pub event: u16,
    /// WRITE_DAQ 条目的地址扩展字节。
    pub address_extension: u8,
    /// 要求 DTO 带从站时间戳（SET_DAQ_LIST_MODE 的 timestamp 位）。
    pub timestamp: bool,
}

/// XCP 连接与 DAQ 装配参数。文件、默认值与命令行最终都收束到这里。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XcpConfig {
    /// 命令帧标识符。
    pub tx_id: u32,
    /// 响应帧标识符。
    pub rx_id: u32,
    /// DAQ 事件通道号。
    pub daq_event: u16,
    /// WRITE_DAQ 条目的地址扩展字节。
    pub address_extension: u8,
    /// 是否要求 DTO 带从站时间戳。
    pub daq_timestamp: bool,
}

impl Default for XcpConfig {
    fn default() -> Self {
        Self {
            tx_id: DEFAULT_TX_ID,
            rx_id: DEFAULT_RX_ID,
            daq_event: 0,
            address_extension: 0,
            daq_timestamp: false,
        }
    }
}

/// 解析后的连接来源。四种来源互斥，`Idle` 表示不连接任何总线。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConnectionConfig {
    /// 不接管总线，只提供健康与指标。
    #[default]
    Idle,
    /// 本地 SocketCAN 通道。
    Channel {
        /// CAN 接口名，例如 `vcan0`。
        channel: String,
    },
    /// CAN 日志回放。
    Replay {
        /// `.asc` 或 `.blf` 文件路径。
        path: PathBuf,
    },
    /// XCP-on-Ethernet UDP 从站。
    XcpUdp {
        /// 从站地址，`IP:端口`。
        peer: String,
        /// 是否使用 UDP CTR 头模式。
        headered: bool,
        /// DTO 头布局档案。
        dto_header: DtoHeader,
    },
    /// 远端 socketcand 守护进程。
    Socketcand {
        /// socketcand 地址，`host:端口`。
        address: String,
        /// 远端 CAN 接口名。
        channel: String,
    },
}

/// 显式命令行给出的连接来源覆盖。未给出时保持文件或默认值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionOverride {
    /// 覆盖为本地 SocketCAN 通道。
    Channel(String),
    /// 覆盖为日志回放。
    Replay(PathBuf),
    /// 覆盖为 UDP 从站地址。
    XcpUdp {
        /// 从站地址，`IP:端口`。
        peer: String,
    },
    /// 覆盖为 socketcand 地址。
    Socketcand {
        /// socketcand 地址，`host:端口`。
        address: String,
    },
}

/// 显式命令行覆盖层。
///
/// `None` / `false` 表示该项没有在命令行出现，不覆盖配置文件。布尔开关当前
/// 只支持从文件值开启为 `true`，不提供命令行反向关闭。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliOverrides {
    /// 显式连接来源；`None` 表示沿用文件或默认值。
    pub connection: Option<ConnectionOverride>,
    /// 是否显式打开 UDP CTR 头模式。
    pub xcp_udp_headered: bool,
    /// 显式指定的 DTO 头布局档案。
    pub dto_header: Option<DtoHeader>,
    /// 显式指定的 socketcand 远端接口名。
    pub socketcand_channel: Option<String>,
    /// 显式指定的命令帧标识符。
    pub tx_id: Option<u32>,
    /// 显式指定的响应帧标识符。
    pub rx_id: Option<u32>,
    /// 显式指定的 DAQ 事件通道号。
    pub daq_event: Option<u16>,
    /// 显式指定的地址扩展字节。
    pub address_extension: Option<u8>,
    /// 是否显式要求 DTO 带从站时间戳。
    pub daq_timestamp: bool,
}

/// 一份已经完成校验的 daemon 启动配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootConfig {
    schema_version: u32,
    connection: ConnectionConfig,
    xcp: XcpConfig,
}

impl Default for BootConfig {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            connection: ConnectionConfig::Idle,
            xcp: XcpConfig::default(),
        }
    }
}

impl BootConfig {
    /// 配置版本。旧版配置原样保留版本号，避免回写时被悄悄升级。
    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    /// 生效的连接来源。
    pub fn connection(&self) -> &ConnectionConfig {
        &self.connection
    }

    /// 生效的 XCP 参数。
    pub fn xcp(&self) -> &XcpConfig {
        &self.xcp
    }

    /// 把 XCP 参数投影成 DAQ 装配选项。
    pub fn daq_options(&self) -> DaqOptions {
        DaqOptions {
            event: self.xcp.daq_event,
            address_extension: self.xcp.address_extension,
            timestamp: self.xcp.daq_timestamp,
        }
    }

    /// 从 TOML 文本解析并校验一份启动配置。
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        let value: toml::Value = toml::from_str(text).map_err(|err| ConfigError::Syntax {
            line: err.span().map(|span| line_of(text, span.start)),
            message: err.message().to_owned(),
        })?;
        let table = value.as_table().ok_or_else(|| ConfigError::Syntax {
            line: Some(1),
            message: "配置根必须是 TOML 表".to_owned(),
        })?;
        Self::from_table(table)
    }

    /// 从文件路径读取配置。IO 失败会带路径与检查权限的提示。
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|err| ConfigError::Read {
            path: path.display().to_string(),
            message: err.to_string(),
        })?;
        Self::from_toml(&text)
    }

    /// 按 `默认值 < 文件 < 显式命令行` 生成最终启动配置。
    pub fn resolve(path: Option<&Path>, cli: &CliOverrides) -> Result<Self, ConfigError> {
        let file = match path {
            Some(path) => Self::load(path)?,
            None => Self::default(),
        };
        file.with_overrides(cli)
    }

    /// 在已有配置上叠加显式命令行覆盖，返回一份新的校验后配置。
    pub fn with_overrides(&self, cli: &CliOverrides) -> Result<Self, ConfigError> {
        let mut next = self.clone();
        if let Some(source) = &cli.connection {
            next.connection = match source {
                ConnectionOverride::Channel(channel) => ConnectionConfig::Channel {
                    channel: channel.clone(),
                },
                ConnectionOverride::Replay(path) => ConnectionConfig::Replay { path: path.clone() },
                ConnectionOverride::XcpUdp { peer } => {
                    let (headered, dto_header) = match &self.connection {
                        ConnectionConfig::XcpUdp {
                            headered,
                            dto_header,
                            ..
                        } => (*headered, *dto_header),
                        _ => (false, DtoHeader::default()),
                    };
                    ConnectionConfig::XcpUdp {
                        peer: peer.clone(),
                        headered,
                        dto_header,
                    }
                }
                ConnectionOverride::Socketcand { address } => {
                    let channel = match &self.connection {
                        ConnectionConfig::Socketcand { channel, .. } => channel.clone(),
                        _ => DEFAULT_SOCKETCAND_CHANNEL.to_owned(),
                    };
                    ConnectionConfig::Socketcand {
                        address: address.clone(),
                        channel,
                    }
                }
            };
        }

        if cli.xcp_udp_headered || cli.dto_header.is_some() {
            match &mut next.connection {
                ConnectionConfig::XcpUdp {
                    headered,
                    dto_header,
                    ..
                } => {
                    if cli.xcp_udp_headered {
                        *headered = true;
                    }
                    if let Some(header) = cli.dto_header {
                        *dto_header = header;
                    }
                }
                _ => {
                    let field = if cli.xcp_udp_headered {
                        "xcp_udp_headered"
                    } else {
                        "dto_header"
                    };
                    return Err(ConfigError::inapplicable(field, "xcp_udp"));
                }
            }
        }

        if let Some(channel) = &cli.socketcand_channel {
            match &mut next.connection {
                ConnectionConfig::Socketcand {
                    channel: target, ..
                } => *target = channel.clone(),
                _ => {
                    return Err(ConfigError::inapplicable(
                        "socketcand_channel",
                        "socketcand",
                    ));
                }
            }
        }

        if let Some(tx_id) = cli.tx_id {
            next.xcp.tx_id = tx_id;
        }
        if let Some(rx_id) = cli.rx_id {
            next.xcp.rx_id = rx_id;
        }
        if let Some(event) = cli.daq_event {
            next.xcp.daq_event = event;
        }
        if let Some(address_extension) = cli.address_extension {
            next.xcp.address_extension = address_extension;
        }
        if cli.daq_timestamp {
            next.xcp.daq_timestamp = true;
        }

        next.validate()?;
        Ok(next)
    }

    /// 用一份新 TOML 和 CLI 覆盖原子替换当前配置。
    ///
    /// 解析、合并与校验全部通过后才写入 `self`；任何拒绝都保证原配置不变。
    pub fn replace_from_toml(&mut self, text: &str, cli: &CliOverrides) -> Result<(), ConfigError> {
        let next = Self::from_toml(text)?.with_overrides(cli)?;
        *self = next;
        Ok(())
    }

    fn from_table(table: &toml::Table) -> Result<Self, ConfigError> {
        let schema_version = parse_schema_version(take_integer(table, "schema_version")?)?;
        if schema_version > SCHEMA_VERSION {
            return Err(ConfigError::VersionTooNew {
                found: schema_version,
                supported: SCHEMA_VERSION,
            });
        }

        let channel = take_string(table, "channel")?;
        let replay = take_string(table, "replay")?.map(PathBuf::from);
        let xcp_udp = take_string(table, "xcp_udp")?;
        let xcp_udp_headered = take_bool(table, "xcp_udp_headered")?;
        let dto_header = take_string(table, "dto_header")?;
        let socketcand = take_string(table, "socketcand")?;
        let socketcand_channel = take_string(table, "socketcand_channel")?;
        let tx_id = take_integer(table, "tx_id")?;
        let rx_id = take_integer(table, "rx_id")?;
        let daq_event = take_integer(table, "daq_event")?;
        let address_extension = take_integer(table, "address_extension")?;
        let daq_timestamp = take_bool(table, "daq_timestamp")?;

        let mut sources = Vec::new();
        if channel.is_some() {
            sources.push("channel");
        }
        if replay.is_some() {
            sources.push("replay");
        }
        if xcp_udp.is_some() {
            sources.push("xcp_udp");
        }
        if socketcand.is_some() {
            sources.push("socketcand");
        }
        if sources.len() > 1 {
            return Err(ConfigError::conflicting_sources(&sources));
        }

        if (xcp_udp_headered.is_some() || dto_header.is_some()) && xcp_udp.is_none() {
            let field = if dto_header.is_some() {
                "dto_header"
            } else {
                "xcp_udp_headered"
            };
            return Err(ConfigError::inapplicable(field, "xcp_udp"));
        }
        if socketcand_channel.is_some() && socketcand.is_none() {
            return Err(ConfigError::inapplicable(
                "socketcand_channel",
                "socketcand",
            ));
        }

        let connection = if let Some(channel) = channel {
            ConnectionConfig::Channel { channel }
        } else if let Some(path) = replay {
            ConnectionConfig::Replay { path }
        } else if let Some(peer) = xcp_udp {
            ConnectionConfig::XcpUdp {
                peer,
                headered: xcp_udp_headered.unwrap_or(false),
                dto_header: match dto_header {
                    Some(raw) => parse_dto_header(&raw)?,
                    None => DtoHeader::default(),
                },
            }
        } else if let Some(address) = socketcand {
            ConnectionConfig::Socketcand {
                address,
                channel: socketcand_channel
                    .unwrap_or_else(|| DEFAULT_SOCKETCAND_CHANNEL.to_owned()),
            }
        } else {
            ConnectionConfig::Idle
        };

        let config = Self {
            schema_version,
            connection,
            xcp: XcpConfig {
                tx_id: match tx_id {
                    Some(raw) => parse_can_id(raw, "tx_id")?,
                    None => DEFAULT_TX_ID,
                },
                rx_id: match rx_id {
                    Some(raw) => parse_can_id(raw, "rx_id")?,
                    None => DEFAULT_RX_ID,
                },
                daq_event: match daq_event {
                    Some(raw) => parse_u16(raw, "daq_event")?,
                    None => 0,
                },
                address_extension: match address_extension {
                    Some(raw) => parse_u8(raw, "address_extension")?,
                    None => 0,
                },
                daq_timestamp: daq_timestamp.unwrap_or(false),
            },
        };
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        validate_id(self.xcp.tx_id, "tx_id")?;
        validate_id(self.xcp.rx_id, "rx_id")?;
        match &self.connection {
            ConnectionConfig::Idle => Ok(()),
            ConnectionConfig::Channel { channel } => validate_name(channel, "channel", "vcan0"),
            ConnectionConfig::Replay { path } => {
                if path.as_os_str().is_empty() {
                    return Err(ConfigError::invalid(
                        "replay",
                        "路径不能为空，请指向 .asc 或 .blf 文件",
                    ));
                }
                Ok(())
            }
            ConnectionConfig::XcpUdp { peer, .. } => {
                validate_socket_addr(peer, "xcp_udp", "127.0.0.1:5555")
            }
            ConnectionConfig::Socketcand { address, channel } => {
                validate_socket_addr(address, "socketcand", "127.0.0.1:29536")?;
                validate_name(channel, "socketcand_channel", DEFAULT_SOCKETCAND_CHANNEL)
            }
        }
    }
}

/// 配置读取或校验失败。每条都说明出错字段与修改方向。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConfigError {
    /// 配置文件读取失败。
    #[error("读取配置文件 {path} 失败：{message}；请检查路径和读取权限")]
    Read {
        /// 配置路径。
        path: String,
        /// 底层读取错误文本。
        message: String,
    },
    /// TOML 语法错误。
    #[error("配置第 {line} 行语法错误：{message}", line = line.map(|line| line.to_string()).unwrap_or_else(|| "?".to_owned()))]
    Syntax {
        /// 出错行号；拿不到时为 `None`。
        line: Option<usize>,
        /// 解析器给出的说明。
        message: String,
    },
    /// 缺少版本字段。
    #[error("配置缺少 schema_version，请在第一行写 schema_version = {SCHEMA_VERSION}")]
    MissingVersion,
    /// 版本比本软件新。
    #[error(
        "配置版本 {found} 高于本软件支持的 {supported}，请升级软件；若配置来自更新版本，不要强行读取"
    )]
    VersionTooNew {
        /// 配置里写的版本。
        found: u32,
        /// 本软件支持的版本。
        supported: u32,
    },
    /// 同时配置了多个连接来源。
    #[error(
        "配置同时指定了多个连接来源（{fields}），只能保留一个：channel / replay / xcp_udp / socketcand"
    )]
    ConflictingSources {
        /// 冲突的来源字段名。
        fields: String,
    },
    /// 配置项脱离其依赖的模式使用。
    #[error("配置项 {field} 只在 {required} 模式下有效；请补上 {required} 或删除 {field}")]
    Inapplicable {
        /// 不适用的字段。
        field: &'static str,
        /// 该字段依赖的模式。
        required: &'static str,
    },
    /// 字段值不合法。
    #[error("配置项 {field} 无效：{message}")]
    InvalidValue {
        /// 出错字段。
        field: &'static str,
        /// 具体原因与修改提示。
        message: String,
    },
}

impl ConfigError {
    fn conflicting_sources(fields: &[&'static str]) -> Self {
        Self::ConflictingSources {
            fields: fields.join(" / "),
        }
    }

    fn inapplicable(field: &'static str, required: &'static str) -> Self {
        Self::Inapplicable { field, required }
    }

    fn invalid(field: &'static str, message: impl Into<String>) -> Self {
        Self::InvalidValue {
            field,
            message: message.into(),
        }
    }
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1
}

fn take_string(table: &toml::Table, field: &'static str) -> Result<Option<String>, ConfigError> {
    match table.get(field) {
        None => Ok(None),
        Some(toml::Value::String(raw)) => Ok(Some(raw.clone())),
        Some(other) => Err(ConfigError::invalid(
            field,
            format!("应为字符串，实际是{}", value_kind(other)),
        )),
    }
}

fn take_integer(table: &toml::Table, field: &'static str) -> Result<Option<i64>, ConfigError> {
    match table.get(field) {
        None => Ok(None),
        Some(toml::Value::Integer(raw)) => Ok(Some(*raw)),
        Some(other) => Err(ConfigError::invalid(
            field,
            format!("应为整数，实际是{}", value_kind(other)),
        )),
    }
}

fn take_bool(table: &toml::Table, field: &'static str) -> Result<Option<bool>, ConfigError> {
    match table.get(field) {
        None => Ok(None),
        Some(toml::Value::Boolean(raw)) => Ok(Some(*raw)),
        Some(other) => Err(ConfigError::invalid(
            field,
            format!("应为布尔值，实际是{}", value_kind(other)),
        )),
    }
}

fn value_kind(value: &toml::Value) -> &'static str {
    match value {
        toml::Value::String(_) => "字符串",
        toml::Value::Integer(_) => "整数",
        toml::Value::Float(_) => "浮点数",
        toml::Value::Boolean(_) => "布尔值",
        toml::Value::Datetime(_) => "日期时间",
        toml::Value::Array(_) => "数组",
        toml::Value::Table(_) => "表",
    }
}

fn parse_schema_version(raw: Option<i64>) -> Result<u32, ConfigError> {
    let raw = raw.ok_or(ConfigError::MissingVersion)?;
    u32::try_from(raw).map_err(|_| {
        ConfigError::invalid(
            "schema_version",
            format!("{raw} 超出范围 0..={SCHEMA_VERSION}"),
        )
    })
}

fn parse_can_id(raw: i64, field: &'static str) -> Result<u32, ConfigError> {
    match u32::try_from(raw) {
        Ok(id) if id <= 0x7FF => Ok(id),
        _ => Err(ConfigError::invalid(
            field,
            format!("{raw} 超出 11 位标准帧范围（0x000..=0x7FF）"),
        )),
    }
}

fn parse_u16(raw: i64, field: &'static str) -> Result<u16, ConfigError> {
    u16::try_from(raw)
        .map_err(|_| ConfigError::invalid(field, format!("{raw} 超出范围 0..={}", u16::MAX)))
}

fn parse_u8(raw: i64, field: &'static str) -> Result<u8, ConfigError> {
    u8::try_from(raw)
        .map_err(|_| ConfigError::invalid(field, format!("{raw} 超出范围 0..={}", u8::MAX)))
}

fn parse_dto_header(raw: &str) -> Result<DtoHeader, ConfigError> {
    match raw {
        "standard" => Ok(DtoHeader::Standard),
        "xcplite" => Ok(DtoHeader::Xcplite),
        _ => Err(ConfigError::invalid(
            "dto_header",
            format!("\"{raw}\" 只能是 standard 或 xcplite"),
        )),
    }
}

fn validate_id(id: u32, field: &'static str) -> Result<(), ConfigError> {
    if id <= 0x7FF {
        Ok(())
    } else {
        Err(ConfigError::invalid(
            field,
            format!("{id:#x} 超出 11 位标准帧范围（0x000..=0x7FF）"),
        ))
    }
}

fn validate_name(raw: &str, field: &'static str, example: &str) -> Result<(), ConfigError> {
    if raw.is_empty() || raw.trim() != raw {
        return Err(ConfigError::invalid(
            field,
            format!("不能为空，且首尾不能有空白；例如 {example}"),
        ));
    }
    Ok(())
}

fn validate_socket_addr(raw: &str, field: &'static str, example: &str) -> Result<(), ConfigError> {
    raw.parse::<SocketAddr>()
        .map(|_| ())
        .map_err(|_| ConfigError::invalid(field, format!("\"{raw}\" 应形如 {example}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLDEN: &str = r#"
schema_version = 1

xcp_udp = "127.0.0.1:5555"
xcp_udp_headered = true
dto_header = "xcplite"

tx_id = 0x610
rx_id = 0x611
daq_event = 1
address_extension = 0x01
daq_timestamp = true
"#;

    fn temp_file(name: &str, text: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openape-daemon-config-{}-{:?}-{name}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let path = dir.join("daemon.toml");
        std::fs::write(&path, text).expect("写临时配置");
        path
    }

    #[test]
    fn defaults_are_spec_defaults() {
        let config = BootConfig::default();
        assert_eq!(config.schema_version(), SCHEMA_VERSION);
        assert_eq!(config.connection(), &ConnectionConfig::Idle);
        assert_eq!(
            config.xcp(),
            &XcpConfig {
                tx_id: DEFAULT_TX_ID,
                rx_id: DEFAULT_RX_ID,
                daq_event: 0,
                address_extension: 0,
                daq_timestamp: false,
            }
        );
        assert_eq!(config.daq_options(), DaqOptions::default());
    }

    #[test]
    fn golden_file_parses_connection_and_xcp_settings() {
        let config = BootConfig::from_toml(GOLDEN).expect("golden 必读");
        assert_eq!(config.schema_version(), 1);
        assert_eq!(
            config.connection(),
            &ConnectionConfig::XcpUdp {
                peer: "127.0.0.1:5555".to_owned(),
                headered: true,
                dto_header: DtoHeader::Xcplite,
            }
        );
        assert_eq!(
            config.xcp(),
            &XcpConfig {
                tx_id: 0x610,
                rx_id: 0x611,
                daq_event: 1,
                address_extension: 0x01,
                daq_timestamp: true,
            }
        );
        assert_eq!(
            config.daq_options(),
            DaqOptions {
                event: 1,
                address_extension: 0x01,
                timestamp: true,
            }
        );
    }

    #[test]
    fn unknown_fields_and_tables_are_ignored() {
        let text = r#"
schema_version = 1
channel = "vcan0"
future_top_level = "ignored"
future_transport = true

[future_section]
enabled = true
"#;
        let config = BootConfig::from_toml(text).expect("未知字段必须容忍");
        assert_eq!(
            config.connection(),
            &ConnectionConfig::Channel {
                channel: "vcan0".to_owned()
            }
        );
    }

    #[test]
    fn missing_or_newer_version_is_rejected_with_actionable_text() {
        let err = BootConfig::from_toml("channel = \"vcan0\"\n").expect_err("缺版本必须报");
        assert_eq!(err, ConfigError::MissingVersion);
        assert!(err.to_string().contains("schema_version = 1"), "{err}");

        let err = BootConfig::from_toml("schema_version = 2\n").expect_err("高版本必须报");
        assert_eq!(
            err,
            ConfigError::VersionTooNew {
                found: 2,
                supported: 1
            }
        );
        assert!(err.to_string().contains("请升级软件"), "{err}");
    }

    #[test]
    fn conflicting_connection_sources_are_refused() {
        let text = r#"
schema_version = 1
channel = "vcan0"
xcp_udp = "127.0.0.1:5555"
"#;
        let err = BootConfig::from_toml(text).expect_err("两个来源必须报");
        assert!(
            matches!(&err, ConfigError::ConflictingSources { fields } if fields.contains("channel") && fields.contains("xcp_udp")),
            "{err:?}"
        );
        assert!(err.to_string().contains("只能保留一个"), "{err}");
    }

    #[test]
    fn source_specific_fields_need_their_source() {
        let cases = [
            ("dto_header = \"xcplite\"\n", "dto_header", "xcp_udp"),
            ("xcp_udp_headered = true\n", "xcp_udp_headered", "xcp_udp"),
            (
                "socketcand_channel = \"can1\"\n",
                "socketcand_channel",
                "socketcand",
            ),
        ];
        for (body, field, required) in cases {
            let text = format!("schema_version = 1\n{body}");
            let err = BootConfig::from_toml(&text).expect_err("缺来源必须报");
            assert!(matches!(&err, ConfigError::Inapplicable { .. }), "{err:?}");
            assert!(err.to_string().contains(field), "{err}");
            assert!(err.to_string().contains(required), "{err}");
        }

        let err = BootConfig::from_toml(
            "schema_version = 1\nchannel = \"vcan0\"\ndto_header = \"xcplite\"\n",
        )
        .expect_err("CAN 模式不能配 UDP DTO 档案");
        assert!(err.to_string().contains("dto_header"), "{err}");
    }

    #[test]
    fn invalid_values_name_the_field_and_expected_range_or_shape() {
        let cases = [
            ("tx_id = 0x800\n", "tx_id"),
            ("rx_id = 0x800\n", "rx_id"),
            ("channel = \"  \"\n", "channel"),
            ("xcp_udp = \"not-an-address\"\n", "xcp_udp"),
            ("socketcand = \"127.0.0.1\"\n", "socketcand"),
            ("replay = \"\"\n", "replay"),
            (
                "socketcand = \"127.0.0.1:29536\"\nsocketcand_channel = \"\"\n",
                "socketcand_channel",
            ),
            ("address_extension = 0x100\n", "address_extension"),
            ("daq_event = -1\n", "daq_event"),
            ("daq_event = \"fast\"\n", "daq_event"),
            ("xcp_udp_headered = \"yes\"\n", "xcp_udp_headered"),
            (
                "dto_header = \"bogus\"\nxcp_udp = \"127.0.0.1:5555\"\n",
                "dto_header",
            ),
        ];
        for (body, field) in cases {
            let text = format!("schema_version = 1\n{body}");
            let err = BootConfig::from_toml(&text).expect_err("非法值必须报");
            assert!(
                err.to_string().contains(field),
                "错误要指出字段 {field}：{err}"
            );
        }

        let err =
            BootConfig::from_toml("schema_version = \"one\"\n").expect_err("版本类型错必须报");
        assert!(err.to_string().contains("schema_version"), "{err}");
    }

    #[test]
    fn syntax_error_reports_line_number() {
        let text = "schema_version = 1\n\n[xcp\n";
        let err = BootConfig::from_toml(text).expect_err("语法错必须报");
        assert!(
            matches!(&err, ConfigError::Syntax { line: Some(3), .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("第 3 行"), "{err}");
    }

    #[test]
    fn cli_overrides_file_values_and_replaces_the_source() {
        let file = BootConfig::from_toml(GOLDEN).expect("golden 必读");
        let cli = CliOverrides {
            connection: Some(ConnectionOverride::Channel("can9".to_owned())),
            tx_id: Some(0x211),
            rx_id: Some(0x212),
            daq_event: Some(7),
            address_extension: Some(8),
            daq_timestamp: true,
            ..CliOverrides::default()
        };
        let config = file.with_overrides(&cli).expect("显式覆盖后必须合法");
        assert_eq!(
            config.connection(),
            &ConnectionConfig::Channel {
                channel: "can9".to_owned()
            }
        );
        assert_eq!(
            config.xcp(),
            &XcpConfig {
                tx_id: 0x211,
                rx_id: 0x212,
                daq_event: 7,
                address_extension: 8,
                daq_timestamp: true,
            }
        );
    }

    #[test]
    fn cli_overrides_keep_same_source_settings_and_apply_protocol_overrides() {
        let file = BootConfig::from_toml(GOLDEN).expect("golden 必读");
        let cli = CliOverrides {
            connection: Some(ConnectionOverride::XcpUdp {
                peer: "127.0.0.1:6666".to_owned(),
            }),
            dto_header: Some(DtoHeader::Standard),
            ..CliOverrides::default()
        };
        let config = file.with_overrides(&cli).expect("同类来源覆盖");
        assert_eq!(
            config.connection(),
            &ConnectionConfig::XcpUdp {
                peer: "127.0.0.1:6666".to_owned(),
                headered: true,
                dto_header: DtoHeader::Standard,
            }
        );
    }

    #[test]
    fn cli_source_specific_options_are_refused_without_the_matching_source() {
        let base = BootConfig::from_toml("schema_version = 1\nchannel = \"vcan0\"\n")
            .expect("CAN 配置合法");
        let cases = [
            CliOverrides {
                xcp_udp_headered: true,
                ..CliOverrides::default()
            },
            CliOverrides {
                dto_header: Some(DtoHeader::Xcplite),
                ..CliOverrides::default()
            },
            CliOverrides {
                socketcand_channel: Some("can1".to_owned()),
                ..CliOverrides::default()
            },
        ];
        for cli in cases {
            let err = base.with_overrides(&cli).expect_err("不匹配的开关必须拒绝");
            assert!(err.to_string().contains("只在"), "{err}");
        }
    }

    #[test]
    fn socketcand_defaults_and_cli_overrides_are_visible_on_readback() {
        let config =
            BootConfig::from_toml("schema_version = 1\nsocketcand = \"127.0.0.1:29536\"\n")
                .expect("socketcand 配置合法");
        assert_eq!(
            config.connection(),
            &ConnectionConfig::Socketcand {
                address: "127.0.0.1:29536".to_owned(),
                channel: "vcan0".to_owned(),
            }
        );

        let config = config
            .with_overrides(&CliOverrides {
                socketcand_channel: Some("can1".to_owned()),
                ..CliOverrides::default()
            })
            .expect("CLI 覆盖远端接口");
        assert_eq!(
            config.connection(),
            &ConnectionConfig::Socketcand {
                address: "127.0.0.1:29536".to_owned(),
                channel: "can1".to_owned(),
            }
        );
    }

    #[test]
    fn resolve_reads_file_then_applies_cli_overrides() {
        let path = temp_file(
            "resolve",
            "schema_version = 1\nchannel = \"filecan\"\ntx_id = 0x100\n",
        );
        let cli = CliOverrides {
            connection: Some(ConnectionOverride::Channel("clican".to_owned())),
            tx_id: Some(0x200),
            ..CliOverrides::default()
        };
        let config = BootConfig::resolve(Some(&path), &cli).expect("文件加覆盖");
        assert_eq!(
            config.connection(),
            &ConnectionConfig::Channel {
                channel: "clican".to_owned()
            }
        );
        assert_eq!(config.xcp().tx_id, 0x200);
    }

    #[test]
    fn unreadable_file_names_the_path_and_recovery_hint() {
        let path = std::env::temp_dir().join(format!(
            "openape-daemon-config-missing-{}.toml",
            std::process::id()
        ));
        let err = BootConfig::load(&path).expect_err("不存在必须报");
        assert!(matches!(&err, ConfigError::Read { .. }), "{err:?}");
        assert!(err.to_string().contains("读取配置文件"), "{err}");
        assert!(err.to_string().contains("读取权限"), "{err}");
    }

    #[test]
    fn rejected_replacement_leaves_the_existing_config_unchanged() {
        let mut current = BootConfig::from_toml(GOLDEN).expect("初始配置合法");
        let before = current.clone();
        let bad = "schema_version = 1\nchannel = \"vcan0\"\nxcp_udp = \"127.0.0.1:5555\"\n";
        let err = current
            .replace_from_toml(bad, &CliOverrides::default())
            .expect_err("冲突输入必须拒绝");
        assert!(
            matches!(err, ConfigError::ConflictingSources { .. }),
            "{err:?}"
        );
        assert_eq!(current, before, "拒绝后原配置必须保持不变");

        let next = "schema_version = 1\nchannel = \"can0\"\n";
        current
            .replace_from_toml(next, &CliOverrides::default())
            .expect("合法替换");
        assert_eq!(
            current.connection(),
            &ConnectionConfig::Channel {
                channel: "can0".to_owned()
            }
        );
    }

    #[test]
    fn invalid_cli_override_also_leaves_current_config_untouched() {
        let mut current = BootConfig::from_toml(GOLDEN).expect("初始配置合法");
        let before = current.clone();
        let cli = CliOverrides {
            tx_id: Some(0x800),
            ..CliOverrides::default()
        };
        current
            .replace_from_toml(GOLDEN, &cli)
            .expect_err("越界 CLI 覆盖必须拒绝");
        assert_eq!(current, before);
    }
}
