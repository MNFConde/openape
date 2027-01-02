use super::*;
use crate::editor::CalibrationSnapshot;
use openape_proto::CalibrationValues;

fn map(values: &[f64]) -> Snapshot {
    let item = CalibrationValues {
        symbol: "fuel".into(),
        shape: vec![2, 2],
        values: values.to_vec(),
    };
    let source = CalibrationSnapshot {
        drafts: [("fuel".into(), item)].into(),
        metadata: Default::default(),
        staged: vec![],
    };
    Snapshot::from_editor(&source, SourceMode::WithA2l, false).unwrap()
}

fn history() -> History {
    let mut h = History::new(map(&[0.; 4]), "bench", "baseline").unwrap();
    h.branch(0, map(&[1., 0., 3., 4.]), "A", "cold").unwrap();
    h.branch(0, map(&[0., 2., 3., 5.]), "B", "hot").unwrap();
    h
}

#[test]
fn independent_identical_and_conflicting_cells_are_reviewed_once() {
    let mut h = history();
    let plan = h.preview(0, 1, 2).unwrap();
    assert_eq!(
        plan.changes.iter().map(|c| c.source).collect::<Vec<_>>(),
        [Source::Left, Source::Right, Source::Both, Source::Conflict]
    );
    assert_eq!(h.merge(0, 1, 2, "A", "merge"), Err(Error::Conflict));
    assert_eq!(h.revisions().len(), 3);
    let choice = Decision::new("fuel", 3, Side::Right, "hot limit");
    let id = h
        .merge_reviewed(0, 1, 2, &[choice], "engineer", "validated")
        .unwrap();
    assert_eq!(h.get(id).unwrap().snapshot, map(&[1., 2., 3., 5.]));
    assert_eq!(h.get(0).unwrap().snapshot, map(&[0.; 4]));
    assert_eq!(h.get(1).unwrap().reason, "cold");
    assert_eq!(h.get(id).unwrap().decisions()[0].reason, "hot limit");
    let restored = h.restore(id, 1, "A", "undo").unwrap();
    assert_eq!(
        h.get(restored).unwrap().snapshot,
        h.get(1).unwrap().snapshot
    );
    assert_eq!(
        h.get(restored).unwrap().operation,
        Operation::Restore {
            parent: id,
            target: 1
        }
    );
}

#[test]
fn decisions_must_cover_only_conflicts_and_never_publish_partially() {
    let mut h = history();
    let d = Decision::new("fuel", 3, Side::Left, "cold");
    for (choices, error) in [
        (vec![d.clone(), d.clone()], Error::Decision),
        (
            vec![d.clone(), Decision::new("fuel", 0, Side::Right, "extra")],
            Error::Decision,
        ),
        (
            vec![Decision::new("fuel", 3, Side::Right, "  ")],
            Error::Attribution,
        ),
    ] {
        assert_eq!(
            h.merge_reviewed(0, 1, 2, &choices, "a", "review"),
            Err(error)
        );
        assert_eq!(h.revisions().len(), 3);
    }
    h.branch(0, map(&[4.; 4]), "b", "many").unwrap();
    assert_eq!(
        h.merge_reviewed(0, 2, 3, &[d], "a", "review"),
        Err(Error::Conflict)
    );
    assert_eq!(h.revisions().len(), 4);
}

#[test]
fn latest_common_ancestor_must_be_unique_and_current() {
    let mut h = History::new(map(&[0.; 4]), "A", "start").unwrap();
    h.branch(0, map(&[1., 0., 0., 0.]), "A", "one").unwrap();
    h.branch(0, map(&[0., 1., 0., 0.]), "B", "two").unwrap();
    let x = h.merge(0, 1, 2, "A", "forward").unwrap();
    let y = h.merge(0, 2, 1, "B", "reverse").unwrap();
    assert_eq!(h.common_ancestor(x, y), Err(Error::Ancestor));
    assert_eq!(h.common_ancestor(x, 2), Ok(2));
    assert_eq!(h.preview(0, x, 2), Err(Error::Ancestor));
    assert_eq!(h.preview(1, 2, 0), Err(Error::Ancestor));
    assert_eq!(h.get(100), Err(Error::Missing));
    assert_eq!(h.get(x).unwrap().snapshot, map(&[1., 1., 0., 0.]));
    let diff = h.diff(0, x).unwrap();
    assert_eq!(diff.len(), 2);
    assert_eq!(diff[0].before, Cell::Physical(0.));
    assert_eq!(diff[0].right, Cell::Physical(1.));
}

