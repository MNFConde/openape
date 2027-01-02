use super::*;
use crate::editor::CalibrationSnapshot;
use crate::versions::{Cell, SourceMode};
use openape_proto::CalibrationValues;
use std::path::PathBuf;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let (path, ()) =
            crate::package::create_unique(&std::env::temp_dir(), "version-commands", |p| {
                std::fs::create_dir(p)
            })
            .unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn inputs(values: [f64; 2], folder: &str, epoch: &str) -> Inputs {
    let value = |cells: Vec<f64>| CalibrationValues {
        symbol: "secret_engine".into(),
        shape: vec![2],
        values: cells,
    };
    let editor = CalibrationSnapshot {
        drafts: [("secret_engine".into(), value(vec![0., 0.]))].into(),
        metadata: Default::default(),
        staged: vec![value(values.to_vec())],
    };
    Inputs::capture(
        editor,
        SourceMode::WithA2l,
        folder,
        epoch,
        &["private-draft"],
    )
    .unwrap()
}

fn call(desk: &mut Desk, request: Request, input: &Inputs) -> Result<Value> {
    let hash = desk.fingerprint(input)?;
    let receipt = desk.approved(request, input, &hash)?;
    assert!(!receipt.contains("secret_engine") && !receipt.contains("private-draft"));
    Ok(serde_json::from_str(&receipt).unwrap())
}
const BRANCH: Request = Request::Branch {
    parent: 0,
    reason: Reason::Tuning,
};
const MERGE: Request = Request::Merge {
    base: 0,
    left: 1,
    right: 2,
};

fn branches() -> Desk {
    let mut desk = Desk::default();
    let a = inputs([1., 1.], "", "epoch");
    call(&mut desk, Request::Baseline {}, &a).unwrap();
    call(&mut desk, BRANCH, &a).unwrap();
    call(&mut desk, BRANCH, &inputs([2., 2.], "", "epoch")).unwrap();
    desk
}

#[test]
fn mcp_conflict_never_resolves_and_partial_choices_cannot_commit() {
    let tmp = Temp::new();
    let mut desk = branches();
    let input = inputs([2., 2.], "", "epoch");
    let preview = call(
        &mut desk,
        Request::Preview {
            base: 0,
            left: 1,
            right: 2,
            offset: 0,
        },
        &input,
    )
    .unwrap();
    assert_eq!(preview["conflicts"], 2);
    let receipt = call(&mut desk, MERGE, &input).unwrap();
    assert_eq!(receipt["status"], "needs_review");
    desk.choose(0, Side::Left, Reason::Validation).unwrap();
    assert_eq!(call(&mut desk, MERGE, &input), Err(Failure::Reviewing));
    assert_eq!(
        desk.commit_review(&input, &tmp.0),
        Err(Failure::Model(Error::Conflict))
    );
    desk.choose(1, Side::Right, Reason::Correction).unwrap();
    assert_eq!(call(&mut desk, MERGE, &input), Err(Failure::Reviewing));
    assert_eq!(
        desk.commit_review(&inputs([2., 2.], "", "restart"), &tmp.0),
        Err(Failure::Changed)
    );
    assert_eq!(desk.history().unwrap().revisions().len(), 3);
    desk.commit_review(&input, &tmp.0).unwrap();
    let result = desk.history().unwrap().get(3).unwrap();
    assert_eq!(result.author, "desktop");
    assert_eq!(result.decisions().len(), 2);
    assert_eq!(
        result.snapshot.items["secret_engine"].cells,
        [Cell::Physical(1.), Cell::Physical(2.)]
    );
    assert!(desk.review().is_none());
    assert!(tmp.0.join("tasks.sqlite3").is_file());
}

#[test]
fn editor_epoch_file_and_prior_command_invalidate_frozen_request() {
    let mut desk = branches();
    let original = inputs([2., 2.], "", "epoch");
    let token = desk.fingerprint(&original).unwrap();
    for changed in [
        inputs([2., 3.], "", "epoch"),
        inputs([2., 2.], "", "restart"),
    ] {
        assert_eq!(
            desk.approved(BRANCH, &changed, &token),
            Err(Failure::Changed)
        );
    }
    call(&mut desk, Request::History { offset: 0 }, &original).unwrap();
    assert_eq!(
        desk.approved(BRANCH, &original, &token),
        Err(Failure::Changed)
    );
    assert_eq!(desk.history().unwrap().revisions().len(), 3);
}

