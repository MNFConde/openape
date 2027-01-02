use super::*;

fn book() -> Workbench {
    let mut w = Workbench::new(3.try_into().unwrap());
    for id in ["A/x", "B/y"] {
        w.apply(Event::Value(id.into(), point(1)));
        assert!(w.toggle(id));
    }
    w
}

#[test]
fn page_switch_and_undo_preserve_only_live_assignments() {
    let mut w = book();
    for (name, id) in [("left", "A/x"), ("right", "B/y")] {
        assert!(w.create_page_group(name));
        w.set_page_group_members(name, &[id.into()]).unwrap();
    }
    assert!(w.add_page("next"));
    assert!(w.show_page(0));
    let before = w.all_page_groups();
    let revision = w.page_group_revision();
    assert!(!w.rename_page_group("left", "  "));
    assert_eq!(w.page_group_revision(), revision);
    assert!(w.remove_page_group("left"));
    assert_eq!(w.page_group_collapsed("left"), None);
    assert_eq!(w.page_group_collapsed("right"), Some(false));
    assert_eq!(w.page_group_of("A/x"), Some(""));
    assert_eq!(w.page_group_of("B/y"), Some("right"));
    assert!(w.undo_page_edit());
    assert_eq!(w.all_page_groups(), before);
    assert!(w.transfer_signal("A/x", 1, true));
    assert!(w.show_page(1));
    assert_eq!(w.page_group_of("A/x"), Some(""));
    assert!(w.show_page(0));
    assert!(w.toggle("A/x"));
    assert_eq!(w.page_group_of("A/x"), Some(""));
}

#[test]
fn malformed_restores_leave_active_page_and_redo_intact() {
    let mut w = book();
    assert!(w.add_page("next"));
    assert!(w.undo_page_edit());
    let before = w.all_page_groups();
    let rev = w.page_group_revision();
    for name in ["", " bad", "bad "] {
        assert!(w.restore_pages(vec![(name.into(), vec![])], 0).is_err());
    }
    assert!(
        w.restore_pages_with_shared(
            vec![("new".into(), vec!["x".into()])],
            vec![vec!["x".into(), "x".into()]],
            0
        )
        .is_err()
    );
    for (ids, reason) in [(vec!["A/x", "A/x"], "成员顺序"), (vec!["A/x"], "缺少：B/y")] {
        let error = w
            .restore_page_groups(vec![vec![(
                "".into(),
                ids.into_iter().map(str::to_owned).collect(),
                false,
            )]])
            .unwrap_err();
        assert!(error.contains(reason), "{error}");
    }
    assert_eq!(w.all_page_groups(), before);
    assert_eq!(w.page_group_revision(), rev);
    assert_eq!(w.active_page(), 0);
    assert!(w.redo_page_edit());
    assert_eq!(w.active_page(), 1);
}

#[test]
fn channel_reset_isolates_frozen_breaks_pending_edges_and_counts() {
    let mut w = book();
    assert_eq!(w.table_key().0, 0);
    assert_eq!(w.signal_refs.get("A/x"), Some(&1));
    for id in ["A/x", "B/y"] {
        w.mark_stream_break(if id == "A/x" { "A/" } else { "B/" });
        w.apply(Event::Value(id.into(), point(1)));
        assert_eq!(w.curve_breaks(id).unwrap(), [1]);
    }
    w.apply(Event::Value("A/x".into(), point(1)));
    assert_eq!(w.counts(), (0, 0));
    w.set_preview_paused(true);
    w.mark_stream_break("");
    assert!(w.pending_breaks.contains("A/x"));
    w.reset_source("A/");
    assert_eq!(w.curve_breaks("B/y").unwrap(), [1]);
    assert!(!w.breaks.contains_key("A/x"));
    assert!(!w.pending_breaks.contains("A/x"));
    assert!(w.pending_breaks.contains("B/y"));
    assert!(w.breaks.contains_key("B/y"));
    w.set_preview_paused(false);
    for t in [2, 3] {
        w.apply(Event::Value("B/y".into(), point(t)));
    }
    assert_eq!(w.curve_breaks("B/y").unwrap(), [1]);
    w.apply(Event::DaqReceived);
    w.apply(Event::Value("B/y".into(), point(0)));
    assert_eq!(w.counts(), (1, 1));
    w.reset_stream();
    assert_eq!(w.counts(), (0, 0));
    assert_eq!(w.selected(), ["A/x", "B/y"]);
}

#[test]
fn reconnect_never_replaces_a_shared_node_with_stale_or_same_generation() {
    use crate::identity::{DataKey, Generation, Kind, Registry};
    let mut nodes = Registry::default();
    let key = DataKey {
        project: "p".into(),
        source: "s".into(),
        channel: "A".into(),
        kind: Kind::Can,
        object: "x".into(),
    };
    let g = Generation {
        instance: 1,
        epoch: 2,
        revision: 3,
    };
    let old = Generation { epoch: 1, ..g };
    assert!(nodes.attach(key.clone(), g, 1, || 42));
    for prior in [old, g] {
        assert!(!nodes.replace(&key, prior, g, || 0));
    }
    assert_eq!(nodes.detach(&key, 1), Some(42));
}

#[test]
fn single_pixel_preserves_distinct_first_last_and_extrema() {
    let input = [(0, 2.), (1, 1.), (2, 3.), (3, 2.)];
    assert_eq!(crate::downsample::envelope(&input, 1), input);
}
