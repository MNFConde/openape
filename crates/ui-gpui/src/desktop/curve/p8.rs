use super::{
    CurveInteraction, SHARED_SOURCE, SignalMeta, TimeWindow, Viewport, build_hover_rows,
    hover_value, padded_domain, partition_shared_entries, prepare_shared_axis, segment_ranges,
    selected_time_range, visible_samples, visible_samples_segmented, visible_slice,
};
use openape_workbench::{Event, Point as SamplePoint, Raw, Workbench};
use std::collections::VecDeque;
use std::num::NonZeroUsize;

fn sample(time_us: u64, value: f64) -> SamplePoint {
    SamplePoint {
        time_us,
        raw: Raw::Can(value as i64),
        value,
    }
}

fn ingest(data: &mut Workbench, id: &str, time_us: u64, value: f64) {
    data.apply(Event::Value(id.to_owned(), sample(time_us, value)));
}

fn live_model(capacity: usize) -> Workbench {
    Workbench::new(NonZeroUsize::new(capacity).expect("非零历史容量"))
}

#[test]
fn hidden_chart_releases_interaction_without_stopping_history() {
    let mut data = live_model(8);
    for (time, value) in [(0, 1_000.0), (10, 1_100.0), (20, 1_200.0)] {
        ingest(&mut data, "rpm", time, value);
    }
    assert!(data.toggle("rpm"));
    assert!(data.toggle_shared("rpm"));

    let mut interaction = CurveInteraction::default();
    let window = TimeWindow {
        start_us: 0,
        end_us: 20,
    };
    interaction.zoom(2.0, Some((0.25, 0.5)), false, 0);
    interaction.pointer_down(0, None, 0.5, 0.5, window);
    interaction.armed_cursor = Some(0);
    interaction.cursors = [Some(10), Some(20)];
    assert_ne!(interaction, CurveInteraction::default());

    interaction.reset();
    assert_eq!(interaction, CurveInteraction::default());
    assert_eq!(interaction.hover_for(0), None);

    let before = data
        .curve("rpm")
        .expect("曲线")
        .iter()
        .copied()
        .collect::<Vec<_>>();
    assert!(data.set_chart_hidden(true));
    assert!(data.chart_hidden());
    assert!(!data.set_chart_hidden(true));
    assert_eq!(data.selected(), ["rpm"]);
    assert_eq!(data.shared_members(), ["rpm"]);

    ingest(&mut data, "rpm", 30, 1_300.0);
    let after = data
        .curve("rpm")
        .expect("曲线")
        .iter()
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(&after[..before.len()], before.as_slice());
    assert_eq!(after.last().copied(), Some(sample(30, 1_300.0)));
    assert_eq!(selected_time_range(&data, data.selected()), Some((0, 30)));
    assert!(data.set_chart_hidden(false));
    assert!(!data.chart_hidden());
    let visible = visible_samples(
        data.curve("rpm").expect("曲线"),
        TimeWindow {
            start_us: 0,
            end_us: 30,
        },
        64,
    );
    assert_eq!(visible.first().copied(), Some((0, 1_000.0)));
    assert_eq!(visible.last().copied(), Some((30, 1_300.0)));
}

#[test]
fn shared_entries_follow_selected_order_and_ignore_unselected_members() {
    let selected = vec!["c".to_owned(), "a".to_owned(), "b".to_owned()];
    let shared = vec!["b".to_owned(), "ghost".to_owned(), "a".to_owned()];

    let (shared_entries, independent_entries) = partition_shared_entries(&selected, &shared);
    assert_eq!(
        shared_entries,
        vec![(1_usize, "a".to_owned()), (2_usize, "b".to_owned())]
    );
    assert_eq!(independent_entries, vec![(0_usize, "c".to_owned())]);

    let (shared_entries, independent_entries) = partition_shared_entries(&selected, &[]);
    assert!(shared_entries.is_empty());
    assert_eq!(independent_entries.len(), 3);

    let (shared_entries, independent_entries) =
        partition_shared_entries(&selected, &["ghost".to_owned()]);
    assert!(shared_entries.is_empty());
    assert_eq!(independent_entries.len(), 3);
}