#[test]
fn shared_commands_save_reopen_restore_and_refuse_changed_files() {
    let dir = Temp::new();
    let folder = dir.0.to_str().unwrap();
    let mut desk = branches();
    let before = inputs([2., 2.], folder, "epoch");
    assert_eq!(
        call(&mut desk, Request::Open {}, &before),
        Err(Failure::Dirty)
    );
    let output = desk.manual(Request::Save {}, &before, &dir.0).unwrap();
    assert!(!output.contains(folder));
    assert_eq!(
        call(&mut desk, Request::Save {}, &before),
        Err(Failure::Model(Error::Stale))
    );
    let after = inputs([2., 2.], folder, "epoch");
    let mut next = Desk::default();
    let result = call(&mut next, Request::Open {}, &after).unwrap();
    assert_eq!(result["total"], 3);
    assert_eq!(next.history(), desk.history());
    call(
        &mut next,
        Request::Restore {
            parent: 2,
            target: 0,
        },
        &after,
    )
    .unwrap();
    assert_eq!(
        next.history().unwrap().get(3).unwrap().snapshot,
        next.history().unwrap().get(0).unwrap().snapshot
    );
    let path = dir.0.join("openape.versions");
    std::fs::write(&path, b"broken").unwrap();
    assert_eq!(
        call(&mut next, Request::Save {}, &after),
        Err(Failure::Model(Error::Corrupt))
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"broken");
}

#[test]
fn manual_and_approved_replay_share_output_and_never_change_editor() {
    let dir = Temp::new();
    let mut human = Desk::default();
    let mut mcp = Desk::default();
    let input = inputs([1., 2.], "", "a");
    let original = input.editor.clone();
    for request in [
        Request::Baseline {},
        BRANCH,
        Request::History { offset: 0 },
        Request::Restore {
            parent: 1,
            target: 0,
        },
    ] {
        let a = human.manual(request, &input, &dir.0).unwrap();
        let b = mcp
            .approved(request, &input, &mcp.fingerprint(&input).unwrap())
            .unwrap();
        assert_eq!(a, b);
    }
    assert_eq!(input.editor, original);
    assert_eq!(
        call(&mut mcp, Request::Baseline {}, &input),
        Err(Failure::Exists)
    );
    assert_eq!(
        call(&mut mcp, Request::Save {}, &input),
        Err(Failure::Folder)
    );
    assert_eq!(
        call(&mut mcp, Request::History { offset: 1024 }, &input),
        Err(Failure::Argument)
    );
}

#[tokio::test]
async fn repeated_human_commands_emit_separate_complete_redacted_audits() {
    let tmp = Temp::new();
    let mut desk = Desk::default();
    let input = inputs([1001., 2002.], tmp.0.to_str().unwrap(), "epoch");
    desk.manual(Request::Baseline {}, &input, &tmp.0).unwrap();
    desk.manual(BRANCH, &input, &tmp.0).unwrap();
    assert_eq!(
        desk.manual(Request::Baseline {}, &input, &tmp.0),
        Err(Failure::Exists)
    );
    let reader = openape_history::History::open(&tmp.0).unwrap();
    let page = reader
        .page(openape_proto::TaskQuery {
            before: 0,
            task: String::new(),
        })
        .await
        .unwrap();
    assert!(!page.history_loss);
    let mut tasks = std::collections::BTreeSet::new();
    for event in &page.events {
        assert!(!event.incomplete);
        if event.phase == "intent_shown" {
            assert_eq!(event.source, "human");
            assert!(tasks.insert(&event.task));
        }
        for private in [
            "secret_engine",
            "private-draft",
            "1001",
            "2002",
            tmp.0.to_str().unwrap(),
        ] {
            assert!(!event.summary.contains(private));
        }
    }
    assert_eq!(tasks.len(), 3);
    assert_eq!(page.events.iter().filter(|e| e.phase == "done").count(), 2);
    assert_eq!(
        page.events.iter().filter(|e| e.phase == "failed").count(),
        1
    );
    drop(reader);
}

