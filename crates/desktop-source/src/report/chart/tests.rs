use super::*;
use crate::analysis::{AlignedSeries, Recording, Series, overlay};
use openape_format_mf4::{EVENT_CAUSE_TOOL, EVENT_TYPE_MARKER};

mod color_scale;

#[derive(Default)]
struct RecordingPainter {
    texts: Vec<String>,
    end_labels: Vec<String>,
    missing_lines: Vec<[f32; 4]>,
    line_segments: Vec<[f32; 4]>,
    rect_bounds: Vec<[f32; 4]>,
    rects: usize,
    lines: usize,
    polygons: usize,
    polylines: usize,
    paths: Vec<Vec<(f32, f32)>>,
    dots: Vec<(f32, f32)>,
    text_positions: Vec<(f32, f32, String, TextAnchor)>,
}

impl Painter for RecordingPainter {
    fn rect(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        _fill: Option<Rgb>,
        _stroke: Option<(Rgb, f32)>,
    ) {
        self.rects += 1;
        self.rect_bounds.push([x, y, width, height]);
    }

    fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Rgb, _width: f32) {
        self.line_segments.push([x1, y1, x2, y2]);
        if color == Rgb::MISSING_LINE {
            self.missing_lines.push([x1, y1, x2, y2]);
        }
        self.lines += 1;
    }

    fn polyline(&mut self, points: &[(f32, f32)], _color: Rgb, _width: f32) {
        self.polylines += 1;
        self.paths.push(points.to_vec());
    }

    fn polygon(&mut self, _points: &[(f32, f32)], _fill: Option<Rgb>, _stroke: Option<(Rgb, f32)>) {
        self.polygons += 1;
    }

    fn circle(
        &mut self,
        cx: f32,
        cy: f32,
        _radius: f32,
        _fill: Option<Rgb>,
        _stroke: Option<(Rgb, f32)>,
    ) {
        self.dots.push((cx, cy));
    }

    fn text(&mut self, x: f32, y: f32, text: &str, _size: f32, _color: Rgb, anchor: TextAnchor) {
        if anchor == TextAnchor::End {
            self.end_labels.push(text.to_owned());
        }
        self.texts.push(text.to_owned());
        self.text_positions.push((x, y, text.to_owned(), anchor));
    }
}

#[test]
fn axes_and_legend_land_on_their_expected_frame_coordinates() {
    let frame = Frame {
        left: 20.0,
        top: 30.0,
        width: 100.0,
        height: 60.0,
    };
    let x = Axis {
        label: "time [s]".into(),
        min: 0.0,
        max: 10.0,
        ticks: vec![0.0, 10.0],
    };
    let y = Axis {
        label: "load [%]".into(),
        min: -1.0,
        max: 1.0,
        ticks: vec![-1.0, 1.0],
    };
    let mut painter = RecordingPainter::default();
    draw_axes(&mut painter, &frame, &x, &y);

    for expected in [
        [20.0, 30.0, 20.0, 90.0],
        [120.0, 30.0, 120.0, 90.0],
        [20.0, 90.0, 120.0, 90.0],
        [20.0, 30.0, 120.0, 30.0],
    ] {
        assert!(painter.line_segments.contains(&expected), "{expected:?}");
    }
    assert!(
        painter
            .text_positions
            .contains(&(70.0, 134.0, "time [s]".into(), TextAnchor::Middle))
    );

    let legend_frame = Frame {
        left: 10.0,
        top: 20.0,
        width: 200.0,
        height: 100.0,
    };
    let mut legend = RecordingPainter::default();
    draw_legend(&mut legend, &legend_frame, &[("rpm".into(), Rgb(1, 2, 3))]);
    let expected_x = 139.6_f32;
    assert!((legend.rect_bounds[0][0] - expected_x).abs() < 0.001);
    assert!((legend.rect_bounds[0][1] - 28.0).abs() < 0.001);
    assert!((legend.rect_bounds[0][2] - 62.4).abs() < 0.001);
    assert!((legend.rect_bounds[0][3] - 30.0).abs() < 0.001);
    assert!(legend.line_segments.iter().any(|line| {
        (line[0] - (expected_x + 8.0)).abs() < 0.001
            && (line[1] - 38.0).abs() < 0.001
            && (line[2] - (expected_x + 26.0)).abs() < 0.001
            && (line[3] - 38.0).abs() < 0.001
    }));
}

