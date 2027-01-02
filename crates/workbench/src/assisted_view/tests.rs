use super::*;
use crate::{Event, Point, Raw};
use std::num::NonZeroUsize;

fn workbench(capacity: usize) -> Workbench {
    Workbench::new(NonZeroUsize::new(capacity).expect("容量"))
}

fn seed(data: &mut Workbench, id: &str, time_us: u64, value: f64) {
    data.apply(Event::Value(
        id.to_owned(),
        Point {
            time_us,
            raw: Raw::Can(value as i64),
            value,
        },
    ));
}

fn bounds() -> CursorBounds {
    CursorBounds::new(0, 1_000).expect("范围")
}

#[test]
fn snapshot_keeps_order_metadata_and_group_boundaries() {
    let mut data = workbench(8);
    seed(&mut data, "can:rpm", 10, 1_000.0);
    seed(&mut data, "xcp:rpm", 20, 1_010.0);
    assert!(data.toggle("can:rpm"));
    assert!(data.toggle("xcp:rpm"));
    assert!(data.toggle_shared("can:rpm"));
    data.set_page_calibrations("A", vec!["cal_kp".into()])
        .expect("A");
    data.set_page_calibrations("B", vec!["cal_mode".into()])
        .expect("B");
    assert!(data.create_page_group("动力"));
    data.set_page_group_members("动力", &["xcp:rpm".to_owned(), "can:rpm".to_owned()])
        .expect("成员");
    assert!(data.add_page("巡航"));
    assert!(data.show_page(0));
    data.view = WorkspaceView::Mixed;
    assert!(data.set_chart_hidden(true));
    data.set_preview_paused(true);

    let snapshot = AssistedViewSnapshot::capture(&data, [Some(100), Some(50)]);

    assert_eq!(snapshot.schema_version, SNAPSHOT_SCHEMA_VERSION);
    assert_eq!(snapshot.view, WorkspaceView::Mixed);
    assert_eq!(snapshot.active_page, 0);
    assert_eq!(snapshot.pages.len(), 2);
    assert!(snapshot.chart_hidden);
    assert!(snapshot.preview_paused);
    assert_eq!(snapshot.cursors, [Some(100), Some(50)]);
    assert_eq!(snapshot.pages[0].name, "工况 1");
    assert_eq!(snapshot.pages[0].selected, ["xcp:rpm", "can:rpm"]);
    assert_eq!(snapshot.pages[0].shared, ["can:rpm"]);
    assert_eq!(snapshot.pages[0].calibrations_a, ["cal_kp"]);
    assert_eq!(snapshot.pages[0].calibrations_b, ["cal_mode"]);
    assert_eq!(
        snapshot.pages[0].groups,
        vec![
            AssistedGroupSnapshot {
                name: "动力".into(),
                members: vec!["xcp:rpm".into(), "can:rpm".into()],
                collapsed: false,
            },
            AssistedGroupSnapshot {
                name: String::new(),
                members: Vec::new(),
                collapsed: false,
            },
        ]
    );
    assert_eq!(snapshot.pages[1].name, "巡航");
    assert!(snapshot.pages[1].selected.is_empty());
    assert!(!format!("{snapshot:?}").contains("1000.0"));
}

#[test]
fn ingest_changes_readout_but_not_approval_snapshot() {
    let mut data = workbench(8);
    seed(&mut data, "can:rpm", 10, 100.0);
    assert!(data.toggle("can:rpm"));
    let cursors = [Some(10), Some(20)];
    let approved = AssistedViewSnapshot::capture(&data, cursors);

    seed(&mut data, "can:rpm", 20, 125.0);

    assert_eq!(AssistedViewSnapshot::capture(&data, cursors), approved);
    let readout = read_assisted_view(&data, cursors);
    assert_eq!(readout.snapshot, approved);
    assert_eq!(readout.cursor_readout.rows[0].a.unwrap().value, 100.0);
    assert_eq!(readout.cursor_readout.rows[0].b.unwrap().value, 125.0);
    assert_eq!(readout.cursor_readout.rows[0].delta, Some(25.0));
}

