//! 配置 RPC 不写回启动文件，离线应用整份 TOML 后返回合并结果。
use crate::config::{BootConfig, ConnectionConfig, DtoHeader};
use crate::service::OpenApeService;
use openape_proto as proto;
use tonic::{Request, Response, Status};

fn effective(config: &BootConfig, backend: &str, demo: bool) -> proto::EffectiveConfig {
    let xcp = config.xcp();
    let mut result = proto::EffectiveConfig {
        schema_version: config.schema_version(),
        backend: backend.to_owned(),
        tx_id: xcp.tx_id,
        rx_id: xcp.rx_id,
        daq_event: xcp.daq_event.into(),
        address_extension: xcp.address_extension.into(),
        daq_timestamp: xcp.daq_timestamp,
        ..Default::default()
    };
    if demo {
        result.backend = "udp".to_owned();
        result.channel = "demo".to_owned();
        return result;
    }
    match config.connection() {
        ConnectionConfig::Idle => {}
        ConnectionConfig::Channel { channel } => result.channel.clone_from(channel),
        ConnectionConfig::Replay { path } => result.replay = path.display().to_string(),
        ConnectionConfig::XcpUdp {
            peer,
            headered,
            dto_header,
        } => {
            result.xcp_udp.clone_from(peer);
            result.xcp_udp_headered = *headered;
            result.dto_header = match dto_header {
                DtoHeader::Standard => "standard",
                DtoHeader::Xcplite => "xcplite",
            }
            .into();
        }
        ConnectionConfig::Socketcand { address, channel } => {
            result.socketcand.clone_from(address);
            result.socketcand_channel.clone_from(channel);
        }
    }
    result
}

#[tonic::async_trait]
impl proto::configuration_server::Configuration for OpenApeService {
    async fn get_config(
        &self,
        _: Request<proto::Empty>,
    ) -> Result<Response<proto::EffectiveConfig>, Status> {
        let current = self.state.config.read().await;
        Ok(Response::new(effective(
            &current,
            self.state.backend.label(),
            self.state.demo,
        )))
    }
    async fn set_config(
        &self,
        request: Request<proto::ConfigDocument>,
    ) -> Result<Response<proto::EffectiveConfig>, Status> {
        if self.state.demo {
            return Err(Status::failed_precondition(
                "演示模式使用固定的进程内 ECU，不能运行时替换配置",
            ));
        }
        let input = request.into_inner().toml;
        let mut current = self.state.config.write().await;
        let mut next = current.clone();
        next.replace_from_toml(&input, &self.state.overrides)
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
        if self.state.dbc.is_some() && matches!(next.connection(), ConnectionConfig::XcpUdp { .. })
        {
            return Err(Status::invalid_argument("UDP 不提供 CAN 信号"));
        }
        if matches!(next.connection(), ConnectionConfig::Replay { .. })
            && next.connection() != current.connection()
        {
            return Err(Status::permission_denied("回放文件只能由本机启动参数指定"));
        }
        if self.state.backend_explicit
            && !matches!(
                next.connection(),
                ConnectionConfig::Idle | ConnectionConfig::Channel { .. }
            )
        {
            return Err(Status::invalid_argument("显式后端与非硬件连接冲突"));
        }
        if *current != next && self.state.link().await.session().is_some() {
            return Err(Status::failed_precondition(
                "连接或回放期间不能替换配置，请先断开",
            ));
        }
        *current = next;
        Ok(Response::new(effective(
            &current,
            self.state.backend.label(),
            false,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::AppState;
    use openape_diag::Metrics;
    use proto::configuration_server::Configuration as _;
    use std::sync::Arc;
    fn document(body: &str) -> Request<proto::ConfigDocument> {
        Request::new(proto::ConfigDocument {
            toml: format!("schema_version=1\n{body}"),
        })
    }
    #[tokio::test]
    async fn readback_honours_cli_and_rejection_is_atomic() {
        let mut state = AppState::idle(Arc::new(Metrics::new()));
        state.overrides.daq_event = Some(12);
        let service = OpenApeService::new(Arc::new(state));
        let udp=service.set_config(document("xcp_udp='127.0.0.1:5555'\ndaq_event=2\ndto_header='xcplite'\nxcp_udp_headered=true")).await.expect("有效配置").into_inner();
        assert_eq!(udp.daq_event, 12);
        assert_eq!(udp.dto_header, "xcplite");
        assert!(udp.xcp_udp_headered);
        for (body, code) in [
            ("replay='private.asc'", tonic::Code::PermissionDenied),
            ("tx_id=2048", tonic::Code::InvalidArgument),
            (
                "channel='can0'\nsocketcand='localhost:29536'",
                tonic::Code::InvalidArgument,
            ),
        ] {
            assert_eq!(
                service
                    .set_config(document(body))
                    .await
                    .expect_err("拒绝")
                    .code(),
                code
            );
            assert_eq!(
                service
                    .get_config(Request::new(proto::Empty {}))
                    .await
                    .expect("回读")
                    .into_inner(),
                udp
            );
        }
        let socket = service
            .set_config(document("socketcand='127.0.0.1:29536'"))
            .await
            .expect("远端")
            .into_inner();
        assert_eq!(socket.socketcand_channel, "vcan0");
        assert!(socket.xcp_udp.is_empty());
        assert_eq!(
            service
                .set_config(document("channel='can0'"))
                .await
                .expect("本地")
                .into_inner()
                .channel,
            "can0"
        );
        assert_eq!(
            service
                .set_config(document(""))
                .await
                .expect("空闲")
                .into_inner()
                .dto_header,
            ""
        );
    }
}
