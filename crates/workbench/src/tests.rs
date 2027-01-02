mod numeric_boundaries;
mod page_recovery;

use super::*;

#[test]
fn session_tracks_daq_and_terminal_events() {
    let mut w = Workbench::new(NonZeroUsize::MIN);
    assert_eq!(w.status(), &Status::Waiting);
    w.apply(Event::DaqReceived);
    assert_eq!(w.status(), &Status::Live);
    w.apply(Event::Value("rpm".into(), point(1)));
    w.apply(Event::Value("rpm".into(), point(0)));
    w.apply(Event::End);
    w.apply(Event::DaqReceived);
    assert_eq!(w.status(), &Status::Ended);
    assert_eq!(w.counts(), (1, 1));
    let mut w = Workbench::new(NonZeroUsize::MIN);
    w.apply(Event::Failed("offline".into()));
    w.apply(Event::End);
    assert_eq!(w.status(), &Status::Failed("offline".into()));
}

#[test]
fn raw_values_keep_integer_precision_and_fractional_samples() {
    assert_eq!(Raw::Can(i64::MAX).to_string(), "9223372036854775807");
    assert_eq!(Raw::Daq(-1.25).to_string(), "-1.25");
}

fn point(time_us: u64) -> Point {
    Point {
        time_us,
        raw: Raw::Can(-12),
        value: 2.5,
    }
}

#[test]
fn mixing_daq_and_can_selections_preserves_history() {
    let mut w = Workbench::new(NonZeroUsize::MIN);
    assert!(!w.toggle("missing"));
    for id in ["can:100:rpm", "xcp:rpm"] {
        w.apply(Event::Value(id.into(), point(1)));
        assert!(w.toggle(id));
    }
    assert_eq!(w.selected(), ["can:100:rpm", "xcp:rpm"]);
    assert!(!w.toggle("can:100:rpm"));
    assert_eq!(w.selected(), ["xcp:rpm"]);
    w.remove("xcp:rpm");
    assert!(w.selected().is_empty());
    assert!(w.toggle("xcp:rpm"));
    w.clear();
    assert!(w.selected().is_empty());
    assert_eq!(w.curve("can:100:rpm").unwrap().len(), 1);
}

#[test]
fn curve_keeps_last_two_in_order() {
    let mut w = Workbench::new(NonZeroUsize::new(2).unwrap());
    assert!(w.curve("a").is_none());
    for t in [2, 3, 4] {
        assert!(w.push("a", point(t)));
    }
    assert!(!w.push("a", point(1)));
    assert_eq!(w.curve("a").unwrap(), &[point(3), point(4)]);
}

#[test]
fn visible_rows_keep_identity_and_latest_value() {
    let mut w = Workbench::new(NonZeroUsize::MIN);
    assert!(!w.push("", point(0)));
    assert!(!w.push(
        "invalid",
        Point {
            value: f64::NAN,
            ..point(0)
        }
    ));
    assert_eq!(w.table().row_count(), 0);
    for i in 0..10_000 {
        assert!(w.push(&format!("can:{i}"), point(10_000 - i)));
    }
    assert!(w.push("can:0", point(10_001)));
    let t = w.table();
    assert_eq!(t.row_count(), 10_000);
    assert_eq!(t.row(0), Some(("can:0", point(10_001))));
    assert_eq!(t.row(9999), Some(("can:9999", point(1))));
    assert_eq!(t.row(10_000), None);
}

#[test]
fn preview_pause_freezes_views_while_accepting_counts() {
    let mut w = Workbench::new(NonZeroUsize::new(8).unwrap());
    w.apply(Event::Value("a".into(), point(1)));
    assert!(w.toggle("a"));
    w.set_preview_paused(true);
    assert!(w.preview_paused());
    w.set_preview_paused(true);
    w.apply(Event::Value("a".into(), point(2)));
    w.apply(Event::Value("b".into(), point(3)));
    w.apply(Event::DaqReceived);
    w.apply(Event::Value("a".into(), point(0)));
    assert_eq!(w.counts(), (1, 1));
    assert_eq!(w.table().row_count(), 1);
    assert_eq!(w.table().row(0), Some(("a", point(1))));
    assert_eq!(w.curve("a").unwrap(), &[point(1)]);
    assert!(w.curve("b").is_none());
    w.set_preview_paused(false);
    assert!(!w.preview_paused());
    assert_eq!(w.table().row_count(), 2);
    assert_eq!(w.table().row(0), Some(("a", point(2))));
    assert_eq!(w.table().row(1), Some(("b", point(3))));
    assert_eq!(w.curve("a").unwrap(), &[point(1), point(2)]);
    assert_eq!(w.curve("b").unwrap(), &[point(3)]);
}