#[test]
fn cursor_readout_preserves_order_signed_delta_and_missing_values() {
    let mut data = workbench(8);
    for (id, time_us, value) in [
        ("a", 10, 1.0),
        ("a", 100, 3.0),
        ("b", 50, 4.0),
        ("b", 150, 9.0),
    ] {
        seed(&mut data, id, time_us, value);
    }

    let readout = cursor_readout(&data, &["a", "b", "missing"], [Some(100), Some(50)]);

    assert_eq!(readout.time_delta_us, Some(-50));
    assert_eq!(readout.rows.len(), 3);
    assert_eq!(readout.rows[0].id, "a");
    assert_eq!(readout.rows[0].a.map(|sample| sample.value), Some(3.0));
    assert_eq!(readout.rows[0].b.map(|sample| sample.value), Some(1.0));
    assert_eq!(readout.rows[0].delta, Some(-2.0));
    assert_eq!(readout.rows[1].delta, Some(0.0));
    assert_eq!(readout.rows[2].a, None);
    assert_eq!(readout.rows[2].b, None);
    assert_eq!(readout.rows[2].delta, None);

    let no_extrapolation = cursor_readout(&data, &["a"], [Some(0), Some(10)]);
    assert_eq!(no_extrapolation.time_delta_us, Some(10));
    assert_eq!(no_extrapolation.rows[0].a, None);
    assert_eq!(
        no_extrapolation.rows[0].b.map(|sample| sample.time_us),
        Some(10)
    );
    assert_eq!(no_extrapolation.rows[0].delta, None);
}

#[test]
fn cursor_bounds_require_nonempty_ordered_range() {
    assert!(CursorBounds::new(10, 10).is_err());
    assert!(CursorBounds::new(20, 10).is_err());
    let bounds = CursorBounds::new(10, 20).expect("范围");
    assert!(bounds.contains(10));
    assert!(bounds.contains(15));
    assert!(bounds.contains(20));
    assert!(!bounds.contains(9));
    assert!(!bounds.contains(21));
}

#[test]
fn action_requires_matching_snapshot_and_leaves_state_unchanged_on_error() {
    let mut data = workbench(8);
    seed(&mut data, "can:rpm", 10, 100.0);
    assert!(data.toggle("can:rpm"));
    assert!(data.add_page("巡航"));
    let mut cursors = [Some(20), Some(10)];
    let approved = AssistedViewSnapshot::capture(&data, cursors);
    assert!(data.set_chart_hidden(true));
    let before = AssistedViewSnapshot::capture(&data, cursors);

    let error = apply_view_action(
        &mut data,
        &mut cursors,
        &approved,
        &AssistedViewAction::ShowPage { index: 0 },
        bounds(),
    )
    .expect_err("陈旧审批");

    assert_eq!(error.kind, ViewErrorKind::Stale);
    assert_eq!(error.code(), "MCP_STOP");
    assert_eq!(AssistedViewSnapshot::capture(&data, cursors), before);
}

#[test]
fn restricted_actions_change_only_approved_view_state() {
    let mut data = workbench(8);
    seed(&mut data, "can:rpm", 10, 100.0);
    seed(&mut data, "xcp:rpm", 20, 101.0);
    assert!(data.toggle("can:rpm"));
    let mut cursors = [None, None];

    let approved = AssistedViewSnapshot::capture(&data, cursors);
    let change = apply_view_action(
        &mut data,
        &mut cursors,
        &approved,
        &AssistedViewAction::AddPage {
            name: "巡航".into(),
        },
        bounds(),
    )
    .expect("新页");
    assert!(change.changed);
    assert_eq!(change.snapshot.active_page, 1);

    let approved = change.snapshot;
    let change = apply_view_action(
        &mut data,
        &mut cursors,
        &approved,
        &AssistedViewAction::ShowPage { index: 0 },
        bounds(),
    )
    .expect("切换");
    assert!(change.changed);

    let approved = change.snapshot;
    let change = apply_view_action(
        &mut data,
        &mut cursors,
        &approved,
        &AssistedViewAction::ToggleCoaxis {
            id: "can:rpm".into(),
        },
        bounds(),
    )
    .expect("共轴");
    assert_eq!(change.snapshot.pages[0].shared, ["can:rpm"]);

    let approved = change.snapshot;
    let change = apply_view_action(
        &mut data,
        &mut cursors,
        &approved,
        &AssistedViewAction::SetCursors {
            a_us: Some(20),
            b_us: Some(10),
        },
        bounds(),
    )
    .expect("游标");
    assert_eq!(cursors, [Some(20), Some(10)]);
    assert_eq!(change.snapshot.cursors, [Some(20), Some(10)]);

    let approved = change.snapshot;
    let change = apply_view_action(
        &mut data,
        &mut cursors,
        &approved,
        &AssistedViewAction::SetPreviewPaused { paused: true },
        bounds(),
    )
    .expect("暂停");
    assert!(change.snapshot.preview_paused);

    let approved = change.snapshot;
    let change = apply_view_action(
        &mut data,
        &mut cursors,
        &approved,
        &AssistedViewAction::ClearCursors,
        bounds(),
    )
    .expect("清游标");
    assert_eq!(cursors, [None, None]);
    assert_eq!(change.snapshot.cursors, [None, None]);
}

