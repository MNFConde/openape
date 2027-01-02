use super::*;

#[test]
fn experiment_info_defaults_and_equal_nonzero_window_are_valid() {
    let info = ExperimentInfo::new("车A", "怠速", "B-01");
    assert_eq!(info.started_at_unix_ms, 0);
    assert_eq!(info.finished_at_unix_ms, 0);
    assert!(ExperimentArchive::new(info.with_window(1_000, 1_000)).is_ok());
}

#[test]
fn cdfx_prefers_symbol_diff_when_only_one_side_has_instances() {
    let xml = b"<MSRSW><SW-INSTANCE><SHORT-NAME>n_max</SHORT-NAME><SW-VALUES-PHYS><V>1</V></SW-VALUES-PHYS></SW-INSTANCE></MSRSW>";
    let empty: &[u8] = b"";
    for (before, after) in [(xml.as_slice(), empty), (empty, xml.as_slice())] {
        let diff = CdfxDiff::compute(before, after);
        assert_eq!(diff.changes.len(), 1, "{diff:?}");
        assert_eq!(diff.changes[0].symbol, "n_max", "{diff:?}");
        assert_eq!(
            CdfxPair::new(before, after).unwrap_err(),
            "前后 CDFX 不能为空"
        );
    }
}

#[test]
fn axis_reference_merge_uses_both_identity_fields_and_sticky_support() {
    let mut archive = ExperimentArchive::new(sample_info()).unwrap();
    archive.add_axis_reference("one", "axis", true).unwrap();
    archive.add_axis_reference("one", "axis", true).unwrap();
    assert_eq!(archive.axis_references.len(), 1);
    archive.add_axis_reference("one", "other", true).unwrap();
    archive.add_axis_reference("two", "axis", true).unwrap();
    assert_eq!(
        archive.axis_references,
        vec![
            AxisReference::new("one", "axis", true),
            AxisReference::new("one", "other", true),
            AxisReference::new("two", "axis", true),
        ]
    );

    for (first, second) in [(true, false), (false, true)] {
        let mut archive = ExperimentArchive::new(sample_info()).unwrap();
        archive.add_axis_reference("map", "axis", first).unwrap();
        archive.add_axis_reference("map", "axis", second).unwrap();
        assert_eq!(
            archive.axis_references,
            vec![AxisReference::new("map", "axis", false)]
        );
    }
}

#[test]
fn cdfx_xml_parser_handles_processing_instructions_and_short_name_depth() {
    let empty: &[u8] = b"";
    let pi = b"<SW-INSTANCE><?pi?><SHORT-NAME>pi_ok</SHORT-NAME><SW-VALUES-PHYS><V>1</V></SW-VALUES-PHYS></SW-INSTANCE>";
    let diff = CdfxDiff::compute(pi, empty);
    assert_eq!(diff.changes.len(), 1, "{diff:?}");
    assert_eq!(diff.changes[0].symbol, "pi_ok", "{diff:?}");

    let top_level = b"<SW-INSTANCE><SHORT-NAME>top_ok</SHORT-NAME><SW-VALUES-PHYS><V>1</V></SW-VALUES-PHYS></SW-INSTANCE>";
    let diff = CdfxDiff::compute(top_level, empty);
    assert_eq!(diff.changes.len(), 1, "{diff:?}");
    assert_eq!(diff.changes[0].symbol, "top_ok", "{diff:?}");

    let malformed = b"<SHORT-NAME>orphan</SHORT-NAME>";
    assert!(CdfxDiff::compute(malformed, malformed).changes.is_empty());
}

