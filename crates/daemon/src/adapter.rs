//! 适配模型的服务编排：能力查询与带版本订阅。
//!
//! 这里是服务编排层，不认任何具体后端：来源能力从装配层的能力表查，事件从
//! 采集泵的统一事件流水取。线格式与域类型之间只做翻译，判定（版本交集、能力
//! 子集、陈旧代次）都调 `cal-core` 的纯函数，服务端与客户端不会各写一套。

use openape_assembly::backend::Backend;
use openape_cal_core::MeasurementId;
use openape_cal_core::adapter::{
    AdapterEvent as DomainEvent, Capability, ConfigRevision, ConnectionEpoch, DaemonInstanceId,
    EventData, EventIdentity, EventTime, FrameFormat, Gap, GapReason, RawCanFrame as DomainRawCan,
    Seq, SignalValue, SourceId, TimeAnomaly, TimeOrigin, XcpDto as DomainDto, negotiate_version,
    require_subset,
};
use openape_proto as proto;
use openape_session::EventRecord;
mod queue;
pub use queue::Subscription;
use tonic::{Request, Response, Status};

use crate::service::OpenApeService;

#[tonic::async_trait]
impl proto::adapter_server::Adapter for OpenApeService {
    type SubscribeVersionedStream = Subscription;

    async fn query_capabilities(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::AdapterCapabilities>, Status> {
        let tx = self.state.config_tx.lock().await;
        let link = self.state.link().await;
        let metadata = link.events().metadata().clone();
        let active_source = link.source().clone();
        drop(link);
        let active = self.active_sources(&active_source, metadata.source());
        let table = openape_assembly::capabilities::table();
        let sources = table
            .iter()
            .map(|descriptor| {
                let caps = descriptor.capabilities();
                let (enumeration, channels, diagnostic) = enumeration_of(descriptor.id(), caps);
                proto::AdapterSource {
                    source_id: descriptor.id().to_string(),
                    label: descriptor.label().to_owned(),
                    capabilities: caps.labels().into_iter().map(str::to_owned).collect(),
                    active: active.contains(descriptor.id()),
                    enumeration: enumeration.to_owned(),
                    channels,
                    diagnostic,
                }
            })
            .collect();
        Ok(Response::new(proto::AdapterCapabilities {
            instance_id: self.state.sources.instance().to_string(),
            versions: openape_cal_core::adapter::ADAPTER_MODEL_VERSIONS.to_vec(),
            config_revision: u32::try_from(tx.gate.revision().get()).unwrap_or(u32::MAX),
            sources,
            active_source: active_source.to_string(),
            connection_epoch: metadata.epoch().get(),
        }))
    }

    async fn subscribe_versioned(
        &self,
        request: Request<proto::VersionedSubscribeRequest>,
    ) -> Result<Response<Self::SubscribeVersionedStream>, Status> {
        let request = request.into_inner();
        // 版本协商取交集最高项；空列表不是"随便"。
        let version = negotiate_version(
            &openape_cal_core::adapter::ADAPTER_MODEL_VERSIONS,
            &request.versions,
        )
        .map_err(|err| Status::failed_precondition(err.to_string()))?;
        // 能力标签逐个解析：不认识的标签点名，不静默丢。
        let requested = openape_cal_core::adapter::CapabilitySet::from_labels(
            request.capabilities.iter().map(String::as_str),
        )
        .map_err(|err| Status::invalid_argument(err.to_string()))?;
        if requested.is_empty() {
            return Err(Status::invalid_argument(
                "订阅必须声明至少一项能力：空选择不当作全部能力",
            ));
        }

        let link = self.state.link().await;
        let metadata = link.events().metadata().clone();
        let event_source = metadata.source().clone();
        let active_source = link.source().clone();
        let requested_source = if request.source_id.trim().is_empty() {
            event_source.clone()
        } else {
            SourceId::new(&request.source_id)
                .map_err(|err| Status::invalid_argument(err.to_string()))?
        };
        // 能力按本进程实际在用的来源核。旧单源投影（default）不在能力表里，
        // 未接入的来源应当立即拒绝，避免订阅者无期限等待。
        let table = openape_assembly::capabilities::table();
        let active = self.active_sources(&active_source, &event_source);
        let projected = requested_source == SourceId::legacy_default()
            || requested_source == event_source
            || active.contains(&requested_source);
        if !projected {
            return Err(Status::not_found("来源未接入，请重新查询当前能力"));
        }
        let declared = active.iter().map(|source| table.capabilities(source)).fold(
            openape_cal_core::adapter::CapabilitySet::new(),
            |set, caps| set.union(&caps),
        );
        require_subset(&requested, &declared)
            .map_err(|gap| Status::failed_precondition(gap.to_string()))?;
        if let Some(cap) = requested.iter().find(|cap| {
            !matches!(
                cap,
                Capability::RawReceive | Capability::DtoStream | Capability::SignalValues
            )
        }) {
            return Err(Status::failed_precondition(format!(
                "{} 不产生观测流，请选择 raw_receive、dto_stream 或 signal_values",
                cap.label()
            )));
        }
        // 陈旧代次：请求来自重连之前，直接拒绝而不是让调用方等一条不会来的流。
        if let Some(expected) = request.expected_epoch
            && expected != metadata.epoch().get()
        {
            return Err(Status::failed_precondition(format!(
                "请求来自旧建链代次 {expected}，当前代次 {}：请重新查询能力后再订阅",
                metadata.epoch().get()
            )));
        }
        // 旧单源投影与活动来源是同一股流：两者按事件来源过滤，其余按名字过滤。
        let filter = if requested_source == event_source || requested_source == active_source {
            None
        } else {
            Some(requested_source)
        };
        let mut reader = link.events().subscribe();
        drop(link);

        let (tx, rx) = queue::channel()?;
        self.state.spawn_stream(async move {
            let mut seq = 0u64;
            loop {
                let record = tokio::select! {
                    biased;
                    ()=tx.closed()=>break,
                    next=reader.recv()=>match next{Some(item)=>item,None=>break},
                };
                let skipped = reader.take_skipped();
                if skipped > 0 {
                    let Some(next) = seq.checked_add(1) else {
                        break;
                    };
                    seq = next;
                    // 覆盖发生在过滤之前，无法推断其中有多少条匹配。
                    let mut gap = to_proto(version, &record);
                    gap.delivery_seq = seq;
                    // 过滤前的覆盖数只代表原始广播事件。没有可证明的首个源序号。
                    gap.seq = 0;
                    gap.device_time = None;
                    gap.payload = Some(proto::adapter_event::Payload::Gap(proto::GapSample {
                        reason: "upstream_lag_before_filter".into(),
                        skipped,
                    }));
                    if !tx.send(gap) {
                        break;
                    }
                }
                if filter
                    .as_ref()
                    .is_some_and(|id| record.event().identity().source() != id)
                {
                    continue;
                }
                let selected = match record.event().data() {
                    EventData::RawCan(_) => requested.contains(Capability::RawReceive),
                    EventData::XcpDto(_) => requested.contains(Capability::DtoStream),
                    EventData::Signal(_) => requested.contains(Capability::SignalValues),
                    _ => true,
                };
                if !selected {
                    continue;
                }
                let Some(next) = seq.checked_add(1) else {
                    break;
                };
                seq = next;
                let mut message = to_proto(version, &record);
                message.delivery_seq = seq;
                if !tx.send(message) {
                    break;
                }
            }
        });
        Ok(Response::new(rx))
    }
}

impl OpenApeService {
    /// 本进程里真的在供给事件的来源。
    ///
    /// 流上的来源标识是旧单源的固定投影（`default`），但它背后的能力来自这
    /// 几条来源：连接用的那条、装载了的 DBC 绑定、以及装载了的描述文件。
    fn active_sources(&self, active_source: &SourceId, event_source: &SourceId) -> Vec<SourceId> {
        let mut sources = vec![active_source.clone()];
        // 事件来源若本身在能力表里（v2 配置会这么用），它也参与。
        if event_source != &SourceId::legacy_default() {
            sources.push(event_source.clone());
        }
        if self.state.dbc.is_some() {
            sources.push(SourceId::constant(
                openape_assembly::capabilities::sources::DBC,
            ));
        }
        if self.state.tree().is_some() {
            sources.push(SourceId::constant(match self.state.mode {
                openape_cal_core::SourceMode::WithA2l => {
                    openape_assembly::descriptors::sources::A2L
                }
                openape_cal_core::SourceMode::ElfOnly => {
                    openape_assembly::descriptors::sources::ELF
                }
            }));
        }
        sources
    }
}

/// 枚举结果的三种状态不合并：不支持、成功（可能是空列表）、失败。
fn enumeration_of(
    source: &SourceId,
    capabilities: &openape_cal_core::adapter::CapabilitySet,
) -> (&'static str, Vec<String>, String) {
    use openape_cal_core::adapter::{Capability, EnumerationOutcome};
    if !capabilities.contains(Capability::Enumerate) {
        return (
            "unsupported",
            Vec::new(),
            "该来源没有声明枚举能力：只能按已知通道打开".to_owned(),
        );
    }
    let Some(backend) = Backend::parse(source.as_str()) else {
        return (
            "unsupported",
            Vec::new(),
            "该来源没有可用的枚举入口".to_owned(),
        );
    };
    match backend.enumerate_outcome() {
        EnumerationOutcome::Channels { channels, .. } => ("channels", channels, String::new()),
        outcome @ (EnumerationOutcome::Unsupported { .. } | EnumerationOutcome::Failed { .. }) => (
            outcome.label(),
            Vec::new(),
            outcome.reason().unwrap_or_default().to_owned(),
        ),
    }
}

/// 域事件转线格式。版本号写进每条消息，客户端不必猜自己在读哪一版。
pub fn to_proto(version: u32, record: &EventRecord) -> proto::AdapterEvent {
    let event = record.event();
    let identity = event.identity();
    let time = event.time();
    let (anomaly, previous) = match time.anomaly() {
        Some(TimeAnomaly::Regression { previous_us, .. }) => ("regression", *previous_us),
        _ => ("", 0),
    };
    let payload = match event.data() {
        EventData::RawCan(frame) => proto::adapter_event::Payload::RawCan(proto::RawCanFrame {
            id: frame.id(),
            extended: frame.extended(),
            data: frame.data().to_vec(),
            format: frame.format().label().to_owned(),
        }),
        EventData::XcpDto(dto) => proto::adapter_event::Payload::XcpDto(proto::XcpDtoSample {
            pid: u32::from(dto.pid()),
            payload: dto.payload().to_vec(),
        }),
        EventData::Signal(value) => proto::adapter_event::Payload::Signal(proto::SignalSample {
            measurement_id: value.measurement().to_string(),
            raw: value.raw(),
            physical: value.physical(),
            unit: value.unit().to_owned(),
        }),
        EventData::Gap(gap) => proto::adapter_event::Payload::Gap(proto::GapSample {
            reason: gap.reason().label().to_owned(),
            skipped: gap.skipped(),
        }),
        // 新增载荷类型必须同步线格式，不许静默丢字段。
        other => proto::adapter_event::Payload::Gap(proto::GapSample {
            reason: format!("unsupported:{}", other.label()),
            skipped: 0,
        }),
    };
    proto::AdapterEvent {
        delivery_seq: 0,
        version,
        instance_id: identity.instance().to_string(),
        source_id: identity.source().to_string(),
        connection_epoch: identity.epoch().get(),
        seq: identity.seq().get(),
        timestamp_us: event.timestamp_us(),
        config_revision: event.config_revision().get(),
        time_origin: time.origin().label().to_owned(),
        time_anomaly: anomaly.to_owned(),
        time_anomaly_previous_us: previous,
        device_time: time.device().map(|device| proto::DeviceTimestamp {
            source: device.source().to_owned(),
            unit: device.unit().to_owned(),
            value: device.value(),
        }),
        payload: Some(payload),
    }
}

/// 线格式转回域事件。不认识的标签一律报错并点名——读不回来就不假装读回来了。
///
/// 布局引用不在线上传（布局属会话状态），转回来的记录没有布局。
pub fn from_proto(message: &proto::AdapterEvent) -> Result<EventRecord, String> {
    let instance = DaemonInstanceId::new(&message.instance_id)
        .map_err(|err| format!("实例标识不合法：{err}"))?;
    let source =
        SourceId::new(&message.source_id).map_err(|err| format!("来源标识不合法：{err}"))?;
    let origin = TimeOrigin::parse(&message.time_origin)
        .ok_or_else(|| format!("未知的时间原点标签 {:?}", message.time_origin))?;
    let mut time = EventTime::new(message.timestamp_us, origin);
    if let Some(device) = message.device_time.as_ref() {
        time = time.with_device(openape_cal_core::adapter::DeviceTimestamp::new(
            device.source.clone(),
            device.unit.clone(),
            device.value,
        ));
    }
    if !message.time_anomaly.is_empty() {
        if message.time_anomaly != "regression" {
            return Err(format!("未知的时间异常标签 {:?}", message.time_anomaly));
        }
        time = time.with_anomaly(TimeAnomaly::Regression {
            previous_us: message.time_anomaly_previous_us,
            current_us: message.timestamp_us,
        });
    }
    let data = match message.payload.as_ref() {
        Some(proto::adapter_event::Payload::RawCan(frame)) => {
            let format = FrameFormat::parse(&frame.format)
                .ok_or_else(|| format!("未知的帧格式标签 {:?}", frame.format))?;
            EventData::RawCan(DomainRawCan::new(
                frame.id,
                frame.extended,
                frame.data.clone(),
                format,
            ))
        }
        Some(proto::adapter_event::Payload::XcpDto(dto)) => {
            let pid =
                u8::try_from(dto.pid).map_err(|_| format!("ODT 编号 {} 超出 0..=255", dto.pid))?;
            EventData::XcpDto(DomainDto::new(pid, dto.payload.clone()))
        }
        Some(proto::adapter_event::Payload::Signal(signal)) => {
            let measurement = MeasurementId::from_wire(&signal.measurement_id)
                .ok_or_else(|| format!("未知的观测量 ID {:?}", signal.measurement_id))?;
            EventData::Signal(SignalValue::new(
                measurement,
                signal.raw,
                signal.physical,
                signal.unit.clone(),
            ))
        }
        Some(proto::adapter_event::Payload::Gap(gap)) => {
            let reason = GapReason::parse(&gap.reason)
                .ok_or_else(|| format!("未知的缺口原因 {:?}", gap.reason))?;
            EventData::Gap(Gap::new(reason, gap.skipped))
        }
        None => return Err("事件没有载荷：四种载荷必须有一个".to_owned()),
    };
    Ok(EventRecord::new(
        DomainEvent::new(
            EventIdentity::new(
                instance,
                source,
                ConnectionEpoch::new(message.connection_epoch),
                Seq::new(message.seq),
            ),
            time,
            ConfigRevision::new(message.config_revision),
            data,
        ),
        None,
    ))
}
