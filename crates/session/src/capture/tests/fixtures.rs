use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;
/// 按顺序吐出预先塞进去的帧，吐完就超时。
pub(super) struct ScriptedBus {
    frames: Mutex<VecDeque<CanFrame>>,
}

impl ScriptedBus {
    pub(super) fn new(frames: Vec<CanFrame>) -> Self {
        Self {
            frames: Mutex::new(frames.into()),
        }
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

    async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
        let frame = self.frames.lock().expect("锁未中毒").pop_front();
        match frame {
            Some(frame) => Ok(frame),
            // 夹具必须遵守契约：期限内等待再报超时。立刻返回超时会让采集
            // 泵空转（真实总线不是这样），测试会挂死而不是失败。
            None => {
                tokio::time::sleep(timeout).await;
                Err(BusError::Timeout {
                    waited_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                })
            }
        }
    }
}
