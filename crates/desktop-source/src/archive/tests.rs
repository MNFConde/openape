use super::*;
use super::{
    manifest::{format_checksums, parse_checksums},
    recording::summarize_mf4,
    verify::walk_files,
};
use crate::package::Destination;
use crate::portable::PortableFile;
use openape_format_mf4::{ChannelSpec, Reader, Writer};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[test]
fn archive_publish_rechecks_missing_and_empty_targets() {
    let root = temp_dir("publish-race");
    let staging = root.join("staging");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("payload"), b"pending").unwrap();
    let target = root.join("target");

    let initial = Destination::Archive.prepare(&target).unwrap();
    fs::create_dir(&target).unwrap();
    let error = initial.publish(&staging).unwrap_err();
    assert!(
        matches!(&error, crate::package::PackageError::Created(Destination::Archive, path) if path == &target)
    );
    assert!(error.to_string().contains("被创建"), "{error}");
    assert!(fs::read_dir(&target).unwrap().next().is_none());

    let initial = Destination::Archive.prepare(&target).unwrap();
    fs::remove_dir(&target).unwrap();
    let error = initial.publish(&staging).unwrap_err();
    assert!(
        matches!(&error, crate::package::PackageError::Removed(Destination::Archive, path) if path == &target)
    );
    assert!(error.to_string().contains("被移除"), "{error}");
    assert!(!target.exists());
    assert_eq!(fs::read(staging.join("payload")).unwrap(), b"pending");
    fs::remove_dir_all(root).unwrap();
}

fn temp_dir(label: &str) -> PathBuf {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "openape-archive-{label}-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&path).unwrap();
    path
}

fn sample_info() -> ExperimentInfo {
    ExperimentInfo::new("车A", "怠速", "B-01")
        .with_identifier("exp-001")
        .with_window(1_000, 2_000)
        .with_software("0.5.0-test")
        .with_version("daemon", "0.5.0")
        .with_vin("VIN12345678901234")
        .with_device_serial("SER-999")
        .with_operator("alice")
}

#[test]
fn only_replay_reports_accept_nan_as_missing_and_neither_accepts_infinity() {
    let root = temp_dir("missing-samples");
    for (name, value) in [
        ("nan.mf4", f64::NAN),
        ("inf.mf4", f64::INFINITY),
        ("neg.mf4", f64::NEG_INFINITY),
    ] {
        let path = root.join(name);
        let mut writer =
            Writer::create_with_units(&path, &[ChannelSpec::new("rpm")], &["rpm"]).unwrap();
        writer.write_row(0., &[value]).unwrap();
        writer.finish().unwrap();
        assert_eq!(
            summarize_mf4(&path, name, ArchiveKind::ReplayReport).is_ok(),
            value.is_nan()
        );
        assert!(summarize_mf4(&path, name, ArchiveKind::ReproducibleExperiment).is_err());
    }
    fs::remove_dir_all(root).unwrap();
}

fn sample_mf4(root: &Path) -> Vec<u8> {
    let path = root.join("source-window.mf4");
    let channels = [ChannelSpec::new("rpm"), ChannelSpec::new("temp")];
    let mut writer = Writer::create_with_units(&path, &channels, &["rpm", "°C"]).unwrap();
    writer.write_row(0.0, &[1000.0, 20.0]).unwrap();
    writer.write_row(0.5, &[1500.0, 21.5]).unwrap();
    writer.write_row(1.0, &[2000.0, 23.0]).unwrap();
    writer.finish().unwrap();
    fs::read(path).unwrap()
}

fn sample_cdfx(value: &str, with_axis_reference: bool) -> String {
    let axis = if with_axis_reference {
        "<SW-AXIS-CONTS><SW-INSTANCE-REF>cal_axis_x</SW-INSTANCE-REF></SW-AXIS-CONTS>"
    } else {
        ""
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <MSRSW><SHORT-NAME>sample</SHORT-NAME><CATEGORY>CALIBRATION</CATEGORY><SW-SYSTEMS><SW-SYSTEM><SHORT-NAME>Engine</SHORT-NAME><CATEGORY>ECU</CATEGORY><SW-INSTANCE-SPEC><SW-INSTANCE-TREE><SHORT-NAME>Calibration</SHORT-NAME>\
             <SW-INSTANCE><SHORT-NAME>n_max</SHORT-NAME><CATEGORY>VALUE</CATEGORY><SW-VALUE-CONT><UNIT-DISPLAY-NAME>rpm</UNIT-DISPLAY-NAME><SW-VALUES-PHYS><V>{value}</V></SW-VALUES-PHYS></SW-VALUE-CONT></SW-INSTANCE>\
             <SW-INSTANCE><SHORT-NAME>kf_curve</SHORT-NAME><CATEGORY>CURVE</CATEGORY>{axis}<SW-VALUE-CONT><SW-VALUES-PHYS><V>1.0</V><V>1.5</V><V>2.0</V></SW-VALUES-PHYS></SW-VALUE-CONT></SW-INSTANCE>\
             </SW-INSTANCE-TREE></SW-INSTANCE-SPEC></SW-SYSTEM></SW-SYSTEMS></MSRSW>\n"
    )
}

fn sample_archive(root: &Path, with_axis_reference: bool) -> ExperimentArchive {
    let mut archive = ExperimentArchive::new(sample_info()).unwrap();
    archive.add_recording("run.mf4", sample_mf4(root)).unwrap();
    let mut event = ExperimentEvent::new(0, "start");
    event.source = "人工".into();
    event.target = "exp-001".into();
    event.detail = "secret s3cr3t".into();
    archive.add_event(event).unwrap();
    let mut stop = ExperimentEvent::new(500_000, "stop");
    stop.before = Some("1".into());
    stop.after = Some("2".into());
    archive.add_event(stop).unwrap();
    archive
        .set_cdfx(
            sample_cdfx("6500", false).into_bytes(),
            sample_cdfx("6600", with_axis_reference).into_bytes(),
        )
        .unwrap();
    let project = PortableProject::new(
        "schema_version = 1\na2l = \"dependencies/ecu.a2l\"\n",
        vec![PortableFile::new(
            "dependencies/ecu.a2l",
            DependencyKind::A2l,
            b"ASAP2\n".to_vec(),
        )],
    )
    .unwrap();
    archive.add_project(&project).unwrap();
    archive
        .add_dependency("notes.dbc", b"VERSION \"\"\n".to_vec())
        .unwrap();
    archive
        .add_script(
            "check.lua",
            b"local token = \"s3cr3t\"\nprint(token)\n".to_vec(),
        )
        .unwrap();
    archive
        .add_audit(
            "write-audit.jsonl",
            b"{\"actor\":\"alice\",\"token\":\"tok123\",\"note\":\"s3cr3t\"}\n".to_vec(),
        )
        .unwrap();
    archive
        .add_report("report.md", b"# Report\nsecret s3cr3t\n".to_vec())
        .unwrap();
    if with_axis_reference {
        archive
            .add_axis_reference("map", "cal_axis_y", false)
            .unwrap();
    }
    archive
}

