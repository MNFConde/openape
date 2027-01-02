use super::*;

const SIZE: &str = "<SW-ARRAYSIZE><V>3</V></SW-ARRAYSIZE>";

#[test]
fn overflowing_dimensions_are_reported_without_wrapping_or_discarding_values() {
    // (usize::MAX / 2 + 2) * 2 在本机回绕后恰为 2。
    let size = format!(
        "<SW-ARRAYSIZE><V>{}</V><V>2</V></SW-ARRAYSIZE>",
        usize::MAX / 2 + 2
    );
    let text = minimal().replace(SIZE, &size).replace("<V>2.0</V>", "");
    let doc = parse_str(&text).expect("只提示维度不符");
    let entry = doc.by_path("kf_tq").unwrap();
    assert!(!entry.shape_matches());
    assert_eq!(entry.values(), &[Scalar::Number(1.), Scalar::Number(1.5)]);
    assert!(doc.notes().iter().any(|n| n.message().contains("对不上")));
    assert!(doc.by_path("n_max").unwrap().shape_matches());
}

#[test]
fn a_single_declared_cell_is_valid_but_zero_is_not() {
    let text = minimal().replacen(
        "<UNIT-DISPLAY-NAME>rpm</UNIT-DISPLAY-NAME>",
        "<SW-ARRAYSIZE><V>1</V></SW-ARRAYSIZE>",
        1,
    );
    let doc = parse_str(&text).unwrap();
    let item = doc.by_path("n_max").unwrap();
    assert_eq!(item.dims(), [1]);
    assert!(item.shape_matches());
    let invalid = text.replace("<V>1</V>", "<V>0</V>");
    assert!(matches!(parse_str(&invalid), Err(Error::BadArraySize { value, .. }) if value=="0"));
}

fn wrap_first(prefix: &str, suffix: &str) -> String {
    minimal()
        .replacen(
            "<SW-VALUE-CONT>",
            &format!(
                "<SW-INSTANCE-PROPS-VARIANTS>{prefix}<SW-INSTANCE-PROPS-VARIANT><SW-VALUE-CONT>"
            ),
            1,
        )
        .replacen(
            "</SW-VALUE-CONT>",
            &format!(
                "</SW-VALUE-CONT></SW-INSTANCE-PROPS-VARIANT>{suffix}</SW-INSTANCE-PROPS-VARIANTS>"
            ),
            1,
        )
}

#[test]
fn empty_first_variant_never_imports_a_different_condition() {
    let text = wrap_first("<SW-INSTANCE-PROPS-VARIANT/>", "");
    let doc = parse_str(&text).unwrap();
    assert!(doc.by_path("n_max").is_none());
    assert!(doc.by_path("kf_tq").is_some());
    assert!(
        doc.notes()
            .iter()
            .any(|n| n.message().contains("第 1 个变体没有取值"))
    );
}

#[test]
fn only_later_variants_count_toward_the_omission_warning() {
    let single = parse_str(&wrap_first("", "")).unwrap();
    assert!(!single.notes().iter().any(|n| n.message().contains("变体")));
    let extra = "<SW-INSTANCE-PROPS-VARIANT/>".repeat(2);
    let multiple = parse_str(&wrap_first("", &extra)).unwrap();
    assert_eq!(
        multiple.by_path("n_max").unwrap().values(),
        &[Scalar::Number(6500.)]
    );
    assert!(
        multiple
            .notes()
            .iter()
            .any(|n| n.message().contains("其余 2 个未导入"))
    );
}
