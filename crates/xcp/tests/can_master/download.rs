use super::*;

#[tokio::test]
async fn write_span_invalid_lengths_and_wrapped_endpoints_send_no_command() {
    for (start, size) in [
        (0, 0_usize),
        (0, 65536),
        (0, 65537),
        (u32::MAX, 2),
        (0xffff_0002, 65535),
    ] {
        let bus = Arc::new(ScriptedBus::new());
        bus.queue_response(Response::Ok {
            payload: connect_ok_payload(),
        });
        // 允许旧实现接受定位及全部下载，避免靠超时制造失败。
        for _ in 0..=size.div_ceil(6) {
            bus.queue_response(Response::Ok { payload: vec![] });
        }
        let mut master = master_with(&bus, 0);
        master.connect(0).await.expect("建链");
        let result = master.write(Address::new(start), &vec![0xa5; size]).await;
        assert_eq!(
            bus.send_count(),
            1,
            "地址 {start:#x}，长度 {size}，只允许 CONNECT"
        );
        assert_eq!(
            result.expect_err("非法范围").code(),
            FaultCode::from_const(Domain::Xcp, seq::WRITE)
        );
    }
}

#[tokio::test]
async fn write_span_maximum_verifiable_buffer_ends_on_the_last_address() {
    let bytes: Vec<u8> = (0..u16::MAX).map(|n| n.to_le_bytes()[0]).collect();
    let bus = Arc::new(ScriptedBus::new());
    bus.queue_response(Response::Ok {
        payload: connect_ok_payload(),
    });
    for _ in 0..bytes.len().div_ceil(6) + 2 {
        bus.queue_response(Response::Ok { payload: vec![] });
    }
    for chunk in bytes.chunks(7) {
        bus.queue_response(Response::Ok {
            payload: chunk.to_vec(),
        });
    }
    let mut master = master_with(&bus, 0);
    master.connect(0).await.expect("建链");
    master
        .write(Address::new(0xffff_0001), &bytes)
        .await
        .expect("最后可达字节");
    let frames = bus.sent_frames();
    let split = 2 + bytes.len().div_ceil(6);
    assert_eq!(frames.len(), split + 1 + bytes.len().div_ceil(7));
    assert_eq!(frames[1].data, [0xf6, 0, 0, 0, 1, 0, 0xff, 0xff]);
    assert_eq!(frames[split].data, frames[1].data);
    for (frame, part) in frames[2..split].iter().zip(bytes.chunks(6)) {
        assert_eq!(frame.data[0], 0xf0);
        assert_eq!(usize::from(frame.data[1]), part.len());
        assert_eq!(&frame.data[2..2 + part.len()], part);
    }
    for (frame, part) in frames[split + 1..].iter().zip(bytes.chunks(7)) {
        assert_eq!(frame.data[0], 0xf5);
        assert_eq!(usize::from(frame.data[1]), part.len());
    }
}

#[tokio::test]
async fn write_span_last_single_byte_can_use_short_download() {
    let bus = Arc::new(ScriptedBus::with_fd());
    for payload in [vec![5, 0, 64, 0, 64, 0], vec![], vec![0x4d]] {
        bus.queue_response(Response::Ok { payload });
    }
    let mut master = master_with(&bus, 0);
    master.connect(0).await.expect("建链");
    let err = master
        .write(Address::new(u32::MAX), &[0x4d, 0x4e])
        .await
        .expect_err("不可跨越末地址");
    assert_eq!(bus.send_count(), 1, "不可先发 SHORT_DOWNLOAD");
    assert_eq!(err.code(), FaultCode::from_const(Domain::Xcp, seq::WRITE));
    master
        .write(Address::new(u32::MAX), &[0x4d])
        .await
        .expect("末字节");
    let frames = bus.sent_frames();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[1].data, [0xed, 1, 0, 0, 255, 255, 255, 255, 0x4d]);
    assert_eq!(frames[2].data, [0xf4, 1, 0, 0, 255, 255, 255, 255]);
}

#[tokio::test]
async fn verification_command_must_fit_before_mta_or_download() {
    for cto in [6, 7, 8] {
        let bus = Arc::new(ScriptedBus::new());
        let mut payload = connect_ok_payload();
        payload[2] = cto;
        for payload in [payload, vec![], vec![], vec![0x42]] {
            bus.queue_response(Response::Ok { payload });
        }
        let mut master = master_with(&bus, 0);
        master.connect(0).await.expect("建链");
        let result = master.write(Address::new(0x1000), &[0x42]).await;
        let commands: Vec<_> = bus
            .sent_frames()
            .iter()
            .map(|frame| frame.data[0])
            .collect();
        if cto == 8 {
            result.expect("恰能编码读回");
            assert_eq!(commands, [0xff, 0xf6, 0xf0, 0xf4]);
        } else {
            assert_eq!(
                result.expect_err("读回命令超宽").code(),
                FaultCode::from_const(Domain::Xcp, seq::CODEC)
            );
            assert_eq!(commands, [0xff], "不能先写再发现无法构造校验命令");
        }
    }
}
