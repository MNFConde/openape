use super::*;

#[test]
fn batch_reference_requires_bounded_public_identifier() {
    let limit = "a".repeat(96);
    for (id, expected) in [
        ("", None),
        ("bad/name", None),
        (&"a".repeat(97), None),
        (&limit, Some(limit.as_str())),
    ] {
        let mut metadata = tonic::metadata::MetadataMap::new();
        metadata.insert(p::TRANSACTION_HEADER, id.parse().unwrap());
        let diagnostic = rollback_failure_diagnostic(&metadata, &[], &["gain".into()]);
        assert_eq!(diagnostic.detail("batch_no"), expected);
    }
}

#[test]
fn range_message_uses_public_name_and_one_based_position() {
    let limit = "a".repeat(160);
    for (name, public) in [
        ("", "标定量"),
        ("bad/name", "标定量"),
        (&"a".repeat(161), "标定量"),
        (&limit, limit.as_str()),
    ] {
        let diagnostic = local_range_diagnostic(name, 2, 4., Some(0.), Some(3.), "[0, 3]");
        assert_eq!(
            diagnostic.message(),
            format!("{public} 第 3 个值 4 超出量程 [0, 3]")
        );
    }
}
