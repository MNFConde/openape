use super::*;
use openape_workbench::takeover::Actor;

#[tokio::test]
async fn confirmation_without_observed_intent_does_not_imply_completion() {
    let dir = std::env::temp_dir().join(format!("openape-late-{}", getrandom::u64().unwrap()));
    let mut safety = Safety::new();
    let human = Actor::human("operator");
    safety.connect(0);
    safety.resync(0, 1).unwrap();
    safety.authorize_ai(&human, 2).unwrap();
    let intent = crate::assist::assist_intent(
        8,
        "calibration.scalar_write",
        false,
        "sensitive".into(),
        vec![],
        Some(("kp", 1., 2.)),
    );
    safety.propose(intent, 3).unwrap();
    observe(&mut safety, &dir).unwrap();
    safety.confirm(&human, OperationId::new(8), 4).unwrap();
    drop(safety);

    let history = History::open(&dir).unwrap();
    let page = history.page(TaskQuery::default()).await.unwrap();
    let event = page
        .events
        .iter()
        .find(|e| e.summary == "confirmed")
        .unwrap();
    // 历史库只保留已有记录的父任务引用。
    assert!(event.parent.is_empty());
    assert_ne!(event.task, task_id(8));
    assert_eq!(event.phase, "unknown");
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}
