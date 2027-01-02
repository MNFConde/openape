//! 命令持有唯一接收权时，把非响应帧按原序交给原采集泵。
use crate::capture::PumpControl;
use async_trait::async_trait;
use openape_bus::{Bus, BusCapabilities, BusError, CanFrame, CanId};
use openape_xcp_proto::{PID_CMD_RES, PID_ERR};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

pub(crate) struct CommandBus {
    bus: Arc<dyn Bus>,
    response: CanId,
    relay: Mutex<Option<mpsc::WeakSender<PumpControl>>>,
}

impl CommandBus {
    pub(crate) fn new(bus: Arc<dyn Bus>, response: CanId) -> Self {
        Self {
            bus,
            response,
            relay: Mutex::new(None),
        }
    }
    pub(crate) fn forward_to(&self, relay: Option<mpsc::WeakSender<PumpControl>>) {
        *self.relay.lock().unwrap_or_else(|e| e.into_inner()) = relay;
    }
}

#[async_trait]
impl Bus for CommandBus {
    fn backend(&self) -> &'static str {
        self.bus.backend()
    }
    fn channel(&self) -> &str {
        self.bus.channel()
    }
    fn capabilities(&self) -> BusCapabilities {
        self.bus.capabilities()
    }
    fn timestamp_origin(&self) -> Option<Instant> {
        self.bus.timestamp_origin()
    }
    async fn send(&self, frame: CanFrame) -> Result<(), BusError> {
        self.bus.send(frame).await
    }
    async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
        let start = Instant::now();
        let frame = self.bus.recv(timeout).await?;
        if frame.id != self.response || !matches!(frame.data.first(), Some(&PID_CMD_RES | &PID_ERR))
        {
            let relay = self
                .relay
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(mpsc::WeakSender::upgrade);
            if let Some(tx) = relay {
                tokio::time::timeout(
                    timeout.saturating_sub(start.elapsed()),
                    tx.send(PumpControl::Frame(frame.clone())),
                )
                .await
                .map_err(|_| BusError::Closed)?
                .map_err(|_| BusError::Closed)?;
            }
        }
        Ok(frame)
    }
}
