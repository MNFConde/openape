use super::*;

#[test]
fn full_byte_limit_survives_a_stale_longer_snapshot_temp_file() {
    let root = state_dir("stale-tail");
    let store = SnapshotStore::open(&root).expect("快照库");
    let name = "测".repeat(21) + "x";
    let op = operation(&format!(" {name} "));
    assert_eq!(op.as_str().len(), 64);
    assert!(OperationId::new(&(name.clone() + "y")).is_err());
    let staged = store.dir().join(format!(".{op}.json.tmp"));
    let expected = snapshot(&name, "channel = \"can0\"\n");
    let wire = expected.to_wire().expect("编码") + "\n";
    std::fs::write(&staged, vec![b'!'; wire.len() + 100]).expect("旧临时件");
    let path = store.write(&expected).expect("发布");
    assert!(!staged.exists());
    assert_eq!(std::fs::read_to_string(path).expect("原文"), wire);
    assert_eq!(
        SnapshotStore::open(&root)
            .expect("重开")
            .read(&op)
            .expect("重读"),
        expected
    );
    std::fs::remove_dir_all(root).expect("清理");
}

#[test]
fn duplicate_intent_keeps_first_owner_without_hiding_a_second_device_change() {
    let root = state_dir("two-devices");
    let at = Timestamp::from_unix_ms(42);
    let ledger = ConfigLedger::open(&root).expect("账本");
    for (id, actor) in [("first", "a"), ("second", "b"), ("first", "c")] {
        ledger
            .append_intent(
                &operation(id),
                actor,
                IntentKind::Device,
                &digest(actor),
                true,
                at,
            )
            .expect("意图");
    }
    let open = ConfigLedger::open(&root)
        .expect("重开")
        .scan_open()
        .expect("扫描");
    assert_eq!(
        open.iter()
            .map(|r| (r.operation_id.as_str(), r.actor.as_str()))
            .collect::<Vec<_>>(),
        [("first", "a"), ("second", "b")]
    );
    ledger
        .append_review(
            &operation("first"),
            "human:test",
            "已读回",
            TxOutcome::Restored,
            at,
        )
        .expect("结案");
    let open = ledger.scan_open().expect("只余第二项");
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].operation_id, "second");
    std::fs::remove_dir_all(root).expect("清理");
}
