//! 从磁盘独立重开并交叉核验清单、校验和与实际材料。
use super::{
    ArchiveFile, AxisReference, BoxResult, CDFX_AFTER_PATH, CDFX_BEFORE_PATH, CHECKSUM_FILE,
    CdfxDiff, CdfxPair, ExperimentArchive, ExperimentEvent, MANIFEST_FILE, MAX_ARCHIVE_BYTES,
    MAX_CHECKSUM_BYTES, MAX_ENTRIES, MAX_ENTRY_BYTES, PROJECT_PATH, RecordingSummary, Role,
    Verification, VerificationIssue,
    cdfx::scan_axis_references,
    complete,
    manifest::{ManifestEntry, is_sha256, parse_checksums, parse_manifest, read_manifest_bytes},
    recording::{recording_mismatch, summarize_mf4},
    validation::{path_conflicts, validate_project, validate_role_path},
};
use crate::package::{join_relative, read_limited, validate_path_set, validate_relative_path};
use crate::portable::{DependencyKind, sha256_hex};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

impl ExperimentArchive {
    /// 从归档目录独立重开。缺件、篡改、未声明文件或无效内容会返回错误；
    /// 未支持轴引用不阻止重开，可从重开后的 `axis_references` 查看。
    pub fn open(dir: &Path) -> BoxResult<Self> {
        let (archive, verification) = read_archive(dir)?;
        if verification.integrity_ok() {
            return Ok(archive);
        }
        let mut details = Vec::new();
        for path in &verification.missing {
            details.push(format!("缺件 {path}"));
        }
        for issue in &verification.tampered {
            details.push(format!("篡改 {}：{}", issue.path, issue.detail));
        }
        for path in &verification.unexpected {
            details.push(format!("未声明文件 {path}"));
        }
        for issue in &verification.invalid {
            details.push(format!("无效 {}：{}", issue.path, issue.detail));
        }
        Err(format!("试验归档校验失败：{}", details.join("；")))
    }

