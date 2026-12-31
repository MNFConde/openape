//! daemon 启动配置：TOML 文件与显式命令行覆盖。
//!
//! 生效顺序固定为：内置默认值 < 配置文件 < 显式命令行参数。文件只承载
//! 连接来源、XCP 装配参数与适配配置，不承载工程文件与采样列表（它们属于
//! 工程/采集面）。
//!
//! 版本历史：v1 只有连接与 XCP 参数；v2 新增 `[adapter]` 与
//! `[[adapter.fields]]`（M9-02）。三条版本约定：
//!
//! - 必填 `schema_version`；缺版本与高于本软件支持的版本一律拒绝。
//! - 顶层与旧表的未知键仍然容忍（新节不该炸旧程序）。
//! - **新表严格**：`[adapter]` 与 `[[adapter.fields]]` 出现未知键即拒绝——
//!   适配配置写错键名会静默不生效，那比报错难查得多。
//!
//! 跨版本兼容的边界：v1 文件带 `[adapter]` 会被新版拒绝并提示升级（不是忽略，
//! 也不是悄悄按 v1 解释）；工具输出的配置一律写 v2，实测旧程序按"高版本拒绝"
//! 挡住。连接源互斥；`dto_header` / `xcp_udp_headered` 只在 UDP 模式有意义，
//! `socketcand_channel` 只在 socketcand 模式有意义。
//!
//! 生效边界（[`BootConfig::classify`]）：来源、CAN 标识符、传输开关、接收头与
//! 连接参数变动要求先断开；字段映射与 DAQ 装配可在样本边界切换（在线 DAQ 仍走
//! `SetCapture` 与 `Exclusive::reconfigure_daq`）。

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use openape_cal_core::ByteOrder;
use openape_cal_core::adapter::{
    AdapterProfile, FieldError, FieldMap, FieldSpec, FieldSpecInput, ReconnectPolicy, SourceId,
};
use thiserror::Error;

/// 当前配置文件 schema 版本。
pub const SCHEMA_VERSION: u32 = 2;
/// 只承载连接与 XCP 参数的老版本。仍可读，但不能再带 `[adapter]`。
pub const LEGACY_SCHEMA_VERSION: u32 = 1;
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

impl DtoHeader {
    /// 对应的档案。选哪一个只在这一处决定，泵与总线都不再分支。
    pub fn profile(self) -> &'static openape_xcp_proto::dto_profile::DtoProfile {
        use openape_xcp_proto::dto_profile as profiles;
        match self {
            Self::Standard => &profiles::STANDARD,
            Self::Xcplite => &profiles::XCPLITE,
        }
    }
}

impl DtoHeader {
    /// 配置与诊断用的稳定名字。规范文本与工具输出都按它写，只有这一处。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Xcplite => "xcplite",
        }
    }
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
#[derive(Debug, Clone, PartialEq)]
pub struct BootConfig {
    schema_version: u32,
    connection: ConnectionConfig,
    global_ctr: bool,
    xcp: XcpConfig,
    adapter: AdapterProfile,
}

impl Default for BootConfig {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            connection: ConnectionConfig::Idle,
            global_ctr: false,
            xcp: XcpConfig::default(),
            adapter: AdapterProfile::default(),
        }
    }
}

impl BootConfig {
    /// 是否显式启用跨包全局 CTR。
    pub fn global_ctr(&self) -> bool {
        self.global_ctr
    }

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

    /// 生效的适配配置（来源标识、超时、重连与字段映射）。
    pub fn adapter(&self) -> &AdapterProfile {
        &self.adapter
    }

    /// 规范化有效值的文本形式。**摘要按它算**：固定字段顺序、带类型编码、
    /// 不含注释与无关空白，也不含文档版本号（版本号不是生效值——同一组生效值
    /// 换个版本标签不该算改动）。
    pub fn canonical_text(&self) -> String {
        let mut out = String::new();
        let mut push = |line: String| {
            out.push_str(&line);
            out.push('\n');
        };
        match &self.connection {
            ConnectionConfig::Idle => push("connection.kind=idle".to_owned()),
            ConnectionConfig::Channel { channel } => {
                push("connection.kind=channel".to_owned());
                push(format!("connection.channel={}", quote(channel)));
            }
            ConnectionConfig::Replay { path } => {
                push("connection.kind=replay".to_owned());
                push(format!(
                    "connection.replay={}",
                    quote(&path.display().to_string())
                ));
            }
            ConnectionConfig::XcpUdp {
                peer,
                headered,
                dto_header,
            } => {
                push("connection.kind=xcp_udp".to_owned());
                push(format!("connection.xcp_udp={}", quote(peer)));
                push(format!("connection.xcp_udp_headered={headered}"));
                if self.global_ctr {
                    push("connection.xcp_udp_global_ctr=true".to_owned());
                }
                push(format!("connection.dto_header={}", dto_header.label()));
            }
            ConnectionConfig::Socketcand { address, channel } => {
                push("connection.kind=socketcand".to_owned());
                push(format!("connection.socketcand={}", quote(address)));
                push(format!("connection.socketcand_channel={}", quote(channel)));
            }
        }
        push(format!("xcp.tx_id={:#x}", self.xcp.tx_id));
        push(format!("xcp.rx_id={:#x}", self.xcp.rx_id));
        push(format!("xcp.daq_event={}", self.xcp.daq_event));
        push(format!(
            "xcp.address_extension={:#x}",
            self.xcp.address_extension
        ));
        push(format!("xcp.daq_timestamp={}", self.xcp.daq_timestamp));
        push(format!(
            "adapter.source_id={}",
            quote(self.adapter.source_id().as_str())
        ));
        match self.adapter.timeout_ms() {
            Some(ms) => push(format!("adapter.timeout_ms={ms}")),
            None => push("adapter.timeout_ms=none".to_owned()),
        }
        let reconnect = self.adapter.reconnect();
        push(format!(
            "adapter.reconnect_attempts={}",
            reconnect.attempts()
        ));
        push(format!(
            "adapter.reconnect_delay_ms={}",
            reconnect.delay_ms()
        ));
        push(format!(
            "adapter.fields.count={}",
            self.adapter.fields().len()
        ));
        for (index, field) in self.adapter.fields().fields().iter().enumerate() {
            push(format!(
                "adapter.fields[{index}].id={}",
                quote(field.id().as_str())
            ));
            push(format!(
                "adapter.fields[{index}].can_id={:#x}",
                field.can_id()
            ));
            push(format!(
                "adapter.fields[{index}].extended={}",
                field.extended()
            ));
            push(format!(
                "adapter.fields[{index}].frame_len={}",
                field.frame_len()
            ));
            push(format!(
                "adapter.fields[{index}].start_bit={}",
                field.start_bit()
            ));
            push(format!("adapter.fields[{index}].width={}", field.width()));
            push(format!(
                "adapter.fields[{index}].endian={}",
                endian_label(field.endian())
            ));
            push(format!("adapter.fields[{index}].signed={}", field.signed()));
            push(format!("adapter.fields[{index}].scale={:?}", field.scale()));
            push(format!(
                "adapter.fields[{index}].offset={:?}",
                field.offset()
            ));
            match field.mux() {
                Some(mux) => {
                    push(format!(
                        "adapter.fields[{index}].mux_id={}",
                        quote(mux.id().as_str())
                    ));
                    push(format!("adapter.fields[{index}].mux_value={}", mux.value()));
                }
                None => {
                    push(format!("adapter.fields[{index}].mux_id=none",));
                }
            }
        }
        out
    }

