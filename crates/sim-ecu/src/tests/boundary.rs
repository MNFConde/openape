use super::*;

#[test]
fn upload_override_remainder_and_session_cursor_reset_at_zero() {
    let mut ecu = ecu();
    ecu.poke(0, &[0x11, 0x22]);
    assert_eq!(
        expect_ok(
            send(&mut ecu, Command::Upload { len: 1 }),
            CommandCode::Upload
        ),
        vec![0x11],
        "新会话的传输地址从零开始"
    );
    expect_ok(
        send(&mut ecu, Command::GetDaqEventInfo { event: 1 }),
        CommandCode::GetDaqEventInfo,
    );
    assert_eq!(
        expect_ok(
            send(&mut ecu, Command::Upload { len: 4 }),
            CommandCode::Upload
        ),
        b"sim-".to_vec()
    );
    assert_eq!(
        expect_ok(
            send(&mut ecu, Command::Upload { len: 4 }),
            CommandCode::Upload
        ),
        b"slow".to_vec(),
        "恰好读完事件名的剩余部分"
    );

    expect_ok(
        send(&mut ecu, Command::GetDaqEventInfo { event: 0 }),
        CommandCode::GetDaqEventInfo,
    );
    expect_ok(send(&mut ecu, Command::Disconnect), CommandCode::Disconnect);
    assert_eq!(
        expect_ok(
            send(&mut ecu, Command::Upload { len: 1 }),
            CommandCode::Upload
        ),
        vec![0x11],
        "断链清空旁路缓冲并把传输地址归零"
    );
}

#[test]
fn page_count_boundary_is_rejected_without_changing_the_page() {
    let mut ecu = ecu();
    expect_ok(
        send(
            &mut ecu,
            Command::SetCalPage {
                mode: 0,
                segment: 0,
                page: 1,
            },
        ),
        CommandCode::SetCalPage,
    );
    assert_eq!(
        send(
            &mut ecu,
            Command::SetCalPage {
                mode: 0,
                segment: 0,
                page: PAGE_COUNT as u8,
            }
        ),
        err(ErrorCode::PageNotValid)
    );
    assert_eq!(
        expect_ok(
            send(
                &mut ecu,
                Command::GetCalPage {
                    mode: 0,
                    segment: 0,
                }
            ),
            CommandCode::GetCalPage
        ),
        vec![0, 0, 1],
        "拒绝越界页不能改变活动页"
    );
}

#[test]
fn seed_requests_validate_mode_and_advance_counter() {
    let mut ecu = protected_ecu();
    for (mode, resource) in [(2, resource::CAL_PAG), (1, 0), (1, 3)] {
        assert_eq!(
            send(&mut ecu, Command::GetSeed { mode, resource }),
            err(ErrorCode::CmdSyntax)
        );
    }
    assert_eq!(
        expect_ok(
            send(
                &mut ecu,
                Command::GetSeed {
                    mode: 1,
                    resource: resource::CAL_PAG,
                }
            ),
            CommandCode::GetSeed
        ),
        vec![0]
    );

    let first = take_seed(&mut ecu);
    let second = take_seed(&mut ecu);
    assert_eq!(first, ExampleSeedKey::seed(1).to_vec());
    assert_eq!(second, ExampleSeedKey::seed(2).to_vec());
}

#[test]
fn disconnect_blocks_follow_up_until_explicit_connect() {
    let mut ecu = ecu().with_scenario(SimScenario::new().with_fault(FaultPoint::once(
        CommandCode::Upload,
        1,
        ScenarioFault::Disconnect,
    )));
    let read = Command::Upload { len: 1 }.encode().expect("命令可编码");
    assert!(ecu.handle_scenario(&read).is_some());
    assert!(ecu.handle_scenario(&read).is_none());
    assert!(ecu.handle_scenario(&read).is_none());
    assert!(
        ecu.handle_scenario(&Command::Connect { mode: 0 }.encode().expect("命令可编码"))
            .is_some()
    );
    assert!(ecu.handle_scenario(&read).is_some());
}

#[tokio::test]
async fn successful_can_dto_counts_once() {
    use openape_bus::{BusCapabilities, BusError};

    struct Capture;

    #[async_trait::async_trait]
    impl Bus for Capture {
        fn backend(&self) -> &'static str {
            "memory"
        }

        fn channel(&self) -> &str {
            "test"
        }

        fn capabilities(&self) -> BusCapabilities {
            BusCapabilities::CLASSIC_SOFT_TIMESTAMP
        }

        async fn recv(&self, _timeout: Duration) -> Result<CanFrame, BusError> {
            unreachable!()
        }

        async fn send(&self, frame: CanFrame) -> Result<(), BusError> {
            assert_eq!(frame.data, [0, 17, 29]);
            Ok(())
        }
    }

    let mut ecu = ecu();
    daily_configure(&mut ecu);
    ecu.poke(0x1000, &[17, 29]);
    ecu.daq.start_stop_synch(true);
    let metrics = Metrics::new();
    let bus: Arc<dyn Bus> = Arc::new(Capture);
    emit_daq(&mut ecu, &bus, &metrics).await;
    let snapshot = metrics.snapshot();
    assert_eq!(
        (snapshot.daq_frames_total, snapshot.dropped_frames_total),
        (1, 0)
    );
}
