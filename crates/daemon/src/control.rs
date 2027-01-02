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
    async fn connect_ecu(&self, request: Request<proto::Empty>) -> Reply {
        self.state
            .interaction
            .once("connect_ecu", request, |_request| async move {
                let state = self.state.clone();
                finish(tokio::spawn(async move {
                    // 持有配置读锁直到链接状态发布，避免建链期间新配置抢先提交。
                    let mut cancel=state.cancel_connect.subscribe();
                    let config = state.config.read().await;
                    let mut link = state.link.write().await;
                    if link.session().is_some() {
                        return Err(Status::already_exists("请先断开当前连接"));
                    }
                    let args = state
                        .startup
                        .as_ref()
                        .ok_or_else(|| Status::failed_precondition("没有启动配置"))?;
                    if !state.demo
                        && matches!(config.connection(), crate::config::ConnectionConfig::Idle)
                    {
                        return Err(Status::failed_precondition("请先配置通道"));
                    }
                    // 重连沿用本进程的来源登记表：同一来源的代次递增，实例标识不变。
                    let registry = state.sources.clone();
                    // 重连只重建连接与只读订阅（建链、配 DAQ、起泵），**不重放写命令**：
                    // 把上次写过的值再写一遍会覆盖别人后来的改动。
                    // 运行期 SetCapture 的布局只恢复列表，不恢复写权、在途命令或脚本状态。
                    let reconnect = link.reconnect_daq(&config);
                    let policy = config.adapter().reconnect();
                    let mut attempt = 0u8;
                    let opened = loop {
                        if cancel.has_changed().unwrap_or(true){return Err(Status::cancelled("已取消重连"));}
                        state.interaction.check()?;
                        let opening = crate::boot::open_link(
                            args,
                            state.dbc.clone(),
                            &config,
                            state.metrics().clone(),
                            registry.clone(),
                            reconnect,
                        );
                        let result = tokio::select! {
                            biased;
                            _ = cancel.changed() => return Err(Status::cancelled("已取消重连")),
                            result = opening => result,
                        };
                        match result {
                            Ok(opened) => break opened,
                            Err(err) if attempt < policy.attempts() => {
                                attempt += 1;
                                tracing::warn!(
                                    attempt,
                                    delay_ms = policy.delay_ms(),
                                    message = %err,
                                    "重建只读连接失败，按配置延时后重试"
                                );
                                tokio::select!{
                                    _=cancel.changed()=>return Err(Status::cancelled("已取消重连")),
                                    ()=tokio::time::sleep(std::time::Duration::from_millis(u64::from(policy.delay_ms())))=>{}
                                }
                            }
                            Err(err) => {
                                if attempt > 0 {
                                    tracing::warn!(attempt, "重连重试已用尽，按原故障上报");
                                }
                                return Err(to_status(err));
                            }
                        }
                    };
                    *link = opened.link.into_inner();
                    // 建链代次与"已建链"要同步给提交守卫：要求断开的变更据此拒绝，
                    // 来自旧连接的提交据此判陈旧。
                    let epoch = link.events().metadata().epoch();
                    let report = link.report();
                    drop(link);
                    let mut tx = state.config_tx.lock().await;
                    tx.gate.set_epoch(epoch);
                    tx.gate.set_linked(true);
                    Ok(Response::new(report))
                }))
                .await
            })
            .await
    }
    async fn disconnect(&self, request: Request<proto::Empty>) -> Reply {
        self.state
            .interaction
            .once("disconnect", request, |_request| async move {
                let state = self.state.clone();
                finish(tokio::spawn(async move {
                    state.interaction.check()?;
                    state.cancel_connect.send_replace(());
                    let config = state.config.read().await;
                    let mut link = state.link.write().await;
                    let mut writes = state.leases.lock().await;
                    state.interaction.check()?;
                    *writes = Default::default();
                    drop(writes);
                    link.shutdown(&config).await?;
                    let report = link.report();
                    drop(link);
                    state.config_tx.lock().await.gate.set_linked(false);
                    Ok(Response::new(report))
                }))
                .await
            })
            .await
    }
    async fn set_capture(&self, request: Request<proto::CaptureRequest>) -> Reply {
        self.state
            .interaction
            .once("set_capture", request, |request| async move {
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
                            let var = catalog.get(&id).ok_or_else(|| {
                                Status::invalid_argument(format!("未知观测量 {id}"))
                            })?;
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
                            .ok_or_else(|| {
                                Status::invalid_argument("预分频必须为 1..255 且列表不能为空")
                            })?
                            .with_address_extension(options.address_extension);
                        if options.timestamp {
                            spec = spec.with_timestamp();
                        }
                        specs.push(spec);
                    }
                    let mut exclusive = link.exclusive().await?;
                    state.interaction.check()?;
                    exclusive.reconfigure_daq(&specs).await.map_err(to_status)?;
                    Ok(Response::new(link.report()))
                }))
                .await
            })
            .await
    }
}

#[cfg(test)]
mod reconnect_tests {
    use super::*;
    use crate::service::AppState;
    use clap::Parser;
    use proto::control_server::Control as _;
    use std::sync::Arc;

    fn idle(demo: bool) -> AppState {
        let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
        let mut args = crate::boot::Args::try_parse_from(["openaped"]).unwrap();
        args.demo = demo;
        state.demo = args.demo;
        state.startup = Some(args);
        state
    }

