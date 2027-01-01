//! 按配置选总线后端。**这是全仓唯一按名字指认后端的位置**（[D-17]）。
//!
//! 上层只看 [`Bus`] 与 [`BusCapabilities`]：加一种硬件 = 这里加一个分支，
//! `xcp`、`session`、界面与 CLI 一行都不改。平台差异也收在这里——选了
//! Windows 专用的后端而当前平台没有，错误由后端自己给出，上层不写 `cfg!`。
//!
//! [D-17]: ../../../docs/decisions.md#d-17-crate-分档与依赖方向

use std::sync::Arc;

use openape_bus::Bus;
use openape_cal_core::adapter::{
    Capability, CapabilitySet, EnumerationOutcome, SourceDescriptor, SourceId,
};
use openape_diag::{Domain, Fault, FaultCode, Severity};

/// 配置里写的后端名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// Linux SocketCAN（含 vcan）。
    SocketCan,
    /// 周立功 CAN-FD 卡，仅 Windows。
    Zlg,
}

use crate::DeviceLock;
use openape_bus::{BackendFactory, BusCapabilities, BusError, CanFrame};
use openape_session::{ChannelProbe, Session, SessionConfig};
use std::time::Duration;

struct SocketCan;
struct Zlg;
#[cfg(not(target_os = "linux"))]
impl BackendFactory for SocketCan {
    fn supports_enumeration(&self) -> bool {
        false
    }
    fn name(&self) -> &'static str {
        "socketcan"
    }
    fn enumerate(&self) -> Vec<String> {
        Vec::new()
    }
    fn open(&self, channel: &str) -> Result<Arc<dyn Bus>, Fault> {
        Err(unknown_channel(
            channel,
            "SocketCAN 仅在 Linux 可用，请选择本机支持的后端",
        ))
    }
}
#[cfg(target_os = "linux")]
impl BackendFactory for SocketCan {
    fn name(&self) -> &'static str {
        openape_bus_socketcan::BACKEND
    }
    fn enumerate(&self) -> Vec<String> {
        openape_bus_socketcan::available_channels()
    }
    fn open(&self, channel: &str) -> Result<Arc<dyn Bus>, Fault> {
        Ok(Arc::new(openape_bus_socketcan::SocketCanBus::open(
            channel,
        )?))
    }
}
impl BackendFactory for Zlg {
    fn supports_enumeration(&self) -> bool {
        false
    }
    fn name(&self) -> &'static str {
        openape_bus_zlg::BACKEND
    }
    fn enumerate(&self) -> Vec<String> {
        // SDK 尚无非侵入发现接口，不能将默认端口冒充在线硬件。
        Vec::new()
    }
    fn canonical_channel(&self, channel: &str) -> Result<String, Fault> {
        Ok(format!("zlg:{}", zlg_index(channel)?))
    }
    fn open(&self, channel: &str) -> Result<Arc<dyn Bus>, Fault> {
        let config = openape_bus_zlg::ZlgConfig::default_for(zlg_index(channel)?);
        Ok(Arc::new(openape_bus_zlg::ZlgBus::open(channel, config)?))
    }
}
fn zlg_index(channel: &str) -> Result<u32, Fault> {
    openape_bus_zlg::ZlgBus::parse_channel(channel)
        .ok_or_else(|| unknown_channel(channel, "周立功通道写成 `zlg:0` 或 `zlgbus0`"))
}

type Registration<'a> = (Backend, &'a dyn BackendFactory, &'a [&'a str]);
const FACTORIES: &[Registration<'static>] = &[
    (Backend::SocketCan, &SocketCan, &["can", "vcan"]),
    (Backend::Zlg, &Zlg, &[]),
];
/// 默认硬件后端。
pub fn default_backend() -> Backend {
    if cfg!(windows) {
        Backend::Zlg
    } else {
        Backend::SocketCan
    }
}

