//! 能力表：按来源逐项声明枚举、原始收发、XCP 命令、DTO、解析值与写入。
//!
//! 这张表是全仓能力判定的唯一依据。上层一律按 [`Capability`] 查表：没声明
//! 的能力拒绝调用，也不猜"大概是空的"。厂商与后端的差别只在两处落地——本层
//! 的登记，以及各后端/适配器自己的实现；`session`、界面与 CLI 不写
//! `if backend == "zlg"` 这种分支。
//!
//! 登记内容分三组：
//!
//! - 硬件后端：来自 [`crate::backend`] 的工厂注册表，枚举能力按后端真正能做
//!   什么填（ZLG 的 SDK 没有非侵入发现接口，就不声明枚举）。
//! - 描述文件：来自 [`crate::descriptors`]，ELF 只按地址给类型，A2L 另给物理
//!   值语义与量程。
//! - 中继与原生协议：回放、UDP、socketcand 与原生 XCP 设备由启动层注入，
//!   在这里单点登记，免得能力表在四处各写一半。

use std::sync::OnceLock;

use openape_cal_core::adapter::{
    Capability, CapabilitySet, CapabilityTable, SourceDescriptor, SourceId, UnsupportedCapability,
};
use openape_diag::{Domain, Fault, FaultCode, Severity};

use crate::backend::Backend;

/// 来源标识。一经发布不改名：持久配置按它引用来源。
pub mod sources {
    /// 旧单源的固定投影。
    pub const LEGACY_DEFAULT: &str = "default";
    /// XCP-on-Ethernet（UDP 包伪装成帧，走 Bus 接缝）。
    pub const XCP_UDP: &str = "xcp-udp";
    /// socketcand 守护进程暴露的远端 SocketCAN。
    pub const SOCKETCAND: &str = "socketcand";
    /// 日志回放（只读）。
    pub const REPLAY: &str = "replay";
    /// 原生协议 XCP 设备：设备自己就说 CONNECT/DAQ/SHORT_UP。
    pub const XCP_NATIVE: &str = "xcp-native";
    /// DBC 绑定的已解析信号值。
    pub const DBC: &str = "dbc";
}

/// 无法缓存时也安全：表是纯数据。
static TABLE: OnceLock<CapabilityTable> = OnceLock::new();

/// 全仓能力表。首次查询时建一次。
pub fn table() -> &'static CapabilityTable {
    TABLE.get_or_init(build)
}

/// 建表。单测直接调它，避免与缓存互相影响。
pub fn build() -> CapabilityTable {
    let mut table = CapabilityTable::new();
    // 表由常量拼成，重复登记只可能是本文件的笔误；下面每条都登记一次。
    for descriptor in crate::backend::sources()
        .into_iter()
        .chain(crate::descriptors::sources())
        .chain(relay_sources())
    {
        if let Err(err) = table.declare(descriptor) {
            panic!("能力表登记冲突：{err}");
        }
    }
    table
}

/// 中继与原生协议来源：启动层注入，能力在这里单点声明。
fn relay_sources() -> Vec<SourceDescriptor> {
    let frame_relay = CapabilitySet::of([
        Capability::RawReceive,
        Capability::RawTransmit,
        Capability::XcpCommands,
        Capability::DtoStream,
    ]);
    vec![
        SourceDescriptor::new(
            SourceId::constant(sources::XCP_UDP),
            "XCP-on-UDP",
            frame_relay.clone(),
        ),
        SourceDescriptor::new(
            SourceId::constant(sources::SOCKETCAND),
            "socketcand",
            frame_relay,
        ),
        // 回放是单向观察：日志里的帧能收能解，但发不出去，也不建链。
        SourceDescriptor::new(
            SourceId::constant(sources::REPLAY),
            "日志回放",
            CapabilitySet::of([Capability::RawReceive, Capability::DtoStream]),
        ),
        // 原生协议设备没有帧可中转：只有命令与 DTO 两条。
        SourceDescriptor::new(
            SourceId::constant(sources::XCP_NATIVE),
            "原生 XCP 设备",
            CapabilitySet::of([Capability::XcpCommands, Capability::DtoStream]),
        ),
        // DBC 绑定出的已解析信号值由 daemon 启动装载，能力声明仍归这里。
        SourceDescriptor::new(
            SourceId::constant(sources::DBC),
            "DBC 绑定",
            CapabilitySet::of([Capability::SignalValues]),
        ),
    ]
}

