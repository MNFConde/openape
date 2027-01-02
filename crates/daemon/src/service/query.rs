//! 会话、工程、指标与录制查询。
use super::*;
#[tonic::async_trait]
impl proto::session_server::Session for OpenApeService {
    async fn list_channels(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::ListChannelsResponse>, Status> {
        self.state.interaction.check()?;
        let mut response = Response::new(proto::ListChannelsResponse {
            channels: self.state.backend.enumerate(),
        });
        let capability = if self.state.backend.supports_enumeration() {
            "supported"
        } else {
            "unsupported"
        };
        response.metadata_mut().insert(
            "openape-enumeration",
            tonic::metadata::MetadataValue::from_static(capability),
        );
        Ok(response)
    }

    async fn probe_channel(
        &self,
        request: Request<proto::ProbeChannelRequest>,
    ) -> Result<Response<proto::ChannelProbe>, Status> {
        let link = self.state.link().await;
        let channel = request.into_inner().channel;
        if link.channel() == Some(channel.as_str()) {
            // 已接管：答自己知道的，再去抢一次锁必然撞锁。
            if let Some(session) = link.session() {
                let guard = session.lock().await;
                // 原生协议来源没有帧总线，也就没有通道能力可报：明确拒绝，
                // 不编造一个 CAN 能力出来，也不退回去重新开一遍硬件。
                let (Some(backend), Some(capabilities)) = (guard.backend(), guard.capabilities())
                else {
                    return Err(Status::failed_precondition(format!(
                        "已接管的会话 {channel} 没有原始帧总线，报不出通道能力"
                    )));
                };
                return Ok(Response::new(proto::ChannelProbe {
                    channel,
                    backend: backend.to_owned(),
                    capabilities: Some(proto::BusCapabilities {
                        classic_can: capabilities.classic_can(),
                        can_fd: capabilities.can_fd(),
                        hardware_timestamp: capabilities.hardware_timestamp,
                    }),
                }));
            }
        }
        self.state.interaction.check()?;
        let probe = self.state.backend.probe(&channel).map_err(to_status)?;
        Ok(Response::new(proto::ChannelProbe {
            channel: probe.channel,
            backend: probe.backend.to_owned(),
            capabilities: Some(proto::BusCapabilities {
                classic_can: probe.capabilities.classic_can(),
                can_fd: probe.capabilities.can_fd(),
                hardware_timestamp: probe.capabilities.hardware_timestamp,
            }),
        }))
    }

    async fn read_memory(
        &self,
        request: Request<proto::ReadRequest>,
    ) -> Result<Response<proto::ReadResponse>, Status> {
        let link = self.state.link().await;
        let request = request.into_inner();
        if link.session().is_none() {
            return Err(Status::failed_precondition(
                "daemon 没有接管通道，无法代读；直接连设备或用 CLI 不带 --via-daemon",
            ));
        };
        let address = parse_address(&request.address)?;
        let len = u16::try_from(request.len)
            .ok()
            .and_then(ByteLen::new)
            .ok_or_else(|| Status::invalid_argument(format!("长度 {} 不合法", request.len)))?;

        let mut guard = link.exclusive().await?;
        self.state.interaction.check()?;
        crate::history::step("execute", format!("read bytes={}", len.get()));
        let read = guard.read(address, len).await;
        drop(guard);
        let data = read.map_err(to_status)?;
        crate::history::step("output", format!("bytes={}", data.len()));
        let channel = link.channel().unwrap_or_default().to_owned();
        Ok(Response::new(proto::ReadResponse {
            channel,
            address: address.to_string(),
            len: u32::from(len.get()),
            data_hex: data
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<Vec<_>>()
                .join(" "),
        }))
    }

    async fn get_session(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::SessionReport>, Status> {
        Ok(Response::new(self.state.link().await.report()))
    }

    async fn health(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::HealthStatus>, Status> {
        Ok(Response::new(proto::HealthStatus {
            ok: true,
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }))
    }
}

#[tonic::async_trait]
impl proto::project_server::Project for OpenApeService {
    async fn list_variables(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::VariableList>, Status> {
        if let Some(project) = self.state.project.read().await.as_ref() {
            return Ok(Response::new(project.list.clone()));
        }
        let list = match self.state.variables() {
            Some(list) => (**list).clone(),
            None => proto::VariableList {
                variables: Vec::new(),
                notes: Vec::new(),
                loaded: false,
            },
        };
        Ok(Response::new(list))
    }

    async fn list_faults(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::FaultList>, Status> {
        Ok(Response::new(proto::FaultList {
            faults: self.state.faults(),
        }))
    }
}

#[tonic::async_trait]
impl proto::metrics_server::Metrics for OpenApeService {
    async fn get_metrics(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::MetricsSnapshot>, Status> {
        let snapshot = self.state.metrics().snapshot();
        Ok(Response::new(proto::MetricsSnapshot {
            daq_fps: snapshot.daq_fps,
            daq_frames_total: snapshot.daq_frames_total,
            dropped_frames_total: snapshot.dropped_frames_total,
            latency_p50_us: snapshot.latency_p50_us,
            latency_p99_us: snapshot.latency_p99_us,
            latency_samples: snapshot.latency_samples,
            queue_depth: snapshot.queue_depth,
            rss_bytes: snapshot.rss_bytes,
        }))
    }
}

#[tonic::async_trait]
impl proto::recording_server::Recording for OpenApeService {
    type StreamSamplesStream = ReceiverStream<Result<proto::DaqSample, Status>>;

    /// 离线重开（M5-05）：把 daemon 主机侧的一份 MF4 按点推给客户端。
    ///
    /// 读文件与解列是阻塞 IO，进 `spawn_blocking`；可错部分全部在这个
    /// 任务里做完——错误以 `Status` 交回 async 侧，流建立前就失败，客户端
    /// 拿到的是明确的错误而不是空流。推流在 async 侧做，客户端断开即停。
    async fn open_recording(
        &self,
        request: Request<proto::RecordingRequest>,
    ) -> Result<Response<Self::OpenRecordingStream>, Status> {
        let request = request.into_inner();
        if request.path.trim().is_empty() {
            return Err(Status::invalid_argument(
                "给一个录制文件路径（MF4），离线重开才有数据可推",
            ));
        }
        let path = std::path::PathBuf::from(request.path.trim());
        let channel = request.channel;
        let prepared = tokio::task::spawn_blocking(
            move || -> Result<(Vec<openape_format_mf4::Row>, usize), Status> {
                let reader = openape_format_mf4::Reader::open(&path).map_err(|err| {
                    Status::not_found(format!(
                        "打不开 {}：{err}；确认路径存在且是 openape 录制的 MF4",
                        path.display()
                    ))
                })?;
                if let Err(err) = reader.column(&channel) {
                    // MissingChannel 的文本点名了可用通道，客户端能直接改。
                    return Err(Status::not_found(err.to_string()));
                }
                let rows = reader
                    .rows()
                    .map_err(|err| Status::invalid_argument(err.to_string()))?;
                let index = reader
                    .channel_names()
                    .iter()
                    .position(|name| name == &channel)
                    .ok_or_else(|| {
                        Status::internal(format!("通道 {channel} 在表头里找不到：上面刚验证过存在"))
                    })?;
                Ok((rows, index))
            },
        )
        .await
        .map_err(|err| Status::internal(format!("读录制文件的任务中断：{err}")))?;
        let (rows, index) = prepared?;

        let (tx, rx) = tokio::sync::mpsc::channel(64);
        self.state.spawn_stream(async move {
            for row in rows {
                let point = proto::RecordingPoint {
                    timestamp_us: row.timestamp_us,
                    value: row.values[index],
                };
                if tx.send(Ok(point)).await.is_err() {
                    break;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }

    type OpenRecordingStream = ReceiverStream<Result<proto::RecordingPoint, Status>>;

    async fn stream_samples(
        &self,
        _request: Request<proto::StreamRequest>,
    ) -> Result<Response<Self::StreamSamplesStream>, Status> {
        let link = self.state.link().await;
        let mut reader = link.stream().subscribe();
        let (tx, rx) = tokio::sync::mpsc::channel(32);
        self.state.spawn_stream(async move {
            loop {
                let sample = tokio::select! {
                    biased;
                    () = tx.closed() => break,
                    next = reader.recv() => match next { Some(sample) => sample, None => break },
                };
                let message = proto::DaqSample {
                    pid: u32::from(sample.pid),
                    timestamp_us: sample.timestamp_us,
                    payload: sample.payload,
                };
                // 客户端断开就没必要继续搬：send 失败即退出。
                if tx.send(Ok(message)).await.is_err() {
                    break;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}
