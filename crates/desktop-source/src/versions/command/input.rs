use super::{Failure, Result};
use crate::{
    editor::CalibrationSnapshot,
    package::read_limited,
    portable::sha256_hex,
    versions::{Error, SourceMode, store::LIMIT},
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

pub(super) fn digest(data: &impl std::fmt::Debug) -> String {
    sha256_hex(format!("{data:?}").as_bytes())
}

/// 单次执行依赖。自由文本只参与散列，不进入版本历史和 MCP 回执。
pub struct Inputs {
    pub(super) editor: CalibrationSnapshot,
    pub(super) mode: SourceMode,
    context: String,
    file: Option<PathBuf>,
    pub(super) file_hash: Option<String>,
}

impl Inputs {
    /// 收集主通道本机依赖。epoch 应包含连接、工程及工作台代次，fields 为编辑器输入。
    pub fn capture(
        editor: CalibrationSnapshot,
        mode: SourceMode,
        folder: &str,
        epoch: &str,
        fields: &[&str],
    ) -> Result<Self> {
        let file = local_file(folder)?;
        let file_hash = file.as_deref().map(file_digest).transpose()?.flatten();
        let drafts: BTreeMap<_, _> = editor.drafts.iter().collect();
        let metadata: BTreeMap<_, _> = editor.metadata.iter().collect();
        let context = digest(&(
            mode,
            folder,
            &file,
            epoch,
            fields,
            drafts,
            metadata,
            &editor.staged,
        ));
        Ok(Self {
            editor,
            mode,
            file,
            file_hash,
            context,
        })
    }

    pub(super) fn context(&self) -> String {
        digest(&(&self.context, &self.file_hash))
    }

    pub(super) fn path(&self) -> Result<&Path> {
        self.file.as_deref().ok_or(Failure::Folder)
    }
}

fn local_file(folder: &str) -> Result<Option<PathBuf>> {
    let folder = folder.trim();
    if folder.is_empty() {
        return Ok(None);
    }
    let path = Path::new(folder);
    if !path.is_absolute()
        || folder.starts_with(r"\\")
        || folder.starts_with("//")
        || path.components().any(|c| c == Component::ParentDir)
        || path.is_symlink()
        || !path.is_dir()
    {
        return Err(Failure::Folder);
    }
    let root = fs::canonicalize(path).map_err(|_| Failure::Folder)?;
    Ok(Some(root.join("openape.versions")))
}

fn file_digest(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(_) => read_limited(path, LIMIT, "标定版本")
            .map(|b| Some(sha256_hex(&b)))
            .map_err(|_| Error::Storage.into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Error::Storage.into()),
    }
}
