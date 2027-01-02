//! 可复现实验材料目录的显式选择、严格预览与审批后发布。
//!
//! 材料根目录下固定读取有界的 `selection.json`，由其中显式指定试验身份、时间窗
//! 以及工程配置、事件、前后 CDFX、录制、依赖、脚本、审计和报告目录。所选目录
//! 会被完整递归读取，不依赖调用方逐文件列举。发布前重新核对选择文件及全部
//! 材料摘要，审批后任何增删改、链接替换或越界路径都会拒绝。

use super::{
    ArchiveKind, AxisReference, BoxResult, CDFX_AFTER_PATH, CDFX_BEFORE_PATH, CHECKSUM_FILE,
    EVENTS_PATH, ExperimentArchive, ExperimentArtifact, ExperimentEvent, ExperimentInfo,
    MANIFEST_FILE, MAX_ARCHIVE_BYTES, MAX_ENTRIES, MAX_ENTRY_BYTES, PROJECT_PATH,
    ReproducibleExperimentInput, Role, Verification, dependency_kind_from_path, path_conflicts,
    read_archive, read_limited, sha256_hex, validate_path_set, validate_relative_path,
    validate_role_path,
};
use crate::portable::{MAX_CONFIG_BYTES, PortableFile, PortableProject};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read as _,
    path::{Path, PathBuf},
};

const PREVIEW_SCHEMA_VERSION: u32 = 1;
const SELECTION_FILE: &str = "selection.json";
const MAX_SELECTION_BYTES: u64 = 256 * 1024;

/// 材料根目录下 `selection.json` 的简明输入样例。
///
/// `project` 中的依赖引用使用归档内路径，例如 `dependencies/ecu.a2l`。
/// 目录字段必须指向真实目录，目录内全部普通文件都会按归档角色递归读取。
pub const MATERIAL_SELECTION_EXAMPLE: &str = r#"{
  "info": {
    "vehicle": "车A",
    "condition": "怠速",
    "batch": "B-01",
    "experiment_id": "exp-001",
    "started_at_unix_ms": 1000,
    "finished_at_unix_ms": 2000,
    "software_version": "0.5.0",
    "versions": {"daemon": "0.5.0"}
  },
  "project": "project.toml",
  "events": "events/events.json",
  "cdfx_before": "cdfx/before.cdfx",
  "cdfx_after": "cdfx/after.cdfx",
  "recordings_dir": "recordings",
  "dependencies_dir": "dependencies",
  "scripts_dir": "scripts",
  "audits_dir": "audit",
  "reports_dir": "report",
  "axis_references": []
}"#;

/// 显式选择的实验材料。未知字段会被拒绝，避免拼写错误造成静默遗漏。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentMaterialSelection {
    /// 试验身份、时间窗和版本。
    pub info: ExperimentInfo,
    /// 工程配置源文件。
    pub project: String,
    /// 时间轴事件 JSON 源文件。
    pub events: String,
    /// 变化前 CDFX 源文件。
    pub cdfx_before: String,
    /// 变化后 CDFX 源文件。
    pub cdfx_after: String,
    /// MF4 录制目录。
    pub recordings_dir: String,
    /// A2L/DBC/ELF 工程依赖目录。
    pub dependencies_dir: String,
    /// Lua 等脚本目录。
    pub scripts_dir: String,
    /// 写入审计目录。
    pub audits_dir: String,
    /// 报告目录。
    pub reports_dir: String,
    /// 调用方显式声明的轴引用；CDFX 扫描结果由原有构建自动合并。
    #[serde(default)]
    pub axis_references: Vec<AxisReference>,
}

/// 归档预览中的一份最终载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentArchivePreviewEntry {
    /// 归档内 `/` 分隔路径。
    pub path: String,
    /// 载荷角色。
    pub role: Role,
    /// 最终字节数。
    pub size: u64,
    /// 最终字节的 SHA-256。
    pub sha256: String,
}

/// 严格预览结果。不包含本机绝对路径，可安全用于人工和 MCP 审批。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentArchivePreview {
    /// 归档类别，完整草稿固定为可复现实验。
    pub kind: ArchiveKind,
    /// 试验信息。
    pub info: ExperimentInfo,
    /// 将写入归档的全部载荷。
    pub entries: Vec<ExperimentArchivePreviewEntry>,
    /// 载荷数量。
    pub entry_count: usize,
    /// 载荷总字节数，不含清单与校验清单。
    pub total_bytes: u64,
    /// 事件条数。
    pub events: u64,
    /// CDFX 差异条数。
    pub cdfx_changes: usize,
    /// 合并后的轴引用。
    pub axis_references: Vec<AxisReference>,
    /// 当前软件不支持的轴引用。
    pub unsupported_axes: Vec<AxisReference>,
    /// 审批时 `selection.json` 的原始字节 SHA-256。
    pub selection_sha256: String,
    /// 审批时的源材料摘要。
    pub source_sha256: String,
    /// 审批时的归档内容摘要。
    pub archive_sha256: String,
    /// 是否允许发布。
    pub ready: bool,
    /// 阻止发布的原因。
    pub blocked_reasons: Vec<String>,
}

/// 已冻结、尚未写盘的完整试验归档。
#[derive(Debug, Clone)]
pub struct PreparedExperimentArchive {
    root: PathBuf,
    selection_source: PathBuf,
    selection_size: u64,
    selection_sha256: String,
    source_entries: Vec<SourceEntry>,
    preview: ExperimentArchivePreview,
    archive: ExperimentArchive,
}

impl PreparedExperimentArchive {
    /// 返回审批预览。
    pub fn preview(&self) -> &ExperimentArchivePreview {
        &self.preview
    }

