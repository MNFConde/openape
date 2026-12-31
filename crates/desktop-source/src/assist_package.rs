//! 便携工程包的人工选择、冻结预览与审批后导入。
//!
//! 人工界面选择便携包和空目标目录后，本模块立即读取有界字节、校验容器与工程
//! 语义，并冻结目标目录状态。审批后的导入不接受新路径，只使用已冻结字节；在
//! guard 前后都会复核源包与目标目录，任何增删改、链接替换或非空变化都会拒绝，
//! 再复用工程导入的解析与发布逻辑 完成原子写入。

use crate::{
    portable::{
        ExportPurpose, MAX_PACKAGE_BYTES, PortableProject, materialize_guarded, sha256_hex,
    },
    project::{ImportedProject, parse_import},
};

use serde::{Deserialize, Serialize};
use std::{
    fmt, fs,
    io::Read as _,
    path::{Path, PathBuf},
};

/// 能力清单中的稳定标识。
pub const CAPABILITY: &str = "workbench.portable_package";

/// 准备便携包导入时的目标目录状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortableImportTargetState {
    /// 目标目录尚不存在，导入时将新建。
    Missing,
    /// 目标目录已经存在且为空，导入时将整体替换。
    EmptyDirectory,
}

/// 便携包导入的冻结预览，不包含本机路径或工程内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortablePackageImportPreview {
    /// 工程包用途。
    pub purpose: ExportPurpose,
    /// 该用途的格式版本。
    pub format_version: u32,
    /// 包内工程模型的容器版本。
    pub package_version: u32,
    /// 人工选择时冻结的包文件 SHA-256 小写十六进制。
    pub package_sha256: String,
    /// 人工选择时冻结的包文件字节数。
    pub package_bytes: u64,
    /// 导入后的工程文件总数，包含 `project.toml` 与内嵌依赖。
    pub file_count: usize,
    /// 工程配置文本的 UTF-8 字节数。
    pub config_bytes: usize,
    /// 内嵌依赖载荷的总字节数。
    pub dependency_bytes: u64,
    /// 人工选择时冻结的目标目录状态。
    pub target_state: PortableImportTargetState,
}

/// 已冻结便携包字节与空目标状态、尚待审批后导入的导入快照。
pub struct PreparedPortablePackageImport {
    package_path: PathBuf,
    package_bytes: Vec<u8>,
    target_path: PathBuf,
    target_snapshot: TargetSnapshot,
    preview: PortablePackageImportPreview,
}

impl fmt::Debug for PreparedPortablePackageImport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedPortablePackageImport")
            .field("preview", &self.preview)
            .field("package_bytes", &self.package_bytes.len())
            .finish()
    }
}

impl PreparedPortablePackageImport {
    /// 返回供人工核对的冻结预览。
    pub fn preview(&self) -> &PortablePackageImportPreview {
        &self.preview
    }

    /// 人工选择的便携包绝对路径。
    pub fn package_path(&self) -> &Path {
        &self.package_path
    }

    /// 人工选择的空目标绝对路径。
    pub fn target_path(&self) -> &Path {
        &self.target_path
    }

    /// 无额外取消回调时导入冻结快照；仍会完整复核源包和目标状态。
    pub fn import(&self) -> Result<ImportedProject, String> {
        self.import_guarded(|| Ok(()))
    }

    /// 在执行任何写入前调用一次 guard，并在 guard 前后复核冻结输入与目标。
    ///
    /// 发布前 guard 拒绝时清理暂存目录并保持目标不变。guard 期间源包或目标目录发生变化时，
    /// 本方法拒绝导入。最终写入使用内存中冻结的包字节，不依赖审批后可能变化的
    /// 源路径，并复用工程导入的解析与发布逻辑 的语义校验与原子发布。
    pub fn import_guarded<G>(&self, guard: G) -> Result<ImportedProject, String>
    where
        G: FnOnce() -> Result<(), String>,
    {
        self.verify_target_unchanged()?;
        self.verify_package_unchanged()?;
        let imported = parse_import(PortableProject::decode(&self.package_bytes)?)?;
        materialize_guarded(&imported.package, &self.target_path, || {
            self.verify_package_unchanged()?;
            self.verify_target_unchanged()?;
            guard()?;
            self.verify_package_unchanged()?;
            self.verify_target_unchanged()
        })?;
        Ok(imported)
    }