    /// 规范化有效配置的摘要。同值即同摘要，[`Self::classify`] 据此判"变没变"。
    pub fn digest(&self) -> String {
        openape_session::digest(&self.canonical_text())
    }

    /// 把有效配置写成一份 v2 TOML 文档。工具输出一律写 v2。
    pub fn to_toml(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("schema_version = {SCHEMA_VERSION}\n"));
        match &self.connection {
            ConnectionConfig::Idle => {}
            ConnectionConfig::Channel { channel } => {
                out.push_str(&format!("channel = {}\n", quote(channel)));
            }
            ConnectionConfig::Replay { path } => {
                out.push_str(&format!(
                    "replay = {}\n",
                    quote(&path.display().to_string())
                ));
            }
            ConnectionConfig::XcpUdp {
                peer,
                headered,
                dto_header,
            } => {
                out.push_str(&format!("xcp_udp = {}\n", quote(peer)));
                if *headered {
                    out.push_str("xcp_udp_headered = true\n");
                }
                if self.global_ctr {
                    out.push_str("xcp_udp_global_ctr = true\n");
                }
                out.push_str(&format!("dto_header = {}\n", quote(dto_header.label())));
            }
            ConnectionConfig::Socketcand { address, channel } => {
                out.push_str(&format!("socketcand = {}\n", quote(address)));
                out.push_str(&format!("socketcand_channel = {}\n", quote(channel)));
            }
        }
        out.push_str(&format!("tx_id = {:#x}\n", self.xcp.tx_id));
        out.push_str(&format!("rx_id = {:#x}\n", self.xcp.rx_id));
        out.push_str(&format!("daq_event = {}\n", self.xcp.daq_event));
        out.push_str(&format!(
            "address_extension = {:#x}\n",
            self.xcp.address_extension
        ));
        if self.xcp.daq_timestamp {
            out.push_str("daq_timestamp = true\n");
        }
        out.push_str("\n[adapter]\n");
        out.push_str(&format!(
            "source_id = {}\n",
            quote(self.adapter.source_id().as_str())
        ));
        if let Some(ms) = self.adapter.timeout_ms() {
            out.push_str(&format!("timeout_ms = {ms}\n"));
        }
        let reconnect = self.adapter.reconnect();
        out.push_str(&format!("reconnect_attempts = {}\n", reconnect.attempts()));
        if reconnect.attempts() > 0 {
            out.push_str(&format!("reconnect_delay_ms = {}\n", reconnect.delay_ms()));
        }
        for field in self.adapter.fields().fields() {
            out.push_str("\n[[adapter.fields]]\n");
            out.push_str(&format!("id = {}\n", quote(field.id().as_str())));
            out.push_str(&format!("can_id = {:#x}\n", field.can_id()));
            out.push_str(&format!("extended = {}\n", field.extended()));
            out.push_str(&format!("frame_len = {}\n", field.frame_len()));
            out.push_str(&format!("start_bit = {}\n", field.start_bit()));
            out.push_str(&format!("width = {}\n", field.width()));
            out.push_str(&format!(
                "endian = {}\n",
                quote(endian_label(field.endian()))
            ));
            out.push_str(&format!("signed = {}\n", field.signed()));
            if field.scale() != 1.0 {
                out.push_str(&format!("scale = {:?}\n", field.scale()));
            }
            if field.offset() != 0.0 {
                out.push_str(&format!("offset = {:?}\n", field.offset()));
            }
            if let Some(mux) = field.mux() {
                out.push_str(&format!("mux_id = {}\n", quote(mux.id().as_str())));
                out.push_str(&format!("mux_value = {}\n", mux.value()));
            }
        }
        out
    }

    /// 这份配置到 `next` 的变更类别。**按最严格的一类报**。
    ///
    /// 来源、CAN 标识符、传输开关、接收头与连接参数变动要求先断开；字段映射与
    /// DAQ 装配按样本边界切换。
    pub fn classify(&self, next: &BootConfig) -> openape_session::ChangeClass {
        use openape_session::ChangeClass;
        if self.digest() == next.digest() {
            return ChangeClass::Unchanged;
        }
        let mut class = ChangeClass::Mapping;
        if self.connection != next.connection
            || self.global_ctr != next.global_ctr
            || self.xcp.tx_id != next.xcp.tx_id
            || self.xcp.rx_id != next.xcp.rx_id
            || self.adapter.source_id() != next.adapter.source_id()
            || self.adapter.timeout_ms() != next.adapter.timeout_ms()
            || self.adapter.reconnect() != next.adapter.reconnect()
        {
            class = ChangeClass::Reconnect;
        }
        class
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
        Ok(Self::load_with_origins(text)?.config)
    }

    /// 解析并连同每个有效值的来源层级一起返回（M9-02.06 的"字段来源"）。
    pub fn load_with_origins(text: &str) -> Result<ResolvedConfig, ConfigError> {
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
        Ok(Self::resolve_with_origins(path, cli)?.config)
    }

    /// 同 [`Self::resolve`]，另带每个有效值的来源层级。
    pub fn resolve_with_origins(
        path: Option<&Path>,
        cli: &CliOverrides,
    ) -> Result<ResolvedConfig, ConfigError> {
        let file = match path {
            Some(path) => {
                let text = std::fs::read_to_string(path).map_err(|err| ConfigError::Read {
                    path: path.display().to_string(),
                    message: err.to_string(),
                })?;
                Self::load_with_origins(&text)?
            }
            None => ResolvedConfig {
                config: Self::default(),
                origins: Origins::default(),
            },
        };
        let origins = file.origins.overlaid(cli);
        Ok(ResolvedConfig {
            config: file.config.with_overrides(cli)?,
            origins,
        })
    }

    /// 在已有配置上叠加显式命令行覆盖，返回一份新的校验后配置。
    pub fn with_overrides(&self, cli: &CliOverrides) -> Result<Self, ConfigError> {
        let mut next = self.clone();
        if let Some(source) = &cli.connection {
            if !matches!((&self.connection,source), (ConnectionConfig::XcpUdp {peer,..}, ConnectionOverride::XcpUdp {peer:new}) if peer == new)
            {
                next.global_ctr = false;
            }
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

    fn from_table(table: &toml::Table) -> Result<ResolvedConfig, ConfigError> {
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
        let global_ctr = take_bool(table, "xcp_udp_global_ctr")?.unwrap_or(false);
        if global_ctr && xcp_udp_headered != Some(true) {
            return Err(ConfigError::inapplicable(
                "xcp_udp_global_ctr",
                "xcp_udp_headered",
            ));
        }
        let dto_header = take_string(table, "dto_header")?;
        let socketcand = take_string(table, "socketcand")?;
        let socketcand_channel = take_string(table, "socketcand_channel")?;
        let tx_id = take_integer(table, "tx_id")?;
        let rx_id = take_integer(table, "rx_id")?;
        let daq_event = take_integer(table, "daq_event")?;
        let address_extension = take_integer(table, "address_extension")?;
        let daq_timestamp = take_bool(table, "daq_timestamp")?;

        // 新表严格：不认识的键直接拒绝。旧表仍容忍未知键（新节不该炸旧程序）。
        let adapter_table = table.get("adapter");
        if adapter_table.is_some() && schema_version < 2 {
            return Err(ConfigError::AdapterRequiresV2 {
                found: schema_version,
            });
        }
        let (adapter, adapter_origins) = match adapter_table {
            Some(value) => parse_adapter_value(value)?,
            None => (AdapterProfile::default(), Vec::new()),
        };

        let mut origins = Origins::default();
        for (key, present) in [
            (
                "connection",
                channel.is_some() || replay.is_some() || xcp_udp.is_some() || socketcand.is_some(),
            ),
            ("xcp.tx_id", tx_id.is_some()),
            ("xcp.rx_id", rx_id.is_some()),
            ("xcp.daq_event", daq_event.is_some()),
            ("xcp.address_extension", address_extension.is_some()),
            ("xcp.daq_timestamp", daq_timestamp.is_some()),
        ] {
            if present {
                origins.set(key, Origin::File);
            }
        }
        for (key, _) in &adapter_origins {
            origins.set(key, Origin::File);
        }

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
            global_ctr,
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
            adapter,
        };
        config.validate()?;
        Ok(ResolvedConfig { config, origins })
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

/// 一个有效值是从哪一层来的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// 内置默认值。
    Default,
    /// 配置文件。
    File,
    /// 显式命令行覆盖。
    Cli,
}

impl Origin {
    /// 稳定标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::File => "file",
            Self::Cli => "cli",
        }
    }
}

