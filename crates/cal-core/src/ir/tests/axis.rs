use super::*;

fn sym(raw: &str) -> Symbol {
    Symbol::new(raw).expect("测试符号合法")
}

fn id(raw: &str) -> Id {
    Id::new(raw).expect("测试 id 合法")
}

/// RFC 第 8 节的数据源：cal_map[4][3]、cal_axis_x[3]、cal_axis_y[4]。
fn golden_tree() -> VariableTree {
    let map = crate::ir::Variable::new(sym("cal_map"), Address::new(0x2060), ElemType::F32)
        .with_dims(vec![4, 3])
        .expect("[4][3] 合法");
    let x = crate::ir::Variable::new(sym("cal_axis_x"), Address::new(0x2040), ElemType::F32)
        .with_dims(vec![3])
        .expect("[3] 合法");
    let y = crate::ir::Variable::new(sym("cal_axis_y"), Address::new(0x2030), ElemType::F32)
        .with_dims(vec![4])
        .expect("[4] 合法");
    VariableTree::new(vec![map, x, y]).expect("无重复")
}

/// RFC 第 8 节的配置。
fn golden_spec() -> BindingSpec {
    BindingSpec::new(
        vec![
            AxisSpec::new(id("x_speed"), sym("cal_axis_x")),
            AxisSpec::new(id("y_temp"), sym("cal_axis_y")),
        ],
        vec![ValueSpec::new(
            id("eff_map"),
            sym("cal_map"),
            vec![id("y_temp"), id("x_speed")],
        )],
    )
}

fn rules(err: &BindingError) -> Vec<&'static str> {
    err.errors().iter().map(|d| d.rule().label()).collect()
}

#[test]
fn golden_binding_resolves_clean() {
    let binding = AxisBinding::resolve(&golden_tree(), &golden_spec()).expect("golden 必须通过");
    assert_eq!(binding.axes().len(), 2);
    assert_eq!(binding.values().len(), 1);
    assert!(binding.diagnostics().is_empty(), "正例不该有诊断");

    let x = binding.axis(&id("x_speed")).expect("有 x_speed");
    assert_eq!(x.points(), 3);
    assert_eq!(x.elem(), ElemType::F32);
    assert_eq!(x.kind(), AxisKind::Shared);
    let y = binding.axis(&id("y_temp")).expect("有 y_temp");
    assert_eq!(y.points(), 4);

    let value = binding.value(&id("eff_map")).expect("有 eff_map");
    assert_eq!(value.dims(), &[4, 3]);
    assert_eq!(value.axes(), &[id("y_temp"), id("x_speed")]);
    assert_eq!(value.kind(), ValueKind::Map);
    assert_eq!(value.elem_count(), 12);
}

#[test]
fn golden_binding_serializes_to_rfc_sample() {
    // RFC 第 8 节的期望 IR 快照（地址不入快照：地址不是约定内容）
    let binding = AxisBinding::resolve(&golden_tree(), &golden_spec()).expect("golden 必须通过");
    let json = serde_json::to_value(&binding).expect("可序列化");
    let expected = serde_json::json!({
        "axes": [
            {"id": "x_speed", "symbol": "cal_axis_x", "len": 3, "kind": "shared", "elem": "f32"},
            {"id": "y_temp", "symbol": "cal_axis_y", "len": 4, "kind": "shared", "elem": "f32"}
        ],
        "values": [
            {"id": "eff_map", "symbol": "cal_map", "kind": "map",
             "dims": [4, 3], "axes": ["y_temp", "x_speed"], "elem": "f32"}
        ],
        "diagnostics": []
    });
    assert_eq!(json, expected);
}

#[test]
fn unbound_diagnostic_serializes_with_rule_and_severity() {
    let mut variables: Vec<crate::ir::Variable> = golden_tree().iter().cloned().collect();
    variables.push(
        crate::ir::Variable::new(sym("lonely"), Address::new(0x3000), ElemType::U16)
            .with_dims(vec![2, 2])
            .expect("合法"),
    );
    let tree = VariableTree::new(variables).expect("无重复");
    let binding = AxisBinding::resolve(&tree, &golden_spec()).expect("只是警告");

    let json = serde_json::to_value(binding.diagnostics()).expect("可序列化");
    assert_eq!(json[0]["rule"], "R5");
    assert_eq!(json[0]["severity"], "warning");
    assert_eq!(json[0]["subject"], "lonely");
    assert!(
        json[0]["message"]
            .as_str()
            .is_some_and(|text| text.contains("未绑定"))
    );
}

