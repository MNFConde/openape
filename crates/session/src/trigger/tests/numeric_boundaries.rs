use super::*;

#[test]
fn signed_second_entry_distinguishes_equal_below_and_absent() {
    let mut layout = DaqLayout::default();
    layout.insert_odt(0, &[ByteLen::ONE, ByteLen::TWO]);
    for (compare, expected) in [
        (Compare::Below, [true, false, false]),
        (Compare::Equal, [false, true, false]),
        (Compare::Above, [false, false, true]),
    ] {
        let rule = Condition {
            entry: 1,
            elem: ElemType::I16,
            order: ByteOrder::Little,
            compare,
            threshold: -256.,
            ..condition()
        };
        let mut frame = sample(0, 0);
        for (raw, hit) in [-257_i16, -256, -255].into_iter().zip(expected) {
            let [lo, hi] = raw.to_le_bytes();
            frame.payload = vec![0x7f, lo, hi];
            assert_eq!(rule.test(&layout, &frame), Some(hit));
        }
        frame.payload.truncate(2);
        assert_eq!(rule.test(&layout, &frame), None);
        frame.payload = vec![0x7f, 0, 0xff];
        frame.pid = 1;
        layout.insert_odt(1, &[ByteLen::ONE, ByteLen::TWO]);
        assert_eq!(rule.test(&layout, &frame), None);
    }
}