fn shared_axis_fixture() -> Workbench {
    let mut data = live_model(64);
    for (time, value) in [(0, 0.0), (10, 10.0), (20, 20.0), (30, 30.0)] {
        ingest(&mut data, "a", time, value);
    }
    for (time, value) in [(0, 1_000.0), (10, 1_010.0), (20, 1_020.0), (30, 1_030.0)] {
        ingest(&mut data, "b", time, value);
    }
    for (time, value) in [(0, -100.0), (10, 100.0), (20, -100.0), (30, 100.0)] {
        ingest(&mut data, "c", time, value);
    }
    ingest(&mut data, "unselected", 0, -1_000_000.0);
    ingest(&mut data, "unselected", 100, 1_000_000.0);
    for id in ["c", "a", "b"] {
        assert!(data.toggle(id));
    }
    assert!(data.toggle_shared("a"));
    assert!(data.toggle_shared("b"));
    data
}

#[test]
fn shared_axis_domain_warning_and_zoom_only_use_shared_selected_series() {
    let mut data = shared_axis_fixture();
    assert_eq!(selected_time_range(&data, data.selected()), Some((0, 30)));
    let metas = vec![
        SignalMeta {
            unit: "V".into(),
            period_us: 10,
        },
        SignalMeta {
            unit: "rpm".into(),
            period_us: 10,
        },
        SignalMeta {
            unit: "rpm".into(),
            period_us: 10,
        },
    ];
    let mut viewport = Viewport::default();
    viewport.zoom_time(2.0, 0.5);
    let window = viewport.time_window(0, 30);
    assert_eq!(
        window,
        TimeWindow {
            start_us: 8,
            end_us: 23,
        }
    );

    let (shared_entries, independent_entries) =
        partition_shared_entries(data.selected(), data.shared_members());
    assert_eq!(
        shared_entries,
        vec![(1_usize, "a".to_owned()), (2_usize, "b".to_owned())]
    );
    assert_eq!(independent_entries, vec![(0_usize, "c".to_owned())]);

    let shared = prepare_shared_axis(&shared_entries, &metas, &data, window, 32).expect("共轴");
    assert_eq!(
        shared.legend,
        vec![("a".to_owned(), 1, 4), ("b".to_owned(), 2, 4),]
    );
    assert_eq!(shared.series.len(), 2);
    assert_eq!(shared.series[0].color_index, 1);
    assert_eq!(shared.series[1].color_index, 2);
    assert_eq!(shared.series[0].points, vec![(10, 10.0), (20, 20.0)]);
    assert_eq!(shared.series[1].points, vec![(10, 1_010.0), (20, 1_020.0)]);
    let domain = padded_domain(10.0, 1_020.0);
    assert_eq!(shared.series[0].domain, domain);
    assert_eq!(shared.series[1].domain, domain);
    assert_eq!(shared.note, None);

    assert!(!data.toggle_shared("b"));
    let (shared_entries, independent_entries) =
        partition_shared_entries(data.selected(), data.shared_members());
    assert_eq!(shared_entries, vec![(1_usize, "a".to_owned())]);
    assert_eq!(
        independent_entries,
        vec![(0_usize, "c".to_owned()), (2_usize, "b".to_owned())]
    );
    let shared = prepare_shared_axis(&shared_entries, &metas, &data, window, 32).expect("共轴");
    assert_eq!(shared.series.len(), 1);
    assert_eq!(shared.series[0].domain, padded_domain(10.0, 20.0));

    assert!(data.toggle_shared("c"));
    let (shared_entries, _) = partition_shared_entries(data.selected(), data.shared_members());
    assert_eq!(
        shared_entries,
        vec![(0_usize, "c".to_owned()), (1_usize, "a".to_owned())]
    );
    let shared = prepare_shared_axis(&shared_entries, &metas, &data, window, 32).expect("共轴");
    assert_eq!(
        shared.legend,
        vec![("c".to_owned(), 0, 4), ("a".to_owned(), 1, 4)]
    );
    assert_eq!(shared.series[0].domain, padded_domain(-100.0, 100.0));
    assert!(
        shared
            .note
            .as_deref()
            .is_some_and(|note| note.contains("单位不同"))
    );

    assert!(!data.toggle_shared("c"));
    assert!(!data.toggle_shared("a"));
    let (shared_entries, independent_entries) =
        partition_shared_entries(data.selected(), data.shared_members());
    assert!(shared_entries.is_empty());
    assert_eq!(independent_entries.len(), 3);
    assert!(prepare_shared_axis(&shared_entries, &metas, &data, window, 32).is_none());

    let gap = TimeWindow {
        start_us: 31,
        end_us: 40,
    };
    assert!(visible_samples(data.curve("a").expect("曲线"), gap, 32).is_empty());
    let entries = vec![(1_usize, "a".to_owned()), (2_usize, "b".to_owned())];
    let shared = prepare_shared_axis(&entries, &metas, &data, gap, 32).expect("共轴");
    assert_eq!(shared.series[0].domain, (-1.0, 1.0));
    assert!(shared.series.iter().all(|series| series.points.is_empty()));

    let missing = vec![(0_usize, "missing".to_owned())];
    let shared =
        prepare_shared_axis(&missing, &[SignalMeta::default()], &data, window, 32).expect("共轴");
    assert_eq!(shared.legend, vec![("missing".to_owned(), 0, 0)]);
    assert_eq!(shared.series[0].domain, (-1.0, 1.0));
    assert!(shared.series[0].points.is_empty());
}

