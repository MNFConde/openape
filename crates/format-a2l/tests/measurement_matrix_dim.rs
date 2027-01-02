//! ASAP2 1.71 观测数组维度往返。
#![allow(clippy::expect_used)]

use openape_cal_core::{Address, AxisBinding, ElemType, Role, Symbol, Variable, VariableTree};
use openape_format_a2l::{load_str, write_a2l};

fn measurement_tree() -> VariableTree {
    let variables = vec![
        Variable::new(
            Symbol::new("samples_1d").expect("合法"),
            Address::new(0x1000),
            ElemType::U16,
        )
        .with_dims(vec![7])
        .expect("一维")
        .with_role(Role::Measurement),
        Variable::new(
            Symbol::new("samples_4d").expect("合法"),
            Address::new(0x1010),
            ElemType::F32,
        )
        .with_dims(vec![2, 3, 4, 5])
        .expect("四维")
        .with_role(Role::Measurement),
    ];
    VariableTree::new(variables).expect("符号不重复")
}

#[test]
fn measurement_arrays_use_full_reversed_matrix_dim_without_warnings() {
    let text = write_a2l(&measurement_tree(), &AxisBinding::default()).expect("要能导出");

    assert!(!text.contains("ARRAY_SIZE"), "{text}");
    assert!(text.contains("MATRIX_DIM 7"), "{text}");
    assert!(
        text.contains("MATRIX_DIM 5 4 3 2"),
        "完整维度应快速维在前：{text}"
    );

    let (_file, messages) =
        a2lfile::load_from_string(&text, None, true).expect("严格模式必须接受导出件");
    assert!(messages.is_empty(), "严格模式零告警：{messages:?}");

    let reparsed = load_str(&text, None).expect("导出件必须能读回");
    assert!(
        reparsed.notes().is_empty(),
        "读回零告警：{:?}",
        reparsed.notes()
    );
    for (name, expected) in [("samples_1d", vec![7]), ("samples_4d", vec![2, 3, 4, 5])] {
        let symbol = Symbol::new(name).expect("合法");
        let variable = reparsed.tree().get(&symbol).expect("观测量必须读回");
        assert_eq!(variable.dims(), expected.as_slice());
        assert_eq!(variable.role(), Some(Role::Measurement));
    }
}
