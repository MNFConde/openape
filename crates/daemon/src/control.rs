//! 连接切换的锁顺序为配置、连接、工程、独占命令。已开始的总线事务独立于 RPC 生命周期。
use crate::service::{OpenApeService, to_status};
use openape_cal_core::{MeasurementKey, Role};
use openape_proto as proto;
use openape_xcp::{DaqListSpec, DaqSignal};
use tonic::{Request, Response, Status};

type Reply = Result<Response<proto::SessionReport>, Status>;

async fn finish(task: tokio::task::JoinHandle<Reply>) -> Reply {
    task.await
        .map_err(|_| Status::internal("设备操作任务异常"))?
}

#[tonic::async_trait]
impl proto::control_server::Control for OpenApeService {
    async fn connect_ecu(&self, _: Request<proto::Empty>) -> Reply {
        let state = self.state.clone();
        finish(tokio::spawn(async move {
            let config = state.config.read().await;
            let mut link = state.link.write().await;
            if link.session().is_some() {
                return Err(Status::already_exists("请先断开当前连接"));
            }
            let args = state
                .startup
                .as_ref()
                .ok_or_else(|| Status::failed_precondition("没有启动配置"))?;
            if !state.demo && matches!(config.connection(), crate::config::ConnectionConfig::Idle) {
                return Err(Status::failed_precondition("请先配置通道"));
            }
            // 重连沿用本进程的来源登记表：同一来源的代次递增，实例标识不变。
            let registry = state.sources.clone();
            let opened = crate::boot::open_link(
                args,
                state.dbc.clone(),
                &config,
                state.metrics().clone(),
                registry,
            )
            .await
            .map_err(to_status)?;
            *link = opened.link.into_inner();
            Ok(Response::new(link.report()))
        }))
        .await
    }
    async fn disconnect(&self, _: Request<proto::Empty>) -> Reply {
        let state = self.state.clone();
        finish(tokio::spawn(async move {
            let mut link = state.link.write().await;
            *state.leases.lock().await = Default::default();
            link.shutdown().await?;
            Ok(Response::new(link.report()))
        }))
        .await
    }
    async fn set_capture(&self, request: Request<proto::CaptureRequest>) -> Reply {
        let state = self.state.clone();
        let lists = request.into_inner().lists;
        finish(tokio::spawn(async move {
            let config = state.config.read().await;
            let options = config.daq_options();
            let link = state.link().await;
            if link.info().is_none() {
                return Err(Status::failed_precondition("请先连接 ECU"));
            }
            let project = state.project.read().await;
            let tree = project
                .as_ref()
                .filter(|p| p.valid)
                .and_then(|p| p.tree.as_ref())
                .ok_or_else(|| Status::failed_precondition("请先装载有效工程"))?;
            if lists.is_empty() {
                return Err(Status::invalid_argument("采集列表为空"));
            }
            let catalog: std::collections::HashMap<_, _> = tree
                .iter()
                .filter(|v| v.role() != Some(Role::Characteristic))
                .map(|v| (MeasurementKey::xcp(v.symbol().clone()).id().to_string(), v))
                .collect();
            let mut seen = std::collections::HashSet::new();
            let mut specs = Vec::new();
            for list in lists {
                let event = u16::try_from(list.event)
                    .map_err(|_| Status::invalid_argument("事件编号超出范围"))?;
                let divider = u8::try_from(list.prescaler)
                    .map_err(|_| Status::invalid_argument("预分频超出范围"))?;
                let mut signals = Vec::new();
                for id in list.measurement_ids {
                    let var = catalog
                        .get(&id)
                        .ok_or_else(|| Status::invalid_argument(format!("未知观测量 {id}")))?;
                    if !seen.insert(id) {
                        return Err(Status::invalid_argument("重复观测量"));
                    }
                    signals.push(DaqSignal {
                        address: var.address(),
                        len: var
                            .byte_len()
                            .ok_or_else(|| Status::invalid_argument("长度超限"))?,
                    });
                }
                let mut spec = DaqListSpec::new(event, divider, signals)
                    .ok_or_else(|| Status::invalid_argument("预分频必须为 1..255 且列表不能为空"))?
                    .with_address_extension(options.address_extension);
                if options.timestamp {
                    spec = spec.with_timestamp();
                }
                specs.push(spec);
            }
            link.exclusive()
                .await?
                .reconfigure_daq(&specs)
                .await
                .map_err(to_status)?;
            Ok(Response::new(link.report()))
        }))
        .await
    }
}
