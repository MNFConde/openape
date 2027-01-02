use super::*;

#[test]
fn inverse_scale_rounds_signed_half_steps_and_rejects_singular_gain() {
    let bytes = |factor, value| {
        let semantics = Semantics::none().with_scale(Scale::Linear {
            factor,
            offset: 10.,
        });
        from_physical(value, ElemType::I16, ByteOrder::Little, &semantics)
    };
    assert_eq!(bytes(-0.5, 10.75), Some(vec![0xfe, 0xff]));
    assert_eq!(bytes(-0.5, 9.25), Some(vec![2, 0]));
    for factor in [0., -0., f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        assert_eq!(bytes(factor, 12.), None);
    }
}

#[test]
fn last_half_step_is_not_silently_saturated() {
    let raw = |value, elem| encode(value, elem, ByteOrder::Big);
    assert_eq!(raw(-0.49, ElemType::U8), Some(vec![0]));
    assert_eq!(raw(-0.5, ElemType::U8), None);
    assert_eq!(raw(255.49, ElemType::U8), Some(vec![255]));
    assert_eq!(raw(255.5, ElemType::U8), None);
    assert_eq!(raw(-128.49, ElemType::I8), Some(vec![128]));
    assert_eq!(raw(-128.5, ElemType::I8), None);
    assert_eq!(raw(127.49, ElemType::I8), Some(vec![127]));
    assert_eq!(raw(127.5, ElemType::I8), None);
    let max = f64::from(f32::MAX);
    assert_eq!(raw(max, ElemType::F32), Some(vec![0x7f, 0x7f, 0xff, 0xff]));
    assert_eq!(raw(-2. * max, ElemType::F32), None);
}
