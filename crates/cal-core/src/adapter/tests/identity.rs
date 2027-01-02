use super::*;
use crate::MeasurementKey;

fn instance() -> DaemonInstanceId {
    DaemonInstanceId::new("test-instance").expect("合法")
}

fn source() -> SourceId {
    SourceId::legacy_default()
}

#[test]
fn capability_labels_round_trip_and_unknown_tags_are_named() {
    for capability in Capability::ALL {
        assert_eq!(Capability::parse(capability.label()), Some(capability));
    }
    assert_eq!(Capability::parse("nope"), None);
    let err = CapabilitySet::from_labels(["dto_stream", "nope"]).expect_err("未知标签要报错");
    assert_eq!(err.label(), "nope");
    assert!(err.to_string().contains("dto_stream"), "{err}");
}

#[test]
fn capability_sets_tell_which_item_is_missing() {
    let declared = CapabilitySet::of([Capability::RawReceive, Capability::DtoStream]);
    let requested = CapabilitySet::of([Capability::DtoStream, Capability::Write]);
    let gap = require_subset(&requested, &declared).expect_err("写入没声明");
    assert_eq!(gap.missing().labels(), vec!["write"], "只报缺的那一项");
    assert!(require_subset(&CapabilitySet::of([Capability::DtoStream]), &declared).is_ok());
}

#[test]
fn a_table_refuses_undeclared_capabilities_and_duplicate_sources() {
    let mut table = CapabilityTable::new();
    table
        .declare(SourceDescriptor::new(
            SourceId::constant("socketcan"),
            "SocketCAN",
            CapabilitySet::of([
                Capability::RawReceive,
                Capability::RawTransmit,
                Capability::XcpCommands,
                Capability::DtoStream,
            ]),
        ))
        .expect("首次登记");

    let source = SourceId::constant("socketcan");
    assert!(table.require(&source, Capability::RawTransmit).is_ok());
    let err = table
        .require(&source, Capability::Write)
        .expect_err("未声明能力要拒绝");
    assert_eq!(err.capability(), Capability::Write);
    assert_eq!(err.source(), &source);

    let duplicate = table
        .declare(SourceDescriptor::new(
            SourceId::constant("socketcan"),
            "另一个名字",
            CapabilitySet::new(),
        ))
        .expect_err("重复登记要拒绝");
    assert_eq!(duplicate.id(), &source);
    assert_eq!(duplicate.first(), "SocketCAN");

    // 没登记过的来源是空集：任何能力都不成立。
    let unknown = SourceId::constant("nope");
    assert!(table.capabilities(&unknown).is_empty());
    assert!(table.require(&unknown, Capability::RawReceive).is_err());
}

#[test]
fn source_ids_reject_empty_whitespace_and_overlong_names() {
    assert!(SourceId::new("").is_err());
    assert!(SourceId::new("   ").is_err());
    assert!(SourceId::new("a b").is_err());
    assert!(SourceId::new("a\u{7}b").is_err());
    assert!(SourceId::new(&"x".repeat(SourceId::MAX_LEN + 1)).is_err());
    assert_eq!(
        SourceId::new("  ecu-main ").expect("trim 后合法").as_str(),
        "ecu-main"
    );
    assert_eq!(
        SourceId::legacy_default().as_str(),
        SourceId::LEGACY_DEFAULT_NAME
    );
}

#[test]
fn enumeration_outcomes_never_collapse_into_an_empty_list() {
    let unsupported = EnumerationOutcome::unsupported("zlg", "SDK 没有非侵入发现接口");
    let empty = EnumerationOutcome::Channels {
        source: "socketcan".to_owned(),
        channels: Vec::new(),
    };
    let failed = EnumerationOutcome::failed("socketcan", "netlink 打不开");
    let channels = EnumerationOutcome::Channels {
        source: "socketcan".to_owned(),
        channels: vec!["can0".to_owned()],
    };
    assert_eq!(unsupported.label(), "unsupported");
    assert_eq!(empty.label(), "empty");
    assert_eq!(failed.label(), "failed");
    assert_eq!(channels.label(), "channels");
    assert!(unsupported.channels().is_none(), "不支持不是空列表");
    assert_eq!(empty.channels(), Some(&[][..]), "成功但空列表");
    assert!(failed.channels().is_none());
    assert!(failed.reason().is_some());
}

#[test]
fn counters_refuse_to_wrap() {
    assert_eq!(
        ConnectionEpoch::UNLINKED
            .checked_next()
            .expect("加一")
            .get(),
        1
    );
    assert!(
        ConnectionEpoch::new(u64::MAX).checked_next().is_err(),
        "代次到顶要报错，不回绕"
    );
    assert!(ConfigRevision::new(u64::MAX).checked_next().is_err());
    assert_eq!(Seq::new(u64::MAX).checked_next(), None);
    assert_eq!(Seq::FIRST.checked_next(), Some(Seq::new(1)));
}