    /// 核对审批后 `selection.json` 与材料未变化，再原子发布并独立验证归档。
    /// 人工界面与 MCP 审批处理器调用同一方法，MCP 只接收已冻结对象。
    ///
    /// 发布使用预览时冻结的归档字节。若磁盘材料在审批后发生变化，本方法在
    /// 写盘前拒绝，要求重新预览和审批。
    pub fn publish(&self, destination: &Path) -> Result<Verification, String> {
        self.publish_guarded(destination, || Ok(()))
    }

    pub(crate) fn publish_guarded(
        &self,
        destination: &Path,
        confirm: impl FnOnce() -> Result<(), String>,
    ) -> Result<Verification, String> {
        if !self.preview.ready {
            return Err(format!(
                "预览未通过发布检查：{}",
                self.preview.blocked_reasons.join("；")
            ));
        }
        let current_root = validate_root(&self.root)
            .map_err(|error| format!("审批后实验材料无法验证：{error}"))?;
        if current_root != self.root {
            return Err("审批后实验材料目录发生变化，请重新预览".into());
        }
        let selection = load_selection(&current_root)
            .map_err(|error| format!("审批后 selection.json 无法验证：{error}"))?;
        if !self.same_selection(&selection) {
            return Err("审批后 selection.json 发生变化，请重新预览".into());
        }
        let (_, plan) = plan_materials(&current_root, &selection.selection)
            .map_err(|error| format!("审批后实验材料无法验证：{error}"))?;
        let current = fingerprint_materials(&plan, &selection.sha256)
            .map_err(|error| format!("审批后实验材料发生变化：{error}"))?;
        let selection_after = load_selection(&current_root)
            .map_err(|error| format!("审批后 selection.json 无法验证：{error}"))?;
        if !self.same_selection(&selection_after) {
            return Err("审批后 selection.json 发生变化，请重新预览".into());
        }
        let (_, stable_plan) = plan_materials(&current_root, &selection_after.selection)
            .map_err(|error| format!("审批后实验材料发生变化：{error}"))?;
        if stable_plan != plan {
            return Err("审批后实验材料发生变化，请重新预览".into());
        }
        if current.entries != self.source_entries
            || current.source_sha256 != self.preview.source_sha256
        {
            return Err("审批后实验材料发生变化，请重新预览".into());
        }

        confirm()?;
        self.archive.export(destination)?;
        let (reopened, verification) = read_archive(destination)?;
        if !verification.reproducible_ok() {
            return Err(format!(
                "发布后归档校验失败：缺件 {}，篡改 {}，额外 {}，无效 {}，未支持轴 {}",
                verification.missing.len(),
                verification.tampered.len(),
                verification.unexpected.len(),
                verification.invalid.len(),
                verification.unsupported_axes.len()
            ));
        }
        let reopened_preview = preview_from_archive(
            &reopened,
            self.selection_sha256.clone(),
            self.preview.source_sha256.clone(),
        )?;
        if reopened_preview.archive_sha256 != self.preview.archive_sha256 {
            return Err("发布后归档内容与审批预览不一致".into());
        }
        Ok(verification)
    }

    fn same_selection(&self, selection: &LoadedSelection) -> bool {
        selection.source == self.selection_source
            && selection.size == self.selection_size
            && selection.sha256 == self.selection_sha256
    }
}

/// 准备完整实验归档，返回冻结预览和待发布对象，不写目标目录。
pub fn prepare_experiment_archive(
    material_root: &Path,
) -> Result<PreparedExperimentArchive, String> {
    let root = validate_root(material_root)?;
    let selection = load_selection(&root)?;
    let (_, plan) = plan_materials(&root, &selection.selection)?;
    let MaterialSnapshot {
        sources,
        mut payloads,
    } = load_materials(&plan, &selection.sha256)?;
    let selection_after = load_selection(&root)?;
    if selection_after != selection {
        return Err("准备预览期间 selection.json 发生变化，请重试".into());
    }
    let (stable_root, stable_plan) = plan_materials(&root, &selection_after.selection)?;
    if stable_root != root || stable_plan != plan {
        return Err("准备预览期间实验材料发生变化，请重试".into());
    }
    let archive = build_archive(&selection_after.selection, &sources.entries, &mut payloads)?;
    let preview = preview_from_archive(
        &archive,
        selection_after.sha256.clone(),
        sources.source_sha256.clone(),
    )?;
    Ok(PreparedExperimentArchive {
        root,
        selection_source: selection_after.source,
        selection_size: selection_after.size,
        selection_sha256: selection_after.sha256,
        source_entries: sources.entries,
        preview,
        archive,
    })
}

