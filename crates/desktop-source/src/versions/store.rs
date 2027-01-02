use super::{Error, History, Operation, Result, Revision};
use crate::{
    package::{create_unique, parent_dir, read_limited},
    portable::sha256_hex,
};
use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::Path,
};

const MAGIC: &[u8] = b"OpenAPE-Versions-1\n";
const DIGEST_LEN: usize = 64;
pub(super) const LIMIT: u64 = 64 * 1024 * 1024;

// 文件头、空 JSON 数组和摘要。追加前保证新版本仍然能落盘。
pub(super) const EMPTY_SIZE: usize = MAGIC.len() + 2 + DIGEST_LEN;

pub(super) fn appended_size(current: usize, revision: &Revision) -> Result<usize> {
    let mut bytes = Vec::new();
    serde_json::to_writer(Limited(&mut bytes), revision).map_err(|_| Error::Limit)?;
    let total = current + bytes.len() + usize::from(revision.id != 0);
    (total <= LIMIT as usize)
        .then_some(total)
        .ok_or(Error::Limit)
}

impl History {
    /// 导出版本文件字节。摘要用于检测损坏，不提供签名认证。
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut bytes = MAGIC.to_vec();
        let mut writer = Limited(&mut bytes);
        serde_json::to_writer(&mut writer, &self.revisions).map_err(|_| Error::Limit)?;
        bytes.extend_from_slice(sha256_hex(&bytes).as_bytes());
        Ok(bytes)
    }

    /// 用于审批前后核对整个版本文件的 SHA-256，与磁盘原始字节对应。
    pub fn fingerprint(&self) -> Result<String> {
        Ok(sha256_hex(&self.encode()?))
    }

    /// 校验文件、逐版本重放，并拒绝非规范编码和不可能的历史。
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() as u64 > LIMIT {
            return Err(Error::Limit);
        }
        let split = bytes.len().checked_sub(DIGEST_LEN).ok_or(Error::Corrupt)?;
        let (body, digest) = bytes.split_at(split);
        if sha256_hex(body).as_bytes() != digest {
            return Err(Error::Corrupt);
        }
        let json = body.strip_prefix(MAGIC).ok_or(Error::Corrupt)?;
        let revisions: Vec<Revision> = serde_json::from_slice(json).map_err(|_| Error::Corrupt)?;
        if revisions.is_empty() || revisions.len() > 1024 {
            return Err(Error::Corrupt);
        }
        let mut result = Self {
            revisions: Vec::new(),
            encoded_size: EMPTY_SIZE,
        };
        for revision in revisions {
            result.replay(revision).map_err(|_| Error::Corrupt)?;
        }
        if result.encode()? != bytes {
            return Err(Error::Corrupt);
        }
        Ok(result)
    }

    fn replay(&mut self, revision: Revision) -> Result<()> {
        let Revision {
            id,
            operation,
            author,
            reason,
            snapshot,
        } = revision;
        if id != self.revisions.len() {
            return Err(Error::Corrupt);
        }
        match operation {
            Operation::Baseline if id == 0 => *self = Self::new(snapshot, &author, &reason)?,
            Operation::Baseline => return Err(Error::Corrupt),
            Operation::Branch { parent } => {
                self.branch(parent, snapshot, &author, &reason)?;
            }
            Operation::Restore { parent, target } => {
                self.restore(parent, target, &author, &reason)?;
                if self.get(id)?.snapshot != snapshot {
                    return Err(Error::Corrupt);
                }
            }
            Operation::Merge {
                base,
                left,
                right,
                decisions,
            } => {
                self.merge_reviewed(base, left, right, &decisions, &author, &reason)?;
                if self.get(id)?.snapshot != snapshot {
                    return Err(Error::Corrupt);
                }
            }
        }
        Ok(())
    }

    /// 限量读取并验证历史。
    pub fn open(path: &Path) -> Result<Self> {
        let bytes = read_limited(path, LIMIT, "标定版本").map_err(|_| Error::Storage)?;
        Self::decode(&bytes)
    }

    /// 同目录同步后原子发布。只允许追加到相同历史，拒绝覆盖损坏文件及并发分叉。
    /// 目录中保留空锁文件，进程退出即释放系统文件锁。
    pub fn save(&self, path: &Path) -> Result<()> {
        self.save_checked(path, None, 0)
    }

    // 调用者已持有发布锁。缺失文件与预检后被外部删除必须区分。
    fn read_published(path: &Path, expected: Option<&Option<String>>) -> Result<Option<Vec<u8>>> {
        match fs::symlink_metadata(path) {
            Ok(_) => {
                let published =
                    read_limited(path, LIMIT, "标定版本").map_err(|_| Error::Storage)?;
                Self::decode(&published)?;
                if let Some(hash) = expected
                    && hash.as_ref() != Some(&sha256_hex(&published))
                {
                    return Err(Error::Stale);
                }
                Ok(Some(published))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if expected.is_some_and(Option::is_some) {
                    return Err(Error::Stale);
                }
                Ok(None)
            }
            Err(_) => Err(Error::Storage),
        }
    }

    // 仅允许在本窗口最后见到的规范历史后追加，保留有符号零。
    pub(super) fn extends(&self, known: &Self) -> Result<bool> {
        let old = known.encode()?;
        Ok(self
            .encode()?
            .starts_with(&old[..old.len() - DIGEST_LEN - 1]))
    }

    pub(super) fn save_checked(
        &self,
        path: &Path,
        expected: Option<&Option<String>>,
        minimum_size: usize,
    ) -> Result<()> {
        let parent = parent_dir(path).map_err(|_| Error::Storage)?;
        let lock_path = parent.join(".openape-versions.lock");
        if path == lock_path || lock_path.is_symlink() {
            return Err(Error::Storage);
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .map_err(|_| Error::Storage)?;
        lock.try_lock().map_err(|_| Error::Stale)?;
        let published = Self::read_published(path, expected)?;
        if published.as_ref().map_or(0, Vec::len) < minimum_size {
            return Err(Error::Stale);
        }
        let bytes = self.encode()?;
        if let Some(previous) = published {
            // 经过完整重放的规范数组只能追加。浮点相等无法区分 0 与 -0。
            let end = previous
                .len()
                .checked_sub(DIGEST_LEN)
                .ok_or(Error::Corrupt)?;
            let prefix = previous[..end].strip_suffix(b"]").ok_or(Error::Corrupt)?;
            if !bytes.starts_with(prefix) {
                return Err(Error::Stale);
            }
        }
        let (tmp, mut file) = create_unique(parent, ".openape-versions", |p| {
            OpenOptions::new().write(true).create_new(true).open(p)
        })
        .map_err(|_| Error::Storage)?;
        let result = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        if result.and_then(|()| fs::rename(&tmp, path)).is_err() {
            let _ = fs::remove_file(&tmp);
            return Err(Error::Storage);
        }
        Ok(())
    }
}

