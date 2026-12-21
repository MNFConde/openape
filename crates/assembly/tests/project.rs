//! M5-21：装配层输出结构与 A2L/ELF 合并口径。

#![allow(clippy::expect_used)]

use std::path::Path;

use openape_assembly::project::{EnumValue, Variable, from_sources, load_project};
use openape_format_a2l::A2lSource;
use openape_format_elf::ElfSource;

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}

fn elf_source() -> ElfSource {
    openape_format_elf::load(&fixture("elf/test.elf")).expect("ELF 必须能读")
}

fn a2l_source() -> A2lSource {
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
    /begin COMPU_METHOD cm_gain "gain conversion" LINEAR "%6.2" "Nm"
      COEFFS_LINEAR 0.5 0.0
    /end COMPU_METHOD
    /begin COMPU_METHOD cm_mode "" FORM "%d" ""
      STATUS_STRING_REF vt_mode
    /end COMPU_METHOD
    /begin COMPU_VTAB vt_mode "" IDENTICAL 2
      0 "IDLE_A2L"
      1 "RUN_A2L"
    /end COMPU_VTAB
    /begin CHARACTERISTIC cal_axis_x "" VAL_BLK 0x2040 RL_F32 0 NO_COMPU_METHOD -1.0E9 1.0E9
      MATRIX_DIM 3
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cal_map "" VAL_BLK 0x2060 RL_F32 0 NO_COMPU_METHOD -1.0E9 1.0E9
      MATRIX_DIM 3 4
    /end CHARACTERISTIC
    /begin CHARACTERISTIC cal_kp "proportional gain" VALUE 0x2090 RL_F32 0 cm_gain -1.0E9 1.0E9
      DISPLAY_IDENTIFIER KpDisplay
    /end CHARACTERISTIC
    /begin MEASUREMENT cal_mode "operating mode" ULONG cm_mode 1 0.0 -1.0 2.0
      ECU_ADDRESS 0x2024
    /end MEASUREMENT
  /end MODULE
/end PROJECT
"#;
    openape_format_a2l::load_str(text, None).expect("A2L 必须能读")
}

fn find<'a>(variables: &'a [Variable], name: &str) -> &'a Variable {
    variables
        .iter()
        .find(|variable| variable.name == name)
        .unwrap_or_else(|| panic!("工程变量里必须有 {name}"))
}

#[test]
fn merges_elf_layout_with_a2l_semantics() {
    let elf = elf_source();
    let a2l = a2l_source();
    let project = from_sources(Some(&elf), Some(&a2l)).expect("给了信息源就有工程");

    let gain = find(&project.variables, "cal_kp");
    assert_eq!(gain.alias, "KpDisplay");
    assert_eq!(gain.address, "0x00002090", "结构地址取 ELF");
    assert_eq!(gain.data_type, "f32");
    assert_eq!(gain.conversion, "cm_gain");
    assert_eq!(gain.unit, "Nm");
    assert_eq!(gain.meaning, "proportional gain");
    assert!(gain.shape.is_empty());
    assert_eq!(gain.default_period_us, 0, "没有来源声明周期时不猜");
    assert!(gain.calibratable);
    assert!(gain.values.is_empty());

    let mode = find(&project.variables, "cal_mode");
    assert_eq!(mode.alias, "", "A2L 没给别名时不能拿 ELF 类型名补");
    assert_eq!(mode.data_type, "u32");
    assert!(!mode.calibratable);
    assert_eq!(
        mode.values,
        vec![
            EnumValue {
                raw: 0,
                label: "IDLE_A2L".to_owned()
            },
            EnumValue {
                raw: 1,
                label: "RUN_A2L".to_owned()
            },
        ],
        "A2L 显式枚举文本优先于 DWARF 枚举名"
    );

    let map = find(&project.variables, "cal_map");
    assert_eq!(map.shape, vec![4, 3]);
    assert!(map.calibratable);

    let elf_only = find(&project.variables, "obs_rpm");
    assert_eq!(elf_only.alias, "", "ELF 没有别名元数据就必须留空");
    assert_eq!(elf_only.conversion, "", "ELF 没有换算元数据就必须留空");
    assert_eq!(elf_only.unit, "");
    assert_eq!(elf_only.meaning, "");
    assert!(elf_only.axis_names.is_empty());
    assert_eq!(elf_only.default_period_us, 0);
    assert!(!elf_only.calibratable);
    assert!(elf_only.values.is_empty());

    assert!(
        project
            .variables
            .windows(2)
            .all(|pair| pair[0].name <= pair[1].name),
        "输出顺序必须稳定"
    );
}

#[test]
fn elf_only_marks_role_metadata_as_missing() {
    let elf = elf_source();
    let project = from_sources(Some(&elf), None).expect("仅 ELF 也有工程");
    assert!(
        project
            .notes
            .iter()
            .any(|note| note.contains("role") || note.contains("角色")),
        "仅 ELF 缺少角色元数据要明说：{:?}",
        project.notes
    );
    assert!(
        project
            .variables
            .iter()
            .all(|variable| !variable.calibratable)
    );
}

#[test]
fn a_mismatched_a2l_address_is_reported_and_does_not_replace_elf_layout() {
    let elf = elf_source();
    let text = r#"
ASAP2_VERSION 1 71
/begin PROJECT P ""
  /begin MODULE ECU ""
    /begin RECORD_LAYOUT RL_F32
      FNC_VALUES 1 FLOAT32_IEEE ROW_DIR DIRECT
    /end RECORD_LAYOUT
    /begin CHARACTERISTIC cal_kp "" VALUE 0x2094 RL_F32 0 NO_COMPU_METHOD -1.0E9 1.0E9
    /end CHARACTERISTIC
  /end MODULE
/end PROJECT
"#;
    let a2l = openape_format_a2l::load_str(text, None).expect("A2L 必须能读");
    let project = from_sources(Some(&elf), Some(&a2l)).expect("工程");
    let kp = find(&project.variables, "cal_kp");
    assert_eq!(kp.address, "0x00002090");
    assert!(
        project
            .notes
            .iter()
            .any(|note| note.contains("不一致") && note.contains("cal_kp")),
        "冲突必须进入装配提示：{:?}",
        project.notes
    );
}

#[test]
fn no_sources_means_not_loaded() {
    assert!(load_project(None, None).is_none());
    assert!(from_sources(None, None).is_none());
}

#[test]
fn load_project_reads_files_and_keeps_errors_as_notes() {
    let project = load_project(
        Some(&fixture("elf/test.elf")),
        Some(Path::new("/definitely/not/here.a2l")),
    )
    .expect("给了 ELF 就该有工程");
    assert!(project.variables.iter().any(|item| item.name == "cal_kp"));
    assert!(
        project.notes.iter().any(|note| note.contains("读不了")),
        "不可读的 A2L 要留提示：{:?}",
        project.notes
    );
}

#[test]
fn a_single_project_source_is_not_the_same_as_no_project() {
    let elf = fixture("elf/test.elf");
    let a2l = fixture("a2l/elf-export-golden.a2l");
    assert!(load_project(None, None).is_none());
    for project in [
        load_project(Some(&elf), None),
        load_project(None, Some(&a2l)),
    ] {
        let project = project.expect("单一描述源可装载");
        assert!(project.variables.iter().any(|v| v.name == "cal_kp"));
    }
}