    fn verify_package_unchanged(&self) -> Result<(), String> {
        let current = read_package_bytes(&self.package_path)
            .map_err(|error| format!("审批后便携包无法验证：{error}"))?;
        if current != self.package_bytes {
            return Err("审批后便携包发生变化，请重新选择并确认".into());
        }
        Ok(())
    }

    fn verify_target_unchanged(&self) -> Result<(), String> {
        let current = inspect_empty_target(&self.target_path)
            .map_err(|error| format!("审批后目标工程发生变化：{error}"))?;
        if current != self.target_snapshot {
            return Err("审批后目标工程发生变化，请重新选择空目录".into());
        }
        Ok(())
    }
}

/// 由人工选择的便携包与空目标路径生成冻结导入快照；此阶段不写目标目录。
pub fn prepare_portable_package_import(
    package: &Path,
    empty_project: &Path,
) -> Result<PreparedPortablePackageImport, String> {
    let target_path = normalize_selected_path(empty_project, "导入目标工程")?;
    let target_snapshot = inspect_empty_target(&target_path)?;
    let package_path = normalize_selected_path(package, "便携包")?;
    let package_bytes = read_package_bytes(&package_path)?;
    let project = parse_import(PortableProject::decode(&package_bytes)?)?.package;

    let dependency_bytes = project.files.iter().fold(0_u64, |total, file| {
        total.saturating_add(file.bytes.len() as u64)
    });
    let preview = PortablePackageImportPreview {
        purpose: project.purpose,
        format_version: project.purpose_version,
        package_version: project.schema_version,
        package_sha256: sha256_hex(&package_bytes),
        package_bytes: package_bytes.len() as u64,
        file_count: project.files.len().saturating_add(1),
        config_bytes: project.config.len(),
        dependency_bytes,
        target_state: target_snapshot.state(),
    };
    Ok(PreparedPortablePackageImport {
        package_path,
        package_bytes,
        target_path,
        target_snapshot,
        preview,
    })
}

fn normalize_selected_path(path: &Path, label: &str) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!("{label}必须使用人工选择的绝对路径"));
    }
    let name = path
        .file_name()
        .ok_or_else(|| format!("{label}缺少有效名称"))?;
    let parent = path.parent().ok_or_else(|| format!("{label}缺少父目录"))?;
    let parent = fs::canonicalize(parent).map_err(|error| format!("{label}父目录无效：{error}"))?;
    let metadata =
        fs::metadata(&parent).map_err(|error| format!("无法检查{label}父目录：{error}"))?;
    if !metadata.is_dir() {
        return Err(format!("{label}父路径不是目录"));
    }
    Ok(parent.join(name))
}

fn read_package_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("无法读取便携包 {}：{error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!(
            "便携包 {} 必须是普通文件，不能是符号链接或目录",
            path.display()
        ));
    }
    if metadata.len() > MAX_PACKAGE_BYTES {
        return Err(format!(
            "便携包过大：{} 字节，上限 {MAX_PACKAGE_BYTES}",
            metadata.len()
        ));
    }
    let file = fs::File::open(path)
        .map_err(|error| format!("读取便携包 {} 失败：{error}", path.display()))?;
    let opened = file
        .metadata()
        .map_err(|error| format!("读取便携包 {} 元数据失败：{error}", path.display()))?;
    if !opened.is_file() {
        return Err(format!("便携包 {} 必须是普通文件", path.display()));
    }
    if opened.len() > MAX_PACKAGE_BYTES {
        return Err(format!(
            "便携包过大：{} 字节，上限 {MAX_PACKAGE_BYTES}",
            opened.len()
        ));
    }
    let mut bytes = Vec::with_capacity(opened.len() as usize);
    file.take(MAX_PACKAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("读取便携包 {} 失败：{error}", path.display()))?;
    if bytes.len() as u64 > MAX_PACKAGE_BYTES {
        return Err(format!(
            "便携包过大：{} 字节，上限 {MAX_PACKAGE_BYTES}",
            bytes.len()
        ));
    }
    if bytes.len() as u64 != opened.len() {
        return Err("读取便携包期间文件发生变化，请重试".into());
    }
    let after = fs::symlink_metadata(path)
        .map_err(|error| format!("无法复核便携包 {}：{error}", path.display()))?;
    if after.file_type().is_symlink() || !after.is_file() || after.len() != bytes.len() as u64 {
        return Err("读取便携包期间文件发生变化，请重试".into());
    }
    Ok(bytes)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TargetSnapshot {
    Missing,
    EmptyDirectory(DirectoryIdentity),
}

