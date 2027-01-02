//! 归档写入前的内容、路径、角色、容量和工程依赖约束。
use super::{
    ArchiveFile, BoxResult, CDFX_AFTER_PATH, CDFX_BEFORE_PATH, CDFX_DIFF_PATH, CHECKSUM_FILE,
    CdfxDiff, EVENTS_PATH, ExperimentArchive, MANIFEST_FILE, MAX_ARCHIVE_BYTES, MAX_CHECKSUM_BYTES,
    MAX_ENTRY_BYTES, MAX_MANIFEST_BYTES, PROJECT_PATH, Role, complete,
};
use crate::package::{validate_path_set, validate_relative_path};
use crate::portable::{DependencyKind, PortableFile, PortableProject, dependency_config};

impl ExperimentArchive {
    pub(super) fn check_new_file(
        &self,
        role: Role,
        path: &str,
        bytes: &[u8],
        kind: Option<DependencyKind>,
        pending: &[String],
    ) -> BoxResult<()> {
        validate_payload(role, path, bytes, kind)?;
        for internal in [
            MANIFEST_FILE,
            CHECKSUM_FILE,
            EVENTS_PATH,
            CDFX_BEFORE_PATH,
            CDFX_AFTER_PATH,
            CDFX_DIFF_PATH,
        ] {
            if path_conflicts(path, internal) {
                return Err(format!("路径 {path} 与归档保留路径冲突"));
            }
        }
        if path.starts_with("events/") || path.starts_with("cdfx/") {
            return Err(format!("路径 {path} 使用保留目录"));
        }
        if self
            .files
            .iter()
            .any(|file| path_conflicts(path, &file.path))
            || pending
                .iter()
                .any(|existing| path_conflicts(path, existing))
        {
            return Err(format!("归档路径冲突或重复：{path}"));
        }
        Ok(())
    }

    pub(super) fn validate(&self) -> BoxResult<()> {
        self.info.validate()?;
        for event in &self.events {
            event.validate()?;
        }
        if self
            .events
            .windows(2)
            .any(|pair| pair[0].time_us > pair[1].time_us)
        {
            return Err("事件时间倒退".into());
        }
        for reference in &self.axis_references {
            reference.validate()?;
        }
        let mut paths = vec![EVENTS_PATH];
        if let Some(cdfx) = &self.cdfx {
            if cdfx.before.is_empty() || cdfx.after.is_empty() {
                return Err("前后 CDFX 不能为空".into());
            }
            check_entry_size("CDFX 前文件", &cdfx.before)?;
            check_entry_size("CDFX 后文件", &cdfx.after)?;
            if CdfxDiff::compute(&cdfx.before, &cdfx.after) != cdfx.diff {
                return Err("CDFX 差异与前后文件不一致".into());
            }
            paths.extend([CDFX_BEFORE_PATH, CDFX_AFTER_PATH, CDFX_DIFF_PATH]);
        }
        let mut total = 0u64;
        for file in &self.files {
            if !matches!(
                file.role,
                Role::Recording
                    | Role::Dependency
                    | Role::Project
                    | Role::Script
                    | Role::Audit
                    | Role::Report
            ) {
                return Err(format!("载荷文件 {} 的角色非法", file.path));
            }
            validate_payload(file.role, &file.path, &file.bytes, file.kind)?;
            total = total
                .checked_add(file.bytes.len() as u64)
                .ok_or("归档大小溢出")?;
            paths.push(file.path.as_str());
        }
        if total > MAX_ARCHIVE_BYTES {
            return Err(format!(
                "归档载荷总大小 {total} 字节超过上限 {MAX_ARCHIVE_BYTES}"
            ));
        }
        validate_path_set(paths)?;
        self.validate_project()?;
        complete::ensure_complete(self)?;
        Ok(())
    }

    fn validate_project(&self) -> BoxResult<()> {
        let projects: Vec<&ArchiveFile> = self
            .files
            .iter()
            .filter(|file| file.role == Role::Project)
            .collect();
        if projects.is_empty() {
            return Ok(());
        }
        if projects.len() > 1 {
            return Err("工程配置条目多于 1 个".into());
        }
        let config = std::str::from_utf8(&projects[0].bytes)
            .map_err(|_| "工程配置不是有效 UTF-8 文本".to_owned())?;
        let dependencies = self
            .files
            .iter()
            .filter(|file| file.role == Role::Dependency)
            .map(|file| (file.path.as_str(), file.kind, file.bytes.as_slice()));
        validate_project(config, dependencies)
    }
}
pub(super) fn validate_project<'a>(
    config: &str,
    dependencies: impl Iterator<Item = (&'a str, Option<DependencyKind>, &'a [u8])>,
) -> BoxResult<()> {
    let mut files = Vec::new();
    for (path, kind, bytes) in dependencies {
        let kind = kind.ok_or_else(|| format!("工程依赖 {path} 缺少有效类型"))?;
        files.push(PortableFile::new(path.to_owned(), kind, bytes.to_vec()));
    }
    let project = PortableProject::new(config.to_owned(), files)
        .map_err(|error| format!("工程配置无效：{error}"))?;
    dependency_config(&project, None).map_err(|error| format!("工程依赖引用无效：{error}"))?;
    Ok(())
}

