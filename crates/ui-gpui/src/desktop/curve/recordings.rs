use openape_desktop_source::recording;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub(super) struct Segment {
    pub(super) path: PathBuf,
    pub(super) name: String,
}

#[derive(Clone, Debug)]
pub(super) struct RecordingEntry {
    pub(super) path: PathBuf,
    pub(super) name: String,
    pub(super) segments: Vec<Segment>,
    modified: SystemTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    Latest,
    Segment,
}

#[derive(Clone, Debug)]
pub(super) struct OpenRequest {
    pub(super) path: PathBuf,
    pub(super) scope: Scope,
}

pub(super) struct Recordings {
    pub(super) root: Option<PathBuf>,
    pub(super) entries: Vec<RecordingEntry>,
    pub(super) selected: Option<usize>,
    pub(super) opening: Option<OpenRequest>,
    pub(super) loading: bool,
    pub(super) open: bool,
    pub(super) message: String,
}

impl Default for Recordings {
    fn default() -> Self {
        Self {
            root: None,
            entries: Vec::new(),
            selected: None,
            opening: None,
            loading: false,
            open: true,
            message: String::new(),
        }
    }
}

impl Recordings {
    pub(super) fn is_opening_latest(&self, path: &Path) -> bool {
        self.opening
            .as_ref()
            .is_some_and(|request| request.scope == Scope::Latest && request.path.as_path() == path)
    }

    pub(super) fn is_opening_segment(&self, path: &Path) -> bool {
        self.opening.as_ref().is_some_and(|request| {
            request.scope == Scope::Segment && request.path.as_path() == path
        })
    }
}

pub(super) fn load_recordings(root: &Path) -> Result<Vec<RecordingEntry>, String> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };

    let mut recordings = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if !metadata.is_dir() && !(metadata.is_file() && is_mf4(&path)) {
            continue;
        }
        let Ok(segment_paths) = recording::list_segments(&path) else {
            continue;
        };
        if segment_paths.is_empty() {
            continue;
        }
        let modified = segment_paths
            .iter()
            .filter_map(|segment| modified_time(segment))
            .max()
            .or_else(|| metadata.modified().ok())
            .unwrap_or(UNIX_EPOCH);
        let segments = segment_paths
            .into_iter()
            .map(|segment| Segment {
                name: display_name(&segment),
                path: segment,
            })
            .collect::<Vec<_>>();
        recordings.push(RecordingEntry {
            name: display_name(&path),
            path,
            segments,
            modified,
        });
    }
    recordings.sort_by(compare_recordings);
    Ok(recordings)
}

fn compare_recordings(left: &RecordingEntry, right: &RecordingEntry) -> Ordering {
    right
        .modified
        .cmp(&left.modified)
        .then_with(|| left.name.cmp(&right.name))
        .then_with(|| left.path.cmp(&right.path))
}

fn modified_time(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
}

fn is_mf4(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mf4"))
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}
