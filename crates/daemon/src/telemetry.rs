//! 只读观测投影。采样使用随帧保存的布局，工程在连接期间不可切换。
use crate::service::OpenApeService;
use openape_cal_core::{MeasurementKey, Role, Variable, value};
use openape_proto::{self as p, observation_sample::Sample};
use openape_xcp::DaqLayout;
use std::collections::{HashMap, HashSet};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

type Scalar = (String, Variable);

#[derive(Default)]
struct Projection(HashMap<(u32, u16), Option<Scalar>>);

impl Projection {
    fn new(project: Option<&openape_assembly::LoadedVariables>) -> Self {
        let mut map = Self::default();
        if let Some(project) = project.filter(|p| p.valid)
            && let Some(tree) = project.tree.as_ref()
        {
            let semantics: HashMap<_, _> = project
                .a2l_tree
                .iter()
                .flat_map(|tree| tree.iter())
                .map(|var| (var.symbol(), var))
                .collect();
            for entry in tree.iter() {
                let var = semantics.get(entry.symbol()).copied().unwrap_or(entry);
                if var.role() == Some(Role::Characteristic)
                    || !var.dims().is_empty()
                    || var.address() != entry.address()
                    || var.elem().width() != entry.elem().width()
                {
                    continue;
                }
                let id = MeasurementKey::xcp(var.symbol().clone()).id().to_string();
                // 同地址、同宽度有多个名称时，原始布局无法消除歧义。
                map.0
                    .entry((var.address().get(), var.elem().width().get()))
                    .and_modify(|v| *v = None)
                    .or_insert_with(|| Some((id, var.clone())));
            }
        }
        map
    }

    fn decode(&self, layout: &DaqLayout, pid: u8, payload: &[u8]) -> Vec<p::DaqValue> {
        let Some(entries) = layout.decode(pid, payload) else {
            return Vec::new();
        };
        entries
            .into_iter()
            .enumerate()
            .filter_map(|(i, bytes)| {
                let address = layout.address(pid, i)?.get();
                let (id, var) = self
                    .0
                    .get(&(address, u16::try_from(bytes.len()).ok()?))?
                    .as_ref()?;
                let raw = value::decode(bytes, var.elem(), var.byte_order())?;
                let physical = var
                    .semantics()
                    .scale()
                    .map_or(raw, |scale| scale.apply(raw));
                (raw.is_finite() && physical.is_finite()).then(|| p::DaqValue {
                    id: id.clone(),
                    raw,
                    physical,
                })
            })
            .collect()
    }
}