fn axis(name: &str) -> Axis {
    Axis {
        name: name.into(),
        unit: "rpm".into(),
        points: vec![700., 1100.],
    }
}

#[test]
fn incompatible_units_axes_shape_and_mode_are_rejected() {
    let base = map(&[1.; 4])
        .with_layout("fuel", "mV", vec![axis("x"), axis("y")])
        .unwrap();
    let mut h = History::new(base.clone(), "A", "baseline").unwrap();
    for case in 0..6 {
        let mut other = base.clone();
        let item = other.items.get_mut("fuel").unwrap();
        match case {
            0 => item.unit = "MV".into(),
            1 => item.axes[0].points[0] += 1.,
            2 => item.axes[0].unit = "Hz".into(),
            3 => item.axes.swap(0, 1),
            4 => {
                item.shape = vec![4];
                item.axes.clear();
            }
            _ => other.mode = SourceMode::ElfOnly,
        }
        assert_eq!(h.branch(0, other, "A", "invalid"), Err(Error::Incompatible));
    }
    assert_eq!(h.revisions().len(), 1);
}

#[test]
fn raw_bytes_are_not_independent_until_layout_is_known() {
    use openape_cal_core::{Address, Dataset, Entry, Symbol, Timestamp};
    let now = Timestamp::from_unix_ms(20);
    let dataset = |raw: Vec<u8>| {
        Dataset::new(
            SourceMode::WithA2l,
            now,
            vec![Entry::new(Symbol::new("map").unwrap(), Address::new(10), raw).unwrap()],
        )
        .unwrap()
    };
    let raw = |bytes| Snapshot::from_dataset(&dataset(bytes)).unwrap();
    let cells = |bytes| raw(bytes).with_layout("map", "K", vec![axis("x")]).unwrap();
    let mut h = History::new(cells(vec![0; 4]), "A", "start").unwrap();
    h.branch(0, cells(vec![1, 0, 0, 0]), "A", "x").unwrap();
    h.branch(0, cells(vec![0, 0, 2, 0]), "B", "y").unwrap();
    let merged = h.merge(0, 1, 2, "A", "combine").unwrap();
    assert_eq!(
        h.get(merged).unwrap().snapshot.to_dataset(now).unwrap(),
        dataset(vec![1, 0, 2, 0])
    );
    h.branch(0, cells(vec![0, 1, 0, 0]), "C", "same word")
        .unwrap();
    assert_eq!(h.merge(0, 1, 4, "A", "cannot split"), Err(Error::Conflict));
    assert_eq!(raw(vec![0; 4]).items["map"].cells.len(), 1);
    assert_eq!(
        raw(vec![1; 3]).with_layout("map", "K", vec![axis("x")]),
        Err(Error::Incompatible)
    );
}

#[test]
fn nonfinite_values_invalid_shapes_and_incomplete_axes_are_rejected() {
    let mut data = map(&[1.; 4]);
    let item = data.items.get_mut("fuel").unwrap();
    item.cells[1] = Cell::Physical(f64::NAN);
    assert_eq!(History::new(data, "A", "bad"), Err(Error::Invalid));
    let mut data = map(&[1.; 4]);
    data.items.get_mut("fuel").unwrap().shape = vec![u32::MAX; 5];
    assert!(History::new(data, "A", "bad").is_err());
    assert_eq!(
        map(&[1.; 4]).with_layout("fuel", "K", vec![axis("x")]),
        Err(Error::Invalid)
    );
}

#[test]
fn checksummed_history_replays_ancestry_decisions_and_restore_values() {
    let mut h = history();
    let d = Decision::new("fuel", 3, Side::Right, "validated");
    h.merge_reviewed(0, 1, 2, &[d], "reviewer", "accept")
        .unwrap();
    h.restore(3, 0, "reviewer", "return").unwrap();
    let bytes = h.encode().unwrap();
    assert_eq!(History::decode(&bytes), Ok(h.clone()));
    assert_eq!(
        History::decode(&bytes[..bytes.len() - 1]),
        Err(Error::Corrupt)
    );
    for case in 0..5 {
        let mut bad = h.clone();
        match case {
            0 => bad.revisions[1].operation = Operation::Branch { parent: 2 },
            1 => bad.revisions[2].id = 7,
            2 => bad.revisions[3].snapshot = map(&[10.; 4]),
            3 => bad.revisions[4].snapshot = map(&[10.; 4]),
            _ => bad.revisions[1].operation = Operation::Baseline,
        }
        assert_eq!(History::decode(&bad.encode().unwrap()), Err(Error::Corrupt));
    }
}

