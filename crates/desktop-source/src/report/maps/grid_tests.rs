use super::*;

#[test]
fn shared_time_union_preserves_holes_and_bins_across_zero() {
    let a = AlignedSeries {
        recording: "before".into(),
        source: 0,
        id: "bias".into(),
        unit: "V".into(),
        points: vec![
            (-2_000_000, 2.),
            (-1_000_000, 6.),
            (0, f64::NAN),
            (2_000_000, 7.),
        ],
    };
    let mut b = AlignedSeries {
        recording: "after".into(),
        source: 1,
        points: vec![(0, -4.), (2_000_000, 2.)],
        ..a.clone()
    };
    let (x, y) = comparison_maps(&a, &b, 4).unwrap();
    assert_eq!(x.x_axis, [-2., -1., 0., 2.]);
    assert_eq!(x.x_axis, y.x_axis);
    assert_eq!(x.values[0], [Some(2.), Some(6.), None, Some(7.)]);
    assert_eq!(y.values[0], [None, None, Some(-4.), Some(2.)]);
    let (x, y) = comparison_maps(&a, &b, 2).unwrap();
    assert_eq!(x.x_axis, [-1., 1.]);
    assert_eq!(x.values[0], [Some(4.), Some(7.)]);
    assert_eq!(y.values[0], [None, Some(-1.)]);
    let (x, y) = comparison_maps(&a, &b, 1).unwrap();
    assert_eq!(x.x_axis, [0.]);
    assert_eq!(x.values[0], [Some(5.)]);
    assert_eq!(y.values[0], [Some(-1.)]);
    b.points = vec![(0, f64::INFINITY)];
    assert!(comparison_maps(&a, &b, 2).is_none());
    assert!(comparison_maps(&b, &a, 2).is_none());
}
