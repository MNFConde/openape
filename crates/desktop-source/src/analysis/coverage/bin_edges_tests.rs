use super::*;

#[test]
fn rectangular_bins_preserve_physical_edges_and_right_endpoints() {
    let x = Series::new("x", "rpm", vec![(1, 0.), (2, 1.), (3, 2.), (4, 3.)]);
    let y = Series::new("y", "%", vec![(1, 64.), (2, 48.), (3, 32.), (4, 32.)]);
    let mut c = condition_coverage(&x, &y, 3, 2, Pairing::Exact).unwrap();
    assert_eq!(c.x_edges, [0., 1., 2., 3.]);
    assert_eq!(c.y_edges, [32., 48., 64.]);
    assert_eq!(c.counts, [vec![0, 0, 2], vec![1, 1, 0]]);
    assert_eq!((c.occupied, c.cells(), c.coverage()), (3, 6, 0.5));
    assert_eq!(validate_coverage(&c), Ok(()));
    c.counts.pop();
    assert_eq!(
        validate_coverage(&c),
        Err(AnalysisError::Invalid("覆盖计数与分箱边界不一致"))
    );
    c.counts.clear();
    c.occupied = 0;
    assert_eq!(c.coverage(), 0.);
}