#[test]
fn invalid_names_bounds_and_targets_never_partially_mutate() {
    let mut data = workbench(8);
    seed(&mut data, "can:rpm", 10, 100.0);
    assert!(data.toggle("can:rpm"));
    let mut cursors = [Some(10), Some(20)];
    let approved = AssistedViewSnapshot::capture(&data, cursors);
    let before = approved.clone();

    for action in [
        AssistedViewAction::AddPage {
            name: " 巡航 ".into(),
        },
        AssistedViewAction::AddPage {
            name: "x".repeat(MAX_NAME_CHARS + 1),
        },
        AssistedViewAction::AddPage {
            name: "巡航\n".into(),
        },
        AssistedViewAction::RemoveSignal {
            id: "missing".into(),
        },
        AssistedViewAction::ToggleCoaxis {
            id: "missing".into(),
        },
        AssistedViewAction::ToggleSignal {
            id: "x".repeat(MAX_SIGNAL_ID_CHARS + 1),
        },
        AssistedViewAction::SetCursors {
            a_us: Some(1_001),
            b_us: Some(10),
        },
        AssistedViewAction::ClosePage,
    ] {
        let error = apply_view_action(&mut data, &mut cursors, &approved, &action, bounds());
        let error = error.expect_err("应拒绝");
        assert_ne!(error.kind, ViewErrorKind::Stale);
        assert_eq!(error.code(), "MCP_ARGUMENT");
        assert_eq!(AssistedViewSnapshot::capture(&data, cursors), before);
        assert_eq!(cursors, approved.cursors);
    }
}

#[test]
fn close_last_page_and_invalid_range_are_rejected_without_changes() {
    let mut data = workbench(8);
    let mut cursors = [None, None];
    let approved = AssistedViewSnapshot::capture(&data, cursors);

    let close = apply_view_action(
        &mut data,
        &mut cursors,
        &approved,
        &AssistedViewAction::ClosePage,
        bounds(),
    )
    .expect_err("最后页");
    assert_eq!(close.kind, ViewErrorKind::Unsupported);
    assert!(CursorBounds::new(5, 5).is_err());
    assert_eq!(AssistedViewSnapshot::capture(&data, cursors), approved);
    assert_eq!(cursors, [None, None]);
}

#[test]
fn approved_page_readout_rejects_hidden_duplicate_and_stale_members() {
    let mut w = workbench(3);
    for id in ["x", "y"] {
        seed(&mut w, id, 1, 1.0);
    }
    assert!(w.toggle("x"));
    let c = [None, None];
    let snap = AssistedViewSnapshot::capture(&w, c);
    let read = |data: &Workbench, ids: &[String]| {
        snap.approved_readout(data, c, ids, [0, 1], Some((0, 1)))
    };
    assert!(read(&w, &["x".into()]).is_ok());
    assert_eq!(
        read(&w, &["x".into(), "x".into()]).unwrap_err().kind,
        ViewErrorKind::Invalid
    );
    assert_eq!(
        read(&w, &["y".into()]).unwrap_err().kind,
        ViewErrorKind::NotFound
    );
    assert!(w.add_page("next"));
    assert_eq!(
        read(&w, &["x".into()]).unwrap_err().kind,
        ViewErrorKind::Stale
    );
}

#[test]
fn approval_rejects_out_of_bounds_page_before_dispatch() {
    let mut w = workbench(3);
    let snap = AssistedViewSnapshot::capture(&w, [None, None]);
    for action in [
        AssistedViewAction::MovePage { index: 1 },
        AssistedViewAction::ShowPage { index: 1 },
    ] {
        assert_eq!(
            validate_action(&snap, &action, None).unwrap_err().kind,
            ViewErrorKind::OutOfBounds
        );
    }
    let close = AssistedViewAction::ClosePage;
    assert_eq!(
        validate_action(&snap, &close, None).unwrap_err().kind,
        ViewErrorKind::Unsupported
    );
    assert!(
        validate_action(
            &snap,
            &AssistedViewAction::AddPage {
                name: "页".repeat(MAX_NAME_CHARS)
            },
            None
        )
        .is_ok()
    );
    assert!(w.add_page("next"));
    assert!(
        validate_action(
            &AssistedViewSnapshot::capture(&w, [None, None]),
            &close,
            None
        )
        .is_ok()
    );
}
