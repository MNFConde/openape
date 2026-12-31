//! P5 便携工程包：内存编解码、原子导出与空工程导入。
//!
//! 包是单文件二进制容器：魔数、清单长度、JSON 清单、顺序载荷。配置文本在前，
//! A2L/DBC/ELF 内嵌在后；清单记录逐文件长度与 SHA-256。解析只返回内存结构，
//! 不自动展开到磁盘；落盘由显式导出/导入函数完成。

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// 当前包格式版本。v2 清单携带导出用途与用途格式版本。
pub const SCHEMA_VERSION: u32 = 2;
/// 兼容读取的旧包版本；旧包按完整迁移处理。
pub const LEGACY_SCHEMA_VERSION: u32 = 1;
/// 完整迁移格式版本。
pub const FULL_MIGRATION_FORMAT_VERSION: u32 = 1;
/// 仅信号配置格式版本。
pub const SIGNAL_PROFILE_FORMAT_VERSION: u32 = 1;
/// 工程配置文件名。
pub const CONFIG_FILE: &str = "project.toml";
/// 配置文本上限。
pub const MAX_CONFIG_BYTES: u64 = 1 << 20;
/// A2L/DBC 文本上限。
pub const MAX_TEXT_DEPENDENCY_BYTES: u64 = 16 << 20;
/// ELF 文件上限。
pub const MAX_ELF_BYTES: u64 = 64 << 20;
/// 整包上限。
pub const MAX_PACKAGE_BYTES: u64 = 128 << 20;
/// 清单 JSON 上限。
pub const MAX_MANIFEST_BYTES: usize = 1 << 20;
/// 依赖文件数量上限。
pub const MAX_DEPENDENCIES: usize = 64;
/// 便携包内依赖文件目录。
pub const DEPENDENCY_DIR: &str = "dependencies";
/// 工程配置中的依赖引用键，与 daemon 命令行参数同名。
///
/// daemon 的 TOML 启动配置只承载连接、XCP 与适配参数，顶层未知键保持容忍；
/// 工程文件引用放在工程配置顶层，打包时改写成包内相对路径。
pub const DEPENDENCY_FIELDS: [(&str, DependencyKind); 3] = [
    ("a2l", DependencyKind::A2l),
    ("dbc", DependencyKind::Dbc),
    ("elf", DependencyKind::Elf),
];
const MAGIC: &[u8; 8] = b"OPENAPE\0";
const HEADER_LEN: usize = 12;

/// 工程导出用途。两种用途各自带格式版本，接收端按用途校验内容边界。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExportPurpose {
    /// 完整迁移：本人换机，保留布局、车辆配置与源文件。
    FullMigration,
    /// 仅信号配置：同事共享，只保留白名单选量与分组。
    #[default]
    SignalProfile,
}

impl ExportPurpose {
    /// 清单与界面共用的稳定名称。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FullMigration => "full-migration",
            Self::SignalProfile => "signal-profile",
        }
    }

    /// 解析清单中的用途名称。
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "full-migration" => Some(Self::FullMigration),
            "signal-profile" => Some(Self::SignalProfile),
            _ => None,
        }
    }

    /// 该用途当前支持的格式版本。
    pub const fn format_version(self) -> u32 {
        match self {
            Self::FullMigration => FULL_MIGRATION_FORMAT_VERSION,
            Self::SignalProfile => SIGNAL_PROFILE_FORMAT_VERSION,
        }
    }

    /// 面向界面的用途名称。
    pub const fn label(self) -> &'static str {
        match self {
            Self::FullMigration => "完整迁移",
            Self::SignalProfile => "仅信号配置",
        }
    }
}

/// 内嵌依赖类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependencyKind {
    /// A2L 描述文件。
    A2l,
    /// DBC 数据库。
    Dbc,
    /// ELF 调试镜像。
    Elf,
}

impl DependencyKind {
    /// 清单中的稳定名称。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::A2l => "a2l",
            Self::Dbc => "dbc",
            Self::Elf => "elf",
        }
    }

    /// 解析清单中的类型名。
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "a2l" => Some(Self::A2l),
            "dbc" => Some(Self::Dbc),
            "elf" => Some(Self::Elf),
            _ => None,
        }
    }

    /// 该类型允许的最大字节数。
    pub fn max_bytes(self) -> u64 {
        match self {
            Self::A2l | Self::Dbc => MAX_TEXT_DEPENDENCY_BYTES,
            Self::Elf => MAX_ELF_BYTES,
        }
    }
}

/// 一个内嵌依赖。`path` 始终是 `/` 分隔的安全相对路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableFile {
    /// 工程内相对路径。
    pub path: String,
    /// 依赖类型。
    pub kind: DependencyKind,
    /// 文件原始字节。
    pub bytes: Vec<u8>,
}

impl PortableFile {
    /// 构造内嵌文件；合法性由 [`PortableProject::validate`] 或编解码检查。
    pub fn new(path: impl Into<String>, kind: DependencyKind, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            kind,
            bytes: bytes.into(),
        }
    }

    /// 内容的 SHA-256 小写十六进制。
    pub fn sha256(&self) -> String {
        sha256_hex(&self.bytes)
    }
}

/// 内存中的便携工程。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableProject {
    /// 包格式版本。
    pub schema_version: u32,
    /// 导出用途。
    pub purpose: ExportPurpose,
    /// 该用途的格式版本。
    pub purpose_version: u32,
    /// 工程配置文本。
    pub config: String,
    /// 内嵌依赖。
    pub files: Vec<PortableFile>,
}

impl PortableProject {
    /// 按完整迁移用途校验并构造当前版本工程，依赖按路径排序以获得稳定输出。
    pub fn new(config: impl Into<String>, files: Vec<PortableFile>) -> Result<Self, String> {
        Self::new_for(ExportPurpose::FullMigration, config, files)
    }

    /// 按指定用途校验并构造当前版本工程，依赖按路径排序以获得稳定输出。
    pub fn new_for(
        purpose: ExportPurpose,
        config: impl Into<String>,
        mut files: Vec<PortableFile>,
    ) -> Result<Self, String> {
        files.sort_by(|left, right| left.path.cmp(&right.path));
        let project = Self {
            schema_version: SCHEMA_VERSION,
            purpose,
            purpose_version: purpose.format_version(),
            config: config.into(),
            files,
        };
        project.validate()?;
        Ok(project)
    }