/// 只生成严格预览，不保留待发布归档。
pub fn preview_experiment_archive(
    material_root: &Path,
) -> Result<ExperimentArchivePreview, String> {
    prepare_experiment_archive(material_root).map(|prepared| prepared.preview)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LoadedSelection {
    selection: ExperimentMaterialSelection,
    source: PathBuf,
    size: u64,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SourceEntry {
    source_path: String,
    archive_path: String,
    role: Role,
    size: u64,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PlannedMaterial {
    source_path: String,
    archive_path: String,
    role: Role,
    source: PathBuf,
    size: u64,
    limit: u64,
}

struct SourceSnapshot {
    entries: Vec<SourceEntry>,
    source_sha256: String,
}

struct MaterialSnapshot {
    sources: SourceSnapshot,
    payloads: BTreeMap<String, Vec<u8>>,
}

#[derive(Serialize)]
struct SourceDigestInput<'a> {
    schema_version: u32,
    selection_sha256: &'a str,
    entries: &'a [SourceEntry],
}

#[derive(Serialize)]
struct ArchiveDigestInput<'a> {
    schema_version: u32,
    kind: ArchiveKind,
    redacted: bool,
    info: &'a ExperimentInfo,
    events: &'a [ExperimentEvent],
    axis_references: &'a [AxisReference],
    entries: &'a [ExperimentArchivePreviewEntry],
}

fn plan_materials(
    material_root: &Path,
    selection: &ExperimentMaterialSelection,
) -> Result<(PathBuf, Vec<PlannedMaterial>), String> {
    let root = validate_root(material_root)?;
    validate_selection_paths(selection)?;
    let mut planner = MaterialPlanner::new(&root);

    for (label, role, source_path, archive_path, limit) in [
        (
            "工程配置",
            Role::Project,
            selection.project.as_str(),
            PROJECT_PATH,
            MAX_CONFIG_BYTES.min(MAX_ENTRY_BYTES),
        ),
        (
            "事件文件",
            Role::Events,
            selection.events.as_str(),
            EVENTS_PATH,
            MAX_ENTRY_BYTES,
        ),
        (
            "CDFX 前文件",
            Role::CdfxBefore,
            selection.cdfx_before.as_str(),
            CDFX_BEFORE_PATH,
            MAX_ENTRY_BYTES,
        ),
        (
            "CDFX 后文件",
            Role::CdfxAfter,
            selection.cdfx_after.as_str(),
            CDFX_AFTER_PATH,
            MAX_ENTRY_BYTES,
        ),
    ] {
        planner.plan_fixed_file(label, role, source_path, archive_path, limit)?;
    }

    for (label, role, source_dir, archive_dir) in [
        (
            "录制目录",
            Role::Recording,
            selection.recordings_dir.as_str(),
            "recordings",
        ),
        (
            "工程依赖目录",
            Role::Dependency,
            selection.dependencies_dir.as_str(),
            "dependencies",
        ),
        (
            "脚本目录",
            Role::Script,
            selection.scripts_dir.as_str(),
            "scripts",
        ),
        (
            "审计目录",
            Role::Audit,
            selection.audits_dir.as_str(),
            "audit",
        ),
        (
            "报告目录",
            Role::Report,
            selection.reports_dir.as_str(),
            "report",
        ),
    ] {
        planner.plan_role_directory(label, role, source_dir, archive_dir)?;
    }

    let planned = planner.finish()?;
    Ok((root, planned))
}

fn validate_root(material_root: &Path) -> BoxResult<PathBuf> {
    let metadata = fs::symlink_metadata(material_root)
        .map_err(|error| format!("无法打开材料目录 {}：{error}", material_root.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!(
            "材料目录 {} 必须是真实目录",
            material_root.display()
        ));
    }
    fs::canonicalize(material_root)
        .map_err(|error| format!("无法解析材料目录 {}：{error}", material_root.display()))
}

fn load_selection(root: &Path) -> Result<LoadedSelection, String> {
    let (source, size) = checked_material_path(root, SELECTION_FILE, false, "实验选择")?;
    if size > MAX_SELECTION_BYTES {
        return Err(format!(
            "{SELECTION_FILE} 过大：{size} 字节，上限 {MAX_SELECTION_BYTES}"
        ));
    }
    let bytes = read_limited(
        &source,
        MAX_SELECTION_BYTES,
        &format!("实验选择 {SELECTION_FILE}"),
    )?;
    let (source_after, size_after) =
        checked_material_path(root, SELECTION_FILE, false, "实验选择")?;
    if source_after != source || size_after != size || bytes.len() as u64 != size {
        return Err(format!("读取期间 {SELECTION_FILE} 发生变化，请重新预览"));
    }
    let selection: ExperimentMaterialSelection = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{SELECTION_FILE} 无效：{error}"))?;
    validate_selection_paths(&selection)?;
    Ok(LoadedSelection {
        selection,
        source,
        size,
        sha256: sha256_hex(&bytes),
    })
}

fn validate_selection_paths(selection: &ExperimentMaterialSelection) -> BoxResult<()> {
    let paths = [
        selection.project.as_str(),
        selection.events.as_str(),
        selection.cdfx_before.as_str(),
        selection.cdfx_after.as_str(),
        selection.recordings_dir.as_str(),
        selection.dependencies_dir.as_str(),
        selection.scripts_dir.as_str(),
        selection.audits_dir.as_str(),
        selection.reports_dir.as_str(),
    ];
    for path in &paths {
        validate_relative_path(path)?;
        if path_conflicts(path, SELECTION_FILE) {
            return Err(format!(
                "材料选择路径 {path} 占用根选择清单 {SELECTION_FILE}"
            ));
        }
    }
    for (index, left) in paths.iter().enumerate() {
        for right in &paths[index + 1..] {
            if path_conflicts(left, right) {
                return Err(format!("材料选择路径冲突：{left} 与 {right}"));
            }
        }
    }
    Ok(())
}

struct MaterialPlanner<'a> {
    root: &'a Path,
    planned: Vec<PlannedMaterial>,
    count: usize,
    total_bytes: u64,
}

struct RoleWalk<'a> {
    label: &'a str,
    role: Role,
    source_dir: &'a str,
    archive_dir: &'a str,
    canonical_directory: &'a Path,
    visited: BTreeSet<PathBuf>,
}

impl<'a> MaterialPlanner<'a> {
    fn new(root: &'a Path) -> Self {
        Self {
            root,
            planned: Vec::new(),
            count: 0,
            total_bytes: 0,
        }
    }

    fn plan_fixed_file(
        &mut self,
        label: &str,
        role: Role,
        source_path: &str,
        archive_path: &str,
        limit: u64,
    ) -> BoxResult<()> {
        validate_relative_path(archive_path)?;
        validate_role_path(role, archive_path)?;
        let (source, size) = checked_material_path(self.root, source_path, false, label)?;
        if size > limit {
            return Err(format!(
                "{label} {} 过大：{size} 字节，上限 {limit}",
                source_path
            ));
        }
        self.account_file(size)?;
        self.planned.push(PlannedMaterial {
            source_path: source_path.to_owned(),
            archive_path: archive_path.to_owned(),
            role,
            source,
            size,
            limit,
        });
        Ok(())
    }

