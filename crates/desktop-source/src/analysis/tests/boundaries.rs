use crate::analysis::*;

#[test]
fn overlay_distinguishes_no_samples_from_missing_samples() {
    let mut recording = Recording::from_playbacks("run", &[]);
    let read = |r: &Recording| {
        let view = overlay(std::slice::from_ref(r), Alignment::Start, None).unwrap();
        (view.sample_counts(), view.coverage())
    };
    assert_eq!(read(&recording), ((0, 0), None));
    recording.series.push(Series::new("a", "V", vec![]));
    assert_eq!(read(&recording), ((0, 0), None));
    recording.series[0].points.push((20, 0.0));
    assert_eq!(read(&recording), ((1, 0), Some(1.0)));
    recording.series[0].points[0].1 = f64::NAN;
    assert_eq!(read(&recording), ((0, 1), Some(0.0)));
    recording.series.push(Series::new(
        "b",
        "A",
        vec![(10, 1.0), (30, f64::NEG_INFINITY), (50, -1.0)],
    ));
    let view = overlay(&[recording], Alignment::Start, Some(1)).unwrap();
    assert_eq!(view.sample_counts(), (2, 2));
    assert_eq!(view.coverage(), Some(0.5));
    assert_eq!(view.series[0].points[0].0, 10);
    assert_eq!(view.series[1].points[0].0, 0);
    assert_eq!(view.series[1].points[2].0, 40);
}

#[test]
fn scatter_counts_one_unpaired_or_non_finite_sample_as_zero_coverage() {
    let empty = Series::new("empty", "", vec![]);
    let one = Series::new("one", "V", vec![(1, 1.0)]);
    let missing = Series::new("missing", "A", vec![(1, f64::INFINITY)]);
    let pairs = |x: &Series, y: &Series| xy_scatter(x, y, Pairing::Exact);
    assert_eq!(pairs(&empty, &empty).coverage(), None);
    for (x, y) in [(&empty, &one), (&one, &empty), (&missing, &empty)] {
        assert_eq!(pairs(x, y).coverage(), Some(0.0));
    }
    assert_eq!(pairs(&one, &one).coverage(), Some(1.0));
    assert_eq!(pairs(&missing, &missing).skipped, 2);
}

#[test]
fn nearest_pairing_respects_inclusive_limits_ties_and_prior_matches() {
    let x = Series::new("x", "", vec![(5, 5.0), (5, 6.0), (8, 8.0)]);
    let y = Series::new("y", "", vec![(6, 60.0), (4, 40.0), (7, 70.0)]);
    assert!(xy_scatter(&x, &y, Pairing::Exact).points.is_empty());
    let paired = xy_scatter(&x, &y, Pairing::Nearest { tolerance_us: 1 });
    assert_eq!(paired.points, [(5.0, 40.0), (6.0, 60.0), (8.0, 70.0)]);
    assert_eq!(paired.coverage(), Some(1.0));
    let x = Series::new("x", "", vec![(0, 0.0), (u64::MAX, 1.0)]);
    let y = Series::new("y", "", vec![(1, 2.0), (u64::MAX - 2, 3.0)]);
    let paired = xy_scatter(&x, &y, Pairing::Nearest { tolerance_us: 1 });
    assert_eq!(paired.points, [(0.0, 2.0)]);
    assert_eq!((paired.x_missing, paired.y_missing), (1, 1));
}

#[test]
fn histograms_include_right_edge_and_expand_constant_values() {
    let one = Series::new("one", "A", vec![(1, -7.0)]);
    let hist = histogram(&one, 1).unwrap();
    assert_eq!(hist.bins.len(), 1);
    assert_eq!((hist.bins[0].lower, hist.bins[0].upper), (-7.0, -6.0));
    assert_eq!(hist.bins[0].count, 1);
    let hist = histogram(&one, 3).unwrap();
    assert_eq!(hist.bins[2].upper, -4.0);
    assert_eq!(hist.bins[0].count, 1);
    let data = Series::new("two", "A", vec![(1, -2.0), (2, 0.0), (3, 2.0)]);
    let hist = histogram(&data, 2).unwrap();
    assert_eq!((hist.bins[0].upper, hist.bins[1].lower), (0.0, 0.0));
    assert_eq!((hist.bins[0].count, hist.bins[1].count), (1, 2));
}

#[test]
fn box_whiskers_include_values_on_both_fences() {
    let data = Series::new(
        "pressure",
        "bar",
        [-4., -3., 0., 0., 1., 2., 2., 5., 6.]
            .into_iter()
            .enumerate()
            .map(|(i, value)| (i as u64, value))
            .collect(),
    );
    let plot = box_plot(&data).unwrap();
    assert_eq!((plot.q1, plot.median, plot.q3), (0.0, 1.0, 2.0));
    assert_eq!((plot.lower_whisker, plot.upper_whisker), (-3.0, 5.0));
    assert_eq!(plot.outliers, [-4.0, 6.0]);
    let empty = Series::new("bad", "", vec![(0, f64::NAN)]);
    assert!(matches!(box_plot(&empty), Err(AnalysisError::Empty)));
}

#[test]
fn equal_time_samples_are_paired_once_in_input_order() {
    let x = Series::new("x", "", vec![(5, 1.), (5, 2.), (5, 3.)]);
    let y = Series::new("y", "", vec![(6, 90.), (5, 10.), (5, 20.)]);
    let exact = xy_scatter(&x, &y, Pairing::Exact);
    assert_eq!(exact.points, [(1., 10.), (2., 20.)]);
    assert_eq!((exact.x_missing, exact.y_missing), (1, 1));
    let near = xy_scatter(&x, &y, Pairing::Nearest { tolerance_us: 1 });
    assert_eq!(near.points, [(1., 10.), (2., 20.), (3., 90.)]);
    assert_eq!((near.skipped, near.x_missing, near.y_missing), (0, 0, 0));
}

#[test]
fn nearest_pairing_exhausts_left_and_right_without_reusing_the_last_sample() {
    let y = Series::new("y", "V", vec![(5, 8.)]);
    for (time, tolerance_us) in [(4, 1), (5, 0), (6, 1)] {
        let x = Series::new("x", "A", vec![(time, 1.), (time, 2.)]);
        let paired = xy_scatter(&x, &y, Pairing::Nearest { tolerance_us });
        assert_eq!(paired.points, [(1., 8.)]);
        assert_eq!((paired.x_missing, paired.y_missing), (1, 0));
    }
}

#[test]
fn single_finite_sample_is_both_whiskers() {
    let series = Series::new("speed", "rpm", vec![(1, f64::NAN), (2, -7.5)]);
    let plot = box_plot(&series).unwrap();
    assert_eq!((plot.count, plot.missing), (1, 1));
    assert_eq!((plot.lower_whisker, plot.upper_whisker), (-7.5, -7.5));
    assert_eq!((plot.q1, plot.median, plot.q3), (-7.5, -7.5, -7.5));
    assert!(plot.outliers.is_empty());
}

#[test]
fn constant_and_full_span_have_finite_fractions() {
    let m = f64::MAX;
    assert_eq!(fraction(7., 7., 7.), 0.5);
    assert_eq!(fraction(m * 0.5, -m, m), 0.75);
    assert_eq!(fraction(-m * 0.5, -m, m), 0.25);
}