impl std::fmt::Display for Origin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// 每个有效配置项的来源层级。没有登记的项按 [默认值](Origin::Default) 读。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Origins {
    entries: BTreeMap<&'static str, Origin>,
}

impl Origins {
    fn set(&mut self, key: &'static str, origin: Origin) {
        self.entries.insert(key, origin);
    }

    /// 某个配置项的来源。未登记即默认值。
    pub fn get(&self, key: &str) -> Origin {
        self.entries.get(key).copied().unwrap_or(Origin::Default)
    }

    /// 全部已登记的项，顺序稳定。
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, Origin)> + '_ {
        self.entries.iter().map(|(key, origin)| (*key, *origin))
    }

    /// 命令行覆盖之后的来源层级：显式给出的项一律记 `cli`。
    fn overlaid(&self, cli: &CliOverrides) -> Self {
        let mut next = self.clone();
        if cli.connection.is_some() {
            next.set("connection", Origin::Cli);
        }
        if cli.xcp_udp_headered || cli.dto_header.is_some() {
            next.set("connection", Origin::Cli);
        }
        if cli.socketcand_channel.is_some() {
            next.set("connection", Origin::Cli);
        }
        for (key, present) in [
            ("xcp.tx_id", cli.tx_id.is_some()),
            ("xcp.rx_id", cli.rx_id.is_some()),
            ("xcp.daq_event", cli.daq_event.is_some()),
            ("xcp.address_extension", cli.address_extension.is_some()),
            ("xcp.daq_timestamp", cli.daq_timestamp),
        ] {
            if present {
                next.set(key, Origin::Cli);
            }
        }
        next
    }
}

