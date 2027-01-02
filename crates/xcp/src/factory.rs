//! 主站工厂：按传输介质把具体主站构造为 `Box<dyn XcpConnection>`。
//!
//! `session` 只收抽象协议对象，不指名具体主站；选哪台设备、走哪种传输由
//! 装配层决定。XCP-on-CAN 的构造收在这里，不再散落在编排层。

use std::sync::Arc;

use openape_bus::Bus;

use crate::can::{CanXcpMaster, XcpConfig};
use crate::connection::XcpConnection;

/// XCP-on-CAN 主站。帧由 `bus` 收发，建链前可用
/// [`XcpConnection::set_quirks`] 换上对端怪癖声明。
pub fn can_master(bus: Arc<dyn Bus>, config: XcpConfig) -> Box<dyn XcpConnection> {
    Box::new(CanXcpMaster::new(bus, config))
}
