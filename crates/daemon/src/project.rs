//! 工程装载只接受启动参数指定的文件，解析完成才切换快照。
use crate::service::OpenApeService;
use openape_cal_core::{MeasurementKey, Symbol};
use openape_proto as proto;
use tonic::{Request, Response, Status};

#[tonic::async_trait]
impl proto::project_loader_server::ProjectLoader for OpenApeService {
    async fn load_project(
        &self,
        _: Request<proto::Empty>,
    ) -> Result<Response<proto::VariableList>, Status> {
        let (elf, a2l) = self.state.paths.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            openape_assembly::load_variables(elf.as_deref(), a2l.as_deref())
        })
        .await
        .map_err(|_| Status::internal("工程解析任务异常"))?
        .ok_or_else(|| Status::failed_precondition("启动时需指定 --elf 或 --a2l"))?;
        if !loaded.valid || loaded.list.variables.is_empty() {
            let message = self.state.project_fault(&loaded);
            return Err(Status::invalid_argument(message));
        }
        let mut link = self.state.link.write().await;
        let mut active = self.state.project.write().await;
        if link.session().is_some()
            && active
                .as_ref()
                .is_none_or(|p| p.list != loaded.list || p.project != loaded.project)
        {
            return Err(Status::failed_precondition(
                "工程已变化，断开会话后重新装载",
            ));
        }
        let list = loaded.list.clone();
        self.state.interaction.check()?;
        // 离线重载的同名量可能更换地址，禁止沿用旧 DAQ 布局。
        if link.session().is_none() {
            link.invalidate_reconnect();
        }
        *active = Some(loaded);
        Ok(Response::new(list))
    }
}

impl OpenApeService {
    async fn items(&self, calibratable: bool) -> Result<Response<proto::ProjectItems>, Status> {
        let guard = self.state.project.read().await;
        let mut items = Vec::new();
        if let Some(binding) = &self.state.dbc
            && !calibratable
        {
            items.extend(binding.signals().map(|signal| {
                let def = signal.definition();
                proto::ProjectItem {
                    id: signal.measurement_id().to_string(),
                    name: signal.signal_name().to_owned(),
                    alias: format!("{}.{}", signal.message_name(), signal.signal_name()),
                    unit: signal.unit().to_owned(),
                    data_type: format!("{}{}", if def.is_signed() { "i" } else { "u" }, def.len()),
                    conversion: format!("raw * {} + {}", def.factor(), def.offset()),
                    ..Default::default()
                }
            }));
        }
        let Some(loaded) = guard.as_ref() else {
            if self.state.dbc.is_none() {
                return Err(Status::failed_precondition("尚未装载工程"));
            }
            return Ok(Response::new(proto::ProjectItems {
                items,
                notes: vec![],
            }));
        };
        for v in loaded
            .project
            .variables
            .iter()
            .filter(|v| v.calibratable == calibratable)
        {
            let symbol =
                Symbol::new(&v.name).ok_or_else(|| Status::invalid_argument("工程符号无效"))?;
            let id = if calibratable {
                v.name.clone()
            } else {
                MeasurementKey::xcp(symbol).id().to_string()
            };
            items.push(proto::ProjectItem {
                id,
                name: v.name.clone(),
                alias: v.alias.clone(),
                address: v.address.clone(),
                data_type: v.data_type.clone(),
                conversion: v.conversion.clone(),
                unit: v.unit.clone(),
                meaning: v.meaning.clone(),
                axis_names: v.axis_names.clone(),
                shape: v.shape.clone(),
                default_period_us: v.default_period_us,
                values: v
                    .values
                    .iter()
                    .map(|e| proto::ValueLabel {
                        raw: e.raw,
                        label: e.label.clone(),
                    })
                    .collect(),
            });
        }
        Ok(Response::new(proto::ProjectItems {
            items,
            notes: loaded.list.notes.clone(),
        }))
    }
}

#[tonic::async_trait]
impl proto::catalog_server::Catalog for OpenApeService {
    async fn list_measurements(
        &self,
        _: Request<proto::Empty>,
    ) -> Result<Response<proto::ProjectItems>, Status> {
        self.items(false).await
    }
    async fn list_characteristics(
        &self,
        _: Request<proto::Empty>,
    ) -> Result<Response<proto::ProjectItems>, Status> {
        self.items(true).await
    }
}

impl crate::service::AppState {
    pub(crate) fn project_fault(&self, loaded: &openape_assembly::LoadedVariables) -> String {
        use openape_diag::{Domain, Fault, FaultCode, Severity};
        let message = format!(
            "工程为空、解析失败或结构冲突：{}",
            loaded.list.notes.join("；")
        );
        self.record_fault(&Fault::new(
            FaultCode::from_const(Domain::Source, 1),
            Severity::Error,
            &message,
        ));
        message
    }
}