/// 一份解析完成的配置连同每个有效值的来源层级。
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedConfig {
    config: BootConfig,
    origins: Origins,
}

impl ResolvedConfig {
    /// 生效配置。
    pub fn config(&self) -> &BootConfig {
        &self.config
    }

    /// 每个有效值的来源层级。
    pub fn origins(&self) -> &Origins {
        &self.origins
    }

    /// 取出有效配置。
    pub fn into_config(self) -> BootConfig {
        self.config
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
    /// 低版本文件带了 v2 才有的适配配置。
    #[error(
        "配置写着 schema_version = {found}，却带了 v2 才有的 [adapter]；请把 schema_version 改成 2（打开设备前就会拒绝，不会按 v1 静默解释）"
    )]
    AdapterRequiresV2 {
        /// 文件里写的版本。
        found: u32,
    },
    /// 适配配置的某个值不合法。
    #[error("适配配置无效：{message}")]
    BadAdapter {
        /// 由 `cal-core` 给出的字段路径与原因。
        message: String,
    },
    /// 新表里出现了不认识的键。
    #[error("配置表 [{table}] 不认识的键 {key}；可用：{allowed}")]
    UnknownKey {
        /// 表名（含字段项位置）。
        table: String,
        /// 不认识的键。
        key: String,
        /// 该表允许的键。
        allowed: String,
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

/// `[adapter]` 允许的键。**多于这些就拒绝**：适配配置写错键名会静默不生效。
const ADAPTER_KEYS: [&str; 5] = [
    "source_id",
    "timeout_ms",
    "reconnect_attempts",
    "reconnect_delay_ms",
    "fields",
];

/// `[[adapter.fields]]` 允许的键。必填八项，可选四项。
const FIELD_KEYS: [&str; 12] = [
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

/// 严格检查一张新表的键：不认识的直接点名拒绝。
fn strict_keys(
    table: &toml::Table,
    scope: &str,
    allowed: &[&'static str],
) -> Result<(), ConfigError> {
    for key in table.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ConfigError::UnknownKey {
                table: scope.to_owned(),
                key: key.clone(),
                allowed: allowed.join("、"),
            });
        }
    }
    Ok(())
}

fn bad(field: &str, message: impl Into<String>) -> ConfigError {
    ConfigError::BadAdapter {
        message: format!("{field} 无效：{}", message.into()),
    }
}

fn adapter_string(
    table: &toml::Table,
    key: &str,
    field: &str,
) -> Result<Option<String>, ConfigError> {
    match table.get(key) {
        None => Ok(None),
        Some(toml::Value::String(raw)) => Ok(Some(raw.clone())),
        Some(other) => Err(bad(
            field,
            format!("应为字符串，实际是{}", value_kind(other)),
        )),
    }
}

fn adapter_bool(table: &toml::Table, key: &str, field: &str) -> Result<Option<bool>, ConfigError> {
    match table.get(key) {
        None => Ok(None),
        Some(toml::Value::Boolean(raw)) => Ok(Some(*raw)),
        Some(other) => Err(bad(
            field,
            format!("应为布尔值，实际是{}", value_kind(other)),
        )),
    }
}

fn adapter_integer(
    table: &toml::Table,
    key: &str,
    field: &str,
) -> Result<Option<i64>, ConfigError> {
    match table.get(key) {
        None => Ok(None),
        Some(toml::Value::Integer(raw)) => Ok(Some(*raw)),
        Some(other) => Err(bad(field, format!("应为整数，实际是{}", value_kind(other)))),
    }
}

/// 系数与偏置在 TOML 里可能是整数也可能是浮点：两种都收，别的类型报。
fn adapter_number(table: &toml::Table, key: &str, field: &str) -> Result<Option<f64>, ConfigError> {
    match table.get(key) {
        None => Ok(None),
        Some(toml::Value::Integer(raw)) => Ok(Some(*raw as f64)),
        Some(toml::Value::Float(raw)) => Ok(Some(*raw)),
        Some(other) => Err(bad(field, format!("应为数值，实际是{}", value_kind(other)))),
    }
}