#[test]
fn cdfx_xml_parser_keeps_value_boundaries_and_rejects_false_instances() {
    let empty: &[u8] = b"";
    let wrapped_value = b"<SW-INSTANCE><SHORT-NAME>kp</SHORT-NAME><SW-VALUES-PHYS><V>1</V><SW-VALUE-CONT></SW-VALUE-CONT><V>2</V></SW-VALUES-PHYS></SW-INSTANCE>";
    let diff = CdfxDiff::compute(wrapped_value, empty);
    assert_eq!(diff.changes.len(), 1, "{diff:?}");
    assert_eq!(diff.changes[0].symbol, "kp", "{diff:?}");
    assert_eq!(diff.changes[0].before.as_deref(), Some("1, 2"), "{diff:?}");

    let cases: &[&[u8]] = &[
        b"<SW-VALUES-PHYS><V>1</V></SW-VALUES-PHYS>",
        b"<SW-INSTANCE><SHORT-NAME>kp</SHORT-NAME><SW-VALUES-PHYS><X>1</X></V></SW-VALUES-PHYS></SW-INSTANCE>",
        b"<SW-INSTANCE><SHORT-NAME>kp</SHORT-NAME><SW-VALUES-PHYS></SW-VALUES-PHYS></SW-INSTANCE>",
    ];
    for xml in cases {
        let diff = CdfxDiff::compute(xml, empty);
        assert_eq!(diff.changes.len(), 1, "{diff:?}");
        assert_eq!(diff.changes[0].symbol, "line 1", "{diff:?}");
    }

    let cross_tag = b"<SW-INSTANCE><SHORT-NAME>kp</SHORT-NAME><X><V>1</V></X><SW-VALUES-PHYS><V>2</V></SW-VALUES-PHYS></SW-INSTANCE>";
    let diff = CdfxDiff::compute(cross_tag, empty);
    assert_eq!(diff.changes.len(), 1, "{diff:?}");
    assert_eq!(diff.changes[0].symbol, "kp", "{diff:?}");
    assert_eq!(diff.changes[0].before.as_deref(), Some("2"), "{diff:?}");
}

#[test]
fn cdfx_line_fallback_keeps_the_first_line() {
    let diff = CdfxDiff::compute(b"first\nsame\n", b"changed\nsame\n");
    assert_eq!(diff.changes.len(), 1, "{diff:?}");
    assert_eq!(diff.changes[0].symbol, "line 1", "{diff:?}");
    assert_eq!(diff.changes[0].before.as_deref(), Some("first"));
    assert_eq!(diff.changes[0].after.as_deref(), Some("changed"));
}

#[test]
fn manifest_and_checksum_failures_keep_exact_first_line_and_type_checks() {
    let root = temp_dir("manifest-file-kind");
    fs::create_dir(root.join(MANIFEST_FILE)).unwrap();
    let error = read_manifest_bytes(&root).unwrap_err();
    assert_eq!(
        error,
        format!("{} 必须是普通文件", root.join(MANIFEST_FILE).display())
    );
    fs::remove_dir_all(root).unwrap();

    let error = parse_checksums(b"missing separator\n").unwrap_err();
    assert!(error.contains("第 1 行"), "{error}");
    let invalid_path = format!("{}  ../outside\n", "0".repeat(64));
    let error = parse_checksums(invalid_path.as_bytes()).unwrap_err();
    assert!(error.contains("第 1 行"), "{error}");

    assert!(!is_sha256(&"g".repeat(64)));
    assert!(!is_sha256(&"a".repeat(63)));
    assert!(is_sha256(&"a".repeat(64)));
}

#[test]
fn recording_summary_checks_time_order_and_exact_row_differences() {
    let root = temp_dir("recording-order");
    let backward = root.join("backward.mf4");
    let mut writer =
        Writer::create_with_units(&backward, &[ChannelSpec::new("rpm")], &["rpm"]).unwrap();
    writer.write_row(1.0, &[1.0]).unwrap();
    writer.write_row(0.0, &[2.0]).unwrap();
    writer.finish().unwrap();
    let error = summarize_mf4(&backward, "backward.mf4", ArchiveKind::ReplayReport).unwrap_err();
    assert!(error.contains("时间倒退"), "{error}");

    let equal = root.join("equal.mf4");
    let mut writer =
        Writer::create_with_units(&equal, &[ChannelSpec::new("rpm")], &["rpm"]).unwrap();
    writer.write_row(0.0, &[1.0]).unwrap();
    writer.write_row(0.0, &[2.0]).unwrap();
    writer.finish().unwrap();
    assert_eq!(
        summarize_mf4(&equal, "equal.mf4", ArchiveKind::ReplayReport)
            .unwrap()
            .rows,
        2
    );
    fs::remove_dir_all(root).unwrap();

    let expected = RecordingSummary {
        path: "run.mf4".into(),
        channels: vec!["rpm".into()],
        units: vec!["rpm".into()],
        rows: 2,
        first_time_us: Some(0),
        last_time_us: Some(1),
    };
    let mut actual = expected.clone();
    actual.rows = 1;
    actual.last_time_us = Some(0);
    let detail = recording_mismatch(&expected, &actual);
    assert!(detail.contains("行数清单 2，实测 1"), "{detail}");
}

