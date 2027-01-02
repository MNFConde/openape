use super::*;

#[test]
fn scaled_temperature_at_memory_end_cannot_wrap_or_partially_write() {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    let mut temp = *fixture("cal_value_i16_temp").expect("温度标量");
    temp.address = 0xfffe;
    ecu.poke(0, &[0xab, 0xcd]);
    ecu.poke(0xfffd, &[0x55, 0, 0]);
    assert!(temp.write_physical(&mut ecu, &[-40.]));
    assert_eq!(ecu.peek(0xfffd, 3), &[0x55, 0x70, 0xfe]);
    assert_eq!(temp.read_physical(&ecu), Some(vec![-40.]));
    assert!(temp.write_physical(&mut ecu, &[125.]));
    assert_eq!(temp.read_raw(&ecu), Some(&[0xe2, 0x04][..]));
    for invalid in [125.01, -40.01, f64::NAN] {
        assert!(!temp.write_physical(&mut ecu, &[invalid]));
    }
    for start in [0xffff, u32::MAX] {
        temp.address = start;
        assert!(temp.read_raw(&ecu).is_none());
        assert!(!temp.write_raw(&mut ecu, &[0xaa, 0xbb]));
        assert_eq!(ecu.peek(0xfffd, 3), &[0x55, 0xe2, 0x04]);
        assert_eq!(ecu.peek(0, 2), &[0xab, 0xcd]);
    }
}

#[test]
fn alignment_requires_both_declared_width_and_matching_address() {
    let mut item = *fixture("cal_value_i16_temp").unwrap();
    for (alignment, address, expected) in [(2, 4, true), (2, 3, false), (0, 4, false)] {
        item.alignment = alignment;
        item.address = address;
        assert_eq!(item.is_aligned(), expected);
    }
}