/// `[adapter]` 解析结果：有效配置加"哪些项来自文件"的键名表。
type ParsedAdapter = (AdapterProfile, Vec<(&'static str, Origin)>);

/// `[adapter]` 的严格解析。返回有效配置与"哪些项来自文件"的键名。
fn parse_adapter_value(value: &toml::Value) -> Result<ParsedAdapter, ConfigError> {
    let table = value.as_table().ok_or_else(|| {
        bad(
            "adapter",
            format!("应为表（[adapter]），实际是{}", value_kind(value)),
        )
    })?;
    strict_keys(table, "adapter", &ADAPTER_KEYS)?;

    let mut from_file: Vec<(&'static str, Origin)> = Vec::new();
    let source_id = match adapter_string(table, "source_id", "adapter.source_id")? {
        Some(raw) => {
            from_file.push(("adapter.source_id", Origin::File));
            SourceId::new(&raw).map_err(|err| bad("adapter.source_id", err.to_string()))?
        }
        None => SourceId::legacy_default(),
    };
    let timeout_ms = match adapter_integer(table, "timeout_ms", "adapter.timeout_ms")? {
        Some(raw) => {
            from_file.push(("adapter.timeout_ms", Origin::File));
            Some(parse_positive_u32(raw, "adapter.timeout_ms")?)
        }
        None => None,
    };
    let attempts = match adapter_integer(table, "reconnect_attempts", "adapter.reconnect_attempts")?
    {
        Some(raw) => {
            from_file.push(("adapter.reconnect_attempts", Origin::File));
            u8::try_from(raw).map_err(|_| {
                bad(
                    "adapter.reconnect_attempts",
                    format!("{raw} 超出范围 0..={}", u8::MAX),
                )
            })?
        }
        None => 0,
    };
    let delay_ms = match adapter_integer(table, "reconnect_delay_ms", "adapter.reconnect_delay_ms")?
    {
        Some(raw) => {
            from_file.push(("adapter.reconnect_delay_ms", Origin::File));
            u32::try_from(raw).map_err(|_| {
                bad(
                    "adapter.reconnect_delay_ms",
                    format!("{raw} 超出范围 0..={}", u32::MAX),
                )
            })?
        }
        None => 0,
    };
    let reconnect =
        ReconnectPolicy::new(attempts, delay_ms).map_err(|err| ConfigError::BadAdapter {
            message: err.to_string(),
        })?;

    let fields = match table.get("fields") {
        None => Vec::new(),
        Some(value) => {
            from_file.push(("adapter.fields", Origin::File));
            let items = value.as_array().ok_or_else(|| {
                bad(
                    "adapter.fields",
                    format!(
                        "应为表数组（[[adapter.fields]]），实际是{}",
                        value_kind(value)
                    ),
                )
            })?;
            let mut fields = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                fields.push(parse_field(item, index)?);
            }
            fields
        }
    };
    let fields = FieldMap::new(fields).map_err(|err| ConfigError::BadAdapter {
        message: err.to_string(),
    })?;
    let adapter = AdapterProfile::new(source_id, timeout_ms, reconnect, fields).map_err(|err| {
        ConfigError::BadAdapter {
            message: err.to_string(),
        }
    })?;
    Ok((adapter, from_file))
}

/// 一个 `[[adapter.fields]]` 项。必填八项缺一即拒。
fn parse_field(value: &toml::Value, index: usize) -> Result<FieldSpec, ConfigError> {
    let scope = format!("adapter.fields[{index}]");
    let table = value.as_table().ok_or_else(|| {
        bad(
            &scope,
            format!("应为表（[[adapter.fields]]），实际是{}", value_kind(value)),
        )
    })?;
    strict_keys(table, &scope, &FIELD_KEYS)?;

    let required_string = |key: &str| -> Result<String, ConfigError> {
        adapter_string(table, key, &format!("{scope}.{key}"))?
            .ok_or_else(|| bad(&format!("{scope}.{key}"), "必填项缺失"))
    };
    let required_bool = |key: &str| -> Result<bool, ConfigError> {
        adapter_bool(table, key, &format!("{scope}.{key}"))?
            .ok_or_else(|| bad(&format!("{scope}.{key}"), "必填项缺失"))
    };
    let required_integer = |key: &str| -> Result<i64, ConfigError> {
        adapter_integer(table, key, &format!("{scope}.{key}"))?
            .ok_or_else(|| bad(&format!("{scope}.{key}"), "必填项缺失"))
    };

    let id = required_string("id")?;
    let can_id = required_integer("can_id")?;
    let extended = required_bool("extended")?;
    let frame_len = required_integer("frame_len")?;
    let start_bit = required_integer("start_bit")?;
    let width = required_integer("width")?;
    let endian_raw = required_string("endian")?;
    let signed = required_bool("signed")?;

    // 标识符范围走 `bus::CanId` 构造器校验：这是全仓唯一的 CAN 标识符构造点。
    let can_id = can_id_checked(can_id, extended, &format!("{scope}.can_id"))?;
    let frame_len = u8::try_from(frame_len).map_err(|_| {
        bad(
            &format!("{scope}.frame_len"),
            format!("{frame_len} 超出 0..=64"),
        )
    })?;
    let start_bit = u16::try_from(start_bit).map_err(|_| {
        bad(
            &format!("{scope}.start_bit"),
            format!("{start_bit} 超出 0..=65535"),
        )
    })?;
    let width = u8::try_from(width)
        .map_err(|_| bad(&format!("{scope}.width"), format!("{width} 超出 1..=64")))?;
    let endian = parse_endian(&endian_raw, &format!("{scope}.endian"))?;
    let scale = adapter_number(table, "scale", &format!("{scope}.scale"))?;
    let offset = adapter_number(table, "offset", &format!("{scope}.offset"))?;
    let mux_id = adapter_string(table, "mux_id", &format!("{scope}.mux_id"))?;
    let mux_value = adapter_integer(table, "mux_value", &format!("{scope}.mux_value"))?;

    FieldSpec::new(FieldSpecInput {
        id,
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
    })
    .map_err(|err: FieldError| ConfigError::BadAdapter {
        message: err.to_string(),
    })
}

/// 用 `bus::CanId` 的构造器校验标准/扩展范围。
fn can_id_checked(raw: i64, extended: bool, field: &str) -> Result<u32, ConfigError> {
    let value =
        u32::try_from(raw).map_err(|_| bad(field, format!("{raw} 超出范围 0..={}", u32::MAX)))?;
    if extended {
        openape_bus::CanId::extended(value)
            .map(|id| id.raw())
            .ok_or_else(|| {
                bad(
                    field,
                    format!("{value:#x} 超出 29 位扩展帧范围（0x00000000..=0x1FFFFFFF）"),
                )
            })
    } else {
        let small = u16::try_from(value).map_err(|_| {
            bad(
                field,
                format!("{value:#x} 超出 11 位标准帧范围（0x000..=0x7FF）"),
            )
        })?;
        openape_bus::CanId::standard(small)
            .map(|id| id.raw())
            .ok_or_else(|| {
                bad(
                    field,
                    format!("{value:#x} 超出 11 位标准帧范围（0x000..=0x7FF）"),
                )
            })
    }
}

fn parse_endian(raw: &str, field: &str) -> Result<ByteOrder, ConfigError> {
    match raw {
        "little" => Ok(ByteOrder::Little),
        "big" => Ok(ByteOrder::Big),
        _ => Err(bad(field, format!("\"{raw}\" 只能是 little 或 big"))),
    }
}

fn parse_positive_u32(raw: i64, field: &str) -> Result<u32, ConfigError> {
    let value =
        u32::try_from(raw).map_err(|_| bad(field, format!("{raw} 超出范围 1..={}", u32::MAX)))?;
    if value == 0 {
        return Err(bad(field, "必须是正的毫秒数"));
    }
    Ok(value)
}

/// TOML 里的字符串字面量。规范化文本与工具输出都用它，避免两处各写一套转义。
fn quote(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn endian_label(endian: ByteOrder) -> &'static str {
    match endian {
        ByteOrder::Little => "little",
        ByteOrder::Big => "big",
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

    #[test]
    fn global_ctr_is_explicit_and_bound_to_one_peer() {
        let base = "schema_version=2\nxcp_udp='127.0.0.1:5555'\n";
        let flag = "xcp_udp_global_ctr=true\n";
        assert!(BootConfig::from_toml(&format!("{base}{flag}")).is_err());
        let plain = BootConfig::from_toml(&format!("{base}xcp_udp_headered=true")).unwrap();
        let ordered = BootConfig::from_toml(&format!("{base}{flag}xcp_udp_headered=true")).unwrap();
        assert!(ordered.global_ctr());
        assert_eq!(
            plain.classify(&ordered),
            openape_session::ChangeClass::Reconnect
        );
        assert_eq!(BootConfig::from_toml(&ordered.to_toml()).unwrap(), ordered);
        let cli = CliOverrides {
            connection: Some(ConnectionOverride::XcpUdp {
                peer: "127.0.0.1:5556".into(),
            }),
            ..Default::default()
        };
        assert!(!ordered.with_overrides(&cli).unwrap().global_ctr());
    }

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
        assert!(
            err.to_string().contains("schema_version = 2"),
            "缺版本要提示当前支持的版本：{err}"
        );

        let err = BootConfig::from_toml("schema_version = 3\n").expect_err("高版本必须报");
        assert_eq!(
            err,
            ConfigError::VersionTooNew {
                found: 3,
                supported: 2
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

    /// v2 适配配置的黄金样本：连接、字段映射、字节序、缩放、复用都在里面。
    const ADAPTER_GOLDEN: &str = r#"
schema_version = 2

channel = "vcan0"

[adapter]
source_id = "adapter-a"
timeout_ms = 120
reconnect_attempts = 3
reconnect_delay_ms = 50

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
offset = 3.0

[[adapter.fields]]
id = "mode"
can_id = 0x123
extended = false
frame_len = 8
start_bit = 16
width = 8
endian = "little"
signed = false

[[adapter.fields]]
id = "torque"
can_id = 0x123
extended = false
frame_len = 8
start_bit = 24
width = 16
endian = "big"
signed = true
mux_id = "mode"
mux_value = 1
"#;

    #[test]
    fn a_v2_file_carries_the_adapter_profile_and_field_mapping() {
        let config = BootConfig::from_toml(ADAPTER_GOLDEN).expect("v2 必须能读");
        assert_eq!(config.schema_version(), 2);
        let adapter = config.adapter();
        assert_eq!(adapter.source_id().as_str(), "adapter-a");
        assert_eq!(adapter.timeout_ms(), Some(120));
        assert_eq!(adapter.reconnect().attempts(), 3);
        assert_eq!(adapter.reconnect().delay_ms(), 50);
        assert_eq!(adapter.reconnect().budget_ms(), Some(150));
        let fields = adapter.fields().fields();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0].id().as_str(), "rpm");
        assert_eq!(fields[0].can_id(), 0x123);
        assert_eq!(fields[0].scale(), 0.5);
        assert_eq!(fields[0].offset(), 3.0);
        assert_eq!(fields[1].endian(), ByteOrder::Little);
        assert!(fields[1].mux().is_none(), "无条件字段不带复用选择器");
        assert_eq!(fields[2].endian(), ByteOrder::Big);
        assert!(fields[2].signed());
        assert_eq!(
            fields[2].mux().expect("带复用").id().as_str(),
            "mode",
            "复用选择器按同帧的字段标识引用"
        );
        assert_eq!(fields[2].mux().expect("带复用").value(), 1);
    }

    #[test]
    fn a_default_adapter_profile_leaves_the_legacy_projection() {
        let config =
            BootConfig::from_toml("schema_version = 1\nchannel = \"vcan0\"\n").expect("v1 仍可读");
        assert_eq!(config.schema_version(), 1, "旧版配置原样保留版本号");
        assert_eq!(
            config.adapter().source_id().as_str(),
            "default",
            "没有 [adapter] 时按旧单源投影"
        );
        assert_eq!(config.adapter().timeout_ms(), None, "超时沿用会话默认");
        assert!(!config.adapter().reconnect().is_enabled(), "重连默认 0 次");
        assert!(config.adapter().fields().is_empty());
    }

    #[test]
    fn a_v1_file_that_carries_adapter_config_is_refused_before_any_device_is_opened() {
        let text = ADAPTER_GOLDEN.replace("schema_version = 2", "schema_version = 1");
        let err = BootConfig::from_toml(&text).expect_err("v1 带 adapter 必须拒");
        assert!(
            matches!(&err, ConfigError::AdapterRequiresV2 { found: 1 }),
            "{err:?}"
        );
        assert!(
            err.to_string().contains("请把 schema_version 改成 2"),
            "{err}"
        );
        assert!(
            err.to_string().contains("不会按 v1 静默解释"),
            "要说明白不是静默降级：{err}"
        );
    }

    #[test]
    fn the_new_tables_refuse_unknown_keys_and_name_what_is_allowed() {
        let adapter_unknown = ADAPTER_GOLDEN.replace("source_id = ", "sourceid = ");
        let err = BootConfig::from_toml(&adapter_unknown).expect_err("未知键必须拒");
        assert!(matches!(&err, ConfigError::UnknownKey { .. }), "{err:?}");
        let text = err.to_string();
        assert!(text.contains("sourceid"), "要点名不认识的键：{text}");
        assert!(text.contains("reconnect_attempts"), "要列出可用键：{text}");

        let field_unknown =
            ADAPTER_GOLDEN.replace("frame_len = 8", "frame_len = 8\nfuture_key = 1");
        let err = BootConfig::from_toml(&field_unknown).expect_err("字段项未知键必须拒");
        assert!(matches!(&err, ConfigError::UnknownKey { .. }), "{err:?}");
        assert!(err.to_string().contains("future_key"), "{err}");
        assert!(err.to_string().contains("adapter.fields[0]"), "{err}");
    }

    #[test]
    fn every_required_field_item_is_required() {
        for missing in [
            "id",
            "can_id",
            "extended",
            "frame_len",
            "start_bit",
            "width",
            "endian",
            "signed",
        ] {
            let text = ADAPTER_GOLDEN
                .lines()
                .filter(|line| !line.trim_start().starts_with(&format!("{missing} =")))
                .collect::<Vec<_>>()
                .join("\n");
            let err = BootConfig::from_toml(&text).expect_err("缺必填项必须拒");
            assert!(
                err.to_string().contains(missing),
                "错误要指出缺哪一项 {missing}：{err}"
            );
        }
    }

    #[test]
    fn bad_adapter_values_name_the_field_and_the_reason() {
        let cases = [
            ("can_id = 0x123", "can_id = 0x800", "11 位标准帧"),
            ("frame_len = 8", "frame_len = 65", "frame_len"),
            ("width = 16", "width = 65", "width"),
            ("start_bit = 16", "start_bit = 63", "越过帧长"),
            ("endian = \"little\"", "endian = \"middle\"", "little"),
            ("scale = 0.5", "scale = true", "应为数值"),
            (
                "reconnect_attempts = 3",
                "reconnect_attempts = 300",
                "reconnect_attempts",
            ),
            ("reconnect_delay_ms = 50", "reconnect_delay_ms = 0", "正数"),
            ("timeout_ms = 120", "timeout_ms = 0", "正的"),
        ];
        for (from, to, expect) in cases {
            let text = ADAPTER_GOLDEN.replace(from, to);
            let err = BootConfig::from_toml(&text).expect_err("非法值必须拒");
            assert!(err.to_string().contains(expect), "{to} → {err}");
        }
    }

    #[test]
    fn mux_pairs_must_be_given_together_and_refer_to_a_field_in_the_same_frame() {
        let only_id = ADAPTER_GOLDEN.replace("mux_value = 1\n", "");
        let err = BootConfig::from_toml(&only_id).expect_err("只给 mux_id 必须拒");
        assert!(err.to_string().contains("mux_value"), "{err}");

        let unknown = ADAPTER_GOLDEN.replace("mux_id = \"mode\"", "mux_id = \"absent\"");
        let err = BootConfig::from_toml(&unknown).expect_err("引用不存在的字段必须拒");
        assert!(err.to_string().contains("absent"), "{err}");

        let too_big = ADAPTER_GOLDEN.replace("mux_value = 1", "mux_value = 256");
        let err = BootConfig::from_toml(&too_big).expect_err("选择值装不下必须拒");
        assert!(err.to_string().contains("不可表示"), "{err}");
    }

    #[test]
    fn the_emitted_document_is_version_2_and_round_trips_to_the_same_digest() {
        let config = BootConfig::from_toml(ADAPTER_GOLDEN).expect("v2 必须能读");
        let emitted = config.to_toml();
        assert!(
            emitted.starts_with("schema_version = 2\n"),
            "工具输出一律写 v2：{emitted}"
        );
        assert!(emitted.contains("[adapter]"), "{emitted}");
        assert!(emitted.contains("[[adapter.fields]]"), "{emitted}");
        let reread = BootConfig::from_toml(&emitted).expect("自己写的必须读得回来");
        assert_eq!(reread, config, "写出去再读回来要一字不差");
        assert_eq!(reread.digest(), config.digest(), "摘要要稳");
        assert_eq!(reread.adapter().fields().len(), 3);
    }

    #[test]
    fn an_old_v1_only_reader_refuses_the_emitted_v2_document() {
        // 旧二进制的版本判据是"高于自己支持的版本就拒"（当时的 SCHEMA_VERSION = 1）。
        // 这里复刻那条判据：v2 文档在旧程序上必然被拒绝，不会静默忽略新节。
        let emitted = BootConfig::from_toml(ADAPTER_GOLDEN)
            .expect("v2 必须能读")
            .to_toml();
        let version = emitted
            .lines()
            .find_map(|line| line.strip_prefix("schema_version = "))
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .expect("输出里要有版本号");
        assert_eq!(version, SCHEMA_VERSION);
        let legacy_supported = LEGACY_SCHEMA_VERSION;
        assert!(
            version > legacy_supported,
            "旧程序按 schema_version > 1 拒绝，v2 必须挡住"
        );
    }

    #[test]
    fn the_digest_ignores_comments_whitespace_and_the_version_label() {
        let plain = BootConfig::from_toml(ADAPTER_GOLDEN).expect("v2 必须能读");
        let commented = BootConfig::from_toml(&format!(
            "# 现场手写的一份配置\n{ADAPTER_GOLDEN}\n\n# 末尾注释\n"
        ))
        .expect("注释不影响解析");
        assert_eq!(plain.digest(), commented.digest(), "注释与空白不进摘要");
        let spacer = ADAPTER_GOLDEN.replace("signed = false", "signed   =   false");
        let spaced = BootConfig::from_toml(&spacer).expect("多余空白不影响解析");
        assert_eq!(plain.digest(), spaced.digest());

        let v1 = BootConfig::from_toml(
            "schema_version = 1\nchannel = \"vcan0\"\ntx_id = 0x600\nrx_id = 0x601\n",
        )
        .expect("v1");
        let v2 = BootConfig::from_toml(
            "schema_version = 2\nchannel = \"vcan0\"\ntx_id = 0x600\nrx_id = 0x601\n",
        )
        .expect("v2");
        assert_eq!(v1.digest(), v2.digest(), "版本标签不是生效值，不进摘要");
        assert_eq!(v1.classify(&v2), ChangeClass::Unchanged);
    }

    use openape_session::ChangeClass;

    #[test]
    fn the_strictest_change_wins() {
        let base = BootConfig::from_toml(ADAPTER_GOLDEN).expect("v2 必须能读");

        // 同值：连重排与注释都不算改动。
        assert_eq!(base.classify(&base.clone()), ChangeClass::Unchanged);

        // 只换字段映射：样本边界可以切换。
        let mapping = BootConfig::from_toml(&ADAPTER_GOLDEN.replace("scale = 0.5", "scale = 0.25"))
            .expect("合法");
        assert_eq!(base.classify(&mapping), ChangeClass::Mapping);

        // DAQ 装配也能在线重建。
        let daq = BootConfig::from_toml(
            &ADAPTER_GOLDEN.replace("channel = \"vcan0\"", "channel = \"vcan0\"\ndaq_event = 2"),
        )
        .expect("合法");
        assert_eq!(base.classify(&daq), ChangeClass::Mapping);

        // 来源、标识符、传输开关、接收头与连接参数变动都要求断开。
        for (from, to) in [
            ("channel = \"vcan0\"", "channel = \"can9\""),
            ("source_id = \"adapter-a\"", "source_id = \"adapter-b\""),
            ("timeout_ms = 120", "timeout_ms = 90"),
            ("reconnect_attempts = 3", "reconnect_attempts = 4"),
            ("reconnect_delay_ms = 50", "reconnect_delay_ms = 60"),
        ] {
            let changed = BootConfig::from_toml(&ADAPTER_GOLDEN.replace(from, to)).expect("合法");
            assert_eq!(
                base.classify(&changed),
                ChangeClass::Reconnect,
                "{to} 要求断开"
            );
        }
        let udp = BootConfig::from_toml(
            "schema_version = 2\nxcp_udp = \"127.0.0.1:5555\"\ndto_header = \"xcplite\"\n",
        )
        .expect("合法");
        let switched = BootConfig::from_toml(
            "schema_version = 2\nxcp_udp = \"127.0.0.1:5555\"\ndto_header = \"standard\"\n",
        )
        .expect("合法");
        assert_eq!(
            udp.classify(&switched),
            ChangeClass::Reconnect,
            "接收头变动要求断开"
        );
        let tx = BootConfig::from_toml(
            &ADAPTER_GOLDEN.replace("channel = \"vcan0\"", "channel = \"vcan0\"\ntx_id = 0x611"),
        )
        .expect("合法");
        assert_eq!(
            base.classify(&tx),
            ChangeClass::Reconnect,
            "CAN 标识符变动要求断开"
        );

        // 同时改了映射与连接：按更严的报。
        let both = BootConfig::from_toml(
            &ADAPTER_GOLDEN
                .replace("scale = 0.5", "scale = 0.25")
                .replace("channel = \"vcan0\"", "channel = \"can9\""),
        )
        .expect("合法");
        assert_eq!(base.classify(&both), ChangeClass::Reconnect);
    }

    #[test]
    fn provenance_names_the_layer_each_value_came_from() {
        let path = temp_file(
            "origins",
            "schema_version = 2\nchannel = \"filecan\"\ntx_id = 0x100\n\n[adapter]\nsource_id = \"from-file\"\n",
        );
        let cli = CliOverrides {
            tx_id: Some(0x200),
            ..CliOverrides::default()
        };
        let resolved = BootConfig::resolve_with_origins(Some(&path), &cli).expect("文件加覆盖");
        let origins = resolved.origins();
        assert_eq!(origins.get("connection"), Origin::File);
        assert_eq!(origins.get("xcp.tx_id"), Origin::Cli, "显式覆盖压过文件");
        assert_eq!(origins.get("adapter.source_id"), Origin::File);
        assert_eq!(origins.get("xcp.rx_id"), Origin::Default, "没写就是默认值");
        assert_eq!(origins.get("adapter.fields"), Origin::Default);
        assert_eq!(resolved.config().xcp().tx_id, 0x200);
        assert_eq!(
            resolved.config().adapter().source_id().as_str(),
            "from-file"
        );
    }

    #[test]
    fn a_new_table_survives_a_rejected_replacement_untouched() {
        let mut current = BootConfig::from_toml(ADAPTER_GOLDEN).expect("v2 必须能读");
        let before = current.clone();
        let bad = format!("{ADAPTER_GOLDEN}\n[adapter]\n").replace("channel = \"vcan0\"", "");
        current
            .replace_from_toml(&bad, &CliOverrides::default())
            .expect_err("重复的 [adapter] 表必须拒");
        assert_eq!(current, before);
        assert_eq!(current.adapter().fields().len(), 3);
    }
}
