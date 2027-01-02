//! P10.11 两种工程导出、白名单与空工程导入、本地绑定报告契约。
#![allow(clippy::expect_used)]

use openape_desktop_source::{
    portable::{ExportPurpose, PortableFile, PortableProject},
    project::{
        BindingStatus, DeviceRemap, LocalCatalog, LocalChannel, LocalObject, Project,
        export_project, import_project, import_project_remapped, parse_signal_profile,
        prepare_export, preview_export, preview_project_bindings,
    },
};
use openape_workbench::Workbench;
use sha2::{Digest, Sha256};
use std::{
    fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const SOURCE_CONFIG: &str = r#"schema_version = 2
channel = "vcan0"
tx_id = 0x600
rx_id = 0x601
daq_event = 7
address_extension = 2
a2l = "inputs/ecu.a2l"
dbc = "inputs/car.dbc"
elf = "inputs/ecu.elf"
replay = "/home/alice/run.asc"
token = "secret"
lease = "runtime-lease"
script = "return 1"
draft = "unsaved"
value = 42

[adapter]
source_id = "bench-a"
timeout_ms = 500
secret = "drop-me"

[[adapter.fields]]
id = "rpm"
can_id = 0x100
extended = false
frame_len = 8
start_bit = 0
width = 16
endian = "little"
signed = false
scale = 1.0
offset = 0.0
token = "drop-me-too"
"#;

const A2L_BYTES: &[u8] = b"ASAP2_VERSION 1 61\n";
const DBC_BYTES: &[u8] = b"VERSION \"\"\n";
const ELF_BYTES: &[u8] = &[0x7f, b'E', b'L', b'F'];

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "openape-project-export-{label}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("创建临时目录");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_workbench() -> Workbench {
    let mut workbench = Workbench::new(NonZeroUsize::MIN);
    workbench
        .restore_pages_with_shared_and_calibrations(
            vec![
                (
                    "怠速".to_owned(),
                    vec![
                        "A/xcp:obs_rpm".to_owned(),
                        "B/xcp:obs_rpm".to_owned(),
                        "A/can:0x100:rpm".to_owned(),
                    ],
                ),
                (
                    "巡航".to_owned(),
                    vec!["B/can:0x100:rpm".to_owned(), "A/xcp:obs_rpm".to_owned()],
                ),
            ],
            vec![
                vec!["A/xcp:obs_rpm".to_owned(), "B/xcp:obs_rpm".to_owned()],
                vec!["A/xcp:obs_rpm".to_owned()],
            ],
            vec![vec!["cal_kp".to_owned()], vec!["cal_kp".to_owned()]],
            vec![Vec::new(), vec!["cal_mode".to_owned()]],
            1,
        )
        .expect("建立两页布局");
    workbench
}

fn source_tree(root: &Path) -> PathBuf {
    let dir = root.join("source");
    fs::create_dir_all(dir.join("inputs")).expect("创建源工程");
    fs::write(dir.join("inputs/ecu.a2l"), A2L_BYTES).expect("写入 A2L");
    fs::write(dir.join("inputs/car.dbc"), DBC_BYTES).expect("写入 DBC");
    fs::write(dir.join("inputs/ecu.elf"), ELF_BYTES).expect("写入 ELF");
    dir
}

fn entry_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("读取目录")
        .map(|entry| {
            entry
                .expect("读取目录项")
                .file_name()
                .into_string()
                .expect("目录项名称必须为 UTF-8")
        })
        .collect();
    names.sort();
    names
}

fn snapshot_tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn visit(base: &Path, directory: &Path, entries: &mut Vec<(String, Vec<u8>)>) {
        let mut paths: Vec<PathBuf> = fs::read_dir(directory)
            .expect("读取目录")
            .map(|entry| entry.expect("读取目录项").path())
            .collect();
        paths.sort();
        for path in paths {
            let relative = path
                .strip_prefix(base)
                .expect("相对路径")
                .to_string_lossy()
                .replace('\\', "/");
            let metadata = fs::symlink_metadata(&path).expect("读取目录项元数据");
            if metadata.file_type().is_dir() {
                entries.push((format!("{relative}/"), Vec::new()));
                visit(base, &path, entries);
            } else if metadata.file_type().is_file() {
                entries.push((relative, fs::read(&path).expect("读取文件内容")));
            } else {
                entries.push((relative, b"<special>".to_vec()));
            }
        }
    }

    let mut entries = Vec::new();
    visit(root, root, &mut entries);
    entries
}

