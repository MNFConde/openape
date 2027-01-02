//! 协议输入在长度、结构和版本边界上的明确契约。
use openape_proto::{
    AssistedAction, WorkbenchPageOperation, validate_config_check_input, validate_view_action,
};

#[test]
fn config_text_limit_counts_both_utf8_bytes_and_unicode_scalars() {
    assert!(validate_config_check_input(&"x".repeat(65_536)).is_ok());
    assert!(validate_config_check_input(&"x".repeat(65_537)).is_err());
    assert!(validate_config_check_input(&"测".repeat(21_845)).is_ok());
    assert!(validate_config_check_input(&"测".repeat(21_846)).is_err());
    assert!(validate_config_check_input(" \t\r\n").is_ok());
    assert!(validate_config_check_input("\u{7f}").is_err());
}

#[test]
fn workbench_names_and_signal_ids_keep_inclusive_limits_and_reject_controls() {
    let page = |name: String| AssistedAction::WorkbenchPages {
        operation: WorkbenchPageOperation::AddPage,
        index: None,
        target: None,
        name: Some(name),
        id: None,
        move_item: None,
    };
    for (name, accepted) in [
        ("p".repeat(64), true),
        ("p".repeat(65), false),
        ("页".repeat(64), true),
        ("页".repeat(65), false),
        (" map".into(), false),
        ("map ".into(), false),
        ("map\n1".into(), false),
    ] {
        assert_eq!(validate_view_action(&page(name)).is_ok(), accepted);
    }

    let signal = |id: String| AssistedAction::WorkbenchSelection {
        operation: openape_proto::WorkbenchSelectionOperation::ToggleSignal,
        id: Some(id),
    };
    for (id, accepted) in [
        ("rpm".into(), true),
        ("x".repeat(256), true),
        ("x".repeat(257), false),
        ("\n".into(), false),
        (" ".into(), false),
        ("a b".into(), true),
    ] {
        assert_eq!(validate_view_action(&signal(id)).is_ok(), accepted);
    }
}

#[test]
fn page_and_selection_actions_reject_missing_or_extra_fields() {
    let base = AssistedAction::WorkbenchPages {
        operation: WorkbenchPageOperation::Snapshot,
        index: None,
        target: None,
        name: None,
        id: None,
        move_item: None,
    };
    assert!(validate_view_action(&base).is_ok());
    let with_extra = AssistedAction::WorkbenchPages {
        operation: WorkbenchPageOperation::Snapshot,
        index: Some(0),
        target: None,
        name: None,
        id: None,
        move_item: None,
    };
    assert!(validate_view_action(&with_extra).is_err());
    let no_id = AssistedAction::WorkbenchSelection {
        operation: openape_proto::WorkbenchSelectionOperation::ToggleSignal,
        id: None,
    };
    let id_on_snapshot = AssistedAction::WorkbenchSelection {
        operation: openape_proto::WorkbenchSelectionOperation::Snapshot,
        id: Some("rpm".into()),
    };
    assert!(validate_view_action(&no_id).is_err());
    assert!(validate_view_action(&id_on_snapshot).is_err());
}

#[test]
fn operation_and_task_identifiers_keep_ascii_and_length_contracts() {
    for (operation_id, accepted) in [
        ("a_-9".repeat(16), true),
        ("a".repeat(64), true),
        ("a".repeat(65), false),
        ("é".into(), false),
        ("a/b".into(), false),
    ] {
        let action = AssistedAction::AdapterConfigRollback {
            operation_id,
            expected_revision: 1,
        };
        assert_eq!(validate_view_action(&action).is_ok(), accepted);
    }
    for (task, accepted) in [
        (String::new(), true),
        ("aF09".repeat(8), true),
        ("a".repeat(31), false),
        ("g".repeat(32), false),
    ] {
        let action = AssistedAction::TaskHistory { before: 0, task };
        assert_eq!(validate_view_action(&action).is_ok(), accepted);
    }
}

#[test]
fn binding_reference_grammar_preserves_default_and_explicit_channels() {
    let check = |objects: &str| {
        validate_view_action(&AssistedAction::ProjectBindingPreview {
            channels: String::new(),
            objects: objects.into(),
        })
    };
    for (mapping, accepted) in [
        ("symbol".to_owned(), true),
        ("default/symbol".to_owned(), true),
        ("engine/symbol".to_owned(), true),
        ("/symbol".to_owned(), false),
        ("engine/".to_owned(), false),
        ("engine/a/b".to_owned(), false),
        ("engine/ symbol".to_owned(), false),
        ("engine/\nsymbol".to_owned(), false),
        (format!("engine/{}", "x".repeat(256)), true),
        (format!("engine/{}", "x".repeat(257)), false),
    ] {
        assert_eq!(
            check(&format!("{mapping}=target")).is_ok(),
            accepted,
            "{mapping:?}"
        );
    }
    assert!(check("one=a;one=b").is_err(), "同一源不可重复映射");
    assert!(check("one=a;two=a").is_ok(), "不同源可指向相同目标");
}

#[test]
fn feed_json_rejects_unknown_fields_and_line_limit_counts_newline() {
    use openape_proto::assist_feed::{
        SubscribeRequest, WireError, decode_json_line, encode_json_line,
    };

    let request = SubscribeRequest::new(None);
    let encoded = encode_json_line(&request, 57).expect("含换行符的精确预算");
    assert_eq!(encoded.len(), 57);
    assert_eq!(
        encode_json_line(&request, 56),
        Err(WireError::FrameTooLarge)
    );
    assert_eq!(
        decode_json_line::<SubscribeRequest>(&encoded, 57),
        Ok(request)
    );
    assert_eq!(
        decode_json_line::<SubscribeRequest>(
            br#"{"type":"subscribe","schema_version":1,"after_seq":null,"extra":true}"#,
            256,
        ),
        Err(WireError::InvalidJson)
    );
    // 传输层按行拆帧，第二个换行应单独作为空帧被拒绝。
    let mut input = encoded.clone();
    input.push(b'\n');
    let mut reader = openape_proto::assist_feed::JsonLine::new(57).expect("单帧上限");
    let (used, frame) = reader.push::<SubscribeRequest>(&input).expect("首帧");
    assert_eq!(used, encoded.len());
    assert_eq!(frame, Some(SubscribeRequest::new(None)));
    assert_eq!(
        reader.push::<SubscribeRequest>(&input[used..]),
        Err(WireError::InvalidJson)
    );
}
