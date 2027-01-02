//! 分页工作台与 A2L/DBC/ELF 依赖的便携工程往返契约。
#![allow(clippy::expect_used)]

use openape_desktop_source::{
    portable::{DependencyKind, PortableProject},
    project::Layout,
};
use openape_workbench::Workbench;
use std::{
    env,
    ffi::OsStr,
    fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

const A2L_BYTES: &[u8] = include_bytes!("../../../fixtures/a2l/elf-export-golden.a2l");
const DBC_BYTES: &[u8] = include_bytes!("../../../fixtures/dbc/typical.dbc");
const ELF_BYTES: &[u8] = include_bytes!("../../../fixtures/elf/test.elf");
const CONFIG: &str = r#"schema_version = 2
a2l = "fixtures/ecu.a2l"
dbc = "fixtures/car.dbc"
elf = "fixtures/ecu.elf"

[adapter]
source_id = "portable-exchange"
"#;
const PAGES: &[(&str, &[&str])] = &[
    ("怠速", &["xcp:rpm", "can:rpm"]),
    ("巡航", &["can:speed", "xcp:rpm"]),
    ("全量", &["xcp:rpm", "can:rpm", "can:speed", "can:torque"]),
];
const ACTIVE_PAGE: usize = 1;

struct TestDir(PathBuf);

impl TestDir {
    fn create(label: &str) -> Self {
        for index in 0..1024 {
            let path =
                env::temp_dir().join(format!("openape-{label}-{}-{index}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("创建临时目录失败：{error}"),
            }
        }
        panic!("临时目录候选均已被占用");
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn expected_pages() -> Vec<(String, Vec<String>)> {
    PAGES
        .iter()
        .map(|(name, members)| {
            (
                (*name).to_owned(),
                members.iter().map(|id| (*id).to_owned()).collect(),
            )
        })
        .collect()
}

fn expected_workbench() -> Workbench {
    let mut workbench = Workbench::new(NonZeroUsize::MIN);
    workbench
        .restore_pages(expected_pages(), ACTIVE_PAGE)
        .expect("恢复期望分页");
    workbench
}

fn fixture_project(root: &Path, name: &str) -> PortableProject {
    let project_dir = root.join(name);
    let fixtures = project_dir.join("fixtures");
    fs::create_dir_all(&fixtures).expect("创建夹具目录");
    for (file, bytes) in [
        ("ecu.a2l", A2L_BYTES),
        ("car.dbc", DBC_BYTES),
        ("ecu.elf", ELF_BYTES),
    ] {
        fs::write(fixtures.join(file), bytes).expect("写入夹具依赖");
    }
    Layout::capture(&expected_workbench())
        .pack(CONFIG, &project_dir)
        .expect("打包分页与依赖")
}

fn assert_package(project: &PortableProject) {
    assert_eq!(project.files.len(), 3);
    for (path, kind, bytes) in [
        ("dependencies/car.dbc", DependencyKind::Dbc, DBC_BYTES),
        ("dependencies/ecu.a2l", DependencyKind::A2l, A2L_BYTES),
        ("dependencies/ecu.elf", DependencyKind::Elf, ELF_BYTES),
    ] {
        let file = project.file(path).expect("包内依赖");
        assert_eq!(file.kind, kind, "{path}");
        assert_eq!(file.bytes.as_slice(), bytes, "{path}");
    }
    for reference in [
        "dependencies/ecu.a2l",
        "dependencies/car.dbc",
        "dependencies/ecu.elf",
    ] {
        assert!(
            project.config.contains(reference),
            "配置缺少包内引用 {reference}"
        );
    }
    assert!(!project.config.contains("fixtures/"));
}

fn assert_layout(config: &str) {
    let mut workbench = Workbench::new(NonZeroUsize::MIN);
    Layout::parse(config)
        .expect("解析工作台分页")
        .restore(&mut workbench)
        .expect("恢复工作台分页");
    assert_eq!(workbench.active_page(), ACTIVE_PAGE);
    assert_eq!(
        workbench
            .page_members()
            .map(|(name, members)| (name.to_owned(), members.to_vec()))
            .collect::<Vec<_>>(),
        expected_pages()
    );
    for (index, (_, members)) in PAGES.iter().enumerate() {
        assert!(workbench.show_page(index));
        let expected: Vec<String> = members.iter().map(|id| (*id).to_owned()).collect();
        assert_eq!(workbench.selected(), expected.as_slice());
    }
}

fn assert_materialized(target: &Path, project: &PortableProject) {
    openape_daemon::config::BootConfig::resolve(
        Some(&target.join("project.toml")),
        &openape_daemon::config::CliOverrides::default(),
    )
    .expect("导入的工程配置必须能由 daemon 装载");
    assert_eq!(
        fs::read_to_string(target.join("project.toml")).expect("读取提取配置"),
        project.config.as_str()
    );
    for file in &project.files {
        assert_eq!(
            fs::read(target.join(&file.path)).expect("读取提取依赖"),
            file.bytes.as_slice(),
            "{}",
            file.path
        );
    }
    assert_eq!(
        entry_names(target),
        vec!["dependencies".to_owned(), "project.toml".to_owned()]
    );
    assert_eq!(
        entry_names(&target.join("dependencies")),
        vec![
            "car.dbc".to_owned(),
            "ecu.a2l".to_owned(),
            "ecu.elf".to_owned()
        ]
    );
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

fn require_empty_real_dir(path: &Path, variable: &str) {
    let metadata = fs::symlink_metadata(path)
        .unwrap_or_else(|error| panic!("{variable} 无法访问 {}：{error}", path.display()));
    assert!(
        metadata.file_type().is_dir(),
        "{variable} 必须是真实目录，不能是文件或符号链接：{}",
        path.display()
    );
    let mut entries = fs::read_dir(path)
        .unwrap_or_else(|error| panic!("{variable} 无法读取 {}：{error}", path.display()));
    assert!(
        entries.next().is_none(),
        "{variable} 必须为空目录，拒绝覆盖：{}",
        path.display()
    );
}

#[test]
fn portable_exchange_round_trip() {
    let temp = TestDir::create("portable-exchange");
    let root = temp.path();
    let project = fixture_project(root, "source");
    assert_package(&project);
    assert_layout(&project.config);

    let encoded = project.encode().expect("编码便携包");
    assert_eq!(
        PortableProject::decode(&encoded).expect("解码便携包"),
        project
    );

    let local_export = root.join("local-export");
    fs::create_dir(&local_export).expect("创建本地导出目录");
    assert!(entry_names(&local_export).is_empty());
    let local_package = local_export.join("exchange.oap");
    project.export(&local_package).expect("导出本地便携包");
    assert_eq!(entry_names(&local_export), vec!["exchange.oap".to_owned()]);
    let read_back = PortableProject::read(&local_package).expect("读取本地便携包");
    assert_eq!(read_back, project);
    assert_layout(&read_back.config);

    let imported_dir = root.join("imported");
    fs::create_dir(&imported_dir).expect("创建本地导入目录");
    assert!(entry_names(&imported_dir).is_empty());
    let imported = PortableProject::import(&local_package, &imported_dir).expect("导入本地便携包");
    assert_eq!(imported, project);
    assert_layout(&imported.config);
    assert_materialized(&imported_dir, &project);

    let occupied = root.join("occupied");
    fs::create_dir(&occupied).expect("创建非空目标目录");
    let sentinel = occupied.join("keep.txt");
    fs::write(&sentinel, b"keep").expect("写入目标哨兵");
    let error =
        PortableProject::import(&local_package, &occupied).expect_err("非空目录必须拒绝导入");
    assert!(error.contains("非空"), "{error}");
    assert_eq!(fs::read(&sentinel).expect("读取目标哨兵"), b"keep");
    assert_eq!(entry_names(&occupied), vec!["keep.txt".to_owned()]);

    if let Some(out) = env::var_os("OPENAPE_EXCHANGE_OUT").map(PathBuf::from) {
        require_empty_real_dir(&out, "OPENAPE_EXCHANGE_OUT");
        let destination = out.join("exchange.oap");
        assert!(
            !destination.exists(),
            "OPENAPE_EXCHANGE_OUT 已包含 exchange.oap，拒绝覆盖"
        );
        project.export(&destination).expect("导出外部交换包");
        assert_eq!(entry_names(&out), vec!["exchange.oap".to_owned()]);
        let exported = PortableProject::read(&destination).expect("读取外部交换包");
        assert_eq!(exported, project);
        assert_layout(&exported.config);
    }

    if let Some(input) = env::var_os("OPENAPE_EXCHANGE_IN").map(PathBuf::from) {
        assert_eq!(
            input.file_name(),
            Some(OsStr::new("exchange.oap")),
            "OPENAPE_EXCHANGE_IN 必须指向外部 exchange.oap"
        );
        let metadata = fs::symlink_metadata(&input)
            .unwrap_or_else(|error| panic!("无法读取外部交换包 {}：{error}", input.display()));
        assert!(
            metadata.file_type().is_file(),
            "OPENAPE_EXCHANGE_IN 必须是普通文件：{}",
            input.display()
        );
        let before = fs::read(&input).expect("读取外部交换包");
        let external_import = root.join("external-import");
        fs::create_dir(&external_import).expect("创建外部导入目录");
        assert!(entry_names(&external_import).is_empty());
        let incoming = PortableProject::import(&input, &external_import).expect("导入外部交换包");
        assert_eq!(incoming, project, "跨平台交换包内容必须与本地期望一致");
        assert_layout(&incoming.config);
        assert_materialized(&external_import, &project);
        assert_eq!(
            fs::read(&input).expect("复读外部交换包"),
            before,
            "外部交换包不得被修改或覆盖"
        );
    }
}