#[test]
fn archive_payload_limit_accepts_exactly_the_maximum_entry_count() {
    let mut archive = ExperimentArchive::new(sample_info()).unwrap();
    for index in 0..(MAX_ENTRIES - 1) {
        archive
            .add_report(format!("report-{index}.md"), b"x".to_vec())
            .unwrap();
    }
    assert_eq!(archive.build_payloads().unwrap().len(), MAX_ENTRIES);
    let root = temp_dir("archive-entry-limit");
    let output = root.join("archive");
    archive.export(&output).unwrap();
    let verification = ExperimentArchive::verify(&output).unwrap();
    assert!(verification.integrity_ok(), "{verification:?}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn verify_rejects_non_directory_root_reserved_manifest_entries_and_zero_size() {
    let root = temp_dir("verify-manifest-entries");
    let file = root.join("not-a-directory");
    fs::write(&file, b"x").unwrap();
    let error = ExperimentArchive::verify(&file).unwrap_err();
    assert!(error.contains("真实目录"), "{error}");

    let mut archive = ExperimentArchive::new(sample_info()).unwrap();
    archive.add_report("original.md", b"x").unwrap();
    let output = root.join("archive");
    archive.export(&output).unwrap();
    let manifest_path = output.join(MANIFEST_FILE);
    let original: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();

    let mut reserved = original.clone();
    reserved["entries"].as_array_mut().unwrap().push(json!({
        "path": MANIFEST_FILE,
        "role": "report",
        "size": 1,
        "sha256": "0".repeat(64),
    }));
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&reserved).unwrap(),
    )
    .unwrap();
    let verification = ExperimentArchive::verify(&output).unwrap();
    assert!(
        verification
            .invalid
            .iter()
            .any(|issue| issue.detail.contains("占用保留路径")),
        "{verification:?}"
    );

    let mut empty = original;
    empty["entries"].as_array_mut().unwrap().push(json!({
        "path": "report/empty.md",
        "role": "report",
        "size": 0,
        "sha256": "0".repeat(64),
    }));
    fs::write(&manifest_path, serde_json::to_vec_pretty(&empty).unwrap()).unwrap();
    let verification = ExperimentArchive::verify(&output).unwrap();
    assert!(
        verification
            .invalid
            .iter()
            .any(|issue| issue.detail.contains("大小非法：0")),
        "{verification:?}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn validation_rejects_event_regression_and_empty_cdfx_side() {
    let mut archive = ExperimentArchive::new(sample_info()).unwrap();
    archive.events.push(ExperimentEvent::new(10, "first"));
    archive.events.push(ExperimentEvent::new(5, "second"));
    let error = archive.validate().unwrap_err();
    assert!(error.contains("事件时间倒退"), "{error}");

    for (before, after) in [
        (Vec::new(), b"after".to_vec()),
        (b"before".to_vec(), Vec::new()),
    ] {
        let mut archive = ExperimentArchive::new(sample_info()).unwrap();
        archive.cdfx = Some(CdfxPair {
            before,
            after,
            diff: CdfxDiff {
                changes: Vec::new(),
            },
        });
        let error = archive.validate().unwrap_err();
        assert!(error.contains("前后 CDFX 不能为空"), "{error}");
    }

    assert!(path_conflicts("parent/child", "parent"));
    assert!(path_conflicts("parent", "parent/child"));
    let exact_checksum_limit = vec![b'x'; MAX_CHECKSUM_BYTES as usize];
    assert!(check_checksum_size(&exact_checksum_limit).is_ok());
}