    /// 校验归档目录并返回完整报告。清单本身缺失、损坏或版本不支持时返回错误。
    pub fn verify(dir: &Path) -> BoxResult<Verification> {
        read_archive(dir).map(|(_, verification)| verification)
    }
}
pub(super) fn read_archive(dir: &Path) -> Result<(ExperimentArchive, Verification), String> {
    let root_metadata = fs::symlink_metadata(dir)
        .map_err(|error| format!("无法打开试验归档 {}：{error}", dir.display()))?;
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return Err(format!("试验归档 {} 必须是真实目录", dir.display()));
    }
    let (actual_files, mut invalid) = walk_files(dir)?;
    let manifest_bytes = read_manifest_bytes(dir)?;
    let manifest = parse_manifest(&manifest_bytes)?;

    if let Err(error) = manifest.info.validate() {
        push_invalid(
            &mut invalid,
            MANIFEST_FILE,
            format!("试验信息无效：{error}"),
        );
    }
    let mut missing = BTreeSet::new();
    let mut unexpected = BTreeSet::new();
    let mut tampered: Vec<VerificationIssue> = Vec::new();
    let mut expected_paths = BTreeSet::new();
    expected_paths.insert(MANIFEST_FILE.to_owned());
    expected_paths.insert(CHECKSUM_FILE.to_owned());

    let entries_within_limit = manifest.entries.len() <= MAX_ENTRIES;
    let mut declared_total = 0u64;
    let mut declared_total_ok = true;
    let mut manifest_valid_paths = BTreeSet::new();
    let mut valid_entries: Vec<&ManifestEntry> = Vec::new();
    for entry in &manifest.entries {
        if let Err(error) = validate_relative_path(&entry.path) {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目路径 {} 无效：{error}", entry.path),
            );
            continue;
        }
        if path_conflicts(&entry.path, MANIFEST_FILE) || path_conflicts(&entry.path, CHECKSUM_FILE)
        {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目占用保留路径 {}", entry.path),
            );
            continue;
        }
        if let Err(error) = validate_role_path(entry.role, &entry.path) {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!(
                    "条目 {} 与角色 {} 不符：{error}",
                    entry.path,
                    entry.role.as_str()
                ),
            );
            continue;
        }
        if !manifest_valid_paths.insert(entry.path.clone()) {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("重复条目路径：{}", entry.path),
            );
            continue;
        }
        valid_entries.push(entry);
        expected_paths.insert(entry.path.clone());
        if entry.size == 0 || entry.size > MAX_ENTRY_BYTES {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目 {} 大小非法：{}", entry.path, entry.size),
            );
        }
        if !is_sha256(&entry.sha256) {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目 {} 的 sha256 非法", entry.path),
            );
        }
        if entry.role != Role::Dependency && entry.kind.is_some() {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目 {} 不是工程依赖，不能声明依赖类型", entry.path),
            );
        }
        if let Some(kind) = &entry.kind
            && DependencyKind::parse(kind).is_none()
        {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目 {} 的依赖类型无效：{kind}", entry.path),
            );
        }
        match declared_total.checked_add(entry.size) {
            Some(total) if total <= MAX_ARCHIVE_BYTES => declared_total = total,
            Some(total) => {
                if declared_total_ok {
                    push_invalid(
                        &mut invalid,
                        MANIFEST_FILE,
                        format!("归档声明总大小 {total} 字节超过上限 {MAX_ARCHIVE_BYTES}"),
                    );
                }
                declared_total = total;
                declared_total_ok = false;
            }
            None => {
                if declared_total_ok {
                    push_invalid(&mut invalid, MANIFEST_FILE, "归档声明总大小溢出");
                }
                declared_total_ok = false;
            }
        }
    }
    if !entries_within_limit {
        push_invalid(
            &mut invalid,
            MANIFEST_FILE,
            format!(
                "归档条目过多：{}，上限 {MAX_ENTRIES}",
                manifest.entries.len()
            ),
        );
    }
    if let Err(error) = validate_path_set(manifest_valid_paths) {
        push_invalid(&mut invalid, MANIFEST_FILE, error);
    }

    for path in &expected_paths {
        if !actual_files.contains(path) {
            missing.insert(path.clone());
        }
    }
    for path in &actual_files {
        if !expected_paths.contains(path) {
            unexpected.insert(path.clone());
        }
    }

    let checksum_map = if actual_files.contains(CHECKSUM_FILE) {
        match read_limited(&dir.join(CHECKSUM_FILE), MAX_CHECKSUM_BYTES, "校验清单") {
            Ok(bytes) => match parse_checksums(&bytes) {
                Ok(map) => {
                    let checksum_expected: BTreeSet<String> = expected_paths
                        .iter()
                        .filter(|path| path.as_str() != CHECKSUM_FILE)
                        .cloned()
                        .collect();
                    for path in &checksum_expected {
                        if !map.contains_key(path) {
                            push_invalid(
                                &mut invalid,
                                CHECKSUM_FILE,
                                format!("缺少对 {path} 的校验值"),
                            );
                        }
                    }
                    for path in map.keys() {
                        if !checksum_expected.contains(path) {
                            push_invalid(
                                &mut invalid,
                                CHECKSUM_FILE,
                                format!("列出未声明路径 {path}"),
                            );
                        }
                    }
                    Some(map)
                }
                Err(error) => {
                    push_invalid(&mut invalid, CHECKSUM_FILE, error);
                    None
                }
            },
            Err(error) => {
                push_invalid(&mut invalid, CHECKSUM_FILE, error);
                None
            }
        }
    } else {
        None
    };

    if let Some(map) = &checksum_map
        && let Some(listed) = map.get(MANIFEST_FILE)
    {
        let actual = sha256_hex(&manifest_bytes);
        if listed != &actual {
            push_tampered(
                &mut tampered,
                MANIFEST_FILE,
                format!("SHA-256 不符：校验清单 {listed}，实测 {actual}"),
            );
        }
    }

    let mut verified_bytes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for entry in &valid_entries {
        if !entries_within_limit || !declared_total_ok {
            continue;
        }
        if !actual_files.contains(&entry.path) {
            continue;
        }
        let file_path = join_relative(dir, &entry.path);
        let bytes = match read_limited(
            &file_path,
            MAX_ENTRY_BYTES,
            &format!("归档文件 {}", entry.path),
        ) {
            Ok(bytes) => bytes,
            Err(error) => {
                push_invalid(&mut invalid, &entry.path, error);
                continue;
            }
        };
        let actual_sha = sha256_hex(&bytes);
        let actual_size = bytes.len() as u64;
        let manifest_match = actual_size == entry.size && actual_sha == entry.sha256;
        let checksum_listed = checksum_map.as_ref().and_then(|map| map.get(&entry.path));
        let checksum_match = checksum_listed.is_none_or(|listed| listed == &actual_sha);
        if actual_size != entry.size {
            push_tampered(
                &mut tampered,
                &entry.path,
                format!("大小不符：清单 {}，实测 {actual_size}", entry.size),
            );
        } else if actual_sha != entry.sha256 {
            push_tampered(
                &mut tampered,
                &entry.path,
                format!("SHA-256 不符：清单 {}，实测 {actual_sha}", entry.sha256),
            );
        }
        if let Some(listed) = checksum_listed
            && listed != &actual_sha
        {
            if actual_sha == entry.sha256 {
                push_tampered(
                    &mut tampered,
                    CHECKSUM_FILE,
                    format!(
                        "{} 的校验值与实际不符：清单 {listed}，实测 {actual_sha}",
                        entry.path
                    ),
                );
            } else if !tampered.iter().any(|issue| issue.path == entry.path) {
                push_tampered(
                    &mut tampered,
                    &entry.path,
                    format!("SHA-256 不符：清单 {listed}，实测 {actual_sha}"),
                );
            }
        }
        if manifest_match && checksum_match {
            verified_bytes.insert(entry.path.clone(), bytes);
        }
    }

    let mut events = Vec::new();
    let events_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::Events)
        .collect();
    if events_entries.len() != 1 {
        push_invalid(
            &mut invalid,
            MANIFEST_FILE,
            format!("事件条目数量应为 1，实测 {}", events_entries.len()),
        );
    } else if let Some(bytes) = verified_bytes.get(&events_entries[0].path) {
        match serde_json::from_slice::<Vec<ExperimentEvent>>(bytes) {
            Ok(parsed) => {
                if parsed.len() as u64 != manifest.event_count {
                    push_invalid(
                        &mut invalid,
                        MANIFEST_FILE,
                        format!(
                            "event_count {} 与事件文件 {} 不符",
                            manifest.event_count,
                            parsed.len()
                        ),
                    );
                }
                for event in &parsed {
                    if let Err(error) = event.validate() {
                        push_invalid(&mut invalid, &events_entries[0].path, error);
                    }
                }
                if parsed
                    .windows(2)
                    .any(|pair| pair[0].time_us > pair[1].time_us)
                {
                    push_invalid(&mut invalid, &events_entries[0].path, "事件时间倒退");
                }
                events = parsed;
            }
            Err(error) => push_invalid(
                &mut invalid,
                &events_entries[0].path,
                format!("事件 JSON 无效：{error}"),
            ),
        }
    }

    let before_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::CdfxBefore)
        .collect();
    let after_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::CdfxAfter)
        .collect();
    let diff_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::CdfxDiff)
        .collect();
    let mut cdfx = None;
    let mut cdfx_changes = 0usize;
    let mut scanned_axis_refs = Vec::new();
    if !before_entries.is_empty() || !after_entries.is_empty() || !diff_entries.is_empty() {
        if before_entries.len() != 1 || after_entries.len() != 1 || diff_entries.len() != 1 {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!(
                    "CDFX 条目不完整或重复：before {}，after {}，diff {}",
                    before_entries.len(),
                    after_entries.len(),
                    diff_entries.len()
                ),
            );
        }
        let before = before_entries
            .first()
            .and_then(|entry| verified_bytes.get(&entry.path));
        let after = after_entries
            .first()
            .and_then(|entry| verified_bytes.get(&entry.path));
        let diff_bytes = diff_entries
            .first()
            .and_then(|entry| verified_bytes.get(&entry.path));
        if let (Some(before), Some(after)) = (before, after) {
            for (path, bytes) in [(CDFX_BEFORE_PATH, before), (CDFX_AFTER_PATH, after)] {
                match scan_axis_references(bytes) {
                    Ok(found) => scanned_axis_refs.extend(found),
                    Err(error) => push_invalid(&mut invalid, path, error),
                }
            }
        }
        if let (Some(before), Some(after), Some(diff_bytes)) = (before, after, diff_bytes) {
            match serde_json::from_slice::<CdfxDiff>(diff_bytes) {
                Ok(stored) => {
                    let computed = CdfxDiff::compute(before, after);
                    cdfx_changes = computed.changes.len();
                    if stored != computed {
                        push_tampered(
                            &mut tampered,
                            &diff_entries[0].path,
                            "差异与前后 CDFX 重新计算不一致",
                        );
                    } else {
                        cdfx = Some(CdfxPair {
                            before: before.clone(),
                            after: after.clone(),
                            diff: computed,
                        });
                    }
                }
                Err(error) => push_invalid(
                    &mut invalid,
                    &diff_entries[0].path,
                    format!("CDFX 差异 JSON 无效：{error}"),
                ),
            }
        }
    }

    let mut recordings = Vec::new();
    let mut recording_manifest: BTreeMap<&str, &RecordingSummary> = BTreeMap::new();
    for summary in &manifest.recordings {
        if let Err(error) = validate_relative_path(&summary.path)
            .map_err(String::from)
            .and_then(|()| validate_role_path(Role::Recording, &summary.path))
        {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("录制摘要路径 {} 无效：{error}", summary.path),
            );
            continue;
        }
        if recording_manifest
            .insert(summary.path.as_str(), summary)
            .is_some()
        {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("重复录制摘要：{}", summary.path),
            );
        }
    }
    let recording_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::Recording)
        .collect();
    for entry in &recording_entries {
        if !verified_bytes.contains_key(&entry.path) {
            continue;
        }
        let file_path = join_relative(dir, &entry.path);
        match summarize_mf4(&file_path, &entry.path, manifest.kind) {
            Ok(summary) => match recording_manifest.get(entry.path.as_str()) {
                Some(expected) if **expected == summary => recordings.push(summary),
                Some(expected) => push_tampered(
                    &mut tampered,
                    &entry.path,
                    recording_mismatch(expected, &summary),
                ),
                None => push_invalid(
                    &mut invalid,
                    MANIFEST_FILE,
                    format!("缺少录制摘要：{}", entry.path),
                ),
            },
            Err(error) => {
                push_tampered(&mut tampered, &entry.path, format!("MF4 无法重开：{error}"))
            }
        }
    }
    for path in recording_manifest.keys() {
        if !recording_entries.iter().any(|entry| entry.path == *path) {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("录制摘要 {path} 无对应文件条目"),
            );
        }
    }

    let project_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::Project)
        .collect();
    if project_entries.len() > 1 {
        push_invalid(&mut invalid, MANIFEST_FILE, "工程配置条目多于 1 个");
    }
    if let Some(entry) = project_entries.first() {
        if entry.path != PROJECT_PATH {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("工程配置路径应为 {PROJECT_PATH}，实测 {}", entry.path),
            );
        }
        if let Some(config_bytes) = verified_bytes.get(&entry.path) {
            match std::str::from_utf8(config_bytes) {
                Ok(config) => {
                    let dependency_entries: Vec<&ManifestEntry> = valid_entries
                        .iter()
                        .copied()
                        .filter(|entry| entry.role == Role::Dependency)
                        .collect();
                    let dependency_issue = dependency_entries.iter().any(|dependency| {
                        missing.contains(&dependency.path)
                            || tampered.iter().any(|issue| issue.path == dependency.path)
                    });
                    if !dependency_issue {
                        let mut dependencies = Vec::new();
                        let mut deps_valid = true;
                        for dependency in &dependency_entries {
                            let Some(bytes) = verified_bytes.get(&dependency.path) else {
                                deps_valid = false;
                                break;
                            };
                            let kind = dependency.kind.as_deref().and_then(DependencyKind::parse);
                            let Some(kind) = kind else {
                                push_invalid(
                                    &mut invalid,
                                    &dependency.path,
                                    "工程依赖缺少有效类型",
                                );
                                deps_valid = false;
                                continue;
                            };
                            dependencies.push((
                                dependency.path.as_str(),
                                Some(kind),
                                bytes.as_slice(),
                            ));
                        }
                        if deps_valid
                            && let Err(error) = validate_project(config, dependencies.into_iter())
                        {
                            push_invalid(&mut invalid, &entry.path, error);
                        }
                    }
                }
                Err(_) => push_invalid(&mut invalid, &entry.path, "工程配置不是有效 UTF-8"),
            }
        }
    }

    let mut axes: BTreeMap<(String, String), bool> = BTreeMap::new();
    for reference in manifest
        .axis_references
        .iter()
        .chain(scanned_axis_refs.iter())
    {
        if let Err(error) = reference.validate() {
            push_invalid(&mut invalid, MANIFEST_FILE, error);
            continue;
        }
        axes.entry((reference.owner.clone(), reference.reference.clone()))
            .and_modify(|supported| *supported = *supported && reference.supported)
            .or_insert(reference.supported);
    }
    let axis_references: Vec<AxisReference> = axes
        .iter()
        .map(|((owner, reference), supported)| AxisReference {
            owner: owner.clone(),
            reference: reference.clone(),
            supported: *supported,
        })
        .collect();
    let unsupported_axes = axis_references
        .iter()
        .filter(|reference| !reference.supported)
        .cloned()
        .collect();

    let mut files = Vec::new();
    for entry in valid_entries.iter().copied() {
        if matches!(
            entry.role,
            Role::Recording
                | Role::Dependency
                | Role::Project
                | Role::Script
                | Role::Audit
                | Role::Report
        ) && let Some(bytes) = verified_bytes.get(&entry.path)
        {
            files.push(ArchiveFile {
                path: entry.path.clone(),
                role: entry.role,
                bytes: bytes.clone(),
                kind: entry.kind.as_deref().and_then(DependencyKind::parse),
            });
        }
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    let archive = ExperimentArchive {
        info: manifest.info,
        events,
        axis_references,
        redacted: manifest.redacted,
        files,
        cdfx,
        kind: manifest.kind,
    };
    for issue in complete::completeness_issues(&archive) {
        push_invalid(&mut invalid, &issue.path, issue.detail);
    }

    tampered.sort_by(|left, right| left.path.cmp(&right.path));
    invalid.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.detail.cmp(&right.detail))
    });
    invalid.dedup();

    let verification = Verification {
        schema_version: manifest.schema_version,
        kind: archive.kind,
        redacted: archive.redacted,
        info: archive.info.clone(),
        recordings,
        events: archive.events.len() as u64,
        cdfx_changes,
        missing: missing.into_iter().collect(),
        tampered,
        unexpected: unexpected.into_iter().collect(),
        invalid,
        unsupported_axes,
    };
    Ok((archive, verification))
}

