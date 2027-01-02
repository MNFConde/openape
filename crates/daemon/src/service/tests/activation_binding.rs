use super::*;
use openape_session::{EventSequencer, SessionConfig};
use openape_xcp::DaqLayout;

struct IdleBus;

#[async_trait::async_trait]
impl openape_bus::Bus for IdleBus {
    fn backend(&self) -> &'static str {
        "test"
    }

    fn channel(&self) -> &str {
        "test0"
    }

    fn capabilities(&self) -> openape_bus::BusCapabilities {
        openape_bus::BusCapabilities::CLASSIC_SOFT_TIMESTAMP
    }

    async fn send(&self, _frame: openape_bus::CanFrame) -> Result<(), openape_bus::BusError> {
        Ok(())
    }

    async fn recv(
        &self,
        timeout: std::time::Duration,
    ) -> Result<openape_bus::CanFrame, openape_bus::BusError> {
        tokio::time::sleep(timeout).await;
        Err(openape_bus::BusError::Timeout {
            waited_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        })
    }
}

fn captured_state() -> AppState {
    let metrics = Arc::new(Metrics::new());
    let instance = openape_session::fresh_instance_id();
    let sequencer = EventSequencer::new(instance, SourceId::legacy_default());
    sequencer.connect().expect("首次建链代次");
    let session =
        Session::open_with_bus(SessionConfig::new("test0"), Arc::new(IdleBus)).expect("内存会话");
    let capture = session
        .start_capture_events(DaqLayout::default(), CaptureConfig::default(), sequencer)
        .expect("采集事件流");
    AppState::with_capture(
        metrics,
        "test0".to_owned(),
        session,
        capture,
        Some(ConnectInfo {
            resource: 0,
            comm_mode_basic: 0,
            max_cto: 8,
            max_dto: 8,
            protocol_version: None,
            transport_version: None,
        }),
    )
}

#[tokio::test]
async fn with_capture_keeps_probe_available_and_policy_defaults_off() {
    let state = captured_state();
    assert!(
        state.probe_slot.try_acquire().is_ok(),
        "接管设备后的默认状态必须保留探测槽，不能永久 busy"
    );
    assert!(!state.backend_explicit, "with_capture 不得继承显式后端限制");
    assert!(!state.demo, "with_capture 不得自行进入演示固定策略");
}

#[tokio::test]
async fn bind_config_carries_live_epoch_into_commit_gate() {
    let mut state = captured_state();
    let live_epoch = state.link.get_mut().events().metadata().epoch();
    assert_eq!(live_epoch, ConnectionEpoch::new(1));
    state.bind_config(&crate::config::BootConfig::default());
    assert_eq!(state.config_tx.get_mut().gate.epoch(), live_epoch);
}