#[test]
fn table_key_tracks_visible_structure_without_scanning_samples() {
    let mut w = Workbench::new(NonZeroUsize::MIN);
    w.apply(Event::Value("A/a".into(), point(1)));
    let key = w.table_key();
    w.apply(Event::Value("A/a".into(), point(2)));
    assert_eq!(key, w.table_key());
    w.set_preview_paused(true);
    w.apply(Event::Value("B/b".into(), point(2)));
    assert_eq!(key, w.table_key());
    w.set_preview_paused(false);
    let both = w.table_key();
    assert_ne!(both, key);
    w.reset_source("A/");
    w.apply(Event::Value("A/c".into(), point(3)));
    assert_ne!(both, w.table_key());
    let reset = w.table_key();
    w.reset_stream();
    w.apply(Event::Value("A/a".into(), point(1)));
    w.apply(Event::Value("B/b".into(), point(1)));
    assert_ne!(reset, w.table_key());
}

#[test]
fn reset_stream_clears_preview_freeze() {
    let mut w = Workbench::new(NonZeroUsize::MIN);
    w.apply(Event::Value("a".into(), point(1)));
    w.set_preview_paused(true);
    assert!(w.preview_paused());
    w.reset_stream();
    assert!(!w.preview_paused());
    assert_eq!(w.table().row_count(), 0);
    assert!(w.curve("a").is_none());
    w.apply(Event::Value("a".into(), point(5)));
    assert_eq!(w.table().row(0), Some(("a", point(5))));
    assert_eq!(w.curve("a").unwrap(), &[point(5)]);
}

#[test]
fn hiding_chart_is_display_only_and_keeps_window_capture_history() {
    let mut w = Workbench::new(NonZeroUsize::new(4).unwrap());
    w.apply(Event::Value("rpm".into(), point(1)));
    assert!(w.toggle("rpm"));
    assert!(!w.chart_hidden());

    assert!(w.set_chart_hidden(true));
    assert!(w.chart_hidden());
    assert!(!w.set_chart_hidden(true));
    assert_eq!(w.selected(), ["rpm"]);

    w.apply(Event::Value("rpm".into(), point(2)));
    w.apply(Event::DaqReceived);
    assert_eq!(w.status(), &Status::Live);
    assert_eq!(w.counts(), (1, 0));
    assert_eq!(w.selected(), ["rpm"]);
    assert_eq!(w.history("rpm").map(VecDeque::len), Some(2));
    assert_eq!(w.curve("rpm").map(VecDeque::len), Some(2));

    assert!(w.set_chart_hidden(false));
    assert!(!w.chart_hidden());
    assert_eq!(w.selected(), ["rpm"]);
    assert_eq!(w.history("rpm").map(VecDeque::len), Some(2));
}

#[test]
fn reset_source_clears_only_a_or_b_rows_and_rebuilds_index() {
    let mut w = Workbench::new(8.try_into().unwrap());
    for id in ["A/rpm", "B/rpm", "can:rpm"] {
        w.apply(Event::Value(id.into(), point(1)));
    }
    w.apply(Event::DaqReceived);
    w.apply(Event::Value("A/rpm".into(), point(0)));
    w.restore_pages_with_shared(
        vec![
            (
                "甲".into(),
                vec!["A/rpm".into(), "A/未采样".into(), "B/rpm".into()],
            ),
            ("乙".into(), vec!["A/未采样".into(), "can:rpm".into()]),
        ],
        vec![
            vec!["A/rpm".into(), "A/未采样".into()],
            vec!["A/未采样".into()],
        ],
        0,
    )
    .unwrap();

    for prefix in ["", "A", "can:", "C/"] {
        w.reset_source(prefix);
    }
    assert_eq!(w.table().row_count(), 3);

    w.reset_source("A/");

    assert_eq!(w.table().row_count(), 2);
    assert_eq!(w.table().row(0), Some(("B/rpm", point(1))));
    assert_eq!(w.table().row(1), Some(("can:rpm", point(1))));
    assert!(w.curve("A/rpm").is_none());
    assert!(w.curve("A/未采样").is_none());
    assert_eq!(w.curve("B/rpm").unwrap(), &[point(1)]);
    assert_eq!(w.counts(), (1, 1));
    assert_eq!(w.selected(), ["A/rpm", "A/未采样", "B/rpm"]);
    assert_eq!(w.shared_members(), ["A/rpm", "A/未采样"]);
    assert_eq!(w.page_names().collect::<Vec<_>>(), ["甲", "乙"]);

    assert!(w.push("B/rpm", point(2)));
    assert!(w.push("A/rpm", point(3)));
    assert_eq!(w.curve("B/rpm").unwrap(), &[point(1), point(2)]);
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(3)]);
    assert_eq!(w.table().row(0), Some(("B/rpm", point(2))));
    assert_eq!(w.table().row(2), Some(("A/rpm", point(3))));
}

