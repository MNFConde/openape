//! 会话与协议编排，设备由装配层打开。

use std::sync::Arc;
use std::time::Duration;

use openape_bus::{Bus, BusCapabilities, CanFrame, CanId};
use openape_cal_core::quirk::Quirks;
use openape_cal_core::{Address, ByteLen};
use openape_diag::{Domain, Fault, FaultCode, Severity};
use openape_xcp::{CanXcpMaster, ConnectInfo, DaqLayout, DaqListSpec, XcpConfig, XcpConnection};

use crate::capture::{self, CaptureConfig, DaqCapture};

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

/// 一次打开的会话。采集任务也可能持有总线引用。
pub struct Session {
    bus: Arc<dyn Bus>,
    master: CanXcpMaster,
    channel: String,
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
            .field("channel", &self.channel)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// 接收装配好的总线。硬件锁随总线的最后一个引用释放。
    pub fn open_with_bus(config: SessionConfig, bus: Arc<dyn Bus>) -> Result<Self, Fault> {
        let mut xcp_config = XcpConfig::new(config.command_id, config.response_id);
        xcp_config.timeout = config.timeout;
        xcp_config.retries = config.retries;
        let master = CanXcpMaster::new(bus.clone(), xcp_config);
        Ok(Self {
            bus,
            master,
            channel: config.channel,
            daq: None,
        })
    }

    /// 换上真机侧怪癖声明（D-30）。应在建链前调用，使协议层按同一份
    /// 声明解释响应；不调用就是规范行为。
    pub fn with_quirks(mut self, quirks: Arc<dyn Quirks>) -> Self {
        self.master = self.master.with_quirks(quirks);
        self
    }

    /// 通道名。
    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// 已打开总线的实际后端。
    pub fn backend(&self) -> &'static str {
        self.bus.backend()
    }
    /// 后端能力。上层据此降级。
    pub fn capabilities(&self) -> BusCapabilities {
        self.bus.capabilities()
    }

    /// 建链。
    pub async fn connect(&mut self, mode: u8) -> Result<ConnectInfo, Fault> {
        self.master.connect(mode).await
    }

    /// 读一段内存。
    pub async fn read(&mut self, address: Address, len: ByteLen) -> Result<Vec<u8>, Fault> {
        self.master.read(address, len).await
    }

    /// 写一段内存。写后读回由 master 负责，不一致即故障。
    pub async fn write_raw(&mut self, address: Address, value: &[u8]) -> Result<(), Fault> {
        self.master.write(address, value).await
    }

    /// 当前标定页号。
    pub async fn cal_page(&mut self) -> Result<u8, Fault> {
        self.master.cal_page().await
    }

    /// 切标定页（回读确认）。
    pub async fn set_cal_page(&mut self, page: u8) -> Result<(), Fault> {
        self.master.set_cal_page(page).await
    }

    /// 解锁被保护的资源。
    pub async fn unlock(&mut self) -> Result<(), Fault> {
        self.master.unlock().await
    }

    /// 初始配置并启动 DAQ。从站随后按事件通道周期发帧。
    ///
    /// 采集已经运行时不要直接调用本方法；它无法回滚从站上的半配置状态。
    /// 运行时切换走 [`crate::tx::Exclusive::reconfigure_daq`]。
    pub async fn configure_daq(&mut self, lists: &[DaqListSpec]) -> Result<DaqLayout, Fault> {
        let layout = self.master.configure_daq(lists).await?;
        self.daq = Some(ActiveDaq {
            lists: lists.to_vec(),
            layout: layout.clone(),
        });
        Ok(layout)
    }

    /// 最近一次成功配置的 DAQ 布局。
    ///
    /// 无活动配置、断链后或运行时重配无法恢复时返回 `None`。运行时改采集
    /// 应走 [`crate::tx::Exclusive::reconfigure_daq`]，让泵和此状态一起切换。
    pub fn active_daq(&self) -> Option<&DaqLayout> {
        self.daq.as_ref().map(|active| &active.layout)
    }

    pub(crate) fn validate_daq_config(&self, lists: &[DaqListSpec]) -> Result<(), Fault> {
        self.master.validate_daq(lists)
    }

    pub(crate) fn configured_daq(&self) -> Option<(Vec<DaqListSpec>, DaqLayout)> {
        self.daq
            .as_ref()
            .map(|active| (active.lists.clone(), active.layout.clone()))
    }

    pub(crate) fn clear_active_daq(&mut self) {
        self.daq = None;
    }

    /// 起采集泵：把总线上的 DTO 帧推进样本缓冲。
    ///
    /// 采集期间本会话是总线的唯一读者，命令事务要让路（[`crate::capture`] 的
    /// 模块文档说明了原因）。
    pub fn start_capture(&self, layout: DaqLayout) -> DaqCapture {
        self.start_capture_with(layout, CaptureConfig::default())
    }

    /// 同 [`Self::start_capture`]，可指定缓冲容量。
    pub fn start_capture_with(&self, layout: DaqLayout, config: CaptureConfig) -> DaqCapture {
        capture::spawn(
            Arc::clone(&self.bus),
            self.master.config().response_id,
            layout,
            &config,
        )
    }

    /// 断链。
    pub async fn disconnect(&mut self) -> Result<(), Fault> {
        self.master.disconnect().await?;
        self.daq = None;
        Ok(())
    }

    /// 往通道发一帧裸 CAN 帧，供探针与测试注入。
    pub async fn send_raw(&self, frame: CanFrame) -> Result<(), Fault> {
        self.bus.send(frame).await.map_err(|err| {
            Fault::new(
                FaultCode::from_const(Domain::Session, 3),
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
