use super::*;
use crate::analysis::{Pairing, Series, condition_coverage};

#[test]
fn density_keeps_finite_center_for_full_range_bin() {
    let m = f64::MAX;
    let s = Series::new("bias", "V", vec![(0, -m), (1, m)]);
    let c = condition_coverage(&s, &s, 1, 1, Pairing::Exact).unwrap();
    let map = density_map(&c).unwrap();
    assert_eq!((map.x_axis, map.y_axis), (vec![0.], vec![0.]));
    assert_eq!(map.values, [vec![Some(2.)]]);
}

#[test]
fn contour_levels_survive_span_and_product_overflow() {
    let m = f64::MAX;
    for low in [-m, 0.] {
        let map = Heatmap::new(
            "bias",
            "V",
            "",
            "",
            vec![0., 1.],
            vec![0.],
            vec![vec![Some(low), Some(m)]],
        )
        .unwrap();
        let levels = contour_levels(&map);
        assert_eq!(levels.len(), 4);
        for (i, level) in levels.iter().enumerate() {
            let expected = if low < 0. {
                [-0.6, -0.2, 0.2, 0.6][i]
            } else {
                [0.2, 0.4, 0.6, 0.8][i]
            };
            assert!((level / m - expected).abs() < 1e-15);
        }
    }
}