    fn plan_role_directory(
        &mut self,
        label: &str,
        role: Role,
        source_dir: &str,
        archive_dir: &str,
    ) -> BoxResult<()> {
        let (canonical_directory, _) = checked_material_path(self.root, source_dir, true, label)?;
        let before = self.planned.len();
        let mut visited = BTreeSet::new();
        visited.insert(canonical_directory.clone());
        let mut walk = RoleWalk {
            label,
            role,
            source_dir,
            archive_dir,
            canonical_directory: &canonical_directory,
            visited,
        };
        self.walk_role_directory(&mut walk, &canonical_directory, "")?;
        if self.planned.len() == before {
            return Err(format!("{label}为空：{source_dir}"));
        }
        Ok(())
    }

    fn walk_role_directory(
        &mut self,
        walk: &mut RoleWalk<'_>,
        directory: &Path,
        relative: &str,
    ) -> BoxResult<()> {
        let label = walk.label;
        let role = walk.role;
        let source_dir = walk.source_dir;
        let archive_dir = walk.archive_dir;
        let canonical_directory = walk.canonical_directory;
        for entry in fs::read_dir(directory)
            .map_err(|error| format!("读取{label} {} 失败：{error}", directory.display()))?
        {
            let entry = entry.map_err(|error| format!("读取{label}条目失败：{error}"))?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| format!("{label}包含非 UTF-8 文件名"))?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)
                .map_err(|error| format!("读取{label}条目 {} 失败：{error}", path.display()))?;
            if metadata.file_type().is_symlink() {
                return Err(format!("{label}条目 {} 不能是符号链接", path.display()));
            }
            let child_relative = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            let source_path = format!("{source_dir}/{child_relative}");
            validate_relative_path(&source_path)?;
            if metadata.is_dir() {
                let canonical = fs::canonicalize(&path)
                    .map_err(|error| format!("无法解析{label}目录 {}：{error}", path.display()))?;
                if !canonical.starts_with(self.root)
                    || !canonical.starts_with(canonical_directory)
                    || !walk.visited.insert(canonical.clone())
                {
                    return Err(format!("{label}目录 {} 越界、链接或循环", path.display()));
                }
                if walk.visited.len() > MAX_ENTRIES {
                    return Err(format!("{label}子目录过多，上限 {MAX_ENTRIES}"));
                }
                self.walk_role_directory(walk, &canonical, &child_relative)?;
            } else if metadata.is_file() {
                let canonical = fs::canonicalize(&path)
                    .map_err(|error| format!("无法解析{label}文件 {}：{error}", path.display()))?;
                if !canonical.starts_with(canonical_directory)
                    || !canonical.starts_with(self.root)
                    || metadata.len() == 0
                {
                    return Err(format!(
                        "{label}文件 {} 越界、为空或不是普通文件",
                        path.display()
                    ));
                }
                let archive_path = format!("{archive_dir}/{child_relative}");
                validate_relative_path(&archive_path)?;
                validate_role_path(role, &archive_path)?;
                let limit = role_limit(role, &archive_path)?;
                if metadata.len() > limit {
                    return Err(format!(
                        "{label}文件 {} 过大：{} 字节，上限 {limit}",
                        path.display(),
                        metadata.len()
                    ));
                }
                self.account_file(metadata.len())?;
                self.planned.push(PlannedMaterial {
                    source_path,
                    archive_path,
                    role,
                    source: canonical,
                    size: metadata.len(),
                    limit,
                });
            } else {
                return Err(format!("{label}条目 {} 不是普通文件或目录", path.display()));
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<PlannedMaterial>, String> {
        let archive_paths: Vec<String> = self
            .planned
            .iter()
            .map(|item| item.archive_path.clone())
            .collect();
        validate_path_set(&archive_paths)?;
        for path in &archive_paths {
            if path_conflicts(path, MANIFEST_FILE) || path_conflicts(path, CHECKSUM_FILE) {
                return Err(format!("材料路径 {path} 占用归档保留路径"));
            }
        }
        self.planned
            .sort_by(|left, right| left.archive_path.cmp(&right.archive_path));
        Ok(self.planned)
    }

    fn account_file(&mut self, size: u64) -> BoxResult<()> {
        let next = self.count.checked_add(1).ok_or("材料条目数量溢出")?;
        if next >= MAX_ENTRIES {
            return Err(format!(
                "材料条目过多：归档将至少包含 {} 项，上限 {MAX_ENTRIES}",
                next.saturating_add(1)
            ));
        }
        self.count = next;
        self.total_bytes = self.total_bytes.checked_add(size).ok_or("材料总大小溢出")?;
        if self.total_bytes > MAX_ARCHIVE_BYTES {
            return Err(format!(
                "材料总大小 {} 字节超过上限 {MAX_ARCHIVE_BYTES}",
                self.total_bytes
            ));
        }
        Ok(())
    }
}

fn checked_material_path(
    root: &Path,
    relative: &str,
    expect_dir: bool,
    label: &str,
) -> Result<(PathBuf, u64), String> {
    validate_relative_path(relative)?;
    let parts: Vec<&str> = relative.split('/').collect();
    let mut cursor = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        cursor.push(part);
        let metadata = fs::symlink_metadata(&cursor)
            .map_err(|error| format!("读取{label} {} 失败：{error}", cursor.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("{label} {} 不能是符号链接", cursor.display()));
        }
        let final_part = index + 1 == parts.len();
        if final_part {
            if expect_dir && !metadata.is_dir() {
                return Err(format!("{label} {} 必须是目录", cursor.display()));
            }
            if !expect_dir && !metadata.is_file() {
                return Err(format!("{label} {} 必须是普通文件", cursor.display()));
            }
        } else if !metadata.is_dir() {
            return Err(format!("{label}路径 {} 必须是目录", cursor.display()));
        }
    }
    let canonical = fs::canonicalize(&cursor)
        .map_err(|error| format!("无法解析{label} {}：{error}", cursor.display()))?;
    if !canonical.starts_with(root) {
        return Err(format!("{label} {} 越出材料目录", cursor.display()));
    }
    let metadata = fs::symlink_metadata(&cursor)
        .map_err(|error| format!("读取{label} {} 失败：{error}", cursor.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!("{label} {} 不能是符号链接", cursor.display()));
    }
    if !expect_dir && metadata.len() == 0 {
        return Err(format!("{label} {} 为空", cursor.display()));
    }
    Ok((canonical, metadata.len()))
}