/// 硬件后端的能力声明：能力表按工厂注册表逐项填写。
///
/// 枚举只在后端真的能枚举时声明——ZLG 的 SDK 没有非侵入发现接口，声明了
/// 就等于让上层去调一个必失败的能力。显示名也在这里给，厂商差异只出现在
/// 本层（装配）与具体适配器里。
pub fn sources() -> Vec<SourceDescriptor> {
    FACTORIES
        .iter()
        .map(|(backend, factory, _)| {
            let mut capabilities = CapabilitySet::of([
                Capability::RawReceive,
                Capability::RawTransmit,
                Capability::XcpCommands,
                Capability::DtoStream,
            ]);
            if factory.supports_enumeration() {
                capabilities.insert(Capability::Enumerate);
            }
            SourceDescriptor::new(
                SourceId::constant(factory.name()),
                display_name(*backend),
                capabilities,
            )
        })
        .collect()
}

/// 后端在界面上的名字。
fn display_name(backend: Backend) -> &'static str {
    match backend {
        Backend::SocketCan => "SocketCAN",
        Backend::Zlg => "周立功 CAN-FD",
    }
}
impl Backend {
    /// 全部硬件后端，顺序与工厂注册表一致。
    pub const ALL: [Self; 2] = [Self::SocketCan, Self::Zlg];

    /// 解析配置，未知名字拒绝打开。
    pub fn parse(name: &str) -> Option<Self> {
        let key = name.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Some(default_backend());
        }
        FACTORIES
            .iter()
            .find(|(_, f, a)| f.name() == key || a.contains(&key.as_str()))
            .map(|entry| entry.0)
    }
    #[allow(clippy::expect_used)] // 注册表由编译期常量定义，完整性由单测覆盖。
    fn factory(self) -> &'static dyn BackendFactory {
        FACTORIES
            .iter()
            .find(|entry| entry.0 == self)
            .expect("后端须注册")
            .1
    }
    /// 规范名。
    pub fn label(self) -> &'static str {
        self.factory().name()
    }
    /// 区分无法自动发现与在线通道为空。
    pub fn supports_enumeration(self) -> bool {
        self.factory().supports_enumeration()
    }
    /// 枚举指定后端。
    pub fn enumerate(self) -> Vec<String> {
        self.factory().enumerate()
    }

    /// 枚举结果，三种状态不合并。
    ///
    /// 后端声明不支持枚举时返回 [`EnumerationOutcome::Unsupported`]——这与
    /// "枚举成功但没有在线通道"（空列表）以及"打开失败"是三件不同的事，界面
    /// 与脚本据此给出的下一步也不同。打开具体通道失败走 [`Self::probe`] 与
    /// [`open`]，拿到的是一条故障，不混进通道列表。
    pub fn enumerate_outcome(self) -> EnumerationOutcome {
        let factory = self.factory();
        if !factory.supports_enumeration() {
            return EnumerationOutcome::unsupported(
                factory.name(),
                "该后端的 SDK 没有非侵入发现接口，只能按已知通道探测",
            );
        }
        EnumerationOutcome::Channels {
            source: factory.name().to_owned(),
            channels: factory.enumerate(),
        }
    }
    /// 探测独占设备。
    pub fn probe(self, channel: &str) -> Result<ChannelProbe, Fault> {
        let bus = open(self, channel)?;
        Ok(ChannelProbe {
            channel: channel.to_owned(),
            backend: bus.backend(),
            capabilities: bus.capabilities(),
        })
    }
}

// 字段按声明顺序释放，先关闭设备再释放锁。采集任务的 Arc 同样持锁。
struct OpenedBus {
    bus: Arc<dyn Bus>,
    _lock: DeviceLock,
}
#[async_trait::async_trait]
impl Bus for OpenedBus {
    fn backend(&self) -> &'static str {
        self.bus.backend()
    }
    fn channel(&self) -> &str {
        self.bus.channel()
    }
    fn capabilities(&self) -> BusCapabilities {
        self.bus.capabilities()
    }
    fn timestamp_origin(&self) -> Option<std::time::Instant> {
        self.bus.timestamp_origin()
    }
    async fn send(&self, frame: CanFrame) -> Result<(), BusError> {
        self.bus.send(frame).await
    }
    async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
        self.bus.recv(timeout).await
    }
}
fn acquire(factory: &dyn BackendFactory, channel: &str) -> Result<Arc<dyn Bus>, Fault> {
    let key = factory.canonical_channel(channel)?;
    let lock = DeviceLock::acquire(factory.name(), &key)?;
    let bus = factory.open(&key)?;
    Ok(Arc::new(OpenedBus { bus, _lock: lock }))
}
/// 只打开明确选择的后端，不试开其他设备。
pub fn open(backend: Backend, channel: &str) -> Result<Arc<dyn Bus>, Fault> {
    open_selected(FACTORIES, backend, channel)
}

