//! 桌面回环订阅。协议类型在此终止，窗口只消费有界队列。
pub mod analysis;
pub mod archive;
pub mod assist;
pub mod editor;
pub mod portable;
pub mod project;
pub mod recording;
pub mod report;
pub mod settings;
use openape_proto::{MixedRequest, observation_sample::Sample, telemetry_client::TelemetryClient};
use openape_workbench::{Event, Point, Raw};
use std::time::Duration;
use tokio::sync::mpsc;
use tonic::transport::Endpoint;

/// 在当前 Tokio 运行时启动一次只读订阅。丢弃接收端会取消连接、等候与发送。
pub fn subscribe(port: u16, can_ids: Vec<String>) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel(4096);
    tokio::spawn(async move {
        tokio::select! {
            () = tx.closed() => {},
            result = pump(port, can_ids, &tx) => {
                let event = match result {
                    Ok(()) => Event::End,
                    Err(e) => Event::Failed(e.to_string()),
                };
                let _ = tx.send(event).await;
            }
        }
    });
    rx
}

async fn pump(
    port: u16,
    can_ids: Vec<String>,
    tx: &mpsc::Sender<Event>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let endpoint = Endpoint::from_shared(format!("http://127.0.0.1:{port}"))?
        .connect_timeout(Duration::from_secs(3));
    let mut client = TelemetryClient::new(endpoint.connect().await?);
    let mut stream = tokio::time::timeout(
        Duration::from_secs(5),
        client.stream_values(MixedRequest { can_ids }),
    )
    .await??
    .into_inner();
    while let Some(message) = stream.message().await? {
        let event = match message.frame.and_then(|frame| frame.sample) {
            Some(Sample::Can(v)) => Event::Value(
                v.id,
                Point {
                    time_us: v.timestamp_us,
                    raw: Raw::Can(v.raw),
                    value: v.physical,
                },
            ),
            Some(Sample::Daq(frame)) => {
                for v in message.values {
                    tx.send(Event::Value(
                        v.id,
                        Point {
                            time_us: frame.timestamp_us,
                            raw: Raw::Daq(v.raw),
                            value: v.physical,
                        },
                    ))
                    .await?;
                }
                Event::DaqReceived
            }
            None => return Err("观测流缺少样本来源".into()),
        };
        tx.send(event).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_proto::{
        CanValue, DaqValue, ObservationSample, TelemetryBatch,
        telemetry_server::{Telemetry, TelemetryServer},
    };
    use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
    use tonic::{Request, Response, Status, transport::Server};
    struct Source(mpsc::Sender<()>);
    #[tonic::async_trait]
    impl Telemetry for Source {
        type StreamValuesStream = ReceiverStream<Result<TelemetryBatch, Status>>;
        async fn stream_values(
            &self,
            request: Request<MixedRequest>,
        ) -> Result<Response<Self::StreamValuesStream>, Status> {
            let (tx, rx) = mpsc::channel(2);
            let value = ObservationSample {
                sample: Some(Sample::Can(CanValue {
                    id: "rpm".into(),
                    timestamp_us: 7,
                    raw: -2,
                    physical: -0.5,
                })),
            };
            match request.into_inner().can_ids.first().map(String::as_str) {
                Some("rpm") => {
                    tx.send(Ok(TelemetryBatch {
                        frame: Some(value),
                        values: vec![],
                    }))
                    .await
                    .unwrap();
                    tx.send(Ok(TelemetryBatch {
                        frame: Some(ObservationSample {
                            sample: Some(Sample::Daq(Default::default())),
                        }),
                        values: vec![DaqValue {
                            id: "xcp:r".into(),
                            raw: 1.5,
                            physical: 3.0,
                        }],
                    }))
                    .await
                    .unwrap();
                }
                Some("bad") => tx.send(Ok(TelemetryBatch::default())).await.unwrap(),
                None => {
                    tx.send(Ok(TelemetryBatch {
                        frame: Some(value),
                        values: vec![],
                    }))
                    .await
                    .unwrap();
                    let done = self.0.clone();
                    tokio::spawn(async move {
                        tx.closed().await;
                        done.send(()).await.unwrap();
                    });
                }
                _ => return Err(Status::invalid_argument("unknown")),
            }
            Ok(Response::new(ReceiverStream::new(rx)))
        }
    }
    #[tokio::test]
    async fn loopback_stream_filters_finishes_and_cancels() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut done) = mpsc::channel(1);
        let server = tokio::spawn(
            Server::builder()
                .add_service(TelemetryServer::new(Source(tx)))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut rx = subscribe(port, vec!["rpm".into()]);
            assert_eq!(
                rx.recv().await,
                Some(Event::Value(
                    "rpm".into(),
                    Point {
                        time_us: 7,
                        raw: Raw::Can(-2),
                        value: -0.5
                    }
                ))
            );
            assert_eq!(
                rx.recv().await,
                Some(Event::Value(
                    "xcp:r".into(),
                    Point {
                        time_us: 0,
                        raw: Raw::Daq(1.5),
                        value: 3.0
                    }
                ))
            );
            assert_eq!(rx.recv().await, Some(Event::DaqReceived));
            assert_eq!(rx.recv().await, Some(Event::End));
            assert_eq!(rx.recv().await, None);
            for id in ["bad", "unknown"] {
                let mut rx = subscribe(port, vec![id.into()]);
                assert!(matches!(rx.recv().await, Some(Event::Failed(_))));
                assert_eq!(rx.recv().await, None);
            }
            let mut rx = subscribe(port, vec![]);
            assert!(matches!(rx.recv().await, Some(Event::Value(..))));
            drop(rx);
            assert_eq!(done.recv().await, Some(()));
        })
        .await
        .unwrap();
        server.abort();
    }
}
