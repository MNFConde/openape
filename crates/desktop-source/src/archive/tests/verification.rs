use super::*;

#[test]
fn verify_accepts_exact_entry_size_and_limits_declared_total_diagnostics() {
    let root = temp_dir("verify-manifest-bounds");
    let archive = sample_archive(&root, false);

    let exact = root.join("exact-entry");
    archive.export(&exact).unwrap();
    mutate_manifest(&exact, |manifest| {
        manifest["entries"][0]["size"] = json!(MAX_ENTRY_BYTES);
    });
    let report = ExperimentArchive::verify(&exact).unwrap();
    assert!(
        !report
            .invalid
            .iter()
            .any(|issue| issue.detail.contains("大小非法")),
        "{report:?}"
    );

    let overflow = root.join("total-overflow");
    archive.export(&overflow).unwrap();
    mutate_manifest(&overflow, |manifest| {
        manifest["entries"][0]["size"] = json!(MAX_ARCHIVE_BYTES + 1);
    });
    let report = ExperimentArchive::verify(&overflow).unwrap();
    assert_eq!(
        report
            .invalid
            .iter()
            .filter(|issue| issue.detail.contains("归档声明总大小"))
            .count(),
        1,
        "{report:?}"
    );
    assert!(report.tampered.is_empty(), "{report:?}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn verify_does_not_accept_partially_matching_entry() {
    let root = temp_dir("verify-partial-entry");
    let archive = sample_archive(&root, false);
    let output = root.join("archive");
    archive.export(&output).unwrap();
    mutate_manifest(&output, |manifest| {
        let entry = manifest["entries"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["path"].as_str() == Some(EVENTS_PATH))
            .unwrap();
        let size = entry["size"].as_u64().unwrap();
        entry["size"] = json!(size + 1);
    });
    let report = ExperimentArchive::verify(&output).unwrap();
    assert_eq!(report.events, 0, "{report:?}");
    assert!(
        report
            .tampered
            .iter()
            .any(|issue| issue.path == EVENTS_PATH && issue.detail.contains("大小不符")),
        "{report:?}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn verify_rejects_event_regression_and_cdfx_entry_gaps() {
    let root = temp_dir("verify-event-cdfx");
    let archive = sample_archive(&root, false);

    let events = root.join("events-regression");
    archive.export(&events).unwrap();
    let reversed = vec![
        ExperimentEvent::new(500_000, "stop"),
        ExperimentEvent::new(0, "start"),
    ];
    replace_entry(
        &events,
        EVENTS_PATH,
        &serde_json::to_vec(&reversed).unwrap(),
    );
    let report = ExperimentArchive::verify(&events).unwrap();
    assert!(
        report
            .invalid
            .iter()
            .any(|issue| issue.path == EVENTS_PATH && issue.detail.contains("事件时间倒退")),
        "{report:?}"
    );

    // 三类文件中只存在一类或缺少任一类都必须报告不完整。
    for role in ["cdfx_before", "cdfx_after", "cdfx_diff"] {
        for only in [true, false] {
            let folder = root.join(format!("{role}-{only}"));
            archive.export(&folder).unwrap();
            mutate_manifest(&folder, |manifest| {
                manifest["entries"].as_array_mut().unwrap().retain(|entry| {
                    let current = entry["role"].as_str().unwrap();
                    !current.starts_with("cdfx_") || (current == role) == only
                });
            });
            let report = ExperimentArchive::verify(&folder).unwrap();
            assert!(
                report
                    .invalid
                    .iter()
                    .any(|issue| issue.detail.contains("CDFX 条目不完整或重复")),
                "{role}, only={only}: {report:?}"
            );
        }
    }

    let bad_diff = root.join("bad-diff");
    archive.export(&bad_diff).unwrap();
    replace_entry(&bad_diff, CDFX_DIFF_PATH, b"not-json");
    let report = ExperimentArchive::verify(&bad_diff).unwrap();
    assert!(
        report
            .invalid
            .iter()
            .any(|issue| issue.path == CDFX_DIFF_PATH && issue.detail.contains("差异 JSON 无效")),
        "{report:?}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn verify_rechecks_project_dependencies_and_sticky_axis_support() {
    let root = temp_dir("verify-project-axis");
    let archive = sample_archive(&root, false);

    let dependencies = root.join("dependencies");
    archive.export(&dependencies).unwrap();
    replace_entry(
        &dependencies,
        PROJECT_PATH,
        b"schema_version = 1\na2l = \"dependencies/missing.a2l\"\n",
    );
    fs::write(dependencies.join("report/report.md"), b"changed report").unwrap();
    let report = ExperimentArchive::verify(&dependencies).unwrap();
    assert!(
        report
            .invalid
            .iter()
            .any(|issue| issue.path == PROJECT_PATH && issue.detail.contains("工程依赖")),
        "{report:?}"
    );

    let axes = root.join("axes");
    archive.export(&axes).unwrap();
    mutate_manifest(&axes, |manifest| {
        manifest["axis_references"] = json!([
            {"owner": "duplicate", "reference": "axis", "supported": true},
            {"owner": "duplicate", "reference": "axis", "supported": false},
        ]);
    });
    let report = ExperimentArchive::verify(&axes).unwrap();
    assert!(
        report.unsupported_axes.iter().any(|axis| {
            axis.owner == "duplicate" && axis.reference == "axis" && !axis.supported
        }),
        "{report:?}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn verify_keeps_all_tampered_paths() {
    let root = temp_dir("verify-multiple-tampered");
    let archive = sample_archive(&root, false);
    let output = root.join("archive");
    archive.export(&output).unwrap();
    fs::write(output.join("audit/write-audit.jsonl"), b"changed audit").unwrap();
    fs::write(output.join("report/report.md"), b"changed report").unwrap();
    let report = ExperimentArchive::verify(&output).unwrap();
    for path in ["audit/write-audit.jsonl", "report/report.md"] {
        assert!(
            report.tampered.iter().any(|issue| issue.path == path),
            "{report:?}"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn verify_rejects_symlink_root_and_manifest() {
    use std::os::unix::fs::symlink;

    let root = temp_dir("verify-symlink-root");
    let archive = sample_archive(&root, false);
    let output = root.join("archive");
    archive.export(&output).unwrap();
    let link = root.join("archive-link");
    symlink(&output, &link).unwrap();
    let error = ExperimentArchive::verify(&link).unwrap_err();
    assert!(error.contains("真实目录"), "{error}");
    fs::remove_dir_all(root).unwrap();

    let manifest_root = temp_dir("verify-symlink-manifest");
    let target = manifest_root.join("actual.json");
    fs::write(&target, b"{}").unwrap();
    symlink(&target, manifest_root.join(MANIFEST_FILE)).unwrap();
    let error = read_manifest_bytes(&manifest_root).unwrap_err();
    assert!(error.contains("必须是普通文件"), "{error}");
    fs::remove_dir_all(manifest_root).unwrap();
}