pub(super) fn walk_files(dir: &Path) -> Result<(BTreeSet<String>, Vec<VerificationIssue>), String> {
    let mut files = BTreeSet::new();
    let mut invalid = Vec::new();
    walk_dir(dir, "", &mut files, &mut invalid)?;
    Ok((files, invalid))
}

fn walk_dir(
    dir: &Path,
    prefix: &str,
    files: &mut BTreeSet<String>,
    invalid: &mut Vec<VerificationIssue>,
) -> BoxResult<()> {
    let entries = fs::read_dir(dir)
        .map_err(|error| format!("无法读取归档目录 {}：{error}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("无法读取归档目录项：{error}"))?;
        let name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(raw) => {
                let display = raw.to_string_lossy().into_owned();
                let relative = if prefix.is_empty() {
                    display
                } else {
                    format!("{prefix}/{display}")
                };
                push_invalid(invalid, &relative, "归档内存在非 UTF-8 文件名");
                continue;
            }
        };
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let file_type = entry
            .file_type()
            .map_err(|error| format!("无法读取 {} 类型：{error}", entry.path().display()))?;
        if file_type.is_symlink() {
            push_invalid(invalid, &relative, "归档内不允许符号链接");
            continue;
        }
        if file_type.is_dir() {
            walk_dir(&entry.path(), &relative, files, invalid)?;
            continue;
        }
        if !file_type.is_file() {
            push_invalid(invalid, &relative, "归档内包含不支持的条目类型");
            continue;
        }
        if let Err(error) = validate_relative_path(&relative) {
            push_invalid(invalid, &relative, format!("归档内路径无效：{error}"));
            continue;
        }
        files.insert(relative);
    }
    Ok(())
}

fn push_tampered(issues: &mut Vec<VerificationIssue>, path: &str, detail: impl Into<String>) {
    if !issues.iter().any(|issue| issue.path == path) {
        issues.push(VerificationIssue {
            path: path.to_owned(),
            detail: detail.into(),
        });
    }
}

fn push_invalid(issues: &mut Vec<VerificationIssue>, path: &str, detail: impl Into<String>) {
    let issue = VerificationIssue {
        path: path.to_owned(),
        detail: detail.into(),
    };
    if !issues.contains(&issue) {
        issues.push(issue);
    }
}
