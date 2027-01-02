use super::*;
fn reply(bus: &ScriptedBus, data: &[u8]) {
    bus.queue_response(Response::Ok {
        payload: data.to_vec(),
    });
}
async fn connected(cto: u8) -> (Arc<ScriptedBus>, CanXcpMaster) {
    let bus = Arc::new(ScriptedBus::new());
    let mut config = XcpConfig::new(CanId::Standard(0x600), CanId::Standard(0x601));
    config.timeout = Duration::from_secs(10);
    config.retries = 0;
    let mut master = CanXcpMaster::new(bus.clone(), config);
    bus.queue_frame(CanId::Standard(0x602), vec![0xff]);
    bus.queue_frame(CanId::Standard(0x601), vec![1, 3]);
    reply(&bus, &[5, 0, cto, 8, 0]);
    let info = master.connect(0).await.expect("最短合法响应");
    assert_eq!(info.max_cto, u16::from(cto));
    assert_eq!(bus.send_count(), 1);
    let waits = bus.waits.lock().expect("时限").clone();
    assert_eq!(waits.len(), 3);
    assert!(
        waits
            .iter()
            .all(|w| !w.is_zero() && *w <= Duration::from_secs(10))
    );
    assert!(waits.windows(2).all(|w| w[1] <= w[0]));
    (bus, master)
}

#[tokio::test]
async fn timeout_guidance_distinguishes_replayable_queries() {
    for retries in [0, 1] {
        let bus = Arc::new(ScriptedBus::new());
        let err = master_with(&bus, retries)
            .status()
            .await
            .expect_err("从站无响应");
        assert_eq!(err.code(), FaultCode::from_const(Domain::Xcp, seq::TIMEOUT));
        assert_eq!(bus.send_count(), usize::from(retries) + 1);
        assert!(err.hint().expect("操作提示").contains(if retries == 0 {
            "禁止直接重放"
        } else {
            "标识符一致"
        }));
    }
}

#[tokio::test]
async fn event_names_use_remaining_bytes_and_fallback_terminator() {
    let (bus, mut master) = connected(8).await;
    reply(&bus, &[0, 0, 0, 2, 0]);
    reply(&bus, &[4, 2, 9, 5, 3]);
    reply(&bus, b"abcdefg");
    reply(&bus, b"hi");
    reply(&bus, &[4, 1, 0]);
    reply(&bus, b"rpm\0pad");
    let events = master.daq_events().await.expect("两项");
    assert_eq!(events.len(), 2);
    assert_eq!(
        (
            events[0].name.as_str(),
            events[0].time_cycle,
            events[0].time_unit
        ),
        ("abcdefghi", 5, 3)
    );
    assert_eq!((events[1].name.as_str(), events[1].time_unit), ("rpm", 0));
    let lengths: Vec<_> = bus
        .sent_frames()
        .iter()
        .filter(|f| f.data[0] == 0xf5)
        .map(|f| f.data[1])
        .collect();
    assert_eq!(lengths, [7, 2, 7]);
}

#[tokio::test]
async fn switched_list_restarts_with_original_pid_and_timestamp() {
    let (bus, mut master) = connected(8).await;
    assert!(master.supports_list_switch());
    let spec = DaqListSpec::new(
        0x1234,
        3,
        vec![DaqSignal {
            address: Address::new(0),
            len: ByteLen::TWO,
        }],
    )
    .expect("列表")
    .with_timestamp();
    for pid in [7, 8] {
        reply(&bus, &[]);
        reply(&bus, &[]);
        reply(&bus, &[pid]);
        let result = master.switch_list(2, &spec, 7).await;
        if pid == 7 {
            result.expect("切换")
        } else {
            assert_eq!(
                result.expect_err("PID 改变").code(),
                FaultCode::from_const(Domain::Xcp, seq::DAQ)
            );
        }
    }
    let frames = bus.sent_frames();
    assert_eq!(frames.len(), 7);
    for group in frames[1..].as_chunks::<3>().0 {
        assert_eq!(&group[0].data[..4], &[0xde, 0, 2, 0]);
        assert_eq!(&group[1].data[..8], &[0xe0, 0x10, 2, 0, 0x34, 0x12, 3, 0]);
        assert_eq!(&group[2].data[..4], &[0xde, 1, 2, 0]);
    }
}

#[tokio::test]
async fn zero_download_capacity_rejects_before_positioning() {
    let (bus, mut master) = connected(2).await;
    let err = master
        .write(Address::new(0), &[1])
        .await
        .expect_err("没有下载空间");
    assert_eq!(err.code(), FaultCode::from_const(Domain::Xcp, seq::CODEC));
    assert!(err.message().contains("放不下写入数据"));
    assert_eq!(bus.send_count(), 1);
}

#[tokio::test]
async fn list_count_precedes_item_checks_only_beyond_u16() {
    let (bus, master) = connected(8).await;
    let mut spec = DaqListSpec::new(
        1,
        1,
        vec![DaqSignal {
            address: Address::new(1),
            len: ByteLen::TWO,
        }],
    )
    .expect("列表");
    spec.signals.clear();
    let lists = vec![spec; 65536];
    assert!(
        master
            .validate_daq(&lists[..65535])
            .expect_err("首项为空")
            .message()
            .contains("没有任何信号")
    );
    assert!(
        master
            .validate_daq(&lists)
            .expect_err("数量")
            .message()
            .contains("u16")
    );
    assert_eq!(bus.send_count(), 1);
}
