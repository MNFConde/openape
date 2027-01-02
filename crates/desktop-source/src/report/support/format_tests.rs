use super::*;

#[test]
fn numeric_labels_preserve_sign_units_and_thresholds() {
    assert_eq!(format_signed(-0.), "0");
    assert_eq!(format_signed(0.0001), "+0.0001");
    assert_eq!(format_signed(-0.00001), "-1.000e-5");
    assert_eq!(format_number(1_000_000.), "1.000e6");
    assert_eq!(format_number(f64::NAN), "缺测");
    assert_eq!(format_percent(0.375), "37.5%");
    assert_eq!(
        format_time_range(Some(125_000), Some(1_500_000)),
        "0.125–1.5 s"
    );
    assert_eq!(format_time_range(None, Some(0)), "—");
}
