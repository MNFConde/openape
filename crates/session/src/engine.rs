//! 会话与协议编排，设备由装配层打开。
//!
//! 会话只认两道接缝：[`XcpConnection`] 管"怎么跟 ECU 说协议"，[`CaptureSource`]
//! 管"采集时从哪读数据"。会话不指名具体主站，也不向上依赖装配层——CAN 主站
//! 由 [`openape_xcp::can_master`] 构造后注入，原生协议设备走同一条注入路径。

use std::sync::Arc;
use std::time::Duration;

use openape_bus::{Bus, BusCapabilities, CanFrame, CanId};
use openape_cal_core::quirk::Quirks;
use openape_cal_core::{Address, ByteLen};
use openape_diag::{Domain, Fault, FaultCode, Severity};
use openape_xcp::{ConnectInfo, DaqLayout, DaqListSpec, XcpConfig, XcpConnection};

use crate::capture::{self, CaptureConfig, DaqCapture};
use crate::seq;
use crate::source::{CaptureSource, FrameChannel, FrameSource};

/// 会话参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConfig {
    /// 通道名，例如 `vcan0`。
    pub channel: String,
    /// 命令帧标识符。
    pub command_id: CanId,
    /// 响应帧标识符。
    pub response_id: CanId,
    /// 单次等待响应的时限。
    pub timeout: Duration,
    /// 超时重试次数。
    pub retries: u8,
}

impl SessionConfig {
    /// 只给通道时的默认值：`0x600` / `0x601`、200 ms、重试 2 次。
    pub fn new(channel: impl Into<String>) -> Self {
        Self {
            channel: channel.into(),
            command_id: CanId::standard_const(0x600),
            response_id: CanId::standard_const(0x601),
            timeout: Duration::from_millis(200),
            retries: 2,
        }
    }
}

/// 一次打开的会话。
///
/// 持有协议对象、单读者采集来源与来源描述。帧总线（如果有）归采集来源所有，
/// 采集泵拿着它的引用，硬件的生命周期随最后一个引用结束。
pub struct Session {
    pub(crate) command_bus: Option<Arc<crate::command_bus::CommandBus>>,
    connection: Box<dyn XcpConnection>,
    source: Arc<dyn CaptureSource>,
    /// 来源描述：帧来源上是通道名，原生协议设备上是设备标识。
    description: String,
    daq: Option<ActiveDaq>,
}

#[derive(Debug, Clone)]
struct ActiveDaq {
    lists: Vec<DaqListSpec>,
    layout: DaqLayout,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("channel", &self.description)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// 接收装配好的总线。硬件锁随总线的最后一个引用释放。
    ///
    /// 这是 XCP-on-CAN 的会话入口：主站由 `xcp` 的工厂构造，会话只留抽象
    /// 协议对象。原生协议设备走 [`Self::inject`]。
    pub fn open_with_bus(config: SessionConfig, bus: Arc<dyn Bus>) -> Result<Self, Fault> {
        let mut xcp_config = XcpConfig::new(config.command_id, config.response_id);
        xcp_config.timeout = config.timeout;
        xcp_config.retries = config.retries;
        let command_bus = Arc::new(crate::command_bus::CommandBus::new(
            bus.clone(),
            config.response_id,
        ));
        let connection = openape_xcp::can_master(command_bus.clone(), xcp_config);
        let source = Arc::new(FrameSource::new(bus, config.response_id));
        let mut session = Self::inject(connection, source, config.channel);
        session.command_bus = Some(command_bus);
        Ok(session)
    }