impl TargetSnapshot {
    fn state(&self) -> PortableImportTargetState {
        match self {
            Self::Missing => PortableImportTargetState::Missing,
            Self::EmptyDirectory(_) => PortableImportTargetState::EmptyDirectory,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DirectoryIdentity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    modified_seconds: i64,
    #[cfg(unix)]
    modified_nanoseconds: i64,
    #[cfg(unix)]
    changed_seconds: i64,
    #[cfg(unix)]
    changed_nanoseconds: i64,
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
    #[cfg(not(unix))]
    modified: Option<std::time::SystemTime>,
}

impl DirectoryIdentity {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;

            Self {
                device: metadata.dev(),
                inode: metadata.ino(),
                modified_seconds: metadata.mtime(),
                modified_nanoseconds: metadata.mtime_nsec(),
                changed_seconds: metadata.ctime(),
                changed_nanoseconds: metadata.ctime_nsec(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                created: metadata.created().ok(),
                modified: metadata.modified().ok(),
            }
        }
    }
}

fn inspect_empty_target(path: &Path) -> Result<TargetSnapshot, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(format!("目标工程 {} 必须是真实目录", path.display()));
            }
            let mut entries = fs::read_dir(path)
                .map_err(|error| format!("无法检查目标工程 {}：{error}", path.display()))?;
            if entries.next().is_some() {
                return Err(format!("仅允许导入空工程：{} 非空", path.display()));
            }
            Ok(TargetSnapshot::EmptyDirectory(
                DirectoryIdentity::from_metadata(&metadata),
            ))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(TargetSnapshot::Missing),
        Err(error) => Err(format!("无法检查目标工程 {}：{error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portable::{DependencyKind, PortableFile};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SERIAL: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "openape-assist-package-{label}-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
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

    fn sample_config(version: u8) -> String {
        format!("schema_version = 1\nchannel = \"vcan{version}\"\na2l = \"dependencies/ecu.a2l\"\n")
    }

    fn sample_package(version: u8) -> PortableProject {
        PortableProject::new(
            sample_config(version),
            vec![PortableFile::new(
                "dependencies/ecu.a2l",
                DependencyKind::A2l,
                b"ASAP2\n".to_vec(),
            )],
        )
        .unwrap()
    }

    fn write_package(path: &Path, version: u8) {
        fs::write(path, sample_package(version).encode().unwrap()).unwrap();
    }

    #[test]
    fn prepares_and_imports_frozen_package_into_missing_and_empty_targets() {
        let root = TempDir::new("roundtrip");
        let package = root.path().join("project.oap");
        write_package(&package, 0);
        let expected_digest = sha256_hex(&fs::read(&package).unwrap());

        let missing = root.path().join("missing");
        let prepared = prepare_portable_package_import(&package, &missing).unwrap();
        assert_eq!(prepared.preview().purpose, ExportPurpose::FullMigration);
        assert_eq!(prepared.preview().package_sha256, expected_digest);
        assert_eq!(
            prepared.preview().target_state,
            PortableImportTargetState::Missing
        );
        assert_eq!(prepared.preview().file_count, 2);
        let mut guard_calls = 0;
        let imported = prepared
            .import_guarded(|| {
                guard_calls += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(guard_calls, 1);
        assert_eq!(imported.purpose, ExportPurpose::FullMigration);
        assert_eq!(
            fs::read_to_string(missing.join("project.toml")).unwrap(),
            sample_config(0)
        );
        assert_eq!(
            fs::read(missing.join("dependencies/ecu.a2l")).unwrap(),
            b"ASAP2\n"
        );

        let empty = root.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let prepared = prepare_portable_package_import(&package, &empty).unwrap();
        assert_eq!(
            prepared.preview().target_state,
            PortableImportTargetState::EmptyDirectory
        );
        prepared.import().unwrap();
        assert_eq!(
            fs::read_to_string(empty.join("project.toml")).unwrap(),
            sample_config(0)
        );
    }

    #[test]
    fn rejects_non_empty_target_and_target_change_after_prepare() {
        let root = TempDir::new("target");
        let package = root.path().join("project.oap");
        write_package(&package, 0);

        let occupied = root.path().join("occupied");
        fs::create_dir(&occupied).unwrap();
        fs::write(occupied.join("keep.txt"), b"keep").unwrap();
        let error = prepare_portable_package_import(&package, &occupied).unwrap_err();
        assert!(error.contains("非空"), "{error}");
        assert_eq!(
            fs::read(occupied.join("keep.txt")).unwrap(),
            b"keep".to_vec()
        );
        assert!(!occupied.join("project.toml").exists());

        let late = root.path().join("late");
        let prepared = prepare_portable_package_import(&package, &late).unwrap();
        fs::create_dir(&late).unwrap();
        fs::write(late.join("late.txt"), b"late").unwrap();
        let mut guard_called = false;
        let error = prepared
            .import_guarded(|| {
                guard_called = true;
                Ok(())
            })
            .unwrap_err();
        assert!(!guard_called);
        assert!(error.contains("审批后目标工程发生变化"), "{error}");
        assert!(error.contains("非空"), "{error}");
        assert_eq!(fs::read(late.join("late.txt")).unwrap(), b"late".to_vec());
        assert!(!late.join("project.toml").exists());
    }

    #[test]
    fn rejects_package_change_before_and_during_guard() {
        let root = TempDir::new("package-change");
        let package = root.path().join("project.oap");
        write_package(&package, 0);
        let target = root.path().join("target");
        let prepared = prepare_portable_package_import(&package, &target).unwrap();
        write_package(&package, 1);
        let mut guard_called = false;
        let error = prepared
            .import_guarded(|| {
                guard_called = true;
                Ok(())
            })
            .unwrap_err();
        assert!(!guard_called);
        assert!(error.contains("审批后便携包发生变化"), "{error}");
        assert!(!target.exists());

        write_package(&package, 0);
        let prepared = prepare_portable_package_import(&package, &target).unwrap();
        let error = prepared
            .import_guarded(|| {
                write_package(&package, 2);
                Ok(())
            })
            .unwrap_err();
        assert!(error.contains("审批后便携包发生变化"), "{error}");
        assert!(!target.exists());
    }

    #[test]
    fn guard_rejection_propagates_without_writing() {
        let root = TempDir::new("guard");
        let package = root.path().join("project.oap");
        write_package(&package, 0);
        let target = root.path().join("target");
        let prepared = prepare_portable_package_import(&package, &target).unwrap();
        let error = prepared
            .import_guarded(|| Err("MCP_STOP: 人工拒绝".into()))
            .unwrap_err();
        assert_eq!(error, "MCP_STOP: 人工拒绝");
        assert!(!target.exists());
    }

    #[test]
    fn rejects_damaged_and_semantically_invalid_packages_before_writing() {
        let root = TempDir::new("invalid");
        let target = root.path().join("target");
        let package = root.path().join("project.oap");

        let invalid = PortableProject::new(
            "schema_version = 1\na2l = \"dependencies/missing.a2l\"\n",
            Vec::new(),
        )
        .unwrap();
        invalid.export(&package).unwrap();
        let error = prepare_portable_package_import(&package, &target).unwrap_err();
        assert!(error.contains("不在便携包内"), "{error}");
        assert!(!target.exists());

        fs::write(&package, b"not a portable package").unwrap();
        let error = prepare_portable_package_import(&package, &target).unwrap_err();
        assert!(error.contains("不是 OpenAPE"), "{error}");
        assert!(!target.exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_replaced_empty_target_and_symlinks() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new("identity");
        let package = root.path().join("project.oap");
        write_package(&package, 0);
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        let prepared = prepare_portable_package_import(&package, &target).unwrap();
        fs::remove_dir(&target).unwrap();
        fs::create_dir(&target).unwrap();
        let error = prepared.import_guarded(|| Ok(())).unwrap_err();
        assert!(error.contains("审批后目标工程发生变化"), "{error}");
        assert!(!target.join("project.toml").exists());

        let package_link = root.path().join("project-link.oap");
        symlink(&package, &package_link).unwrap();
        let missing = root.path().join("missing");
        let error = prepare_portable_package_import(&package_link, &missing).unwrap_err();
        assert!(error.contains("符号链接"), "{error}");

        let empty = root.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let target_link = root.path().join("target-link");
        symlink(&empty, &target_link).unwrap();
        let error = prepare_portable_package_import(&package, &target_link).unwrap_err();
        assert!(error.contains("真实目录"), "{error}");
    }
}