fn role_limit(role: Role, archive_path: &str) -> BoxResult<u64> {
    match role {
        Role::Project => Ok(MAX_CONFIG_BYTES.min(MAX_ENTRY_BYTES)),
        Role::Dependency => {
            let kind = dependency_kind_from_path(archive_path)
                .ok_or_else(|| format!("工程依赖 {archive_path} 缺少有效类型"))?;
            Ok(kind.max_bytes().min(MAX_ENTRY_BYTES))
        }
        _ => Ok(MAX_ENTRY_BYTES),
    }
}

fn load_materials(
    plan: &[PlannedMaterial],
    selection_sha256: &str,
) -> Result<MaterialSnapshot, String> {
    let mut payloads = BTreeMap::new();
    let mut entries = Vec::with_capacity(plan.len());
    for item in plan {
        verify_canonical_source(item)?;
        let bytes = read_limited(
            &item.source,
            item.limit,
            &format!("材料 {}", item.source_path),
        )?;
        if bytes.len() as u64 != item.size {
            return Err("读取期间实验材料发生变化，请重新预览".into());
        }
        entries.push(SourceEntry {
            source_path: item.source_path.clone(),
            archive_path: item.archive_path.clone(),
            role: item.role,
            size: item.size,
            sha256: sha256_hex(&bytes),
        });
        payloads.insert(item.archive_path.clone(), bytes);
    }
    let source_sha256 = source_sha256(selection_sha256, &entries)?;
    Ok(MaterialSnapshot {
        sources: SourceSnapshot {
            entries,
            source_sha256,
        },
        payloads,
    })
}

fn fingerprint_materials(
    plan: &[PlannedMaterial],
    selection_sha256: &str,
) -> Result<SourceSnapshot, String> {
    let mut entries = Vec::with_capacity(plan.len());
    for item in plan {
        verify_canonical_source(item)?;
        let (size, sha256) = hash_limited(
            &item.source,
            item.limit,
            &format!("材料 {}", item.source_path),
        )?;
        if size != item.size {
            return Err("审批后实验材料发生变化，请重新预览".into());
        }
        entries.push(SourceEntry {
            source_path: item.source_path.clone(),
            archive_path: item.archive_path.clone(),
            role: item.role,
            size,
            sha256,
        });
    }
    let source_sha256 = source_sha256(selection_sha256, &entries)?;
    Ok(SourceSnapshot {
        entries,
        source_sha256,
    })
}

fn verify_canonical_source(item: &PlannedMaterial) -> Result<(), String> {
    let canonical = fs::canonicalize(&item.source)
        .map_err(|error| format!("实验材料 {} 无法解析：{error}", item.source_path))?;
    if canonical != item.source {
        return Err(format!(
            "实验材料 {} 的规范路径发生变化，请重试或重新预览",
            item.source_path
        ));
    }
    Ok(())
}