    /// 注入协议对象、采集来源与来源描述。
    ///
    /// 选哪台设备、走哪种传输由装配层决定：帧来源从 [`Bus`] 收帧，原生协议
    /// 来源直接交付已归一的 DTO。会话不引用具体主站，也不向上依赖装配层。
    pub fn inject(
        connection: Box<dyn XcpConnection>,
        source: Arc<dyn CaptureSource>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            connection,
            source,
            description: description.into(),
            daq: None,
            command_bus: None,
        }
    }

    /// 换上真机侧怪癖声明（D-30）。应在建链前调用，使协议层按同一份
    /// 声明解释响应；不调用就是规范行为。
    pub fn with_quirks(mut self, quirks: Arc<dyn Quirks>) -> Self {
        self.connection.set_quirks(quirks);
        self
    }

    /// 来源描述。帧来源上是通道名，原生协议设备上是设备标识。
    pub fn channel(&self) -> &str {
        &self.description
    }

    /// 已打开总线的实际后端。原生协议来源没有帧总线，返回 `None`——不编造
    /// 一个 CAN 后端名出来。
    pub fn backend(&self) -> Option<&'static str> {
        self.frames().map(|frames| frames.bus.backend())
    }
    /// 后端能力。上层据此降级；原生协议来源没有帧总线，返回 `None`。
    pub fn capabilities(&self) -> Option<BusCapabilities> {
        self.frames().map(|frames| frames.bus.capabilities())
    }

    /// 来源的帧通道。原始发送与 DBC 解码依赖它。
    pub fn frames(&self) -> Option<FrameChannel> {
        self.source.frames()
    }

    /// 建链。
    pub async fn connect(&mut self, mode: u8) -> Result<ConnectInfo, Fault> {
        self.connection.connect(mode).await
    }

    /// 读一段内存。
    pub async fn read(&mut self, address: Address, len: ByteLen) -> Result<Vec<u8>, Fault> {
        self.connection.read(address, len).await
    }

    /// 写一段内存。写后读回由协议对象负责，不一致即故障。
    pub async fn write_raw(&mut self, address: Address, value: &[u8]) -> Result<(), Fault> {
        openape_xcp::connection::checked_write_len(address, value.len())?;
        self.connection.write(address, value).await
    }

    pub(crate) async fn prepare_write<'a>(
        &'a mut self,
        address: Address,
        value: &'a [u8],
    ) -> Result<openape_xcp::connection::PendingDownload<'a>, Fault> {
        self.connection.prepare_write(address, value).await
    }

    /// 当前标定页号。
    pub async fn cal_page(&mut self) -> Result<u8, Fault> {
        self.connection.cal_page().await
    }

    /// 切标定页（回读确认）。
    pub async fn set_cal_page(&mut self, page: u8) -> Result<(), Fault> {
        self.connection.set_cal_page(page).await
    }

    /// 解锁被保护的资源。
    pub async fn unlock(&mut self) -> Result<(), Fault> {
        self.connection.unlock().await
    }

    /// 初始配置并启动 DAQ。从站随后按事件通道周期发帧。
    ///
    /// 采集已经运行时不要直接调用本方法；它无法回滚从站上的半配置状态。
    /// 运行时切换走 [`crate::tx::Exclusive::reconfigure_daq`]。
    pub async fn configure_daq(&mut self, lists: &[DaqListSpec]) -> Result<DaqLayout, Fault> {
        let layout = self.connection.configure_daq(lists).await?;
        self.daq = Some(ActiveDaq {
            lists: lists.to_vec(),
            layout: layout.clone(),
        });
        Ok(layout)
    }

    /// 查询当前 ECU 的事件目录，调用方须持有命令接收权。
    pub async fn daq_events(&mut self) -> Result<Vec<openape_xcp::connection::DaqEvent>, Fault> {
        self.connection.daq_events().await
    }

    pub(crate) fn supports_list_switch(&self) -> bool {
        self.connection.supports_list_switch()
    }

    pub(crate) async fn change_list(
        &mut self,
        index: u16,
        spec: DaqListSpec,
        first: u8,
    ) -> Result<(), Fault> {
        self.connection.switch_list(index, &spec, first).await?;
        if let Some(active) = self.daq.as_mut() {
            active.lists[usize::from(index)] = spec;
        }
        Ok(())
    }

    /// 最近一次成功配置的 DAQ 布局。
    ///
    /// 无活动配置、断链后或运行时重配无法恢复时返回 `None`。运行时改采集
    /// 应走 [`crate::tx::Exclusive::reconfigure_daq`]，让泵和此状态一起切换。
    pub fn active_daq(&self) -> Option<&DaqLayout> {
        self.daq.as_ref().map(|active| &active.layout)
    }

    /// 最近一次成功配置的 DAQ 列表。
    ///
    /// 配置提交后要按新的装配参数重发同一组列表时用它——list 的内容是采集面
    /// 的决定，重发只换事件号、地址扩展与时间戳位。
    pub fn active_lists(&self) -> Option<&[DaqListSpec]> {
        self.daq.as_ref().map(|active| active.lists.as_slice())
    }

    pub(crate) fn validate_daq_config(&self, lists: &[DaqListSpec]) -> Result<(), Fault> {
        self.connection.validate_daq(lists)
    }

    pub(crate) fn configured_daq(&self) -> Option<(Vec<DaqListSpec>, DaqLayout)> {
        self.daq
            .as_ref()
            .map(|active| (active.lists.clone(), active.layout.clone()))
    }

    pub(crate) fn clear_active_daq(&mut self) {
        self.daq = None;
    }

    /// 起采集泵：把来源交付的 DTO 推进样本缓冲。
    ///
    /// 采集期间本会话是来源的唯一读者，命令事务要让路（[`crate::capture`] 的
    /// 模块文档说明了原因）。来源没有帧通道却要 DBC 绑定时明确拒绝。
    pub fn start_capture(&self, layout: DaqLayout) -> Result<DaqCapture, Fault> {
        self.start_capture_with(layout, CaptureConfig::default())
    }

    /// 同 [`Self::start_capture`]，可指定缓冲容量与 DBC 绑定。
    pub fn start_capture_with(
        &self,
        layout: DaqLayout,
        config: CaptureConfig,
    ) -> Result<DaqCapture, Fault> {
        capture::spawn(Arc::clone(&self.source), layout, &config, None)
    }

    /// 起采集泵，并同时开一条统一事件流。
    ///
    /// 身份发放器由装配侧给（实例标识进程启动新建，来源与代次由它记），泵把
    /// 原始帧、DTO、已解析信号与缺口推进同一个标准模型。旧路径不解谐这条流
    /// 时仍走 [`Self::start_capture_with`]，两条路共用同一个泵。
    pub fn start_capture_events(
        &self,
        layout: DaqLayout,
        config: CaptureConfig,
        sequencer: crate::EventSequencer,
    ) -> Result<DaqCapture, Fault> {
        capture::spawn(Arc::clone(&self.source), layout, &config, Some(sequencer))
    }

    /// 断链。
    pub async fn disconnect(&mut self) -> Result<(), Fault> {
        self.connection.disconnect().await?;
        self.daq = None;
        Ok(())
    }

    /// 重连：先断链，再建链，然后按当前的 DAQ 列表重新订阅（只读）。
    ///
    /// 写命令**不在**这条路径上（M9-02.02）：把上次写过的值再写一遍会覆盖别人
    /// 后来的改动，而重连的语义只是"连接断了，接回来"。当前没有活动 DAQ 时
    /// 只重建连接，布局留空等调用方重新配置。
    pub async fn reconnect(&mut self, mode: u8) -> Result<(ConnectInfo, Option<DaqLayout>), Fault> {
        self.connection.disconnect().await?;
        let info = self.connection.connect(mode).await?;
        let lists = self
            .daq
            .as_ref()
            .map(|active| active.lists.clone())
            .filter(|lists| !lists.is_empty());
        let layout = match lists {
            Some(lists) => Some(self.configure_daq(&lists).await?),
            None => {
                self.daq = None;
                None
            }
        };
        Ok((info, layout))
    }

    /// 往通道发一帧裸 CAN 帧，供探针与测试注入。
    ///
    /// 只有帧来源发得出裸帧；原生协议来源明确拒绝，不伪造 CAN 帧。
    pub async fn send_raw(&self, frame: CanFrame) -> Result<(), Fault> {
        let frames = self
            .frames()
            .ok_or_else(|| capture::no_frames_fault("原始帧发送"))?;
        frames.bus.send(frame).await.map_err(|err| {
            Fault::new(
                FaultCode::from_const(Domain::Session, seq::SEND),
                Severity::Error,
                err.to_string(),
            )
        })
    }
}

/// 通道探测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelProbe {
    /// 通道名。
    pub channel: String,
    /// 后端名。
    pub backend: &'static str,
    /// 后端能力。
    pub capabilities: BusCapabilities,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_config_uses_spike_ids() {
        let config = SessionConfig::new("vcan0");
        assert_eq!(config.command_id, CanId::standard(0x600).expect("合法"));
        assert_eq!(config.response_id, CanId::standard(0x601).expect("合法"));
        assert_eq!(config.timeout, Duration::from_millis(200));
    }
}