    /// 严格校验版本、大小、路径、重复项和文件内容约束。
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(format!(
                "不支持的便携工程版本 {}；当前支持 {SCHEMA_VERSION}",
                self.schema_version
            ));
        }
        if self.purpose_version != self.purpose.format_version() {
            return Err(format!(
                "不支持的{}格式版本 {}；当前支持 {}",
                self.purpose.label(),
                self.purpose_version,
                self.purpose.format_version()
            ));
        }
        if self.purpose == ExportPurpose::SignalProfile && !self.files.is_empty() {
            return Err("仅信号配置不得携带源文件或依赖文件".into());
        }
        if self.config.trim().is_empty() {
            return Err("工程配置文本为空".into());
        }
        check_size("工程配置", self.config.len() as u64, MAX_CONFIG_BYTES)?;
        if self.files.len() > MAX_DEPENDENCIES {
            return Err(format!(
                "依赖文件过多：{}，上限 {MAX_DEPENDENCIES}",
                self.files.len()
            ));
        }
        let mut total = self.config.len() as u64;
        let mut names = vec![CONFIG_FILE.to_owned()];
        for file in &self.files {
            validate_relative_path(&file.path)?;
            if file.bytes.is_empty() {
                return Err(format!("依赖文件 {} 为空", file.path));
            }
            check_size(
                &format!("依赖文件 {}", file.path),
                file.bytes.len() as u64,
                file.kind.max_bytes(),
            )?;
            total = total
                .checked_add(file.bytes.len() as u64)
                .ok_or("工程包大小溢出")?;
            names.push(file.path.to_ascii_lowercase());
        }
        if total > MAX_PACKAGE_BYTES {
            return Err(format!(
                "工程内容总大小 {total} 字节超过上限 {MAX_PACKAGE_BYTES}"
            ));
        }
        names.sort();
        for pair in names.windows(2) {
            if pair[0] == pair[1] {
                return Err(format!("重复路径：{}", pair[0]));
            }
            if pair[1].starts_with(&format!("{}/", pair[0])) {
                return Err(format!("路径冲突：{} 与 {}", pair[0], pair[1]));
            }
        }
        Ok(())
    }

    /// 按相对路径读取内嵌依赖。
    pub fn file(&self, path: &str) -> Option<&PortableFile> {
        self.files.iter().find(|file| file.path == path)
    }

    /// 编码为便携包字节，不写磁盘。
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        encode(self)
    }

    /// 从便携包字节解析，不展开文件。
    pub fn decode(package: &[u8]) -> Result<Self, String> {
        decode(package)
    }

    /// 读取包文件到内存，不展开文件。
    pub fn read(package: &Path) -> Result<Self, String> {
        read_package(package)
    }

    /// 原子导出到目标文件。
    pub fn export(&self, destination: &Path) -> Result<(), String> {
        export(self, destination)
    }

    /// 写入不存在或空的工程目录，失败不留下部分文件。
    pub fn materialize(&self, empty_project: &Path) -> Result<(), String> {
        materialize(self, empty_project)
    }

    /// 读取并导入到空工程。
    pub fn import(package: &Path, empty_project: &Path) -> Result<Self, String> {
        import(package, empty_project)
    }

    /// 从工程目录打包：读取 `project.toml` 中的 A2L/DBC/ELF 引用并内嵌，
    /// 把配置里的引用改写成包内相对路径。
    pub fn pack_dir(project_dir: &Path) -> Result<Self, String> {
        pack_dir(project_dir)
    }

    /// 用给定工程配置文本与路径解析基准打包；不写回源目录。
    pub fn pack_config(config: &str, base_dir: &Path) -> Result<Self, String> {
        pack_config(config, base_dir)
    }

    /// 写入空工程目录，并把配置中的依赖相对引用重定向为提取后的绝对路径；
    /// 返回配置已重定向的工程副本。
    pub fn materialize_redirected(&self, empty_project: &Path) -> Result<Self, String> {
        materialize_redirected(self, empty_project)
    }

    /// 读取便携包并提取到空工程目录，重定向依赖相对路径；返回提取后的工程。
    pub fn import_redirected(package: &Path, empty_project: &Path) -> Result<Self, String> {
        import_redirected(package, empty_project)
    }
}

/// 从工程目录读取 `project.toml` 并打包 A2L/DBC/ELF 引用。
pub fn pack_dir(project_dir: &Path) -> Result<PortableProject, String> {
    let config = read_config_file(&project_dir.join(CONFIG_FILE))?;
    pack_config(&config, project_dir)
}

/// 把工程配置里的 A2L/DBC/ELF 引用文件按类型内嵌到 `dependencies/`。
///
/// 相对引用以 `base_dir` 为基准解析；绝对引用只用于读取源文件，写入包内的
/// 引用一律改写为 `/` 分隔的相对路径。配置中没有这三项引用时，配置文本原样
/// 保留。
pub fn pack_config(config: &str, base_dir: &Path) -> Result<PortableProject, String> {
    if config.trim().is_empty() {
        return Err("工程配置文本为空".into());
    }
    check_size("工程配置", config.len() as u64, MAX_CONFIG_BYTES)?;
    let mut table = parse_config(config)?;
    let mut files = Vec::new();
    let mut used = BTreeSet::new();
    let mut changed = false;
    for (key, kind) in DEPENDENCY_FIELDS {
        let Some(value) = table.get(key) else {
            continue;
        };
        let referenced = match value {
            toml::Value::String(path) => path.clone(),
            other => {
                return Err(format!(
                    "工程配置 {key} 必须是字符串路径，实测 {}",
                    toml_type(other)
                ));
            }
        };
        if referenced.is_empty() {
            return Err(format!("工程配置 {key} 的路径为空"));
        }
        let source = if Path::new(&referenced).is_absolute() {
            PathBuf::from(&referenced)
        } else {
            base_dir.join(&referenced)
        };
        let bytes = read_dependency(&source, kind, key)?;
        let relative = dependency_destination(kind, &source, &mut used)?;
        files.push(PortableFile::new(relative.clone(), kind, bytes));
        if relative != referenced {
            table.insert(key.to_owned(), toml::Value::String(relative));
            changed = true;
        }
    }
    let config = if changed {
        toml::to_string(&table).map_err(|error| format!("工程配置序列化失败：{error}"))?
    } else {
        config.to_owned()
    };
    PortableProject::new(config, files)
}

/// 写入空工程目录，并把配置中的依赖相对引用重定向为提取后的绝对路径。
pub fn materialize_redirected(
    project: &PortableProject,
    empty_project: &Path,
) -> Result<PortableProject, String> {
    project.validate()?;
    let root = absolute_target(empty_project)?;
    let config = dependency_config(project, Some(&root))?;
    let redirected = PortableProject::new_for(project.purpose, config, project.files.clone())?;
    materialize(&redirected, empty_project)?;
    Ok(redirected)
}

/// 读取便携包并提取到空工程目录，把依赖相对路径重定向到提取后的绝对路径。
pub fn import_redirected(package: &Path, empty_project: &Path) -> Result<PortableProject, String> {
    let project = read_package(package)?;
    materialize_redirected(&project, empty_project)
}

/// 将工程编码为便携包字节；不写磁盘。
pub fn encode(project: &PortableProject) -> Result<Vec<u8>, String> {
    project.validate()?;
    let mut files: Vec<&PortableFile> = project.files.iter().collect();
    files.sort_by(|left, right| left.path.cmp(&right.path));
    let mut payload = project.config.as_bytes().to_vec();
    let mut entries = Vec::with_capacity(files.len());
    for file in files {
        entries.push(json!({
            "path": file.path,
            "kind": file.kind.as_str(),
            "size": file.bytes.len() as u64,
            "sha256": sha256_hex(&file.bytes),
        }));
        payload.extend_from_slice(&file.bytes);
    }
    let manifest = json!({
        "schema_version": project.schema_version,
        "purpose": project.purpose.as_str(),
        "purpose_version": project.purpose_version,
        "config": {
            "size": project.config.len() as u64,
            "sha256": sha256_hex(project.config.as_bytes()),
        },
        "files": entries,
    });
    let manifest =
        serde_json::to_vec(&manifest).map_err(|error| format!("清单序列化失败：{error}"))?;
    if manifest.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "清单过大：{} 字节，上限 {MAX_MANIFEST_BYTES}",
            manifest.len()
        ));
    }
    let manifest_len =
        u32::try_from(manifest.len()).map_err(|_| "清单长度超过容器限制".to_owned())?;
    let total = HEADER_LEN
        .checked_add(manifest.len())
        .and_then(|value| value.checked_add(payload.len()))
        .ok_or("便携包大小溢出")?;
    if total as u64 > MAX_PACKAGE_BYTES {
        return Err(format!(
            "便携包过大：{total} 字节，上限 {MAX_PACKAGE_BYTES}"
        ));
    }
    let mut package = Vec::with_capacity(total);
    package.extend_from_slice(MAGIC);
    package.extend_from_slice(&manifest_len.to_le_bytes());
    package.extend_from_slice(&manifest);
    package.extend_from_slice(&payload);
    Ok(package)
}