fn hash_limited(path: &Path, limit: u64, label: &str) -> Result<(u64, String), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("读取{label} {} 失败：{error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("{label} {} 必须是普通文件", path.display()));
    }
    if metadata.len() > limit {
        return Err(format!(
            "{label}过大：{} 字节，上限 {limit}",
            metadata.len()
        ));
    }
    let mut file = File::open(path)
        .map_err(|error| format!("读取{label} {} 失败：{error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("读取{label} {} 失败：{error}", path.display()))?;
        if read == 0 {
            break;
        }
        total = total.checked_add(read as u64).ok_or("材料大小溢出")?;
        if total > limit {
            return Err(format!("{label}过大：超过上限 {limit}"));
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    Ok((total, hex_bytes(digest.as_slice())))
}

fn hex_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn source_sha256(selection_sha256: &str, entries: &[SourceEntry]) -> BoxResult<String> {
    let bytes = serde_json::to_vec(&SourceDigestInput {
        schema_version: PREVIEW_SCHEMA_VERSION,
        selection_sha256,
        entries,
    })
    .map_err(|error| format!("源材料摘要序列化失败：{error}"))?;
    Ok(sha256_hex(&bytes))
}

fn build_archive(
    selection: &ExperimentMaterialSelection,
    entries: &[SourceEntry],
    payloads: &mut BTreeMap<String, Vec<u8>>,
) -> Result<ExperimentArchive, String> {
    let config_bytes = payloads
        .remove(PROJECT_PATH)
        .ok_or_else(|| "缺少工程配置材料".to_owned())?;
    let config =
        String::from_utf8(config_bytes).map_err(|_| "工程配置不是有效 UTF-8 文本".to_owned())?;
    let events_bytes = payloads
        .remove(EVENTS_PATH)
        .ok_or_else(|| "缺少事件材料".to_owned())?;
    let events: Vec<ExperimentEvent> = serde_json::from_slice(&events_bytes)
        .map_err(|error| format!("事件材料 JSON 无效：{error}"))?;
    let cdfx_before = payloads
        .remove(CDFX_BEFORE_PATH)
        .ok_or_else(|| "缺少 CDFX 前文件".to_owned())?;
    let cdfx_after = payloads
        .remove(CDFX_AFTER_PATH)
        .ok_or_else(|| "缺少 CDFX 后文件".to_owned())?;

    let mut project_files = Vec::new();
    let mut recordings = Vec::new();
    let mut scripts = Vec::new();
    let mut audits = Vec::new();
    let mut reports = Vec::new();
    for entry in entries {
        match entry.role {
            Role::Project | Role::Events | Role::CdfxBefore | Role::CdfxAfter => {}
            Role::CdfxDiff => return Err("源材料不应声明 CDFX 差异文件".into()),
            Role::Dependency => {
                let kind = dependency_kind_from_path(&entry.archive_path)
                    .ok_or_else(|| format!("工程依赖 {} 缺少有效类型", entry.archive_path))?;
                let bytes = payloads
                    .remove(&entry.archive_path)
                    .ok_or_else(|| format!("缺少工程依赖材料 {}", entry.archive_path))?;
                project_files.push(PortableFile::new(entry.archive_path.clone(), kind, bytes));
            }
            Role::Recording => recordings.push(take_artifact(entry, payloads)?),
            Role::Script => scripts.push(take_artifact(entry, payloads)?),
            Role::Audit => audits.push(take_artifact(entry, payloads)?),
            Role::Report => reports.push(take_artifact(entry, payloads)?),
        }
    }
    if !payloads.is_empty() {
        let remaining = payloads.keys().next().cloned().unwrap_or_default();
        return Err(format!("存在未归档的选定材料：{remaining}"));
    }
    let project = PortableProject::new(config, project_files)?;
    ReproducibleExperimentInput {
        info: selection.info.clone(),
        recordings,
        events,
        cdfx_before,
        cdfx_after,
        project,
        dependencies: Vec::new(),
        scripts,
        audits,
        reports,
        axis_references: selection.axis_references.clone(),
    }
    .build()
}

fn take_artifact(
    entry: &SourceEntry,
    payloads: &mut BTreeMap<String, Vec<u8>>,
) -> Result<ExperimentArtifact, String> {
    let bytes = payloads
        .remove(&entry.archive_path)
        .ok_or_else(|| format!("缺少材料 {}", entry.archive_path))?;
    Ok(ExperimentArtifact::new(entry.archive_path.clone(), bytes))
}

fn preview_from_archive(
    archive: &ExperimentArchive,
    selection_sha256: String,
    source_sha256: String,
) -> Result<ExperimentArchivePreview, String> {
    let payloads = archive.build_payloads()?;
    let mut entries = Vec::with_capacity(payloads.len());
    let mut total_bytes = 0u64;
    for payload in &payloads {
        let size = payload.bytes.len() as u64;
        if size == 0 || size > MAX_ENTRY_BYTES {
            return Err(format!(
                "归档载荷 {} 大小非法：{size} 字节，上限 {MAX_ENTRY_BYTES}",
                payload.path
            ));
        }
        total_bytes = total_bytes
            .checked_add(size)
            .ok_or_else(|| "归档预览大小溢出".to_owned())?;
        entries.push(ExperimentArchivePreviewEntry {
            path: payload.path.clone(),
            role: payload.role,
            size,
            sha256: sha256_hex(payload.bytes.as_ref()),
        });
    }
    if total_bytes > MAX_ARCHIVE_BYTES {
        return Err(format!(
            "归档载荷总大小 {total_bytes} 字节超过上限 {MAX_ARCHIVE_BYTES}"
        ));
    }
    let axes = archive.merged_axis_references()?;
    let unsupported_axes: Vec<AxisReference> = axes
        .iter()
        .filter(|reference| !reference.supported)
        .cloned()
        .collect();
    let mut blocked_reasons = Vec::new();
    if !unsupported_axes.is_empty() {
        blocked_reasons.push(format!("存在 {} 项未支持轴引用", unsupported_axes.len()));
    }
    let archive_sha256 = archive_sha256(archive, &axes, &entries)?;
    Ok(ExperimentArchivePreview {
        kind: archive.kind(),
        info: archive.info.clone(),
        entry_count: entries.len(),
        entries,
        total_bytes,
        events: archive.events.len() as u64,
        cdfx_changes: archive.cdfx().map_or(0, |pair| pair.diff.changes.len()),
        axis_references: axes,
        unsupported_axes,
        selection_sha256,
        source_sha256,
        archive_sha256,
        ready: blocked_reasons.is_empty(),
        blocked_reasons,
    })
}

fn archive_sha256(
    archive: &ExperimentArchive,
    axes: &[AxisReference],
    entries: &[ExperimentArchivePreviewEntry],
) -> BoxResult<String> {
    let bytes = serde_json::to_vec(&ArchiveDigestInput {
        schema_version: PREVIEW_SCHEMA_VERSION,
        kind: archive.kind(),
        redacted: archive.redacted,
        info: &archive.info,
        events: &archive.events,
        axis_references: axes,
        entries,
    })
    .map_err(|error| format!("归档摘要序列化失败：{error}"))?;
    Ok(sha256_hex(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::join_relative;
    use openape_format_mf4::{ChannelSpec, Writer};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(label: &str) -> PathBuf {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "openape-archive-draft-{label}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    fn write_material(root: &Path, relative: &str, bytes: &[u8]) {
        let path = join_relative(root, relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn selection_bytes(selection: &ExperimentMaterialSelection) -> Vec<u8> {
        serde_json::to_vec_pretty(selection).unwrap()
    }

    fn write_selection(root: &Path, selection: &ExperimentMaterialSelection) {
        write_material(root, SELECTION_FILE, &selection_bytes(selection));
    }

    fn write_sample_materials(root: &Path) {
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

    fn sample_selection() -> ExperimentMaterialSelection {
        serde_json::from_str(MATERIAL_SELECTION_EXAMPLE).unwrap()
    }

    #[tokio::test]
    async fn assisted_publication_requires_live_approval_and_reopens_without_paths() {
        use crate::assist::Intent;
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::{TcpListener, TcpStream},
            sync::oneshot,
        };
        for mode in ["takeover", "half-close", "approve"] {
            let root = temp_dir(mode);
            write_sample_materials(&root);
            let prepared = prepare_experiment_archive(&root).unwrap();
            let digest = prepared.preview().archive_sha256.clone();
            let path = root.join("published");
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            client
                .write_all(b"{\"name\":\"experiment_publish\",\"arguments\":{}}\n")
                .await
                .unwrap();
            let intent = Intent::accept(listener).await.unwrap();
            let (stop, rx) = oneshot::channel();
            if mode == "takeover" {
                stop.send(()).unwrap();
            }
            if mode == "half-close" {
                client.shutdown().await.unwrap();
            }
            let job = tokio::spawn(intent.publish_experiment(prepared, path.clone(), rx));
            if mode == "approve" {
                let mut challenge = [0; 31];
                client.read_exact(&mut challenge).await.unwrap();
                assert!(challenge.starts_with(b"OPENAPE-CHECK "));
                client.write_all(&challenge).await.unwrap();
            }
            let result = job.await.unwrap();
            let mut wire = String::new();
            client.read_to_string(&mut wire).await.unwrap();
            assert!(!wire.contains("openape-archive-draft"));
            if mode == "approve" {
                assert!(result.unwrap().contains(&digest));
                assert!(wire.contains(&digest));
                assert!(ExperimentArchive::verify(&path).unwrap().reproducible_ok());
            } else {
                assert!(result.is_err());
                assert!(!path.exists());
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn selection_file_previews_and_publishes_exact_snapshot() {
        let root = temp_dir("publish");
        write_sample_materials(&root);
        let selection_sha256 = sha256_hex(&fs::read(root.join(SELECTION_FILE)).unwrap());

        let prepared = prepare_experiment_archive(&root).unwrap();
        let preview = prepared.preview().clone();
        let sample = sample_selection();
        assert!(preview.ready, "{preview:?}");
        assert_eq!(preview.kind, ArchiveKind::ReproducibleExperiment);
        assert_eq!(preview.info, sample.info);
        assert_eq!(preview.info.vehicle, "车A");
        assert_eq!(preview.info.condition, "怠速");
        assert_eq!(preview.info.batch, "B-01");
        assert_eq!(preview.info.experiment_id, "exp-001");
        assert_eq!(preview.info.started_at_unix_ms, 1_000);
        assert_eq!(preview.info.finished_at_unix_ms, 2_000);
        assert_eq!(preview.info.software_version, "0.5.0");
        assert_eq!(
            preview.info.versions.get("daemon").map(String::as_str),
            Some("0.5.0")
        );
        assert_eq!(preview.selection_sha256, selection_sha256);
        assert_eq!(preview.entry_count, 11);
        assert!(preview.unsupported_axes.is_empty());
        assert!(preview.entries.iter().any(|entry| {
            entry.path == "scripts/helpers/init.lua" && entry.role == Role::Script
        }));
        assert!(
            preview
                .entries
                .iter()
                .any(|entry| entry.path == "cdfx/diff.json")
        );
        let preview_only = preview_experiment_archive(&root).unwrap();
        assert_eq!(preview_only.selection_sha256, preview.selection_sha256);
        assert_eq!(preview_only.source_sha256, preview.source_sha256);
        assert_eq!(preview_only.archive_sha256, preview.archive_sha256);

        let independent = temp_dir("independent");
        let destination = independent.join("published");
        let verification = prepared.publish(&destination).unwrap();
        assert!(verification.reproducible_ok(), "{verification:?}");
        drop(prepared);
        fs::remove_dir_all(root).unwrap();
        let reopened = ExperimentArchive::open(&destination).unwrap();
        assert_eq!(reopened.info, sample.info);
        assert_eq!(reopened.events.len(), 2);
        assert_eq!(reopened.events[1].time_us, 500_000);
        assert_eq!(
            reopened.file("scripts/helpers/init.lua").unwrap().bytes,
            b"return true\n"
        );
        assert_eq!(
            reopened.file("dependencies/ecu.a2l").unwrap().bytes,
            b"ASAP2\n"
        );
        assert_eq!(
            reopened.cdfx().unwrap().diff.changes.len(),
            preview.cdfx_changes
        );
        let playback = crate::recording::reopen(&destination.join("recordings/run.mf4")).unwrap();
        assert_eq!(playback.id, "rpm");
        assert_eq!(playback.unit, "rpm");
        assert_eq!(playback.points, [(0, 1000.0)]);
        fs::remove_dir_all(independent).unwrap();
    }

    #[test]
    fn rejects_traversal_missing_empty_conflicting_and_oversized_materials() {
        let root = temp_dir("invalid");
        write_sample_materials(&root);
        let base = sample_selection();

        let mut selection = base.clone();
        selection.project = "../project.toml".into();
        write_selection(&root, &selection);
        assert!(
            prepare_experiment_archive(&root)
                .unwrap_err()
                .contains("非法相对路径")
        );

        let mut selection = base.clone();
        selection.project = "missing.toml".into();
        write_selection(&root, &selection);
        assert!(
            prepare_experiment_archive(&root)
                .unwrap_err()
                .contains("missing.toml")
        );

        fs::create_dir(root.join("empty-scripts")).unwrap();
        let mut selection = base.clone();
        selection.scripts_dir = "empty-scripts".into();
        write_selection(&root, &selection);
        assert!(
            prepare_experiment_archive(&root)
                .unwrap_err()
                .contains("为空")
        );

        let mut selection = base.clone();
        selection.reports_dir = "audit".into();
        write_selection(&root, &selection);
        assert!(
            prepare_experiment_archive(&root)
                .unwrap_err()
                .contains("路径冲突")
        );

        let huge = root.join("dependencies/huge.a2l");
        fs::File::create(&huge)
            .unwrap()
            .set_len(crate::portable::MAX_TEXT_DEPENDENCY_BYTES + 1)
            .unwrap();
        write_selection(&root, &base);
        assert!(
            prepare_experiment_archive(&root)
                .unwrap_err()
                .contains("过大")
        );
        fs::remove_file(huge).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_inside_selected_directory() {
        use std::os::unix::fs::symlink;

        let root = temp_dir("symlink");
        write_sample_materials(&root);
        symlink(root.join("project.toml"), root.join("scripts/link.lua")).unwrap();
        let error = prepare_experiment_archive(&root).unwrap_err();
        assert!(error.contains("符号链接"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_missing_invalid_conflicting_and_oversized_selection_file() {
        let root = temp_dir("selection");

        let error = prepare_experiment_archive(&root).unwrap_err();
        assert!(error.contains(SELECTION_FILE), "{error}");

        write_material(&root, SELECTION_FILE, b"{");
        let error = prepare_experiment_archive(&root).unwrap_err();
        assert!(error.contains(SELECTION_FILE), "{error}");
        assert!(error.contains("无效"), "{error}");

        let mut unknown =
            serde_json::from_str::<serde_json::Value>(MATERIAL_SELECTION_EXAMPLE).unwrap();
        unknown
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), serde_json::Value::Bool(true));
        write_material(
            &root,
            SELECTION_FILE,
            &serde_json::to_vec(&unknown).unwrap(),
        );
        let error = prepare_experiment_archive(&root).unwrap_err();
        assert!(error.contains(SELECTION_FILE), "{error}");
        assert!(error.contains("无效"), "{error}");

        let mut selection = sample_selection();
        selection.project = SELECTION_FILE.into();
        write_selection(&root, &selection);
        let error = prepare_experiment_archive(&root).unwrap_err();
        assert!(error.contains(SELECTION_FILE), "{error}");
        assert!(error.contains("占用"), "{error}");

        fs::File::create(root.join(SELECTION_FILE))
            .unwrap()
            .set_len(MAX_SELECTION_BYTES + 1)
            .unwrap();
        let error = prepare_experiment_archive(&root).unwrap_err();
        assert!(error.contains("过大"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_selection_file() {
        use std::os::unix::fs::symlink;

        let root = temp_dir("selection-symlink");
        write_sample_materials(&root);
        fs::remove_file(root.join(SELECTION_FILE)).unwrap();
        write_material(
            &root,
            "actual-selection.json",
            &selection_bytes(&sample_selection()),
        );
        symlink(
            root.join("actual-selection.json"),
            root.join(SELECTION_FILE),
        )
        .unwrap();
        let error = prepare_experiment_archive(&root).unwrap_err();
        assert!(error.contains("符号链接"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_selection_symlink_swap_before_publish() {
        use std::os::unix::fs::symlink;

        let root = temp_dir("selection-swap");
        write_sample_materials(&root);
        let prepared = prepare_experiment_archive(&root).unwrap();
        write_material(
            &root,
            "other-selection.json",
            &fs::read(root.join(SELECTION_FILE)).unwrap(),
        );
        fs::remove_file(root.join(SELECTION_FILE)).unwrap();
        symlink(root.join("other-selection.json"), root.join(SELECTION_FILE)).unwrap();
        let destination = root.join("symlink-destination");
        let error = prepared.publish(&destination).unwrap_err();
        assert!(error.contains("符号链接"), "{error}");
        assert!(!destination.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn blocks_unsupported_axes_and_post_approval_changes() {
        let root = temp_dir("approval");
        write_sample_materials(&root);
        let base = sample_selection();

        let mut unsupported = base.clone();
        unsupported.axis_references = vec![AxisReference::unsupported("map", "axis_x")];
        write_selection(&root, &unsupported);
        let prepared = prepare_experiment_archive(&root).unwrap();
        assert!(!prepared.preview().ready);
        let blocked = root.join("blocked");
        assert!(prepared.publish(&blocked).unwrap_err().contains("未支持"));
        assert!(!blocked.exists());

        write_selection(&root, &base);
        let prepared = prepare_experiment_archive(&root).unwrap();
        write_material(&root, "scripts/added.lua", b"return 1\n");
        let added = root.join("added");
        assert!(prepared.publish(&added).unwrap_err().contains("审批后"));
        assert!(!added.exists());
        fs::remove_file(root.join("scripts/added.lua")).unwrap();

        write_selection(&root, &base);
        let prepared = prepare_experiment_archive(&root).unwrap();
        write_material(&root, "report/report.md", b"# ReporT\n");
        let destination = root.join("changed");
        assert!(
            prepared
                .publish(&destination)
                .unwrap_err()
                .contains("审批后")
        );
        assert!(!destination.exists());
        write_material(&root, "report/report.md", b"# Report\n");

        write_selection(&root, &base);
        let prepared = prepare_experiment_archive(&root).unwrap();
        let mut bytes = selection_bytes(&base);
        bytes.push(b'\n');
        write_material(&root, SELECTION_FILE, &bytes);
        let selection_changed = root.join("selection-changed");
        let error = prepared.publish(&selection_changed).unwrap_err();
        assert!(error.contains(SELECTION_FILE), "{error}");
        assert!(!selection_changed.exists());

        write_selection(&root, &base);
        let prepared = prepare_experiment_archive(&root).unwrap();
        let mut identity = base.clone();
        identity.info.batch = "B-02".into();
        write_selection(&root, &identity);
        let identity_changed = root.join("identity-changed");
        let error = prepared.publish(&identity_changed).unwrap_err();
        assert!(error.contains(SELECTION_FILE), "{error}");
        assert!(!identity_changed.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