#[test]
fn constructors_reject_impossible_shapes() {
    assert!(
        Axis::new(
            id("a"),
            sym("x"),
            Address::new(0),
            ElemType::U8,
            0,
            AxisKind::Shared
        )
        .is_none(),
        "零点数的轴不存在"
    );
    assert!(
        Axis::new(
            id("a"),
            sym("x"),
            Address::new(0),
            ElemType::U8,
            3,
            AxisKind::Inline
        )
        .is_some()
    );
    let base = || (id("v"), sym("m"), Address::new(0), ElemType::F32);
    let (i, s, a, e) = base();
    assert!(BoundValue::new(i.clone(), s.clone(), a, e, Vec::new(), Vec::new()).is_none());
    assert!(
        BoundValue::new(
            i.clone(),
            s.clone(),
            a,
            e,
            vec![4, 0],
            vec![id("x"), id("y")]
        )
        .is_none()
    );
    assert!(
        BoundValue::new(i.clone(), s.clone(), a, e, vec![4, 3], vec![id("x")]).is_none(),
        "轴数必须等于维度数"
    );
    assert!(BoundValue::new(i, s, a, e, vec![4, 3], vec![id("y"), id("x")]).is_some());
}

#[test]
fn r1_rejects_swapped_axes() {
    // RFC 第 8 节的反例：x(3 点) 去对 dim[0]=4
    let spec = BindingSpec::new(
        vec![
            AxisSpec::new(id("x_speed"), sym("cal_axis_x")),
            AxisSpec::new(id("y_temp"), sym("cal_axis_y")),
        ],
        vec![ValueSpec::new(
            id("eff_map"),
            sym("cal_map"),
            vec![id("x_speed"), id("y_temp")],
        )],
    );
    let err = AxisBinding::resolve(&golden_tree(), &spec).expect_err("顺序写反必须被拒");
    assert_eq!(rules(&err), vec!["R1", "R1"]);
    let text = err.to_string();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 3, "标题后每条错误应独占一行：{text}");
    assert!(lines[1].contains("第 1 维是 4 点，轴 x_speed（cal_axis_x）是 3 点"));
    assert!(lines[2].contains("第 2 维是 3 点，轴 y_temp（cal_axis_y）是 4 点"));
    assert!(text.contains("eff_map"), "报告要点名对象：{text}");
    assert!(text.contains("确认 axes 顺序"), "提示要可操作：{text}");
}

#[test]
fn r2_rejects_axis_count_mismatch() {
    let spec = BindingSpec::new(
        vec![AxisSpec::new(id("x_speed"), sym("cal_axis_x"))],
        vec![ValueSpec::new(
            id("eff_map"),
            sym("cal_map"),
            vec![id("x_speed")],
        )],
    );
    let err = AxisBinding::resolve(&golden_tree(), &spec).expect_err("2 维只觉得 1 个轴不行");
    assert_eq!(rules(&err), vec!["R2"]);
}

#[test]
fn r2_rejects_scalar_value() {
    let tree = VariableTree::new(vec![crate::ir::Variable::new(
        sym("scalar"),
        Address::new(0x10),
        ElemType::U8,
    )])
    .expect("无重复");
    let spec = BindingSpec::new(
        Vec::new(),
        vec![ValueSpec::new(id("s"), sym("scalar"), Vec::new())],
    );
    let err = AxisBinding::resolve(&tree, &spec).expect_err("标量不能当 Curve");
    assert_eq!(rules(&err), vec!["R2"]);
}

#[test]
fn r3_rejects_axis_pointing_at_value() {
    let spec = BindingSpec::new(
        vec![
            AxisSpec::new(id("self"), sym("cal_map")),
            AxisSpec::new(id("x_speed"), sym("cal_axis_x")),
        ],
        vec![ValueSpec::new(
            id("eff_map"),
            sym("cal_map"),
            vec![id("self"), id("x_speed")],
        )],
    );
    let err = AxisBinding::resolve(&golden_tree(), &spec).expect_err("轴不能是值自己");
    assert!(rules(&err).contains(&"R3"));
}

#[test]
fn r4_rejects_duplicate_id_across_axis_and_value() {
    let spec = BindingSpec::new(
        vec![AxisSpec::new(id("same"), sym("cal_axis_x"))],
        vec![ValueSpec::new(
            id("same"),
            sym("cal_axis_x"),
            vec![id("same")],
        )],
    );
    let err = AxisBinding::resolve(&golden_tree(), &spec).expect_err("id 重复必须报");
    assert!(rules(&err).contains(&"R4"));
}

#[test]
fn r4_rejects_missing_symbol_and_missing_axis() {
    let spec = BindingSpec::new(
        vec![AxisSpec::new(id("gone"), sym("no_such_axis"))],
        vec![ValueSpec::new(
            id("eff_map"),
            sym("cal_map"),
            vec![id("gone"), id("never_declared")],
        )],
    );
    let err = AxisBinding::resolve(&golden_tree(), &spec).expect_err("引用缺失必须报");
    let text = err.to_string();
    assert!(text.contains("no_such_axis"), "要点名缺失的轴符号：{text}");
    assert!(
        text.contains("never_declared"),
        "要点名缺失的轴引用：{text}"
    );
    assert!(rules(&err).iter().all(|label| *label == "R4"), "{text}");
}