struct Limited<'a>(&'a mut Vec<u8>);
impl Write for Limited<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + buf.len() + DIGEST_LEN > LIMIT as usize {
            return Err(std::io::Error::other("标定版本文件超过上限"));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::*;
    use crate::versions::Cell;

    #[test]
    fn signed_zero_cannot_rewrite_a_published_prefix() {
        let (dir, ()) = create_unique(&std::env::temp_dir(), "version-prefix", |p| {
            fs::create_dir(p)
        })
        .unwrap();
        let path = dir.join("openape.versions");
        let value = openape_proto::CalibrationValues {
            symbol: "value".into(),
            shape: vec![1],
            values: vec![0.],
        };
        let input = crate::editor::CalibrationSnapshot {
            drafts: [("value".into(), value)].into(),
            metadata: Default::default(),
            staged: vec![],
        };
        let mut snapshot = crate::versions::Snapshot::from_editor(
            &input,
            crate::versions::SourceMode::WithA2l,
            false,
        )
        .unwrap();
        let published = History::new(snapshot.clone(), "desktop", "baseline").unwrap();
        published.save(&path).unwrap();
        snapshot.items.get_mut("value").unwrap().cells[0] = Cell::Physical(-0.);
        let mut changed = History::new(snapshot, "desktop", "baseline").unwrap();
        assert_ne!(
            changed.fingerprint().unwrap(),
            published.fingerprint().unwrap()
        );
        changed.restore(0, 0, "desktop", "restore").unwrap();
        assert_eq!(changed.save(&path), Err(Error::Stale));
        assert_eq!(fs::read(&path).unwrap(), published.encode().unwrap());
        fs::remove_dir_all(dir).unwrap();
    }
}
