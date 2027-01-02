//! XCP-on-Ethernet 的 UDP 传输（M5-12）。
//!
//! 走 `Bus` trait 的形状：UDP 包被包成"无标识符差别的 CAN 帧"喂给现有
//! 的 master、采集泵与 DAQ 解码——三层零改动复用，XCP-on-Ethernet 与
//! XCP-on-CAN 是同一条代码路径。时序与 CAN 同构：DAQ 配置阶段采集泵
//! 还没起，命令响应独占收包；泵起之后 master 静默，不存在互吃。
//!
//! 包格式两种（[`HeaderMode`]）：无头模式自研从站两侧一致；CTR 头模
//! 式是 XCPlite 等第三方实现的默认。头的编解码在 `xcp-proto` 一处
//! （[`openape_xcp_proto::ethernet`]），两侧共用。CRO 会按 CAN 习惯补
//! 齐到 8 字节：尾部零字节不影响按定义消费参数的解码器，互通时若对
//! 端严格按包长解析，改这里的补齐即可。

mod order;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use openape_bus::{Bus, BusCapabilities, BusError, CanFrame, CanId};
pub use openape_xcp_proto::HeaderMode;

/// 一条 XCP-on-Ethernet 的 UDP 传输，呈现成总线视图。
pub struct UdpXcpBus {
    socket: Arc<tokio::net::UdpSocket>,
    response_id: CanId,
    mode: HeaderMode,
    /// 出向 CTR 头的计数器：只增不校验，给对端抓包时对序用。
    counter: AtomicU16,
    /// 拆多出来的消息：对端会把若干条消息拼进一条 UDP 包，一条包拆出
    /// 多条时剩下的排队，下一次 recv 先交付它们。
    global_ctr: bool,
    pending: std::sync::Mutex<order::ReceiveQueue>,
}

impl UdpXcpBus {
    /// 连一个从站地址：本端随机端口，收包只认这个对端。
    pub async fn open(
        peer: SocketAddr,
        response_id: CanId,
        mode: HeaderMode,
    ) -> std::io::Result<Self> {
        let socket = tokio::net::UdpSocket::bind("0.0.0.0:0").await?;
        // 单 DTO 单包时每拍可突发数十个短报文，给调度抖动留出有界余量。
        socket2::SockRef::from(&socket).set_recv_buffer_size(2 * 1024 * 1024)?;
        socket.connect(peer).await?;
        Ok(Self {
            socket: Arc::new(socket),
            response_id,
            mode,
            counter: AtomicU16::new(0),
            global_ctr: false,
            pending: Default::default(),
        })
    }

    /// 仅对逐消息连续递增且命令响应与 DTO 共用 CTR 的带头对端启用。
    pub fn with_global_ctr(mut self) -> std::io::Result<Self> {
        if self.mode != HeaderMode::Headered {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "全局 CTR 需要 UDP 头",
            ));
        }
        self.global_ctr = true;
        Ok(self)
    }

    /// 对端地址。
    pub fn peer(&self) -> std::io::Result<SocketAddr> {
        self.socket.peer_addr()
    }
}

#[async_trait]
impl Bus for UdpXcpBus {
    fn backend(&self) -> &'static str {
        "udp"
    }

    fn channel(&self) -> &str {
        "xcp-udp"
    }

    fn capabilities(&self) -> BusCapabilities {
        // UDP 按声明长度收帧：不定宽、不补齐。
        BusCapabilities::CLASSIC_SOFT_TIMESTAMP_UNPADDED
    }

    async fn send(&self, frame: CanFrame) -> Result<(), BusError> {
        self.queue().check()?;
        let counter = self.counter.fetch_add(1, Ordering::Relaxed);
        let packet = self.mode.wrap(&frame.data, counter);
        let count = self
            .socket
            .send(&packet)
            .await
            .map_err(|err| BusError::Transport(err.to_string()))?;
        if count != packet.len() {
            return Err(BusError::Transport(format!(
                "CRO 只发出去 {count}/{} 字节",
                packet.len()
            )));
        }
        Ok(())
    }

    async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
        let deadline = tokio::time::Instant::now() + timeout;
        {
            let mut queue = self.queue();
            queue.check()?;
            if let Some(message) = queue.ready.pop_front() {
                return self.frame_of(message);
            }
        }
        let mut buffer = vec![0u8; 4096];
        loop {
            let count = match tokio::time::timeout_at(deadline, self.socket.recv(&mut buffer)).await
            {
                Ok(Ok(count)) => count,
                Ok(Err(err)) => return Err(BusError::Transport(err.to_string())),
                Err(_) => {
                    self.queue().timeout()?;
                    return Err(BusError::Timeout {
                        waited_ms: timeout.as_millis() as u64,
                    });
                }
            };
            let messages = self
                .mode
                .unwrap_all(&buffer[..count])
                .map_err(BusError::Transport)?;
            if messages.is_empty() {
                return Err(BusError::Transport("空 XCP 数据报".into()));
            }
            let mut queue = self.queue();
            if self.global_ctr {
                // unwrap_all 已验证每个消息头和长度。
                let mut offset = 0;
                for message in messages {
                    let ctr = u16::from_le_bytes([buffer[offset + 2], buffer[offset + 3]]);
                    queue.push(ctr, message)?;
                    offset += 4 + message.len();
                }
            } else {
                queue.ready.extend(messages.into_iter().map(<[u8]>::to_vec));
            }
            if let Some(message) = queue.ready.pop_front() {
                return self.frame_of(message);
            }
        }
    }
}

impl UdpXcpBus {
    fn queue(&self) -> std::sync::MutexGuard<'_, order::ReceiveQueue> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn frame_of(&self, message: Vec<u8>) -> Result<CanFrame, BusError> {
        CanFrame::new(self.response_id, message)
            .map(|frame| frame.with_timestamp(std::time::Instant::now()))
            .ok_or_else(|| BusError::Transport("收到超过帧上限的 XCP 消息".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn global_ctr_reorders_multiple_messages_and_refuses_a_gap() {
        let peer = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let id = CanId::standard(0x123).unwrap();
        let mode = HeaderMode::Headered;
        let bus = UdpXcpBus::open(peer.local_addr().unwrap(), id, mode)
            .await
            .unwrap()
            .with_global_ctr()
            .unwrap();
        let addr = bus.socket.local_addr().unwrap();
        let wait = Duration::from_secs(1);
        peer.send_to(&mode.wrap(&[1], 1), addr).await.unwrap();
        assert_eq!(bus.recv(wait).await.unwrap().data.as_slice(), &[1]);
        let mut batch = mode.wrap(&[3], 3);
        batch.extend(mode.wrap(&[4], 4));
        peer.send_to(&batch, addr).await.unwrap();
        peer.send_to(&mode.wrap(&[2], 2), addr).await.unwrap();
        for expected in 2..=4 {
            assert_eq!(bus.recv(wait).await.unwrap().data.as_slice(), &[expected]);
        }
        peer.send_to(&mode.wrap(&[6], 6), addr).await.unwrap();
        assert!(matches!(
            bus.recv(Duration::from_millis(200)).await,
            Err(BusError::Transport(_))
        ));
        assert!(bus.send(CanFrame::new(id, vec![1]).unwrap()).await.is_err());
    }
}

#[cfg(test)]
mod protocol_edges;
