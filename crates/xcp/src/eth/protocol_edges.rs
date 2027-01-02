use super::*;
#[test]
fn reorder_window_includes_128_across_wrap_and_rejects_129() {
    let mut q = order::ReceiveQueue::default();
    q.push(u16::MAX, &[255]).expect("首次");
    q.push(128, &[128]).expect("窗口端点");
    assert_eq!(q.ready.pop_front(), Some(vec![255]));
    assert!(q.ready.is_empty());
    for ctr in 0u8..128 {
        q.push(u16::from(ctr), &[ctr]).expect("补齐");
    }
    for ctr in 0u8..=128 {
        assert_eq!(q.ready.pop_front(), Some(vec![ctr]));
    }
    assert!(q.ready.is_empty());
    assert!(q.push(258, &[0]).is_err());
    assert!(q.check().is_err());
}
#[tokio::test]
async fn default_udp_counter_starts_at_zero_and_does_not_assume_global_order() {
    let peer = tokio::net::UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("回环");
    let id = CanId::standard(0x123).expect("ID");
    let mode = HeaderMode::Headered;
    let bus = UdpXcpBus::open(peer.local_addr().expect("地址"), id, mode)
        .await
        .expect("UDP");
    let wait = Duration::from_secs(2);
    let mut bytes = [0; 16];
    for ctr in [0, 1] {
        bus.send(CanFrame::new(id, vec![0xfd]).expect("命令"))
            .await
            .expect("发包");
        let (n, addr) = tokio::time::timeout(wait, peer.recv_from(&mut bytes))
            .await
            .expect("有界")
            .expect("收包");
        assert_eq!(&bytes[..n], mode.wrap(&[0xfd], ctr).as_slice());
        if ctr == 1 {
            let mut packet = mode.wrap(&[1], 10);
            packet.extend(mode.wrap(&[2], 10));
            peer.send_to(&packet, addr)
                .await
                .expect("相同计数的两种消息");
            for expected in [1, 2] {
                assert_eq!(bus.recv(wait).await.expect("默认保持线序").data, [expected]);
            }
        }
    }
}

#[tokio::test]
async fn burst_capacity_matches_a_two_mib_request_on_this_kernel() {
    let peer = tokio::net::UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("回环");
    let addr = peer.local_addr().expect("对端");
    let reference = tokio::net::UdpSocket::bind("0.0.0.0:0")
        .await
        .expect("对照端");
    // 各系统可能裁剪或倍增接收缓冲区。只与同一内核的同类套接字对照。
    socket2::SockRef::from(&reference)
        .set_recv_buffer_size(2_097_152)
        .expect("设置对照容量");
    reference.connect(addr).await.expect("关联对端");
    let bus = UdpXcpBus::open(
        addr,
        CanId::standard(0x123).expect("ID"),
        HeaderMode::Headered,
    )
    .await
    .expect("UDP");
    let actual = socket2::SockRef::from(bus.socket.as_ref())
        .recv_buffer_size()
        .expect("实际容量");
    let expected = socket2::SockRef::from(&reference)
        .recv_buffer_size()
        .expect("对照容量");
    assert!(actual >= expected, "实际 {actual}，同机基准 {expected}");
}