/// 从便携包字节解析工程到内存；不展开任何文件。
pub fn decode(package: &[u8]) -> Result<PortableProject, String> {
    if package.len() as u64 > MAX_PACKAGE_BYTES {
        return Err(format!(
            "便携包过大：{} 字节，上限 {MAX_PACKAGE_BYTES}",
            package.len()
        ));
    }
    if package.len() < HEADER_LEN || &package[..8] != MAGIC {
        return Err("不是 OpenAPE 便携工程包或文件头损坏".into());
    }
    let manifest_len = u32::from_le_bytes(
        package[8..HEADER_LEN]
            .try_into()
            .map_err(|_| "清单长度字段损坏".to_owned())?,
    ) as usize;
    if manifest_len == 0 || manifest_len > MAX_MANIFEST_BYTES {
        return Err(format!("清单长度非法：{manifest_len}"));
    }
    let manifest_end = HEADER_LEN.checked_add(manifest_len).ok_or("清单长度溢出")?;
    if manifest_end > package.len() {
        return Err("清单长度越界或包被截断".into());
    }
    let manifest: Value = serde_json::from_slice(&package[HEADER_LEN..manifest_end])
        .map_err(|error| format!("清单 JSON 无效：{error}"))?;
    let object = as_object(&manifest, "清单")?;
    let version = object
        .get("schema_version")
        .and_then(Value::as_u64)
        .ok_or("清单缺少有效的 schema_version")?;
    let (purpose, purpose_version) = if version == u64::from(LEGACY_SCHEMA_VERSION) {
        exact_keys(object, &["schema_version", "config", "files"], "清单")?;
        (ExportPurpose::FullMigration, FULL_MIGRATION_FORMAT_VERSION)
    } else if version == u64::from(SCHEMA_VERSION) {
        exact_keys(
            object,
            &[
                "schema_version",
                "purpose",
                "purpose_version",
                "config",
                "files",
            ],
            "清单",
        )?;
        let purpose = object
            .get("purpose")
            .and_then(Value::as_str)
            .and_then(ExportPurpose::parse)
            .ok_or("清单缺少有效的 purpose")?;
        let purpose_version = object
            .get("purpose_version")
            .and_then(Value::as_u64)
            .ok_or("清单缺少有效的 purpose_version")?;
        let supported = u64::from(purpose.format_version());
        if purpose_version != supported {
            return Err(if purpose_version > supported {
                format!(
                    "{}格式版本 {purpose_version} 高于当前支持版本 {supported}，请升级软件",
                    purpose.label()
                )
            } else {
                format!(
                    "不支持的{}格式版本 {purpose_version}；当前支持 {supported}",
                    purpose.label()
                )
            });
        }
        (purpose, purpose.format_version())
    } else {
        return Err(if version > u64::from(SCHEMA_VERSION) {
            format!("便携工程版本 {version} 高于当前支持版本 {SCHEMA_VERSION}，请升级软件")
        } else {
            format!("不支持的便携工程版本 {version}；当前支持 {SCHEMA_VERSION}")
        });
    };
    let mut cursor = manifest_end;
    let config = as_object(object.get("config").ok_or("清单缺少 config")?, "config")?;
    exact_keys(config, &["size", "sha256"], "config")?;
    let config_size = read_size(config, MAX_CONFIG_BYTES, "config")?;
    let config_digest = read_sha(config, "config")?;
    let config_end = slice_end(cursor, config_size, package.len(), "config")?;
    let config_bytes = &package[cursor..config_end];
    verify_digest(config_bytes, &config_digest, "工程配置")?;
    let config = std::str::from_utf8(config_bytes)
        .map_err(|_| "工程配置不是有效 UTF-8 文本".to_owned())?
        .to_owned();
    cursor = config_end;

    let entries = object
        .get("files")
        .and_then(Value::as_array)
        .ok_or("清单缺少 files 数组")?;
    if entries.len() > MAX_DEPENDENCIES {
        return Err(format!(
            "依赖文件过多：{}，上限 {MAX_DEPENDENCIES}",
            entries.len()
        ));
    }
    let mut files = Vec::with_capacity(entries.len());
    for entry in entries {
        let entry = as_object(entry, "files 项")?;
        exact_keys(entry, &["path", "kind", "size", "sha256"], "files 项")?;
        let path = entry
            .get("path")
            .and_then(Value::as_str)
            .ok_or("files 项缺少 path")?
            .to_owned();
        validate_relative_path(&path)?;
        let kind = entry
            .get("kind")
            .and_then(Value::as_str)
            .and_then(DependencyKind::parse)
            .ok_or_else(|| format!("文件 {path} 的 kind 无效"))?;
        let size = read_size(entry, kind.max_bytes(), &path)?;
        let digest = read_sha(entry, &path)?;
        let end = slice_end(cursor, size, package.len(), &path)?;
        let bytes = &package[cursor..end];
        verify_digest(bytes, &digest, &path)?;
        cursor = end;
        files.push(PortableFile {
            path,
            kind,
            bytes: bytes.to_vec(),
        });
    }
    if cursor != package.len() {
        return Err("包尾存在未声明的数据".into());
    }
    let project = PortableProject {
        schema_version: SCHEMA_VERSION,
        purpose,
        purpose_version,
        config,
        files,
    };
    project.validate()?;
    Ok(project)
}

