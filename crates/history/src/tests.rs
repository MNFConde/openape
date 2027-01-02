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

fn operation(task: u64, step: u64, phase: &str) -> proto::TaskEvent {
    proto::TaskEvent {
        task: format!("{task:032x}"),
        phase: phase.into(),
        step,
        seq: u64::MAX,
        summary: "private".into(),
        transaction: "private".into(),
        source: "private".into(),
        method: "private".into(),
        request: "private".into(),
        diagnostic: "private".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn committed_operations_reconcile_by_task_after_reopen() {
    let dir = std::env::temp_dir().join(format!("openape-reconcile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let history = History::open(&dir).unwrap();
    let mut feed = history.subscribe();
    for event in [
        operation(1, 1, "received"),
        operation(2, 1, "private"),
        operation(1, 2, "rollback"),
        operation(2, 2, "denied"),
        proto::TaskEvent {
            diagnostic: "4021".into(),
            ..operation(1, 3, "failed")
        },
    ] {
        history.append(event);
    }
    drop(history);
    let history = History::open(&dir).unwrap();
    let mut live = Vec::new();
    for stage in [
        Stage::Received,
        Stage::Other,
        Stage::Recovering,
        Stage::Terminal(Terminal::Denied),
        Stage::Terminal(Terminal::Failed),
    ] {
        let Notice::Committed(event) = feed.try_recv().unwrap() else {
            panic!("意外缺口")
        };
        assert_eq!(event.stage, stage);
        assert!(!format!("{event:?}").contains("private"));
        assert_ne!(event.seq, u64::MAX);
        live.push(event);
    }
    assert_eq!(feed.try_recv(), Err(broadcast::error::TryRecvError::Closed));
    assert!(live.windows(2).all(|w| w[0].seq < w[1].seq));
    assert_eq!(live[0].diagnostic, DiagnosticRef::Other);
    assert_eq!(live[4].diagnostic, DiagnosticRef::Number(4021));
    for task in [1, 2] {
        let task = format!("{task:032x}");
        let page = history
            .page(proto::TaskQuery {
                task: task.clone(),
                before: 0,
            })
            .await
            .unwrap();
        assert!(!page.history_loss);
        assert!(page.events.iter().all(|event| !event.incomplete));
        let rows = page
            .events
            .iter()
            .rev()
            .map(|e| OperationEvent::from_task(e).unwrap());
        assert!(rows.eq(live.iter().filter(|event| event.task == task).cloned()));
    }
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn lag_and_disconnect_leave_every_committed_step_pageable() {
    let dir = std::env::temp_dir().join(format!("openape-lag-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let history = History::open(&dir).unwrap();
    let mut slow = history.subscribe();
    let mut fast = history.subscribe();
    let count = SUBSCRIPTION_CAPACITY as u64 + 3;
    for step in 1..=count {
        history.append(operation(1, step, "execute"));
        let notice = tokio::time::timeout(std::time::Duration::from_secs(5), fast.recv())
            .await
            .expect("持久写入后未收到通知")
            .unwrap();
        let Notice::Committed(event) = notice else {
            panic!("意外缺口")
        };
        assert_eq!(event.step, step);
    }
    assert_eq!(
        slow.try_recv(),
        Err(broadcast::error::TryRecvError::Lagged(3))
    );
    drop(slow);
    drop(fast);
    history.append(operation(1, count + 1, "done"));
    let mut query = proto::TaskQuery {
        task: format!("{:032x}", 1),
        before: 0,
    };
    let mut expected = count + 1;
    while expected > 0 {
        let page = history.page(query.clone()).await.unwrap();
        assert!(!page.history_loss);
        assert!(!page.events.is_empty());
        for event in page.events {
            assert!(!event.incomplete);
            assert_eq!(event.step, expected);
            assert_eq!(event.phase == "done", expected == count + 1);
            expected -= 1;
            query.before = event.seq;
        }
    }
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn missing_step_does_not_publish_a_false_terminal() {
    let dir = std::env::temp_dir().join(format!("openape-gap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let history = History::open(&dir).unwrap();
    let mut feed = history.subscribe();
    history.append(operation(1, 1, "execute"));
    history.append(operation(1, 3, "done"));
    history.append(operation(2, 1, "unknown"));
    let page = history.page(Default::default()).await.unwrap();
    assert!(page.history_loss);
    assert_eq!(page.events.len(), 2);
    assert!(page.events[1].incomplete);
    assert!(!page.events[0].incomplete);
    assert!(matches!(
        feed.try_recv(),
        Ok(Notice::Committed(OperationEvent {
            stage: Stage::Executing,
            ..
        }))
    ));
    assert_eq!(feed.try_recv(), Ok(Notice::HistoryLoss));
    assert!(matches!(
        feed.try_recv(),
        Ok(Notice::Committed(OperationEvent {
            stage: Stage::Terminal(Terminal::Unknown),
            ..
        }))
    ));
    assert_eq!(feed.try_recv(), Err(broadcast::error::TryRecvError::Empty));
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}
