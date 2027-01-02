//! 只模拟 CAN 收发，命令及读回全部走实际 master。
use super::*;
use openape_bus::{BusCapabilities, FrameKinds};
use openape_diag::{Domain, FaultCode};
use std::{collections::VecDeque, sync::Mutex};

struct Wire {
    replies: Mutex<VecDeque<Vec<u8>>>,
    sent: Mutex<Vec<Vec<u8>>>,
}

#[::async_trait::async_trait]
impl Bus for Wire {
    fn backend(&self) -> &'static str {
        "wire"
    }
    fn channel(&self) -> &str {
        "test"
    }
    fn capabilities(&self) -> BusCapabilities {
        BusCapabilities {
            backends: FrameKinds::BOTH,
            hardware_timestamp: false,
            cro_padding: true,
        }
    }
    async fn send(&self, frame: CanFrame) -> Result<(), BusError> {
        assert_eq!(frame.id, CanId::Standard(0x600));
        self.sent.lock().expect("发送队列").push(frame.data);
        Ok(())
    }
    async fn recv(&self, _timeout: Duration) -> Result<CanFrame, BusError> {
        let bytes = self
            .replies
            .lock()
            .expect("响应队列")
            .pop_front()
            .expect("不能额外收帧");
        Ok(CanFrame::new(CanId::Standard(0x601), bytes).expect("响应帧"))
    }
}

async fn connected(replies: Vec<Vec<u8>>) -> (CanXcpMaster, Arc<Wire>) {
    let mut queue = VecDeque::from(replies);
    // 从站将 FD 帧限定为 12 字节，短下载最多携带 4 字节。
    queue.push_front(vec![0xff, 5, 0, 12, 12, 0, 1, 1]);
    let wire = Arc::new(Wire {
        replies: Mutex::new(queue),
        sent: Mutex::default(),
    });
    let mut master = CanXcpMaster::new(
        wire.clone(),
        XcpConfig::new(CanId::Standard(0x600), CanId::Standard(0x601)),
    );
    master.connect(0).await.expect("连接");
    (master, wire)
}

#[tokio::test]
async fn fd_short_download_exact_capacity_and_one_more_byte() {
    let address = Address::new(0x1234_abcd);
    let (mut master, wire) = connected(vec![
        vec![0xff],
        vec![0xff, 1, 2, 3, 4, 0xcc],
        vec![0xff],
        vec![0xff],
        vec![0xff, 1, 2, 3, 4, 5],
    ])
    .await;
    master
        .write(address, &[1, 2, 3, 4])
        .await
        .expect("刚好装满");
    master
        .write(address, &[1, 2, 3, 4, 5])
        .await
        .expect("改用长写");
    let sent = wire.sent.lock().expect("发送");
    assert_eq!(sent.len(), 6);
    assert_eq!(sent[1], [0xed, 4, 0, 0, 0xcd, 0xab, 0x34, 0x12, 1, 2, 3, 4]);
    assert_eq!(sent[2], [0xf4, 4, 0, 0, 0xcd, 0xab, 0x34, 0x12]);
    assert_eq!(sent[3], [0xf6, 0, 0, 0, 0xcd, 0xab, 0x34, 0x12]);
    assert_eq!(sent[4], [0xf0, 5, 1, 2, 3, 4, 5, 0]);
    assert_eq!(sent[5], [0xf4, 5, 0, 0, 0xcd, 0xab, 0x34, 0x12]);
}

#[tokio::test]
async fn seven_byte_read_and_split_verification_distinguish_a_bad_tail_from_padding() {
    let address = Address::new(0x1234_abcd);
    let (mut master, wire) = connected(vec![
        vec![0xff, 1, 2, 3, 4, 5, 6, 7],
        vec![0xff],
        vec![0xff],
        vec![0xff],
        vec![0xff, 1, 2, 3, 4, 5, 6, 7],
        vec![0xff, 0xee, 0xaa],
    ])
    .await;
    let bytes = master
        .read(address, ByteLen::new(7).expect("长度"))
        .await
        .expect("短读上限");
    assert_eq!(bytes, [1, 2, 3, 4, 5, 6, 7]);
    let fault = master
        .write(address, &[1, 2, 3, 4, 5, 6, 7, 8])
        .await
        .expect_err("尾字节不同");
    assert_eq!(
        fault.code(),
        FaultCode::from_const(Domain::Xcp, seq::VERIFY)
    );
    assert!(fault.message().contains("第 7 字节应为 0x08，读回 0xee"));
    let sent = wire.sent.lock().expect("发送");
    assert_eq!(sent.len(), 7);
    assert_eq!(sent[1], [0xf4, 7, 0, 0, 0xcd, 0xab, 0x34, 0x12]);
    assert_eq!(sent[2], [0xf6, 0, 0, 0, 0xcd, 0xab, 0x34, 0x12]);
    assert_eq!(sent[3], [0xf0, 8, 1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(sent[4], sent[2]);
    assert_eq!(sent[5], [0xf5, 7, 0, 0, 0, 0, 0, 0]);
    assert_eq!(sent[6], [0xf5, 1, 0, 0, 0, 0, 0, 0]);
}

#[tokio::test]
async fn split_read_rejects_a_missing_last_byte_without_resending() {
    let (mut master, wire) = connected(vec![
        vec![0xff],
        vec![0xff, 1, 2, 3, 4, 5, 6, 7],
        vec![0xff],
    ])
    .await;
    let fault = master
        .read(Address::new(0x1000), ByteLen::EIGHT)
        .await
        .expect_err("缺少末字节");
    assert_eq!(
        fault.code(),
        FaultCode::from_const(Domain::Xcp, seq::PROTOCOL)
    );
    assert!(fault.message().contains("要求 1 字节，从站只回了 0 字节"));
    assert_eq!(wire.sent.lock().expect("发送").len(), 4);
}
#[tokio::test]
async fn verification_reports_the_first_difference_even_when_several_bytes_changed() {
    let (mut master, wire) = connected(vec![vec![0xff], vec![0xff, 0x12, 0x34, 0x56]]).await;
    let err = master
        .write(Address::new(0x1234), &[0x21, 0x43, 0x56])
        .await
        .expect_err("首字节不同");
    assert_eq!(err.code(), FaultCode::from_const(Domain::Xcp, seq::VERIFY));
    assert!(err.message().contains("第 0 字节应为 0x21，读回 0x12"));
    assert_eq!(wire.sent.lock().expect("发送").len(), 3);
}
