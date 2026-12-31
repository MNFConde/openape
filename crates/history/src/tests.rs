use super::*;
#[test]
fn restart_and_read_only_history() {
    let path = std::env::temp_dir().join(format!("openape-history-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let first = proto::TaskEvent {
        task: "a".into(),
        step: 1,
        phase: "parsed".into(),
        ..Default::default()
    };
    {
        let mut db = Store::open(&path).unwrap();
        db.append(&first).unwrap();
        assert!(db.append(&first).is_err());
        assert!(
            db.append(&proto::TaskEvent {
                step: 3,
                ..first.clone()
            })
            .is_err()
        );
    }
    let mut db = Store::open(&path).unwrap();
    let rows = db.page(&proto::TaskQuery::default()).unwrap();
    assert!(rows[0].incomplete);
    db.append(&proto::TaskEvent {
        step: 2,
        phase: "failed".into(),
        ..first
    })
    .unwrap();
    let rows = db.page(&proto::TaskQuery::default()).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(!rows[1].incomplete);
    assert_eq!(
        db.page(&proto::TaskQuery {
            before: rows[0].seq,
            task: "a".into()
        })
        .unwrap()
        .len(),
        1
    );
    drop(db);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn long_session_archives_whole_completed_tasks_only() {
    let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
    let mut first = proto::TaskEvent {
        step: 1,
        phase: "parsed".into(),
        task: "interrupted".into(),
        ..Default::default()
    };
    db.append(&first).unwrap();
    for n in 0..1024 {
        first.task = format!("{n:032x}");
        db.append(&first).unwrap();
        db.append(&proto::TaskEvent {
            step: 2,
            phase: "done".into(),
            ..first.clone()
        })
        .unwrap();
    }
    let rows = db.page(&proto::TaskQuery::default()).unwrap();
    assert_eq!(rows.len(), 32);
    assert!(rows.windows(2).all(|p| p[0].seq == p[1].seq + 1));
    db.prune(2048).unwrap();
    let rows = db.page(&proto::TaskQuery::default()).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows[2].incomplete);
    assert!(!rows[1].incomplete);
    assert_eq!(rows[1].task, first.task);
    assert!(db.append(&proto::TaskEvent { step: 3, ..first }).is_err());
}

#[test]
fn abrupt_exit_keeps_committed_prefix_without_terminal() {
    const CHILD: &str = "OPENAPE_HISTORY_TEST_EXIT";
    if let Some(path) = std::env::var_os(CHILD) {
        let mut db = Store::open(std::path::Path::new(&path)).unwrap();
        db.append(&proto::TaskEvent {
            step: 1,
            task: "pending".into(),
            phase: "execute".into(),
            ..Default::default()
        })
        .unwrap();
        std::process::exit(31);
    }
    let path = std::env::temp_dir().join(format!("openape-abrupt-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tests::abrupt_exit_keeps_committed_prefix_without_terminal",
        ])
        .env(CHILD, &path)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(31));
    let db = Store::open(&path).unwrap();
    let rows = db.page(&proto::TaskQuery::default()).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].incomplete);
    assert_eq!(rows[0].phase, "execute");
    drop(db);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn history_loss_visible_across_writers_and_reopen() {
    let dir = std::env::temp_dir().join(format!("openape-loss-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let writer = History::open(&dir).unwrap();
    let reader = History::open(&dir).unwrap();
    let t = proto::TaskEvent {
        task: format!("{:032x}", 1),
        phase: "done".into(),
        step: 1,
        ..Default::default()
    };
    writer.append(t.clone());
    writer.append(t);
    drop(writer);
    for h in [reader, History::open(&dir).unwrap()] {
        let page = h.page(Default::default()).await.unwrap();
        assert!(page.history_loss);
        assert_eq!(page.events.len(), 1);
        assert!(!page.events[0].incomplete);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn untrusted_parent_canary_is_not_shared() {
    let mut db = Store::open(Path::new(":memory:")).unwrap();
    let parent = format!("{:032x}", 42);
    let mut event = proto::TaskEvent {
        task: format!("{:032x}", 8),
        phase: "received".into(),
        step: 1,
        parent: parent.clone(),
        source: "mcp".into(),
        ..Default::default()
    };
    db.append(&event).unwrap();
    assert!(db.page(&Default::default()).unwrap()[0].parent.is_empty());
    db.append(&proto::TaskEvent {
        task: parent.clone(),
        step: 1,
        method: "Desktop/Approval".into(),
        phase: "intent_shown".into(),
        ..Default::default()
    })
    .unwrap();
    event.step = 2;
    db.append(&event).unwrap();
    assert_eq!(db.page(&Default::default()).unwrap()[0].parent, parent);
}