fn sample_reproducible_input(
    root: &Path,
    with_axis_reference: bool,
) -> ReproducibleExperimentInput {
    let project = PortableProject::new(
        "schema_version = 1\na2l = \"dependencies/ecu.a2l\"\n",
        vec![PortableFile::new(
            "dependencies/ecu.a2l",
            DependencyKind::A2l,
            b"ASAP2\n".to_vec(),
        )],
    )
    .unwrap();
    ReproducibleExperimentInput {
        info: sample_info(),
        recordings: vec![ExperimentArtifact::new("run.mf4", sample_mf4(root))],
        events: vec![
            ExperimentEvent::new(0, "start"),
            ExperimentEvent::new(500_000, "stop"),
        ],
        cdfx_before: sample_cdfx("6500", false).into_bytes(),
        cdfx_after: sample_cdfx("6600", with_axis_reference).into_bytes(),
        project,
        dependencies: vec![ExperimentArtifact::new(
            "notes.dbc",
            b"VERSION \"\"\n".to_vec(),
        )],
        scripts: vec![ExperimentArtifact::new(
            "check.lua",
            b"print(\"ok\")\n".to_vec(),
        )],
        audits: vec![ExperimentArtifact::new(
            "write-audit.jsonl",
            b"{\"ok\":true}\n".to_vec(),
        )],
        reports: vec![ExperimentArtifact::new("report.md", b"# Report\n".to_vec())],
        axis_references: Vec::new(),
    }
}

fn read_sums(root: &Path) -> BTreeMap<String, String> {
    parse_checksums(&fs::read(root.join(CHECKSUM_FILE)).unwrap()).unwrap()
}

fn write_sums(root: &Path, sums: &BTreeMap<String, String>) {
    fs::write(root.join(CHECKSUM_FILE), format_checksums(sums)).unwrap();
}

fn mutate_manifest(root: &Path, mutate: impl FnOnce(&mut Value)) {
    let path = root.join(MANIFEST_FILE);
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    mutate(&mut manifest);
    let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    fs::write(&path, &bytes).unwrap();
    let mut sums = read_sums(root);
    sums.insert(MANIFEST_FILE.to_owned(), sha256_hex(&bytes));
    write_sums(root, &sums);
}

fn replace_entry(root: &Path, path: &str, bytes: &[u8]) {
    fs::write(root.join(path), bytes).unwrap();
    let sha = sha256_hex(bytes);
    mutate_manifest(root, |manifest| {
        let entries = manifest["entries"].as_array_mut().unwrap();
        let entry = entries
            .iter_mut()
            .find(|entry| entry["path"].as_str() == Some(path))
            .unwrap();
        entry["size"] = Value::from(bytes.len() as u64);
        entry["sha256"] = Value::from(sha.clone());
    });
    let mut sums = read_sums(root);
    sums.insert(path.to_owned(), sha);
    write_sums(root, &sums);
}

fn walk_archive(root: &Path) -> BTreeSet<String> {
    let (files, issues) = walk_files(root).unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    files
}

