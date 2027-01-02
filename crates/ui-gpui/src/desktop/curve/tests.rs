use super::{
    ChartMarker, CurveInteraction, MarkerDetail, MarkerDirection, MarkerKind, PLOT_BOTTOM,
    PLOT_LEFT, PLOT_RIGHT, PLOT_TOP, SignalMeta, TimeWindow, Viewport, adjacent_marker,
    build_hover_rows, combined_points_domain, hover_value, marker_at_hover, padded_domain,
    playback::{playback_period_us, playback_track_readout, playback_value_at},
    plot_bounds, plot_fraction, shared_axis_warning, visible_markers, visible_samples,
};
use gpui::{Bounds, point, px, size};
use openape_desktop_source::recording::Playback;
use openape_workbench::{Event, Point as SamplePoint, Raw, Workbench};
use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::path::PathBuf;

fn sample(time_us: u64, value: f64) -> SamplePoint {
    SamplePoint {
        time_us,
        raw: Raw::Can(value as i64),
        value,
    }
}

fn ingest(workbench: &mut Workbench, id: &str, time_us: u64, value: f64) {
    workbench.apply(Event::Value(id.to_owned(), sample(time_us, value)));
}

#[test]
fn time_zoom_keeps_cursor_anchor_and_reset_restores_auto_range() {
    let mut viewport = Viewport::default();
    assert_eq!(
        viewport.time_window(0, 1_000),
        TimeWindow {
            start_us: 0,
            end_us: 1_000,
        }
    );

    viewport.zoom_time(2.0, 0.25);
    let window = viewport.time_window(0, 1_000);
    assert_eq!(
        window,
        TimeWindow {
            start_us: 125,
            end_us: 625
        }
    );
    assert!((window.fraction_of(250) - 0.25).abs() < 1e-6);

    viewport.pan_time(0.25);
    assert_eq!(
        viewport.time_window(0, 1_000),
        TimeWindow {
            start_us: 0,
            end_us: 500
        }
    );
    viewport.reset();
    assert_eq!(viewport, Viewport::default());
}

#[test]
fn value_zoom_tracks_anchor_and_clamps_pan() {
    let mut viewport = Viewport::default();
    let anchor_y = 0.25;
    let before = viewport.value_window(-10.0, 10.0);
    let anchor_value = before.1 - (before.1 - before.0) * anchor_y;

    viewport.zoom_value(2.0, anchor_y);
    let after = viewport.value_window(-10.0, 10.0);
    let after_anchor_value = after.1 - (after.1 - after.0) * anchor_y;
    assert!((after_anchor_value - anchor_value).abs() < 1e-9);
    assert!((after.1 - after.0 - 10.0).abs() < 1e-9);

    viewport.pan_value(10.0);
    let bounded = viewport.value_window(-10.0, 10.0);
    assert!(bounded.0 >= -10.0 && bounded.1 <= 10.0);
    assert!((bounded.1 - bounded.0 - 10.0).abs() < 1e-9);
}