#[test]
fn descriptions_count_units_and_missing() {
    let map = Heatmap::new(
        "map",
        "Nm",
        "rpm",
        "%",
        vec![0.0, 1.0],
        vec![0.0, 1.0],
        vec![vec![Some(0.0), None], vec![Some(1.0), Some(2.0)]],
    )
    .expect("map");
    let description = describe(&Chart::Heatmap(map));
    assert_eq!(description.missing, 1);
    assert_eq!(description.units, vec!["Nm", "rpm", "%"]);
    assert_eq!(
        description.coverage,
        CoverageRatio {
            numerator: 3,
            denominator: 4,
        }
    );
    assert!(description.detail.contains("覆盖率 75.0%（3/4）"));
}

#[test]
fn coverage_keeps_sample_and_grid_denominators() {
    let scatter = Scatter {
        x_id: "xcp:rpm".to_owned(),
        x_unit: "rpm".to_owned(),
        y_id: "can:speed".to_owned(),
        y_unit: "km/h".to_owned(),
        points: vec![(1000.0, 10.0)],
        x_missing: 1,
        y_missing: 0,
        skipped: 1,
    };
    let description = describe(&Chart::Scatter(scatter));
    assert_eq!(
        description.coverage,
        CoverageRatio {
            numerator: 2,
            denominator: 4,
        }
    );
    assert!(description.detail.contains("全部样本 4"));

    let coverage = Coverage {
        x_id: "xcp:rpm".to_owned(),
        x_unit: "rpm".to_owned(),
        y_id: "can:load".to_owned(),
        y_unit: "%".to_owned(),
        x_edges: vec![0.0, 1.0],
        y_edges: vec![0.0, 1.0],
        counts: vec![vec![1]],
        samples: 1,
        missing: 0,
        occupied: 1,
    };
    let description = describe(&Chart::Coverage(coverage));
    assert_eq!(
        description.coverage,
        CoverageRatio {
            numerator: 1,
            denominator: 1,
        }
    );
}

#[test]
fn mixed_unit_overlay_is_rejected_instead_of_sharing_axis() {
    let overlay = Overlay {
        alignment: Alignment::Time,
        gap_us: None,
        series: vec![
            AlignedSeries {
                recording: "track-001".to_owned(),
                source: 0,
                id: "xcp:rpm".to_owned(),
                unit: "rpm".to_owned(),
                points: vec![(0, 1000.0)],
            },
            AlignedSeries {
                recording: "track-002".to_owned(),
                source: 1,
                id: "can:speed".to_owned(),
                unit: "km/h".to_owned(),
                points: vec![(0, 12.0)],
            },
        ],
    };
    let mut painter = RecordingPainter::default();
    paint(&Chart::Overlay(overlay), None, &mut painter);
    assert_eq!(painter.polylines, 0);
    assert!(
        painter
            .texts
            .iter()
            .any(|text| text.contains("不同单位不能共用同一纵轴"))
    );
}

#[test]
fn overlay_axes_distinguish_original_time_and_aligned_coordinates() {
    let original = Overlay {
        alignment: Alignment::Time,
        gap_us: None,
        series: vec![AlignedSeries {
            recording: "track-001".to_owned(),
            source: 0,
            id: "xcp:rpm".to_owned(),
            unit: "rpm".to_owned(),
            points: vec![(1_000, 1000.0)],
        }],
    };
    let mut painter = RecordingPainter::default();
    paint(
        &Chart::Overlay(original),
        Some(&CoordinateBasis::OriginalTime),
        &mut painter,
    );
    assert!(painter.texts.iter().any(|text| text == "原始时标 [s]"));

    let identity = super::super::EventIdentity {
        name: "1".to_owned(),
        comment: "launch".to_owned(),
        event_type: EVENT_TYPE_MARKER,
        cause: EVENT_CAUSE_TOOL,
    };
    let aligned = Overlay {
        alignment: Alignment::Event,
        gap_us: None,
        series: vec![AlignedSeries {
            recording: "track-001".to_owned(),
            source: 0,
            id: "xcp:rpm".to_owned(),
            unit: "rpm".to_owned(),
            points: vec![(-1_000, 1000.0), (0, 1500.0)],
        }],
    };
    let coordinate = CoordinateBasis::AlignedEvent(identity);
    let mut painter = RecordingPainter::default();
    paint(&Chart::Overlay(aligned), Some(&coordinate), &mut painter);
    assert!(painter.texts.iter().any(|text| text == "对齐坐标 [s]"));
    assert!(painter.texts.iter().any(|text| text.contains("launch")));
    assert!(
        painter
            .texts
            .iter()
            .any(|text| text.contains("覆盖率 100.0%（2/2）"))
    );
}