pub(super) fn namespaced_path(prefix: &str, name: &str) -> BoxResult<String> {
    if name.trim().is_empty() {
        return Err("归档文件名不能为空".into());
    }
    let path = if name.starts_with(&format!("{prefix}/")) {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    };
    validate_relative_path(&path)?;
    Ok(path)
}

pub(super) fn dependency_kind_from_path(path: &str) -> Option<DependencyKind> {
    let extension = path.rsplit('.').next()?.to_ascii_lowercase();
    match extension.as_str() {
        "a2l" => Some(DependencyKind::A2l),
        "dbc" => Some(DependencyKind::Dbc),
        "elf" => Some(DependencyKind::Elf),
        _ => None,
    }
}

pub(super) fn check_entry_size(label: &str, bytes: &[u8]) -> BoxResult<()> {
    if bytes.is_empty() {
        return Err(format!("{label} 为空"));
    }
    if bytes.len() as u64 > MAX_ENTRY_BYTES {
        return Err(format!(
            "{label} 过大：{} 字节，上限 {MAX_ENTRY_BYTES}",
            bytes.len()
        ));
    }
    Ok(())
}

pub(super) fn check_manifest_size(bytes: &[u8]) -> BoxResult<()> {
    check_metadata_size("归档清单", bytes, MAX_MANIFEST_BYTES)
}

pub(super) fn check_checksum_size(bytes: &[u8]) -> BoxResult<()> {
    check_metadata_size("校验清单", bytes, MAX_CHECKSUM_BYTES)
}

fn check_metadata_size(label: &str, bytes: &[u8], limit: u64) -> BoxResult<()> {
    if bytes.len() as u64 > limit {
        return Err(format!("{label}过大：{} 字节，上限 {limit}", bytes.len()));
    }
    Ok(())
}

pub(super) fn path_conflicts(left: &str, right: &str) -> bool {
    let left = left.to_ascii_lowercase();
    let right = right.to_ascii_lowercase();
    left == right
        || left
            .strip_prefix(&right)
            .is_some_and(|rest| rest.starts_with('/'))
        || right
            .strip_prefix(&left)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(super) fn validate_role_path(role: Role, path: &str) -> BoxResult<()> {
    match role {
        Role::Project if path == PROJECT_PATH => {}
        Role::Project => {
            return Err(format!("工程配置路径必须为 {PROJECT_PATH}，实测 {path}"));
        }
        Role::Events if path == EVENTS_PATH => {}
        Role::Events => {
            return Err(format!("事件文件路径必须为 {EVENTS_PATH}，实测 {path}"));
        }
        Role::CdfxBefore if path == CDFX_BEFORE_PATH => {}
        Role::CdfxBefore => {
            return Err(format!(
                "CDFX 前文件路径必须为 {CDFX_BEFORE_PATH}，实测 {path}"
            ));
        }
        Role::CdfxAfter if path == CDFX_AFTER_PATH => {}
        Role::CdfxAfter => {
            return Err(format!(
                "CDFX 后文件路径必须为 {CDFX_AFTER_PATH}，实测 {path}"
            ));
        }
        Role::CdfxDiff if path == CDFX_DIFF_PATH => {}
        Role::CdfxDiff => {
            return Err(format!("CDFX 差异路径必须为 {CDFX_DIFF_PATH}，实测 {path}"));
        }
        Role::Recording => require_role_dir("录制", path, "recordings")?,
        Role::Script => require_role_dir("脚本", path, "scripts")?,
        Role::Audit => require_role_dir("审计", path, "audit")?,
        Role::Report => require_role_dir("报告", path, "report")?,
        Role::Dependency => {
            if path.eq_ignore_ascii_case(PROJECT_PATH) {
                return Err(format!("路径 {PROJECT_PATH} 仅用于工程配置"));
            }
            if let Some(root) = path.split('/').next()
                && ["events", "cdfx", "recordings", "scripts", "audit", "report"]
                    .iter()
                    .any(|reserved| root.eq_ignore_ascii_case(reserved))
            {
                return Err(format!("工程依赖路径 {path} 使用了归档保留目录"));
            }
        }
    }
    Ok(())
}

fn require_role_dir(label: &str, path: &str, directory: &str) -> BoxResult<()> {
    if path
        .strip_prefix(directory)
        .is_some_and(|rest| rest.starts_with('/'))
    {
        Ok(())
    } else {
        Err(format!("{label}路径必须位于 {directory}/ 下：{path}"))
    }
}

fn validate_role_kind(role: Role, kind: Option<DependencyKind>) -> BoxResult<()> {
    if role != Role::Dependency && kind.is_some() {
        return Err(format!("角色 {} 不能携带工程依赖类型", role.as_str()));
    }
    Ok(())
}

fn validate_payload(
    role: Role,
    path: &str,
    bytes: &[u8],
    kind: Option<DependencyKind>,
) -> BoxResult<()> {
    validate_relative_path(path)?;
    validate_role_path(role, path)?;
    validate_role_kind(role, kind)?;
    check_entry_size(path, bytes)
}