#[test]
fn visible_samples_only_return_real_points_inside_window() {
    let history = VecDeque::from([
        sample(0, 0.0),
        sample(10, 2.0),
        sample(20, 9.0),
        sample(30, 1.0),
        sample(40, 4.0),
    ]);
    let window = TimeWindow {
        start_us: 10,
        end_us: 30,
    };
    let visible = visible_samples(&history, window, 2);

    assert!(!visible.is_empty());
    assert!(visible.len() <= 2 * 4);
    assert!(visible.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    assert!(visible.iter().all(|&(time_us, value)| {
        (10..=30).contains(&time_us)
            && history
                .iter()
                .any(|point| point.time_us == time_us && point.value == value)
    }));
}

#[test]
fn playback_readout_reports_sample_time_and_marks_gaps() {
    let points = [(0, 1.0), (10, 2.0), (40, 3.0)];
    assert_eq!(
        playback_value_at(&points, 0, Some(10), "rpm"),
        "1 rpm @ 0 µs"
    );
    assert_eq!(
        playback_value_at(&points, 15, Some(10), "rpm"),
        "2 rpm @ 10 µs"
    );
    assert_eq!(
        playback_value_at(&points, 25, Some(10), "rpm"),
        "缺测 · 末次 2 rpm @ 10 µs"
    );
    assert_eq!(playback_value_at(&points, 45, Some(10), "rpm"), "缺测");
    assert_eq!(playback_value_at(&points, 5, None, ""), "1 @ 0 µs");
    assert_eq!(playback_value_at(&points, 25, None, "rpm"), "2 rpm @ 10 µs");
}

#[test]
fn playback_period_inference_requires_stable_intervals() {
    assert_eq!(
        playback_period_us(&[(0, 0.0), (10, 0.0), (20, 0.0), (30, 0.0)]),
        Some(10)
    );
    assert_eq!(
        playback_period_us(&[
            (0, 0.0),
            (10, 0.0),
            (20, 0.0),
            (1020, 0.0),
            (1030, 0.0),
            (1040, 0.0),
        ]),
        Some(10)
    );
    assert_eq!(
        playback_period_us(&[(0, 0.0), (0, 1.0), (10, 0.0), (20, 0.0), (30, 0.0)]),
        Some(10)
    );
    assert_eq!(playback_period_us(&[(0, 0.0), (10, 0.0)]), None);
    assert_eq!(
        playback_period_us(&[(0, 0.0), (10, 0.0), (1000, 0.0)]),
        None
    );
    assert_eq!(
        playback_period_us(&[(0, 0.0), (10, 0.0), (27, 0.0), (60, 0.0), (130, 0.0)]),
        None
    );
}

#[test]
fn playback_readout_marks_obvious_pause_gaps_without_extrapolation() {
    let points = [
        (0, 1.0),
        (10, 2.0),
        (20, 3.0),
        (1020, 4.0),
        (1030, 5.0),
        (1040, 6.0),
    ];
    let period = playback_period_us(&points);
    assert_eq!(period, Some(10));
    assert_eq!(
        playback_value_at(&points, 20, period, "rpm"),
        "3 rpm @ 20 µs"
    );
    assert_eq!(
        playback_value_at(&points, 25, period, "rpm"),
        "3 rpm @ 20 µs"
    );
    assert_eq!(
        playback_value_at(&points, 31, period, "rpm"),
        "缺测 · 末次 3 rpm @ 20 µs"
    );
    assert_eq!(
        playback_value_at(&points, 500, period, "rpm"),
        "缺测 · 末次 3 rpm @ 20 µs"
    );
    assert_eq!(
        playback_value_at(&points, 1020, period, "rpm"),
        "4 rpm @ 1020 µs"
    );
    assert_eq!(playback_value_at(&points, 1041, period, "rpm"), "缺测");
    assert_eq!(
        playback_value_at(&points, 500, None, "rpm"),
        "3 rpm @ 20 µs"
    );
}

#[test]
fn playback_track_readout_uses_recorded_unit() {
    let track = Playback {
        path: PathBuf::new(),
        id: "xcp:rpm".to_owned(),
        unit: "rev/min".to_owned(),
        points: vec![
            (0, 1.0),
            (10, 2.0),
            (20, 3.0),
            (1020, 4.0),
            (1030, 5.0),
            (1040, 6.0),
        ],
    };
    assert_eq!(
        playback_track_readout(&track, Some(500), [Some(1020), Some(25)]),
        "xcp:rpm    指针 500 µs  缺测 · 末次 3 rev/min @ 20 µs    A 4 rev/min @ 1020 µs    B 3 rev/min @ 20 µs"
    );

    let unknown_period = Playback {
        path: PathBuf::new(),
        id: "xcp:rpm".to_owned(),
        unit: "V".to_owned(),
        points: vec![(0, 1.0), (10, 2.0), (1000, 3.0)],
    };
    assert_eq!(
        playback_track_readout(&unknown_period, Some(500), [None, None]),
        "xcp:rpm    指针 500 µs  2 V @ 10 µs    A —    B —"
    );
}

#[test]
fn playback_dual_cursor_marks_missing_values_and_preserves_order() {
    let track = Playback {
        path: PathBuf::new(),
        id: "xcp:rpm".to_owned(),
        unit: " rev/min ".to_owned(),
        points: vec![
            (0, 1.0),
            (10, 2.0),
            (20, 3.0),
            (1020, 4.0),
            (1030, 5.0),
            (1040, 6.0),
        ],
    };
    assert_eq!(
        playback_track_readout(&track, Some(500), [Some(500), Some(1040)]),
        "xcp:rpm    指针 500 µs  缺测 · 末次 3 rev/min @ 20 µs    A 缺测 · 末次 3 rev/min @ 20 µs    B 6 rev/min @ 1040 µs"
    );
    assert_eq!(
        playback_track_readout(&track, Some(1040), [Some(1030), Some(500)]),
        "xcp:rpm    指针 1040 µs  6 rev/min @ 1040 µs    A 5 rev/min @ 1030 µs    B 缺测 · 末次 3 rev/min @ 20 µs"
    );
    assert_eq!(
        playback_track_readout(&track, Some(1041), [Some(1041), None]),
        "xcp:rpm    指针 1041 µs  缺测    A 缺测    B —"
    );
    assert_eq!(
        playback_track_readout(&track, None, [None, Some(1041)]),
        "xcp:rpm    指针 —  —    A —    B 缺测"
    );

    let delayed = Playback {
        path: PathBuf::new(),
        id: "can:late".to_owned(),
        unit: "V".to_owned(),
        points: vec![(100, 1.0), (110, 2.0), (120, 3.0), (130, 4.0)],
    };
    assert_eq!(
        playback_track_readout(&delayed, Some(50), [Some(50), Some(120)]),
        "can:late    指针 50 µs  缺测    A 缺测    B 3 V @ 120 µs"
    );

    let empty = Playback {
        path: PathBuf::new(),
        id: "xcp:empty".to_owned(),
        unit: "V".to_owned(),
        points: Vec::new(),
    };
    assert_eq!(
        playback_track_readout(&empty, Some(0), [Some(0), Some(10)]),
        "xcp:empty    指针 0 µs  缺测    A 缺测    B 缺测"
    );
}

#[test]
fn playback_domain_covers_every_track() {
    let first = [(0, -2.0), (10, 4.0)];
    let second = [(0, 100.0), (10, 200.0)];
    let domain = combined_points_domain([first.as_slice(), second.as_slice()]);
    assert_eq!(domain, padded_domain(-2.0, 200.0));
}

#[test]
fn hover_rows_preserve_all_selected_signals_in_order() {
    let mut data = Workbench::new(NonZeroUsize::new(64).unwrap());
    ingest(&mut data, "second", 5, 2.0);
    ingest(&mut data, "missing-target", 10, 9.0);
    ingest(&mut data, "first", 10, 1.0);
    let mut selected = vec![
        "second".to_owned(),
        "missing".to_owned(),
        "first".to_owned(),
    ];
    for index in 0..20 {
        let id = format!("extra-{index}");
        ingest(&mut data, &id, 10, index as f64);
        selected.push(id);
    }
    let metas = vec![SignalMeta::default(); selected.len()];

    let rows = build_hover_rows(&data, &selected, &metas, 15);
    assert_eq!(rows.len(), selected.len());
    assert_eq!(
        rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        selected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(rows[0].sample, Some(sample(5, 2.0)));
    assert_eq!(rows[1].sample, None);
    assert_eq!(rows[2].sample, Some(sample(10, 1.0)));
    assert_eq!(rows.last().map(|row| row.id.as_str()), Some("extra-19"));
}

#[test]
fn hover_marks_samples_beyond_declared_period_as_missing() {
    let mut data = Workbench::new(NonZeroUsize::new(8).unwrap());
    ingest(&mut data, "rpm", 10, 1_200.0);
    let selected = vec!["rpm".to_owned(), "absent".to_owned()];
    let metas = vec![
        SignalMeta {
            unit: "rpm".into(),
            period_us: 5,
        },
        SignalMeta::default(),
    ];

    let rows = build_hover_rows(&data, &selected, &metas, 20);
    assert_eq!(rows[0].sample, Some(sample(10, 1_200.0)));
    assert!(rows[0].stale);
    assert_eq!(rows[1].sample, None);
    assert!(!rows[1].stale);
}

#[test]
fn shared_axis_warning_reports_unit_and_range_conflicts() {
    assert!(
        shared_axis_warning(&["mV".into(), "MV".into()], &[])
            .is_some_and(|warning| warning.contains("单位不同"))
    );
    assert_eq!(
        shared_axis_warning(
            &["rpm".into(), "rpm".into()],
            &[Some((-1.0, 1.0)), Some((-2.0, 2.0))]
        ),
        None
    );
    assert!(
        shared_axis_warning(
            &["rpm".into(), "km/h".into()],
            &[Some((-1.0, 1.0)), Some((-2.0, 2.0))]
        )
        .unwrap()
        .contains("单位不同")
    );
    assert!(
        shared_axis_warning(
            &["rpm".into(), "rpm".into()],
            &[Some((0.0, 1.0)), Some((0.0, 5_000.0))]
        )
        .unwrap()
        .contains("量程")
    );
}

#[test]
fn shared_axis_warning_handles_empty_case_missing_and_precedence() {
    assert_eq!(shared_axis_warning(&[], &[]), None);
    assert_eq!(
        shared_axis_warning(&["rpm".into()], &[Some((-5.0, 5.0))]),
        None
    );
    assert_eq!(
        shared_axis_warning(&[" rpm ".into(), "RPM".into()], &[Some((0.0, 1.0)), None]),
        None
    );
    assert_eq!(shared_axis_warning(&["".into(), "  ".into()], &[]), None);
    assert!(
        shared_axis_warning(
            &["rpm".into(), " ".into()],
            &[Some((0.0, 1.0)), Some((0.0, 2.0))]
        )
        .unwrap()
        .contains("未声明单位")
    );

    let warning = shared_axis_warning(
        &["rpm".into(), "km/h".into(), "".into()],
        &[Some((0.0, 1.0)), Some((0.0, 1_000.5)), Some((0.0, 2.0))],
    )
    .unwrap();
    assert!(warning.contains("单位不同"));
    assert!(!warning.contains("量程"));
    assert!(!warning.contains("未声明单位"));
}

#[test]
fn shared_axis_warning_uses_strict_ratio_and_ignores_degenerate_ranges() {
    assert_eq!(
        shared_axis_warning(
            &["rpm".into(), "rpm".into()],
            &[Some((0.0, 1.0)), Some((1_000.0, 0.0))]
        ),
        None
    );
    assert!(
        shared_axis_warning(
            &["rpm".into(), "rpm".into()],
            &[Some((0.0, 1.0)), Some((0.0, 1_000.5))]
        )
        .unwrap()
        .contains("量程差异超过 1000×")
    );
    assert_eq!(
        shared_axis_warning(
            &["rpm".into(), "rpm".into(), "rpm".into(), "rpm".into()],
            &[
                Some((0.0, 1.0)),
                Some((5.0, 5.0)),
                Some((0.0, f64::INFINITY)),
                Some((f64::NAN, 1.0)),
            ]
        ),
        None
    );
}

#[test]
fn shared_axis_domain_ignores_empty_and_non_finite_series() {
    let empty: [&[(u64, f64)]; 0] = [];
    assert_eq!(combined_points_domain(empty), (-1.0, 1.0));

    let empty_series: &[(u64, f64)] = &[];
    assert_eq!(combined_points_domain([empty_series]), (-1.0, 1.0));

    let non_finite: [(u64, f64); 2] = [(0, f64::NAN), (10, f64::INFINITY)];
    assert_eq!(combined_points_domain([non_finite.as_slice()]), (-1.0, 1.0));

    let constant: [(u64, f64); 2] = [(0, 5.0), (10, 5.0)];
    assert_eq!(
        combined_points_domain([constant.as_slice()]),
        padded_domain(5.0, 5.0)
    );

    let valid: [(u64, f64); 2] = [(0, -2.0), (10, 4.0)];
    assert_eq!(
        combined_points_domain([empty_series, valid.as_slice()]),
        padded_domain(-2.0, 4.0)
    );
}

#[test]
fn plot_fraction_maps_only_inside_plot_area() {
    let bounds = Bounds::new(point(px(0.), px(0.)), size(px(200.), px(120.)));
    let plot = plot_bounds(bounds);
    assert_eq!(plot.left(), px(PLOT_LEFT));
    assert_eq!(plot.right(), px(200. - PLOT_RIGHT));
    assert_eq!(plot.top(), px(PLOT_TOP));
    assert_eq!(plot.bottom(), px(120. - PLOT_BOTTOM));

    let (x, y) = plot_fraction(plot, plot.center()).unwrap();
    assert!((x - 0.5).abs() < 1e-6);
    assert!((y - 0.5).abs() < 1e-6);
    assert!(plot_fraction(plot, bounds.origin).is_none());
}

#[test]
fn visible_markers_filter_window_and_sort_by_time_then_number() {
    let markers = [
        ChartMarker {
            id: 3,
            number: 3,
            kind: MarkerKind::Success,
            time_us: 50,
        },
        ChartMarker {
            id: 1,
            number: 1,
            kind: MarkerKind::Success,
            time_us: 10,
        },
        ChartMarker {
            id: 2,
            number: 2,
            kind: MarkerKind::Success,
            time_us: 20,
        },
        ChartMarker {
            id: 4,
            number: 4,
            kind: MarkerKind::Success,
            time_us: 100,
        },
        ChartMarker {
            id: 0,
            number: 0,
            kind: MarkerKind::Success,
            time_us: 50,
        },
    ];
    let window = TimeWindow {
        start_us: 10,
        end_us: 50,
    };
    assert_eq!(
        visible_markers(&markers, window),
        vec![
            ChartMarker {
                id: 1,
                number: 1,
                kind: MarkerKind::Success,
                time_us: 10
            },
            ChartMarker {
                id: 2,
                number: 2,
                kind: MarkerKind::Success,
                time_us: 20
            },
            ChartMarker {
                id: 0,
                number: 0,
                kind: MarkerKind::Success,
                time_us: 50
            },
            ChartMarker {
                id: 3,
                number: 3,
                kind: MarkerKind::Success,
                time_us: 50
            },
        ]
    );
}

#[test]
fn marker_hover_picks_nearest_visible_marker_within_threshold() {
    let markers = [
        ChartMarker {
            id: 2,
            number: 2,
            kind: MarkerKind::Success,
            time_us: 0,
        },
        ChartMarker {
            id: 1,
            number: 1,
            kind: MarkerKind::Success,
            time_us: 500,
        },
        ChartMarker {
            id: 3,
            number: 3,
            kind: MarkerKind::Success,
            time_us: 700,
        },
        ChartMarker {
            id: 4,
            number: 4,
            kind: MarkerKind::Success,
            time_us: 900,
        },
    ];
    let window = TimeWindow {
        start_us: 0,
        end_us: 1000,
    };
    assert_eq!(
        marker_at_hover(&markers, window, Some(0.507)).map(|marker| marker.number),
        Some(1)
    );
    assert_eq!(
        marker_at_hover(&markers, window, Some(0.51)).map(|marker| marker.number),
        Some(1)
    );
    assert_eq!(marker_at_hover(&markers, window, Some(0.55)), None);
    assert_eq!(marker_at_hover(&markers, window, None), None);

    let zoomed = TimeWindow {
        start_us: 600,
        end_us: 1000,
    };
    assert_eq!(
        marker_at_hover(&markers, zoomed, Some(0.25)).map(|marker| marker.number),
        Some(3)
    );
    assert_eq!(marker_at_hover(&markers, zoomed, Some(0.0)), None);
}

#[test]
fn marker_hover_breaks_ties_by_number() {
    let markers = [
        ChartMarker {
            id: 9,
            number: 9,
            kind: MarkerKind::Success,
            time_us: 500,
        },
        ChartMarker {
            id: 4,
            number: 4,
            kind: MarkerKind::Success,
            time_us: 500,
        },
    ];
    let window = TimeWindow {
        start_us: 0,
        end_us: 1000,
    };
    assert_eq!(
        marker_at_hover(&markers, window, Some(0.5)).map(|marker| marker.number),
        Some(4)
    );
}

#[test]
fn marker_navigation_follows_time_order_and_preserves_cursors() {
    let markers = [
        ChartMarker {
            id: 3,
            number: 3,
            kind: MarkerKind::Success,
            time_us: 50,
        },
        ChartMarker {
            id: 1,
            number: 1,
            kind: MarkerKind::Success,
            time_us: 10,
        },
        ChartMarker {
            id: 2,
            number: 2,
            kind: MarkerKind::Success,
            time_us: 20,
        },
        ChartMarker {
            id: 0,
            number: 0,
            kind: MarkerKind::Success,
            time_us: 50,
        },
    ];
    let first = ChartMarker {
        id: 1,
        number: 1,
        kind: MarkerKind::Success,
        time_us: 10,
    };
    let second = ChartMarker {
        id: 2,
        number: 2,
        kind: MarkerKind::Success,
        time_us: 20,
    };
    let third = ChartMarker {
        id: 0,
        number: 0,
        kind: MarkerKind::Success,
        time_us: 50,
    };
    let last = ChartMarker {
        id: 3,
        number: 3,
        kind: MarkerKind::Success,
        time_us: 50,
    };
    assert_eq!(
        adjacent_marker(&markers, None, MarkerDirection::Next),
        Some(first)
    );
    assert_eq!(
        adjacent_marker(&markers, None, MarkerDirection::Previous),
        Some(last)
    );
    assert_eq!(
        adjacent_marker(&markers, Some(first), MarkerDirection::Previous),
        None
    );
    assert_eq!(
        adjacent_marker(&markers, Some(last), MarkerDirection::Next),
        None
    );
    assert_eq!(
        adjacent_marker(&markers, Some(third), MarkerDirection::Previous),
        Some(second)
    );
    assert_eq!(
        adjacent_marker(&markers, Some(third), MarkerDirection::Next),
        Some(last)
    );

    let mut interaction = CurveInteraction::default();
    interaction.viewport.zoom_time(4.0, 0.5);
    interaction.cursors = [Some(15), Some(40)];
    interaction.armed_cursor = Some(1);
    interaction.hover_source = Some(2);
    interaction.hover_fraction = Some(0.75);
    interaction.preview_marker = Some(ChartMarker {
        id: 99,
        number: 99,
        kind: MarkerKind::Success,
        time_us: 999,
    });

    assert_eq!(
        interaction.jump_marker(&markers, MarkerDirection::Next, Some((0, 100))),
        Some(first)
    );
    assert_eq!(interaction.preview_marker, Some(first));
    assert_eq!(interaction.hover_source, None);
    assert_eq!(interaction.hover_fraction, None);
    assert_eq!(interaction.cursors, [Some(15), Some(40)]);
    assert_eq!(interaction.armed_cursor, Some(1));
    assert_eq!(interaction.viewport.time_zoom, 4.0);
    let window = interaction.viewport.time_window(0, 100);
    assert!(window.start_us <= first.time_us && first.time_us <= window.end_us);

    assert_eq!(
        interaction.jump_marker(&markers, MarkerDirection::Next, None),
        Some(second)
    );
    assert_eq!(
        interaction.jump_marker(&markers, MarkerDirection::Next, None),
        Some(third)
    );
    assert_eq!(
        interaction.jump_marker(&markers, MarkerDirection::Next, None),
        Some(last)
    );
    assert_eq!(
        interaction.jump_marker(&markers, MarkerDirection::Next, None),
        None
    );
    assert_eq!(interaction.preview_marker, Some(last));
    assert_eq!(
        interaction.jump_marker(&markers, MarkerDirection::Previous, None),
        Some(third)
    );
    assert!(interaction.clear_preview_marker());
    assert_eq!(interaction.preview_marker, None);
    assert!(!interaction.clear_preview_marker());
    assert_eq!(interaction.cursors, [Some(15), Some(40)]);
    assert_eq!(interaction.armed_cursor, Some(1));
}

#[test]
fn marker_focus_keeps_zoom_and_clamps_time_window() {
    let mut viewport = Viewport::default();
    viewport.zoom_time(4.0, 0.5);
    viewport.focus_time(0, 1_000, 250);
    assert_eq!(
        viewport.time_window(0, 1_000),
        TimeWindow {
            start_us: 125,
            end_us: 375,
        }
    );
    viewport.focus_time(0, 1_000, 0);
    assert_eq!(
        viewport.time_window(0, 1_000),
        TimeWindow {
            start_us: 0,
            end_us: 250,
        }
    );
    viewport.focus_time(0, 1_000, 2_000);
    assert_eq!(
        viewport.time_window(0, 1_000),
        TimeWindow {
            start_us: 750,
            end_us: 1_000,
        }
    );
    assert_eq!(viewport.time_zoom, 4.0);
    viewport.focus_time(100, 100, 123);
    assert_eq!(viewport.time_center, 0.5);
}

#[test]
fn marker_preview_reads_timeline_at_marker_time() {
    let mut data = Workbench::new(NonZeroUsize::new(16).unwrap());
    ingest(&mut data, "rpm", 10, 1_000.0);
    ingest(&mut data, "rpm", 30, 1_300.0);
    ingest(&mut data, "temp", 20, 25.0);
    let selected = vec!["rpm".to_owned(), "temp".to_owned()];
    let metas = vec![
        SignalMeta {
            unit: "rev/min".into(),
            period_us: 5,
        },
        SignalMeta {
            unit: "°C".into(),
            period_us: 5,
        },
    ];
    let markers = [
        ChartMarker {
            id: 1,
            number: 1,
            kind: MarkerKind::Success,
            time_us: 20,
        },
        ChartMarker {
            id: 2,
            number: 2,
            kind: MarkerKind::Success,
            time_us: 30,
        },
    ];
    let mut interaction = CurveInteraction {
        cursors: [Some(10), Some(30)],
        ..Default::default()
    };

    assert_eq!(
        interaction.jump_marker(&markers, MarkerDirection::Next, Some((0, 40))),
        Some(markers[0])
    );
    let rows = build_hover_rows(
        &data,
        &selected,
        &metas,
        interaction.preview_marker.expect("预览标记").time_us,
    );
    assert_eq!(rows[0].sample, Some(sample(10, 1_000.0)));
    assert!(rows[0].stale);
    assert!(hover_value(&rows[0]).contains("缺测"));
    assert_eq!(rows[1].sample, Some(sample(20, 25.0)));
    assert!(!rows[1].stale);

    assert_eq!(
        interaction.jump_marker(&markers, MarkerDirection::Next, None),
        Some(markers[1])
    );
    let rows = build_hover_rows(&data, &selected, &metas, markers[1].time_us);
    assert_eq!(rows[0].sample, Some(sample(30, 1_300.0)));
    assert!(!rows[0].stale);
    assert_eq!(rows[1].sample, Some(sample(20, 25.0)));
    assert!(rows[1].stale);
    assert!(hover_value(&rows[1]).contains("缺测"));

    data.set_preview_paused(true);
    ingest(&mut data, "rpm", 40, 1_400.0);
    let paused = build_hover_rows(&data, &selected, &metas, 45);
    assert_eq!(paused[0].sample, Some(sample(30, 1_300.0)));
    assert!(paused[0].stale);
    data.set_preview_paused(false);
    let resumed = build_hover_rows(&data, &selected, &metas, 45);
    assert_eq!(resumed[0].sample, Some(sample(40, 1_400.0)));
    assert_eq!(interaction.cursors, [Some(10), Some(30)]);
}

#[test]
fn marker_detail_text_includes_number_time_and_detail() {
    let detail = MarkerDetail {
        label: "#7".into(),
        time_us: 123,
        detail: " 通道 xcp:rpm · 写回成功 ".into(),
    };
    assert_eq!(detail.text(), "事件 #7 · 123 µs · 通道 xcp:rpm · 写回成功");
    let empty = MarkerDetail {
        label: "失败".into(),
        time_us: 0,
        detail: "   ".into(),
    };
    assert_eq!(empty.text(), "事件 失败 · 0 µs");
}
