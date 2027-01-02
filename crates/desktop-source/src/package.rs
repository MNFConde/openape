//! 试验归档与便携工程共用的包内路径、限长读取和暂存发布规则。

use std::{
    collections::BTreeSet,
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Debug)]
pub(super) enum PackageError {
    InvalidRelative(String),
    UnsafeComponent(String),
    Duplicate(String),
    Conflict {
        ancestor: String,
        path: String,
    },
    MissingName(PathBuf),
    InvalidParent(PathBuf),
    TemporaryExhausted,
    NotFile {
        label: String,
        path: PathBuf,
    },
    TooLarge {
        label: String,
        size: u64,
        limit: u64,
    },
    InvalidTarget(Destination, PathBuf),
    NonEmpty(Destination, PathBuf),
    Recheck(Destination, Box<Self>),
    Created(Destination, PathBuf),
    Removed(Destination, PathBuf),
    Io {
        operation: Operation,
        path: PathBuf,
        source: io::Error,
    },
}

#[derive(Debug)]
pub(super) enum Operation {
    Parent,
    CreateTemporary,
    Create,
    Write,
    Sync,
    Metadata(String),
    Read(String),
    Inspect(Destination),
    #[cfg(windows)]
    RemoveEmpty(Destination),
    Publish(Destination),
}

impl Operation {
    fn failed(self, path: &Path, source: io::Error) -> PackageError {
        PackageError::Io {
            operation: self,
            path: path.to_owned(),
            source,
        }
    }

    fn describe(&self, f: &mut fmt::Formatter<'_>, path: &Path) -> fmt::Result {
        let path = path.display();
        match self {
            Self::Parent => write!(f, "无法访问父目录 {path}"),
            Self::CreateTemporary => write!(f, "无法创建临时项 {path}"),
            Self::Create => write!(f, "创建 {path} 失败"),
            Self::Write => write!(f, "写入 {path} 失败"),
            Self::Sync => write!(f, "同步 {path} 失败"),
            Self::Metadata(label) | Self::Read(label) => write!(f, "读取{label} {path} 失败"),
            Self::Inspect(kind) => write!(f, "无法检查目标{} {path}", kind.text().label),
            #[cfg(windows)]
            Self::RemoveEmpty(kind) => write!(f, "替换空{}目录失败", kind.text().label),
            Self::Publish(kind) => write!(f, "发布{}目录失败", kind.text().label),
        }
    }
}

impl fmt::Display for PackageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRelative(path) => {
                write!(f, "非法相对路径 {path:?}：只允许 / 分隔的相对路径")
            }
            Self::UnsafeComponent(path) => {
                write!(f, "非法相对路径 {path:?}：包含越界或跨平台不安全片段")
            }
            Self::Duplicate(path) => write!(f, "重复路径：{path}"),
            Self::Conflict { ancestor, path } => write!(f, "路径冲突：{ancestor} 与 {path}"),
            Self::MissingName(path) => write!(f, "路径 {} 缺少文件名", path.display()),
            Self::InvalidParent(path) => write!(f, "父目录 {} 必须是真实目录", path.display()),
            Self::TemporaryExhausted => f.write_str("无法创建唯一临时项"),
            Self::NotFile { label, path } => write!(f, "{label} {} 必须是普通文件", path.display()),
            Self::TooLarge { label, size, limit } => {
                write!(f, "{label}过大：{size} 字节，上限 {limit}")
            }
            Self::InvalidTarget(kind, path) => {
                write!(
                    f,
                    "目标{} {} 必须是真实目录",
                    kind.text().label,
                    path.display()
                )
            }
            Self::NonEmpty(kind, path) => {
                write!(f, "{}：{} 非空", kind.text().empty_rule, path.display())
            }
            Self::Recheck(kind, source) => {
                write!(f, "发布前目标{}发生变化：{source}", kind.text().label)
            }
            Self::Created(kind, path) => write!(
                f,
                "目标{} {} 在{}期间被创建，拒绝覆盖",
                kind.text().label,
                path.display(),
                kind.text().action
            ),
            Self::Removed(kind, path) => write!(
                f,
                "目标{} {} 在{}期间被移除，拒绝发布",
                kind.text().label,
                path.display(),
                kind.text().action
            ),
            Self::Io {
                operation,
                path,
                source,
            } => {
                operation.describe(f, path)?;
                write!(f, "：{source}")
            }
        }
    }
}

