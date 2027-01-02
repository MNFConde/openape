//! 桌面回环订阅。协议类型在此终止，窗口只消费有界队列。
pub mod analysis;
pub mod archive;
pub mod assist;
pub mod assist_dual;
pub mod assist_formats;
pub mod assist_lease;
pub mod assist_package;
pub mod assist_probe;
pub mod assist_raw;
pub mod assist_read;
pub mod assist_transaction;
mod assist_view;
mod calibration_tools;
pub mod descriptor;
pub mod editor;
pub mod history;
pub mod layout_export;
pub mod operating_point;
mod package;
pub mod portable;
pub use openape_proto::point_request;
pub mod project;
pub mod recording;
pub mod report;
pub mod settings;
pub mod versions;
pub use openape_proto::version_request;
#[cfg(test)]
#[path = "../../daemon/tests/support/test_server.rs"]
mod test_server;
pub mod workflow;
pub use openape_proto::workflow_request;
use openape_proto::{MixedRequest, observation_sample::Sample, telemetry_client::TelemetryClient};
use openape_workbench::{Event, Point, Raw};
use std::time::Duration;
use tokio::sync::mpsc;
use tonic::{Request, metadata::MetadataValue};

const SEGMENTS_HEADER: &str = "x-openape-segments";

enum Sink {
    Plain(mpsc::Sender<Event>),
    Segmented(mpsc::Sender<Option<Event>>),
}

impl Sink {
    async fn closed(&self) {
        match self {
            Self::Plain(tx) => tx.closed().await,
            Self::Segmented(tx) => tx.closed().await,
        }
    }

    async fn event(&self, event: Event) -> bool {
        match self {
            Self::Plain(tx) => tx.send(event).await.is_ok(),
            Self::Segmented(tx) => tx.send(Some(event)).await.is_ok(),
        }
    }

    async fn segment(&self) -> bool {
        match self {
            Self::Segmented(tx) => tx.send(None).await.is_ok(),
            Self::Plain(_) => false,
        }
    }

    fn segmented(&self) -> bool {
        matches!(self, Self::Segmented(_))
    }
}

/// 在当前 Tokio 运行时启动一次只读订阅。丢弃接收端会取消连接、等候与发送。
pub fn subscribe(port: u16, can_ids: Vec<String>) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel(4096);
    spawn_pump(port, can_ids, Sink::Plain(tx));
    rx
}

/// 与 [`subscribe`] 相同，但协商分段标记；空样本批次以 `None` 交付。
pub fn subscribe_segmented(port: u16, can_ids: Vec<String>) -> mpsc::Receiver<Option<Event>> {
    let (tx, rx) = mpsc::channel(4096);
    spawn_pump(port, can_ids, Sink::Segmented(tx));
    rx
}

fn spawn_pump(port: u16, can_ids: Vec<String>, sink: Sink) {
    tokio::spawn(async move {
        tokio::select! {
            () = sink.closed() => {},
            result = pump(port, can_ids, &sink) => {
                let event = match result {
                    Ok(()) => Event::End,
                    Err(e) => Event::Failed(e.to_string()),
                };
                let _ = sink.event(event).await;
            }
        }
    });
}

async fn pump(
    port: u16,
    can_ids: Vec<String>,
    sink: &Sink,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let endpoint = crate::history::endpoint(format!("http://127.0.0.1:{port}"))?
        .connect_timeout(Duration::from_secs(3));
    let mut client = TelemetryClient::new(endpoint.connect().await?);
    let segmented = sink.segmented();
    let mut request = Request::new(MixedRequest { can_ids });
    if segmented {
        request
            .metadata_mut()
            .insert(SEGMENTS_HEADER, MetadataValue::from_static("1"));
    }
    let mut stream = tokio::time::timeout(Duration::from_secs(5), client.stream_values(request))
        .await??
        .into_inner();
    while let Some(message) = stream.message().await? {
        if segmented
            && message.values.is_empty()
            && message
                .frame
                .as_ref()
                .is_some_and(|frame| frame.sample.is_none())
        {
            if !sink.segment().await {
                break;
            }
            continue;
        }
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
                    if !sink
                        .event(Event::Value(
                            v.id,
                            Point {
                                time_us: frame.timestamp_us,
                                raw: Raw::Daq(v.raw),
                                value: v.physical,
                            },
                        ))
                        .await
                    {
                        return Ok(());
                    }
                }
                Event::DaqReceived
            }
            None => return Err("观测流缺少样本来源".into()),
        };
        if !sink.event(event).await {
            break;
        }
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
    struct SegmentSource(mpsc::Sender<Option<String>>);
    #[tonic::async_trait]
    impl Telemetry for SegmentSource {
        type StreamValuesStream = ReceiverStream<Result<TelemetryBatch, Status>>;
        async fn stream_values(
            &self,
            request: Request<MixedRequest>,
        ) -> Result<Response<Self::StreamValuesStream>, Status> {
            let header = request
                .metadata()
                .get(SEGMENTS_HEADER)
                .map(|value| value.to_str().unwrap().to_owned());
            let segmented = header.is_some();
            self.0.send(header).await.unwrap();
            let (tx, rx) = mpsc::channel(8);
            tx.send(Ok(TelemetryBatch {
                frame: Some(ObservationSample { sample: None }),
                values: vec![],
            }))
            .await
            .unwrap();
            if segmented {
                tx.send(Ok(TelemetryBatch {
                    frame: Some(ObservationSample {
                        sample: Some(Sample::Can(CanValue {
                            id: "rpm".into(),
                            timestamp_us: 9,
                            raw: 4,
                            physical: 2.0,
                        })),
                    }),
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
    #[tokio::test]
    async fn segmented_stream_negotiates_and_translates_markers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut headers) = mpsc::channel(4);
        let server = tokio::spawn(
            Server::builder()
                .add_service(TelemetryServer::new(SegmentSource(tx)))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut rx = subscribe_segmented(port, vec!["rpm".into()]);
            assert_eq!(headers.recv().await, Some(Some("1".into())));
            assert_eq!(rx.recv().await, Some(None));
            assert_eq!(
                rx.recv().await,
                Some(Some(Event::Value(
                    "rpm".into(),
                    Point {
                        time_us: 9,
                        raw: Raw::Can(4),
                        value: 2.0
                    }
                )))
            );
            assert_eq!(
                rx.recv().await,
                Some(Some(Event::Value(
                    "xcp:r".into(),
                    Point {
                        time_us: 0,
                        raw: Raw::Daq(1.5),
                        value: 3.0
                    }
                )))
            );
            assert_eq!(rx.recv().await, Some(Some(Event::DaqReceived)));
            assert_eq!(rx.recv().await, Some(Some(Event::End)));
            assert_eq!(rx.recv().await, None);
        })
        .await
        .unwrap();
        server.abort();
    }
    #[tokio::test]
    async fn plain_subscribe_does_not_negotiate_or_translate_markers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut headers) = mpsc::channel(4);
        let server = tokio::spawn(
            Server::builder()
                .add_service(TelemetryServer::new(SegmentSource(tx)))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut rx = subscribe(port, vec!["rpm".into()]);
            assert_eq!(headers.recv().await, Some(None));
            assert_eq!(
                rx.recv().await,
                Some(Event::Failed("观测流缺少样本来源".into()))
            );
            assert_eq!(rx.recv().await, None);
        })
        .await
        .unwrap();
        server.abort();
    }
}