fn open_selected(
    entries: &[Registration<'_>],
    backend: Backend,
    channel: &str,
) -> Result<Arc<dyn Bus>, Fault> {
    let (_, factory, _) = entries
        .iter()
        .find(|entry| entry.0 == backend)
        .ok_or_else(|| unknown_backend(backend.label()))?;
    acquire(*factory, channel)
}
/// 默认硬件会话。
pub fn open_session(config: SessionConfig) -> Result<Session, Fault> {
    let bus = open(default_backend(), &config.channel)?;
    Session::open_with_bus(config, bus)
}
/// 默认后端的通道。
pub fn list_channels() -> Vec<String> {
    default_backend().enumerate()
}
/// 默认后端的探测。
pub fn probe_channel(channel: &str) -> Result<ChannelProbe, Fault> {
    default_backend().probe(channel)
}
/// 打开失败的兜底故障。后端自己给的故障优先，这里只在参数层出错时用。
fn unknown_channel(channel: &str, hint: &str) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Bus, 42),
        Severity::Error,
        format!("通道 {channel} 的写法不认识"),
    )
    .with_context("channel", channel.to_owned())
    .with_hint(hint.to_owned())
}

/// 后端名不认识时的故障，供命令行与配置解析共用。
pub fn unknown_backend(name: &str) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Bus, 43),
        Severity::Error,
        format!("后端 {name} 不认识"),
    )
    .with_hint("可用：socketcan（Linux）、zlg（仅 Windows）")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_channel_is_reported_before_anything_else() {
        let config = SessionConfig::new("nosuchif0");
        let err = open_session(config).expect_err("通道不存在");
        assert_eq!(err.code().domain(), Domain::Bus, "应归到总线域");
        assert!(err.hint().is_some());
    }

    #[test]
    fn probe_on_missing_channel_releases_the_lock() {
        // 并行的普通测试与覆盖率进程各自验证同名通道的连续打开。
        let missing = format!("noif{:x}", std::process::id());
        let _ = probe_channel(&missing).expect_err("不存在");
        // 失败路径不能把锁留下，否则后续探测永远撞锁。
        let _ = probe_channel(&missing).expect_err("仍然不存在，但不能是锁冲突");
        let err = probe_channel(&missing).expect_err("再试一次");
        assert!(
            !err.message().contains("占用"),
            "失败后不该残留锁，实际: {err}"
        );
    }

    #[test]
    fn names_parse_to_backends() {
        assert_eq!(Backend::parse("socketcan"), Some(Backend::SocketCan));
        assert_eq!(Backend::parse(" vcan "), Some(Backend::SocketCan));
        assert_eq!(
            Backend::parse(""),
            Some(default_backend()),
            "空名是默认后端"
        );
        assert_eq!(Backend::parse("ZLG"), Some(Backend::Zlg), "名字不分大小写");
        assert_eq!(Backend::parse("vector"), None, "未支持的后端不猜");
    }

    #[test]
    fn unknown_names_get_an_actionable_fault() {
        let fault = unknown_backend("vector");
        assert_eq!(fault.code().domain(), Domain::Bus);
        assert!(fault.hint().is_some_and(|hint| hint.contains("zlg")));
    }

    #[test]
    fn zlg_reports_unsupported_discovery_even_when_the_channel_list_is_empty() {
        assert!(Backend::Zlg.enumerate().is_empty());
        assert!(matches!(
            Backend::Zlg.enumerate_outcome(),
            EnumerationOutcome::Unsupported { source, reason }
                if source == "zlg" && !reason.trim().is_empty()
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn socketcan_reports_discovery_regardless_of_online_channel_count() {
        assert!(matches!(
            Backend::SocketCan.enumerate_outcome(),
            EnumerationOutcome::Channels { source, .. } if source == "socketcan"
        ));
    }

    #[test]
    fn backend_labels_are_the_crate_names() {
        assert_eq!(Backend::SocketCan.label(), "socketcan");
        assert_eq!(Backend::Zlg.label(), "zlg");
    }

    #[cfg(not(windows))]
    #[test]
    fn choosing_the_windows_backend_here_fails_with_the_platform_reason() {
        // 装配层不为平台写分支：错误来自后端，且要说清为什么。
        let Err(fault) = open(Backend::Zlg, "zlg:0") else {
            panic!("本机不该打开周立功后端");
        };
        assert!(fault.message().contains("只在 Windows"), "{fault}");
    }

    #[test]
    fn a_malformed_zlg_channel_is_refused_before_touching_anything() {
        let Err(fault) = open(Backend::Zlg, "vcan0") else {
            panic!("不是周立功通道名，不该打开");
        };
        assert!(
            fault.hint().is_some_and(|hint| hint.contains("zlg:0")),
            "{fault}"
        );
    }
}

#[cfg(test)]
mod lifetime {
    use super::*;
    use openape_bus::CanId;
    #[test]
    fn a_failed_explicit_open_never_tries_another_factory() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Count(AtomicUsize);
        impl BackendFactory for Count {
            fn name(&self) -> &'static str {
                "counted"
            }
            fn enumerate(&self) -> Vec<String> {
                Vec::new()
            }
            fn open(&self, key: &str) -> Result<Arc<dyn Bus>, Fault> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(unknown_channel(key, "模拟打开失败"))
            }
        }
        let selected = Count(AtomicUsize::new(0));
        let other = Count(AtomicUsize::new(0));
        let entries: [Registration<'_>; 2] = [
            (Backend::SocketCan, &other, &[]),
            (Backend::Zlg, &selected, &[]),
        ];
        assert!(
            open_selected(
                &entries,
                Backend::Zlg,
                &format!("test-{}", std::process::id())
            )
            .is_err()
        );
        assert_eq!(selected.0.load(Ordering::Relaxed), 1);
        assert_eq!(other.0.load(Ordering::Relaxed), 0);
    }
    struct Fake;
    impl BackendFactory for Fake {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn enumerate(&self) -> Vec<String> {
            vec!["test".to_owned()]
        }
        fn open(&self, key: &str) -> Result<Arc<dyn Bus>, Fault> {
            assert!(DeviceLock::acquire("fake", key).is_err());
            Ok(Arc::new(Fake))
        }
    }
    #[async_trait::async_trait]
    impl Bus for Fake {
        fn backend(&self) -> &'static str {
            "fake"
        }
        fn channel(&self) -> &str {
            "test"
        }
        fn capabilities(&self) -> BusCapabilities {
            BusCapabilities::CLASSIC_SOFT_TIMESTAMP
        }
        async fn send(&self, _: CanFrame) -> Result<(), BusError> {
            Ok(())
        }
        async fn recv(&self, _: Duration) -> Result<CanFrame, BusError> {
            Err(BusError::Closed)
        }
    }
    #[tokio::test]
    async fn last_reference_releases_hardware() {
        let channel = format!("fake{}", std::process::id());
        let bus = acquire(&Fake, &channel).unwrap();
        let session = Session::open_with_bus(SessionConfig::new(&channel), bus.clone()).unwrap();
        assert_eq!(session.backend(), Some("fake"));
        assert_eq!(bus.channel(), "test");
        assert_eq!(bus.timestamp_origin(), None);
        assert_eq!(
            session.capabilities(),
            Some(BusCapabilities::CLASSIC_SOFT_TIMESTAMP)
        );
        drop(session);
        assert!(acquire(&Fake, &channel).is_err());
        bus.send(CanFrame::new(CanId::standard(5).unwrap(), []).unwrap())
            .await
            .unwrap();
        assert!(matches!(
            bus.recv(Duration::ZERO).await,
            Err(BusError::Closed)
        ));
        drop(bus);
        assert!(acquire(&Fake, &channel).is_ok());
    }
    #[test]
    fn aliases_share_the_lock() {
        let key = Zlg.canonical_channel("zlgbus01").unwrap();
        assert_eq!(key, "zlg:1");
        let _guard = DeviceLock::acquire("zlg", &key).unwrap();
        assert_eq!(
            Backend::Zlg.probe("1").unwrap_err().code().domain(),
            Domain::Session
        );
        assert_eq!(list_channels(), default_backend().enumerate());
        assert!(!Backend::Zlg.supports_enumeration());
        assert_eq!(
            Backend::SocketCan.supports_enumeration(),
            cfg!(target_os = "linux")
        );
        assert!(Backend::Zlg.enumerate().is_empty());
    }
}