fn assert_no_temporary_items(root: &Path) {
    let leftovers: Vec<String> = entry_names(root)
        .into_iter()
        .filter(|name| name.starts_with(".openape-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

fn assert_layout(workbench: &mut Workbench) {
    assert_eq!(workbench.page_names().collect::<Vec<_>>(), ["怠速", "巡航"]);
    assert_eq!(
        workbench
            .page_members()
            .map(|(name, members)| (name.to_owned(), members.to_vec()))
            .collect::<Vec<_>>(),
        vec![
            (
                "怠速".to_owned(),
                vec![
                    "A/xcp:obs_rpm".to_owned(),
                    "B/xcp:obs_rpm".to_owned(),
                    "A/can:0x100:rpm".to_owned()
                ]
            ),
            (
                "巡航".to_owned(),
                vec!["B/can:0x100:rpm".to_owned(), "A/xcp:obs_rpm".to_owned()]
            ),
        ]
    );
    assert_eq!(workbench.shared_members(), ["A/xcp:obs_rpm"]);
    assert_eq!(workbench.page_calibrations("A"), ["cal_kp"]);
    assert_eq!(workbench.page_calibrations("B"), ["cal_mode"]);
    assert!(workbench.show_page(0));
    assert_eq!(
        workbench.shared_members(),
        ["A/xcp:obs_rpm", "B/xcp:obs_rpm"]
    );
    assert_eq!(workbench.page_calibrations("A"), ["cal_kp"]);
    assert!(workbench.page_calibrations("B").is_empty());
}

#[test]
fn migration_preview_export_and_empty_import_round_trip_without_original_paths() {
    let root = TempDir::new("migration");
    let source = source_tree(root.path());
    let workbench = sample_workbench();
    let layout = openape_desktop_source::project::Layout::capture(&workbench);

    let prepared = prepare_export(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::FullMigration,
    )
    .expect("准备完整迁移");
    assert_eq!(prepared.preview.purpose, ExportPurpose::FullMigration);
    assert_eq!(prepared.preview.format_version, 1);
    assert_eq!(prepared.preview.package_version, 2);
    assert_eq!(prepared.preview.active_page, 1);
    assert_eq!(prepared.preview.channels, ["A", "B"]);
    assert_eq!(prepared.preview.events, [7]);
    assert_eq!(
        prepared
            .preview
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        [
            "project.toml",
            "dependencies/car.dbc",
            "dependencies/ecu.a2l",
            "dependencies/ecu.elf"
        ]
    );
    assert!(prepared.preview.excluded.iter().any(|item| item == "凭据"));
    for field in [
        "replay",
        "token",
        "lease",
        "script",
        "draft",
        "value",
        "adapter.secret",
        "adapter.fields.token",
    ] {
        assert!(
            prepared
                .preview
                .dropped_fields
                .iter()
                .any(|item| item == field),
            "缺少被移除字段 {field}：{:?}",
            prepared.preview.dropped_fields
        );
    }
    let config = &prepared.package.config;
    assert!(config.contains("channel = \"vcan0\""));
    assert!(config.contains("[adapter]"));
    assert!(config.contains("dependencies/ecu.a2l"));
    assert!(config.contains("dependencies/car.dbc"));
    assert!(config.contains("dependencies/ecu.elf"));
    assert!(config.contains("active = 1"));
    for forbidden in [
        "replay",
        "token",
        "lease",
        "script",
        "draft",
        "secret",
        "/home/alice",
        source.to_str().expect("源路径"),
    ] {
        assert!(!config.contains(forbidden), "完整迁移不应包含 {forbidden}");
    }
    assert_eq!(prepared.package.files.len(), 3);
    assert!(matches!(
        preview_export(
            SOURCE_CONFIG,
            &layout,
            &source,
            ExportPurpose::FullMigration
        ),
        Ok(preview) if preview == prepared.preview
    ));

    let package_path = root.path().join("migration.openape");
    let preview = export_project(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::FullMigration,
        &package_path,
    )
    .expect("导出完整迁移");
    assert_eq!(preview, prepared.preview);
    let package = PortableProject::read(&package_path).expect("读回完整迁移包");
    assert_eq!(package.purpose, ExportPurpose::FullMigration);
    assert_eq!(package.purpose_version, 1);
    assert_eq!(package.schema_version, 2);

    let imported_dir = root.path().join("imported");
    fs::create_dir(&imported_dir).expect("创建空导入目录");
    let imported = import_project(&package_path, &imported_dir).expect("导入空工程");
    assert_eq!(imported.purpose, ExportPurpose::FullMigration);
    assert_eq!(imported.format_version, 1);
    assert!(imported.signal.is_none());
    let mut restored = Workbench::new(NonZeroUsize::MIN);
    imported
        .layout
        .clone()
        .restore(&mut restored)
        .expect("恢复布局");
    assert_eq!(restored.active_page(), 1);
    assert_layout(&mut restored);
    assert_eq!(
        entry_names(&imported_dir),
        ["dependencies".to_owned(), "project.toml".to_owned()]
    );
    assert_eq!(
        fs::read(imported_dir.join("dependencies/ecu.elf")).expect("读取导入依赖"),
        ELF_BYTES
    );

    let moved = root.path().join("moved");
    fs::rename(&imported_dir, &moved).expect("移动工程目录");
    let moved = moved.canonicalize().expect("规范路径");
    let opened = Project::open(&moved).expect("异机路径重开");
    let mut moved_workbench = Workbench::new(NonZeroUsize::MIN);
    opened
        .layout
        .clone()
        .restore(&mut moved_workbench)
        .expect("重开布局");
    assert_eq!(moved_workbench.active_page(), 1);
    let a2l_index = opened
        .args
        .iter()
        .position(|arg| arg == "--a2l")
        .expect("重开后 A2L 参数");
    assert_eq!(
        Path::new(&opened.args[a2l_index + 1]),
        moved.join("dependencies/ecu.a2l").as_path()
    );

    let occupied = root.path().join("occupied");
    fs::create_dir(&occupied).expect("创建非空目录");
    fs::write(occupied.join("keep.txt"), b"keep").expect("写入哨兵");
    let error = import_project(&package_path, &occupied).expect_err("非空目录必须拒绝");
    assert!(error.contains("非空"), "{error}");
    assert_eq!(entry_names(&occupied), ["keep.txt"]);
    assert_eq!(
        fs::read(occupied.join("keep.txt")).expect("读取哨兵"),
        b"keep"
    );
    assert_no_temporary_items(root.path());
}

#[test]
fn export_preview_hashes_match_payload_and_dependency_changes() {
    let root = TempDir::new("preview-hash");
    let source = source_tree(root.path());
    let layout = openape_desktop_source::project::Layout::capture(&sample_workbench());
    let digest = |bytes: &[u8]| {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };

    let prepared = prepare_export(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::FullMigration,
    )
    .expect("准备完整迁移");
    let expected = [
        ("project.toml", prepared.package.config.as_bytes()),
        ("dependencies/ecu.a2l", A2L_BYTES),
        ("dependencies/car.dbc", DBC_BYTES),
        ("dependencies/ecu.elf", ELF_BYTES),
    ];
    assert_eq!(prepared.preview.files.len(), expected.len());
    for (path, bytes) in expected {
        let file = prepared
            .preview
            .files
            .iter()
            .find(|file| file.path == path)
            .unwrap_or_else(|| panic!("预览缺少 {path}"));
        assert_eq!(file.size, bytes.len() as u64, "{path}");
        assert_eq!(file.sha256, digest(bytes), "{path}");
    }

    let signal = prepare_export(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::SignalProfile,
    )
    .expect("准备仅信号配置");
    assert_eq!(signal.preview.files.len(), 1);
    assert_eq!(signal.preview.files[0].path, "project.toml");
    assert_eq!(
        signal.preview.files[0].sha256,
        digest(signal.package.config.as_bytes())
    );

    let original = prepared
        .preview
        .files
        .iter()
        .find(|file| file.path == "dependencies/ecu.a2l")
        .expect("完整迁移 A2L 摘要")
        .sha256
        .clone();
    let changed = b"ASAP2_VERSION 1 61\nchanged\n";
    fs::write(source.join("inputs/ecu.a2l"), changed).expect("修改依赖内容");
    let updated = prepare_export(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::FullMigration,
    )
    .expect("依赖变化后重新准备");
    let file = updated
        .preview
        .files
        .iter()
        .find(|file| file.path == "dependencies/ecu.a2l")
        .expect("更新后的 A2L 预览");
    assert_eq!(file.size, changed.len() as u64);
    assert_eq!(file.sha256, digest(changed));
    assert_ne!(file.sha256, original);
    assert_eq!(
        updated
            .package
            .file("dependencies/ecu.a2l")
            .expect("更新后的包内 A2L")
            .bytes
            .as_slice(),
        changed
    );
}

#[test]
fn migration_failure_keeps_existing_package_and_cleanup() {
    let root = TempDir::new("migration-fail");
    let source = source_tree(root.path());
    let workbench = sample_workbench();
    let layout = openape_desktop_source::project::Layout::capture(&workbench);
    let broken = SOURCE_CONFIG.replace("inputs/ecu.a2l", "inputs/missing.a2l");
    let existing = root.path().join("existing.openape");
    PortableProject::new("schema_version = 2\n", Vec::new())
        .expect("构造原包")
        .export(&existing)
        .expect("写入原包");
    let before = fs::read(&existing).expect("读取原包");
    assert!(
        export_project(
            &broken,
            &layout,
            &source,
            ExportPurpose::FullMigration,
            &existing
        )
        .is_err()
    );
    assert_eq!(fs::read(&existing).expect("复读原包"), before);
    assert_no_temporary_items(root.path());
}

#[test]
fn signal_profile_whitelists_content_and_binds_local_definitions() {
    let root = TempDir::new("signal");
    let source = source_tree(root.path());
    let workbench = sample_workbench();
    let layout = openape_desktop_source::project::Layout::capture(&workbench);

    let prepared = prepare_export(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::SignalProfile,
    )
    .expect("准备仅信号配置");
    assert_eq!(prepared.preview.purpose, ExportPurpose::SignalProfile);
    assert_eq!(prepared.preview.format_version, 1);
    assert_eq!(prepared.preview.active_page, 0);
    assert_eq!(prepared.preview.channels, ["A", "B"]);
    assert_eq!(prepared.preview.events, [7]);
    assert_eq!(prepared.preview.files.len(), 1);
    assert_eq!(prepared.preview.files[0].path, "project.toml");
    assert_eq!(prepared.preview.files[0].role, "config");
    for category in [
        "个人布局",
        "车辆连接参数",
        "源文件",
        "绝对路径",
        "脚本",
        "草稿",
        "值",
    ] {
        assert!(
            prepared
                .preview
                .excluded
                .iter()
                .any(|item| item == category),
            "缺少排除类别 {category}"
        );
    }
    for field in [
        "channel",
        "tx_id",
        "rx_id",
        "address_extension",
        "a2l",
        "dbc",
        "elf",
        "adapter",
        "replay",
        "token",
        "lease",
        "script",
        "draft",
        "value",
    ] {
        assert!(
            prepared
                .preview
                .dropped_fields
                .iter()
                .any(|item| item == field),
            "缺少被移除字段 {field}：{:?}",
            prepared.preview.dropped_fields
        );
    }
    assert!(prepared.package.files.is_empty());
    let config = &prepared.package.config;
    let table: toml::Table = toml::from_str(config).expect("解析信号配置");
    assert_eq!(
        table.keys().map(String::as_str).collect::<Vec<_>>(),
        ["schema_version", "signal_profile", "workbench"]
    );
    let workbench_table = table["workbench"].as_table().expect("workbench 表");
    assert!(!workbench_table.contains_key("active"));
    assert!(config.contains("format_version = 1"));
    assert!(config.contains("channels = [\"A\", \"B\"]"));
    assert!(config.contains("events = [7]"));
    assert!(config.contains("cal_kp"));
    assert!(config.contains("cal_mode"));
    for forbidden in [
        "vcan0",
        "xcp_udp",
        "adapter",
        "a2l",
        "dbc",
        "elf",
        "token",
        "secret",
        "lease",
        "script",
        "draft",
        "/home/alice",
        source.to_str().expect("源路径"),
        "active =",
    ] {
        assert!(!config.contains(forbidden), "共享配置不应包含 {forbidden}");
    }
    let parsed = parse_signal_profile(config).expect("解析仅信号配置");
    assert_eq!(parsed.format_version, 1);
    assert_eq!(parsed.pages.len(), 2);
    assert_eq!(
        parsed.pages[0].signals,
        ["A/xcp:obs_rpm", "B/xcp:obs_rpm", "A/can:0x100:rpm"]
    );
    assert_eq!(parsed.pages[0].shared, ["A/xcp:obs_rpm", "B/xcp:obs_rpm"]);
    assert_eq!(parsed.pages[0].calibrations_a, ["cal_kp"]);
    assert_eq!(parsed.pages[1].calibrations_b, ["cal_mode"]);
    assert!(parsed.items.iter().any(|item| item.channel == "A"
        && item.object == "xcp:obs_rpm"
        && item.kind == "observation"));
    assert!(parsed.items.iter().any(|item| item.channel == "B"
        && item.object == "xcp:obs_rpm"
        && item.kind == "observation"));
    assert!(
        parsed.items.iter().any(|item| item.kind == "calibration"
            && item.channel == "A"
            && item.object == "cal_kp")
    );
    assert!(parsed.items.iter().any(|item| item.kind == "calibration"
        && item.channel == "B"
        && item.object == "cal_mode"));
    assert_eq!(
        parsed
            .items
            .iter()
            .filter(|item| item.object == "xcp:obs_rpm")
            .count(),
        2,
        "跨页重复引用应去重为 A/B 两项"
    );

    let package_path = root.path().join("signals.openape");
    prepared.export(&package_path).expect("导出共享包");
    let encoded = PortableProject::read(&package_path).expect("读回共享包");
    assert_eq!(encoded.purpose, ExportPurpose::SignalProfile);
    assert_eq!(encoded.purpose_version, 1);
    assert!(encoded.files.is_empty());
    assert_eq!(
        PortableProject::decode(&encoded.encode().expect("重新编码")).expect("重新解码"),
        encoded
    );

    let imported_dir = root.path().join("signal-imported");
    fs::create_dir(&imported_dir).expect("创建空目录");
    let imported = import_project(&package_path, &imported_dir).expect("导入共享包");
    assert_eq!(imported.purpose, ExportPurpose::SignalProfile);
    assert_eq!(entry_names(&imported_dir), ["project.toml"]);
    let occupied = root.path().join("signal-occupied");
    fs::create_dir(&occupied).expect("创建共享导入非空目录");
    fs::write(occupied.join("keep.txt"), b"keep").expect("写入共享哨兵");
    let error = import_project(&package_path, &occupied).expect_err("非空目录必须拒绝共享导入");
    assert!(error.contains("非空"), "{error}");
    assert_eq!(entry_names(&occupied), ["keep.txt"]);
    let signal = imported.signal.as_ref().expect("共享视图");
    assert_eq!(signal.channels, ["A", "B"]);
    let mut restored = Workbench::new(NonZeroUsize::MIN);
    imported
        .layout
        .clone()
        .restore(&mut restored)
        .expect("恢复共享布局");
    assert_eq!(restored.active_page(), 0);
    assert!(restored.show_page(1));
    assert_eq!(restored.selected(), ["B/can:0x100:rpm", "A/xcp:obs_rpm"]);
    assert_eq!(restored.page_calibrations("B"), ["cal_mode"]);

    let local = LocalCatalog {
        channels: vec![
            LocalChannel {
                id: "A".to_owned(),
                label: "主通道".to_owned(),
                objects: vec![
                    LocalObject {
                        id: "xcp:obs_rpm".to_owned(),
                        name: "rpm".to_owned(),
                        kind: "observation".to_owned(),
                        signature: String::new(),
                    },
                    LocalObject {
                        id: "can:0x100:rpm".to_owned(),
                        name: "can rpm".to_owned(),
                        kind: "can".to_owned(),
                        signature: String::new(),
                    },
                    LocalObject {
                        id: "cal_kp".to_owned(),
                        name: "Kp".to_owned(),
                        kind: "calibration".to_owned(),
                        signature: String::new(),
                    },
                ],
                events: vec![7],
            },
            LocalChannel {
                id: "B".to_owned(),
                label: "副通道".to_owned(),
                objects: vec![
                    LocalObject {
                        id: "xcp:obs_rpm".to_owned(),
                        name: "rpm".to_owned(),
                        kind: "observation".to_owned(),
                        signature: String::new(),
                    },
                    LocalObject {
                        id: "can:0x100:rpm".to_owned(),
                        name: "can rpm".to_owned(),
                        kind: "can".to_owned(),
                        signature: String::new(),
                    },
                    LocalObject {
                        id: "cal_mode".to_owned(),
                        name: "Mode".to_owned(),
                        kind: "calibration".to_owned(),
                        signature: String::new(),
                    },
                ],
                events: vec![7],
            },
        ],
    };
    let report = imported.bind(&local).expect("绑定共享配置");
    assert!(report.is_complete(), "{:?}", report.entries);
    assert!(report.issues().next().is_none());
    let a_rpm = report
        .entries
        .iter()
        .find(|entry| {
            entry.kind == "observation" && entry.channel == "A" && entry.object == "xcp:obs_rpm"
        })
        .expect("A 转速绑定");
    let b_rpm = report
        .entries
        .iter()
        .find(|entry| {
            entry.kind == "observation" && entry.channel == "B" && entry.object == "xcp:obs_rpm"
        })
        .expect("B 转速绑定");
    assert_eq!(a_rpm.status, BindingStatus::Bound);
    assert_eq!(b_rpm.status, BindingStatus::Bound);
    assert_eq!(a_rpm.local.as_deref(), Some("xcp:obs_rpm"));
    assert_eq!(b_rpm.local.as_deref(), Some("xcp:obs_rpm"));
    assert_ne!(a_rpm.channel, b_rpm.channel);
    assert!(
        report
            .entries
            .iter()
            .any(|entry| entry.kind == "event" && entry.status == BindingStatus::Bound)
    );
    assert_eq!(imported.signal.as_ref().expect("绑定后视图不变"), signal);
}

#[test]
fn binding_reports_missing_same_name_ambiguous_and_incompatible_items() {
    let root = TempDir::new("bind-issues");
    let source = source_tree(root.path());
    let layout = openape_desktop_source::project::Layout::capture(&sample_workbench());
    let prepared = prepare_export(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::SignalProfile,
    )
    .expect("准备共享配置");
    let profile = parse_signal_profile(&prepared.package.config).expect("解析共享配置");

    let channel = |objects: Vec<LocalObject>, events: Vec<u16>| LocalChannel {
        id: "A".to_owned(),
        label: String::new(),
        objects,
        events,
    };
    let other = LocalChannel {
        id: "B".to_owned(),
        label: String::new(),
        objects: vec![
            LocalObject {
                id: "xcp:obs_rpm".to_owned(),
                name: "rpm".to_owned(),
                kind: "observation".to_owned(),
                signature: "u16".to_owned(),
            },
            LocalObject {
                id: "can:0x100:rpm".to_owned(),
                name: "can rpm".to_owned(),
                kind: "can".to_owned(),
                signature: String::new(),
            },
            LocalObject {
                id: "cal_mode".to_owned(),
                name: "Mode".to_owned(),
                kind: "calibration".to_owned(),
                signature: String::new(),
            },
        ],
        events: vec![7],
    };

    let same_name = LocalCatalog {
        channels: vec![
            channel(
                vec![
                    LocalObject {
                        id: "xcp:other_rpm".to_owned(),
                        name: "xcp:obs_rpm".to_owned(),
                        kind: "observation".to_owned(),
                        signature: String::new(),
                    },
                    LocalObject {
                        id: "can:0x100:rpm".to_owned(),
                        name: "can rpm".to_owned(),
                        kind: "can".to_owned(),
                        signature: String::new(),
                    },
                    LocalObject {
                        id: "cal_kp".to_owned(),
                        name: "Kp".to_owned(),
                        kind: "calibration".to_owned(),
                        signature: String::new(),
                    },
                ],
                vec![7],
            ),
            other.clone(),
        ],
    };
    let report = openape_desktop_source::project::bind_signal_profile(&profile, &same_name);
    assert!(!report.is_complete());
    let missing = openape_desktop_source::project::bind_signal_profile(&profile, &same_name)
        .entries
        .into_iter()
        .find(|entry| {
            entry.kind == "observation" && entry.channel == "A" && entry.object == "xcp:obs_rpm"
        })
        .expect("A 转速条目");
    assert_eq!(missing.status, BindingStatus::Missing);
    assert!(missing.detail.contains("同名"), "{}", missing.detail);
    assert!(
        openape_desktop_source::project::bind_signal_profile(&profile, &same_name)
            .entries
            .iter()
            .any(|entry| entry.kind == "observation"
                && entry.channel == "B"
                && entry.object == "xcp:obs_rpm"
                && entry.status == BindingStatus::Bound),
        "B 通道应按稳定 ID 正常绑定"
    );

    let ambiguous = LocalCatalog {
        channels: vec![
            channel(
                vec![
                    LocalObject {
                        id: "xcp:obs_rpm".to_owned(),
                        name: "rpm".to_owned(),
                        kind: "observation".to_owned(),
                        signature: String::new(),
                    },
                    LocalObject {
                        id: "xcp:obs_rpm".to_owned(),
                        name: "rpm copy".to_owned(),
                        kind: "observation".to_owned(),
                        signature: String::new(),
                    },
                ],
                vec![7],
            ),
            LocalChannel {
                label: "duplicate".to_owned(),
                ..other.clone()
            },
            LocalChannel {
                id: "B".to_owned(),
                label: "duplicate-2".to_owned(),
                objects: Vec::new(),
                events: Vec::new(),
            },
        ],
    };
    let report = openape_desktop_source::project::bind_signal_profile(&profile, &ambiguous);
    assert!(!report.is_complete());
    assert!(report.entries.iter().any(|entry| entry.kind == "channel"
        && entry.channel == "B"
        && entry.status == BindingStatus::Ambiguous));
    assert!(
        report
            .entries
            .iter()
            .any(|entry| entry.kind == "observation"
                && entry.channel == "A"
                && entry.object == "xcp:obs_rpm"
                && entry.status == BindingStatus::Ambiguous)
    );

    let incompatible = LocalCatalog {
        channels: vec![
            channel(
                vec![
                    LocalObject {
                        id: "xcp:obs_rpm".to_owned(),
                        name: "rpm".to_owned(),
                        kind: "calibration".to_owned(),
                        signature: "u16".to_owned(),
                    },
                    LocalObject {
                        id: "can:0x100:rpm".to_owned(),
                        name: "can rpm".to_owned(),
                        kind: "can".to_owned(),
                        signature: String::new(),
                    },
                    LocalObject {
                        id: "cal_kp".to_owned(),
                        name: "Kp".to_owned(),
                        kind: "calibration".to_owned(),
                        signature: String::new(),
                    },
                ],
                Vec::new(),
            ),
            other.clone(),
        ],
    };
    let mut signed_profile = profile.clone();
    signed_profile
        .items
        .iter_mut()
        .find(|item| item.channel == "B" && item.object == "xcp:obs_rpm")
        .expect("B 转速项")
        .signature = "u32".to_owned();
    let report =
        openape_desktop_source::project::bind_signal_profile(&signed_profile, &incompatible);
    assert!(!report.is_complete());
    assert!(
        report
            .entries
            .iter()
            .any(|entry| entry.kind == "observation"
                && entry.channel == "A"
                && entry.object == "xcp:obs_rpm"
                && entry.status == BindingStatus::Incompatible)
    );
    assert!(
        report
            .entries
            .iter()
            .any(|entry| entry.kind == "observation"
                && entry.channel == "B"
                && entry.object == "xcp:obs_rpm"
                && entry.status == BindingStatus::Incompatible)
    );
    assert!(report.entries.iter().any(|entry| entry.kind == "event"
        && entry.object == "7"
        && entry.status == BindingStatus::Incompatible));
}

#[test]
fn signal_import_rejects_out_of_bounds_fields_without_touching_target() {
    let root = TempDir::new("signal-reject");
    let source = source_tree(root.path());
    let layout = openape_desktop_source::project::Layout::capture(&sample_workbench());
    let valid = prepare_export(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::SignalProfile,
    )
    .expect("准备共享配置")
    .package
    .config;
    let with_channel = format!("channel = \"vcan0\"\n{valid}");
    let with_active = valid.replace("[workbench]\n", "[workbench]\nactive = 1\n");
    let with_extra_section = format!("{valid}\n[credentials]\ntoken = \"x\"\n");
    let future_version = valid.replace("format_version = 1", "format_version = 2");
    for (name, config, expected) in [
        ("channel", with_channel, "越界字段"),
        ("active", with_active, "workbench"),
        ("section", with_extra_section, "越界字段"),
        ("version", future_version, "高于"),
    ] {
        let package = PortableProject::new_for(ExportPurpose::SignalProfile, config, Vec::new())
            .expect("构造待测包");
        let path = root.path().join(format!("{name}.openape"));
        package.export(&path).expect("导出待测包");
        let target = root.path().join(format!("target-{name}"));
        fs::create_dir(&target).expect("创建空目录");
        let error = import_project(&path, &target).expect_err("越界共享配置必须拒绝");
        assert!(
            error.contains(expected),
            "{name} 错误应包含 {expected}：{error}"
        );
        assert!(fs::read_dir(&target).expect("读取目标").next().is_none());
    }

    let with_file = PortableProject::new_for(
        ExportPurpose::SignalProfile,
        valid,
        vec![PortableFile::new(
            "dependencies/ecu.a2l",
            openape_desktop_source::portable::DependencyKind::A2l,
            A2L_BYTES,
        )],
    )
    .expect_err("共享包不得携带源文件");
    assert!(with_file.contains("仅信号配置"));
    assert_no_temporary_items(root.path());
}

#[test]
fn grouped_dual_channel_packages_are_portable() {
    use openape_desktop_source::project::Layout;
    let root = TempDir::new("groups");
    let source = source_tree(root.path());
    let mut model = sample_workbench();
    assert!(model.create_page_group("动力"));
    model
        .set_page_group_members("动力", &["B/can:0x100:rpm".into()])
        .expect("分组");
    assert!(model.set_page_group_collapsed("动力", true));
    model.view = openape_workbench::WorkspaceView::Mixed;
    model.set_chart_hidden(true);
    let layout = Layout::capture(&model);
    let output = std::env::var_os("OPENAPE_TEST_EXPORT_DIR").map(PathBuf::from);
    let input = std::env::var_os("OPENAPE_TEST_IMPORT_DIR").map(PathBuf::from);
    for purpose in [ExportPurpose::FullMigration, ExportPurpose::SignalProfile] {
        let name = format!("{}.oape", purpose.as_str());
        let file = output.as_deref().unwrap_or(root.path()).join(&name);
        assert!(!file.exists());
        export_project(SOURCE_CONFIG, &layout, &source, purpose, &file).expect("导出");
        let package = input.as_ref().map_or(file, |dir| dir.join(name));
        let imported = import_project(&package, &root.path().join(purpose.as_str())).expect("导入");
        assert_eq!(imported.purpose, purpose);
        let mut restored = Workbench::new(NonZeroUsize::MIN);
        imported.layout.restore(&mut restored).expect("恢复");
        assert_eq!(
            restored.active_page(),
            usize::from(purpose == ExportPurpose::FullMigration)
        );
        assert_eq!(restored.all_page_groups(), model.all_page_groups());
        if restored.active_page() == 0 {
            assert!(restored.show_page(1));
        }
        let full = purpose == ExportPurpose::FullMigration;
        assert_eq!(restored.chart_hidden(), full);
        assert_eq!(
            restored.view,
            if full { model.view } else { Default::default() }
        );
        restored.view = model.view;
        restored.set_chart_hidden(true);
        assert_eq!(Layout::capture(&restored), layout);
        assert_layout(&mut restored);
    }
}

#[test]
fn exports_strip_nested_credentials_runtime_and_absolute_source_paths() {
    let root = TempDir::new("sanitize");
    let source = source_tree(root.path());
    let layout = openape_desktop_source::project::Layout::capture(&sample_workbench());
    let quote = |path: &Path| {
        let text = path.to_string_lossy().replace('\\', "\\\\");
        format!("\"{}\"", text.replace('"', "\\\""))
    };
    let config = format!(
        r#"schema_version = 2
channel = "vcan0"
tx_id = 0x600
rx_id = 0x601
daq_event = 7
address_extension = 2
a2l = {}
dbc = {}
elf = {}
replay = "/private/operator/run.asc"
recording = "/private/operator/run.mf4"
log_dir = "/private/operator/logs"
toolchain = "/private/toolchain/bin"
token = "top-secret-token-75"
lease = "runtime-lease-75"
script = "/private/operator/link.lua"
draft = "draft-marker-75"
value = 42

[credentials]
token = "nested-credential-marker-75"

[runtime]
lease = "nested-lease-marker-75"

[adapter]
source_id = "bench-75"
timeout_ms = 500
reconnect_attempts = 1
reconnect_delay_ms = 10
secret = "adapter-secret-marker-75"
headers = {{ authorization = "Bearer header-secret-marker-75" }}

[[adapter.fields]]
id = "rpm"
can_id = 0x100
extended = false
frame_len = 8
start_bit = 0
width = 16
endian = "little"
signed = false
scale = 1.0
offset = 0.0
token = "field-secret-marker-75"
"#,
        quote(&source.join("inputs/ecu.a2l")),
        quote(&source.join("inputs/car.dbc")),
        quote(&source.join("inputs/ecu.elf")),
    );
    let markers = [
        "top-secret-token-75",
        "runtime-lease-75",
        "nested-credential-marker-75",
        "nested-lease-marker-75",
        "draft-marker-75",
        "adapter-secret-marker-75",
        "header-secret-marker-75",
        "field-secret-marker-75",
        "/private/operator",
        "/private/toolchain",
        source.to_str().expect("源路径"),
    ];

    let full = prepare_export(&config, &layout, &source, ExportPurpose::FullMigration)
        .expect("准备完整迁移");
    for field in [
        "credentials",
        "runtime",
        "recording",
        "log_dir",
        "toolchain",
        "token",
        "lease",
        "script",
        "draft",
        "value",
        "replay",
        "adapter.secret",
        "adapter.headers",
        "adapter.fields.token",
    ] {
        assert!(
            full.preview.dropped_fields.iter().any(|item| item == field),
            "缺少被移除字段 {field}：{:?}",
            full.preview.dropped_fields
        );
    }
    for category in ["凭据", "运行时租约", "日志与录制", "在线工具链", "绝对路径"]
    {
        assert!(
            full.preview.excluded.iter().any(|item| item == category),
            "缺少排除类别 {category}"
        );
    }
    for path in [
        "dependencies/ecu.a2l",
        "dependencies/car.dbc",
        "dependencies/ecu.elf",
    ] {
        assert!(full.package.config.contains(path), "缺少包内引用 {path}");
    }
    assert!(full.package.config.contains("source_id = \"bench-75\""));
    assert!(full.package.config.contains("timeout_ms = 500"));
    assert_eq!(full.package.files.len(), 3);
    let encoded = full.package.encode().expect("编码完整迁移包");
    let preview_debug = format!("{:?}", full.preview);
    for marker in markers {
        assert!(
            !full.package.config.contains(marker),
            "完整迁移配置不应包含 {marker}"
        );
        assert!(
            !preview_debug.contains(marker),
            "完整迁移预览不应包含 {marker}"
        );
        assert!(
            !encoded
                .windows(marker.len())
                .any(|window| window == marker.as_bytes()),
            "完整迁移包字节不应包含 {marker}"
        );
    }

    let missing_base = root.path().join("source-files-not-needed");
    let signal = prepare_export(
        &config,
        &layout,
        &missing_base,
        ExportPurpose::SignalProfile,
    )
    .expect("仅信号导出不应读取工程目录或源文件");
    assert!(signal.package.files.is_empty());
    let table: toml::Table = toml::from_str(&signal.package.config).expect("解析信号配置");
    assert_eq!(
        table.keys().map(String::as_str).collect::<Vec<_>>(),
        ["schema_version", "signal_profile", "workbench"]
    );
    let workbench = table["workbench"].as_table().expect("workbench 表");
    for key in ["active", "view", "chart_hidden"] {
        assert!(
            !workbench.contains_key(key),
            "共享配置不应包含布局字段 {key}"
        );
    }
    for forbidden in [
        "vcan0",
        "bench-75",
        "timeout_ms",
        "reconnect_attempts",
        "adapter",
        "active =",
        "view =",
        "chart_hidden",
    ] {
        assert!(
            !signal.package.config.contains(forbidden),
            "共享配置不应包含 {forbidden}"
        );
    }
    let encoded = signal.package.encode().expect("编码共享包");
    let preview_debug = format!("{:?}", signal.preview);
    for marker in markers {
        assert!(
            !signal.package.config.contains(marker),
            "共享配置不应包含 {marker}"
        );
        assert!(!preview_debug.contains(marker), "共享预览不应包含 {marker}");
        assert!(
            !encoded
                .windows(marker.len())
                .any(|window| window == marker.as_bytes()),
            "共享包字节不应包含 {marker}"
        );
    }
    assert_no_temporary_items(root.path());
}

#[test]
fn signal_import_rejects_personal_layout_and_profile_fields_without_touching_empty_target() {
    let root = TempDir::new("signal-personal");
    let source = source_tree(root.path());
    let layout = openape_desktop_source::project::Layout::capture(&sample_workbench());
    let valid = prepare_export(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::SignalProfile,
    )
    .expect("准备共享配置")
    .package
    .config;
    let with_view = valid.replace("[workbench]\n", "[workbench]\nview = \"calibration\"\n");
    let with_chart_hidden = valid.replace("[workbench]\n", "[workbench]\nchart_hidden = true\n");
    let with_nested_token = valid.replace(
        "[workbench]\n",
        "token = \"nested-profile-marker\"\n\n[workbench]\n",
    );
    let with_runtime = format!("{valid}\n[runtime]\nlease = \"profile-runtime-marker\"\n");
    let without_workbench = valid
        .split_once("\n[workbench]")
        .map(|(head, _)| head.to_owned())
        .expect("共享配置含 workbench");
    let future_schema = valid.replace("schema_version = 2", "schema_version = 3");
    for (name, config, expected) in [
        ("view", with_view, "workbench"),
        ("chart-hidden", with_chart_hidden, "workbench"),
        ("profile-token", with_nested_token, "signal_profile"),
        ("runtime", with_runtime, "越界字段"),
        ("no-workbench", without_workbench, "缺少 workbench"),
        ("schema", future_schema, "高于"),
    ] {
        let package = PortableProject::new_for(ExportPurpose::SignalProfile, config, Vec::new())
            .expect("构造待测包");
        let path = root.path().join(format!("{name}.openape"));
        package.export(&path).expect("导出待测包");
        let target = root.path().join(format!("target-{name}"));
        fs::create_dir(&target).expect("创建空目标");
        let error = import_project(&path, &target).expect_err("越界共享配置必须拒绝");
        assert!(
            error.contains(expected),
            "{name} 错误应包含 {expected}：{error}"
        );
        assert!(entry_names(&target).is_empty(), "{name} 不应写入目标");
        assert_no_temporary_items(root.path());
    }
}

#[test]
fn import_rejects_unsafe_targets_and_damaged_packages_without_writing_empty_project() {
    let root = TempDir::new("import-negatives");
    let source = source_tree(root.path());
    let layout = openape_desktop_source::project::Layout::capture(&sample_workbench());
    let packages = [
        (
            "full",
            prepare_export(
                SOURCE_CONFIG,
                &layout,
                &source,
                ExportPurpose::FullMigration,
            )
            .expect("准备完整迁移")
            .package,
        ),
        (
            "signal",
            prepare_export(
                SOURCE_CONFIG,
                &layout,
                &source,
                ExportPurpose::SignalProfile,
            )
            .expect("准备共享配置")
            .package,
        ),
    ];
    for (label, package) in &packages {
        let package_path = root.path().join(format!("{label}.openape"));
        package.export(&package_path).expect("导出待导入包");

        let occupied = root.path().join(format!("occupied-{label}"));
        fs::create_dir_all(occupied.join("dependencies")).expect("创建非空目标");
        fs::write(
            occupied.join("project.toml"),
            b"schema_version = 2\nkeep = true\n",
        )
        .expect("写入既有配置");
        fs::write(occupied.join("dependencies/ecu.a2l"), b"KEEP").expect("写入既有依赖");
        let occupied_names = entry_names(&occupied);
        let error = import_project(&package_path, &occupied).expect_err("非空目标必须拒绝");
        assert!(error.contains("非空"), "{label}: {error}");
        assert_eq!(entry_names(&occupied), occupied_names);
        assert_eq!(
            fs::read(occupied.join("project.toml")).expect("复读既有配置"),
            b"schema_version = 2\nkeep = true\n"
        );
        assert_eq!(
            fs::read(occupied.join("dependencies/ecu.a2l")).expect("复读既有依赖"),
            b"KEEP"
        );

        let nested = root.path().join(format!("nested-{label}"));
        fs::create_dir_all(nested.join("empty-child")).expect("创建只含空子目录的目标");
        let error = import_project(&package_path, &nested).expect_err("只有空子目录也不是空工程");
        assert!(error.contains("非空"), "{label}: {error}");
        assert_eq!(entry_names(&nested), ["empty-child"]);
        assert!(entry_names(&nested.join("empty-child")).is_empty());

        let file_target = root.path().join(format!("file-{label}"));
        fs::write(&file_target, b"existing-file").expect("创建普通文件目标");
        let error = import_project(&package_path, &file_target).expect_err("普通文件必须拒绝");
        assert!(error.contains("真实目录"), "{label}: {error}");
        assert_eq!(
            fs::read(&file_target).expect("复读普通文件目标"),
            b"existing-file"
        );

        let missing_parent = root
            .path()
            .join(format!("missing-{label}"))
            .join("imported");
        let error = import_project(&package_path, &missing_parent).expect_err("缺失父目录必须拒绝");
        assert!(error.contains("父目录"), "{label}: {error}");
        assert!(!missing_parent.exists());
        assert!(!missing_parent.parent().expect("目标父路径").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let real = root.path().join(format!("real-{label}"));
            fs::create_dir(&real).expect("创建真实空目录");
            let linked = root.path().join(format!("linked-{label}"));
            symlink(&real, &linked).expect("创建符号链接目标");
            let error = import_project(&package_path, &linked).expect_err("符号链接目标必须拒绝");
            assert!(error.contains("真实目录"), "{label}: {error}");
            assert!(
                fs::symlink_metadata(&linked)
                    .expect("读取符号链接")
                    .file_type()
                    .is_symlink()
            );
            assert!(entry_names(&real).is_empty());
        }
    }

    let full_package = &packages[0].1;
    let valid = root.path().join("damaged-source.openape");
    full_package.export(&valid).expect("导出损坏样本源包");
    let mut bytes = fs::read(&valid).expect("读取样本包");
    bytes.pop().expect("包字节非空");
    let damaged = root.path().join("damaged.openape");
    fs::write(&damaged, bytes).expect("写入截断包");
    let target = root.path().join("damaged-target");
    fs::create_dir(&target).expect("创建空导入目标");
    let error = import_project(&damaged, &target).expect_err("截断包必须拒绝");
    assert!(error.contains("截断"), "{error}");
    assert!(entry_names(&target).is_empty());
    assert_no_temporary_items(root.path());
}

#[test]
fn both_package_purposes_import_empty_targets_and_preserve_non_empty_state_before_decode() {
    let root = TempDir::new("both-import");
    let source = source_tree(root.path());
    let layout = openape_desktop_source::project::Layout::capture(&sample_workbench());
    let packages = [
        (
            "full",
            prepare_export(
                SOURCE_CONFIG,
                &layout,
                &source,
                ExportPurpose::FullMigration,
            )
            .expect("准备完整迁移")
            .package,
        ),
        (
            "signal",
            prepare_export(
                SOURCE_CONFIG,
                &layout,
                &source,
                ExportPurpose::SignalProfile,
            )
            .expect("准备共享配置")
            .package,
        ),
    ];

    for (label, package) in packages {
        let package_path = root.path().join(format!("{label}.openape"));
        package.export(&package_path).expect("导出待导入包");

        let absent = root.path().join(format!("absent-{label}"));
        let imported_absent = import_project(&package_path, &absent).expect("导入到不存在的空工程");
        assert_eq!(imported_absent.purpose, package.purpose);
        let absent_tree = snapshot_tree(&absent);
        assert!(!absent_tree.is_empty());

        let empty = root.path().join(format!("empty-{label}"));
        fs::create_dir(&empty).expect("创建已有空工程目录");
        let imported_empty = import_project(&package_path, &empty).expect("导入到已有空工程目录");
        assert_eq!(imported_empty, imported_absent);
        assert_eq!(snapshot_tree(&empty), absent_tree);

        let mut damaged_bytes = fs::read(&package_path).expect("读取待破坏包");
        damaged_bytes.pop().expect("包字节非空");
        let damaged = root.path().join(format!("damaged-{label}.openape"));
        fs::write(&damaged, damaged_bytes).expect("写入截断包");

        let before = snapshot_tree(&empty);
        let error = import_project(&damaged, &empty).expect_err("非空目标必须先于包解码拒绝");
        assert!(error.contains("非空"), "{label}: {error}");
        assert_eq!(snapshot_tree(&empty), before);

        let remap = DeviceRemap::parse("A=本地", "").expect("非空重映射");
        let error = import_project_remapped(&damaged, &empty, &LocalCatalog::default(), &remap)
            .expect_err("重映射入口也必须先拒绝非空目标");
        assert!(error.contains("非空"), "{label}: {error}");
        assert_eq!(snapshot_tree(&empty), before);

        let untouched = root.path().join(format!("untouched-{label}"));
        let error = import_project(&damaged, &untouched).expect_err("截断包必须拒绝");
        assert!(error.contains("截断"), "{label}: {error}");
        assert!(!untouched.exists());
    }
    assert_no_temporary_items(root.path());
}

#[test]
fn invalid_package_configs_preserve_absent_and_empty_targets_for_both_purposes() {
    let root = TempDir::new("invalid-both-import");
    let source = source_tree(root.path());
    let layout = openape_desktop_source::project::Layout::capture(&sample_workbench());
    let full = prepare_export(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::FullMigration,
    )
    .expect("准备完整迁移")
    .package;
    let signal = prepare_export(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::SignalProfile,
    )
    .expect("准备共享配置")
    .package;
    let without_schema = |config: &str| {
        config
            .lines()
            .filter(|line| !line.trim_start().starts_with("schema_version"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let future = |config: &str| config.replace("schema_version = 2", "schema_version = 3");
    let full_missing_dependency = full
        .config
        .replace("dependencies/ecu.a2l", "dependencies/missing.a2l");
    let signal_out_of_bounds = format!("token = \"hidden\"\n{}", signal.config);

    let cases = [
        (
            "conflicting-sources",
            ExportPurpose::FullMigration,
            format!("xcp_udp = '127.0.0.1:5555'\n{}", full.config),
            full.files.clone(),
            "多个连接来源",
        ),
        (
            "full-future",
            ExportPurpose::FullMigration,
            future(&full.config),
            full.files.clone(),
            "高于",
        ),
        (
            "full-missing-version",
            ExportPurpose::FullMigration,
            without_schema(&full.config),
            full.files.clone(),
            "schema_version",
        ),
        (
            "full-missing-dependency",
            ExportPurpose::FullMigration,
            full_missing_dependency,
            full.files.clone(),
            "不在便携包内",
        ),
        (
            "signal-future",
            ExportPurpose::SignalProfile,
            future(&signal.config),
            Vec::new(),
            "高于",
        ),
        (
            "signal-missing-version",
            ExportPurpose::SignalProfile,
            without_schema(&signal.config),
            Vec::new(),
            "schema_version",
        ),
        (
            "signal-out-of-bounds",
            ExportPurpose::SignalProfile,
            signal_out_of_bounds,
            Vec::new(),
            "越界字段",
        ),
    ];

    for (name, purpose, config, files, expected) in cases {
        let package = PortableProject::new_for(purpose, config, files).expect("构造待测异常包");
        let package_path = root.path().join(format!("{name}.openape"));
        package.export(&package_path).expect("导出待测异常包");

        let empty = root.path().join(format!("empty-{name}"));
        fs::create_dir(&empty).expect("创建空目标");
        let error = import_project(&package_path, &empty).expect_err("异常包必须拒绝");
        assert!(error.contains(expected), "{name}: {error}");
        assert!(snapshot_tree(&empty).is_empty(), "{name} 空目录被修改");

        let absent = root.path().join(format!("absent-{name}"));
        let error = import_project(&package_path, &absent).expect_err("异常包必须拒绝");
        assert!(error.contains(expected), "{name}: {error}");
        assert!(!absent.exists(), "{name} 不存在的目标被创建");
    }
    assert_no_temporary_items(root.path());
}

#[test]
fn legacy_v1_full_migration_import_restores_default_layout() {
    let root = TempDir::new("legacy-v1-import");
    let package = PortableProject::new("schema_version = 1\nchannel = \"vcan0\"\n", Vec::new())
        .expect("构造兼容旧工程包");
    let package_path = root.path().join("legacy.openape");
    package.export(&package_path).expect("写入旧工程包");

    let target = root.path().join("imported");
    let imported = import_project(&package_path, &target).expect("导入旧工程");
    assert_eq!(imported.package.config, package.config);
    assert_eq!(
        imported.layout,
        openape_desktop_source::project::Layout::parse(&package.config)
            .expect("解析旧工程默认布局")
    );
}

fn remap_object(id: &str, kind: &str) -> LocalObject {
    LocalObject {
        id: id.to_owned(),
        name: id.to_owned(),
        kind: kind.to_owned(),
        signature: String::new(),
    }
}

fn remap_device_catalog() -> LocalCatalog {
    let channel = |id: &str, label: &str, objects: Vec<LocalObject>| LocalChannel {
        id: id.to_owned(),
        label: label.to_owned(),
        objects,
        events: vec![7],
    };
    LocalCatalog {
        channels: vec![
            channel("A", "主标定", vec![remap_object("cal_kp", "calibration")]),
            channel("B", "副标定", vec![remap_object("cal_mode", "calibration")]),
            channel(
                "本地采集",
                "模拟 ECU",
                vec![remap_object("xcp:local_rpm", "observation")],
            ),
            channel(
                "本地CAN",
                "本机 CAN",
                vec![remap_object("can:local_frame", "can")],
            ),
        ],
    }
}

fn remap_source_layout() -> openape_desktop_source::project::Layout {
    let mut workbench = Workbench::new(NonZeroUsize::MIN);
    workbench
        .restore_pages_with_shared_and_calibrations(
            vec![(
                "迁移".to_owned(),
                vec![
                    "旧通道/xcp:obs_rpm".to_owned(),
                    "default/can:0x100:rpm".to_owned(),
                ],
            )],
            vec![vec!["旧通道/xcp:obs_rpm".to_owned()]],
            vec![vec!["cal_kp".to_owned()]],
            vec![vec!["cal_mode".to_owned()]],
            0,
        )
        .expect("建立待重映射布局");
    assert!(workbench.create_page_group("动力"));
    workbench
        .set_page_group_members(
            "动力",
            &[
                "旧通道/xcp:obs_rpm".to_owned(),
                "default/can:0x100:rpm".to_owned(),
            ],
        )
        .expect("设置重映射分组");
    assert!(workbench.set_page_group_collapsed("动力", true));
    openape_desktop_source::project::Layout::capture(&workbench)
}

#[test]
fn device_remap_text_rejects_duplicates_and_malformed_lines() {
    let parsed = DeviceRemap::parse(
        "旧通道=本地采集\n# 忽略注释",
        "旧通道/xcp:obs_rpm=本地采集/xcp:local_rpm\ncan:local=本地CAN/can:local_frame",
    )
    .expect("解析重映射文本");
    assert_eq!(parsed.channels[0].from, "旧通道");
    assert_eq!(parsed.channels[0].to, "本地采集");
    assert_eq!(parsed.objects[1].from_channel, "default");
    assert_eq!(parsed.objects[1].from_object, "can:local");

    for (channels, objects) in [
        ("旧通道=本地采集\n旧通道=另一通道", ""),
        ("", "旧通道/xcp:rpm=A/xcp:rpm\n旧通道/xcp:rpm=B/xcp:rpm"),
    ] {
        let error = DeviceRemap::parse(channels, objects).expect_err("重复映射必须拒绝");
        assert!(error.contains("重复源"), "{error}");
    }
    assert!(DeviceRemap::parse("缺少等号", "").is_err());
    assert!(DeviceRemap::parse("A=B=C", "").is_err());
}

#[test]
fn remapped_import_applies_device_bindings_and_exposes_display_report() {
    let root = TempDir::new("device-remap");
    let source = source_tree(root.path());
    let layout = remap_source_layout();
    let local = remap_device_catalog();
    let remap = DeviceRemap::parse(
        "旧通道 = 本地采集\ndefault = 本地CAN",
        "旧通道/xcp:obs_rpm = 本地采集/xcp:local_rpm\ndefault/can:0x100:rpm = 本地CAN/can:local_frame",
    )
    .expect("解析设备重映射");

    for (purpose, label) in [
        (ExportPurpose::FullMigration, "full"),
        (ExportPurpose::SignalProfile, "signal"),
    ] {
        let package_path = root.path().join(format!("{label}.openape"));
        export_project(SOURCE_CONFIG, &layout, &source, purpose, &package_path)
            .expect("导出待重映射工程");

        let plain_dir = root.path().join(format!("plain-{label}"));
        fs::create_dir(&plain_dir).expect("创建未重映射导入目录");
        let plain = import_project(&package_path, &plain_dir).expect("未重映射导入");
        let before = plain.binding_report(&local).expect("生成重映射前报告");
        assert!(!before.is_complete());
        let before_lines = before.display_lines();
        assert!(before_lines[0].contains("缺失"), "{before_lines:?}");

        let channels_only = DeviceRemap::parse("旧通道=本地采集\ndefault=本地CAN", "").unwrap();
        let rejected = root.path().join(format!("unresolved-{label}"));
        let error = import_project_remapped(&package_path, &rejected, &local, &channels_only)
            .expect_err("通道存在但目标对象未绑定时禁止写盘");
        assert!(error.contains("仍有未绑定项"), "{error}");
        assert!(!rejected.exists());
        let expected = plain.remap(&local, &remap).expect("纯重映射预检");
        assert!(
            expected.report.is_complete(),
            "{:?}",
            expected.report.issues().collect::<Vec<_>>()
        );

        let target = root.path().join(format!("mapped-{label}"));
        fs::create_dir(&target).expect("创建重映射导入目录");
        let imported = import_project_remapped(&package_path, &target, &local, &remap)
            .expect("原子导入重映射工程");
        assert_eq!(imported.layout, expected.layout);
        assert_eq!(imported.package.config, expected.config);

        let mut workbench = Workbench::new(NonZeroUsize::MIN);
        imported
            .layout
            .clone()
            .restore(&mut workbench)
            .expect("恢复重映射布局");
        assert_eq!(
            workbench.selected(),
            ["本地采集/xcp:local_rpm", "本地CAN/can:local_frame"]
        );
        assert_eq!(workbench.shared_members(), ["本地采集/xcp:local_rpm"]);
        assert_eq!(workbench.page_calibrations("A"), ["cal_kp"]);
        assert_eq!(workbench.page_calibrations("B"), ["cal_mode"]);
        assert_eq!(
            workbench.page_group_of("本地采集/xcp:local_rpm"),
            Some("动力")
        );
        assert_eq!(
            workbench.page_group_of("本地CAN/can:local_frame"),
            Some("动力")
        );
        assert_eq!(workbench.page_group_collapsed("动力"), Some(true));

        let report = imported.binding_report(&local).expect("生成本地绑定报告");
        assert!(
            report.is_complete(),
            "{:?}",
            report.issues().collect::<Vec<_>>()
        );
        let lines = report.display_lines();
        assert!(lines[0].starts_with("绑定结果：已绑定 "), "{lines:?}");
        assert!(lines.iter().any(|line| line.contains("本地采集")));
        assert!(!lines.join("\n").contains(source.to_str().expect("源路径")));

        let table: toml::Table = toml::from_str(&imported.package.config).expect("解析导入配置");
        let workbench = table["workbench"].as_table().expect("workbench 表");
        assert!(workbench.contains_key("groups"));
        match purpose {
            ExportPurpose::FullMigration => {
                assert_eq!(
                    fs::read(target.join("dependencies/ecu.a2l")).expect("读取重映射依赖"),
                    A2L_BYTES
                );
                assert!(workbench.contains_key("active"));
            }
            ExportPurpose::SignalProfile => {
                assert!(!workbench.contains_key("active"));
                assert!(!workbench.contains_key("view"));
                assert!(!workbench.contains_key("chart_hidden"));
                assert_eq!(entry_names(&target), ["project.toml"]);
                let channels = table["signal_profile"]["channels"]
                    .as_array()
                    .expect("signal_profile.channels");
                assert!(
                    channels
                        .iter()
                        .any(|channel| channel.as_str() == Some("本地采集"))
                );
                assert!(
                    channels
                        .iter()
                        .any(|channel| channel.as_str() == Some("本地CAN"))
                );
            }
        }
    }
    assert_no_temporary_items(root.path());
}

#[test]
fn remapped_import_rejects_missing_and_same_name_targets_without_writing() {
    let root = TempDir::new("device-remap-fail");
    let source = source_tree(root.path());
    let layout = remap_source_layout();
    let package_path = root.path().join("full.openape");
    export_project(
        SOURCE_CONFIG,
        &layout,
        &source,
        ExportPurpose::FullMigration,
        &package_path,
    )
    .expect("导出失败样例包");

    let target = root.path().join("missing-target");
    fs::create_dir(&target).expect("创建空目标");
    let missing = DeviceRemap::parse("旧通道=本地不存在", "").expect("解析缺失目标映射");
    let error = import_project_remapped(&package_path, &target, &remap_device_catalog(), &missing)
        .expect_err("本地缺少通道必须拒绝");
    assert!(error.contains("本地缺少逻辑通道"), "{error}");
    assert!(entry_names(&target).is_empty());
    assert_no_temporary_items(root.path());

    let decoy = LocalCatalog {
        channels: vec![LocalChannel {
            id: "旧通道".to_owned(),
            label: "同名诱饵".to_owned(),
            objects: vec![LocalObject {
                id: "xcp:other".to_owned(),
                name: "xcp:local_rpm".to_owned(),
                kind: "observation".to_owned(),
                signature: String::new(),
            }],
            events: vec![7],
        }],
    };
    let same_name = DeviceRemap::parse("", "旧通道/xcp:obs_rpm=旧通道/xcp:local_rpm")
        .expect("解析同名目标映射");
    let error = import_project_remapped(&package_path, &target, &decoy, &same_name)
        .expect_err("存在同名定义也不得自动绑定");
    assert!(error.contains("禁止按显示名绑定"), "{error}");
    assert!(entry_names(&target).is_empty());
    assert_no_temporary_items(root.path());
}

#[test]
fn binding_preview_is_shared_read_only_and_hides_paths() {
    let root = TempDir::new("binding-preview");
    let source = source_tree(root.path());
    let layout = remap_source_layout();
    let local = remap_device_catalog();
    let remap = DeviceRemap::parse(
        "旧通道 = 本地采集\ndefault = 本地CAN",
        "旧通道/xcp:obs_rpm = 本地采集/xcp:local_rpm\ndefault/can:0x100:rpm = 本地CAN/can:local_frame",
    )
    .expect("解析设备重映射");

    for (purpose, label) in [
        (ExportPurpose::FullMigration, "full"),
        (ExportPurpose::SignalProfile, "signal"),
    ] {
        let package = root.path().join(format!("preview-{label}.openape"));
        export_project(SOURCE_CONFIG, &layout, &source, purpose, &package).expect("导出待预览工程");

        let before = entry_names(root.path());
        let plain = preview_project_bindings(&package, &local, &DeviceRemap::default())
            .expect("无重映射预览");
        let remapped = preview_project_bindings(&package, &local, &remap).expect("重映射预览");
        assert_eq!(entry_names(root.path()), before, "预览不得写文件");

        assert_eq!(plain.purpose, purpose);
        assert_eq!(remapped.purpose, purpose);
        assert_eq!(remapped.format_version, 1);
        assert_eq!(remapped.package_digest.len(), 64);
        assert!(!plain.report.is_complete());
        assert!(
            remapped.report.is_complete(),
            "{:?}",
            remapped.report.issues().collect::<Vec<_>>()
        );

        let plain_dir = root.path().join(format!("preview-plain-ref-{label}"));
        fs::create_dir(&plain_dir).expect("创建无重映射核对目录");
        let imported_plain = import_project(&package, &plain_dir).expect("核对无重映射导入");
        assert_eq!(
            plain.report,
            imported_plain.binding_report(&local).expect("无重映射报告")
        );

        let mapped_dir = root.path().join(format!("preview-mapped-ref-{label}"));
        fs::create_dir(&mapped_dir).expect("创建重映射核对目录");
        let imported =
            import_project_remapped(&package, &mapped_dir, &local, &remap).expect("核对重映射导入");
        assert_eq!(
            remapped.report,
            imported.binding_report(&local).expect("重映射报告")
        );

        let first = remapped.to_json().expect("序列化绑定预览");
        let mut injected = remapped.clone();
        let entry = &mut injected.report.entries[0];
        entry.detail = "/private/path".into();
        entry.channel = "secret-channel".into();
        entry.local = Some("token=private".into());
        entry.reference = "secret-reference".into();
        entry.object = "secret-object".into();
        assert_eq!(first, injected.to_json().unwrap());
        let second = remapped.to_json().expect("再次序列化绑定预览");
        assert_eq!(first, second);
        let value: serde_json::Value = serde_json::from_str(&first).expect("解析绑定预览 JSON");
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["purpose"], purpose.as_str());
        assert_eq!(value["complete"], true);
        assert_eq!(value["summary"]["bound"], remapped.report.entries.len());
        assert_eq!(value["summary"]["missing"], 0);
        assert_eq!(
            value["entries"].as_array().expect("entries").len(),
            remapped.report.entries.len()
        );
        for forbidden in [
            root.path().to_str().expect("临时根路径"),
            source.to_str().expect("源目录路径"),
            package.to_str().expect("包路径"),
        ] {
            assert!(
                !first.contains(forbidden),
                "预览 JSON 泄露路径：{forbidden}"
            );
            assert!(
                !remapped
                    .report
                    .display_lines()
                    .join("\n")
                    .contains(forbidden)
            );
        }
    }
}
