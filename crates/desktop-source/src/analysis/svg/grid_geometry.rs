use super::{Frame, draw_legend};
use crate::analysis::{Chart, Heatmap, compare_maps, contour_chart};

#[test]
fn nonuniform_heatmap_encodes_physical_widths_and_axis_labels() {
    let m = Heatmap::new(
        "bias",
        "V",
        "rpm",
        "%",
        vec![0., 2., 8.],
        vec![0., 2.],
        vec![
            vec![Some(0.), Some(11.), Some(20.)],
            vec![None, Some(5.), Some(15.)],
        ],
    )
    .unwrap();
    let svg = Chart::Heatmap(m).to_svg();
    for mark in [
        r#"x="80.00" y="259.00" width="133.33" height="195.00" fill="#,
        r#"x="213.33" y="259.00" width="266.67" height="195.00""#,
        r#"x="480.00" y="64.00" width="400.00" height="195.00""#,
        r##"x="346.67" y="360.00" text-anchor="middle" font-size="10" fill="#111827">11</text>"##,
        r#"x="80.00" y="64.00" width="133.33" height="195.00" fill="url(#missing-hatch)""#,
        r#"transform="rotate(-90 24 259.00)">Y [%]</text>"#,
        ">X [rpm]</text>",
        r#"x="928" y="68.00""#,
        r#"x="928" y="263.00""#,
        r#"x="928" y="458.00""#,
    ] {
        assert!(svg.contains(mark), "{mark}");
    }
}

#[test]
fn contours_keep_level_colors_and_physical_endpoints() {
    let m = Heatmap::new(
        "bias",
        "V",
        "",
        "",
        vec![0., 4.],
        vec![0., 2.],
        vec![vec![Some(0.), Some(4.)]; 2],
    )
    .unwrap();
    let svg = contour_chart(&m, &[1., 3.]).unwrap().to_svg();
    for (x, color) in [("391.25", "#2563eb"), ("598.75", "#dc2626")] {
        let line = format!(
            r#"<line x1="{x}" y1="356.50" x2="{x}" y2="161.50" stroke="{color}" stroke-width="1.8""#
        );
        assert!(svg.contains(&line), "{line}");
    }
}

#[test]
fn difference_exposes_neutral_zero_and_signed_scale() {
    let a = Heatmap::new(
        "bias",
        "V",
        "",
        "",
        vec![0., 1., 2., 3.],
        vec![0.],
        vec![vec![Some(0.); 4]],
    )
    .unwrap();
    let mut b = a.clone();
    b.values[0] = vec![Some(-20.), Some(0.), Some(11.), Some(20.)];
    let svg = Chart::Comparison(compare_maps(&a, &b, 0.).unwrap()).to_svg();
    for mark in [
        r##"offset="0%" stop-color="#1d4ed8""##,
        r##"offset="100%" stop-color="#b91c1c""##,
        r##"fill="#111827">+11</text>"##,
        r##"fill="#111827">0</text>"##,
        ">-20</text>",
        ">+20</text>",
    ] {
        assert!(svg.contains(mark), "{mark}");
    }
    let flat = Chart::Comparison(compare_maps(&a, &a, 0.).unwrap()).to_svg();
    assert_eq!(flat.matches("fill=\"#f8fafc\"").count(), 4);
    assert!(!flat.contains(">+0</text>") && !flat.contains(">-0</text>"));
}

#[test]
fn legend_counts_unicode_scalars_and_limits_color_keys() {
    let mut items = vec![("轴".repeat(34), "red".to_owned()); 10];
    items[1].0 = "角".repeat(35);
    for extra in [false, true] {
        if extra {
            items.push(("hidden".into(), "blue".into()));
        }
        let mut svg = String::new();
        draw_legend(&mut svg, &Frame::new(false), &items);
        assert_eq!(svg.matches("<line ").count(), 10);
        assert!(svg.contains(&format!(">{}</text>", "轴".repeat(34))));
        assert!(svg.contains(&format!(">{}…</text>", "角".repeat(33))));
        assert_eq!(svg.contains("其余 1 项"), extra);
        assert!(!svg.contains("其余 0 项"));
        let height = if extra { "208.00" } else { "190.00" };
        assert!(svg.contains(&format!(
            r#"x="642.40" y="72.00" width="259.60" height="{height}""#
        )));
        assert!(svg.contains(r#"x1="650.40" y1="243.00" x2="668.40" y2="243.00""#));
    }
}

#[test]
fn last_labelled_grid_size_keeps_the_corner_text() {
    use crate::analysis::{Pairing, Series, condition_coverage};
    for side in [8, 9] {
        let axis: Vec<_> = (0..side).map(f64::from).collect();
        let mut m = Heatmap::new(
            "bias",
            "V",
            "",
            "",
            axis.clone(),
            axis,
            vec![vec![Some(0.); side as usize]; side as usize],
        )
        .unwrap();
        let mut changed = m.clone();
        *changed.values.last_mut().unwrap().last_mut().unwrap() = Some(11.);
        m.values[0][0] = Some(20.);
        changed.values[0][0] = Some(20.);
        let delta = compare_maps(&m, &changed, 0.).unwrap();
        let svg = Chart::Heatmap(changed).to_svg();
        // 11 不在坐标轴，色标仅包含 0、10、20。
        assert_eq!(svg.contains(">11</text>"), side == 8);
        let svg = Chart::Comparison(delta).to_svg();
        // 色标正端总显示 +11，格内标签只到 64 格。
        assert_eq!(
            svg.matches(">+11</text>").count(),
            if side == 8 { 2 } else { 1 }
        );
    }
    let s = Series::new("speed", "rpm", vec![(0, 0.), (1, 10.)]);
    for width in [10, 11] {
        let c = condition_coverage(&s, &s, width, 10, Pairing::Exact).unwrap();
        let svg = Chart::Coverage(c).to_svg();
        assert_eq!(
            svg.matches(r##"fill="#9ca3af">0</text>"##).count(),
            if width == 10 { 98 } else { 0 }
        );
    }
}

#[test]
fn surface_preserves_axis_orientation_and_winding() {
    use crate::analysis::surface_chart;
    let m = Heatmap::new(
        "bias",
        "V",
        "",
        "",
        vec![0., 1.],
        vec![0., 1.],
        vec![vec![Some(0.), Some(0.)], vec![Some(2.), Some(2.)]],
    )
    .unwrap();
    let svg = surface_chart(&m, 0., 0.).unwrap().to_svg();
    for mark in [
        r##"points="80.00,454.00 880.00,454.00 880.00,64.00 80.00,64.00" fill="#60a5fa""##,
        r#"x1="120.00" y1="422.00" x2="154.00" y2="422.00""#,
        r#"x1="120.00" y1="422.00" x2="120.00" y2="388.00""#,
        r#"x="154.00" y="418.00""#,
        r#"x="120.00" y="384.00""#,
    ] {
        assert!(svg.contains(mark), "{mark}");
    }
}