#[test]
fn preview_and_history_page_boundaries_are_stable_and_redacted() {
    let mut input = inputs([0., 0.], "", "epoch");
    let count = (PAGE + 2) as u32;
    let draft = input.editor.drafts.get_mut("secret_engine").unwrap();
    draft.shape = vec![count];
    draft.values = vec![0.; count as usize];
    input.editor.staged[0].shape = vec![count];
    input.editor.staged[0].values = vec![1.; count as usize];
    let mut desk = Desk::default();
    call(&mut desk, Request::Baseline {}, &input).unwrap();
    for _ in 0..PAGE + 1 {
        call(&mut desk, BRANCH, &input).unwrap();
    }
    let page = call(&mut desk, Request::History { offset: 16 }, &input).unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(page["items"][0]["version"], 16);
    let preview = |offset| Request::Preview {
        base: 0,
        left: 1,
        right: 2,
        offset,
    };
    let first = call(&mut desk, preview(0), &input).unwrap();
    let tail = call(&mut desk, preview(16), &input).unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 16);
    assert_eq!(tail["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        tail["items"][0],
        json!({"item":0,"index":16,"source":"both"})
    );
    assert_eq!(call(&mut desk, preview(19), &input), Err(Failure::Argument));
    let response = call(&mut desk, MERGE, &input).unwrap();
    assert_eq!(response["version"], 18);
    assert!(desk.review().is_none());
}

#[test]
fn directory_or_file_replacement_invalidates_approval_before_any_publication() {
    let a = Temp::new();
    let b = Temp::new();
    let mut desk = branches();
    let first = inputs([1., 2.], a.0.to_str().unwrap(), "stable");
    let token = desk.fingerprint(&first).unwrap();
    let other = inputs([1., 2.], b.0.to_str().unwrap(), "stable");
    assert_eq!(
        desk.approved(Request::Save {}, &other, &token),
        Err(Failure::Changed)
    );
    assert!(!other.path().unwrap().exists());
    let path = first.path().unwrap();
    let mut competitor = Desk::default();
    call(&mut competitor, Request::Baseline {}, &first).unwrap();
    call(&mut competitor, Request::Save {}, &first).unwrap();
    let original = std::fs::read(path).unwrap();
    let changed = inputs([1., 2.], a.0.to_str().unwrap(), "stable");
    assert_eq!(
        desk.approved(Request::Save {}, &changed, &token),
        Err(Failure::Changed)
    );
    assert_eq!(
        desk.approved(Request::Save {}, &first, &token),
        Err(Failure::Model(Error::Stale))
    );
    assert_eq!(std::fs::read(path).unwrap(), original);
}

#[test]
fn cancelled_or_already_consumed_review_cannot_commit() {
    let mut desk = branches();
    let input = inputs([1., 2.], "", "stable");
    call(&mut desk, MERGE, &input).unwrap();
    let token = desk.fingerprint(&input).unwrap();
    desk.choose(0, Side::Right, Reason::Validation).unwrap();
    assert_eq!(
        desk.approved(Request::History { offset: 0 }, &input, &token),
        Err(Failure::Changed)
    );
    desk.cancel_review();
    assert_eq!(
        desk.commit_review(&input, Path::new("")),
        Err(Failure::Model(Error::Missing))
    );
    assert_eq!(desk.history().unwrap().revisions().len(), 3);
    assert_eq!(
        desk.choose(0, Side::Left, Reason::Tuning),
        Err(Failure::Model(Error::Missing))
    );
}

#[test]
fn conflict_cursor_skips_automatic_cells_and_keeps_the_correct_origins() {
    let mut desk = Desk::default();
    let a = inputs([1., 2.], "", "live");
    let b = inputs([1., 3.], "", "live");
    call(&mut desk, Request::Baseline {}, &a).unwrap();
    call(&mut desk, BRANCH, &a).unwrap();
    call(&mut desk, BRANCH, &b).unwrap();
    call(&mut desk, MERGE, &b).unwrap();
    let (row, count, detail) = desk.conflict(0).unwrap();
    assert_eq!((row, count), (1, 1));
    for local in ["secret_engine[1]", "#1", "#2", "标定调整", "左 2", "右 3"] {
        assert!(detail.contains(local));
    }
    assert!(desk.conflict(1).is_none());
    assert_eq!(
        desk.choose(0, Side::Right, Reason::Correction),
        Err(Failure::Model(Error::Decision))
    );
    desk.choose(row, Side::Left, Reason::Validation).unwrap();
    assert_eq!(desk.review().unwrap().1[&row].index, 1);
}