/// 原子导出便携工程包：先写同目录临时文件并同步，成功后再改名。
pub fn export(project: &PortableProject, destination: &Path) -> Result<(), String> {
    let bytes = encode(project)?;
    let parent = parent_dir(destination)?;
    let (temporary, mut file) = create_unique(parent, ".openape-portable", |path| {
        OpenOptions::new().write(true).create_new(true).open(path)
    })?;
    let result = (|| {
        file.write_all(&bytes)
            .map_err(|error| format!("写入临时包失败：{error}"))?;
        file.sync_all()
            .map_err(|error| format!("同步临时包失败：{error}"))?;
        drop(file);
        fs::rename(&temporary, destination).map_err(|error| format!("发布便携包失败：{error}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// 读取并校验包文件，仅返回内存结构，不展开到磁盘。
pub fn read_package(package: &Path) -> Result<PortableProject, String> {
    let metadata = fs::symlink_metadata(package)
        .map_err(|error| format!("无法读取便携包 {}：{error}", package.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!(
            "便携包 {} 必须是普通文件，不能是符号链接或目录",
            package.display()
        ));
    }
    if metadata.len() > MAX_PACKAGE_BYTES {
        return Err(format!(
            "便携包过大：{} 字节，上限 {MAX_PACKAGE_BYTES}",
            metadata.len()
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(package)
        .and_then(|file| file.take(MAX_PACKAGE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("读取便携包 {} 失败：{error}", package.display()))?;
    decode(&bytes)
}

/// 仅导入到不存在或空的工程目录，失败时保持目标不变并清理临时目录。
pub fn import(package: &Path, empty_project: &Path) -> Result<PortableProject, String> {
    // 先检查目标，确保非空工程即使面对损坏包也稳定地拒绝覆盖。
    // materialize 会在发布前再次检查，以防读取包期间目标发生变化。
    inspect_empty_target(empty_project)?;
    let project = read_package(package)?;
    materialize(&project, empty_project)?;
    Ok(project)
}

/// 将内存工程写入空目录；内容先完整进入临时目录，再整体发布。
pub fn materialize(project: &PortableProject, empty_project: &Path) -> Result<(), String> {
    materialize_with(project, empty_project, write_new, || Ok(()))
}

pub(crate) fn materialize_guarded(
    project: &PortableProject,
    target: &Path,
    guard: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    materialize_with(project, target, write_new, guard)
}

fn materialize_with(
    project: &PortableProject,
    empty_project: &Path,
    mut write: impl FnMut(&Path, &[u8]) -> Result<(), String>,
    before_publish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    project.validate()?;
    let parent = parent_dir(empty_project)?;
    let initial = inspect_empty_target(empty_project)?;
    let (staging, ()) = create_unique(parent, ".openape-import", |path| fs::create_dir(path))?;
    let result = (|| {
        write(&staging.join(CONFIG_FILE), project.config.as_bytes())?;
        for file in &project.files {
            let destination = join_relative(&staging, &file.path);
            if let Some(dir) = destination.parent() {
                fs::create_dir_all(dir)
                    .map_err(|error| format!("创建目录 {} 失败：{error}", dir.display()))?;
            }
            write(&destination, &file.bytes)?;
        }
        before_publish()?;
        publish_staging(&staging, empty_project, initial)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetState {
    Missing,
    EmptyDir,
}

fn inspect_empty_target(path: &Path) -> Result<TargetState, String> {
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
            Ok(TargetState::EmptyDir)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(TargetState::Missing),
        Err(error) => Err(format!("无法检查目标工程 {}：{error}", path.display())),
    }
}

fn publish_staging(staging: &Path, target: &Path, initial: TargetState) -> Result<(), String> {
    let current =
        inspect_empty_target(target).map_err(|error| format!("发布前目标工程发生变化：{error}"))?;
    match (initial, current) {
        (TargetState::Missing, TargetState::Missing) => {
            fs::rename(staging, target).map_err(|error| format!("发布工程目录失败：{error}"))
        }
        (TargetState::EmptyDir, TargetState::EmptyDir) => {
            replace_empty_import_target(staging, target)
        }
        (TargetState::Missing, TargetState::EmptyDir) => Err(format!(
            "目标工程 {} 在导入期间被创建，拒绝覆盖",
            target.display()
        )),
        (TargetState::EmptyDir, TargetState::Missing) => Err(format!(
            "目标工程 {} 在导入期间被移除，拒绝发布",
            target.display()
        )),
    }
}

fn replace_empty_import_target(staging: &Path, target: &Path) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        fs::rename(staging, target).map_err(|error| format!("发布工程目录失败：{error}"))
    }
    #[cfg(windows)]
    {
        match inspect_empty_target(target) {
            Ok(TargetState::EmptyDir) => {}
            Ok(TargetState::Missing) => {
                return Err(format!(
                    "目标工程 {} 在导入期间被移除，拒绝发布",
                    target.display()
                ));
            }
            Err(error) => return Err(format!("发布前目标工程发生变化：{error}")),
        }
        fs::remove_dir(target).map_err(|error| format!("替换空工程目录失败：{error}"))?;
        match fs::rename(staging, target) {
            Ok(()) => Ok(()),
            Err(error) => {
                if matches!(inspect_empty_target(target), Ok(TargetState::Missing)) {
                    let _ = fs::create_dir(target);
                }
                Err(format!("发布工程目录失败：{error}"))
            }
        }
    }
}

pub(crate) fn read_config_file(path: &Path) -> Result<String, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("读取工程配置 {} 失败：{error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("工程配置 {} 必须是普通文件", path.display()));
    }
    if metadata.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "工程配置过大：{} 字节，上限 {MAX_CONFIG_BYTES}",
            metadata.len()
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("读取工程配置 {} 失败：{error}", path.display()))?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!(
            "工程配置过大：{} 字节，上限 {MAX_CONFIG_BYTES}",
            bytes.len()
        ));
    }
    String::from_utf8(bytes).map_err(|_| format!("工程配置 {} 不是有效 UTF-8 文本", path.display()))
}

fn read_dependency(path: &Path, kind: DependencyKind, key: &str) -> Result<Vec<u8>, String> {
    let label = format!("工程配置 {key} 引用的依赖 {}", path.display());
    let metadata =
        fs::symlink_metadata(path).map_err(|error| format!("读取{label}失败：{error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("{label} 必须是普通文件"));
    }
    let max = kind.max_bytes();
    if metadata.len() == 0 {
        return Err(format!("{label} 为空"));
    }
    if metadata.len() > max {
        return Err(format!("{label} 过大：{} 字节，上限 {max}", metadata.len()));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(max + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("读取{label}失败：{error}"))?;
    if bytes.is_empty() {
        return Err(format!("{label} 为空"));
    }
    if bytes.len() as u64 > max {
        return Err(format!("{label} 过大：{} 字节，上限 {max}", bytes.len()));
    }
    Ok(bytes)
}

fn dependency_destination(
    kind: DependencyKind,
    source: &Path,
    used: &mut BTreeSet<String>,
) -> Result<String, String> {
    let file_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("依赖路径 {} 缺少有效文件名", source.display()))?;
    let mut relative = format!("{DEPENDENCY_DIR}/{file_name}");
    if used.contains(&relative) {
        relative = format!("{DEPENDENCY_DIR}/{}-{file_name}", kind.as_str());
    }
    validate_relative_path(&relative)?;
    if !used.insert(relative.clone()) {
        return Err(format!("依赖文件名冲突：{}", source.display()));
    }
    Ok(relative)
}

fn parse_config(config: &str) -> Result<toml::Table, String> {
    toml::from_str(config).map_err(|error| format!("工程配置 TOML 无效：{error}"))
}

fn toml_type(value: &toml::Value) -> &'static str {
    match value {
        toml::Value::String(_) => "字符串",
        toml::Value::Integer(_) => "整数",
        toml::Value::Float(_) => "浮点数",
        toml::Value::Boolean(_) => "布尔值",
        toml::Value::Datetime(_) => "日期时间",
        toml::Value::Array(_) => "数组",
        toml::Value::Table(_) => "表",
    }
}

/// 校验包内引用，仅在指定根目录时改写为绝对路径。
pub(crate) fn dependency_config(
    project: &PortableProject,
    root: Option<&Path>,
) -> Result<String, String> {
    let mut table = parse_config(&project.config)?;
    let mut changed = false;
    for (key, kind) in DEPENDENCY_FIELDS {
        let Some(value) = table.get(key) else {
            continue;
        };
        let relative = match value {
            toml::Value::String(path) => path.clone(),
            other => {
                return Err(format!(
                    "工程配置 {key} 必须是字符串路径，实测 {}",
                    toml_type(other)
                ));
            }
        };
        if relative.is_empty() {
            return Err(format!("工程配置 {key} 的路径为空"));
        }
        validate_relative_path(&relative)
            .map_err(|error| format!("工程配置 {key} 必须是包内相对路径：{error}"))?;
        let embedded = project
            .file(&relative)
            .ok_or_else(|| format!("工程配置 {key} 引用的 {relative} 不在便携包内"))?;
        if embedded.kind != kind {
            return Err(format!(
                "工程配置 {key} 引用的 {relative} 在包内类型为 {}，应为 {}",
                embedded.kind.as_str(),
                kind.as_str()
            ));
        }
        let Some(root) = root else { continue };
        let target = join_relative(root, &relative);
        let target = target
            .to_str()
            .ok_or_else(|| format!("提取路径 {} 不是有效 UTF-8", target.display()))?;
        table.insert(key.to_owned(), toml::Value::String(target.to_owned()));
        changed = true;
    }
    if changed {
        toml::to_string(&table).map_err(|error| format!("工程配置序列化失败：{error}"))
    } else {
        Ok(project.config.clone())
    }
}

fn absolute_target(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .map_err(|error| format!("无法解析目标工程绝对路径 {}：{error}", path.display()))
    }
}

fn as_object<'a>(value: &'a Value, label: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{label} 必须是 JSON 对象"))
}

fn exact_keys(object: &Map<String, Value>, keys: &[&str], label: &str) -> Result<(), String> {
    if object.len() != keys.len() || keys.iter().any(|key| !object.contains_key(*key)) {
        return Err(format!("{label} 字段必须且只能为 {}", keys.join(", ")));
    }
    Ok(())
}

fn read_size(object: &Map<String, Value>, max: u64, label: &str) -> Result<u64, String> {
    let size = object
        .get("size")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{label} 的 size 必须是非负整数"))?;
    if size == 0 || size > max {
        return Err(format!("{label} 大小 {size} 超出允许范围 1..={max}"));
    }
    Ok(size)
}

fn read_sha(object: &Map<String, Value>, label: &str) -> Result<String, String> {
    let digest = object
        .get("sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{label} 缺少 sha256"))?;
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("{label} 的 sha256 必须是 64 位十六进制"));
    }
    Ok(digest.to_ascii_lowercase())
}

