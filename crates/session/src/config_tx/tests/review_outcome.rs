use super::*;

#[test]
fn unknown_device_review_stays_open_across_restart_until_a_terminal_review() {
    let dir = state_dir("unknown-review");
    let ledger = ConfigLedger::open(&dir).expect("账本");
    let at = Timestamp::from_unix_ms(9);
    let op = operation("pending-device");
    ledger
        .append_intent(&op, "alice", IntentKind::Device, &digest("new"), true, at)
        .expect("设备意图");
    ledger
        .append_result(
            &op,
            TxOutcome::Unknown,
            DeviceState::Unknown,
            None,
            "断开",
            at,
        )
        .expect("未确认");
    ledger
        .append_review(&op, "bob", "未取得独立读回", TxOutcome::Unknown, at)
        .expect("核查未决");
    let reopened = ConfigLedger::open(&dir).expect("重开");
    let open = reopened.scan_open().expect("启动扫描");
    assert_eq!(open.len(), 1, "核查不代表已经确认");
    assert_eq!(open[0].operation_id, op.as_str());
    assert!(open[0].reviewed);
    assert_eq!(open[0].last_outcome, Some(TxOutcome::Unknown));
    assert_eq!(open[0].last_device, Some(DeviceState::Unknown));
    reopened
        .append_review(&op, "bob", "独立读回确认已恢复", TxOutcome::Restored, at)
        .expect("终态");
    assert!(reopened.scan_open().expect("再次扫描").is_empty());
    std::fs::remove_dir_all(dir).expect("清理");
}
