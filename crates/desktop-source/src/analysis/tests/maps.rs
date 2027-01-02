use super::*;

#[test]
fn single_bin_preserves_unmatched_and_nonfinite_samples() {
    let x = Series::new(
        "speed",
        "rpm",
        vec![(1, -f64::MAX), (2, f64::MAX), (3, 8.), (4, f64::NAN)],
    );
    let y = Series::new(
        "load",
        "%",
        vec![(1, 20.), (2, 80.), (4, 5.), (5, 6.), (6, f64::INFINITY)],
    );
    let c = condition_coverage(&x, &y, 1, 1, Pairing::Exact).expect("one physical bin");
    assert_eq!(c.x_edges, [-f64::MAX, f64::MAX]);
    assert_eq!(c.y_edges, [20., 80.]);
    assert_eq!(c.counts, [vec![2]]);
    // 仅 X 有效 1 个、仅 Y 有效 2 个、非有限 2 个。
    assert_eq!((c.samples, c.missing, c.occupied), (2, 5, 1));
    assert_eq!(c.coverage(), 1.);
    let svg = Chart::Coverage(c).to_svg();
    assert!(svg.contains("占用 1/1"));
    assert!(svg.contains("speed [rpm]") && svg.contains("load [%]"));
    assert!(matches!(
        condition_coverage(&x, &y, 1, 0, Pairing::Exact),
        Err(AnalysisError::Invalid(_))
    ));
}

#[test]
fn growing_scale_keeps_signed_history_and_zero_in_grid_mean() {
    let m = f64::MAX;
    let map = Heatmap::new(
        "bias",
        "V",
        "s",
        "A",
        vec![0., 1., 2., 3., 4.],
        vec![0.],
        vec![vec![Some(0.), Some(-m / 4.), None, Some(m / 2.), Some(m)]],
    )
    .expect("finite cells");
    let s = map.stats().expect("four observations");
    assert_eq!((s.valid, s.missing, s.min, s.max), (4, 1, -m / 4., m));
    // 直接相加会溢出。零值计入分母，缺测不计入。
    assert!((s.mean / m - 0.3125).abs() <= f64::EPSILON);
}

fn calibration(values: Vec<Vec<Option<f64>>>) -> Heatmap {
    Heatmap::new(
        "torque",
        "Nm",
        "rpm",
        "%",
        vec![10., 18., 50.],
        vec![-2., 10.],
        values,
    )
    .expect("rectangular calibration")
}

#[test]
fn comparison_counts_only_overlap_and_strict_excess_in_either_direction() {
    let before = calibration(vec![
        vec![Some(1.), Some(4.), Some(2.)],
        vec![Some(8.), None, None],
    ]);
    let after = calibration(vec![
        vec![Some(1.5), Some(3.5), Some(1.25)],
        vec![None, Some(7.), None],
    ]);
    let d = compare_maps(&before, &after, 0.5).expect("same axes");
    assert_eq!((d.compared, d.missing, d.changed), (3, 3, 1));
    assert_eq!(d.delta[0], [Some(0.5), Some(-0.5), Some(-0.75)]);
    assert_eq!(d.delta[1], [None; 3]);
    assert_eq!(
        (d.mean_delta, d.max_abs_delta, d.coverage()),
        (-0.25, 0.75, 0.5)
    );
    let reverse = compare_maps(&after, &before, 0.).expect("zero tolerance");
    assert_eq!((reverse.changed, reverse.mean_delta), (3, 0.25));
    for (x, y) in [("rad/s", "%"), ("rpm", "kPa")] {
        let mut incompatible = after.clone();
        incompatible.x_unit = x.into();
        incompatible.y_unit = y.into();
        assert_eq!(
            compare_maps(&before, &incompatible, 0.5).expect_err("different physical axes"),
            AnalysisError::Invalid("标定前后单位不一致")
        );
    }
    let mut sparse = after.clone();
    sparse.values[0] = vec![None, Some(3.5), None];
    let one = compare_maps(&before, &sparse, 0.5).expect("one overlap");
    assert_eq!((one.compared, one.changed, one.mean_delta), (1, 0, -0.5));
    let mut shifted = after;
    shifted.y_axis[1] = 11.;
    assert_eq!(
        compare_maps(&before, &shifted, 0.5).expect_err("shifted load"),
        AnalysisError::Invalid("标定前后坐标轴不一致")
    );
}

#[test]
fn saddle_connectivity_changes_above_center_without_crossing_missing_cells() {
    let map = calibration(vec![
        vec![Some(2.), Some(6.), None],
        vec![Some(6.), Some(2.), Some(9.)],
    ]);
    let result = contours(&map, &[4., 5.]).expect("two levels");
    assert_eq!(result.missing_cells, 1);
    assert_eq!(result.segments.len(), 4);
    // 在原始物理坐标中核对连通关系，不限制线段输出顺序或方向。
    for (level, a, b) in [
        (4., (10., 4.), (14., -2.)),
        (4., (18., 4.), (14., 10.)),
        (5., (16., -2.), (18., 1.)),
        (5., (12., 10.), (10., 7.)),
    ] {
        assert!(result.segments.iter().any(|s| {
            s.level == level && ((s.from, s.to) == (a, b) || (s.from, s.to) == (b, a))
        }));
    }
}

#[test]
fn corner_on_level_does_not_disconnect_the_opposite_high_region() {
    let map = calibration(vec![
        vec![Some(4.), Some(2.), None],
        vec![Some(2.), Some(6.), None],
    ]);
    let result = contours(&map, &[4.]).expect("level through a corner");
    let a = (18., 4.);
    let b = (14., 10.);
    assert!(
        result
            .segments
            .iter()
            .any(|s| { (s.from, s.to) == (a, b) || (s.from, s.to) == (b, a) })
    );
}