/// 某项能力没被声明时的故障。
pub fn unsupported(err: &UnsupportedCapability) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Session, openape_session::seq::CAPABILITY),
        Severity::Error,
        err.to_string(),
    )
    .with_context("source", err.source().to_string())
    .with_context("capability", err.capability().label())
    .with_hint("按能力表降级：换一个声明了这项能力的来源，或别调这项能力")
}

/// 要求来源具备一项能力；没声明一律拒绝调用。
pub fn require(source: &SourceId, capability: Capability) -> Result<(), Fault> {
    table()
        .require(source, capability)
        .map_err(|err| unsupported(&err))
}

/// 硬件后端对应的来源标识。
pub fn channel_source(backend: Backend) -> SourceId {
    SourceId::new(backend.label()).unwrap_or_else(|err| panic!("后端名必须能当来源标识：{err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_declared_source_id_is_a_valid_identifier() {
        for descriptor in table().iter() {
            assert_eq!(
                SourceId::new(descriptor.id().as_str()).expect("登记过的标识必须合法"),
                *descriptor.id()
            );
            assert!(
                !descriptor.label().is_empty(),
                "{} 缺显示名",
                descriptor.id()
            );
        }
    }

    #[test]
    fn hardware_backends_only_claim_enumeration_where_the_sdk_can() {
        let socketcan = channel_source(Backend::SocketCan);
        assert!(
            table()
                .capabilities(&socketcan)
                .contains(Capability::RawReceive),
            "硬件后端都收得出发帧"
        );
        assert_eq!(
            table()
                .capabilities(&socketcan)
                .contains(Capability::Enumerate),
            Backend::SocketCan.supports_enumeration(),
            "枚举能力要跟后端自己说的一致"
        );
        let zlg = channel_source(Backend::Zlg);
        assert!(
            !table().capabilities(&zlg).contains(Capability::Enumerate),
            "ZLG 的 SDK 没有非侵入发现接口，不能声明枚举"
        );
    }

    #[test]
    fn undeclared_capabilities_are_refused_with_a_fault_that_names_both_sides() {
        let replay = SourceId::constant(sources::REPLAY);
        assert!(require(&replay, Capability::RawReceive).is_ok());
        let fault = require(&replay, Capability::RawTransmit).expect_err("回放发不出帧");
        assert_eq!(fault.code().domain(), Domain::Session);
        assert!(fault.message().contains("raw_transmit"), "{fault}");
        assert!(fault.hint().is_some());
    }

    #[test]
    fn native_protocol_sources_have_no_frame_capabilities() {
        let native = SourceId::constant(sources::XCP_NATIVE);
        let caps = table().capabilities(&native);
        assert!(caps.contains(Capability::XcpCommands));
        assert!(caps.contains(Capability::DtoStream));
        assert!(
            !caps.contains(Capability::RawReceive),
            "原生协议设备没有帧，不声明原始帧能力"
        );
    }

    #[test]
    fn descriptors_separate_write_from_physical_value_semantics() {
        let elf = SourceId::constant("elf");
        let a2l = SourceId::constant("a2l");
        assert!(table().capabilities(&elf).contains(Capability::Write));
        assert!(
            !table()
                .capabilities(&elf)
                .contains(Capability::SignalValues),
            "ELF 只有地址与类型，没有换算语义（D-13）"
        );
        assert!(
            table()
                .capabilities(&a2l)
                .contains(Capability::SignalValues)
        );
        assert!(table().capabilities(&a2l).contains(Capability::Write));
    }

    #[test]
    fn the_legacy_single_source_is_registered_as_a_fixed_projection() {
        let legacy = SourceId::legacy_default();
        assert_eq!(legacy.as_str(), sources::LEGACY_DEFAULT);
        // 旧单源本身不是能力来源，表里查不到它——它是流上的标识，不是设备。
        assert!(table().get(&legacy).is_none());
    }
}