#[test]
fn order_key_sorts_same_tick_events_by_seq() {
    let event = |seq: u64, timestamp_us: u64| {
        AdapterEvent::new(
            EventIdentity::new(instance(), source(), ConnectionEpoch::new(1), Seq::new(seq)),
            EventTime::new(timestamp_us, TimeOrigin::CaptureStart),
            ConfigRevision::INITIAL,
            EventData::Gap(Gap::new(GapReason::RejectedInput, 1)),
        )
    };
    let mut events = [event(7, 1000), event(2, 1000), event(9, 999)];
    events.sort_by_key(AdapterEvent::order_key);
    let seqs: Vec<u64> = events
        .iter()
        .map(|event| event.identity().seq().get())
        .collect();
    assert_eq!(seqs, vec![9, 2, 7], "先按时间，同一时间按序号");
    assert_eq!(events[0].timestamp_us(), 999);
    assert_eq!(events[0].config_revision(), ConfigRevision::INITIAL);
}

#[test]
fn frame_format_is_unknown_without_evidence() {
    let frame = RawCanFrame::new(0x601, false, vec![1, 2], FrameFormat::Unknown);
    assert_eq!(frame.format(), FrameFormat::Unknown);
    assert_eq!(frame.format().label(), "unknown");
    assert!(FrameFormat::parse("fd").is_some());
    assert!(FrameFormat::parse("canxl").is_none());
}

#[test]
fn signal_values_keep_physical_and_allow_a_missing_raw() {
    let value = SignalValue::new(
        MeasurementKey::can(256, "EngineSpeed").id(),
        None,
        2500.0,
        "rpm".to_owned(),
    );
    assert_eq!(value.raw(), None);
    assert!((value.physical() - 2500.0).abs() < 1e-9);
    assert_eq!(value.unit(), "rpm");
    assert_eq!(value.measurement().as_str(), "can:00000100:EngineSpeed");
}

#[test]
fn version_negotiation_takes_the_highest_common_entry() {
    assert_eq!(
        negotiate_version(&[1, 2, 3], &[2, 3, 4]).expect("有交集"),
        3
    );
    assert_eq!(
        negotiate_version(&ADAPTER_MODEL_VERSIONS, &[1]).expect("本版"),
        1
    );
    let none = negotiate_version(&[1], &[2]).expect_err("没有交集");
    assert!(matches!(none, NegotiationError::NoCommonVersion { .. }));
    let empty = negotiate_version(&[1], &[]).expect_err("空版本不是随便");
    assert!(matches!(
        empty,
        NegotiationError::EmptyVersions { side: "客户端" }
    ));
}

#[test]
fn legacy_fallback_is_only_the_two_equivalent_read_only_projections() {
    let dto = CapabilitySet::of([Capability::DtoStream]);
    assert_eq!(
        legacy_projection(&dto, false).expect("等价投影"),
        LegacyProjection::DtoStream
    );
    assert_eq!(
        LegacyProjection::DtoStream.rpc(),
        "openape.v1.Recording/StreamSamples"
    );
    let mixed = CapabilitySet::of([Capability::DtoStream, Capability::SignalValues]);
    assert_eq!(
        legacy_projection(&mixed, false).expect("等价投影"),
        LegacyProjection::MixedObservation
    );

    // 要身份就是不接受旧投影：不静默丢字段。
    assert_eq!(
        legacy_projection(&dto, true),
        Err(LegacyRefusal::IdentityNotProjectable)
    );
    // 控制、写入、原始帧直接拒绝。
    for capability in [
        Capability::XcpCommands,
        Capability::Write,
        Capability::RawTransmit,
        Capability::RawReceive,
        Capability::Enumerate,
    ] {
        assert_eq!(
            legacy_projection(&CapabilitySet::of([capability]), false),
            Err(LegacyRefusal::Missing { capability }),
            "{capability} 不该被旧只读投影接住"
        );
    }
    // 空选择拒绝。
    assert_eq!(
        legacy_projection(&CapabilitySet::new(), false),
        Err(LegacyRefusal::NothingRequested)
    );
}

#[test]
fn instance_id_is_new_per_start_and_carries_no_whitespace() {
    let first = DaemonInstanceId::generate(1_700_000_000_000, 42, 7);
    let second = DaemonInstanceId::generate(1_700_000_000_000, 42, 8);
    assert_ne!(first, second, "熵不同即不同实例");
    assert!(!first.as_str().contains(char::is_whitespace));
    assert_eq!(
        DaemonInstanceId::new(first.as_str()).expect("可回读"),
        first
    );
    assert!(DaemonInstanceId::new("").is_err());
}

#[test]
fn source_and_instance_limits_count_utf8_bytes_after_trimming() {
    let name = "测".repeat(21) + "A";
    let padded = format!(" {name} ");
    assert_eq!(SourceId::new(&padded).expect("64 字节").as_str(), name);
    assert_eq!(
        DaemonInstanceId::new(&padded).expect("64 字节").as_str(),
        name
    );
    let too_long = name + "B";
    assert!(SourceId::new(&too_long).is_err());
    assert!(DaemonInstanceId::new(&too_long).is_err());
}

#[test]
fn instance_rejects_internal_space_and_non_whitespace_control() {
    assert!(DaemonInstanceId::new("ecu A").is_err());
    assert!(DaemonInstanceId::new("ecu\0A").is_err());
}
