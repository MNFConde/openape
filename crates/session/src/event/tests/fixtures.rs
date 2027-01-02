use super::*;
pub(super) fn metadata() -> StreamMetadata {
    StreamMetadata::new(
        DaemonInstanceId::new("instance-a").expect("合法"),
        SourceId::legacy_default(),
        ConnectionEpoch::new(1),
        ConfigRevision::INITIAL,
    )
}

pub(super) fn dto() -> EventData {
    EventData::XcpDto(XcpDto::new(0, vec![0xAA, 0xBB]))
}

pub(super) fn identity(seq: u64) -> EventIdentity {
    EventIdentity::new(
        DaemonInstanceId::new("instance-a").expect("合法"),
        SourceId::legacy_default(),
        ConnectionEpoch::new(1),
        SeqValue::new(seq),
    )
}

pub(super) async fn bounded(reader: &mut EventReader) -> Option<EventRecord> {
    tokio::time::timeout(Duration::from_secs(1), reader.recv())
        .await
        .expect("尾帧或 EOF 必须有界返回")
}