#[test]
fn zoom_pan_reset_and_hover_time_stay_aligned() {
    let mut viewport = Viewport::default();
    let full = viewport.time_window(0, 1_000_000);
    assert_eq!(
        full,
        TimeWindow {
            start_us: 0,
            end_us: 1_000_000,
        }
    );

    viewport.zoom_time(4.0, 0.25);
    let zoomed = viewport.time_window(0, 1_000_000);
    assert_eq!(zoomed.span_us(), 250_000);
    for fraction in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let hover_time = zoomed.time_at(fraction);
        assert!(hover_time >= zoomed.start_us && hover_time <= zoomed.end_us);
        assert!((zoomed.fraction_of(hover_time) - fraction).abs() <= 1.0 / zoomed.span_us() as f64);
    }

    viewport.pan_time(0.25);
    let panned = viewport.time_window(0, 1_000_000);
    assert_eq!(panned.span_us(), 250_000);
    assert_eq!(panned.start_us, 125_000);
    assert_eq!(panned.end_us, 375_000);
    viewport.pan_time(10.0);
    assert_eq!(
        viewport.time_window(0, 1_000_000),
        TimeWindow {
            start_us: 0,
            end_us: 250_000,
        }
    );
    viewport.pan_time(-10.0);
    assert_eq!(
        viewport.time_window(0, 1_000_000),
        TimeWindow {
            start_us: 750_000,
            end_us: 1_000_000,
        }
    );

    viewport.reset();
    assert_eq!(viewport, Viewport::default());
    assert_eq!(viewport.time_window(0, 1_000_000), full);

    let mut interaction = CurveInteraction::default();
    interaction.zoom(4.0, Some((0.25, 0.5)), false, SHARED_SOURCE);
    let window = interaction.viewport.time_window(0, 1_000_000);
    for fraction in [0.0, 0.25, 0.5, 0.75, 1.0] {
        interaction.zoom(1.0, Some((fraction, 0.5)), false, SHARED_SOURCE);
        let hover = f64::from(interaction.hover_for(SHARED_SOURCE).expect("悬停"));
        let hover_time = interaction
            .viewport
            .time_window(0, 1_000_000)
            .time_at(hover);
        assert_eq!(hover_time, window.time_at(fraction));
    }

    let before_value = interaction.viewport.value_window(0.0, 100.0);
    interaction.zoom(2.0, Some((0.75, 0.25)), true, SHARED_SOURCE);
    assert_eq!(interaction.viewport.time_window(0, 1_000_000), window,);
    assert_eq!(interaction.hover_for(SHARED_SOURCE), Some(0.75));
    let after_value = interaction.viewport.value_window(0.0, 100.0);
    let before_anchor = before_value.1 - (before_value.1 - before_value.0) * 0.25;
    let after_anchor = after_value.1 - (after_value.1 - after_value.0) * 0.25;
    assert!((after_anchor - before_anchor).abs() < 1e-9);
    assert!((after_value.1 - after_value.0 - 50.0).abs() < 1e-9);

    interaction.zoom(1.0, None, false, SHARED_SOURCE);
    assert_eq!(interaction.hover_for(SHARED_SOURCE), None);
}

