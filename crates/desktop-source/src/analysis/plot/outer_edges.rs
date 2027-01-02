use super::*;

#[test]
fn only_the_unrepresentable_outer_edge_is_clipped() {
    let m = f64::MAX;
    for (axis, expected) in [
        ([-m, m / 8.], [-1., -0.4375, 0.6875]),
        ([-m / 8., m], [-0.6875, 0.4375, 1.]),
    ] {
        let edges = grid_bounds(&axis);
        assert_eq!(edges.len(), 3);
        for (edge, ratio) in edges.iter().zip(expected) {
            assert!((edge / m - ratio).abs() < 1e-15);
        }
    }
    assert_eq!(
        grid_bounds(&[0., f64::from_bits(2)]),
        [-f64::from_bits(1), f64::from_bits(1), f64::from_bits(3)]
    );
}
