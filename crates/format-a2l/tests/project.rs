//! M5-21：A2L 工程语义抽取。

#![allow(clippy::expect_used)]

use openape_cal_core::ElemType;
use openape_format_a2l::load_str;
use openape_format_a2l::project::{EnumValue, Variable};

fn find<'a>(variables: &'a [Variable], name: &str) -> &'a Variable {
    variables
        .iter()
        .find(|variable| variable.name == name)
        .unwrap_or_else(|| panic!("工程变量里必须有 {name}"))
}

#[test]
fn extracts_aliases_units_axes_and_enum_text() {
    let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin MOD_COMMON ""
      BYTE_ORDER MSB_FIRST
    /end MOD_COMMON
    /begin RECORD_LAYOUT RL_F32
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin COMPU_METHOD cm_speed "speed conversion" LINEAR "%6.2" "rpm"
      COEFFS_LINEAR 0.5 0.0
    /end COMPU_METHOD
    /begin COMPU_METHOD cm_kmh "kmh conversion" IDENTICAL "%6.2" ""
      REF_UNIT u_kmh
    /end COMPU_METHOD
    /begin COMPU_METHOD cm_mode "mode text" FORM "%d" ""
      STATUS_STRING_REF vt_mode
    /end COMPU_METHOD
    /begin COMPU_VTAB vt_mode "mode labels" IDENTICAL 3
      0 "IDLE"
      1 "RUN"
      -1 "FAULT"
    /end COMPU_VTAB
    /begin UNIT u_kmh "speed unit" "km/h" DERIVED
    /end UNIT
    /begin AXIS_PTS x_axis "x axis" 0x2040 NO_INPUT_QUANTITY RL_F32 0 cm_speed 3 -1.0E9 1.0E9
    /end AXIS_PTS
    /begin AXIS_PTS y_axis "" 0x2030 NO_INPUT_QUANTITY RL_F32 0 NO_COMPU_METHOD 4 -1.0E9 1.0E9
      DISPLAY_IDENTIFIER AxisDisplay
      PHYS_UNIT "r/min"
    /end AXIS_PTS
    /begin CHARACTERISTIC eff_map "efficiency map" MAP 0x2060 RL_F32 0 cm_kmh -1.0E9 1.0E9
      DISPLAY_IDENTIFIER EfficiencyMap
      SYMBOL_LINK "cal_eff_map" 0
      MATRIX_DIM 3 4
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 3 -1.0E9 1.0E9
        AXIS_PTS_REF x_axis
      /end AXIS_DESCR
      /begin AXIS_DESCR COM_AXIS NO_INPUT_QUANTITY NO_COMPU_METHOD 4 -1.0E9 1.0E9
        AXIS_PTS_REF y_axis
      /end AXIS_DESCR
    /end CHARACTERISTIC
    /begin MEASUREMENT mode_meas "drive mode" ULONG cm_mode 1 0.0 -1.0 2.0
      ECU_ADDRESS 0x3000
    /end MEASUREMENT
  /end MODULE
/end PROJECT
"#;

    let source = load_str(text, None).expect("A2L 必须能读");
    let variables = source.project_variables();

    let map = find(variables, "cal_eff_map");
    assert_eq!(map.alias.as_deref(), Some("EfficiencyMap"));
    assert_eq!(map.address, 0x2060);
    assert_eq!(map.data_type, ElemType::F32);
    assert_eq!(map.conversion.as_deref(), Some("cm_kmh"));
    assert_eq!(
        map.unit.as_deref(),
        Some("km/h"),
        "REF_UNIT 要解析到 UNIT 显示值"
    );
    assert_eq!(map.meaning.as_deref(), Some("efficiency map"));
    assert_eq!(
        map.axis_names,
        vec![Some("y_axis".to_owned()), Some("x_axis".to_owned())],
        "轴名按慢速维在前，与 shape 对齐"
    );
    assert_eq!(map.shape, vec![4, 3]);
    assert!(map.calibratable);
    assert!(map.values.is_empty());

    let y = find(variables, "y_axis");
    assert_eq!(y.alias.as_deref(), Some("AxisDisplay"));
    assert_eq!(y.unit.as_deref(), Some("r/min"));
    let axis = find(variables, "x_axis");
    assert_eq!(axis.conversion.as_deref(), Some("cm_speed"));
    assert_eq!(axis.unit.as_deref(), Some("rpm"));
    assert_eq!(axis.shape, vec![3]);
    assert!(axis.calibratable);

    let mode = find(variables, "mode_meas");
    assert_eq!(
        mode.alias, None,
        "没写 DISPLAY_IDENTIFIER 就不能拿名字冒充别名"
    );
    assert_eq!(mode.conversion.as_deref(), Some("cm_mode"));
    assert_eq!(mode.unit, None);
    assert_eq!(mode.meaning.as_deref(), Some("drive mode"));
    assert!(mode.axis_names.is_empty());
    assert!(mode.shape.is_empty());
    assert!(!mode.calibratable);
    assert_eq!(
        mode.values,
        vec![
            EnumValue {
                raw: 0,
                label: "IDLE".to_owned()
            },
            EnumValue {
                raw: 1,
                label: "RUN".to_owned()
            },
            EnumValue {
                raw: -1,
                label: "FAULT".to_owned()
            },
        ]
    );
}

#[test]
fn missing_metadata_stays_missing() {
    let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin MEASUREMENT bare "" UWORD NO_COMPU_METHOD 1 0.0 0.0 65535.0
      ECU_ADDRESS 0x4000
    /end MEASUREMENT
  /end MODULE
/end PROJECT
"#;
    let source = load_str(text, None).expect("A2L 必须能读");
    let variable = find(source.project_variables(), "bare");

    assert_eq!(variable.alias, None);
    assert_eq!(variable.conversion, None);
    assert_eq!(variable.unit, None);
    assert_eq!(variable.meaning, None);
    assert!(variable.axis_names.is_empty());
    assert!(variable.shape.is_empty());
    assert!(!variable.calibratable);
    assert!(variable.values.is_empty());
}

#[test]
fn non_integral_enum_values_are_skipped_instead_of_rounded() {
    let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin COMPU_METHOD cm_mixed "" FORM "%d" ""
      STATUS_STRING_REF vt_mixed
    /end COMPU_METHOD
    /begin COMPU_VTAB vt_mixed "" IDENTICAL 2
      1 "ONE"
      1.5 "HALF"
    /end COMPU_VTAB
    /begin MEASUREMENT mixed "" ULONG cm_mixed 1 0.0 0.0 10.0
      ECU_ADDRESS 0x4010
    /end MEASUREMENT
  /end MODULE
/end PROJECT
"#;
    let source = load_str(text, None).expect("A2L 必须能读");
    let variable = find(source.project_variables(), "mixed");
    assert_eq!(
        variable.values,
        vec![EnumValue {
            raw: 1,
            label: "ONE".to_owned()
        }]
    );
    assert!(
        source
            .notes()
            .iter()
            .any(|note| note.message().contains("不是 i64")),
        "跳过非整数枚举要留提示：{:?}",
        source.notes()
    );
}