fn slice_end(cursor: usize, size: u64, total: usize, label: &str) -> Result<usize, String> {
    let size = usize::try_from(size).map_err(|_| format!("{label} 大小超出平台限制"))?;
    let end = cursor
        .checked_add(size)
        .ok_or_else(|| format!("{label} 偏移溢出"))?;
    if end > total {
        return Err(format!("{label} 载荷越界或包被截断"));
    }
    Ok(end)
}

fn verify_digest(bytes: &[u8], expected: &str, label: &str) -> Result<(), String> {
    if sha256_hex(bytes) != expected {
        return Err(format!("{label} 的 SHA-256 不符"));
    }
    Ok(())
}

fn check_size(label: &str, size: u64, max: u64) -> Result<(), String> {
    if size > max {
        return Err(format!("{label} 过大：{size} 字节，上限 {max}"));
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<(), String> {
    if path.is_empty()
        || path.len() > 512
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains('\0')
    {
        return Err(format!("非法相对路径 {path:?}：只允许 / 分隔的相对路径"));
    }
    for part in path.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.len() > 255
            || part.ends_with('.')
            || part.ends_with(' ')
            || part
                .chars()
                .any(|ch| ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
            || is_windows_reserved(part)
        {
            return Err(format!("非法相对路径 {path:?}：包含越界或跨平台不安全片段"));
        }
    }
    Ok(())
}

fn is_windows_reserved(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

fn parent_dir(path: &Path) -> Result<&Path, String> {
    if path.file_name().is_none() {
        return Err(format!("路径 {} 缺少文件名", path.display()));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let metadata = fs::symlink_metadata(parent)
        .map_err(|error| format!("无法访问父目录 {}：{error}", parent.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!("父目录 {} 必须是真实目录", parent.display()));
    }
    Ok(parent)
}

fn create_unique<T>(
    parent: &Path,
    prefix: &str,
    create: impl Fn(&Path) -> std::io::Result<T>,
) -> Result<(PathBuf, T), String> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    for _ in 0..32 {
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("{prefix}-{}-{serial}.tmp", std::process::id()));
        match create(&path) {
            Ok(value) => return Ok((path, value)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(format!("无法创建临时项 {}：{error}", path.display()));
            }
        }
    }
    Err("无法创建唯一临时项".into())
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("创建 {} 失败：{error}", path.display()))?;
    file.write_all(bytes)
        .map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    file.sync_all()
        .map_err(|error| format!("同步 {} 失败：{error}", path.display()))
}

fn join_relative(root: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "openape-portable-{name}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    fn sample() -> PortableProject {
        PortableProject::new(
            "schema_version = 1\n",
            vec![
                PortableFile::new("deps/ecu.a2l", DependencyKind::A2l, b"ASAP2".to_vec()),
                PortableFile::new("deps/car.dbc", DependencyKind::Dbc, b"VERSION \"\"\n"),
                PortableFile::new("deps/ecu.elf", DependencyKind::Elf, [0, 127, 128, 255]),
            ],
        )
        .unwrap()
    }

    fn tree_snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
        fn visit(base: &Path, directory: &Path, entries: &mut Vec<(String, Vec<u8>)>) {
            let mut paths: Vec<PathBuf> = fs::read_dir(directory)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            paths.sort();
            for path in paths {
                let relative = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                let metadata = fs::symlink_metadata(&path).unwrap();
                if metadata.is_dir() {
                    entries.push((format!("{relative}/"), Vec::new()));
                    visit(base, &path, entries);
                } else if metadata.file_type().is_file() {
                    entries.push((relative, fs::read(&path).unwrap()));
                } else {
                    entries.push((relative, b"<special>".to_vec()));
                }
            }
        }

        let mut entries = Vec::new();
        visit(root, root, &mut entries);
        entries
    }

    fn assert_no_temporary_entries(root: &Path) {
        let leftovers: Vec<_> = fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".openape-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn encodes_in_memory_and_exports_atomically() {
        let root = temp_dir("roundtrip");
        let project = sample();
        let decoded = decode(&encode(&project).unwrap()).unwrap();
        assert_eq!(decoded, project);
        assert_eq!(decoded.file("deps/ecu.elf").unwrap().sha256().len(), 64);
        let package = root.join("project.openape");
        export(&project, &package).unwrap();
        assert_eq!(read_package(&package).unwrap(), project);
        let mut changed = project.clone();
        changed.config.push_str("axis = []\n");
        export(&changed, &package).unwrap();
        assert_eq!(read_package(&package).unwrap(), changed);
        let names: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("project.openape")]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_corruption_limits_duplicates_and_paths() {
        let project = sample();
        let mut package = encode(&project).unwrap();
        let last = package.len() - 1;
        package[last] ^= 1;
        assert!(decode(&package).unwrap_err().contains("SHA-256"));
        let mut package = encode(&project).unwrap();
        package.pop();
        assert!(decode(&package).is_err());
        assert!(decode(b"bad").is_err());
        assert!(PortableProject::new("   ", vec![]).is_err());
        assert!(
            PortableProject::new("x", vec![PortableFile::new("", DependencyKind::A2l, b"x")])
                .is_err()
        );
        let duplicate = vec![
            PortableFile::new("deps/a.a2l", DependencyKind::A2l, b"a"),
            PortableFile::new("deps/A.a2l", DependencyKind::A2l, b"b"),
        ];
        assert!(
            PortableProject::new("x", duplicate)
                .unwrap_err()
                .contains("重复路径")
        );
        for path in [
            "../x.a2l", "/x.a2l", "a\\b.a2l", "C:/x.a2l", "a/./b", "a//b", "con.a2l",
        ] {
            let file = PortableFile::new(path, DependencyKind::A2l, b"x");
            assert!(PortableProject::new("x", vec![file]).is_err(), "{path}");
        }
        let conflict = vec![
            PortableFile::new("deps/x", DependencyKind::Elf, b"a"),
            PortableFile::new("deps/x/a.a2l", DependencyKind::A2l, b"b"),
        ];
        assert!(PortableProject::new("x", conflict).is_err());
        let oversized = "x".repeat(MAX_CONFIG_BYTES as usize + 1);
        assert!(
            PortableProject::new(oversized, vec![])
                .unwrap_err()
                .contains("过大")
        );
    }

    #[test]
    fn imports_only_into_empty_project_without_partial_writes() {
        let root = temp_dir("import");
        let project = sample();
        let package = root.join("project.openape");
        export(&project, &package).unwrap();
        let target = root.join("empty");
        import(&package, &target).unwrap();
        assert_eq!(
            fs::read_to_string(target.join(CONFIG_FILE)).unwrap(),
            project.config
        );
        assert_eq!(
            fs::read(target.join("deps/ecu.elf")).unwrap(),
            [0, 127, 128, 255]
        );
        let non_empty = root.join("non-empty");
        fs::create_dir(&non_empty).unwrap();
        fs::write(non_empty.join("keep.txt"), b"keep").unwrap();
        assert!(import(&package, &non_empty).unwrap_err().contains("非空"));
        assert_eq!(fs::read(non_empty.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&non_empty).unwrap().count(), 1);
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".openape-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn import_rejects_non_empty_target_before_reading_package() {
        let root = temp_dir("import-target-first");
        let package = root.join("damaged.openape");
        fs::write(&package, b"not-an-openape-package").unwrap();
        let target = root.join("occupied");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep.txt"), b"keep").unwrap();

        let error = import(&package, &target).unwrap_err();
        assert!(error.contains("非空"), "{error}");
        assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&target).unwrap().count(), 1);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn import_rejects_damaged_packages_before_touching_target() {
        let root = temp_dir("damaged-import");
        let project = sample();
        let valid_package = root.join("valid.openape");
        export(&project, &valid_package).unwrap();
        let valid_bytes = fs::read(&valid_package).unwrap();

        let mut truncated_bytes = valid_bytes.clone();
        truncated_bytes.pop();
        let truncated = root.join("truncated.openape");
        fs::write(&truncated, truncated_bytes).unwrap();

        let mut corrupt_bytes = valid_bytes.clone();
        if let Some(last) = corrupt_bytes.last_mut() {
            *last ^= 1;
        }
        let corrupt = root.join("corrupt.openape");
        fs::write(&corrupt, corrupt_bytes).unwrap();

        let garbage = root.join("garbage.openape");
        fs::write(&garbage, b"not-an-openape-package").unwrap();

        let config = b"schema_version = 1\n";
        let traversal_bytes = b"ASAP2";
        let traversal_manifest = json!({
            "schema_version": SCHEMA_VERSION,
            "purpose": ExportPurpose::FullMigration.as_str(),
            "purpose_version": FULL_MIGRATION_FORMAT_VERSION,
            "config": {
                "size": config.len() as u64,
                "sha256": sha256_hex(config),
            },
            "files": [{
                "path": "../escape.a2l",
                "kind": "a2l",
                "size": traversal_bytes.len() as u64,
                "sha256": sha256_hex(traversal_bytes),
            }],
        });
        let traversal = root.join("traversal.openape");
        fs::write(
            &traversal,
            raw_package(&traversal_manifest, config, &[traversal_bytes]),
        )
        .unwrap();

        let occupied = root.join("occupied");
        fs::create_dir_all(occupied.join("nested")).unwrap();
        fs::write(occupied.join("keep.txt"), b"keep").unwrap();
        fs::write(occupied.join("nested/data.bin"), [1, 2, 3]).unwrap();
        let before = tree_snapshot(&occupied);
        let absent = root.join("absent");

        for (package, expected) in [
            (&truncated, "截断"),
            (&corrupt, "SHA-256"),
            (&garbage, "文件头损坏"),
            (&traversal, "相对路径"),
        ] {
            let error = import(package, &occupied).unwrap_err();
            assert!(error.contains("非空"), "{error}");
            assert_eq!(tree_snapshot(&occupied), before);
            let error = import(package, &absent).unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert!(!absent.exists());
        }
        assert_no_temporary_entries(&root);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn materialize_write_failure_cleans_staging_and_preserves_target() {
        let root = temp_dir("write-failure");
        let project = sample();

        for fail_on in 1..=4 {
            let target = root.join(format!("absent-{fail_on}"));
            let mut writes = 0;
            let error = materialize_with(
                &project,
                &target,
                |path, bytes| {
                    writes += 1;
                    if writes == fail_on {
                        Err(format!("注入写入失败 {fail_on}：{}", path.display()))
                    } else {
                        write_new(path, bytes)
                    }
                },
                || Ok(()),
            )
            .unwrap_err();
            assert!(error.contains("注入写入失败"), "{error}");
            assert!(!target.exists());
            assert_no_temporary_entries(&root);
        }

        let empty = root.join("empty");
        fs::create_dir(&empty).unwrap();
        let mut writes = 0;
        let error = materialize_with(
            &project,
            &empty,
            |path, bytes| {
                writes += 1;
                if writes == 2 {
                    Err(format!("注入写入失败：{}", path.display()))
                } else {
                    write_new(path, bytes)
                }
            },
            || Ok(()),
        )
        .unwrap_err();
        assert!(error.contains("注入写入失败"), "{error}");
        assert!(tree_snapshot(&empty).is_empty());
        assert_no_temporary_entries(&root);

        materialize(&project, &root.join("absent-1")).unwrap();
        materialize(&project, &empty).unwrap();
        assert_eq!(
            fs::read_to_string(empty.join(CONFIG_FILE)).unwrap(),
            project.config
        );
        assert_no_temporary_entries(&root);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn materialize_rejects_target_competition_without_removing_it() {
        let root = temp_dir("target-race");
        let project = sample();

        let created = root.join("created");
        let error = materialize_with(&project, &created, write_new, || {
            fs::create_dir(&created).unwrap();
            fs::write(created.join("keep.txt"), b"competitor").unwrap();
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("非空"), "{error}");
        assert_eq!(
            tree_snapshot(&created),
            vec![("keep.txt".to_owned(), b"competitor".to_vec())]
        );

        let filled = root.join("filled");
        fs::create_dir(&filled).unwrap();
        let error = materialize_with(&project, &filled, write_new, || {
            fs::write(filled.join("keep.txt"), b"late").unwrap();
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("非空"), "{error}");
        assert_eq!(
            tree_snapshot(&filled),
            vec![("keep.txt".to_owned(), b"late".to_vec())]
        );

        let created_empty = root.join("created-empty");
        let error = materialize_with(&project, &created_empty, write_new, || {
            fs::create_dir(&created_empty).unwrap();
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("被创建"), "{error}");
        assert!(created_empty.is_dir());
        assert!(fs::read_dir(&created_empty).unwrap().next().is_none());

        let removed = root.join("removed");
        fs::create_dir(&removed).unwrap();
        let error = materialize_with(&project, &removed, write_new, || {
            fs::remove_dir(&removed).unwrap();
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("被移除"), "{error}");
        assert!(!removed.exists());

        let replaced = root.join("replaced");
        let error = materialize_with(&project, &replaced, write_new, || {
            fs::write(&replaced, b"file").unwrap();
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("真实目录"), "{error}");
        assert_eq!(fs::read(&replaced).unwrap(), b"file");

        assert_no_temporary_entries(&root);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_materialize_publishes_one_complete_project() {
        use std::sync::{Arc, Barrier};

        for initial_empty in [false, true] {
            let root = temp_dir(if initial_empty {
                "race-empty"
            } else {
                "race-missing"
            });
            let target = root.join("target");
            if initial_empty {
                fs::create_dir(&target).unwrap();
            }
            let project_a = PortableProject::new(
                "schema_version = 1\nmarker = \"a\"\n",
                vec![PortableFile::new(
                    "dependencies/a.a2l",
                    DependencyKind::A2l,
                    b"ASAP2-A".to_vec(),
                )],
            )
            .unwrap();
            let project_b = PortableProject::new(
                "schema_version = 1\nmarker = \"b\"\n",
                vec![PortableFile::new(
                    "dependencies/b.a2l",
                    DependencyKind::A2l,
                    b"ASAP2-B".to_vec(),
                )],
            )
            .unwrap();
            let barrier = Arc::new(Barrier::new(2));
            let handles: Vec<_> = [project_a.clone(), project_b.clone()]
                .into_iter()
                .map(|project| {
                    let target = target.clone();
                    let barrier = Arc::clone(&barrier);
                    std::thread::spawn(move || {
                        barrier.wait();
                        materialize(&project, &target)
                    })
                })
                .collect();
            let results: Vec<_> = handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect();
            assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
            assert_eq!(results.iter().filter(|result| result.is_err()).count(), 1);

            let config = fs::read_to_string(target.join(CONFIG_FILE)).unwrap();
            let winner = [&project_a, &project_b]
                .into_iter()
                .find(|project| project.config == config)
                .unwrap();
            let loser = if std::ptr::eq(winner, &project_a) {
                &project_b
            } else {
                &project_a
            };
            assert_eq!(
                fs::read(target.join(&winner.files[0].path)).unwrap(),
                winner.files[0].bytes
            );
            assert!(!target.join(&loser.files[0].path).exists());
            assert_no_temporary_entries(&root);
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn export_failure_cleans_temporary_file_and_preserves_destination() {
        let root = temp_dir("export-failure");
        let destination = root.join("destination");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("keep.txt"), b"keep").unwrap();

        let error = export(&sample(), &destination).unwrap_err();
        assert!(error.contains("发布便携包失败"), "{error}");
        assert_eq!(
            tree_snapshot(&destination),
            vec![("keep.txt".to_owned(), b"keep".to_vec())]
        );
        assert_no_temporary_entries(&root);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symbolic_links() {
        use std::os::unix::fs::symlink;
        let root = temp_dir("links");
        let real = root.join("real.openape");
        export(&sample(), &real).unwrap();
        let linked = root.join("linked.openape");
        symlink(&real, &linked).unwrap();
        assert!(read_package(&linked).unwrap_err().contains("符号链接"));
        let real_dir = root.join("real-dir");
        fs::create_dir(&real_dir).unwrap();
        let linked_dir = root.join("linked-dir");
        symlink(&real_dir, &linked_dir).unwrap();
        assert!(
            materialize(&sample(), &linked_dir)
                .unwrap_err()
                .contains("真实目录")
        );
        assert!(fs::read_dir(&real_dir).unwrap().next().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    fn toml_string(path: &Path) -> String {
        let text = path.to_str().unwrap().replace('\\', "\\\\");
        format!("\"{}\"", text.replace('"', "\\\""))
    }

    #[test]
    fn packs_config_dependencies_and_rewrites_references() {
        let root = temp_dir("pack-deps");
        let dir = root.join("project");
        fs::create_dir_all(dir.join("inputs")).unwrap();
        fs::write(dir.join("inputs/ecu.a2l"), b"ASAP2").unwrap();
        fs::write(dir.join("inputs/car.dbc"), b"VERSION \"\"\n").unwrap();
        fs::write(dir.join("ecu.elf"), [0, 127, 128, 255]).unwrap();
        let absolute_elf = dir.join("ecu.elf");
        let config = format!(
            "schema_version = 1\na2l = \"inputs/ecu.a2l\"\ndbc = \"inputs/car.dbc\"\nelf = {}\n\n[adapter]\nsource_id = \"a2l\"\n",
            toml_string(&absolute_elf)
        );
        fs::write(dir.join(CONFIG_FILE), &config).unwrap();

        let packed = PortableProject::pack_dir(&dir).unwrap();
        assert_eq!(packed.files.len(), 3);
        assert_eq!(
            packed.file("dependencies/ecu.a2l").unwrap().kind,
            DependencyKind::A2l
        );
        assert_eq!(
            packed.file("dependencies/car.dbc").unwrap().bytes,
            b"VERSION \"\"\n"
        );
        assert_eq!(
            packed.file("dependencies/ecu.elf").unwrap().bytes,
            [0, 127, 128, 255]
        );
        let table: toml::Table = toml::from_str(&packed.config).unwrap();
        assert_eq!(
            table.get("a2l").and_then(toml::Value::as_str),
            Some("dependencies/ecu.a2l")
        );
        assert_eq!(
            table.get("dbc").and_then(toml::Value::as_str),
            Some("dependencies/car.dbc")
        );
        assert_eq!(
            table.get("elf").and_then(toml::Value::as_str),
            Some("dependencies/ecu.elf")
        );
        assert!(!packed.config.contains(dir.to_str().unwrap()));
        assert_eq!(
            table
                .get("schema_version")
                .and_then(toml::Value::as_integer),
            Some(1)
        );
        let adapter = table
            .get("adapter")
            .and_then(toml::Value::as_table)
            .unwrap();
        assert_eq!(
            adapter.get("source_id").and_then(toml::Value::as_str),
            Some("a2l")
        );
        assert_eq!(decode(&encode(&packed).unwrap()).unwrap(), packed);

        let plain = "schema_version = 1\n# 保留原样\n";
        let untouched = pack_config(plain, &dir).unwrap();
        assert_eq!(untouched.config, plain);
        assert!(untouched.files.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn extraction_redirects_dependency_paths_to_extracted_files() {
        let root = temp_dir("redirect");
        let dir = root.join("project");
        fs::create_dir_all(dir.join("deps")).unwrap();
        fs::write(dir.join("deps/ecu.a2l"), b"ASAP2").unwrap();
        fs::write(dir.join("deps/car.dbc"), b"VERSION \"\"\n").unwrap();
        fs::write(dir.join("deps/ecu.elf"), [0, 127, 128, 255]).unwrap();
        fs::write(
            dir.join(CONFIG_FILE),
            "schema_version = 1\na2l = \"deps/ecu.a2l\"\ndbc = \"deps/car.dbc\"\nelf = \"deps/ecu.elf\"\n",
        )
        .unwrap();

        let packed = PortableProject::pack_dir(&dir).unwrap();
        let package = root.join("project.openape");
        packed.export(&package).unwrap();
        let target = root.join("imported");
        let imported = import_redirected(&package, &target).unwrap();

        let table: toml::Table = toml::from_str(&imported.config).unwrap();
        for (key, name) in [("a2l", "ecu.a2l"), ("dbc", "car.dbc"), ("elf", "ecu.elf")] {
            let value = table.get(key).and_then(toml::Value::as_str).unwrap();
            let expected = target.join("dependencies").join(name);
            assert_eq!(Path::new(value), expected, "{key}");
            assert!(expected.is_file(), "{key} 应已提取到磁盘");
        }
        assert_eq!(
            fs::read_to_string(target.join(CONFIG_FILE)).unwrap(),
            imported.config
        );
        let original = read_package(&package).unwrap();
        let original_table: toml::Table = toml::from_str(&original.config).unwrap();
        assert_eq!(
            original_table.get("a2l").and_then(toml::Value::as_str),
            Some("dependencies/ecu.a2l")
        );
        assert_eq!(
            fs::read(target.join("dependencies/ecu.elf")).unwrap(),
            [0, 127, 128, 255]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_bad_dependency_references_without_writing_target() {
        let root = temp_dir("dep-errors");
        let missing =
            pack_config("schema_version = 1\na2l = \"missing.a2l\"\n", &root).unwrap_err();
        assert!(missing.contains("读取"), "{missing}");
        let wrong_type = pack_config("schema_version = 1\ndbc = 7\n", &root).unwrap_err();
        assert!(wrong_type.contains("必须是字符串"), "{wrong_type}");
        let bad_toml = pack_config("schema_version = [", &root).unwrap_err();
        assert!(bad_toml.contains("TOML"), "{bad_toml}");

        let unembedded = PortableProject::new(
            "schema_version = 1\na2l = \"dependencies/gone.a2l\"\n",
            vec![],
        )
        .unwrap();
        let target = root.join("out");
        let error = materialize_redirected(&unembedded, &target).unwrap_err();
        assert!(error.contains("不在便携包内"), "{error}");
        assert!(!target.exists());

        let mismatched = PortableProject::new(
            "schema_version = 1\na2l = \"dependencies/ecu.elf\"\n",
            vec![PortableFile::new(
                "dependencies/ecu.elf",
                DependencyKind::Elf,
                [1, 2],
            )],
        )
        .unwrap();
        let target = root.join("out2");
        let error = materialize_redirected(&mismatched, &target).unwrap_err();
        assert!(error.contains("类型"), "{error}");
        assert!(!target.exists());

        let escape = PortableProject::new(
            "schema_version = 1\na2l = \"../outside.a2l\"\n",
            vec![PortableFile::new(
                "dependencies/ecu.a2l",
                DependencyKind::A2l,
                b"ASAP2",
            )],
        )
        .unwrap();
        let target = root.join("out3");
        let error = materialize_redirected(&escape, &target).unwrap_err();
        assert!(error.contains("相对路径"), "{error}");
        assert!(!target.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disambiguates_duplicate_dependency_file_names() {
        let root = temp_dir("name-clash");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("a/same.bin"), b"a").unwrap();
        fs::write(root.join("b/same.bin"), b"b").unwrap();
        let packed = pack_config(
            "schema_version = 1\na2l = \"a/same.bin\"\ndbc = \"b/same.bin\"\n",
            &root,
        )
        .unwrap();
        let table: toml::Table = toml::from_str(&packed.config).unwrap();
        assert_eq!(
            table.get("a2l").and_then(toml::Value::as_str),
            Some("dependencies/same.bin")
        );
        assert_eq!(
            table.get("dbc").and_then(toml::Value::as_str),
            Some("dependencies/dbc-same.bin")
        );
        assert_eq!(packed.file("dependencies/same.bin").unwrap().bytes, b"a");
        assert_eq!(
            packed.file("dependencies/dbc-same.bin").unwrap().bytes,
            b"b"
        );
        fs::remove_dir_all(root).unwrap();
    }

    fn raw_package(manifest: &Value, config: &[u8], files: &[&[u8]]) -> Vec<u8> {
        let manifest = serde_json::to_vec(manifest).unwrap();
        let mut package = Vec::new();
        package.extend_from_slice(MAGIC);
        package.extend_from_slice(&(manifest.len() as u32).to_le_bytes());
        package.extend_from_slice(&manifest);
        package.extend_from_slice(config);
        for file in files {
            package.extend_from_slice(file);
        }
        package
    }

    #[test]
    fn versioned_purposes_round_trip_and_legacy_v1_stays_readable() {
        let migration = sample();
        assert_eq!(migration.purpose, ExportPurpose::FullMigration);
        assert_eq!(migration.purpose_version, FULL_MIGRATION_FORMAT_VERSION);
        let encoded = encode(&migration).unwrap();
        let manifest_len = u32::from_le_bytes(encoded[8..HEADER_LEN].try_into().unwrap()) as usize;
        let manifest: Value =
            serde_json::from_slice(&encoded[HEADER_LEN..HEADER_LEN + manifest_len]).unwrap();
        assert_eq!(manifest["schema_version"].as_u64(), Some(2));
        assert_eq!(manifest["purpose"].as_str(), Some("full-migration"));
        assert_eq!(manifest["purpose_version"].as_u64(), Some(1));

        let profile = PortableProject::new_for(
            ExportPurpose::SignalProfile,
            "schema_version = 2\n",
            Vec::new(),
        )
        .unwrap();
        let decoded = decode(&encode(&profile).unwrap()).unwrap();
        assert_eq!(decoded, profile);
        assert_eq!(decoded.purpose, ExportPurpose::SignalProfile);
        assert_eq!(decoded.purpose_version, SIGNAL_PROFILE_FORMAT_VERSION);
        assert!(
            PortableProject::new_for(
                ExportPurpose::SignalProfile,
                "schema_version = 2\n",
                vec![PortableFile::new(
                    "dependencies/ecu.a2l",
                    DependencyKind::A2l,
                    b"ASAP2"
                )],
            )
            .unwrap_err()
            .contains("仅信号配置")
        );

        let config = b"schema_version = 2\n";
        let file_bytes = b"ASAP2";
        let legacy_manifest = serde_json::json!({
            "schema_version": 1,
            "config": {
                "size": config.len() as u64,
                "sha256": sha256_hex(config),
            },
            "files": [{
                "path": "dependencies/ecu.a2l",
                "kind": "a2l",
                "size": file_bytes.len() as u64,
                "sha256": sha256_hex(file_bytes),
            }],
        });
        let legacy = raw_package(&legacy_manifest, config, &[file_bytes]);
        let decoded = decode(&legacy).unwrap();
        assert_eq!(decoded.purpose, ExportPurpose::FullMigration);
        assert_eq!(decoded.purpose_version, FULL_MIGRATION_FORMAT_VERSION);
        assert_eq!(decoded.schema_version, SCHEMA_VERSION);
        assert_eq!(decoded.files.len(), 1);
        assert_eq!(decode(&encode(&decoded).unwrap()).unwrap(), decoded);
    }

    #[test]
    fn rejects_unknown_purpose_and_future_purpose_version() {
        let config = b"schema_version = 2\n";
        let base = serde_json::json!({
            "schema_version": 2,
            "purpose": "full-migration",
            "purpose_version": 1,
            "config": {
                "size": config.len() as u64,
                "sha256": sha256_hex(config),
            },
            "files": [],
        });
        let unknown = serde_json::json!({
            "schema_version": 2,
            "purpose": "unknown",
            "purpose_version": 1,
            "config": {
                "size": config.len() as u64,
                "sha256": sha256_hex(config),
            },
            "files": [],
        });
        assert!(
            decode(&raw_package(&unknown, config, &[]))
                .unwrap_err()
                .contains("purpose")
        );
        let mut future = base.clone();
        future["purpose_version"] = serde_json::json!(2);
        assert!(
            decode(&raw_package(&future, config, &[]))
                .unwrap_err()
                .contains("高于")
        );
        let mut missing = base;
        missing.as_object_mut().unwrap().remove("purpose");
        assert!(decode(&raw_package(&missing, config, &[])).is_err());
    }
}
