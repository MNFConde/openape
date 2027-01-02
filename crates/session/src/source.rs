//! 采集来源：采集泵的单一读者。
//!
//! 一次采集只有一个读者（[`crate::capture`] 的模块文档说明了原因）。来源有
//! 两种形态，差异收在本 trait 后面：
//!
//! - 帧来源：从 [`Bus`] 收帧，响应标识符过滤、DBC 旁路与 DTO 头解析都在这条
//!   路上（XCP-on-CAN、UDP、socketcand、回放）。
//! - 原生协议来源：直接交付已归一的绝对 ODT 编号与载荷，不再剥头。
//!
//! 原始帧发送与 DBC 解码依赖帧通道。[`CaptureSource::frames`] 为 `None` 时
//! 两者都被明确拒绝——不伪造 CAN 帧，也不改 [`Bus`] 的签名。

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use openape_bus::{Bus, BusError, CanFrame, CanId};
use openape_diag::Fault;

/// 一次限时接收的结果。
///
/// 超时与终止分开：超时是"这会儿没有数据"，泵继续等；终止是来源不会再
/// 给数据，泵退出并关闭样本流。真正的故障走 `Err`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Received {
    /// 收到一份数据。
    Data(Captured),
    /// 期限内没有数据。
    Timeout,
    /// 来源已终止，不会再有数据。
    Terminated,
}

/// 收到的一份数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Captured {
    /// 一帧原始总线帧。
    Frame(CanFrame),
    /// 已归一的 DTO。
    Dto(NativeDto),
}

/// 原生协议路径交付的一条 DTO。
///
/// 编号已经是绝对 ODT 编号、载荷已经剥掉头：采集泵按它直接切信号，不二次
/// 剥头——再剥一次会把载荷首字节吃掉，曲线看着有数、实际全错。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeDto {
    /// 绝对 ODT 编号。
    pub pid: u8,
    /// 载荷，不含任何头字节。
    pub payload: Vec<u8>,
    /// 时间戳。缺省时采集泵按到达时刻记。
    pub at: Option<Instant>,
}

/// 来源的帧通道：原始发送与 DBC 解码都靠它。
#[derive(Clone)]
pub struct FrameChannel {
    /// 总线。
    pub bus: Arc<dyn Bus>,
    /// 命令响应的标识符。命令响应与 DTO 共用同一个接收端，靠它区分。
    pub response_id: CanId,
}

impl std::fmt::Debug for FrameChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameChannel")
            .field("backend", &self.bus.backend())
            .field("channel", &self.bus.channel())
            .field("response_id", &self.response_id)
            .finish()
    }
}

/// 单读者的采集来源。
#[async_trait]
pub trait CaptureSource: Send + Sync {
    /// 在时限内接收下一份数据。
    async fn recv(&self, timeout: Duration) -> Result<Received, Fault>;

    /// 帧通道。原生协议来源没有帧，返回 `None`，依赖原始帧的能力据此拒绝。
    fn frames(&self) -> Option<FrameChannel> {
        None
    }
}

/// 帧来源：从总线收帧。命令响应与 DTO 走同一个接收端。
pub struct FrameSource {
    bus: Arc<dyn Bus>,
    response_id: CanId,
}

impl std::fmt::Debug for FrameSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameSource")
            .field("backend", &self.bus.backend())
            .field("channel", &self.bus.channel())
            .field("response_id", &self.response_id)
            .finish()
    }
}

impl FrameSource {
    /// 新建。`response_id` 是命令响应的标识符，用来把 DTO 与响应区分开。
    pub fn new(bus: Arc<dyn Bus>, response_id: CanId) -> Self {
        Self { bus, response_id }
    }
}