#[test]
fn r5_warns_on_unbound_multidim_array() {
    let mut variables: Vec<crate::ir::Variable> = golden_tree().iter().cloned().collect();
    variables.push(
        crate::ir::Variable::new(sym("lonely"), Address::new(0x3000), ElemType::U16)
            .with_dims(vec![2, 2])
            .expect("合法"),
    );
    let tree = VariableTree::new(variables).expect("无重复");
    let binding = AxisBinding::resolve(&tree, &golden_spec()).expect("未绑定只是警告");
    assert_eq!(binding.diagnostics().len(), 1);
    let diagnostic = &binding.diagnostics()[0];
    assert_eq!(diagnostic.rule().label(), "R5");
    assert_eq!(diagnostic.severity(), Severity::Warning);
    assert_eq!(diagnostic.subject(), "lonely");
}

#[test]
fn r6_shares_one_axis_between_two_values() {
    let mut variables: Vec<crate::ir::Variable> = golden_tree().iter().cloned().collect();
    variables.push(
        crate::ir::Variable::new(sym("limiter"), Address::new(0x2080), ElemType::F32)
            .with_dims(vec![3])
            .expect("合法"),
    );
    let tree = VariableTree::new(variables).expect("无重复");
    let BindingSpec { axes, .. } = golden_spec();
    let spec = BindingSpec::new(
        axes,
        vec![
            ValueSpec::new(
                id("eff_map"),
                sym("cal_map"),
                vec![id("y_temp"), id("x_speed")],
            ),
            ValueSpec::new(id("limiter"), sym("limiter"), vec![id("x_speed")]),
        ],
    );

    let binding = AxisBinding::resolve(&tree, &spec).expect("共享轴合法");
    assert!(binding.diagnostics().is_empty(), "共享轴不该有诊断");
    assert_eq!(binding.values().len(), 2);
    let limiter = binding.value(&id("limiter")).expect("有 limiter");
    assert_eq!(limiter.kind(), ValueKind::Curve);
    assert_eq!(limiter.axes(), &[id("x_speed")]);
}

#[test]
fn r7_rejects_multidim_axis() {
    let spec = BindingSpec::new(
        vec![AxisSpec::new(id("bad_axis"), sym("cal_map"))],
        vec![ValueSpec::new(
            id("eff_map"),
            sym("cal_map"),
            vec![id("bad_axis")],
        )],
    );
    let err = AxisBinding::resolve(&golden_tree(), &spec).expect_err("二维数组不能当轴");
    assert!(rules(&err).contains(&"R7"));
}

#[test]
fn scalar_axis_counts_as_one_point() {
    let tree = VariableTree::new(vec![
        crate::ir::Variable::new(sym("one"), Address::new(0x10), ElemType::U8),
        crate::ir::Variable::new(sym("curve"), Address::new(0x20), ElemType::U8)
            .with_dims(vec![1])
            .expect("合法"),
    ])
    .expect("无重复");
    let spec = BindingSpec::new(
        vec![AxisSpec::new(id("a"), sym("one"))],
        vec![ValueSpec::new(id("c"), sym("curve"), vec![id("a")])],
    );
    let binding = AxisBinding::resolve(&tree, &spec).expect("标量轴 1 点合法");
    assert_eq!(binding.axis(&id("a")).map(Axis::points), Some(1));
}

#[test]
fn errors_are_all_reported_at_once() {
    let spec = BindingSpec::new(
        vec![AxisSpec::new(id("x_speed"), sym("cal_axis_x"))],
        vec![
            ValueSpec::new(id("eff_map"), sym("cal_map"), vec![id("x_speed")]),
            ValueSpec::new(id("ghost"), sym("no_such_value"), vec![id("x_speed")]),
        ],
    );
    let err = AxisBinding::resolve(&golden_tree(), &spec).expect_err("两处错误");
    assert!(err.errors().len() >= 2, "一次报全：{err}");
    assert!(err.to_string().contains("处错误"));
}

#[test]
fn either_kind_of_declaration_makes_a_spec_nonempty() {
    let spec = golden_spec();
    assert!(!BindingSpec::new(spec.axes().to_vec(), vec![]).is_empty());
    assert!(!BindingSpec::new(vec![], spec.values().to_vec()).is_empty());
}

#[test]
fn empty_spec_binds_nothing_without_error() {
    let binding =
        AxisBinding::resolve(&golden_tree(), &BindingSpec::default()).expect("空配置合法");
    assert!(binding.axes().is_empty());
    assert!(binding.values().is_empty());
    assert_eq!(binding.diagnostics().len(), 1, "cal_map 未绑定 → 一条 R5");
    assert!(BindingSpec::default().is_empty());
}

#[test]
fn id_rejects_blank_like_symbol() {
    assert!(Id::new("").is_none());
    assert!(Id::new(" x").is_none());
    assert_eq!(
        Id::new("x_speed").map(|i| i.to_string()),
        Some("x_speed".to_owned())
    );
}
