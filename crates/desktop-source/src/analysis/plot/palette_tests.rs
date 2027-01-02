use super::*;

#[test]
fn intermediate_rgb_channels_and_signed_quarters() {
    assert_eq!(mix((10, 20, 30), (90, 60, 10), 0.25), (30, 30, 25));
    assert_eq!(sequential_color(0.25), (168, 206, 253));
    assert_eq!(sequential_color(0.75), (63, 115, 213));
    assert_eq!(diverging_color(-0.5), (139, 164, 234));
    assert_eq!(diverging_color(0.5), (217, 139, 140));
}

#[test]
fn surface_average_weighs_each_finite_corner_once() {
    use crate::analysis::{Heatmap, project_map};
    let m = Heatmap::new(
        "bias",
        "V",
        "",
        "",
        vec![0., 1.],
        vec![0., 1.],
        vec![vec![Some(-2.), Some(0.)], vec![Some(4.), Some(6.)]],
    )
    .unwrap();
    let p = project_map(&m, 0., 0.).unwrap();
    let faces = surface_faces(&p).collect::<Vec<_>>();
    assert_eq!(faces, [([(0., 0.), (1., 0.25), (1., 1.), (0., 0.75)], 0.5)]);
}