#[async_trait]
impl CaptureSource for FrameSource {
    async fn recv(&self, timeout: Duration) -> Result<Received, Fault> {
        match self.bus.recv(timeout).await {
            Ok(frame) => Ok(Received::Data(Captured::Frame(frame))),
            Err(BusError::Timeout { .. }) => Ok(Received::Timeout),
            // 总线关了就没有输入了：泵可以收尾，不是故障。
            Err(BusError::Closed) => Ok(Received::Terminated),
            Err(err) => Err(Fault::from(err)),
        }
    }

    fn frames(&self) -> Option<FrameChannel> {
        Some(FrameChannel {
            bus: Arc::clone(&self.bus),
            response_id: self.response_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use openape_bus::{BusCapabilities, BusError};

    use super::*;

    /// 按剧本交代收帧结果的帧通道：Ok 给帧、Timeout 超时、Closed 关闭、其它报错。
    struct ScriptedBus {
        script: Mutex<VecDeque<Result<CanFrame, BusError>>>,
    }

    impl ScriptedBus {
        fn new(script: Vec<Result<CanFrame, BusError>>) -> Arc<Self> {
            Arc::new(Self {
                script: Mutex::new(script.into()),
            })
        }
    }

    #[async_trait]
    impl Bus for ScriptedBus {
        fn backend(&self) -> &'static str {
            "scripted"
        }

        fn channel(&self) -> &str {
            "mock0"
        }

        fn capabilities(&self) -> BusCapabilities {
            BusCapabilities::CLASSIC_SOFT_TIMESTAMP
        }

        async fn send(&self, _frame: CanFrame) -> Result<(), BusError> {
            Ok(())
        }

        async fn recv(&self, _timeout: Duration) -> Result<CanFrame, BusError> {
            match self.script.lock().expect("锁未中毒").pop_front() {
                Some(Ok(frame)) => Ok(frame),
                Some(Err(BusError::Timeout { .. })) => Err(BusError::Timeout { waited_ms: 1 }),
                Some(Err(err)) => Err(err),
                None => Err(BusError::Timeout { waited_ms: 1 }),
            }
        }
    }

    fn frame() -> CanFrame {
        CanFrame::new(CanId::standard_const(0x601), vec![0x00, 0x11]).expect("合法")
    }

    #[tokio::test]
    async fn a_frame_source_reports_frame_timeout_termination_and_failure_separately() {
        let bus = ScriptedBus::new(vec![
            Ok(frame()),
            Err(BusError::Timeout { waited_ms: 1 }),
            Err(BusError::Closed),
            Err(BusError::Transport("EIO".into())),
        ]);
        let source = FrameSource::new(bus, CanId::standard_const(0x601));

        assert_eq!(
            source.recv(Duration::from_millis(1)).await.ok(),
            Some(Received::Data(Captured::Frame(frame()))),
            "有帧就交帧"
        );
        assert_eq!(
            source.recv(Duration::from_millis(1)).await.ok(),
            Some(Received::Timeout),
            "超时不是故障"
        );
        assert_eq!(
            source.recv(Duration::from_millis(1)).await.ok(),
            Some(Received::Terminated),
            "关闭是终止，泵据此收尾"
        );
        let err = source
            .recv(Duration::from_millis(1))
            .await
            .expect_err("驱动错误要报出来");
        assert!(err.message().contains("EIO"), "{err}");
    }

    #[tokio::test]
    async fn a_frame_source_exposes_bus_and_response_id_but_the_trait_default_does_not() {
        let bus = ScriptedBus::new(Vec::new());
        let source = FrameSource::new(bus, CanId::standard_const(0x601));
        let frames = source.frames().expect("帧来源有帧通道");
        assert_eq!(frames.bus.backend(), "scripted");
        assert_eq!(frames.response_id, CanId::standard_const(0x601));

        // 原生协议来源继承默认实现：没有帧通道，调用方据此拒绝原始帧能力。
        struct Native;
        #[async_trait]
        impl CaptureSource for Native {
            async fn recv(&self, _timeout: Duration) -> Result<Received, Fault> {
                Ok(Received::Timeout)
            }
        }
        assert!(Native.frames().is_none());
    }
}
