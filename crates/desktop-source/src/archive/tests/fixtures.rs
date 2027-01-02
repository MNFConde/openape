use super::*;

pub(super) fn sample_mf4(root: &Path) -> Vec<u8> {
    let path = root.join("source-window.mf4");
    let channels = [ChannelSpec::new("rpm"), ChannelSpec::new("temp")];
    let mut writer = Writer::create_with_units(&path, &channels, &["rpm", "°C"]).unwrap();
    writer.write_row(0.0, &[1000.0, 20.0]).unwrap();
    writer.write_row(0.5, &[1500.0, 21.5]).unwrap();
    writer.write_row(1.0, &[2000.0, 23.0]).unwrap();
    writer.finish().unwrap();
    fs::read(path).unwrap()
}

pub(super) fn sample_cdfx(value: &str, with_axis_reference: bool) -> String {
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

pub(super) fn sample_archive(root: &Path, with_axis_reference: bool) -> ExperimentArchive {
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

pub(super) fn sample_reproducible_input(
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

pub(super) fn assert_clean_archive_fixture(archive: &ExperimentArchive) {
    assert!(
        archive.axis_references.is_empty(),
        "干净归档夹具不应预置轴引用：{:?}",
        archive.axis_references
    );
}

pub(super) fn assert_clean_reproducible_fixture(input: &ReproducibleExperimentInput) {
    assert!(
        input.axis_references.is_empty(),
        "干净可复现输入不应显式声明轴引用：{:?}",
        input.axis_references
    );
    for (label, cdfx) in [
        ("前", input.cdfx_before.as_slice()),
        ("后", input.cdfx_after.as_slice()),
    ] {
        assert!(
            scan_axis_references(cdfx).unwrap().is_empty(),
            "干净可复现输入的 CDFX {label}文件不应含轴引用"
        );
    }
}
