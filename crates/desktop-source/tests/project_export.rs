//! P10.11 两种工程导出、白名单与空工程导入、本地绑定报告契约。
#![allow(clippy::expect_used)]

use openape_desktop_source::{
    portable::{ExportPurpose, PortableFile, PortableProject},
    project::{
        BindingStatus, LocalCatalog, LocalChannel, LocalObject, Project, export_project,
        import_project, parse_signal_profile, prepare_export, preview_export,
    },
};
use openape_workbench::Workbench;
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
