//! 两种来源共享采集时钟，按到达顺序推送。保留原始 DTO 的 PID 与有效载荷。
use crate::service::OpenApeService;
use openape_proto::{self as p, observation_sample::Sample};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

#[tonic::async_trait]
impl p::observation_server::Observation for OpenApeService {
    type StreamMixedStream = ReceiverStream<Result<p::ObservationSample, Status>>;
    async fn stream_mixed(
        &self,
        request: Request<p::MixedRequest>,
    ) -> Result<Response<Self::StreamMixedStream>, Status> {
        let ids: std::collections::HashSet<_> = request.into_inner().can_ids.into_iter().collect();
        let binding = self
            .state
            .dbc
            .as_ref()
            .ok_or_else(|| Status::failed_precondition("请先指定 --dbc"))?;
        if ids
            .iter()
            .any(|id| !binding.signals().any(|s| s.measurement_id().as_str() == id))
        {
            return Err(Status::invalid_argument("未知 CAN 信号"));
        }
        let link = self.state.link().await;
        let capture = link
            .capture()
            .ok_or_else(|| Status::failed_precondition("尚未连接"))?;
        let mut can = capture
            .subscribe_can()
            .ok_or_else(|| Status::failed_precondition("CAN 采集已结束"))?;
        let mut daq = capture.stream().subscribe();
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        self.state.spawn_stream(async move {
            let (mut can_open, mut daq_open) = (true, true);
            while can_open || daq_open {
                let sample = tokio::select! {
                    _=tx.closed()=>break,
                    v=can.recv(),if can_open=>{let Some(v)=v else {can_open=false;continue;};
                        if !ids.is_empty() && !ids.contains(v.measurement_id().as_str()){continue;}
                        Sample::Can(p::CanValue{id:v.measurement_id().to_string(),raw:v.raw(),physical:v.physical(),timestamp_us:v.timestamp_us()})
                    }
                    v=daq.recv(),if daq_open=>{let Some(v)=v else{daq_open=false;continue;}; Sample::Daq(p::DaqSample{pid:v.pid.into(),timestamp_us:v.timestamp_us,payload:v.payload})},
                };
                if tx
                    .send(Ok(p::ObservationSample {
                        sample: Some(sample),
                    }))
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