#[test]
fn map_contours_surface_and_comparison_paint_expected_marks() {
    let before = Heatmap::new(
        "before",
        "Nm",
        "rpm",
        "%",
        vec![0.0, 1.0, 2.0],
        vec![0.0, 1.0],
        vec![
            vec![Some(0.0), Some(1.0), Some(2.0)],
            vec![Some(1.0), Some(2.0), Some(3.0)],
        ],
    )
    .expect("before map");
    let after = Heatmap::new(
        "after",
        "Nm",
        "rpm",
        "%",
        vec![0.0, 1.0, 2.0],
        vec![0.0, 1.0],
        vec![
            vec![Some(0.5), Some(1.5), Some(2.5)],
            vec![Some(1.5), Some(2.5), Some(3.5)],
        ],
    )
    .expect("after map");

    let mut painter = RecordingPainter::default();
    paint(
        &Chart::Heatmap(before.clone()),
        Some(&CoordinateBasis::OriginalTime),
        &mut painter,
    );
    assert!(painter.rects > 0);
    assert!(
        painter
            .texts
            .iter()
            .any(|text| text.contains("Map Heatmap: before"))
    );
    assert!(painter.texts.iter().any(|text| text.contains("[Nm]")));
    assert!(painter.texts.iter().any(|text| text.contains("原始时标")));

    let contours = crate::analysis::contours(&before, &[0.5, 1.5, 2.5]).expect("contours");
    let mut painter = RecordingPainter::default();
    paint(
        &Chart::Contours {
            map: before.clone(),
            contours,
        },
        None,
        &mut painter,
    );
    assert!(painter.lines > 0);
    assert!(
        painter
            .texts
            .iter()
            .any(|text| text.contains("Map Contours: before"))
    );
    assert!(painter.texts.iter().any(|text| text.contains("Levels 3")));

    let projection = crate::analysis::project_map(&before, 35.0, 30.0).expect("projection");
    let mut painter = RecordingPainter::default();
    paint(
        &Chart::Surface {
            map: before.clone(),
            projection,
        },
        None,
        &mut painter,
    );
    assert_eq!(painter.polygons, 2);
    assert!(
        painter
            .texts
            .iter()
            .any(|text| text.contains("Map 3D Surface: before"))
    );

    let comparison = crate::analysis::compare_maps(&before, &after, 0.1).expect("comparison");
    let mut painter = RecordingPainter::default();
    paint(&Chart::Comparison(comparison), None, &mut painter);
    assert!(painter.rects > 0);
    assert!(
        painter
            .texts
            .iter()
            .any(|text| text.contains("Recording Mean Comparison: before -> after"))
    );
    assert!(painter.texts.iter().any(|text| text.contains("Compared 6")));
}

fn event_overlay(points: Vec<(i64, f64)>) -> Chart {
    Chart::Overlay(Overlay {
        alignment: Alignment::Event,
        gap_us: Some(1_000_000),
        series: vec![AlignedSeries {
            recording: "A".into(),
            source: 0,
            id: "temp".into(),
            unit: "°C".into(),
            points,
        }],
    })
}

