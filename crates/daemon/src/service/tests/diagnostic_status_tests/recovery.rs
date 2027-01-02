use super::*;

#[test]
fn unrestored_identifiers_are_matched_against_validated_inputs() {
    let inputs = vec![
        (variable("engine.speed_limit", 0x1000), vec![0]),
        (variable("engine.limit", 0x2000), vec![0]),
    ];
    let raw = vec![
        "engine.speed_limit @ 0x00001000: /home/private/snapshot denied".to_owned(),
        "engine.limit @ 0x00002000: token=private-token".to_owned(),
        "/home/private/arbitrary path".to_owned(),
    ];
    assert_eq!(
        public_unrestored_items(&raw, &inputs),
        vec![
            "engine.speed_limit @ 0x00001000".to_owned(),
            "engine.limit @ 0x00002000".to_owned(),
            "未报告可公开的未恢复项".to_owned(),
        ]
    );
}

#[test]
fn public_unrestored_prefix_truncates_only_above_160_bytes() {
    let address = Address::new(0x1000);
    let suffix = format!(" @ {address}");

    let exact_symbol = "a".repeat(160 - suffix.len());
    let exact_prefix = format!("{exact_symbol} @ {address}");
    assert_eq!(exact_prefix.len(), 160);
    assert_eq!(
        public_unrestored_items(
            std::slice::from_ref(&exact_prefix),
            &[(variable(&exact_symbol, address.get()), vec![0])],
        ),
        vec![exact_prefix]
    );

    let over_symbol = "b".repeat(161 - suffix.len());
    let over_prefix = format!("{over_symbol} @ {address}");
    assert_eq!(over_prefix.len(), 161);
    let expected = format!("{}…", over_prefix.chars().take(160).collect::<String>());
    assert_eq!(
        public_unrestored_items(
            std::slice::from_ref(&over_prefix),
            &[(variable(&over_symbol, address.get()), vec![0])],
        ),
        vec![expected]
    );
}

#[test]
fn rollback_failure_transaction_id_accepts_ninety_six_and_falls_back_outside() {
    let unrestored = vec!["public failure".to_owned()];
    let result = proto::BatchWriteResult {
        committed: false,
        failure: "failed".to_owned(),
        unrestored: unrestored.clone(),
        ..Default::default()
    };
    let exact = "a".repeat(96);
    let overlong = "b".repeat(97);
    for (transaction, expected) in [
        ("", "write_batch"),
        (exact.as_str(), exact.as_str()),
        (overlong.as_str(), "write_batch"),
        ("tx_bad", "write_batch"),
    ] {
        let diagnostic = batch_failure_diagnostic(&result, transaction, &unrestored)
            .expect("应构造回滚失败诊断");
        assert_eq!(diagnostic.target().map(Target::id), Some(expected));
        assert_eq!(
            diagnostic.detail("batch_no"),
            (expected != "write_batch").then_some(expected)
        );
    }
}
