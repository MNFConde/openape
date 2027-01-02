//! 短帧、时间戳位宽与最后一个可分配的 DAQ 标识。
use openape_xcp_proto::{
    Command, DecodeError, OdtIds, PID_DAQ_MAX,
    dto_profile::{DtoProfile, Field, PidKind, ProfileError, split},
};

#[test]
fn truncated_connect_reports_required_length() {
    assert!(matches!(
        Command::decode(&[0xff]),
        Err(DecodeError::Truncated { need: 2, got: 1 })
    ));
}

#[test]
fn marker_width_and_short_timestamp_are_exact() {
    assert_eq!(Field::Payload.width(), 0);
    let valid = DtoProfile {
        name: "one",
        pid: PidKind::Absolute,
        header: &[Field::Pid, Field::Timestamp(1), Field::Payload],
    };
    let result = split(&valid, &[3, 0x81, 42]).unwrap();
    assert_eq!(result.timestamp, Some(0x81));
    assert_eq!(result.payload, [42]);
    let invalid = DtoProfile {
        header: &[Field::Pid, Field::Timestamp(0), Field::Payload],
        ..valid
    };
    assert_eq!(
        split(&invalid, &[3, 42]),
        Err(ProfileError::TimestampWidth {
            name: "one",
            width: 0
        })
    );
}

#[test]
fn last_odt_is_not_a_reserved_response() {
    let mut ids = OdtIds::new();
    assert_eq!(ids.allocate(PID_DAQ_MAX), Some(0));
    assert_eq!(ids.allocate(1), Some(PID_DAQ_MAX));
    assert_eq!(ids.allocate(1), None);
}