#[test]
fn persistence_refuses_stale_saves_and_damaged_files() {
    let (dir, ()) = crate::package::create_unique(&std::env::temp_dir(), "versions", |p| {
        std::fs::create_dir(p)
    })
    .unwrap();
    let path = dir.join("run.versions");
    let mut first = history();
    first.save(&path).unwrap();
    let mut second = History::open(&path).unwrap();
    first.restore(2, 1, "A", "first").unwrap();
    first.save(&path).unwrap();
    second.restore(2, 0, "B", "stale").unwrap();
    assert_eq!(second.save(&path), Err(Error::Stale));
    assert_eq!(History::open(&path), Ok(first.clone()));
    let mut corrupt = first.encode().unwrap();
    corrupt[25] ^= 1;
    std::fs::write(&path, &corrupt).unwrap();
    assert_eq!(History::open(&path), Err(Error::Corrupt));
    assert_eq!(first.save(&path), Err(Error::Corrupt));
    assert_eq!(std::fs::read(&path).unwrap(), corrupt);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn origins_retain_both_authors_and_manual_choice_across_restore() {
    let mut h = history();
    let d = Decision::new("fuel", 3, Side::Left, "reviewed");
    let merged = h.merge_reviewed(0, 1, 2, &[d], "C", "accept").unwrap();
    let restored = h.restore(0, merged, "D", "back").unwrap();
    assert_eq!(h.origins(merged, "fuel", 0), Ok(vec![1]));
    assert_eq!(h.origins(merged, "fuel", 1), Ok(vec![2]));
    assert_eq!(h.origins(merged, "fuel", 2), Ok(vec![1, 2]));
    assert_eq!(
        h.origins(restored, "fuel", 3),
        Ok(vec![1, merged, restored])
    );
    assert_eq!(h.origins(merged, "fuel", 4), Err(Error::Missing));
}

#[test]
fn staged_overlay_does_not_mutate_readback_or_drop_untouched_symbols() {
    let value = |name: &str, v: f64| CalibrationValues {
        symbol: name.into(),
        shape: vec![],
        values: vec![v],
    };
    let mut editor = CalibrationSnapshot {
        drafts: [("a".into(), value("a", 1.)), ("b".into(), value("b", 2.))].into(),
        metadata: Default::default(),
        staged: vec![value("a", 3.)],
    };
    let baseline = Snapshot::from_editor(&editor, SourceMode::ElfOnly, false).unwrap();
    let staged = Snapshot::from_editor(&editor, SourceMode::ElfOnly, true).unwrap();
    assert_eq!(baseline.items["a"].values().unwrap(), vec![1.]);
    assert_eq!(staged.items["a"].values().unwrap(), vec![3.]);
    assert_eq!(staged.items["b"], baseline.items["b"]);
    editor.staged.push(value("other", 4.));
    assert_eq!(
        Snapshot::from_editor(&editor, SourceMode::ElfOnly, true),
        Err(Error::Missing)
    );
}

#[test]
fn physical_values_reopen_exactly_including_adjacent_floats() {
    let values = [
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        f64::MAX,
        1.0_f64.next_up(),
    ];
    let snapshot = map(&values)
        .with_layout("fuel", "mg", vec![axis("x"), axis("y")])
        .unwrap();
    let h = History::new(snapshot, "A", "exact").unwrap();
    assert_eq!(History::decode(&h.encode().unwrap()).unwrap(), h);
}

#[test]
fn raw_address_aliases_and_wraparound_are_rejected() {
    let item = |address| Item {
        address: Some(address),
        shape: vec![],
        axes: vec![],
        ascii: false,
        unit: String::new(),
        cells: vec![Cell::Raw(vec![0, 1])],
    };
    for address in [11, u32::MAX] {
        let snapshot = Snapshot {
            mode: SourceMode::ElfOnly,
            items: [("a".into(), item(10)), ("b".into(), item(address))].into(),
        };
        assert_eq!(History::new(snapshot, "A", "alias"), Err(Error::Invalid));
    }
}

#[test]
fn review_fingerprint_includes_reason_and_rejects_changed_context() {
    let h = history();
    let fingerprint = h.fingerprint().unwrap();
    let mut reopened = History::decode(&h.encode().unwrap()).unwrap();
    assert_eq!(reopened.fingerprint().unwrap(), fingerprint);
    reopened
        .branch(2, map(&[0., 2., 3., 5.]), "C", "reviewed again")
        .unwrap();
    assert_ne!(reopened.fingerprint().unwrap(), fingerprint);
    let snapshot = map(&[2.; 4])
        .with_layout("fuel", "K", vec![axis("x"), axis("y")])
        .unwrap();
    assert_eq!(
        snapshot.with_layout("fuel", "K", vec![]),
        Err(Error::Incompatible)
    );
}

#[test]
fn changes_to_different_parameters_do_not_interfere() {
    let mut base = map(&[0.; 4]);
    base.items.insert("air".into(), base.items["fuel"].clone());
    let mut left = base.clone();
    let mut right = base.clone();
    left.items.get_mut("air").unwrap().cells[1] = Cell::Physical(1.);
    right.items.get_mut("fuel").unwrap().cells[1] = Cell::Physical(2.);
    let mut h = History::new(base, "team", "start").unwrap();
    let a = h.branch(0, left, "A", "air test").unwrap();
    let b = h.branch(0, right, "B", "fuel test").unwrap();
    let id = h.merge(0, a, b, "team", "different parameters").unwrap();
    let merged = &h.get(id).unwrap().snapshot;
    assert_eq!(merged.items["air"].cells[1], Cell::Physical(1.));
    assert_eq!(merged.items["fuel"].cells[1], Cell::Physical(2.));
    assert_eq!(h.origins(id, "air", 1), Ok(vec![a]));
    assert_eq!(h.origins(id, "fuel", 1), Ok(vec![b]));
}

#[test]
fn history_rejects_incomplete_attribution_and_unknown_references() {
    let mut h = history();
    let before = h.fingerprint().unwrap();
    assert_eq!(
        h.restore(2, usize::MAX, "A", "restore"),
        Err(Error::Missing)
    );
    assert_eq!(
        h.branch(1, map(&[2.; 4]), " ", "change"),
        Err(Error::Attribution)
    );
    assert_eq!(h.restore(1, 0, "A", ""), Err(Error::Attribution));
    assert_eq!(
        h.branch(1, map(&[2.; 4]), "A", "a\nb"),
        Err(Error::Attribution)
    );
    assert_eq!(h.fingerprint().unwrap(), before);
}

#[test]
fn file_budget_includes_separators_and_refuses_unpersistable_append() {
    let mut h = history();
    assert_eq!(h.encoded_size, h.encode().unwrap().len());
    let id = h.restore(2, 0, "A", "还原").unwrap();
    assert_eq!(h.encoded_size, h.encode().unwrap().len());
    let loaded = History::decode(&h.encode().unwrap()).unwrap();
    assert_eq!(loaded, h);
    h.encoded_size = store::LIMIT as usize;
    assert_eq!(h.restore(id, 0, "A", "undo"), Err(Error::Limit));
    assert_eq!(h.revisions(), loaded.revisions());
}

#[test]
fn approved_mcp_cannot_be_the_author_of_an_adjudicated_conflict() {
    let mut h = history();
    let choice = Decision::new("fuel", 3, Side::Right, "hot limit");
    let before = h.encode().unwrap();
    assert_eq!(
        h.merge_reviewed(
            0,
            1,
            2,
            std::slice::from_ref(&choice),
            "approved-mcp",
            "review"
        ),
        Err(Error::Attribution)
    );
    assert_eq!(h.encode().unwrap(), before);
    let id = h
        .merge_reviewed(0, 1, 2, &[choice], "desktop", "review")
        .unwrap();
    assert_eq!(History::decode(&h.encode().unwrap()).unwrap(), h);
    h.revisions[id].author = "approved-mcp".into();
    assert_eq!(History::decode(&h.encode().unwrap()), Err(Error::Corrupt));
    let mut clean = history();
    let next = clean
        .branch(0, map(&[0., 2., 0., 0.]), "A", "independent")
        .unwrap();
    clean
        .merge(0, 1, next, "approved-mcp", "no conflict")
        .unwrap();
    assert_eq!(History::decode(&clean.encode().unwrap()).unwrap(), clean);
}
