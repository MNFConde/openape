use super::*;

pub(super) fn temp_dir(label: &str) -> PathBuf {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "openape-archive-draft-{label}-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&path).unwrap();
    path
}

pub(super) fn write_material(root: &Path, relative: &str, bytes: &[u8]) {
    let path = join_relative(root, relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

pub(super) fn selection_bytes(selection: &ExperimentMaterialSelection) -> Vec<u8> {
    serde_json::to_vec_pretty(selection).unwrap()
}

pub(super) fn write_selection(root: &Path, selection: &ExperimentMaterialSelection) {
    write_material(root, SELECTION_FILE, &selection_bytes(selection));
}

pub(super) fn write_sample_materials(root: &Path) {
    write_material(
        root,
        "project.toml",
        b"schema_version = 1\na2l = \"dependencies/ecu.a2l\"\n",
    );
    let events = vec![
        ExperimentEvent::new(0, "start"),
        ExperimentEvent::new(500_000, "stop"),
    ];
    write_material(
        root,
        "events/events.json",
        &serde_json::to_vec_pretty(&events).unwrap(),
    );
    write_material(
        root,
        "cdfx/before.cdfx",
        b"<?xml version=\"1.0\"?><MSRSW><V>1</V></MSRSW>\n",
    );
    write_material(
        root,
        "cdfx/after.cdfx",
        b"<?xml version=\"1.0\"?><MSRSW><V>2</V></MSRSW>\n",
    );
    let recording = join_relative(root, "recordings/run.mf4");
    fs::create_dir_all(recording.parent().unwrap()).unwrap();
    let channels = [ChannelSpec::new("rpm")];
    let mut writer = Writer::create_with_units(&recording, &channels, &["rpm"]).unwrap();
    writer.write_row(0.0, &[1000.0]).unwrap();
    writer.finish().unwrap();
    write_material(root, "dependencies/ecu.a2l", b"ASAP2\n");
    write_material(root, "scripts/check.lua", b"print(\"ok\")\n");
    write_material(root, "scripts/helpers/init.lua", b"return true\n");
    write_material(root, "audit/write-audit.jsonl", b"{\"ok\":true}\n");
    write_material(root, "report/report.md", b"# Report\n");
    write_selection(root, &sample_selection());
}

pub(super) fn sample_selection() -> ExperimentMaterialSelection {
    serde_json::from_str(MATERIAL_SELECTION_EXAMPLE).unwrap()
}
