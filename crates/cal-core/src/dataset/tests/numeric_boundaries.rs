use super::*;

#[test]
fn snapshot_aliases_at_high_addresses_preserve_width_and_diff_direction() {
    let left = dataset(
        SourceMode::WithA2l,
        vec![
            entry("trim", u32::MAX - 1, &[0x80, 0]),
            entry("alias", u32::MAX - 1, &[0x80]),
            entry("tail", u32::MAX, &[0xff]),
        ],
    );
    let right = dataset(
        SourceMode::WithA2l,
        vec![
            entry("tail", u32::MAX, &[0xff]),
            entry("trim", u32::MAX - 1, &[0x80]),
            entry("alias", u32::MAX - 1, &[0x81]),
        ],
    );
    let restored = Dataset::from_json(&left.to_json()).expect("高地址快照");
    assert_eq!(
        restored
            .get(&symbol("tail"))
            .expect("末字节")
            .address()
            .get(),
        u32::MAX
    );
    let duplicate = Dataset::new(
        SourceMode::WithA2l,
        Timestamp::from_unix_ms(1),
        vec![entry("alias", 0, &[1]), entry("alias", u32::MAX, &[2])],
    );
    assert!(matches!(
        duplicate,
        Err(DatasetError::DuplicateSymbol { .. })
    ));
    let changes = diff(&restored, &right).expect("同一语义");
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[0].symbol().as_str(), "alias");
    assert_eq!(changes[0].left(), Some(&[0x80][..]));
    assert_eq!(changes[0].right(), Some(&[0x81][..]));
    assert_eq!(changes[1].symbol().as_str(), "trim");
    assert_eq!(changes[1].address().get(), u32::MAX - 1);
    assert_eq!(changes[1].left(), Some(&[0x80, 0][..]));
    assert_eq!(changes[1].right(), Some(&[0x80][..]));
    let other = dataset(SourceMode::ElfOnly, right.entries().to_vec());
    assert!(matches!(
        diff(&right, &other),
        Err(DatasetError::ModeMismatch { .. })
    ));
}
