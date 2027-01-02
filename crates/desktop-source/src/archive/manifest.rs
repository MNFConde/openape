//! 归档清单的序列化、版本兼容与 SHA256SUMS 编解码。
use super::{
    ArchiveKind, AxisReference, BoxResult, CHECKSUM_FILE, ExperimentArchive, ExperimentInfo,
    LEGACY_SCHEMA_VERSION, MANIFEST_FILE, MAX_MANIFEST_BYTES, RecordingSummary, Role,
    SCHEMA_VERSION, validation::check_manifest_size,
};
use crate::package::{read_limited, validate_relative_path};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, fmt::Write as _, fs, path::Path};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub(super) schema_version: u32,
    #[serde(default)]
    pub(super) kind: ArchiveKind,
    pub(super) redacted: bool,
    pub(super) info: ExperimentInfo,
    pub(super) event_count: u64,
    pub(super) axis_references: Vec<AxisReference>,
    pub(super) recordings: Vec<RecordingSummary>,
    pub(super) entries: Vec<ManifestEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManifestEntry {
    pub(super) path: String,
    pub(super) role: Role,
    pub(super) size: u64,
    pub(super) sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) kind: Option<String>,
}

impl ExperimentArchive {
    pub(super) fn encode_manifest(
        &self,
        mut entries: Vec<ManifestEntry>,
        mut recordings: Vec<RecordingSummary>,
    ) -> BoxResult<Vec<u8>> {
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        recordings.sort_by(|left, right| left.path.cmp(&right.path));
        let manifest = Manifest {
            schema_version: SCHEMA_VERSION,
            kind: self.kind,
            redacted: self.redacted,
            info: self.info.clone(),
            event_count: self.events.len() as u64,
            axis_references: self.merged_axis_references()?,
            recordings,
            entries,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|error| format!("清单序列化失败：{error}"))?;
        check_manifest_size(&manifest_bytes)?;
        Ok(manifest_bytes)
    }
}

pub(super) fn read_manifest_bytes(dir: &Path) -> BoxResult<Vec<u8>> {
    let path = dir.join(MANIFEST_FILE);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(format!("{} 必须是普通文件", path.display()));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("缺少 {MANIFEST_FILE}：{}", path.display()));
        }
        Err(error) => {
            return Err(format!("无法读取 {}：{error}", path.display()));
        }
    }
    read_limited(&path, MAX_MANIFEST_BYTES, "归档清单").map_err(String::from)
}

pub(super) fn parse_manifest(bytes: &[u8]) -> Result<Manifest, String> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("{MANIFEST_FILE} JSON 无效：{error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| format!("{MANIFEST_FILE} 必须是 JSON 对象"))?;
    let version = object
        .get("schema_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{MANIFEST_FILE} 缺少有效的 schema_version"))?;
    if version > u64::from(SCHEMA_VERSION) {
        return Err(format!(
            "试验归档版本 {version} 高于当前支持版本 {SCHEMA_VERSION}，请升级软件"
        ));
    }
    if version != u64::from(LEGACY_SCHEMA_VERSION) && version != u64::from(SCHEMA_VERSION) {
        return Err(format!(
            "不支持的试验归档版本 {version}；当前支持 {LEGACY_SCHEMA_VERSION} 至 {SCHEMA_VERSION}"
        ));
    }
    if version == u64::from(LEGACY_SCHEMA_VERSION) && object.contains_key("kind") {
        return Err(format!("{MANIFEST_FILE} 版本 1 清单不能包含 kind"));
    }
    if version == u64::from(SCHEMA_VERSION) && !object.contains_key("kind") {
        return Err(format!("{MANIFEST_FILE} 缺少有效的 kind"));
    }
    serde_json::from_value(value).map_err(|error| format!("{MANIFEST_FILE} 无效：{error}"))
}

pub(super) fn parse_checksums(bytes: &[u8]) -> BoxResult<BTreeMap<String, String>> {
    let text = std::str::from_utf8(bytes).map_err(|_| "SHA256SUMS 不是有效 UTF-8".to_owned())?;
    let mut map = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let (sha, path) = line
            .split_once("  ")
            .ok_or_else(|| format!("SHA256SUMS 第 {} 行缺少双空格分隔", index + 1))?;
        if !is_sha256(sha) {
            return Err(format!("SHA256SUMS 第 {} 行摘要非法", index + 1));
        }
        if path == CHECKSUM_FILE {
            return Err("SHA256SUMS 不能列出自身".into());
        }
        validate_relative_path(path)
            .map_err(|error| format!("SHA256SUMS 第 {} 行路径无效：{error}", index + 1))?;
        if map
            .insert(path.to_owned(), sha.to_ascii_lowercase())
            .is_some()
        {
            return Err(format!("SHA256SUMS 重复路径：{path}"));
        }
    }
    if map.is_empty() {
        return Err("SHA256SUMS 为空".into());
    }
    Ok(map)
}

pub(super) fn format_checksums(checksums: &BTreeMap<String, String>) -> Vec<u8> {
    let mut text = String::new();
    for (path, sha) in checksums {
        let _ = writeln!(&mut text, "{sha}  {path}");
    }
    text.into_bytes()
}

pub(super) fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}