fn preview_fixture() -> Workbench {
    let mut data = live_model(64);
    for (time, value) in [(0, 1_000.0), (10, 1_100.0), (30, 1_300.0), (50, 1_500.0)] {
        ingest(&mut data, "rpm", time, value);
    }
    for (time, value) in [(10, 20.0), (20, 21.0), (40, 23.0)] {
        ingest(&mut data, "temp", time, value);
    }
    for (time, value) in [(0, 0.0), (40, 1.0), (60, 1.0)] {
        ingest(&mut data, "flags", time, value);
    }
    for id in ["rpm", "temp", "flags"] {
        assert!(data.toggle(id));
    }
    data
}

fn preview_metas() -> Vec<SignalMeta> {
    vec![
        SignalMeta {
            unit: "rev/min".into(),
            period_us: 10,
        },
        SignalMeta {
            unit: "°C".into(),
            period_us: 10,
        },
        SignalMeta {
            unit: "state".into(),
            period_us: 0,
        },
    ]
}

#[test]
fn hover_preview_tracks_zoom_order_missing_samples_and_preview_pause() {
    let mut data = preview_fixture();
    let metas = preview_metas();
    let selected = data.selected().to_vec();
    assert_eq!(selected, ["rpm", "temp", "flags"]);
    assert_eq!(selected_time_range(&data, &selected), Some((0, 60)));

    let mut interaction = CurveInteraction::default();
    interaction.zoom(2.0, Some((0.5, 0.5)), false, SHARED_SOURCE);
    let window = interaction.viewport.time_window(0, 60);
    assert_eq!(
        window,
        TimeWindow {
            start_us: 15,
            end_us: 45,
        }
    );
    let hover_time = window.time_at(f64::from(
        interaction.hover_for(SHARED_SOURCE).expect("悬停"),
    ));
    assert_eq!(hover_time, 30);

    let rows = build_hover_rows(&data, &selected, &metas, hover_time);
    assert_eq!(
        rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["rpm", "temp", "flags"]
    );
    assert_eq!(rows[0].sample, Some(sample(30, 1_300.0)));
    assert!(!rows[0].stale);
    assert_eq!(rows[1].sample, Some(sample(20, 21.0)));
    assert!(!rows[1].stale);
    assert_eq!(rows[2].sample, Some(sample(0, 0.0)));
    assert!(!rows[2].stale);
    assert!(hover_value(&rows[1]).contains("21"));
    assert!(hover_value(&rows[1]).contains("@ 20 µs"));
    assert!(!hover_value(&rows[1]).contains("缺测"));

    let rows = build_hover_rows(&data, &selected, &metas, 25);
    assert_eq!(rows[0].sample, Some(sample(10, 1_100.0)));
    assert!(rows[0].stale);
    assert!(hover_value(&rows[0]).contains("缺测"));
    assert!(hover_value(&rows[0]).contains("@ 10 µs"));
    assert_eq!(rows[1].sample, Some(sample(20, 21.0)));
    assert!(!rows[1].stale);

    let rows = build_hover_rows(&data, &selected, &metas, 5);
    assert_eq!(rows[0].sample, Some(sample(0, 1_000.0)));
    assert_eq!(rows[1].sample, None);
    assert_eq!(hover_value(&rows[1]), "缺测");
    assert_eq!(rows[2].sample, Some(sample(0, 0.0)));

    let rows = build_hover_rows(&data, &selected, &metas, 61);
    assert_eq!(rows[0].sample, Some(sample(50, 1_500.0)));
    assert!(rows[0].stale);
    assert_eq!(rows[1].sample, Some(sample(40, 23.0)));
    assert!(rows[1].stale);
    assert_eq!(rows[2].sample, Some(sample(60, 1.0)));
    assert!(!rows[2].stale);

    let reordered = vec!["temp".to_owned(), "flags".to_owned(), "rpm".to_owned()];
    let reordered_metas = vec![metas[1].clone(), metas[2].clone(), metas[0].clone()];
    let rows = build_hover_rows(&data, &reordered, &reordered_metas, 30);
    assert_eq!(
        rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["temp", "flags", "rpm"]
    );
    assert_eq!(
        rows.iter().map(|row| row.color_index).collect::<Vec<_>>(),
        [0, 1, 2]
    );
    assert_eq!(rows[0].sample, Some(sample(20, 21.0)));
    assert_eq!(rows[1].sample, Some(sample(0, 0.0)));
    assert_eq!(rows[2].sample, Some(sample(30, 1_300.0)));

    let before = data
        .curve("rpm")
        .expect("曲线")
        .iter()
        .copied()
        .collect::<Vec<_>>();
    data.set_preview_paused(true);
    ingest(&mut data, "rpm", 58, 1_580.0);
    ingest(&mut data, "temp", 68, 24.5);
    assert_eq!(
        data.curve("rpm")
            .expect("暂停曲线")
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        before
    );
    assert!(
        visible_samples(
            data.curve("rpm").expect("暂停曲线"),
            TimeWindow {
                start_us: 0,
                end_us: 60,
            },
            64
        )
        .last()
        .is_some_and(|&(time_us, _)| time_us == 50)
    );

    let paused_rows = build_hover_rows(&data, &selected, &metas, 59);
    assert_eq!(paused_rows[0].sample, Some(sample(50, 1_500.0)));
    assert_eq!(paused_rows[1].sample, Some(sample(40, 23.0)));
    interaction.zoom(1.5, Some((0.75, 0.5)), false, SHARED_SOURCE);
    assert_eq!(
        data.curve("rpm")
            .expect("暂停曲线")
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        before
    );

    data.set_preview_paused(false);
    let after = data
        .curve("rpm")
        .expect("恢复曲线")
        .iter()
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(&after[..before.len()], before.as_slice());
    assert_eq!(after.last().copied(), Some(sample(58, 1_580.0)));
    assert!(
        visible_samples(
            data.curve("rpm").expect("恢复曲线"),
            TimeWindow {
                start_us: 0,
                end_us: 60,
            },
            64
        )
        .last()
        .is_some_and(|&(time_us, _)| time_us == 58)
    );
    let resumed_rows = build_hover_rows(&data, &selected, &metas, 69);
    assert_eq!(resumed_rows[0].sample, Some(sample(58, 1_580.0)));
    assert_eq!(resumed_rows[1].sample, Some(sample(68, 24.5)));
    assert_eq!(data.selected(), ["rpm", "temp", "flags"]);
}