#[test]
fn reset_source_cleans_paused_snapshot_and_live_history() {
    let mut w = Workbench::new(8.try_into().unwrap());
    w.apply(Event::Value("A/rpm".into(), point(1)));
    w.apply(Event::Value("B/rpm".into(), point(1)));
    w.apply(Event::Value("can:rpm".into(), point(1)));
    assert!(w.toggle("A/rpm"));
    assert!(w.toggle("B/rpm"));
    assert!(w.toggle_shared("A/rpm"));
    w.set_preview_paused(true);
    w.apply(Event::Value("A/rpm".into(), point(2)));
    w.apply(Event::Value("B/rpm".into(), point(2)));
    w.apply(Event::DaqReceived);

    w.reset_source("B/");

    assert!(w.preview_paused());
    assert_eq!(w.table().row_count(), 2);
    assert_eq!(w.table().row(0), Some(("A/rpm", point(1))));
    assert_eq!(w.table().row(1), Some(("can:rpm", point(1))));
    assert!(w.curve("B/rpm").is_none());
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(1)]);
    assert_eq!(w.curve("can:rpm").unwrap(), &[point(1)]);
    assert_eq!(w.counts(), (1, 0));
    assert_eq!(w.selected(), ["A/rpm", "B/rpm"]);
    assert_eq!(w.shared_members(), ["A/rpm"]);

    w.set_preview_paused(false);
    assert_eq!(w.table().row_count(), 2);
    assert_eq!(w.table().row(0), Some(("A/rpm", point(2))));
    assert_eq!(w.table().row(1), Some(("can:rpm", point(1))));
    assert!(w.curve("B/rpm").is_none());
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(1), point(2)]);
}

#[test]
fn last_reference_release_keeps_tail_and_reselect_resumes() {
    let mut w = Workbench::new(8.try_into().unwrap());
    for t in 1..=3 {
        assert!(w.push("rpm", point(t)));
    }
    assert_eq!(w.curve("rpm").unwrap(), &[point(1), point(2), point(3)]);
    assert!(w.toggle("rpm"));
    assert!(w.toggle_shared("rpm"));
    assert!(w.push("rpm", point(4)));
    assert!(w.add_page("第二页"));
    assert!(w.toggle("rpm"));
    assert!(w.push("rpm", point(5)));
    assert_eq!(w.curve("rpm").unwrap().len(), 5);

    assert!(w.show_page(0));
    assert!(!w.toggle("rpm"));
    assert!(w.shared_members().is_empty());
    assert!(w.push("rpm", point(6)));
    assert_eq!(w.curve("rpm").unwrap().len(), 6);

    assert!(w.show_page(1));
    w.remove("rpm");
    assert!(w.selected().is_empty());
    assert_eq!(w.curve("rpm").unwrap(), &[point(6)]);
    assert_eq!(w.table().row(0), Some(("rpm", point(6))));
    assert!(w.push("rpm", point(7)));
    assert!(!w.push("rpm", point(5)));
    assert_eq!(w.curve("rpm").unwrap(), &[point(7)]);
    assert_eq!(w.table().row(0), Some(("rpm", point(7))));

    assert!(w.toggle("rpm"));
    assert!(w.push("rpm", point(8)));
    assert!(w.push("rpm", point(9)));
    assert_eq!(w.curve("rpm").unwrap(), &[point(7), point(8), point(9)]);
    assert_eq!(w.table().row(0), Some(("rpm", point(9))));

    w.clear();
    assert_eq!(w.curve("rpm").unwrap(), &[point(9)]);
    assert!(w.push("rpm", point(10)));
    assert_eq!(w.curve("rpm").unwrap(), &[point(10)]);
}