#[test]
fn round_trips_and_reopens_in_independent_directory() {
    let root = temp_dir("roundtrip");
    let archive = sample_archive(&root, false);
    let out = root.join("archive");
    archive.export(&out).unwrap();
    fs::remove_file(root.join("source-window.mf4")).unwrap();

    let report = ExperimentArchive::verify(&out).unwrap();
    assert!(report.ok(), "{report:?}");
    assert!(!report.redacted);
    assert_eq!(report.events, 2);
    assert_eq!(report.info.vehicle, "车A");
    assert_eq!(report.info.condition, "怠速");
    assert_eq!(report.info.batch, "B-01");
    assert_eq!(
        report.info.versions.get("daemon").map(String::as_str),
        Some("0.5.0")
    );
    assert_eq!(
        report.cdfx_changes,
        archive.cdfx().unwrap().diff.changes.len()
    );
    assert!(report.missing.is_empty());
    assert!(report.tampered.is_empty());
    assert!(report.invalid.is_empty());
    assert!(report.unsupported_axes.is_empty());
    let recording = &report.recordings[0];
    assert_eq!(recording.path, "recordings/run.mf4");
    assert_eq!(recording.channels, ["rpm", "temp"]);
    assert_eq!(recording.units, ["rpm", "°C"]);
    assert_eq!(recording.rows, 3);
    assert_eq!(recording.first_time_us, Some(0));
    assert_eq!(recording.last_time_us, Some(1_000_000));

    let sums = fs::read_to_string(out.join(CHECKSUM_FILE)).unwrap();
    assert!(sums.contains("manifest.json"));
    assert!(sums.contains("recordings/run.mf4"));

    let reopened = ExperimentArchive::open(&out).unwrap();
    assert_eq!(reopened.info, archive.info);
    assert_eq!(reopened.events, archive.events);
    assert_eq!(reopened.cdfx(), archive.cdfx());
    assert_eq!(
        reopened.file("recordings/run.mf4").unwrap().bytes,
        archive.file("recordings/run.mf4").unwrap().bytes
    );
    assert_eq!(
        reopened.file("project.toml").unwrap().bytes,
        b"schema_version = 1\na2l = \"dependencies/ecu.a2l\"\n"
    );
    for path in [
        "dependencies/ecu.a2l",
        "dependencies/notes.dbc",
        "scripts/check.lua",
        "audit/write-audit.jsonl",
        "report/report.md",
    ] {
        assert!(reopened.file(path).is_some(), "重开缺少 {path}");
    }

    let moved = root.join("moved-elsewhere");
    fs::rename(&out, &moved).unwrap();
    let moved_report = ExperimentArchive::verify(&moved).unwrap();
    assert!(moved_report.ok(), "{moved_report:?}");
    assert_eq!(moved_report.recordings, report.recordings);
    let moved_archive = ExperimentArchive::open(&moved).unwrap();
    assert_eq!(moved_archive.cdfx(), archive.cdfx());
    let reader = Reader::open(&moved.join("recordings/run.mf4")).unwrap();
    let rows = reader.rows().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].timestamp_us, 500_000);
    assert_eq!(rows[1].values, [1500.0, 21.5]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn builds_and_strictly_verifies_reproducible_experiment() {
    let root = temp_dir("reproducible-roundtrip");
    let archive = sample_reproducible_input(&root, false).build().unwrap();
    assert_eq!(archive.kind(), ArchiveKind::ReproducibleExperiment);
    let out = root.join("archive");
    archive.export(&out).unwrap();

    let manifest: Value =
        serde_json::from_slice(&fs::read(out.join(MANIFEST_FILE)).unwrap()).unwrap();
    assert_eq!(manifest["schema_version"], json!(SCHEMA_VERSION));
    assert_eq!(manifest["kind"], json!("reproducible_experiment"));

    let report = ExperimentArchive::verify(&out).unwrap();
    assert_eq!(report.schema_version, SCHEMA_VERSION);
    assert_eq!(report.kind, ArchiveKind::ReproducibleExperiment);
    assert!(report.ok(), "{report:?}");
    assert!(report.reproducible_ok(), "{report:?}");
    let strict = ExperimentArchive::verify_reproducible(&out).unwrap();
    assert!(strict.reproducible_ok(), "{strict:?}");

    let reopened = ExperimentArchive::open(&out).unwrap();
    assert_eq!(reopened.kind(), ArchiveKind::ReproducibleExperiment);
    assert_eq!(reopened.events.len(), 2);
    assert!(reopened.file("project.toml").is_some());
    assert!(reopened.file("dependencies/ecu.a2l").is_some());
    assert!(reopened.file("scripts/check.lua").is_some());
    assert!(reopened.file("audit/write-audit.jsonl").is_some());
    assert!(reopened.file("report/report.md").is_some());

    let redacted = archive.redacted(&Redaction::new()).unwrap();
    assert_eq!(redacted.kind(), ArchiveKind::ReproducibleExperiment);
    let redacted_out = root.join("redacted");
    redacted.export(&redacted_out).unwrap();
    assert!(
        ExperimentArchive::verify_reproducible(&redacted_out)
            .unwrap()
            .reproducible_ok()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_incomplete_or_inconsistent_reproducible_inputs() {
    let root = temp_dir("reproducible-input");
    let base = sample_reproducible_input(&root, false);

    let mut input = base.clone();
    input.recordings.clear();
    assert!(input.build().unwrap_err().contains("缺少 MF4 录制"));

    let mut input = base.clone();
    input.events.clear();
    assert!(input.build().unwrap_err().contains("缺少时间轴事件"));

    let mut input = base.clone();
    input.cdfx_before.clear();
    assert!(input.build().unwrap_err().contains("CDFX"));

    let mut input = base.clone();
    input.cdfx_before = b"<SW-AXIS-CONTS>".to_vec();
    assert!(input.build().unwrap_err().contains("CDFX"));

    let mut input = base.clone();
    input.project = PortableProject::new("schema_version = 1\n", Vec::new()).unwrap();
    input.dependencies.clear();
    assert!(input.build().unwrap_err().contains("缺少工程依赖"));

    let mut input = base.clone();
    input.scripts.clear();
    assert!(input.build().unwrap_err().contains("缺少脚本"));

    let mut input = base.clone();
    input.audits.clear();
    assert!(input.build().unwrap_err().contains("缺少审计"));

    let mut input = base.clone();
    input.reports.clear();
    assert!(input.build().unwrap_err().contains("缺少报告"));

    let mut input = base.clone();
    input.info.experiment_id.clear();
    assert!(input.build().unwrap_err().contains("缺少试验编号"));

    let mut input = base.clone();
    input.info.started_at_unix_ms = 0;
    assert!(input.build().unwrap_err().contains("缺少试验开始时间"));

    let mut input = base.clone();
    input.info.finished_at_unix_ms = 0;
    assert!(input.build().unwrap_err().contains("缺少试验结束时间"));

    let mut input = base.clone();
    input.info.versions.clear();
    assert!(input.build().unwrap_err().contains("缺少版本信息"));

    let mut input = base.clone();
    input.info.versions.insert("daemon".into(), " ".into());
    assert!(input.build().unwrap_err().contains("版本信息存在空值"));

    let mut input = base.clone();
    input.recordings[0].name = "../run.mf4".into();
    assert!(input.build().unwrap_err().contains("非法相对路径"));

    let mut input = base.clone();
    input.events.reverse();
    assert!(input.build().unwrap_err().contains("事件时间倒退"));

    let mut input = base.clone();
    input.dependencies = vec![ExperimentArtifact::new(
        "dependencies/ecu.a2l",
        b"ASAP2\n".to_vec(),
    )];
    assert!(input.build().unwrap_err().contains("冲突或重复"));

    let mut archive = base.build().unwrap();
    archive.events.clear();
    let out = root.join("incomplete-after-build");
    assert!(archive.export(&out).unwrap_err().contains("缺少时间轴事件"));
    assert!(!out.exists(), "导出失败不应留下目标目录");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn distinguishes_replay_report_from_reproducible_experiment() {
    let root = temp_dir("archive-kind");
    let mut replay = ExperimentArchive::new(sample_info()).unwrap();
    replay.add_recording("run.mf4", sample_mf4(&root)).unwrap();
    replay.add_event(ExperimentEvent::new(0, "start")).unwrap();
    replay
        .add_report("report.md", b"# Replay\n".to_vec())
        .unwrap();

    let replay_dir = root.join("replay");
    replay.export(&replay_dir).unwrap();
    let report = ExperimentArchive::verify(&replay_dir).unwrap();
    assert_eq!(report.kind, ArchiveKind::ReplayReport);
    assert!(report.ok(), "{report:?}");
    assert!(!report.reproducible_ok());
    let error = ExperimentArchive::verify_reproducible(&replay_dir).unwrap_err();
    assert!(error.contains("不是可复现实验"), "{error}");

    let spoofed = root.join("spoofed-reproducible");
    replay.export(&spoofed).unwrap();
    mutate_manifest(&spoofed, |manifest| {
        manifest["kind"] = json!("reproducible_experiment");
    });
    let report = ExperimentArchive::verify(&spoofed).unwrap();
    assert_eq!(report.kind, ArchiveKind::ReproducibleExperiment);
    assert!(!report.ok(), "冒充可复现实验必须被拒绝：{report:?}");
    assert!(!report.reproducible_ok());
    assert!(report.invalid.iter().any(|issue| {
        issue.path == MANIFEST_FILE && issue.detail.contains("缺少工程配置")
    }));
    assert!(report.invalid.iter().any(|issue| {
        issue.path == MANIFEST_FILE && issue.detail.contains("缺少完整的前后 CDFX 与差异")
    }));
    assert!(ExperimentArchive::open(&spoofed).is_err());
    assert!(ExperimentArchive::verify_reproducible(&spoofed).is_err());

    let full_dir = root.join("downgraded-replay");
    sample_reproducible_input(&root, false)
        .build()
        .unwrap()
        .export(&full_dir)
        .unwrap();
    mutate_manifest(&full_dir, |manifest| {
        manifest["kind"] = json!("replay_report");
    });
    let report = ExperimentArchive::verify(&full_dir).unwrap();
    assert_eq!(report.kind, ArchiveKind::ReplayReport);
    assert!(report.ok(), "{report:?}");
    assert!(!report.reproducible_ok());
    let error = ExperimentArchive::verify_reproducible(&full_dir).unwrap_err();
    assert!(error.contains("不是可复现实验"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn reads_legacy_v1_manifest_and_enforces_kind_field() {
    let root = temp_dir("archive-version");
    let archive = sample_archive(&root, false);

    let legacy = root.join("legacy");
    archive.export(&legacy).unwrap();
    mutate_manifest(&legacy, |manifest| {
        manifest["schema_version"] = json!(LEGACY_SCHEMA_VERSION);
        manifest.as_object_mut().unwrap().remove("kind");
    });
    let report = ExperimentArchive::verify(&legacy).unwrap();
    assert_eq!(report.schema_version, LEGACY_SCHEMA_VERSION);
    assert_eq!(report.kind, ArchiveKind::ReplayReport);
    assert!(report.ok(), "{report:?}");
    assert!(!report.reproducible_ok());
    assert!(ExperimentArchive::open(&legacy).is_ok());

    mutate_manifest(&legacy, |manifest| {
        manifest["kind"] = json!("replay_report");
    });
    let error = ExperimentArchive::verify(&legacy).unwrap_err();
    assert!(error.contains("版本 1 清单不能包含 kind"), "{error}");

    let missing_kind = root.join("missing-kind");
    archive.export(&missing_kind).unwrap();
    mutate_manifest(&missing_kind, |manifest| {
        manifest.as_object_mut().unwrap().remove("kind");
    });
    let error = ExperimentArchive::verify(&missing_kind).unwrap_err();
    assert!(error.contains("缺少有效的 kind"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn strict_verification_reports_missing_tampered_and_unsupported_axes() {
    let root = temp_dir("reproducible-strict-negatives");

    let unsupported_dir = root.join("unsupported");
    sample_reproducible_input(&root, true)
        .build()
        .unwrap()
        .export(&unsupported_dir)
        .unwrap();
    let report = ExperimentArchive::verify(&unsupported_dir).unwrap();
    assert!(report.integrity_ok(), "{report:?}");
    assert!(!report.ok());
    assert!(!report.reproducible_ok());
    assert!(!report.unsupported_axes.is_empty());
    let error = ExperimentArchive::verify_reproducible(&unsupported_dir).unwrap_err();
    assert!(error.contains("未支持轴引用"), "{error}");

    let complete = sample_reproducible_input(&root, false).build().unwrap();
    let missing_dir = root.join("missing");
    complete.export(&missing_dir).unwrap();
    fs::remove_file(missing_dir.join("report/report.md")).unwrap();
    let report = ExperimentArchive::verify(&missing_dir).unwrap();
    assert!(!report.ok());
    assert!(report.missing.contains(&"report/report.md".to_owned()));
    assert!(
        report
            .invalid
            .iter()
            .any(|issue| { issue.path == MANIFEST_FILE && issue.detail.contains("缺少报告") })
    );
    assert!(ExperimentArchive::verify_reproducible(&missing_dir).is_err());

    let tampered_dir = root.join("tampered");
    complete.export(&tampered_dir).unwrap();
    fs::write(tampered_dir.join("audit/write-audit.jsonl"), b"changed").unwrap();
    let report = ExperimentArchive::verify(&tampered_dir).unwrap();
    assert!(!report.ok());
    assert!(
        report
            .tampered
            .iter()
            .any(|issue| issue.path == "audit/write-audit.jsonl")
    );
    assert!(
        report
            .invalid
            .iter()
            .any(|issue| { issue.path == MANIFEST_FILE && issue.detail.contains("缺少审计") })
    );
    assert!(ExperimentArchive::verify_reproducible(&tampered_dir).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn reports_missing_tampered_unexpected_and_axis_references() {
    let root = temp_dir("verify-issues");
    let archive = sample_archive(&root, true);
    let out = root.join("archive");
    archive.export(&out).unwrap();

    let report = ExperimentArchive::verify(&out).unwrap();
    assert!(report.integrity_ok(), "{report:?}");
    assert!(!report.ok(), "未支持轴引用必须使完整校验不通过");
    assert!(report.unsupported_axes.iter().any(|axis| {
        axis.owner == "kf_curve" && axis.reference == "cal_axis_x" && !axis.supported
    }));
    assert!(
        report.unsupported_axes.iter().any(|axis| {
            axis.owner == "map" && axis.reference == "cal_axis_y" && !axis.supported
        })
    );
    let reopened = ExperimentArchive::open(&out).unwrap();
    assert_eq!(reopened.unsupported_axes().count(), 2);

    let missing_root = root.join("missing");
    fs::rename(&out, &missing_root).unwrap();
    fs::remove_file(missing_root.join("report/report.md")).unwrap();
    let report = ExperimentArchive::verify(&missing_root).unwrap();
    assert!(!report.ok());
    assert!(report.missing.contains(&"report/report.md".to_owned()));
    let error = ExperimentArchive::open(&missing_root).unwrap_err();
    assert!(error.contains("report/report.md"), "{error}");

    let tampered_root = root.join("tampered");
    fs::rename(&missing_root, &tampered_root).unwrap();
    fs::write(tampered_root.join("report/report.md"), b"tampered").unwrap();
    let report = ExperimentArchive::verify(&tampered_root).unwrap();
    assert!(!report.ok());
    assert!(
        report
            .tampered
            .iter()
            .any(|issue| issue.path == "report/report.md"),
        "{report:?}"
    );

    fs::write(tampered_root.join("extra.txt"), b"extra").unwrap();
    let report = ExperimentArchive::verify(&tampered_root).unwrap();
    assert!(report.unexpected.contains(&"extra.txt".to_owned()));

    let diff_root = root.join("diff-mismatch");
    archive.export(&diff_root).unwrap();
    replace_entry(&diff_root, "cdfx/diff.json", b"{\"changes\":[]}");
    let report = ExperimentArchive::verify(&diff_root).unwrap();
    assert!(!report.ok());
    assert!(
        report
            .tampered
            .iter()
            .any(|issue| issue.path == "cdfx/diff.json" && issue.detail.contains("差异")),
        "{report:?}"
    );

    let manifest_root = root.join("manifest-mismatch");
    archive.export(&manifest_root).unwrap();
    mutate_manifest(&manifest_root, |manifest| {
        manifest["recordings"][0]["rows"] = json!(4);
    });
    let report = ExperimentArchive::verify(&manifest_root).unwrap();
    assert!(!report.ok());
    assert!(
        report
            .tampered
            .iter()
            .any(|issue| issue.path == "recordings/run.mf4" && issue.detail.contains("重开")),
        "{report:?}"
    );

    let future_root = root.join("future");
    archive.export(&future_root).unwrap();
    let manifest_path = future_root.join(MANIFEST_FILE);
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["schema_version"] = json!(SCHEMA_VERSION + 1);
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let error = ExperimentArchive::verify(&future_root).unwrap_err();
    assert!(error.contains("高于当前支持版本"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn redacts_sensitive_metadata_and_credentials_without_touching_mf4() {
    let root = temp_dir("redact");
    let original = sample_archive(&root, false);
    let policy = Redaction::new().secret("s3cr3t");
    let redacted = original.redacted(&policy).unwrap();
    assert!(redacted.redacted);
    assert_eq!(
        original.info.vin.as_deref(),
        Some("VIN12345678901234"),
        "脱敏不能修改原归档"
    );

    let out = root.join("redacted");
    redacted.export(&out).unwrap();
    let report = ExperimentArchive::verify(&out).unwrap();
    assert!(report.ok(), "{report:?}");
    assert!(report.redacted);
    assert_eq!(report.info.vin.as_deref(), Some(REDACTED));
    assert_eq!(report.info.device_serial.as_deref(), Some(REDACTED));
    assert_eq!(report.info.operator.as_deref(), Some(REDACTED));
    assert_eq!(report.events, 2);
    assert_eq!(report.recordings[0].rows, 3);

    for path in walk_archive(&out) {
        let bytes = fs::read(out.join(&path)).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for secret in ["VIN12345678901234", "SER-999", "tok123", "s3cr3t"] {
            assert!(!text.contains(secret), "{path} 仍包含 {secret}");
        }
    }
    let audit = String::from_utf8(
        redacted
            .file("audit/write-audit.jsonl")
            .unwrap()
            .bytes
            .clone(),
    )
    .unwrap();
    assert!(audit.contains(REDACTED));
    assert!(audit.contains("alice"), "非敏感字段应保留：{audit}");
    assert!(
        String::from_utf8(redacted.file("scripts/check.lua").unwrap().bytes.clone())
            .unwrap()
            .contains(REDACTED)
    );
    assert!(
        String::from_utf8(redacted.file("report/report.md").unwrap().bytes.clone())
            .unwrap()
            .contains(REDACTED)
    );

    let reader = Reader::open(&out.join("recordings/run.mf4")).unwrap();
    assert_eq!(reader.rows().unwrap().len(), 3);
    assert_eq!(redacted.cdfx(), original.cdfx());

    let second = root.join("redacted-again");
    original.export_redacted(&second, &policy).unwrap();
    assert_eq!(
        ExperimentArchive::open(&second)
            .unwrap()
            .info
            .vin
            .as_deref(),
        Some(REDACTED)
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn redacts_report_text_and_structured_formats_without_leaking_escaped_values() {
    let mut archive = ExperimentArchive::new(sample_info()).unwrap();
    archive
        .add_report(
            "report.csv",
            b"track,note\n\"TRK-1\",\"prefix a\"\"b, tail\"\n".to_vec(),
        )
        .unwrap();
    archive
        .add_report(
            "report.json",
            br#"{"s3cr3t":"value","note":"keep s3cr3t"}"#.to_vec(),
        )
        .unwrap();

    let policy = Redaction::new().secret("s3cr3t").secret("a\"b");
    let redacted = archive.redacted(&policy).unwrap();

    let csv = String::from_utf8(redacted.file("report/report.csv").unwrap().bytes.clone()).unwrap();
    assert!(csv.contains(REDACTED), "{csv}");
    assert!(!csv.contains("a\"\"b"), "{csv}");
    assert!(!csv.contains("a\"b"), "{csv}");

    let json =
        String::from_utf8(redacted.file("report/report.json").unwrap().bytes.clone()).unwrap();
    assert!(json.contains(REDACTED), "{json}");
    assert!(!json.contains("s3cr3t"), "{json}");
}

#[test]
fn rejects_report_formats_that_cannot_be_guaranteed_redacted() {
    let policy = Redaction::new().secret("s3cr3t");
    let cases: [(&str, Vec<u8>, &str); 6] = [
        ("report.png", b"\x89PNG\r\n\x1a\nsecret".to_vec(), "PNG"),
        ("report.pdf", b"%PDF-1.7\nsecret s3cr3t\n".to_vec(), "PDF"),
        ("report.html", b"<p>secret s3cr3t</p>".to_vec(), "标记格式"),
        (
            "report.svg",
            b"<svg><text>secret s3cr3t</text></svg>".to_vec(),
            "标记格式",
        ),
        ("report.docx", vec![0x50, 0x4b, 0x03, 0x04], "OOXML"),
        ("report.bin", vec![0, 1, 2], "二进制"),
    ];
    for (name, bytes, expected) in cases {
        let mut archive = ExperimentArchive::new(sample_info()).unwrap();
        archive.add_report(name, bytes).unwrap();
        let error = archive.redacted(&policy).unwrap_err();
        assert!(error.contains(&format!("report/{name}")), "{error}");
        assert!(error.contains(expected), "{error}");
        assert!(error.contains("无法保证"), "{error}");
    }

    let mut disguised = ExperimentArchive::new(sample_info()).unwrap();
    disguised
        .add_report("report.md", b"%PDF-1.7\nsecret s3cr3t\n".to_vec())
        .unwrap();
    let error = disguised.redacted(&policy).unwrap_err();
    assert!(error.contains("report/report.md"), "{error}");
    assert!(error.contains("PDF"), "{error}");

    let mut binary_text = ExperimentArchive::new(sample_info()).unwrap();
    binary_text
        .add_report("report.md", vec![0xff, 0xfe, 0xfd])
        .unwrap();
    let error = binary_text.redacted(&policy).unwrap_err();
    assert!(error.contains("UTF-8"), "{error}");
}

#[test]
fn rejects_malformed_structured_reports_during_redaction() {
    let policy = Redaction::new().secret("s3cr3t");

    let mut csv = ExperimentArchive::new(sample_info()).unwrap();
    csv.add_report("report.csv", b"\"unterminated".to_vec())
        .unwrap();
    let error = csv.redacted(&policy).unwrap_err();
    assert!(error.contains("report/report.csv"), "{error}");
    assert!(error.contains("CSV"), "{error}");

    let mut json = ExperimentArchive::new(sample_info()).unwrap();
    json.add_report("report.json", b"{not-json".to_vec())
        .unwrap();
    let error = json.redacted(&policy).unwrap_err();
    assert!(error.contains("report/report.json"), "{error}");
    assert!(error.contains("JSON"), "{error}");
}

#[test]
fn export_redacted_refuses_binary_report_without_creating_destination() {
    let root = temp_dir("redact-reject-export");
    let mut archive = ExperimentArchive::new(sample_info()).unwrap();
    archive
        .add_report("report.pdf", b"%PDF-1.7\nsecret s3cr3t\n".to_vec())
        .unwrap();
    let destination = root.join("redacted");
    let error = archive
        .export_redacted(&destination, &Redaction::new().secret("s3cr3t"))
        .unwrap_err();
    assert!(error.contains("report/report.pdf"), "{error}");
    assert!(error.contains("PDF"), "{error}");
    assert!(!destination.exists(), "拒绝脱敏时不应创建目标目录");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_bad_inputs_and_keeps_target_unchanged_on_failure() {
    assert!(ExperimentArchive::new(ExperimentInfo::new(" ", "怠速", "B-01")).is_err());
    assert!(
        ExperimentArchive::new(
            ExperimentInfo::new("车A", "怠速", "B-01").with_window(2_000, 1_000)
        )
        .is_err()
    );
    let root = temp_dir("invalid");
    let mut archive = ExperimentArchive::new(sample_info()).unwrap();
    assert!(archive.add_recording("run.mf4", Vec::new()).is_err());
    assert!(archive.add_recording("../run.mf4", vec![1]).is_err());
    assert!(archive.add_recording("/abs.mf4", vec![1]).is_err());
    assert!(archive.add_script("a.lua", b"x").is_ok());
    assert!(archive.add_script("a.lua", b"y").is_err());
    assert!(archive.add_dependency("../x.a2l", b"x").is_err());
    assert!(archive.add_event(ExperimentEvent::new(10, "ok")).is_ok());
    assert!(archive.add_event(ExperimentEvent::new(5, "back")).is_err());
    assert!(archive.add_axis_reference("", "x", false).is_err());
    assert!(archive.set_cdfx(Vec::new(), b"<x/>".to_vec()).is_err());

    let mut conflict = ExperimentArchive::new(sample_info()).unwrap();
    conflict
        .add_dependency("ecu.a2l", b"existing".to_vec())
        .unwrap();
    let conflicting_project = PortableProject::new(
        "schema_version = 1\na2l = \"dependencies/ecu.a2l\"\n",
        vec![PortableFile::new(
            "dependencies/ecu.a2l",
            DependencyKind::A2l,
            b"ASAP2\n".to_vec(),
        )],
    )
    .unwrap();
    assert!(conflict.add_project(&conflicting_project).is_err());
    assert!(conflict.file("project.toml").is_none());
    assert_eq!(conflict.files().len(), 1);

    let reserved_dependency = PortableProject::new(
        "schema_version = 1\na2l = \"report/ecu.a2l\"\n",
        vec![PortableFile::new(
            "report/ecu.a2l",
            DependencyKind::A2l,
            b"ASAP2\n".to_vec(),
        )],
    )
    .unwrap();
    let mut reserved = ExperimentArchive::new(sample_info()).unwrap();
    let error = reserved.add_project(&reserved_dependency).unwrap_err();
    assert!(error.contains("保留目录"), "{error}");
    assert!(reserved.file("project.toml").is_none());

    let mut bad = ExperimentArchive::new(sample_info()).unwrap();
    bad.add_recording("run.mf4", b"not mf4".to_vec()).unwrap();
    let bad_target = root.join("bad-out");
    let error = bad.export(&bad_target).unwrap_err();
    assert!(error.contains("MF4"), "{error}");
    assert!(!bad_target.exists());
    let leftovers: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".openape-archive-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let valid = sample_archive(&root, false);
    let non_empty = root.join("non-empty");
    fs::create_dir(&non_empty).unwrap();
    fs::write(non_empty.join("keep.txt"), b"keep").unwrap();
    assert!(valid.export(&non_empty).unwrap_err().contains("非空"));
    assert_eq!(fs::read(non_empty.join("keep.txt")).unwrap(), b"keep");

    let missing_ref = PortableProject::new(
        "schema_version = 1\na2l = \"dependencies/missing.a2l\"\n",
        vec![],
    )
    .unwrap();
    let mut broken = ExperimentArchive::new(sample_info()).unwrap();
    broken.add_project(&missing_ref).unwrap();
    let error = broken.export(&root.join("broken-project")).unwrap_err();
    assert!(error.contains("工程依赖"), "{error}");
    assert!(!root.join("broken-project").exists());

    let empty = root.join("empty-target");
    fs::create_dir(&empty).unwrap();
    valid.export(&empty).unwrap();
    assert!(ExperimentArchive::verify(&empty).unwrap().ok());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_manifest_role_path_and_kind_mismatches() {
    let root = temp_dir("manifest-role");
    let archive = sample_archive(&root, false);

    let role_root = root.join("role-mismatch");
    archive.export(&role_root).unwrap();
    mutate_manifest(&role_root, |manifest| {
        let entry = manifest["entries"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["path"].as_str() == Some("report/report.md"))
            .unwrap();
        entry["role"] = json!("dependency");
        entry["kind"] = json!("a2l");
    });
    let report = ExperimentArchive::verify(&role_root).unwrap();
    assert!(!report.ok());
    assert!(report.invalid.iter().any(|issue| {
        issue.path == MANIFEST_FILE
            && issue.detail.contains("report/report.md")
            && issue.detail.contains("保留目录")
    }));
    assert!(ExperimentArchive::open(&role_root).is_err());

    let path_root = root.join("fixed-path-mismatch");
    archive.export(&path_root).unwrap();
    mutate_manifest(&path_root, |manifest| {
        let entry = manifest["entries"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["path"].as_str() == Some(CDFX_BEFORE_PATH))
            .unwrap();
        entry["path"] = json!("cdfx/old.cdfx");
    });
    let report = ExperimentArchive::verify(&path_root).unwrap();
    assert!(!report.ok());
    assert!(report.invalid.iter().any(|issue| {
        issue.path == MANIFEST_FILE && issue.detail.contains("CDFX 前文件路径必须为")
    }));
    assert!(ExperimentArchive::open(&path_root).is_err());

    let kind_root = root.join("kind-mismatch");
    archive.export(&kind_root).unwrap();
    mutate_manifest(&kind_root, |manifest| {
        let entry = manifest["entries"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["path"].as_str() == Some("report/report.md"))
            .unwrap();
        entry["kind"] = json!("a2l");
    });
    let report = ExperimentArchive::verify(&kind_root).unwrap();
    assert!(!report.ok());
    assert!(report.invalid.iter().any(|issue| {
        issue.path == MANIFEST_FILE
            && issue.detail.contains("report/report.md")
            && issue.detail.contains("不能声明依赖类型")
    }));
    assert!(ExperimentArchive::open(&kind_root).is_err());

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn reports_checksum_event_cdfx_size_and_manifest_failures() {
    let root = temp_dir("verify-negatives");
    let archive = sample_archive(&root, false);

    let checksum_root = root.join("checksum");
    archive.export(&checksum_root).unwrap();
    let mut sums = read_sums(&checksum_root);
    sums.insert("report/report.md".to_owned(), "0".repeat(64));
    write_sums(&checksum_root, &sums);
    let report = ExperimentArchive::verify(&checksum_root).unwrap();
    assert!(!report.ok());
    assert!(
        report.tampered.iter().any(|issue| {
            issue.path == CHECKSUM_FILE && issue.detail.contains("report/report.md")
        })
    );
    assert!(ExperimentArchive::open(&checksum_root).is_err());

    let missing_sums_root = root.join("missing-sums");
    archive.export(&missing_sums_root).unwrap();
    fs::remove_file(missing_sums_root.join(CHECKSUM_FILE)).unwrap();
    let report = ExperimentArchive::verify(&missing_sums_root).unwrap();
    assert!(!report.ok());
    assert!(report.missing.contains(&CHECKSUM_FILE.to_owned()));
    assert!(ExperimentArchive::open(&missing_sums_root).is_err());

    let events_root = root.join("events");
    archive.export(&events_root).unwrap();
    replace_entry(&events_root, EVENTS_PATH, b"not-json");
    let report = ExperimentArchive::verify(&events_root).unwrap();
    assert!(!report.ok());
    assert!(
        report.invalid.iter().any(|issue| {
            issue.path == EVENTS_PATH && issue.detail.contains("事件 JSON 无效")
        })
    );
    assert!(ExperimentArchive::open(&events_root).is_err());

    let mf4_root = root.join("mf4");
    archive.export(&mf4_root).unwrap();
    replace_entry(&mf4_root, "recordings/run.mf4", b"not-mf4");
    let report = ExperimentArchive::verify(&mf4_root).unwrap();
    assert!(!report.ok());
    assert!(report.tampered.iter().any(|issue| {
        issue.path == "recordings/run.mf4" && issue.detail.contains("MF4 无法重开")
    }));
    assert!(ExperimentArchive::open(&mf4_root).is_err());

    let cdfx_root = root.join("partial-cdfx");
    archive.export(&cdfx_root).unwrap();
    fs::remove_file(cdfx_root.join(CDFX_AFTER_PATH)).unwrap();
    let report = ExperimentArchive::verify(&cdfx_root).unwrap();
    assert!(!report.ok());
    assert!(report.missing.contains(&CDFX_AFTER_PATH.to_owned()));
    assert_eq!(report.cdfx_changes, 0);
    assert!(ExperimentArchive::open(&cdfx_root).is_err());

    let size_root = root.join("declared-size");
    archive.export(&size_root).unwrap();
    mutate_manifest(&size_root, |manifest| {
        manifest["entries"][0]["size"] = json!(MAX_ARCHIVE_BYTES + 1);
    });
    let report = ExperimentArchive::verify(&size_root).unwrap();
    assert!(!report.ok());
    assert!(report.invalid.iter().any(|issue| {
        issue.path == MANIFEST_FILE
            && issue.detail.contains("归档声明总大小")
            && issue.detail.contains("超过上限")
    }));
    assert!(ExperimentArchive::open(&size_root).is_err());

    let missing_manifest_root = root.join("missing-manifest");
    archive.export(&missing_manifest_root).unwrap();
    fs::remove_file(missing_manifest_root.join(MANIFEST_FILE)).unwrap();
    let error = ExperimentArchive::verify(&missing_manifest_root).unwrap_err();
    assert!(error.contains("缺少 manifest.json"), "{error}");
    assert!(ExperimentArchive::open(&missing_manifest_root).is_err());

    let corrupt_manifest_root = root.join("corrupt-manifest");
    archive.export(&corrupt_manifest_root).unwrap();
    fs::write(corrupt_manifest_root.join(MANIFEST_FILE), b"{").unwrap();
    let error = ExperimentArchive::verify(&corrupt_manifest_root).unwrap_err();
    assert!(error.contains("JSON 无效"), "{error}");
    assert!(ExperimentArchive::open(&corrupt_manifest_root).is_err());

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cdfx_diff_and_axis_scan_cover_structural_and_namespaced_changes() {
    let before = sample_cdfx("6500", false);
    let after = before.replace("<UNIT-DISPLAY-NAME>rpm", "<UNIT-DISPLAY-NAME>Nm");
    assert_ne!(before, after);
    let diff = CdfxDiff::compute(before.as_bytes(), after.as_bytes());
    assert!(!diff.changes.is_empty());
    assert!(diff.changes.iter().any(|change| {
        change
            .before
            .as_deref()
            .is_some_and(|line| line.contains("<UNIT-DISPLAY-NAME>rpm"))
            && change
                .after
                .as_deref()
                .is_some_and(|line| line.contains("<UNIT-DISPLAY-NAME>Nm"))
    }));

    let xml = concat!(
        "<MSRSW xmlns:cdfx='urn:test'><SW-SYSTEMS><SW-SYSTEM><SW-INSTANCE-SPEC><SW-INSTANCE>",
        "<SHORT-NAME>kf_curve</SHORT-NAME>",
        "<!-- <SW-AXIS-CONTS><SW-INSTANCE-REF>comment</SW-INSTANCE-REF></SW-AXIS-CONTS> -->",
        "<SW-AXIS-CONTS-EXT><SW-INSTANCE-REF>extension</SW-INSTANCE-REF></SW-AXIS-CONTS-EXT>",
        "<cdfx:SW-AXIS-CONTS><cdfx:SW-INSTANCE-REF>cal_axis_x</cdfx:SW-INSTANCE-REF></cdfx:SW-AXIS-CONTS>",
        "</SW-INSTANCE></SW-INSTANCE-SPEC></SW-SYSTEM></SW-SYSTEMS></MSRSW>"
    );
    assert_eq!(
        scan_axis_references(xml.as_bytes()).expect("合法 XML"),
        vec![AxisReference::unsupported("kf_curve", "cal_axis_x")]
    );

    assert!(scan_axis_references(b"<SW-AXIS-CONTS>").is_err());
    let empty = concat!(
        "<MSRSW><SW-INSTANCE><SHORT-NAME>map</SHORT-NAME>",
        "<SW-AXIS-CONTS><SW-INSTANCE-REF/></SW-AXIS-CONTS>",
        "</SW-INSTANCE></MSRSW>"
    );
    assert_eq!(
        scan_axis_references(empty.as_bytes()).expect("合法 XML"),
        vec![AxisReference::unsupported("map", "<未填写引用>")]
    );
}

#[test]
fn cdfx_diff_tracks_symbols_and_axis_references() {
    let before = sample_cdfx("6500", false);
    let after = sample_cdfx("6600", true);
    let diff = CdfxDiff::compute(before.as_bytes(), after.as_bytes());
    assert_eq!(
        diff,
        CdfxDiff {
            changes: vec![CdfxChange {
                symbol: "n_max".into(),
                before: Some("6500".into()),
                after: Some("6600".into()),
            }]
        }
    );
    assert_eq!(
        scan_axis_references(after.as_bytes()).expect("合法 XML"),
        vec![AxisReference::unsupported("kf_curve", "cal_axis_x")]
    );
    assert!(
        scan_axis_references(before.as_bytes())
            .expect("合法 XML")
            .is_empty()
    );

    let fallback = CdfxDiff::compute(b"a\nb\n", b"a\nc\n");
    assert_eq!(
        fallback.changes,
        vec![CdfxChange {
            symbol: "line 2".into(),
            before: Some("b".into()),
            after: Some("c".into()),
        }]
    );
    assert_eq!(CdfxDiff::compute(b"a\n", b"a\n").changes, vec![]);
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_inside_archive() {
    use std::os::unix::fs::symlink;
    let root = temp_dir("symlink");
    let archive = sample_archive(&root, false);
    let out = root.join("archive");
    archive.export(&out).unwrap();
    let outside = root.join("outside.txt");
    fs::write(&outside, b"outside").unwrap();
    symlink(&outside, out.join("link.txt")).unwrap();
    let report = ExperimentArchive::verify(&out).unwrap();
    assert!(!report.ok());
    assert!(report.invalid.iter().any(|issue| issue.path == "link.txt"));
    assert!(ExperimentArchive::open(&out).is_err());
    fs::remove_dir_all(root).unwrap();
}