#[test]
fn visible_window_downsampling_preserves_real_points_and_extrema() {
    let mut history = VecDeque::new();
    let mut flat = Vec::with_capacity(20_000);
    for index in 0..20_000 {
        let time_us = index as u64 * 10;
        let value = if index == 4_000 {
            1_000_000.0
        } else if index == 7_000 {
            5_000.0
        } else if index == 12_000 {
            -5_000.0
        } else if index == 19_999 {
            1_000_000.0
        } else {
            index as f64 * 0.001
        };
        flat.push((time_us, value));
        history.push_back(sample(time_us, value));
    }
    let window = TimeWindow {
        start_us: 50_000,
        end_us: 150_000,
    };
    let visible = visible_samples(&history, window, 32);

    assert!(!visible.is_empty());
    assert!(visible.len() <= 4 * 32);
    assert_eq!(visible.first().copied(), Some((50_000, 5.0)));
    assert_eq!(visible.last().copied(), Some((150_000, 15.0)));
    assert!(visible.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    assert!(visible.contains(&(70_000, 5_000.0)));
    assert!(visible.contains(&(120_000, -5_000.0)));
    assert!(visible.iter().all(|&(time_us, value)| {
        (50_000..=150_000).contains(&time_us) && (-5_000.0..=5_000.0).contains(&value)
    }));
    for &(time_us, value) in &visible {
        let index = (time_us / 10) as usize;
        assert_eq!(history[index], sample(time_us, value));
    }
    assert_eq!(visible, visible_slice(&flat, window, 32));

    assert!(
        visible_samples(
            &history,
            TimeWindow {
                start_us: 50_001,
                end_us: 50_009,
            },
            32,
        )
        .is_empty()
    );
    assert!(visible_samples(&history, window, 0).is_empty());
    assert!(visible_slice(&flat, window, 0).is_empty());
}

#[test]
fn visible_window_buckets_follow_viewport_span_not_sample_extent() {
    let mut history = VecDeque::new();
    let flat = [
        (0, 3.0),
        (10, 1.0),
        (20, 7.0),
        (30, 2.0),
        (40, 4.0),
        (50, 6.0),
    ];
    for &(time_us, value) in &flat {
        history.push_back(sample(time_us, value));
    }
    let window = TimeWindow {
        start_us: 0,
        end_us: 1_000,
    };
    let visible = visible_samples(&history, window, 8);

    assert_eq!(visible, vec![(0, 3.0), (10, 1.0), (20, 7.0), (50, 6.0)]);
    assert_eq!(visible, visible_slice(&flat, window, 8));
    assert!(visible.iter().all(|point| flat.contains(point)));
    assert!(visible.windows(2).all(|pair| pair[0].0 < pair[1].0));
}

#[test]
fn downsampling_preserves_shared_history_for_recording() {
    let mut data = live_model(4_096);
    for index in 0..2_000_u64 {
        ingest(&mut data, "rpm", index * 10, (index as f64).sin());
    }
    let before = data
        .history("rpm")
        .expect("共享历史")
        .iter()
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(before.len(), 2_000);

    let window = TimeWindow {
        start_us: 1_000,
        end_us: 2_000,
    };
    let visible = visible_samples(data.history("rpm").expect("共享历史"), window, 16);
    assert!(!visible.is_empty());
    assert!(visible.len() <= 16 * 4);
    assert!(
        visible
            .iter()
            .all(|&(time_us, _)| { (window.start_us..=window.end_us).contains(&time_us) })
    );

    let after = data
        .history("rpm")
        .expect("共享历史")
        .iter()
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(after, before);
    assert_eq!(data.table().row_count(), 1);
}

#[test]
fn visible_samples_handles_wrapped_ring_buffer_and_duplicate_timestamps() {
    let mut history = VecDeque::new();
    for index in 0..100_u64 {
        history.push_back(sample(index * 10, index as f64));
    }
    for _ in 0..50 {
        history.pop_front();
    }
    for index in 100..150_u64 {
        history.push_back(sample(index * 10, index as f64));
    }
    let window = TimeWindow {
        start_us: 600,
        end_us: 1_200,
    };
    let visible = visible_samples(&history, window, 32);
    assert_eq!(visible.first().copied(), Some((600, 60.0)));
    assert_eq!(visible.last().copied(), Some((1_200, 120.0)));
    assert!(visible.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    assert!(visible.iter().all(|&(time_us, value)| {
        (600..=1_200).contains(&time_us) && value == (time_us / 10) as f64
    }));

    let duplicates = VecDeque::from([
        sample(0, 1.0),
        sample(10, 2.0),
        sample(10, 5.0),
        sample(20, 3.0),
        sample(20, 3.0),
    ]);
    let visible = visible_samples(
        &duplicates,
        TimeWindow {
            start_us: 10,
            end_us: 20,
        },
        4,
    );
    assert!(!visible.is_empty());
    assert!(
        visible
            .iter()
            .all(|&(time_us, _)| time_us == 10 || time_us == 20)
    );
    assert!(visible.iter().all(|&(time_us, value)| {
        duplicates
            .iter()
            .any(|point| point.time_us == time_us && point.value == value)
    }));
}

#[test]
fn segmented_downsampling_keeps_break_boundaries_and_segment_extrema() {
    let mut history = VecDeque::new();
    for (time, value) in [
        (0, 3.0),
        (10, 1.0),
        (20, 5.0),
        (30, 2.0),
        (100, 4.0),
        (110, 9.0),
        (120, 0.0),
        (130, 6.0),
    ] {
        history.push_back(sample(time, value));
    }
    let window = TimeWindow {
        start_us: 0,
        end_us: 130,
    };

    let visible = visible_samples_segmented(&history, &[4], window, 1);
    assert_eq!(visible.breaks, vec![4]);
    assert_eq!(
        visible.points,
        vec![
            (0, 3.0),
            (10, 1.0),
            (20, 5.0),
            (30, 2.0),
            (100, 4.0),
            (110, 9.0),
            (120, 0.0),
            (130, 6.0),
        ]
    );
    assert!(visible.points.iter().all(|point| {
        history
            .iter()
            .any(|sample| sample.time_us == point.0 && sample.value == point.1)
    }));
    assert_eq!(
        segment_ranges(history.len(), &visible.breaks),
        vec![(0, 4), (4, 8)]
    );
}

#[test]
fn prepare_shared_axis_preserves_breaks_and_shared_history_after_restart() {
    let mut data = live_model(16);
    for (time, value) in [(0, 1.0), (10, 2.0)] {
        ingest(&mut data, "rpm", time, value);
    }
    assert!(data.toggle("rpm"));
    data.begin_stream("");
    for (time, value) in [(20, 3.0), (30, 4.0)] {
        ingest(&mut data, "rpm", time, value);
    }
    let before = data
        .history("rpm")
        .expect("共享历史")
        .iter()
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(before.len(), 4);

    let entries = vec![(0_usize, "rpm".to_owned())];
    let window = TimeWindow {
        start_us: 0,
        end_us: 30,
    };
    let shared =
        prepare_shared_axis(&entries, &[SignalMeta::default()], &data, window, 32).expect("共轴");
    assert_eq!(shared.series[0].breaks, vec![2]);
    assert_eq!(
        shared.series[0].points,
        vec![(0, 1.0), (10, 2.0), (20, 3.0), (30, 4.0)]
    );

    let after = data
        .history("rpm")
        .expect("共享历史")
        .iter()
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(after, before);
    assert_eq!(data.table().row_count(), 1);
}

#[test]
fn segment_ranges_ignore_empty_or_out_of_bounds_breaks() {
    assert_eq!(segment_ranges(0, &[0, 1]), Vec::<(usize, usize)>::new());
    assert_eq!(segment_ranges(5, &[]), vec![(0, 5)]);
    assert_eq!(segment_ranges(5, &[0, 2, 2, 5, 8]), vec![(0, 2), (2, 5)]);
}

#[test]
fn group_shared_axis_warns_for_case_sensitive_units_without_conversion() {
    let mut data = live_model(16);
    let ids = vec!["A/voltage".to_owned(), "B/voltage".to_owned()];
    data.restore_pages(vec![("电压".to_owned(), ids.clone())], 0)
        .expect("工况");
    assert!(data.create_page_group("对比"));
    data.set_page_group_members("对比", &ids).expect("分组成员");
    data.share_page_group("对比").expect("按组共轴");
    for (time, a, b) in [(0, 1.0, 1_000.0), (10, 2.0, 2_000.0)] {
        ingest(&mut data, &ids[0], time, a);
        ingest(&mut data, &ids[1], time, b);
    }
    let metas = vec![
        SignalMeta {
            unit: "mV".into(),
            period_us: 10,
        },
        SignalMeta {
            unit: "MV".into(),
            period_us: 10,
        },
    ];

    let (shared_entries, independent_entries) =
        partition_shared_entries(data.selected(), data.shared_members());
    assert_eq!(
        shared_entries,
        vec![(0_usize, ids[0].clone()), (1_usize, ids[1].clone())]
    );
    assert!(independent_entries.is_empty());

    let window = TimeWindow {
        start_us: 0,
        end_us: 10,
    };
    let shared = prepare_shared_axis(&shared_entries, &metas, &data, window, 32).expect("共轴");
    assert_eq!(shared.series.len(), 2);
    assert_eq!(shared.series[0].points, vec![(0, 1.0), (10, 2.0)]);
    assert_eq!(shared.series[1].points, vec![(0, 1_000.0), (10, 2_000.0)]);
    assert_eq!(shared.series[0].domain, shared.series[1].domain);
    assert_eq!(shared.series[0].domain, padded_domain(1.0, 2_000.0));
    assert!(
        shared
            .note
            .as_deref()
            .is_some_and(|note| note.contains("单位不同") && note.contains("mV / MV"))
    );

    assert!(data.split_page_group("对比").is_ok());
    assert!(data.shared_members().is_empty());
    let (shared_entries, _) = partition_shared_entries(data.selected(), data.shared_members());
    assert!(shared_entries.is_empty());
    assert!(prepare_shared_axis(&shared_entries, &metas, &data, window, 32).is_none());
}