#[tonic::async_trait]
impl p::telemetry_server::Telemetry for OpenApeService {
    type StreamValuesStream = ReceiverStream<Result<p::TelemetryBatch, Status>>;
    async fn stream_values(
        &self,
        request: Request<p::MixedRequest>,
    ) -> Result<Response<Self::StreamValuesStream>, Status> {
        // 仅协商后的客户端识别空来源边界。旧客户端继续只收真实帧。
        let segments = request
            .metadata()
            .get("x-openape-segments")
            .is_some_and(|v| v == "1");
        let ids: HashSet<_> = request.into_inner().can_ids.into_iter().collect();
        if !ids.is_empty() {
            let binding = self
                .state
                .dbc
                .as_ref()
                .ok_or_else(|| Status::failed_precondition("没有 DBC"))?;
            let known: HashSet<_> = binding
                .signals()
                .map(|s| s.measurement_id().to_string())
                .collect();
            if !ids.is_subset(&known) {
                return Err(Status::invalid_argument("未知 CAN 信号"));
            }
        }
        let link = self.state.link().await;
        let capture = link
            .capture()
            .ok_or_else(|| Status::failed_precondition("尚未连接"))?;
        let projection = Projection::new(self.state.project.read().await.as_ref());
        let mut can = capture.subscribe_can();
        let mut daq = capture.stream().subscribe();
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        self.state.spawn_stream(async move {
            let mut daq_open = true;
            let mut previous_layout = None;
            let mut boundary = false;
            while can.is_some() || daq_open {
                let (sample, values) = tokio::select! {
                    _ = tx.closed() => break,
                    result = async { can.as_mut()?.recv().await }, if can.is_some() => {
                        let Some(v) = result else {
                            can = None;
                            continue;
                        };
                        if segments && can.as_mut().is_some_and(|reader| reader.take_skipped() > 0) {
                            boundary = true;
                        }
                        if !ids.is_empty() && !ids.contains(v.measurement_id().as_str()) {
                            continue;
                        }
                        let sample = p::CanValue {
                            id: v.measurement_id().to_string(),
                            raw: v.raw(),
                            physical: v.physical(),
                            timestamp_us: v.timestamp_us(),
                        };
                        (Sample::Can(sample), Vec::new())
                    }
                    result = daq.recv_with_layout(), if daq_open => {
                        let Some((v, layout)) = result else {
                            daq_open = false;
                            continue;
                        };
                        if segments {
                            boundary |= daq.take_skipped() > 0;
                            if let Some(current) = &layout {
                                boundary |= previous_layout.as_ref().is_some_and(|old| !std::sync::Arc::ptr_eq(old, current));
                                previous_layout = Some(current.clone());
                            }
                        }
                        let values = layout.map_or_else(Vec::new, |l| {
                            projection.decode(&l, v.pid, &v.payload)
                        });
                        let sample = p::DaqSample {
                            pid: v.pid.into(),
                            timestamp_us: v.timestamp_us,
                            payload: v.payload,
                        };
                        (Sample::Daq(sample), values)
                    }
                };
                if std::mem::take(&mut boundary) && tx.send(Ok(p::TelemetryBatch {
                    frame: Some(p::ObservationSample { sample: None }),
                    values: Vec::new(),
                })).await.is_err() {
                    break;
                }
                let frame = Some(p::ObservationSample {
                    sample: Some(sample),
                });
                if tx
                    .send(Ok(p::TelemetryBatch { frame, values }))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_cal_core::{Address, ByteLen, ElemType, Scale, Semantics, Symbol, VariableTree};
    use openape_xcp::DaqSignal;

    #[test]
    fn projection_requires_unique_complete_finite_scalars() {
        let mut project = openape_assembly::load_variables(
            None,
            Some(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../fixtures/a2l/elf-export-golden.a2l")
                    .as_path(),
            ),
        )
        .expect("工程");
        assert!(project.valid);
        let address = Address::new(44);
        let variable = |name| {
            Variable::new(Symbol::new(name).expect("符号"), address, ElemType::F32).with_semantics(
                Semantics::none().with_scale(Scale::Linear {
                    factor: 0.5,
                    offset: -10.0,
                }),
            )
        };
        project.tree = Some(VariableTree::new(vec![variable("rpm")]).expect("变量树"));
        let projection = Projection::new(Some(&project));
        let mut layout = DaqLayout::default();
        let len = ByteLen::new(4).expect("长度");
        layout.insert_odt(0, &[len]);
        layout.insert(1, &[DaqSignal { address, len }]);
        let bytes = 40f32.to_be_bytes();
        assert!(projection.decode(&layout, 0, &bytes).is_empty());
        assert!(projection.decode(&layout, 1, &bytes[..3]).is_empty());
        assert!(
            projection
                .decode(&layout, 1, &f32::NAN.to_be_bytes())
                .is_empty()
        );
        let values = projection.decode(&layout, 1, &bytes);
        assert_eq!(values.len(), 1);
        assert_eq!((values[0].raw, values[0].physical), (40., 10.));
        project.tree =
            Some(VariableTree::new(vec![variable("rpm"), variable("alias")]).expect("别名"));
        assert!(
            Projection::new(Some(&project))
                .decode(&layout, 1, &bytes)
                .is_empty()
        );
    }

    #[test]
    fn projection_requires_matching_scalar_semantics() {
        let measurement = |addr, elem| {
            Variable::new(
                Symbol::new("speed").expect("名称"),
                Address::new(addr),
                elem,
            )
            .with_role(Role::Measurement)
        };
        let primary = measurement(0x1000, ElemType::U16);
        for (semantic, valid) in [
            (primary.clone(), true),
            (primary.clone().with_dims(vec![2]).expect("数组"), false),
            (measurement(0x1004, ElemType::U16), false),
            (measurement(0x1000, ElemType::U32), false),
            (
                primary
                    .clone()
                    .with_semantics(Semantics::none().with_scale(Scale::Linear {
                        factor: f64::MAX,
                        offset: 0.0,
                    })),
                false,
            ),
        ] {
            // 按语义项自己的地址与宽度解码，避免布局查找失败掩盖错误绑定。
            let len = semantic.elem().width();
            let mut layout = DaqLayout::default();
            layout.insert(
                0,
                &[DaqSignal {
                    address: semantic.address(),
                    len,
                }],
            );
            let mut bytes = vec![0; usize::from(len.get())];
            *bytes.last_mut().expect("非空标量") = 2;
            let project = openape_assembly::LoadedVariables {
                project: Default::default(),
                valid: true,
                list: Default::default(),
                tree: Some(VariableTree::new(vec![primary.clone()]).expect("主变量树")),
                a2l_tree: Some(VariableTree::new(vec![semantic]).expect("语义树")),
                mode: openape_cal_core::SourceMode::WithA2l,
            };
            let values = Projection::new(Some(&project)).decode(&layout, 0, &bytes);
            assert_eq!(values.len(), usize::from(valid));
            if valid {
                assert_eq!(values[0].physical, 2.);
            }
        }
    }
}