#[test]
fn preview_pause_and_reset_preserve_released_history_state() {
    let mut w = Workbench::new(8.try_into().unwrap());
    for t in 1..=3 {
        assert!(w.push("A/rpm", point(t)));
    }
    assert!(w.toggle("A/rpm"));
    w.set_preview_paused(true);
    assert!(w.push("A/rpm", point(4)));
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(1), point(2), point(3)]);

    w.remove("A/rpm");
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(3)]);
    assert!(w.push("A/rpm", point(5)));
    w.set_preview_paused(false);
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(5)]);
    assert_eq!(w.table().row(0), Some(("A/rpm", point(5))));

    w.set_preview_paused(true);
    assert!(w.push("A/rpm", point(6)));
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(5)]);
    w.reset_stream();
    assert!(!w.preview_paused());
    assert_eq!(w.table().row_count(), 0);
    assert!(w.curve("A/rpm").is_none());
    assert!(w.push("A/rpm", point(7)));
    assert!(w.push("A/rpm", point(8)));
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(8)]);
    assert!(w.selected().is_empty());

    assert!(w.toggle("A/rpm"));
    assert!(w.push("A/rpm", point(9)));
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(8), point(9)]);
    w.reset_stream();
    assert_eq!(w.selected(), ["A/rpm"]);
    assert!(w.push("A/rpm", point(10)));
    assert!(w.push("A/rpm", point(11)));
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(10), point(11)]);

    w.reset_source("A/");
    assert_eq!(w.table().row_count(), 0);
    assert!(w.push("A/rpm", point(12)));
    assert!(w.push("A/rpm", point(13)));
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(12), point(13)]);

    w.remove("A/rpm");
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(13)]);
    w.reset_source("A/");
    assert_eq!(w.table().row_count(), 0);
    assert!(w.push("A/rpm", point(14)));
    assert!(w.push("A/rpm", point(15)));
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(15)]);
    assert!(w.selected().is_empty());
}

#[test]
fn begin_stream_keeps_history_for_continuous_times_and_resets_on_origin_restart() {
    let mut w = Workbench::new(8.try_into().unwrap());
    assert!(w.push("A/rpm", point(0)));
    assert!(w.push("A/rpm", point(10)));
    assert!(w.toggle("A/rpm"));

    w.begin_stream("A/");
    assert!(w.push("A/rpm", point(20)));
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(0), point(10), point(20)]);
    assert_eq!(w.curve_breaks("A/rpm"), Some(&[2_usize][..]));
    assert_eq!(w.selected(), ["A/rpm"]);

    w.begin_stream("A/");
    assert!(w.push("A/rpm", point(5)));
    assert_eq!(w.curve("A/rpm").unwrap(), &[point(5)]);
    assert!(
        w.curve_breaks("A/rpm")
            .is_some_and(|breaks| breaks.is_empty())
    );
}

#[test]
fn stream_break_indexes_follow_ring_buffer_trimming() {
    let mut w = Workbench::new(NonZeroUsize::new(4).unwrap());
    for time in [0, 10] {
        assert!(w.push("rpm", point(time)));
    }
    w.begin_stream("");
    for time in [20, 30, 40] {
        assert!(w.push("rpm", point(time)));
    }
    assert_eq!(
        w.curve("rpm")
            .unwrap()
            .iter()
            .map(|point| point.time_us)
            .collect::<Vec<_>>(),
        [10, 20, 30, 40]
    );
    assert_eq!(w.curve_breaks("rpm"), Some(&[1_usize][..]));
}

#[test]
fn begin_stream_resets_session_state_without_dropping_history() {
    let mut w = Workbench::new(NonZeroUsize::new(4).unwrap());
    w.apply(Event::Value("rpm".into(), point(1)));
    w.apply(Event::DaqReceived);
    w.set_preview_paused(true);

    w.begin_stream("");
    assert_eq!(w.status(), &Status::Waiting);
    assert_eq!(w.counts(), (0, 0));
    assert!(!w.preview_paused());
    assert_eq!(w.curve("rpm").unwrap(), &[point(1)]);
    assert!(
        w.curve_breaks("rpm")
            .is_some_and(|breaks| breaks.is_empty())
    );

    w.apply(Event::Value("rpm".into(), point(2)));
    assert_eq!(w.curve("rpm").unwrap(), &[point(1), point(2)]);
    assert_eq!(w.curve_breaks("rpm"), Some(&[1_usize][..]));
}