#[test]
fn missing_readback_and_changed_mode_do_not_publish() {
    let mut desk = Desk::default();
    let original = inputs([1., 2.], "", "live");
    let token = desk.fingerprint(&original).unwrap();
    let changed = Inputs::capture(
        original.editor.clone(),
        SourceMode::ElfOnly,
        "",
        "live",
        &["private-draft"],
    )
    .unwrap();
    assert_eq!(
        desk.approved(Request::Baseline {}, &changed, &token),
        Err(Failure::Changed)
    );
    let mut empty = original.editor.clone();
    empty.drafts.clear();
    let missing = Inputs::capture(empty, SourceMode::WithA2l, "", "live", &[]).unwrap();
    assert_eq!(
        call(&mut desk, Request::Baseline {}, &missing),
        Err(Failure::Empty)
    );
    assert!(desk.history().is_none());
}

#[test]
fn restored_history_preview_shows_the_actual_cell_decision_reason_locally() {
    let dir = Temp::new();
    let input = inputs([1., 2.], dir.0.to_str().unwrap(), "live");
    let mut desk = branches();
    call(&mut desk, MERGE, &input).unwrap();
    desk.choose(0, Side::Right, Reason::Correction).unwrap();
    desk.choose(1, Side::Left, Reason::Validation).unwrap();
    desk.commit_review(&input, &dir.0).unwrap();
    call(&mut desk, Request::Save {}, &input).unwrap();
    let mut reopened = Desk::default();
    let fresh = inputs([1., 2.], dir.0.to_str().unwrap(), "new");
    call(&mut reopened, Request::Open {}, &fresh).unwrap();
    let receipt = call(
        &mut reopened,
        Request::Preview {
            base: 0,
            left: 0,
            right: 3,
            offset: 0,
        },
        &fresh,
    )
    .unwrap();
    assert!(reopened.rows()[0].contains("问题修正"));
    assert!(reopened.rows()[1].contains("试验验证"));
    assert!(!receipt.to_string().contains("问题修正"));
}

#[test]
fn concurrent_saves_publish_one_complete_history_and_reject_the_other() {
    let dir = Temp::new();
    let path = dir.0.join("openape.versions");
    let desk = branches();
    let history = desk.history().unwrap();
    history.save(&path).unwrap();
    let gate = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let publish = |target| {
            let mut h = History::open(&path).unwrap();
            h.restore(2, target, "human", "restore").unwrap();
            gate.wait();
            (h.save(&path), h)
        };
        let first = scope.spawn(move || publish(0));
        let second = publish(1);
        [first.join().unwrap(), second]
    });
    let winner = History::open(&path).unwrap();
    for (result, history) in results {
        if winner == history {
            assert_eq!(result, Ok(()));
        } else {
            assert_eq!(result, Err(Error::Stale));
        }
    }
    assert_eq!(winner.revisions().len(), 4);
}

#[test]
fn forged_ancestor_is_rejected_even_with_a_recomputed_checksum() {
    let dir = Temp::new();
    let mut desk = branches();
    let input = inputs([1., 2.], "", "live");
    let forged = Request::Merge {
        base: 1,
        left: 1,
        right: 2,
    };
    assert_eq!(
        call(&mut desk, forged, &input),
        Err(Failure::Model(Error::Ancestor))
    );
    assert!(desk.review().is_none());
    call(&mut desk, MERGE, &input).unwrap();
    for row in 0..2 {
        desk.choose(row, Side::Right, Reason::Correction).unwrap();
    }
    desk.commit_review(&input, &dir.0).unwrap();
    let mut corrupt = desk.history().unwrap().clone();
    let Operation::Merge { base, .. } = &mut corrupt.revisions[3].operation else {
        panic!("不是合并版本")
    };
    *base = 1;
    assert_eq!(
        History::decode(&corrupt.encode().unwrap()),
        Err(Error::Corrupt)
    );
}

mod boundary;

mod continuity;
