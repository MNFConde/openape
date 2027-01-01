//! 配置 RPC 不写回启动文件，离线应用整份 TOML 后返回合并结果。
//!
//! 旧的 `GetConfig` / `SetConfig` 形状不变（M9-02 起 `SetConfig` 走配置提交守卫
//! 的同一条路径）：保留"变更要求先断开"的限制，并禁止用 v1 文档清空 v2 专有
//! 字段。带代次复核、回滚与账本的新入口在 `adapter_config`。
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
        // 旧的离线入口：与 `AdapterConfig/Apply` 共用同一条提交路径（守卫、快照、
        // 账本、一次发布），只是拒绝时按 gRPC 状态码报，且任何变更都要求先断开。
        self.state.interaction.check()?;
        let input = request.into_inner().toml;
        let submitted = crate::adapter_config::legacy_set_config(self, input).await?;
        Ok(Response::new(effective(
            &submitted.config,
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
    use proto::interaction_server::Interaction as _;
    use std::sync::Arc;
    fn document(body: &str) -> Request<proto::ConfigDocument> {
        Request::new(proto::ConfigDocument {
            toml: format!("schema_version=1\n{body}"),
        })
    }
    #[tokio::test]
    async fn readback_honours_cli_and_rejection_is_atomic() {
        let mut state = AppState::idle(Arc::new(Metrics::new()));
        // 配置事务要有快照与账本：给了状态目录才谈得上提交。
        let dir = std::env::temp_dir().join(format!(
            "openape-config-rpc-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        state.bind_state_dir(&dir).expect("状态目录可用");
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
        drop(service);
        std::fs::remove_dir_all(&dir).expect("清理");
    }

    #[tokio::test]
    async fn takeover_pending_blocks_queued_set_config_before_side_effects() {
        let mut state = AppState::idle(Arc::new(Metrics::new()));
        let dir = std::env::temp_dir().join(format!(
            "openape-config-rpc-takeover-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        state.bind_state_dir(&dir).expect("状态目录可用");
        // 让固定的请求 future 和所有状态引用先离开作用域，等待历史库关闭。
        check_queued_set_config(Arc::new(state), &dir).await;
        std::fs::remove_dir_all(&dir).expect("清理");
    }

    async fn check_queued_set_config(state: Arc<AppState>, dir: &std::path::Path) {
        let service = OpenApeService::new(state.clone());
        let before = service
            .get_config(Request::new(proto::Empty {}))
            .await
            .expect("基线回读")
            .into_inner();

        let permit = state
            .interaction
            .script_permit()
            .await
            .expect("登记在途操作");
        let queued = state.config.write().await;
        let set = service.set_config(document("channel='vcan0'\ntx_id=0x610"));
        tokio::pin!(set);
        tokio::select! {
            biased;
            _ = &mut set => panic!("配置提交应排队等待配置写锁"),
            () = std::future::ready(()) => {}
        }
        let takeover = service.take_over(Request::new(proto::ActorRequest {
            kind: "human".into(),
            name: "operator".into(),
        }));
        tokio::pin!(takeover);
        tokio::select! {
            biased;
            _ = &mut takeover => panic!("在途操作退出前不得完成接管"),
            () = std::future::ready(()) => {}
        }
        assert!(dir.join("takeover.pending").exists(), "接管应登记待核查");
        drop(queued);

        let rejected = set.await.expect_err("接管待核查须拒绝排队提交");
        assert_eq!(rejected.code(), tonic::Code::FailedPrecondition);
        assert!(rejected.message().contains("人工接管待核查"), "{rejected}");
        assert_eq!(
            service
                .get_config(Request::new(proto::Empty {}))
                .await
                .expect("拒绝后回读")
                .into_inner(),
            before
        );
        let snapshots = dir.join(openape_session::config_tx::SNAPSHOT_DIR);
        assert!(
            std::fs::read_dir(&snapshots)
                .expect("快照目录已建")
                .next()
                .is_none(),
            "排队等待后的拒绝不得先写快照"
        );
        let ledger = openape_session::ConfigLedger::open(dir).expect("账本");
        assert!(
            ledger.records().expect("读回账本").is_empty(),
            "拒绝不得写入意图或结果"
        );

        drop(permit);
        takeover.await.expect("接管成功");
    }

    #[tokio::test]
    async fn takeover_pending_blocks_probe_before_device_open() {
        let dir = std::env::temp_dir().join(format!(
            "openape-config-rpc-probe-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建状态目录");
        std::fs::write(dir.join("takeover.pending"), "pending").expect("登记接管");
        let mut state = AppState::idle(Arc::new(Metrics::new()));
        state.bind_state_dir(&dir).expect("状态目录可用");
        let service = OpenApeService::new(Arc::new(state));

        let probe = crate::adapter_config::probe_document(
            &service,
            "schema_version = 1\nchannel = \"vcan0\"\n",
        )
        .await;
        assert!(!probe.ok);
        assert_eq!(probe.device_lock, "released");
        assert!(
            probe.message.contains("人工接管待核查"),
            "{}",
            probe.message
        );
        assert!(
            service
                .get_config(Request::new(proto::Empty {}))
                .await
                .is_ok(),
            "只读配置查询仍可用"
        );
        drop(service);
        std::fs::remove_dir_all(&dir).expect("清理");
    }
}
