//! 原始协作连接由分派器独占。流程只接收失效信号和一次写前确认回执。
use super::*;
use tokio::sync::{oneshot, watch};

/// 单次发起，不能克隆。发送端释放、任何状态变化或丢失写前确认通道均拒绝写入。
pub struct Peer {
    pub(super) live: watch::Receiver<bool>,
    challenge: Mutex<Option<oneshot::Sender<oneshot::Sender<bool>>>>,
}

/// 原连接任务在收到请求时执行 confirm_peer，只有同一连接往返成功才能回答 true。
pub type Challenge = oneshot::Receiver<oneshot::Sender<bool>>;

impl Peer {
    /// 仅绑定本次协作连接。状态初值须为 true。
    pub fn bind(live: watch::Receiver<bool>) -> (Self, Challenge) {
        let (tx, rx) = oneshot::channel();
        (
            Self {
                live,
                challenge: Mutex::new(Some(tx)),
            },
            rx,
        )
    }
    /// 已观察到断开或曾经切换状态时不得恢复。
    pub fn connected(&self) -> bool {
        runner::connected(Some(&self.live))
    }
    pub(super) async fn confirm(&self) -> Option<()> {
        let challenge = self.challenge.lock().ok()?.take()?;
        let (tx, rx) = oneshot::channel();
        challenge.send(tx).ok()?;
        let confirmed = tokio::time::timeout(Duration::from_secs(3), rx)
            .await
            .ok()?
            .ok()?;
        (confirmed && self.connected()).then_some(())
    }
}
