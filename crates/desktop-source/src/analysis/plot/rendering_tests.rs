use super::*;
use crate::analysis::{Heatmap, project_map};

#[test]
fn surface_keeps_winding_and_finite_shade_after_bad_face() {
    let m = f64::MAX;
    let map = Heatmap::new(
        "bias",
        "V",
        "",
        "",
        vec![0., 1.],
        vec![0., 1.],
        vec![vec![Some(m), Some(m)], vec![Some(-m), Some(m)]],
    )
    .unwrap();
    let mut p = project_map(&map, 0., 0.).unwrap();
    p.faces.insert(0, [0, 1, 2, 4]);
    let faces = surface_faces(&p).collect::<Vec<_>>();
    assert_eq!(faces, [([(0., 1.), (1., 1.), (1., 1.), (0., 0.)], 0.75)]);
}

#[test]
fn palette_anchors_and_saturation() {
    assert_eq!(sequential_color(-1.), (239, 246, 255));
    assert_eq!(sequential_color(0.5), (96, 165, 250));
    assert_eq!(sequential_color(2.), (30, 64, 175));
    assert_eq!(diverging_color(-2.), (29, 78, 216));
    assert_eq!(diverging_color(-0.), (248, 250, 252));
    assert_eq!(diverging_color(2.), (185, 28, 28));
}

#[test]
fn empty_histogram_and_two_ticks_have_visible_limits() {
    let h = Histogram {
        id: "x".into(),
        unit: String::new(),
        bins: vec![],
        total: 0,
        missing: 1,
    };
    let axis = Axis::frequency("count", &h);
    assert_eq!((axis.min, axis.max, axis.ticks), (0., 1., vec![0.]));
    assert_eq!(linear_ticks(-2., 5., 2), [-2., 5.]);
    assert_eq!(middle(-6., 2.), -2.);
}

#[test]
fn event_extent_uses_seconds_and_counts_gaps() {
    let overlay = Overlay {
        alignment: Alignment::Event,
        gap_us: None,
        series: vec![crate::analysis::AlignedSeries {
            id: "x".into(),
            recording: "a".into(),
            source: 0,
            unit: "V".into(),
            points: vec![(-500_000, 2.), (250_000, -3.), (900_000, f64::NAN)],
        }],
    };
    let e = overlay_extent(&overlay);
    assert_eq!((e.valid_count, e.missing_count), (2, 1));
    assert_eq!((e.x_min, e.x_max, e.y_min, e.y_max), (-0.5, 0.25, -3., 2.));
}