    #[tokio::test]
    async fn disconnect_revokes_write_lease_and_reconnect_only_restores_capture() {
        let state = idle(true);
        let service = OpenApeService::new(Arc::new(state));
        let request = || Request::new(proto::Empty {});
        let first = service.connect_ecu(request()).await.unwrap().into_inner();
        assert!(first.linked && first.capturing);
        let actor = openape_session::Actor::cli("disconnect").unwrap();
        let token = service
            .state
            .leases
            .lock()
            .await
            .acquire(actor, std::time::Instant::now())
            .unwrap()
            .token()
            .clone();
        drop(service.authorize(token.clone()).await.unwrap());
        let stopped = service.disconnect(request()).await.unwrap().into_inner();
        assert!(!stopped.linked && !stopped.capturing);
        let second = service.connect_ecu(request()).await.unwrap().into_inner();
        assert!(second.linked && second.capturing);
        assert!(service.authorize(token).await.is_err());
        service.disconnect(request()).await.unwrap();
    }

    #[tokio::test]
    async fn disconnect_cancels_queued_connect_before_publishing_a_session() {
        let state = idle(true);
        let service = OpenApeService::new(Arc::new(state));
        let barrier = service.state.config.write().await;
        let mut observed = service.state.cancel_connect.subscribe();
        let connecting = service.clone();
        let pending =
            tokio::spawn(
                async move { connecting.connect_ecu(Request::new(proto::Empty {})).await },
            );
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while service.state.cancel_connect.receiver_count() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("建链请求未登记取消监听");
        let stopping = service.clone();
        let stopped =
            tokio::spawn(async move { stopping.disconnect(Request::new(proto::Empty {})).await });
        tokio::time::timeout(std::time::Duration::from_secs(2), observed.changed())
            .await
            .unwrap()
            .unwrap();
        drop(barrier);
        assert_eq!(
            pending.await.unwrap().unwrap_err().code(),
            tonic::Code::Cancelled
        );
        assert!(!stopped.await.unwrap().unwrap().into_inner().linked);
        assert!(service.state.link().await.session().is_none());
    }

    #[tokio::test]
    async fn retry_exhaustion_warns_only_after_an_actual_retry() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tracing_subscriber::{Layer, prelude::*};
        struct Attempts(Arc<AtomicUsize>);
        impl<S: tracing::Subscriber> Layer<S> for Attempts {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                if *event.metadata().level() == tracing::Level::WARN
                    && event.metadata().target()
                        == module_path!().trim_end_matches("::reconnect_tests")
                {
                    self.0.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        for count in [0, 1] {
            let mut state = idle(false);
            let missing = getrandom::u64().unwrap();
            *state.config.get_mut()=crate::config::BootConfig::from_toml(&format!(
                "schema_version = 2\nreplay = \"absent-{missing}.asc\"\n[adapter]\nreconnect_attempts = {count}\nreconnect_delay_ms = 10\n"
            )).unwrap();
            let service = OpenApeService::new(Arc::new(state));
            let warnings = Arc::new(AtomicUsize::new(0));
            let subscriber = tracing_subscriber::registry().with(Attempts(warnings.clone()));
            let _default = tracing::subscriber::set_default(subscriber);
            assert!(
                service
                    .connect_ecu(Request::new(proto::Empty {}))
                    .await
                    .is_err()
            );
            assert_eq!(warnings.load(Ordering::Relaxed), 2 * count);
            assert!(service.state.link().await.session().is_none());
        }
    }

    #[tokio::test]
    async fn disconnect_drops_old_lease_and_gate_rejects_old_epoch() {
        use openape_cal_core::adapter::ConnectionEpoch;
        use openape_session::{
            ChangeClass, CommitRequest, ConfigOperation, OperationId, ReviewInput,
        };

        let state = idle(true);
        let service = OpenApeService::new(Arc::new(state));
        let request = || Request::new(proto::Empty {});
        service.connect_ecu(request()).await.expect("首次建链");
        let first_epoch = {
            let link = service.state.link().await;
            link.events().metadata().epoch()
        };
        let token = crate::script::grant_lease(&service.state, "human", "disconnect-write")
            .await
            .expect("申请写权");
        drop(
            service
                .authorize(token.clone())
                .await
                .expect("断开前写权限有效"),
        );

        service.disconnect(request()).await.expect("断开");
        assert!(
            service.authorize(token.clone()).await.is_err(),
            "断开必须撤销旧写权"
        );

        let report = service
            .connect_ecu(request())
            .await
            .expect("重连")
            .into_inner();
        assert!(report.linked && report.capturing);
        assert!(
            service.authorize(token).await.is_err(),
            "重连不得复活旧写权"
        );
        let next_token = crate::script::grant_lease(&service.state, "human", "after-reconnect")
            .await
            .expect("重连后可重新申请写权");
        drop(service.authorize(next_token).await.expect("新写权限有效"));

        let second_epoch = {
            let link = service.state.link().await;
            link.events().metadata().epoch()
        };
        assert!(second_epoch > first_epoch, "重连必须推进建链代次");
        assert_eq!(second_epoch, ConnectionEpoch::new(first_epoch.get() + 1));

        let tx = service.state.config_tx.lock().await;
        let review = |epoch| {
            let request = CommitRequest {
                operation: OperationId::new("epoch-check").expect("操作标识"),
                class: ConfigOperation::Apply,
                actor: "human:test".to_owned(),
                instance: tx.gate.instance().clone(),
                expected_epoch: Some(epoch),
                expected_revision: tx.gate.revision(),
                candidate_digest: tx.gate.digest().to_owned(),
            };
            let input = ReviewInput {
                class: ChangeClass::Unchanged,
                violations: Vec::new(),
            };
            tx.gate.review(&request, &input)
        };
        assert_eq!(
            review(first_epoch).expect_err("旧代次必须拒绝").code(),
            "stale_epoch"
        );
        assert!(review(second_epoch).is_ok(), "当前代次可复核");
    }
}
