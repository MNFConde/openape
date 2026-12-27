//! 跨段回放：枚举已完成分段，并按默认末段打开录制。

use super::{
    INCOMPLETE_MARKER, MANIFEST_FILE, Playback, is_mf4_name, marker_present, open_checked,
    reopen_tracks, validate_segment_manifest, validate_track_points,
};
use std::cmp::Ordering;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const COUNTS_FILE: &str = "counts.json";

type BoxError = Box<dyn std::error::Error>;

struct Candidate {
    path: PathBuf,
    modified: SystemTime,
}

/// 枚举录制中的已完成分段。单文件返回自身；分段目录返回自身；整次录制
/// 目录返回按完成写入顺序排列的各分段，未完成分段不进入结果。
pub fn list_segments(dir: &Path) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let metadata = std::fs::symlink_metadata(dir)?;
    if metadata.file_type().is_symlink() {
        return Err(format!("录制路径不能是符号链接：{}", dir.display()).into());
    }
    if metadata.file_type().is_file() {
        validate_playback_file(dir)?;
        return Ok(vec![dir.to_path_buf()]);
    }
    if !metadata.file_type().is_dir() {
        return Err(format!("录制路径不是文件或目录：{}", dir.display()).into());
    }

    let canonical_dir = dir.canonicalize()?;
    if has_entry(dir, MANIFEST_FILE)? {
        validate_segment_manifest(dir)?;
        return Ok(vec![dir.to_path_buf()]);
    }

    marker_present(dir, &canonical_dir)?;
    let mut candidates = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            let target = path.canonicalize()?;
            if !target.starts_with(&canonical_dir) {
                return Err(format!("录制目录子项逃逸：{}", path.display()).into());
            }
            return Err(format!("录制目录不支持符号链接：{}", path.display()).into());
        }
        if file_type.is_dir() {
            if !has_entry(&path, MANIFEST_FILE)? {
                continue;
            }
            let canonical_segment = path.canonicalize()?;
            if marker_present(&path, &canonical_segment)? {
                continue;
            }
            validate_segment_manifest(&path)?;
            candidates.push(Candidate {
                modified: file_modified(&path.join(MANIFEST_FILE)),
                path,
            });
        } else if file_type.is_file() {
            if is_recording_metadata(&entry.file_name()) || !is_mf4_name(&path) {
                continue;
            }
            validate_playback_file(&path)?;
            candidates.push(Candidate {
                modified: file_modified(&path),
                path,
            });
        } else {
            return Err(format!("录制目录包含不支持的条目：{}", path.display()).into());
        }
    }
    if candidates.is_empty() {
        return Err("没有可回放的已完成分段".into());
    }
    candidates.sort_by(compare_candidates);
    Ok(candidates
        .into_iter()
        .map(|candidate| candidate.path)
        .collect())
}

/// 打开单文件、分段目录或整次录制目录。整次录制目录默认打开最后一个
/// 已完成分段，不拼接也不预载全部历史分段。
pub fn open_playback(path: &Path) -> Result<Vec<Playback>, Box<dyn std::error::Error>> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(format!("回放路径不能是符号链接：{}", path.display()).into());
    }
    if metadata.file_type().is_file() {
        validate_playback_file(path)?;
        return Ok(vec![open_file(path)?]);
    }
    if !metadata.file_type().is_dir() {
        return Err(format!("回放路径不是文件或目录：{}", path.display()).into());
    }

    let canonical_dir = path.canonicalize()?;
    if has_entry(path, MANIFEST_FILE)? {
        return reopen_tracks(path);
    }
    marker_present(path, &canonical_dir)?;
    let segments = list_segments(path)?;
    let last = segments.last().ok_or("没有可回放的已完成分段")?;
    let metadata = std::fs::symlink_metadata(last)?;
    if metadata.file_type().is_file() {
        Ok(vec![open_file(last)?])
    } else if metadata.file_type().is_dir() {
        Ok(reopen_tracks(last)?)
    } else {
        Err(format!("回放分段类型无效：{}", last.display()).into())
    }
}

fn open_file(path: &Path) -> Result<Playback, BoxError> {
    let playback = open_checked(path)?;
    validate_track_points(&playback.points)?;
    Ok(playback)
}

fn has_entry(dir: &Path, name: &str) -> Result<bool, BoxError> {
    match std::fs::symlink_metadata(dir.join(name)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn validate_playback_file(path: &Path) -> Result<(), BoxError> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(format!("回放文件不能是符号链接：{}", path.display()).into());
    }
    if !metadata.file_type().is_file() {
        return Err(format!("回放路径不是普通文件：{}", path.display()).into());
    }
    if !is_mf4_name(path) {
        return Err(format!("回放文件不是 MF4：{}", path.display()).into());
    }
    Ok(())
}

fn is_recording_metadata(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    name.eq_ignore_ascii_case(INCOMPLETE_MARKER) || name.eq_ignore_ascii_case(COUNTS_FILE)
}

fn file_modified(path: &Path) -> SystemTime {
    std::fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .unwrap_or(UNIX_EPOCH)
}

fn compare_candidates(left: &Candidate, right: &Candidate) -> Ordering {
    left.modified
        .cmp(&right.modified)
        .then_with(|| natural_path_cmp(&left.path, &right.path))
}

fn natural_path_cmp(left: &Path, right: &Path) -> Ordering {
    let left_name = left.file_name().map(|name| name.to_string_lossy());
    let right_name = right.file_name().map(|name| name.to_string_lossy());
    natural_cmp(
        left_name.as_deref().unwrap_or(""),
        right_name.as_deref().unwrap_or(""),
    )
    .then_with(|| left.cmp(right))
}

fn natural_cmp(left: &str, right: &str) -> Ordering {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let (mut left_index, mut right_index) = (0, 0);
    while left_index < left.len() && right_index < right.len() {
        if left[left_index].is_ascii_digit() && right[right_index].is_ascii_digit() {
            let left_start = left_index;
            let right_start = right_index;
            while left_index < left.len() && left[left_index].is_ascii_digit() {
                left_index += 1;
            }
            while right_index < right.len() && right[right_index].is_ascii_digit() {
                right_index += 1;
            }
            let left_digits = trim_leading_zeros(&left[left_start..left_index]);
            let right_digits = trim_leading_zeros(&right[right_start..right_index]);
            let order = left_digits
                .len()
                .cmp(&right_digits.len())
                .then_with(|| left_digits.cmp(right_digits));
            if order != Ordering::Equal {
                return order;
            }
        } else {
            let order = left[left_index].cmp(&right[right_index]);
            if order != Ordering::Equal {
                return order;
            }
            left_index += 1;
            right_index += 1;
        }
    }
    left.len().cmp(&right.len())
}

fn trim_leading_zeros(digits: &[u8]) -> &[u8] {
    let mut index = 0;
    while index + 1 < digits.len() && digits[index] == b'0' {
        index += 1;
    }
    &digits[index..]
}
