use super::*;

#[test]
fn cancel_restart_rechoose_restore_and_reopen() {
    let dir = Temp::new();
    let folder = dir.0.to_str().unwrap();
    let fresh = || inputs([1., 2.], folder, "live");
    let mut desk = branches();
    call(&mut desk, Request::Save {}, &fresh()).unwrap();
    let input = fresh();
    let before = desk.history().unwrap().encode().unwrap();
    call(&mut desk, MERGE, &input).unwrap();
    let frozen = desk.fingerprint(&input).unwrap();
    desk.choose(0, Side::Left, Reason::Validation).unwrap();
    desk.cancel_review();
    assert_eq!(desk.approved(MERGE, &input, &frozen), Err(Failure::Changed));
    assert_eq!(desk.history().unwrap().encode().unwrap(), before);
    assert!(!desk.dirty());

    call(&mut desk, MERGE, &input).unwrap();
    assert!(desk.review().unwrap().1.is_empty());
    for request in [
        Request::Restore {
            parent: 2,
            target: 0,
        },
        Request::Save {},
        Request::Open {},
        BRANCH,
    ] {
        assert_eq!(call(&mut desk, request, &input), Err(Failure::Reviewing));
    }
    desk.choose(0, Side::Left, Reason::Validation).unwrap();
    desk.choose(0, Side::Right, Reason::Correction).unwrap();
    desk.choose(1, Side::Left, Reason::Tuning).unwrap();
    call(&mut desk, Request::History { offset: 0 }, &input).unwrap();
    desk.commit_review(&input, &dir.0).unwrap();
    let merged = desk.history().unwrap().get(3).unwrap().clone();
    assert_eq!(merged.author, "desktop");
    assert_eq!(merged.decisions().len(), 2);
    assert_eq!(merged.decisions()[0].reason, "问题修正");
    assert_eq!(
        merged.snapshot.items["secret_engine"].cells,
        [Cell::Physical(2.), Cell::Physical(1.)]
    );
    for (parent, target) in [(3, 0), (4, 3)] {
        desk.manual(Request::Restore { parent, target }, &input, &dir.0)
            .unwrap();
    }
    assert_eq!(
        call(&mut desk, Request::Open {}, &input),
        Err(Failure::Dirty)
    );
    call(&mut desk, Request::Save {}, &input).unwrap();
    let mut reopened = Desk::default();
    call(&mut reopened, Request::Open {}, &fresh()).unwrap();
    let h = reopened.history().unwrap();
    assert_eq!(h.revisions().len(), 6);
    assert_eq!(h.get(3).unwrap(), &merged);
    assert_eq!(h.get(4).unwrap().snapshot, h.get(0).unwrap().snapshot);
    assert_eq!(h.get(5).unwrap().snapshot, merged.snapshot);
    assert_eq!(h.origins(5, "secret_engine", 0).unwrap(), vec![2, 3, 5]);
    assert_eq!(h.origins(5, "secret_engine", 1).unwrap(), vec![1, 3, 5]);
    for file in ["write-audit.jsonl", "write-tx.jsonl", "takeover.pending"] {
        assert!(!dir.0.join(file).exists());
    }
}

#[test]
fn changed_file_blocks_review_and_frozen_save_even_for_matching_prefix() {
    let dir = Temp::new();
    let path = dir.0.join("openape.versions");
    let fresh = || inputs([1., 2.], dir.0.to_str().unwrap(), "live");
    let mut pending = branches();
    call(&mut pending, Request::Save {}, &fresh()).unwrap();
    let original = fresh();
    call(&mut pending, MERGE, &original).unwrap();
    for i in 0..2 {
        pending.choose(i, Side::Left, Reason::Validation).unwrap();
    }
    let mut delayed = branches();
    let restore = Request::Restore {
        parent: 2,
        target: 0,
    };
    call(&mut delayed, restore, &original).unwrap();
    let token = delayed.fingerprint(&original).unwrap();
    let mut winner = branches();
    call(&mut winner, restore, &original).unwrap();
    call(&mut winner, Request::Save {}, &original).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        delayed.approved(Request::Save {}, &original, &token),
        Err(Failure::Model(Error::Stale))
    );
    assert!(delayed.dirty());
    assert_eq!(
        pending.commit_review(&fresh(), &dir.0),
        Err(Failure::Changed)
    );
    assert_eq!(pending.review().unwrap().1.len(), 2);
    assert_eq!(pending.history().unwrap().revisions().len(), 3);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        delayed.approved(Request::Save {}, &original, &token),
        Err(Failure::Model(Error::Stale))
    );
    assert!(!path.exists());
}

#[test]
fn recomputed_checksum_cannot_hide_bad_decisions_or_restored_values() {
    let dir = Temp::new();
    let input = inputs([1., 2.], "", "live");
    let mut desk = branches();
    call(&mut desk, MERGE, &input).unwrap();
    for i in 0..2 {
        desk.choose(i, Side::Right, Reason::Validation).unwrap();
    }
    desk.commit_review(&input, &dir.0).unwrap();
    call(
        &mut desk,
        Request::Restore {
            parent: 3,
            target: 0,
        },
        &input,
    )
    .unwrap();
    let good = desk.history().unwrap();
    assert_eq!(History::decode(&good.encode().unwrap()).unwrap(), *good);
    for case in 0..6 {
        let mut bad = good.clone();
        let Operation::Merge { decisions, .. } = &mut bad.revisions[3].operation else {
            panic!("expected merge");
        };
        match case {
            0 => decisions[1].index = 0,
            1 => decisions[0].reason = "  ".into(),
            2 => decisions[0].side = Side::Left,
            3 => decisions[0].index = usize::MAX,
            4 => bad.revisions[4].snapshot = good.get(1).unwrap().snapshot.clone(),
            _ => {
                bad.revisions[4].operation = Operation::Restore {
                    parent: 3,
                    target: 4,
                }
            }
        }
        assert_eq!(
            History::decode(&bad.encode().unwrap()),
            Err(Error::Corrupt),
            "case {case}"
        );
    }
}