#[test]
fn svg_and_report_keep_the_same_physical_points_units_and_gaps() {
    // 事件前后各一秒，缺测点不得参加坐标范围或把两段连起来。
    let series = Series::new(
        "temp",
        "°C",
        vec![
            (0, -2.),
            (1_000_000, 0.),
            (1_500_000, f64::NAN),
            (2_000_000, 2.),
        ],
    );
    let summary = series.summary();
    assert_eq!(summary.unit, "°C");
    assert_eq!((summary.valid, summary.missing), (3, 1));
    let stats = summary.stats.expect("三个有效样本");
    assert_eq!((stats.min, stats.max, stats.mean), (-2., 2., 0.));
    let source = Recording {
        name: "A".into(),
        series: vec![series],
        event_us: Some(1_000_000),
    };
    let chart =
        Chart::Overlay(overlay(&[source], Alignment::Event, Some(1_000_000)).expect("按事件对齐"));
    let description = describe(&chart);
    assert_eq!(description.units, ["°C"]);
    assert_eq!(description.coverage.percent(), summary.coverage);
    let svg = chart.to_svg();
    let mut painter = RecordingPainter::default();
    paint(&chart, None, &mut painter);
    assert!(svg.contains("按事件") && svg.contains("temp [°C]"));
    assert!(svg.contains("有效点 3 · 缺测点 1"));
    assert!(svg.contains(r#"points="117.73,436.27 495.00,259.00""#));
    assert!(svg.contains(r#"cx="872.27" cy="81.73""#));
    assert!(painter.texts.iter().any(|s| s == "Value [°C]"));
    assert!(
        painter
            .texts
            .iter()
            .any(|s| s.contains("按事件") && s.contains("75.0%（3/4）"))
    );
    assert_eq!(painter.paths.len(), 1);
    assert_eq!(painter.paths[0].len(), 2);
    assert_eq!(painter.dots.len(), 1);
    let samples = painter.paths[0].iter().chain(&painter.dots);
    for (&(x, y), (px, py)) in samples.zip([(117.73, 436.27), (495., 259.), (872.27, 81.73)]) {
        assert!(
            (x - px).abs() < 0.005 && (y - py).abs() < 0.005,
            "({x},{y})"
        );
    }
}

#[test]
fn empty_missing_and_constant_samples_do_not_invent_a_line() {
    for points in [vec![], vec![(0, f64::NAN), (1, f64::NEG_INFINITY)]] {
        let chart = event_overlay(points);
        let mut painter = RecordingPainter::default();
        paint(&chart, None, &mut painter);
        assert!(chart.to_svg().contains("无有效样本"));
        assert!(painter.texts.iter().any(|s| s == "无有效样本"));
        assert!(painter.paths.is_empty() && painter.dots.is_empty());
    }
    let chart = event_overlay(vec![(0, -10.)]);
    let mut painter = RecordingPainter::default();
    paint(&chart, None, &mut painter);
    assert!(chart.to_svg().contains(r#"cx="495.00" cy="259.00""#));
    assert_eq!(painter.dots, [(495., 259.)]);
    assert!(painter.paths.is_empty());
}

#[test]
fn finite_extremes_reach_both_axis_limits_in_both_outputs() {
    let chart = event_overlay(vec![(0, f64::MIN), (1, f64::MAX)]);
    let mut painter = RecordingPainter::default();
    paint(&chart, None, &mut painter);
    assert!(
        chart
            .to_svg()
            .contains(r#"points="117.73,454.00 872.27,64.00""#)
    );
    assert_eq!(painter.paths.len(), 1);
    let path = &painter.paths[0];
    assert_eq!(path.len(), 2);
    assert_eq!((path[0].1, path[1].1), (454., 64.));
    assert!(path.iter().all(|(x, y)| x.is_finite() && y.is_finite()));
}

#[test]
fn invalid_grid_axes_show_the_same_diagnostic_in_both_outputs() {
    let mut coverage = Coverage {
        x_id: "x".into(),
        x_unit: "rpm".into(),
        y_id: "y".into(),
        y_unit: "%".into(),
        x_edges: vec![0., 1.],
        y_edges: vec![0., 1.],
        counts: vec![vec![1]],
        samples: 1,
        missing: 0,
        occupied: 1,
    };
    for (edge, reason) in [
        (0., "覆盖分箱边界必须严格递增"),
        (f64::NAN, "输入包含非有限数值"),
    ] {
        coverage.x_edges[1] = edge;
        let chart = Chart::Coverage(coverage.clone());
        let mut painter = RecordingPainter::default();
        paint(&chart, None, &mut painter);
        assert!(chart.to_svg().contains(reason));
        assert!(painter.texts.iter().any(|s| s == reason));
    }
}

mod axes;