impl std::error::Error for PackageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Recheck(_, source) => Some(source.as_ref()),
            _ => None,
        }
    }
}

// 归档和工程现有公开接口及校验报告使用文本诊断。
impl From<PackageError> for String {
    fn from(error: PackageError) -> Self {
        error.to_string()
    }
}

pub(super) fn validate_path_set(
    paths: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<(), PackageError> {
    let mut seen = BTreeSet::new();
    for path in paths {
        let path = path.as_ref();
        validate_relative_path(path)?;
        if !seen.insert(path.to_ascii_lowercase()) {
            return Err(PackageError::Duplicate(path.to_owned()));
        }
    }
    // 排序后 x-1 可能夹在 x 和 x/a 之间，因此逐级查找所有祖先。
    for path in &seen {
        for (end, _) in path.match_indices('/') {
            let prefix = &path[..end];
            if seen.contains(prefix) {
                return Err(PackageError::Conflict {
                    ancestor: prefix.to_owned(),
                    path: path.clone(),
                });
            }
        }
    }
    Ok(())
}

pub(super) fn validate_relative_path(path: &str) -> Result<(), PackageError> {
    if path.is_empty()
        || path.len() > 512
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains('\0')
    {
        return Err(PackageError::InvalidRelative(path.to_owned()));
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
            return Err(PackageError::UnsafeComponent(path.to_owned()));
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

pub(super) fn parent_dir(path: &Path) -> Result<&Path, PackageError> {
    if path.file_name().is_none() {
        return Err(PackageError::MissingName(path.to_owned()));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let metadata =
        fs::symlink_metadata(parent).map_err(|error| Operation::Parent.failed(parent, error))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(PackageError::InvalidParent(parent.to_owned()));
    }
    Ok(parent)
}

pub(super) fn create_unique<T>(
    parent: &Path,
    prefix: &str,
    create: impl Fn(&Path) -> std::io::Result<T>,
) -> Result<(PathBuf, T), PackageError> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    for _ in 0..32 {
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("{prefix}-{}-{serial}.tmp", std::process::id()));
        match create(&path) {
            Ok(value) => return Ok((path, value)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(Operation::CreateTemporary.failed(&path, error));
            }
        }
    }
    Err(PackageError::TemporaryExhausted)
}

pub(super) fn write_new(path: &Path, bytes: &[u8]) -> Result<(), PackageError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| Operation::Create.failed(path, error))?;
    file.write_all(bytes)
        .map_err(|error| Operation::Write.failed(path, error))?;
    file.sync_all()
        .map_err(|error| Operation::Sync.failed(path, error))
}

pub(super) fn join_relative(root: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

pub(super) fn read_limited(path: &Path, limit: u64, label: &str) -> Result<Vec<u8>, PackageError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| Operation::Metadata(label.to_owned()).failed(path, error))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(PackageError::NotFile {
            label: label.to_owned(),
            path: path.to_owned(),
        });
    }
    read_sized(path, metadata.len(), limit, label, || fs::File::open(path))
}

pub(super) fn read_sized<R: io::Read>(
    path: &Path,
    observed: u64,
    limit: u64,
    label: &str,
    open: impl FnOnce() -> io::Result<R>,
) -> Result<Vec<u8>, PackageError> {
    let check_size = |size| {
        if size > limit {
            Err(PackageError::TooLarge {
                label: label.to_owned(),
                size,
                limit,
            })
        } else {
            Ok(())
        }
    };
    check_size(observed)?;
    let mut bytes = Vec::new();
    // 元数据检查后文件仍可能增长，多读一个字节以免把截断内容当成完整文件。
    open()
        .and_then(|file| file.take(limit.saturating_add(1)).read_to_end(&mut bytes))
        .map_err(|error| Operation::Read(label.to_owned()).failed(path, error))?;
    check_size(bytes.len() as u64)?;
    Ok(bytes)
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Destination {
    Project,
    Archive,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Missing,
    EmptyDir,
}

pub(super) struct DirectoryTarget<'a> {
    path: &'a Path,
    kind: Destination,
    initial: State,
}

struct DestinationText {
    label: &'static str,
    action: &'static str,
    empty_rule: &'static str,
}

