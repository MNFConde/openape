//! 每次批准只建立一个短订阅，达到时限、帧数或取消时立即释放。
use super::{
    Channel, Duration, ERR_ARGUMENT, ERR_FAILED, ERR_TIMEOUT, MAX_IDENTIFIER_CHARS,
    MAX_RPC_MESSAGE_BYTES, ReadKind, Sanitizer, encode, map_status, p,
};
use serde_json::{Value, json};

const LIMIT: usize = 8;
const VALUES: usize = 16;

async fn collect<T: 'static>(
    kind: ReadKind,
    mut stream: tonic::Streaming<T>,
    render: impl Fn(T, &mut Sanitizer) -> Result<Value, String>,
) -> Result<String, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let mut sanitizer = Sanitizer::default();
    let mut frames = Vec::with_capacity(LIMIT);
    let end = loop {
        if frames.len() == LIMIT {
            break "limit";
        }
        if tokio::time::Instant::now() >= deadline {
            break "deadline";
        }
        match tokio::time::timeout_at(deadline, stream.message()).await {
            Err(_) => break "deadline",
            Ok(Err(status)) => return Err(map_status(status)),
            Ok(Ok(None)) => break "eof",
            Ok(Ok(Some(item))) => frames.push(render(item, &mut sanitizer)?),
        }
    };
    if frames.is_empty() {
        return Err(if end == "deadline" {
            ERR_TIMEOUT
        } else {
            ERR_FAILED
        }
        .to_owned());
    }
    encode(
        kind.capability(),
        sanitizer.flags,
        json!({"end":end,"frames":frames}),
    )
}

fn daq(d: p::DaqSample) -> Value {
    json!({"kind":"daq","timestamp_us":d.timestamp_us,"pid":d.pid,"bytes":d.payload.len()})
}

fn mixed(item: p::ObservationSample, s: &mut Sanitizer) -> Result<Value, String> {
    use p::observation_sample::Sample;
    match item.sample {
        Some(Sample::Daq(d)) => Ok(daq(d)),
        Some(Sample::Can(c)) => Ok(
            json!({"kind":"can","timestamp_us":c.timestamp_us,"id":super::extra::bounded_identifier(s,&c.id,MAX_IDENTIFIER_CHARS),"physical":c.physical}),
        ),
        None => Err(ERR_FAILED.to_owned()),
    }
}

pub(super) async fn read(channel: Channel, kind: ReadKind) -> Result<String, String> {
    match kind {
        ReadKind::ObservationStreamMixed => {
            let stream = p::observation_client::ObservationClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES)
                .stream_mixed(p::MixedRequest::default())
                .await
                .map_err(map_status)?
                .into_inner();
            collect(kind, stream, mixed).await
        }
        ReadKind::RecordingSampleStream => {
            let stream = p::recording_client::RecordingClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES)
                .stream_samples(p::StreamRequest {})
                .await
                .map_err(map_status)?
                .into_inner();
            collect(kind, stream, |d, _| Ok(daq(d))).await
        }
        ReadKind::TelemetryStreamValues => {
            let stream = p::telemetry_client::TelemetryClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES)
                .stream_values(p::MixedRequest::default())
                .await
                .map_err(map_status)?
                .into_inner();
            collect(kind,stream,|b,s|{
                let frame=mixed(b.frame.ok_or(ERR_FAILED)?,s)?;
                s.cap(b.values.len(),VALUES);
                let values=b.values.into_iter().take(VALUES).map(|v|json!({"id":super::extra::bounded_identifier(s,&v.id,MAX_IDENTIFIER_CHARS),"physical":v.physical})).collect::<Vec<_>>();
                Ok(json!({"frame":frame,"values":values}))
            }).await
        }
        ReadKind::AdapterVersionedSubscription => {
            let stream = p::adapter_client::AdapterClient::new(channel)
                .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES)
                .subscribe_versioned(p::VersionedSubscribeRequest {
                    versions: vec![1],
                    capabilities: vec!["signal_values".into()],
                    ..Default::default()
                })
                .await
                .map_err(map_status)?
                .into_inner();
            collect(kind,stream,|e,s|{
                use p::adapter_event::Payload;
                let data=match e.payload{
                    Some(Payload::Signal(v))=>json!({"id":super::extra::bounded_identifier(s,&v.measurement_id,MAX_IDENTIFIER_CHARS),"physical":v.physical,"unit":super::extra::bounded_identifier(s,&v.unit,super::MAX_LABEL_CHARS)}),
                    Some(Payload::Gap(g))=>json!({"skipped":g.skipped}),
                    _=>return Err(ERR_FAILED.to_owned()),
                };
                Ok(json!({"version":e.version,"epoch":e.connection_epoch,"revision":e.config_revision,"seq":e.seq,"delivery_seq":e.delivery_seq,"timestamp_us":e.timestamp_us,"data":data}))
            }).await
        }
        _ => Err(ERR_ARGUMENT.to_owned()),
    }
}
