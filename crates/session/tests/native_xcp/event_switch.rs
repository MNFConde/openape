use super::*;

#[derive(Default)]
pub(super) struct Probe(Mutex<Vec<(u16, DaqListSpec, u8)>>);

impl Probe {
    pub(super) async fn submit(&self, index: u16, spec: &DaqListSpec, first: u8) {
        self.0
            .lock()
            .expect("切换记录")
            .push((index, spec.clone(), first));
        if spec.event == 5 {
            std::future::pending::<()>().await;
        }
    }
}

pub(super) fn directory() -> Vec<DaqEvent> {
    [
        (1, "old", 4, 1),
        (2, "full", 4, 1),
        (3, "no-daq", 1, 2),
        (4, "available", 4, 1),
        (5, "pending", 4, 2),
    ]
    .into_iter()
    .map(|(index, name, properties, max_daq_lists)| DaqEvent {
        index,
        name: name.into(),
        properties,
        max_daq_lists,
        time_cycle: 1,
        time_unit: 0,
    })
    .collect()
}

async fn setup(probe: Arc<Probe>) -> (tokio::sync::Mutex<Session>, Fixture, [DaqListSpec; 2]) {
    let dev = fixture_with_switch([Ok(7)], Some(probe));
    let mut session = dev.session();
    session.connect(0).await.expect("连接");
    let lists = [daq_list(2, 1, 0x1000, 2), daq_list(1, 3, 0x1002, 2)];
    session.configure_daq(&lists).await.expect("布局");
    (tokio::sync::Mutex::new(session), dev, lists)
}

#[tokio::test]
async fn switch_validates_identity_and_capacity_before_changing_one_list() {
    let probe = Arc::new(Probe::default());
    let (session, dev, mut lists) = setup(probe.clone()).await;
    let mut gate = Exclusive::acquire(&session, None).await.expect("独占");
    let layout = gate.active_daq().cloned();
    let before = dev.called();
    for (previous, target, name) in [(1, 4, " "), (9, 4, "available")] {
        let fault = gate
            .switch_event(1, previous, target, name)
            .await
            .expect_err("入口拒绝");
        assert_eq!(
            fault.code(),
            FaultCode::from_const(Domain::Session, seq::DAQ_RECONFIGURE)
        );
        assert_eq!(dev.called(), before, "空名和过时事件均不得查询 ECU");
    }
    for (target, name) in [
        (4, "old"),
        (9, "available"),
        (4, "unknown"),
        (2, "full"),
        (3, "no-daq"),
    ] {
        let err = gate
            .switch_event(1, 1, target, name)
            .await
            .expect_err("目录不匹配或目标不可用");
        assert_eq!(
            err.code(),
            FaultCode::from_const(Domain::Session, seq::DAQ_RECONFIGURE)
        );
    }
    gate.switch_event(1, 1, 1, "old")
        .await
        .expect("原目标满额仍可幂等确认");
    assert!(probe.0.lock().expect("切换记录").is_empty());
    assert_eq!(gate.active_lists(), Some(lists.as_slice()));
    gate.switch_event(1, 1, 4, "available").await.expect("切换");
    lists[1].event = 4;
    assert_eq!(*probe.0.lock().expect("记录"), [(1, lists[1].clone(), 8)]);
    assert_eq!(gate.active_lists(), Some(lists.as_slice()));
    assert_eq!(gate.active_daq(), layout.as_ref());
}

#[tokio::test(start_paused = true)]
async fn cancelled_switch_disarms_layout_before_exclusive_access_returns() {
    let probe = Arc::new(Probe::default());
    let (session, _dev, _) = setup(probe.clone()).await;
    let mut gate = Exclusive::acquire(&session, None).await.expect("独占");
    assert!(
        tokio::time::timeout(
            Duration::from_millis(1),
            gate.switch_event(1, 1, 5, "pending")
        )
        .await
        .is_err()
    );
    assert_eq!(probe.0.lock().expect("记录").len(), 1);
    assert!(gate.active_daq().is_none());
    assert!(gate.active_lists().is_none());
}