impl Destination {
    const fn text(self) -> DestinationText {
        match self {
            Self::Project => DestinationText {
                label: "工程",
                action: "导入",
                empty_rule: "仅允许导入空工程",
            },
            Self::Archive => DestinationText {
                label: "归档",
                action: "导出",
                empty_rule: "仅允许导出到不存在或空的目录",
            },
        }
    }

    pub(super) fn prepare(self, path: &Path) -> Result<DirectoryTarget<'_>, PackageError> {
        Ok(DirectoryTarget {
            path,
            kind: self,
            initial: self.inspect(path)?,
        })
    }

    fn inspect(self, path: &Path) -> Result<State, PackageError> {
        let failure = |error| Operation::Inspect(self).failed(path, error);
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(State::Missing);
            }
            Err(error) => return Err(failure(error)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(PackageError::InvalidTarget(self, path.to_owned()));
        }
        if fs::read_dir(path)
            .map_err(failure)?
            .next()
            .transpose()
            .map_err(failure)?
            .is_some()
        {
            return Err(PackageError::NonEmpty(self, path.to_owned()));
        }
        Ok(State::EmptyDir)
    }
}

impl DirectoryTarget<'_> {
    fn recheck(&self) -> Result<(), PackageError> {
        let current = self
            .kind
            .inspect(self.path)
            .map_err(|error| PackageError::Recheck(self.kind, Box::new(error)))?;
        match (self.initial, current) {
            (State::Missing, State::EmptyDir) => {
                Err(PackageError::Created(self.kind, self.path.to_owned()))
            }
            (State::EmptyDir, State::Missing) => {
                Err(PackageError::Removed(self.kind, self.path.to_owned()))
            }
            _ => Ok(()),
        }
    }

    // 只复核可观察到的状态变化，检查和改名之间仍有竞争窗口。
    pub(super) fn publish(self, staging: &Path) -> Result<(), PackageError> {
        self.recheck()?;
        #[cfg(windows)]
        if self.initial == State::EmptyDir {
            fs::remove_dir(self.path)
                .map_err(|error| Operation::RemoveEmpty(self.kind).failed(self.path, error))?;
        }
        fs::rename(staging, self.path).map_err(|error| {
            #[cfg(windows)]
            if self.initial == State::EmptyDir {
                // create_dir 不会覆盖竞争者在改名失败后创建的目标。
                let _ = fs::create_dir(self.path);
            }
            Operation::Publish(self.kind).failed(self.path, error)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_after_metadata_check_is_rejected_without_draining_the_reader() {
        let mut input = &b"abcdef"[..];
        let result = read_sized(Path::new("sample"), 3, 3, "依赖", || Ok(&mut input));
        assert!(matches!(
            result,
            Err(PackageError::TooLarge {
                size: 4,
                limit: 3,
                ..
            })
        ));
        assert_eq!(input, b"ef");
    }

    #[test]
    fn path_errors_keep_reason_and_legacy_message() {
        let error = validate_path_set(["DEPS/X", "deps/x-1", "deps/x/a"]).unwrap_err();
        assert!(matches!(&error, PackageError::Conflict { ancestor, path }
            if ancestor == "deps/x" && path == "deps/x/a"));
        assert_eq!(error.to_string(), "路径冲突：deps/x 与 deps/x/a");
        let error = validate_relative_path("../a").unwrap_err();
        assert!(matches!(error, PackageError::UnsafeComponent(_)));
        assert_eq!(
            error.to_string(),
            "非法相对路径 \"../a\"：包含越界或跨平台不安全片段"
        );
    }

    #[test]
    fn temporary_creation_preserves_io_source_and_path() {
        let error = create_unique(Path::new("parent"), "temp", |_| {
            Err::<(), _>(io::Error::from(io::ErrorKind::PermissionDenied))
        })
        .unwrap_err();
        let PackageError::Io {
            operation: Operation::CreateTemporary,
            path,
            source,
        } = &error
        else {
            panic!("unexpected error: {error}");
        };
        assert_eq!(path.parent(), Some(Path::new("parent")));
        assert_eq!(source.kind(), io::ErrorKind::PermissionDenied);
        assert!(std::error::Error::source(&error).is_some());
        assert_eq!(
            error.to_string(),
            format!("无法创建临时项 {}：{source}", path.display())
        );
    }
}
