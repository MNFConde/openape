//! M5-21：ELF 工程语义抽取。

#![allow(clippy::expect_used)]

use openape_format_elf::project::{EnumValue, Variable};
use openape_format_elf::{ElemType, load};

fn source() -> openape_format_elf::ElfSource {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/elf/test.elf");
    load(std::path::Path::new(path)).expect("golden ELF 必须能读")
}

fn find<'a>(variables: &'a [Variable], name: &str) -> &'a Variable {
    variables
        .iter()
        .find(|variable| variable.name == name)
        .unwrap_or_else(|| panic!("工程变量里必须有 {name}"))
}

#[test]
fn extracts_symbols_type_names_shapes_and_enums() {
    let source = source();
    let variables = source.project_variables();

    let kp = find(variables, "cal_kp");
    assert_eq!(kp.type_name.as_deref(), Some("float"));
    assert_eq!(kp.address, 0x2090);
    assert_eq!(kp.data_type, ElemType::F32);
    assert!(kp.shape.is_empty());
    assert!(kp.values.is_empty());

    let mode = find(variables, "cal_mode");
    assert_eq!(mode.type_name.as_deref(), Some("mode_t"));
    assert_eq!(mode.data_type, ElemType::U32);
    assert_eq!(
        mode.values,
        vec![
            EnumValue {
                raw: 0,
                label: "MODE_IDLE".to_owned()
            },
            EnumValue {
                raw: 1,
                label: "MODE_RUN".to_owned()
            },
            EnumValue {
                raw: 2,
                label: "MODE_FAULT".to_owned()
            },
        ]
    );

    let map = find(variables, "cal_map");
    assert_eq!(map.address, 0x2060);
    assert_eq!(map.data_type, ElemType::F32);
    assert_eq!(map.shape, vec![4, 3]);
}

#[test]
fn structs_are_flattened_and_opaque_shapes_are_not_guessed() {
    let source = source();
    let variables = source.project_variables();

    assert!(
        variables
            .iter()
            .all(|variable| variable.name != "cal_gains"),
        "结构体本身不是可寻址变量"
    );
    let kp = find(variables, "cal_gains.kp");
    let ki = find(variables, "cal_gains.ki");
    assert_eq!(
        ki.address - kp.address,
        4,
        "摊平成员的地址必须带上结构体偏移"
    );
    assert_eq!(kp.type_name.as_deref(), Some("float"));

    assert!(
        variables.iter().all(|variable| variable.name != "obs_ptr"),
        "指针不能猜成标量"
    );
    assert!(
        variables
            .iter()
            .all(|variable| variable.name != "obs_callback"),
        "函数指针不能猜成标量"
    );
}
