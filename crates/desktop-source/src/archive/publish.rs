//! 组装预览与发布共享的载荷，在临时目录写入并原子发布。
use super::{
    BoxResult, CDFX_AFTER_PATH, CDFX_BEFORE_PATH, CDFX_DIFF_PATH, CHECKSUM_FILE, EVENTS_PATH,
    ExperimentArchive, MANIFEST_FILE, MAX_ARCHIVE_BYTES, MAX_ENTRIES, Redaction, Role,
    manifest::{ManifestEntry, format_checksums},
    recording::summarize_mf4,
    validation::check_checksum_size,
};
use crate::package::{Destination, create_unique, join_relative, parent_dir, write_new};
use crate::portable::{DependencyKind, sha256_hex};
use std::{borrow::Cow, collections::BTreeMap, fs, path::Path};

impl ExperimentArchive {
    /// 原子导出到不存在或为空的目录。
    pub fn export(&self, destination: &Path) -> BoxResult<()> {
        self.validate()?;
        let parent = parent_dir(destination)?;
        let output = Destination::Archive.prepare(destination)?;
        let (staging, ()) = create_unique(parent, ".openape-archive", |path| fs::create_dir(path))?;
        let result = (|| {
            let payloads = self.build_payloads()?;
            let mut entries = Vec::with_capacity(payloads.len());
            let mut checksums = BTreeMap::new();
            let mut recordings = Vec::new();
            for payload in &payloads {
                let target = join_relative(&staging, &payload.path);
                if let Some(dir) = target.parent() {
                    fs::create_dir_all(dir)
                        .map_err(|error| format!("创建归档目录 {} 失败：{error}", dir.display()))?;
                }
                write_new(&target, &payload.bytes)?;
                if payload.role == Role::Recording {
                    recordings.push(summarize_mf4(&target, &payload.path, self.kind)?);
                }
                let sha256 = sha256_hex(&payload.bytes);
                checksums.insert(payload.path.clone(), sha256.clone());
                entries.push(ManifestEntry {
                    path: payload.path.clone(),
                    role: payload.role,
                    size: payload.bytes.len() as u64,
                    sha256,
                    kind: payload.kind.map(|kind| kind.as_str().to_owned()),
                });
            }
            let manifest_bytes = self.encode_manifest(entries, recordings)?;
            write_new(&staging.join(MANIFEST_FILE), &manifest_bytes)?;
            checksums.insert(MANIFEST_FILE.to_owned(), sha256_hex(&manifest_bytes));
            let checksum_text = format_checksums(&checksums);
            check_checksum_size(&checksum_text)?;
            let total = payloads
                .iter()
                .try_fold(0u64, |sum, payload| {
                    sum.checked_add(payload.bytes.len() as u64)
                })
                .and_then(|sum| sum.checked_add(manifest_bytes.len() as u64))
                .and_then(|sum| sum.checked_add(checksum_text.len() as u64))
                .ok_or("归档大小溢出")?;
            if total > MAX_ARCHIVE_BYTES {
                return Err(format!(
                    "归档总大小 {total} 字节超过上限 {MAX_ARCHIVE_BYTES}"
                ));
            }
            write_new(&staging.join(CHECKSUM_FILE), &checksum_text)?;
            output.publish(&staging).map_err(String::from)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    }

    /// 脱敏并原子导出；报告格式无法保证完整脱敏时返回错误，不创建目标目录。
    pub fn export_redacted(&self, destination: &Path, policy: &Redaction) -> BoxResult<()> {
        self.redacted(policy)?.export(destination)
    }

    pub(super) fn build_payloads(&self) -> BoxResult<Vec<Payload<'_>>> {
        let mut payloads = Vec::with_capacity(self.files.len() + 4);
        for file in &self.files {
            payloads.push(Payload {
                path: file.path.clone(),
                role: file.role,
                bytes: Cow::Borrowed(&file.bytes),
                kind: file.kind,
            });
        }
        let events = serde_json::to_vec_pretty(&self.events)
            .map_err(|error| format!("事件序列化失败：{error}"))?;
        payloads.push(Payload {
            path: EVENTS_PATH.to_owned(),
            role: Role::Events,
            bytes: Cow::Owned(events),
            kind: None,
        });
        if let Some(cdfx) = &self.cdfx {
            let diff = serde_json::to_vec_pretty(&cdfx.diff)
                .map_err(|error| format!("CDFX 差异序列化失败：{error}"))?;
            payloads.push(Payload {
                path: CDFX_BEFORE_PATH.to_owned(),
                role: Role::CdfxBefore,
                bytes: Cow::Borrowed(&cdfx.before),
                kind: None,
            });
            payloads.push(Payload {
                path: CDFX_AFTER_PATH.to_owned(),
                role: Role::CdfxAfter,
                bytes: Cow::Borrowed(&cdfx.after),
                kind: None,
            });
            payloads.push(Payload {
                path: CDFX_DIFF_PATH.to_owned(),
                role: Role::CdfxDiff,
                bytes: Cow::Owned(diff),
                kind: None,
            });
        }
        payloads.sort_by(|left, right| left.path.cmp(&right.path));
        if payloads.len() > MAX_ENTRIES {
            return Err(format!(
                "归档条目过多：{}，上限 {MAX_ENTRIES}",
                payloads.len()
            ));
        }
        Ok(payloads)
    }
}
pub(super) struct Payload<'a> {
    pub(super) path: String,
    pub(super) role: Role,
    pub(super) bytes: Cow<'a, [u8]>,
    kind: Option<DependencyKind>,
}
