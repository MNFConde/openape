use super::*;

fn full_editor() -> Editor {
    let mut editor = Editor::new(0);
    for index in 0..=256 {
        let symbol = format!("v{index}");
        editor
            .drafts
            .insert(symbol.clone(), values(&symbol, vec![0.0]));
        if index < 256 {
            editor.staged.push(values(&symbol, vec![1.0]));
        }
    }
    editor
}

#[test]
fn replacing_a_full_batch_item_is_atomic_in_both_orders() {
    let edit = |symbol: &str, value| p::CalibrationEdit {
        symbol: symbol.into(),
        values: vec![value],
    };
    for reverse in [false, true] {
        let mut editor = full_editor();
        let before = editor.snapshot();
        let mut edits = [edit("v256", 2.0), edit("v0", 0.0)];
        assert!(before.staged_preview(&edits[..1]).is_err());
        assert!(editor.stage("v256 = 2").is_err());
        assert_eq!(editor.snapshot(), before);
        if reverse {
            edits.reverse();
        }
        let preview = before.staged_preview(&edits).expect("整批替换");
        assert_eq!(preview.projected_items, 256);
        let text = edits
            .iter()
            .map(|item| format!("{} = {}", item.symbol, item.values[0]))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(editor.stage(&text), Ok(256));
        assert_eq!(editor.staged[0].symbol, "v1");
        assert_eq!(editor.staged.last().unwrap().symbol, "v256");
        assert_eq!(editor.staged_values("v256"), Some([2.0].as_slice()));
        assert!(editor.staged_values("v0").is_none());
    }
}

#[test]
fn commit_limit_and_parse_errors_use_the_original_line_number() {
    let editor = full_editor();
    let parse = |s: &str| parse_commit(s, &editor.drafts, &editor.metadata);
    let input = editor.staged_text();
    assert_eq!(parse(&input).unwrap().len(), 256);
    assert!(parse(&format!("{input}\nv256 = 1")).is_err());
    for symbol in ["", "bad name"] {
        let err = parse(&format!("v0 = 1\n\n{symbol} = 1")).unwrap_err();
        assert!(err.to_string().contains("第 3 行的符号有歧义"));
    }
}

#[test]
fn timeline_lists_exactly_the_first_thirty_two_changed_cells() {
    for count in [31, 32, 33] {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut editor = Editor::new(0).with_commits(tx);
        editor
            .drafts
            .insert("map".into(), values("map", vec![0.0; count]));
        let mut result = p::BatchWriteResult {
            committed: true,
            written: vec![p::WriteResponse::default()],
            ..Default::default()
        };
        let changed = [values("map", vec![1.0; count])];
        let headers = tonic::metadata::MetadataMap::new();
        editor.notify_commit(&headers, &result, &changed);
        let detail = rx.try_recv().unwrap();
        assert_eq!(detail.matches("map[").count(), count.min(32));
        assert_eq!(detail.contains("另有"), count > 32);
        if count > 32 {
            assert!(detail.contains("另有 1 处变更"));
        }
        result.written.push(p::WriteResponse::default());
        editor.notify_commit(&headers, &result, &changed);
        assert!(rx.try_recv().is_err(), "回执项数不符不能发布成功");
        result.written.pop();
        result.committed = false;
        editor.notify_commit(&headers, &result, &changed);
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn unit_and_preview_byte_limits_accept_exact_fit() {
    let mut response = tonic::Response::new(());
    let unit = "é".repeat(128);
    for raw in [unit.clone(), unit.clone() + "x"] {
        response.metadata_mut().insert_bin(
            "x-openape-unit-bin",
            MetadataValue::from_bytes(raw.as_bytes()),
        );
        assert_eq!(
            response_metadata(&response).unit(),
            if raw == unit { &unit } else { "" }
        );
    }
    let mut text = "a".repeat(MAX_PREVIEW_BYTES - 1);
    assert_eq!(push_preview_part(&mut text, "b"), Some(()));
    assert_eq!(push_preview_part(&mut text, "c"), None);
    assert_eq!(text.len(), MAX_PREVIEW_BYTES);
}

#[test]
fn signed_editor_request_hides_the_write_token() {
    let request = signed((), "sample-secret").unwrap();
    assert!(request.metadata().get(LEASE_HEADER).unwrap().is_sensitive());
    assert!(!format!("{request:?}").contains("sample-secret"));
}

#[test]
fn removing_then_adding_preserves_full_capacity() {
    let mut editor = full_editor();
    let edits = [
        p::CalibrationEdit {
            symbol: "v0".into(),
            values: vec![0.0],
        },
        p::CalibrationEdit {
            symbol: "v256".into(),
            values: vec![2.0],
        },
    ];
    let snapshot = editor.snapshot();
    assert_eq!(
        snapshot
            .staged_preview(&edits[..1])
            .unwrap()
            .projected_items,
        255
    );
    assert_eq!(
        snapshot.staged_preview(&edits).unwrap().projected_items,
        256
    );
    assert_eq!(editor.stage("v0 = 0\nv256 = 2"), Ok(256));
}

#[test]
fn ascii_errors_and_diff_summaries_use_user_visible_positions() {
    let error = ascii_values_from_text("", 2).unwrap_err();
    assert_eq!(error.index, 0);
    assert!(error.to_string().starts_with("第 1 项"));
    let editor = staged_editor();
    let summary = render_diff_summary(&[values("a", vec![1.0, 7.0])], &editor.drafts);
    assert!(summary.contains("修改 1"));
    assert!(summary.contains("省略 0 个中间变化"));
}

#[tokio::test]
async fn invalid_port_and_invalid_batch_sizes_are_rejected_before_connection() {
    let mut editor = staged_editor();
    assert_eq!(
        Editor::acquire_for_mcp(0).await.err().unwrap().text(),
        "主通道端口无效"
    );
    let size_error = "暂存批次为空或超过固定上限";
    for count in [0, 256, 257] {
        let edits = vec![values("a", vec![1.0]); count];
        let err = editor.prepare_batch_detailed(&edits).await.unwrap_err();
        assert_eq!(err.text() == size_error, count != 256);
    }
}

#[test]
fn failed_commit_records_failure_then_confirmed_rollback() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let editor = Editor::new(0).with_non_success_events(tx);
    let mut headers = tonic::metadata::MetadataMap::new();
    headers.insert_bin(p::RECOVERY_HEADER, MetadataValue::from_bytes(&[0, 1]));
    editor.notify_commit(
        &headers,
        &p::BatchWriteResult::default(),
        &[values("a", vec![2.0])],
    );
    assert_eq!(rx.try_recv().unwrap().outcome, TimelineOutcome::Failure);
    let rollback = rx.try_recv().unwrap();
    assert_eq!(rollback.outcome, TimelineOutcome::Rollback);
    assert!(rollback.detail.contains("已回写核对 1 项"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn invalid_read_values_identify_the_non_finite_cell() {
    let data = values("map", vec![0.0, f64::NAN]);
    assert!(
        validate_calibration_values(&data)
            .unwrap_err()
            .contains("第 2 个读取值")
    );
    assert_eq!(prepared_hex_bytes("  "), None);
    assert_eq!(prepared_hex_bytes("01 02"), Some(2));
}

#[test]
fn rejected_batch_without_unrestored_items_reports_none() {
    let items = [values("gain", vec![1.])];
    let error = render_commit(Default::default(), &Default::default(), &items).unwrap_err();
    assert!(error.text().lines().any(|line| line == "未恢复: 无"));
}
