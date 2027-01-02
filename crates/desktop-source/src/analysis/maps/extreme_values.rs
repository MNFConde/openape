use super::*;

#[test]
fn contours_cross_at_finite_midpoints_on_both_axes() {
    let m = f64::MAX;
    for vertical in [true, false] {
        let values = if vertical {
            vec![vec![Some(-m), Some(m)]; 2]
        } else {
            vec![vec![Some(-m); 2], vec![Some(m); 2]]
        };
        let map = Heatmap::new("bias", "V", "", "", vec![-m, m], vec![-m, m], values).unwrap();
        let s = contours(&map, &[0.]).unwrap().segments;
        assert_eq!(s.len(), 1);
        let ends = if vertical {
            ((0., -m), (0., m))
        } else {
            ((m, 0.), (-m, 0.))
        };
        assert_eq!((s[0].from, s[0].to), ends);
    }
}

#[test]
fn saddle_center_does_not_flip_after_sum_overflow() {
    let m = f64::MAX;
    let map = Heatmap::new(
        "bias",
        "V",
        "",
        "",
        vec![0., 1.],
        vec![0., 1.],
        vec![vec![Some(m), Some(m / 4.)], vec![Some(m / 4.), Some(m)]],
    )
    .unwrap();
    let s = contours(&map, &[m * 0.75]).unwrap().segments;
    // 中心 0.625 M 低于层级，两个高角各自成段。
    assert_eq!(s.len(), 2);
    assert_eq!((s[0].from.0, s[0].to.1), (0., 0.));
    assert_eq!((s[1].from.0, s[1].to.1), (1., 1.));
}

#[test]
fn comparison_returns_finite_mean_or_rejects_unrepresentable_delta() {
    let m = f64::MAX;
    let mut a = Heatmap::new(
        "bias",
        "V",
        "",
        "",
        vec![0., 1.],
        vec![0.],
        vec![vec![Some(0.); 2]],
    )
    .unwrap();
    let mut b = a.clone();
    b.values[0].fill(Some(m));
    assert_eq!(compare_maps(&a, &b, 0.).unwrap().mean_delta, m);
    assert_eq!(compare_maps(&b, &a, 0.).unwrap().mean_delta, -m);
    a.values[0][0] = Some(-m);
    assert_eq!(compare_maps(&a, &b, 0.), Err(AnalysisError::NonFinite));
}
