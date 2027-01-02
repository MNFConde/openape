use super::*;
use crate::analysis::histogram;

fn render(chart: &Chart) -> RecordingPainter {
    let mut painter = RecordingPainter::default();
    paint(chart, None, &mut painter);
    painter
}

#[test]
fn histogram_at_eight_retains_all_counts_and_extreme_quartiles() {
    let mut samples = vec![(0, f64::MAX), (1, f64::NAN)];
    samples.extend((2..10).map(|t| (t, -f64::MAX)));
    let series = Series::new("offset", "mV", samples);
    let chart = Chart::Histogram(histogram(&series, 2).expect("finite endpoints"));
    let p = render(&chart);
    assert_eq!(p.end_labels, ["0", "1", "2", "3", "4", "5", "6", "7", "8"]);
    for label in [
        "offset [mV]",
        "-1.798e308",
        "-8.988e307",
        "8.988e307",
        "1.798e308",
    ] {
        assert!(p.texts.iter().any(|s| s == label), "{label}");
    }
    assert!(p.texts.iter().any(|s| s.contains("90.0%（9/10）")));
}

#[test]
fn partial_pairs_neither_expand_axes_nor_raise_report_coverage() {
    let chart = Chart::Scatter(Scatter {
        x_id: "speed".into(),
        x_unit: "rpm".into(),
        y_id: "pressure".into(),
        y_unit: "kPa".into(),
        points: vec![(5., 10.), (f64::NAN, 800.), (-200., f64::INFINITY)],
        x_missing: 1,
        y_missing: 2,
        skipped: 1,
    });
    let p = render(&chart);
    assert_eq!(p.dots, [(495., 259.)]);
    assert_eq!(p.end_labels, ["9", "9.5", "10", "10.5", "11"]);
    assert!(p.texts.iter().any(|s| s == "speed [rpm]"));
    assert!(p.texts.iter().any(|s| s == "pressure [kPa]"));
    assert!(p.texts.iter().any(|s| {
        s == "Paired 1 · X missing 1 · Y missing 2 · Skipped 1 · 覆盖率 33.3%（2/6）"
    }));
}

#[test]
fn missing_cross_and_svg_hatch_share_the_same_nonuniform_cell() {
    let map = Heatmap::new(
        "torque",
        "Nm",
        "rpm",
        "%",
        vec![0., 2., 8.],
        vec![20., 60.],
        vec![
            vec![Some(1.), Some(2.), None],
            vec![Some(4.), Some(5.), Some(6.)],
        ],
    )
    .expect("nonuniform grid");
    let chart = Chart::Heatmap(map);
    let p = render(&chart);
    // X 边界 -1、1、5、11。缺测格占右半宽、下半高，Y 从下向上。
    assert_eq!(p.missing_lines.len(), 2);
    assert!(p.missing_lines.contains(&[480., 259., 880., 454.]));
    assert!(p.missing_lines.contains(&[880., 259., 480., 454.]));
    for label in ["X [rpm]", "Y [%]", "Value [Nm]", "Missing"] {
        assert!(p.texts.iter().any(|s| s == label), "{label}");
    }
    assert!(p.texts.iter().any(|s| s.contains("83.3%（5/6）")));
    let svg = chart.to_svg();
    assert!(svg.contains(
        r#"<rect x="480.00" y="259.00" width="400.00" height="195.00" fill="url(#missing-hatch)""#
    ));
}

#[test]
fn invalid_y_edges_and_ragged_counts_are_rejected_before_painting() {
    let base = Coverage {
        x_id: "speed".into(),
        x_unit: "rpm".into(),
        y_id: "load".into(),
        y_unit: "%".into(),
        x_edges: vec![0., 1.],
        y_edges: vec![0., 1., 2.],
        counts: vec![vec![1], vec![0]],
        samples: 1,
        missing: 0,
        occupied: 1,
    };
    let check = |c, reason: &str| {
        let chart = Chart::Coverage(c);
        assert!(chart.to_svg().contains(reason));
        let p = render(&chart);
        assert!(p.texts.iter().any(|s| s == reason));
        assert!(p.end_labels.is_empty());
    };
    let mut repeated = base.clone();
    repeated.y_edges[2] = 1.;
    check(repeated, "覆盖分箱边界必须严格递增");
    let mut short = base.clone();
    short.y_edges.truncate(1);
    check(short, "覆盖分箱边界不足");
    let mut ragged = base;
    ragged.counts[1].push(0);
    check(ragged, "覆盖计数与分箱边界不一致");
}

#[test]
fn asymmetric_overflow_preserves_padding_at_the_unclipped_end() {
    use crate::analysis::{Pairing, xy_scatter};

    let m = f64::MAX;
    let x = Series::new("bias", "V", vec![(0, -m), (1, m / 2.)]);
    let y = Series::new("load", "%", vec![(0, 10.), (1, 10.)]);
    let chart = Chart::Scatter(xy_scatter(&x, &y, Pairing::Exact));
    let p = render(&chart);
    // 跨度 1.5 M，左右各留 5%，左侧被截断，右侧数据落在宽度的 20/21。
    assert_eq!(p.dots.len(), 2);
    assert_eq!(p.dots[0], (80., 259.));
    assert!((p.dots[1].0 - 870.4762).abs() < 0.001);
    assert_eq!(p.dots[1].1, 259.);
}

#[test]
fn empty_scatter_distinguishes_no_input_from_one_unpaired_observation() {
    use crate::analysis::{Pairing, xy_scatter};

    let x = Series::new("speed", "rpm", vec![]);
    for (points, suffix) in [(vec![], "0.0%（0/0）"), (vec![(0, 3.)], "0.0%（0/1）")] {
        let y = Series::new("load", "%", points);
        let chart = Chart::Scatter(xy_scatter(&x, &y, Pairing::Exact));
        let p = render(&chart);
        assert!(p.dots.is_empty());
        assert!(p.texts.iter().any(|s| s == "无有效样本"));
        assert!(p.texts.iter().any(|s| s.ends_with(suffix)));
    }
}

#[test]
fn nine_samples_switch_frequency_to_quartiles() {
    let mut points: Vec<_> = (0..9).map(|time| (time, 0.)).collect();
    points.push((9, 2.));
    let chart = Chart::Histogram(histogram(&Series::new("bias", "V", points), 2).unwrap());
    assert_eq!(render(&chart).end_labels, ["0", "2.25", "4.5", "6.75", "9"]);
    let svg = chart.to_svg();
    for tick in ["2.25", "4.5", "6.75"] {
        assert!(svg.contains(&format!(">{tick}</text>")));
    }
}
