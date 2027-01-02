//! 从工程配置收集依赖并选择包内相对路径。

use super::{DEPENDENCY_DIR, DependencyKind, PackageError, validate_relative_path};
use std::{collections::BTreeSet, fs, path::Path};

pub(super) fn read_dependency(
    path: &Path,
    kind: DependencyKind,
    key: &str,
) -> Result<Vec<u8>, String> {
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
    let bytes =
        crate::package::read_sized(path, metadata.len(), max, &label, || fs::File::open(path))
            .map_err(|error| match error {
                PackageError::Io { source, .. } => format!("读取{label}失败：{source}"),
                PackageError::TooLarge { size, .. } => {
                    format!("{label} 过大：{size} 字节，上限 {max}")
                }
                other => other.to_string(),
            })?;
    if bytes.is_empty() {
        return Err(format!("{label} 为空"));
    }
    Ok(bytes)
}

pub(super) fn dependency_destination(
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
