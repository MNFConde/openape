//! 验收（M3-09）：同一帧既能出原始位也能出物理值。
//!
//! 两者并排是刻意的：物理值经过因子与偏移，DBC 的单位写错时只有原始位
//! 还说得清收到了什么。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

use std::path::Path;

use openape_cal_core::{
    Address, ElemType, MeasurementCatalog, MeasurementKey, Role, Symbol, Variable,
};
use openape_format_dbc::load_str;
use openape_session::CanObserver;

fn observer() -> CanObserver {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/dbc/typical.dbc");
    let text = std::fs::read_to_string(path).expect("DBC 夹具必须入库");
    CanObserver::new(load_str(&text).expect("夹具必须能解析"))
}

#[test]
fn one_frame_yields_both_raw_bits_and_physical_values() {
    let observer = observer();
    // EngineSpeed 是 0|16@1+ 因子 0.25，原始值 0x2710 = 10000 → 2500 rpm
    let frame = [0x10, 0x27, 0x50, 0x64, 0x00, 0x00, 0x00, 0x00];
    let decoded = observer.decode(256, &frame).expect("这条报文在 DBC 里");
    assert_eq!(decoded.message_name(), "EngineData");

    let speed = decoded
        .signals()
        .iter()
        .find(|signal| signal.name() == "EngineSpeed")
        .expect("信号在");
    assert_eq!(speed.raw(), 0x2710, "原始位必须原样保留");
    assert!(
        (speed.physical() - 2500.0).abs() < 1e-9,
        "实为 {}",
        speed.physical()
    );
    assert_eq!(speed.unit(), "rpm");
}

#[test]
fn signed_signals_keep_their_sign_in_both_forms() {
    let observer = observer();
    // CoolantTemp 是 8 位有符号，偏移 -40：原始 0x50=80 → 40 degC
    let frame = [0x00, 0x00, 0x50, 0x00, 0x00, 0x00, 0x00, 0x00];
    let decoded = observer.decode(256, &frame).expect("报文在");
    let temp = decoded
        .signals()
        .iter()
        .find(|signal| signal.name() == "CoolantTemp")
        .expect("信号在");
    assert_eq!(temp.raw(), 80);
    assert!((temp.physical() - 40.0).abs() < 1e-9);
}

#[test]
fn negative_physical_values_survive_the_round_trip() {
    let observer = observer();
    // 原始 0xF0 = -16（有符号 8 位），加偏移 -40 → -56 degC
    let frame = [0x00, 0x00, 0xF0, 0x00, 0x00, 0x00, 0x00, 0x00];
    let decoded = observer.decode(256, &frame).expect("报文在");
    let temp = decoded
        .signals()
        .iter()
        .find(|signal| signal.name() == "CoolantTemp")
        .expect("信号在");
    assert_eq!(temp.raw(), -16, "原始值要带符号");
    assert!((temp.physical() - (-56.0)).abs() < 1e-9);
}

#[test]
fn unknown_ids_are_ignored_not_treated_as_errors() {
    // 总线上的报文远多于我们关心的那些，未知 id 是常态。
    let observer = observer();
    assert!(observer.decode(0x1234, &[0u8; 8]).is_none());
}

#[test]
fn every_signal_of_the_message_is_reported() {
    let observer = observer();
    let decoded = observer.decode(256, &[0u8; 8]).expect("报文在");
    let names: Vec<&str> = decoded.signals().iter().map(|s| s.name()).collect();
    assert_eq!(
        names,
        vec!["EngineSpeed", "CoolantTemp", "ThrottlePos", "BigEndianMix"],
        "定义顺序要保留，否则界面上信号会跳来跳去"
    );
}

#[test]
fn can_signals_and_xcp_measurements_use_one_id_space_without_merging_names() {
    let observer = observer();
    let decoded = observer.decode(256, &[0u8; 8]).expect("报文在");
    let can_speed = decoded
        .signals()
        .iter()
        .find(|signal| signal.name() == "EngineSpeed")
        .expect("信号在");
    let can_id = can_speed.measurement_id().clone();

    let xcp_speed = Variable::new(
        Symbol::new("EngineSpeed").expect("符号合法"),
        Address::new(0x2000),
        ElemType::U16,
    )
    .with_role(Role::Measurement);
    let xcp_id = xcp_speed.measurement_id().expect("观测量有 ID");

    assert_ne!(xcp_id, can_id, "同名但来源不同，不能合并成一个观测量");

    let mut catalog = MeasurementCatalog::new();
    assert_eq!(
        catalog
            .register(xcp_speed.measurement_key().expect("观测量有身份"))
            .expect("XCP 观测量首次登记"),
        xcp_id
    );
    assert_eq!(
        catalog
            .register(MeasurementKey::can(256, "EngineSpeed"))
            .expect("CAN 信号与同名 XCP 观测量可并存"),
        can_id
    );
    assert_eq!(catalog.len(), 2);
}

#[test]
fn same_signal_name_in_different_messages_gets_distinct_ids() {
    let text = r#"VERSION ""
NS_ :
BS_:
BU_: ECU
BO_ 256 First: 8 ECU
 SG_ Shared : 0|8@1+ (1,0) [0|255] "" ECU
BO_ 2147483904 Extended: 8 ECU
 SG_ Shared : 0|8@1+ (1,0) [0|255] "" ECU
BO_ 512 Second: 8 ECU
 SG_ Shared : 0|8@1+ (1,0) [0|255] "" ECU
"#;
    let observer = CanObserver::new(load_str(text).expect("内联 DBC 可解析"));
    let first = observer
        .decode(256, &[0u8; 8])
        .expect("第一条报文在")
        .signals()[0]
        .measurement_id()
        .clone();
    let second = observer
        .decode(512, &[0u8; 8])
        .expect("第二条报文在")
        .signals()[0]
        .measurement_id()
        .clone();

    assert_ne!(first, second, "报文 ID 是 CAN 信号身份的一部分");
    assert_eq!(first.as_str(), "can:00000100:Shared");
    assert_eq!(second.as_str(), "can:00000200:Shared");
    let extended = observer.decode(0x8000_0100, &[0; 8]).expect("同号扩展帧");
    assert_eq!(
        extended.signals()[0].measurement_id().as_str(),
        "can:80000100:Shared"
    );
}
