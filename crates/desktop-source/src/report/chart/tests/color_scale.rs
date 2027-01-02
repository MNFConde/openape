use super::*;
use crate::analysis::{Pairing, condition_coverage};

#[test]
fn odd_peak_has_a_fractional_midpoint_in_both_backends() {
    for (peak, mid) in [(1, "0.5"), (3, "1.5"), (4, "2")] {
        let x = Series::new("x", "V", (0..peak).map(|t| (t, 10.)).collect());
        let y = Series::new("y", "A", (0..peak).map(|t| (t, 20.)).collect());
        let chart = Chart::Coverage(condition_coverage(&x, &y, 1, 1, Pairing::Exact).unwrap());
        let svg = chart.to_svg();
        assert!(
            svg.split("<text ")
                .any(|text| text.starts_with(r#"x="928" y="263.00""#)
                    && text.contains(&format!(">{mid}</text>")))
        );
        let mut painter = RecordingPainter::default();
        paint(&chart, None, &mut painter);
        let peak = peak.to_string();
        assert!(
            painter
                .texts
                .windows(4)
                .any(|v| v == ["Samples", peak.as_str(), mid, "0"])
        );
    }
}
