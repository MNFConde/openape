//! 将观测窗口存为 MF4 并独立重开。多路按每路独立文件加有序清单保存。
//! 调用方在后台线程执行文件操作。
pub mod live;
mod playback;
pub use openape_format_mf4::Event;
use openape_format_mf4::{ChannelSpec, Reader, Writer};
pub use playback::{list_segments, open_playback, read_events};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MANIFEST_FILE: &str = "manifest.json";
const MANIFEST_SCHEMA_VERSION: u32 = 1;
const INCOMPLETE_MARKER: &str = "incomplete";
const MAX_TRACKS: usize = 4096;
/// 单个录制清单允许的最大字节数。
pub const MAX_MANIFEST_BYTES: u64 = 1 << 20;
/// 单份外部 MF4 回放文件允许的最大字节数。
pub const MAX_MF4_BYTES: u64 = 512 << 20;
static CAPTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 来源登记明确的桌面时间轴事件；`Success` 专用于完整回读成功的标定提交。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineEvent {
    /// 事件的采集相对微秒时间；缺失时不写入录制。
    pub time_us: Option<u64>,
    /// 产生事件的真实入口或故障来源。
    pub source: TimelineSource,
    /// 事件结果类别。
    pub outcome: TimelineOutcome,
    /// 上游提供的事件详情。
    pub detail: String,
}

/// 桌面时间轴事件的来源分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineSource {
    /// 人工桌面操作。
    Manual,
    /// 由人工审批的 MCP 工具操作。
    Mcp,
    /// Lua 脚本操作。
    Script,
    /// 设备或传输故障。
    Fault,
}

impl TimelineSource {
    /// 返回对应的标准 MF4 事件原因，供实时录制与窗口保存共用。
    pub const fn mf4_cause(self) -> u8 {
        match self {
            Self::Manual => openape_format_mf4::EVENT_CAUSE_USER,
            Self::Mcp => openape_format_mf4::EVENT_CAUSE_TOOL,
            Self::Script => openape_format_mf4::EVENT_CAUSE_SCRIPT,
            Self::Fault => openape_format_mf4::EVENT_CAUSE_ERROR,
        }
    }
}

/// 桌面时间轴事件的结果分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineOutcome {
    /// 完整标定批次已回读成功。
    Success,
    /// 操作失败。
    Failure,
    /// 失败后执行了回滚。
    Rollback,
}

impl TimelineEvent {
    /// 返回界面与 MF4 使用的标签；只有成功结果可带成功编号。
    pub fn label(&self, success_number: Option<u64>) -> String {
        match (self.outcome, success_number) {
            (TimelineOutcome::Success, Some(number)) => number.to_string(),
            (TimelineOutcome::Success, None) => "标定成功".to_owned(),
            (TimelineOutcome::Failure, _) => "失败".to_owned(),
            (TimelineOutcome::Rollback, _) => "回滚".to_owned(),
        }
    }

    /// 转成标准 MF4 事件；没有可信采集时间时不创建事件。
    pub fn to_mf4_event(&self, success_number: Option<u64>) -> Option<Event> {
        let time_us = self.time_us?;
        Some(
            Event::marker(time_us, self.label(success_number))
                .with_cause(self.source.mf4_cause())
                .with_comment(self.detail.clone()),
        )
    }
}

type BoxError = Box<dyn std::error::Error>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackManifest {
    #[serde(alias = "version")]
    schema_version: u32,
    tracks: Vec<TrackEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackEntry {
    id: String,
    #[serde(alias = "file")]
    path: String,
}

struct ValidatedTrack {
    id: String,
    path: PathBuf,
}

/// 仅返回重新解析的物理量，不伪造设备原始值。
#[derive(Debug)]
pub struct Playback {
    /// 独立文件的位置。
    pub path: PathBuf,
    /// 稳定观测量 ID。
    pub id: String,
    /// 录制文件通道声明的物理单位；文件未声明时为空。
    pub unit: String,
    /// 相对时间（微秒）与物理量。
    pub points: Vec<(u64, f64)>,
}

impl Playback {
    /// 读取该录制文件中的标准 MDF4 时间轴事件。
    pub fn events(&self) -> Result<Vec<Event>, Box<dyn std::error::Error>> {
        read_events(&self.path)
    }
}

/// 每份录制独占目录。即使多个窗口同时保存，也不能截断既有文件。
pub fn save_window(
    root: &Path,
    id: &str,
    points: &[(u64, f64)],
) -> Result<Playback, Box<dyn std::error::Error>> {
    save_window_with_unit(root, id, points, "")
}

/// 与 [`save_window`] 相同，并把通道单位写入 MF4。
pub fn save_window_with_unit(
    root: &Path,
    id: &str,
    points: &[(u64, f64)],
    unit: &str,
) -> Result<Playback, Box<dyn std::error::Error>> {
    save_window_with_events(root, id, points, unit, &[])
}

/// 单路窗口快照，同时保存该窗口内的提交事件。
pub fn save_window_with_events(
    root: &Path,
    id: &str,
    points: &[(u64, f64)],
    unit: &str,
    events: &[Event],
) -> Result<Playback, BoxError> {
    validate_track_id(id)?;
    validate_track_points(points)?;
    let dir = create_capture_dir(root)?;
    let result: Result<Playback, BoxError> = {
        let path = dir.join("window.mf4");
        write_checked_track(&path, id, points, unit, events)
    };
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    result
}

/// 将多路异步采样分别保存为同一录制的独立 MF4，并写有序清单。
pub fn save_tracks(
    root: &Path,
    tracks: &[(String, Vec<(u64, f64)>)],
) -> Result<Vec<Playback>, Box<dyn std::error::Error>> {
    save_tracks_with_units(root, tracks, &HashMap::new())
}

/// 与 [`save_tracks`] 相同，并按通道 ID 把单位写入对应 MF4。
pub fn save_tracks_with_units(
    root: &Path,
    tracks: &[(String, Vec<(u64, f64)>)],
    units: &HashMap<String, String>,
) -> Result<Vec<Playback>, Box<dyn std::error::Error>> {
    save_tracks_inner(root, tracks, units, &[], false)
}

/// 与 [`save_tracks_with_units`] 相同，并把时间轴事件写入每路 MF4。
///
/// 事件非空时允许通道点列暂时为空，用于暂停期间只有事件、没有新样本
/// 的收尾分段；没有任何事件时空数据仍然被拒绝。
pub fn save_tracks_with_units_and_events(
    root: &Path,
    tracks: &[(String, Vec<(u64, f64)>)],
    units: &HashMap<String, String>,
    events: &[Event],
) -> Result<Vec<Playback>, Box<dyn std::error::Error>> {
    save_tracks_inner(root, tracks, units, events, !events.is_empty())
}

fn save_tracks_inner(
    root: &Path,
    tracks: &[(String, Vec<(u64, f64)>)],
    units: &HashMap<String, String>,
    events: &[Event],
    allow_empty_points: bool,
) -> Result<Vec<Playback>, Box<dyn std::error::Error>> {
    if tracks.is_empty() {
        return Err("没有可保存的录制通道".into());
    }
    let mut ids = HashSet::new();
    for (id, points) in tracks {
        validate_track_id(id)?;
        if points.is_empty() {
            if !allow_empty_points {
                return Err("录制数据为空、含非有限值或时间倒退".into());
            }
        } else {
            validate_track_points(points)?;
        }
        if !ids.insert(id.as_str()) {
            return Err(format!("录制通道 ID 冲突：{id}").into());
        }
    }

    let dir = create_capture_dir(root)?;
    let result: Result<Vec<Playback>, BoxError> = (|| {
        let mut entries = Vec::with_capacity(tracks.len());
        let mut playbacks = Vec::with_capacity(tracks.len());
        for (index, (id, points)) in tracks.iter().enumerate() {
            let path = format!("track-{index}.mf4");
            let unit = units.get(id).map(String::as_str).unwrap_or("");
            let playback = write_checked_track(&dir.join(&path), id, points, unit, events)?;
            playbacks.push(playback);
            entries.push(TrackEntry {
                id: id.clone(),
                path,
            });
        }
        let manifest = TrackManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            tracks: entries,
        };
        std::fs::write(
            dir.join(MANIFEST_FILE),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
        Ok(playbacks)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    result
}

fn write_checked_track(
    path: &Path,
    id: &str,
    points: &[(u64, f64)],
    unit: &str,
    events: &[Event],
) -> Result<Playback, BoxError> {
    let mut writer = if unit.is_empty() {
        Writer::create(path, &[ChannelSpec::new(id)])?
    } else {
        Writer::create_with_units(path, &[ChannelSpec::new(id)], &[unit])?
    };
    for &(time, value) in points {
        writer.write_row(time as f64 / 1_000_000.0, &[value])?;
    }
    for event in events {
        writer.write_event(event.clone())?;
    }
    writer.finish()?;
    let (playback, reopened_events) = reopen_with_events(path)?;
    if playback.id != id
        || playback.unit != unit
        || playback.points != points
        || reopened_events != events
    {
        return Err(format!("重开数据不一致：{}", path.display()).into());
    }
    Ok(playback)
}

fn create_capture_dir(root: &Path) -> Result<PathBuf, BoxError> {
    std::fs::create_dir_all(root)?;
    loop {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let sequence = CAPTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("capture-{stamp}-{}-{sequence}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

fn validate_track_id(id: &str) -> Result<(), BoxError> {
    if id.is_empty() || id == "time" {
        return Err("录制通道 ID 为空或保留".into());
    }
    Ok(())
}

fn validate_track_points(points: &[(u64, f64)]) -> Result<(), BoxError> {
    if points.is_empty()
        || points.iter().any(|(_, value)| !value.is_finite())
        || points.windows(2).any(|pair| pair[0].0 > pair[1].0)
    {
        return Err("录制数据为空、含非有限值或时间倒退".into());
    }
    Ok(())
}

fn checked_child_path(dir: &Path, canonical_dir: &Path, name: &str) -> Result<PathBuf, BoxError> {
    if name.is_empty() || name.chars().any(|ch| matches!(ch, '/' | '\\' | ':' | '\0')) {
        return Err(format!("录制清单路径非法：{name}").into());
    }
    let mut components = Path::new(name).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return Err(format!("录制清单路径非法：{name}").into());
    }
    let path = dir.join(name);
    let metadata = std::fs::symlink_metadata(&path)?;
    if !metadata.file_type().is_file() {
        return Err(format!("录制清单路径不是普通文件：{}", path.display()).into());
    }
    let canonical_path = path.canonicalize()?;
    if !canonical_path.starts_with(canonical_dir) {
        return Err(format!("录制清单路径逃逸目录：{}", path.display()).into());
    }
    Ok(path)
}

fn is_mf4_name(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mf4"))
}

fn read_limited(path: &Path, limit: u64, label: &str) -> Result<Vec<u8>, BoxError> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(format!("{label}不是普通文件：{}", path.display()).into());
    }
    if metadata.len() > limit {
        return Err(format!("{label}过大：{} 字节，上限 {limit}", metadata.len()).into());
    }
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    let mut limited = file.take(limit.saturating_add(1));
    limited.read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(format!("{label}过大：{} 字节，上限 {limit}", bytes.len()).into());
    }
    Ok(bytes)
}

fn check_mf4_file(path: &Path) -> Result<(), BoxError> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(format!("录制数据不是普通文件：{}", path.display()).into());
    }
    if metadata.len() == 0 {
        return Err(format!("录制数据为空：{}", path.display()).into());
    }
    if metadata.len() > MAX_MF4_BYTES {
        return Err(format!(
            "录制数据过大：{} 字节，上限 {MAX_MF4_BYTES}：{}",
            metadata.len(),
            path.display()
        )
        .into());
    }
    Ok(())
}

fn marker_present(dir: &Path, canonical_dir: &Path) -> Result<bool, BoxError> {
    let marker = dir.join(INCOMPLETE_MARKER);
    match std::fs::symlink_metadata(&marker) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(format!("录制标记不能是符号链接：{}", marker.display()).into());
            }
            if !metadata.file_type().is_file() {
                return Err(format!("录制标记不是普通文件：{}", marker.display()).into());
            }
            let canonical = marker.canonicalize()?;
            if !canonical.starts_with(canonical_dir) {
                return Err(format!("录制标记逃逸目录：{}", marker.display()).into());
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn validate_segment_manifest(dir: &Path) -> Result<Vec<ValidatedTrack>, BoxError> {
    let metadata = std::fs::metadata(dir)?;
    if !metadata.is_dir() {
        return Err(format!("录制目录无效：{}", dir.display()).into());
    }
    let canonical_dir = dir.canonicalize()?;
    if marker_present(dir, &canonical_dir)? {
        return Err(format!("录制分段未完成：{}", dir.display()).into());
    }
    let manifest_path = checked_child_path(dir, &canonical_dir, MANIFEST_FILE)?;
    let bytes = read_limited(&manifest_path, MAX_MANIFEST_BYTES, "录制清单")?;
    let manifest: TrackManifest = serde_json::from_slice(&bytes)?;
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(format!("不支持的录制清单版本：{}", manifest.schema_version).into());
    }
    if manifest.tracks.is_empty() {
        return Err("录制清单为空".into());
    }
    if manifest.tracks.len() > MAX_TRACKS {
        return Err(format!(
            "录制清单通道过多：{}，上限 {MAX_TRACKS}",
            manifest.tracks.len()
        )
        .into());
    }

    let mut ids = HashSet::new();
    let mut paths = HashSet::new();
    paths.insert(MANIFEST_FILE.to_ascii_lowercase());
    paths.insert(INCOMPLETE_MARKER.to_ascii_lowercase());
    let mut tracks = Vec::with_capacity(manifest.tracks.len());
    for entry in manifest.tracks {
        validate_track_id(&entry.id)?;
        if !ids.insert(entry.id.clone()) {
            return Err(format!("录制清单通道 ID 冲突：{}", entry.id).into());
        }
        if !paths.insert(entry.path.to_ascii_lowercase()) {
            return Err(format!("录制清单路径冲突：{}", entry.path).into());
        }
        if !is_mf4_name(Path::new(&entry.path)) {
            return Err(format!("录制清单路径不是 MF4：{}", entry.path).into());
        }
        let path = checked_child_path(dir, &canonical_dir, &entry.path)?;
        tracks.push(ValidatedTrack { id: entry.id, path });
    }
    Ok(tracks)
}

fn open_checked(path: &Path) -> Result<Playback, BoxError> {
    check_mf4_file(path)?;
    let (playback, events) = reopen_with_events(path)?;
    validate_playback_track(&playback, &events)?;
    Ok(playback)
}

fn validate_playback_track(playback: &Playback, events: &[Event]) -> Result<(), BoxError> {
    if playback.points.is_empty() {
        if events.is_empty() {
            return Err("录制数据为空、含非有限值或时间倒退".into());
        }
        return Ok(());
    }
    validate_track_points(&playback.points)
}

fn read_track_events(path: &Path) -> Result<Vec<Event>, BoxError> {
    check_mf4_file(path)?;
    Ok(Reader::open(path)?.events()?)
}

/// 按清单顺序重开同目录下的多路 MF4；拒绝越界路径、重复项和非有限值。
pub fn reopen_tracks(dir: &Path) -> Result<Vec<Playback>, Box<dyn std::error::Error>> {
    let tracks = validate_segment_manifest(dir)?;
    let mut playbacks = Vec::with_capacity(tracks.len());
    for track in tracks {
        let playback = open_checked(&track.path)?;
        if playback.id != track.id {
            let path = track.path.display();
            return Err(format!("录制清单与 MF4 通道冲突：{path}").into());
        }
        playbacks.push(playback);
    }
    Ok(playbacks)
}

/// 只接受窗口录制使用的单数据列布局。
pub fn reopen(path: &Path) -> Result<Playback, Box<dyn std::error::Error>> {
    Ok(reopen_with_events(path)?.0)
}

fn reopen_with_events(path: &Path) -> Result<(Playback, Vec<Event>), BoxError> {
    let reader = Reader::open(path)?;
    let [id] = reader.channel_names() else {
        return Err("需要单通道 MF4".into());
    };
    let unit = reader.unit(id)?;
    let mut points = Vec::new();
    for row in reader.rows()? {
        let [value] = row.values.as_slice() else {
            return Err("MF4 数据列缺失".into());
        };
        points.push((row.timestamp_us, *value));
    }
    let events = reader.events()?;
    Ok((
        Playback {
            path: path.to_owned(),
            id: id.clone(),
            unit,
            points,
        },
        events,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    #[test]
    fn timeline_event_preserves_real_source_and_never_invents_time() {
        let success = TimelineEvent {
            time_us: Some(123),
            source: TimelineSource::Script,
            outcome: TimelineOutcome::Success,
            detail: "批次回读完成".to_owned(),
        };
        let event = success.to_mf4_event(Some(7)).expect("成功回读有采集时标");
        assert_eq!(event.timestamp_us, 123);
        assert_eq!(event.name, "7");
        assert_eq!(event.cause, openape_format_mf4::EVENT_CAUSE_SCRIPT);
        assert_eq!(event.comment, "批次回读完成");

        for (source, expected) in [
            (TimelineSource::Manual, openape_format_mf4::EVENT_CAUSE_USER),
            (TimelineSource::Mcp, openape_format_mf4::EVENT_CAUSE_TOOL),
            (
                TimelineSource::Script,
                openape_format_mf4::EVENT_CAUSE_SCRIPT,
            ),
            (TimelineSource::Fault, openape_format_mf4::EVENT_CAUSE_ERROR),
        ] {
            let failure = TimelineEvent {
                time_us: Some(456),
                source,
                outcome: TimelineOutcome::Rollback,
                detail: "设备返回写入失败，已回滚".to_owned(),
            };
            let event = failure.to_mf4_event(None).expect("故障有明确采集时标");
            assert_eq!(event.name, "回滚");
            assert_eq!(event.cause, expected);
        }

        let failure = TimelineEvent {
            time_us: Some(456),
            source: TimelineSource::Fault,
            outcome: TimelineOutcome::Rollback,
            detail: "设备返回写入失败，已回滚".to_owned(),
        };
        assert!(
            TimelineEvent {
                time_us: None,
                ..failure
            }
            .to_mf4_event(None)
            .is_none()
        );
    }

    #[test]
    fn window_save_preserves_non_success_event_causes() -> Result<(), BoxError> {
        let root = test_root("window-event-causes");
        let events = [
            TimelineEvent {
                time_us: Some(100),
                source: TimelineSource::Manual,
                outcome: TimelineOutcome::Failure,
                detail: "人工提交失败".to_owned(),
            }
            .to_mf4_event(None)
            .expect("人工事件有采集时标"),
            TimelineEvent {
                time_us: Some(200),
                source: TimelineSource::Mcp,
                outcome: TimelineOutcome::Failure,
                detail: "MCP 提交失败".to_owned(),
            }
            .to_mf4_event(None)
            .expect("MCP 事件有采集时标"),
            TimelineEvent {
                time_us: Some(300),
                source: TimelineSource::Script,
                outcome: TimelineOutcome::Rollback,
                detail: "脚本回滚".to_owned(),
            }
            .to_mf4_event(None)
            .expect("脚本事件有采集时标"),
            TimelineEvent {
                time_us: Some(400),
                source: TimelineSource::Fault,
                outcome: TimelineOutcome::Rollback,
                detail: "设备故障".to_owned(),
            }
            .to_mf4_event(None)
            .expect("故障事件有采集时标"),
        ];
        let saved =
            save_window_with_events(&root, "xcp:rpm", &[(0, 1.0), (500, 2.0)], "rpm", &events)?;
        let reopened = saved.events()?;
        assert_eq!(reopened, events);
        assert_eq!(
            reopened.iter().map(|event| event.cause).collect::<Vec<_>>(),
            [
                openape_format_mf4::EVENT_CAUSE_USER,
                openape_format_mf4::EVENT_CAUSE_TOOL,
                openape_format_mf4::EVENT_CAUSE_SCRIPT,
                openape_format_mf4::EVENT_CAUSE_ERROR,
            ]
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    fn test_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("openape-recording-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn physical_window_round_trips_without_overwriting_previous_capture()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("openape-window-{}", std::process::id()));
        let points = [(100_123, -0.125), (300_456, 8.0)];
        let first = save_window(&dir, "can:00000100:EngineSpeed", &points)?;
        let second = save_window(&dir, "xcp:obs_flags", &points)?;
        assert_ne!(first.path, second.path);
        assert_eq!(reopen(&first.path)?.points, points);
        assert!(save_window(&dir, "", &points).is_err());
        assert!(save_window(&dir, "x", &[]).is_err());
        assert!(save_window(&dir, "x", &[(0, f64::NAN)]).is_err());
        assert!(save_window(&dir, "x", &[(1, 0.), (0, 0.)]).is_err());
        assert!(save_window(&first.path, "x", &points).is_err());
        assert!(save_window(&dir, "time", &points).is_err());
        let multi = dir.join("multi.mf4");
        let mut writer = Writer::create(&multi, &[ChannelSpec::new("a"), ChannelSpec::new("b")])?;
        writer.write_row(0.0, &[0., 1.])?;
        writer.finish()?;
        assert!(reopen(&multi).is_err());
        std::fs::remove_file(multi)?;
        for file in [first.path, second.path] {
            std::fs::remove_file(&file)?;
            assert!(reopen(&file).is_err());
            std::fs::remove_dir(file.parent().ok_or("缺少目录")?)?;
        }
        std::fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn async_tracks_round_trip_in_manifest_order_without_interpolation() -> Result<(), BoxError> {
        let root = test_root("multi-roundtrip");
        let tracks = vec![
            ("xcp:rpm".to_owned(), vec![(100_123, 1.25), (400_456, 3.5)]),
            ("can:00000100:EngineSpeed".to_owned(), vec![(250_789, 2.5)]),
            (
                "xcp:flags".to_owned(),
                vec![(100_123, 0.0), (100_123, 1.0), (900_000, 2.0)],
            ),
        ];
        let saved = save_tracks(&root, &tracks)?;
        assert_eq!(saved.len(), tracks.len());
        for (playback, (id, points)) in saved.iter().zip(&tracks) {
            assert_eq!(&playback.id, id);
            assert_eq!(&playback.points, points);
        }
        let dir = saved[0].path.parent().ok_or("缺少录制目录")?;
        assert_eq!(saved[1].path.parent(), Some(dir));
        assert_eq!(saved[2].path.parent(), Some(dir));

        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join(MANIFEST_FILE))?)?;
        assert_eq!(
            manifest["tracks"].as_array().map(Vec::len),
            Some(tracks.len())
        );

        let reopened = reopen_tracks(dir)?;
        assert_eq!(reopened.len(), tracks.len());
        for ((playback, (id, points)), saved) in reopened.iter().zip(&tracks).zip(&saved) {
            assert_eq!(&playback.id, id);
            assert_eq!(&playback.points, points);
            assert_eq!(playback.path, saved.path);
        }
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn tracks_reject_conflicts_invalid_values_and_bad_times() -> Result<(), BoxError> {
        let root = test_root("multi-reject");
        let valid = vec![(10, 1.0)];
        assert!(save_tracks(&root, &[]).is_err());
        assert!(save_tracks(&root, &[("".to_owned(), valid.clone())]).is_err());
        assert!(save_tracks(&root, &[("time".to_owned(), valid.clone())]).is_err());
        assert!(save_tracks(&root, &[("a".to_owned(), Vec::new())]).is_err());
        assert!(save_tracks(&root, &[("a".to_owned(), vec![(0, f64::NAN)])]).is_err());
        assert!(save_tracks(&root, &[("a".to_owned(), vec![(0, f64::INFINITY)])]).is_err());
        assert!(save_tracks(&root, &[("a".to_owned(), vec![(2, 0.0), (1, 0.0)])]).is_err());
        assert!(
            save_tracks(
                &root,
                &[
                    ("a".to_owned(), valid.clone()),
                    ("a".to_owned(), vec![(20, 2.0)])
                ]
            )
            .is_err()
        );
        assert!(!root.exists(), "无效输入不应创建录制目录");
        Ok(())
    }

    #[test]
    fn reopen_tracks_rejects_escape_conflicts_and_non_finite_data() -> Result<(), BoxError> {
        let root = test_root("multi-safety");
        let tracks = vec![
            ("a".to_owned(), vec![(1, 1.0)]),
            ("b".to_owned(), vec![(2, 2.0)]),
        ];
        let saved = save_tracks(&root, &tracks)?;
        let dir = saved[0].path.parent().ok_or("缺少录制目录")?;
        let manifest_path = dir.join(MANIFEST_FILE);
        let original = std::fs::read(&manifest_path)?;

        for bad_path in [
            "../outside.mf4",
            "/tmp/outside.mf4",
            "nested/track-0.mf4",
            "..\\outside.mf4",
            "C:\\outside.mf4",
            "manifest.json",
            ".",
            "..",
        ] {
            let mut manifest: serde_json::Value = serde_json::from_slice(&original)?;
            manifest["tracks"][0]["path"] = serde_json::Value::String(bad_path.to_owned());
            std::fs::write(&manifest_path, serde_json::to_vec(&manifest)?)?;
            assert!(reopen_tracks(dir).is_err(), "应拒绝越界路径 {bad_path:?}");
        }

        let mut duplicate_id: serde_json::Value = serde_json::from_slice(&original)?;
        duplicate_id["tracks"][1]["id"] = duplicate_id["tracks"][0]["id"].clone();
        std::fs::write(&manifest_path, serde_json::to_vec(&duplicate_id)?)?;
        assert!(reopen_tracks(dir).is_err());

        let mut duplicate_path: serde_json::Value = serde_json::from_slice(&original)?;
        duplicate_path["tracks"][1]["path"] = duplicate_path["tracks"][0]["path"].clone();
        std::fs::write(&manifest_path, serde_json::to_vec(&duplicate_path)?)?;
        assert!(reopen_tracks(dir).is_err());

        let mut case_conflict: serde_json::Value = serde_json::from_slice(&original)?;
        let first_path = case_conflict["tracks"][0]["path"]
            .as_str()
            .ok_or("缺少 path")?
            .to_ascii_uppercase();
        case_conflict["tracks"][1]["path"] = serde_json::Value::String(first_path);
        std::fs::write(&manifest_path, serde_json::to_vec(&case_conflict)?)?;
        assert!(reopen_tracks(dir).is_err());

        let mut wrong_id: serde_json::Value = serde_json::from_slice(&original)?;
        wrong_id["tracks"][0]["id"] = serde_json::Value::String("other".to_owned());
        std::fs::write(&manifest_path, serde_json::to_vec(&wrong_id)?)?;
        assert!(reopen_tracks(dir).is_err());

        let mut empty_tracks: serde_json::Value = serde_json::from_slice(&original)?;
        empty_tracks["tracks"] = serde_json::Value::Array(Vec::new());
        std::fs::write(&manifest_path, serde_json::to_vec(&empty_tracks)?)?;
        assert!(reopen_tracks(dir).is_err());

        let mut wrong_schema: serde_json::Value = serde_json::from_slice(&original)?;
        wrong_schema["schema_version"] = serde_json::Value::from(2_u64);
        std::fs::write(&manifest_path, serde_json::to_vec(&wrong_schema)?)?;
        assert!(reopen_tracks(dir).is_err());

        std::fs::write(&manifest_path, &original)?;
        assert_eq!(reopen_tracks(dir)?.len(), tracks.len());

        let non_finite_dir = root.join("non-finite");
        std::fs::create_dir_all(&non_finite_dir)?;
        let mut writer =
            Writer::create(&non_finite_dir.join("bad.mf4"), &[ChannelSpec::new("bad")])?;
        writer.write_row(0.0, &[f64::NAN])?;
        writer.finish()?;
        std::fs::write(
            non_finite_dir.join(MANIFEST_FILE),
            serde_json::to_vec(&serde_json::json!({
                "schema_version": MANIFEST_SCHEMA_VERSION,
                "tracks": [{"id": "bad", "path": "bad.mf4"}]
            }))?,
        )?;
        assert!(reopen_tracks(&non_finite_dir).is_err());

        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn unit_aware_saves_round_trip_and_preserve_legacy_apis() -> Result<(), BoxError> {
        let root = test_root("units");
        let window = save_window_with_unit(&root, "xcp:rpm", &[(100, 1.5)], "rev/min")?;
        assert_eq!(window.unit, "rev/min");
        let reopened_window = reopen(&window.path)?;
        assert_eq!(reopened_window.points, [(100, 1.5)]);
        assert_eq!(reopened_window.unit, "rev/min");
        assert!(contains_bytes(&std::fs::read(&window.path)?, b"rev/min"));

        let mut units = HashMap::new();
        units.insert("xcp:a".to_owned(), "unit-alpha".to_owned());
        units.insert("xcp:b".to_owned(), "unit-beta".to_owned());
        units.insert("xcp:unused".to_owned(), "unit-unused".to_owned());
        let tracks = vec![
            ("xcp:a".to_owned(), vec![(1, 2.0)]),
            ("xcp:b".to_owned(), vec![(2, 3.0)]),
            ("xcp:c".to_owned(), vec![(3, 4.0)]),
        ];
        let saved = save_tracks_with_units(&root, &tracks, &units)?;
        assert_eq!(saved.len(), tracks.len());
        for (playback, (id, points)) in saved.iter().zip(&tracks) {
            assert_eq!(&playback.id, id);
            assert_eq!(&playback.points, points);
        }
        assert_eq!(saved[0].unit, "unit-alpha");
        assert_eq!(saved[1].unit, "unit-beta");
        assert_eq!(saved[2].unit, "");
        let a_bytes = std::fs::read(&saved[0].path)?;
        let b_bytes = std::fs::read(&saved[1].path)?;
        let c_bytes = std::fs::read(&saved[2].path)?;
        assert!(contains_bytes(&a_bytes, b"unit-alpha"));
        assert!(contains_bytes(&b_bytes, b"unit-beta"));
        assert!(!contains_bytes(&a_bytes, b"unit-beta"));
        assert!(!contains_bytes(&b_bytes, b"unit-alpha"));
        assert!(!contains_bytes(&c_bytes, b"unit-alpha"));
        assert!(!contains_bytes(&c_bytes, b"unit-beta"));
        let dir = saved[0].path.parent().ok_or("缺少录制目录")?;
        let reopened_tracks = reopen_tracks(dir)?;
        assert_eq!(reopened_tracks.len(), tracks.len());
        assert_eq!(reopened_tracks[0].unit, "unit-alpha");
        assert_eq!(reopened_tracks[1].unit, "unit-beta");
        assert_eq!(reopened_tracks[2].unit, "");

        let legacy_window = save_window(&root, "xcp:legacy-window", &[(0, 1.0)])?;
        assert_eq!(reopen(&legacy_window.path)?.points, [(0, 1.0)]);
        assert_eq!(reopen(&legacy_window.path)?.unit, "");
        let legacy_tracks = save_tracks(&root, &[("xcp:legacy-track".to_owned(), vec![(0, 1.0)])])?;
        let legacy_dir = legacy_tracks[0].path.parent().ok_or("缺少录制目录")?;
        let legacy_reopened = reopen_tracks(legacy_dir)?;
        assert_eq!(legacy_reopened.len(), 1);
        assert_eq!(legacy_reopened[0].points, [(0, 1.0)]);
        assert_eq!(legacy_reopened[0].unit, "");

        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn reopen_reads_units_from_external_mf4_metadata() -> Result<(), BoxError> {
        let root = test_root("external-units");
        std::fs::create_dir_all(&root)?;

        let path = root.join("external.mf4");
        let mut writer =
            Writer::create_with_units(&path, &[ChannelSpec::new("xcp:temp")], &["°C"])?;
        writer.write_row(0.5, &[23.5])?;
        writer.finish()?;
        let playback = reopen(&path)?;
        assert_eq!(playback.id, "xcp:temp");
        assert_eq!(playback.unit, "°C");
        assert_eq!(playback.points, [(500_000, 23.5)]);

        let no_unit_path = root.join("no-unit.mf4");
        let mut writer = Writer::create(&no_unit_path, &[ChannelSpec::new("xcp:raw")])?;
        writer.write_row(0.0, &[1.0])?;
        writer.finish()?;
        assert_eq!(reopen(&no_unit_path)?.unit, "");

        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn event_only_segment_round_trips_without_fabricating_points() -> Result<(), BoxError> {
        let root = test_root("event-only");
        let events = [Event::marker(250, "暂停事件").with_comment("数据缺口")];
        let saved = save_tracks_with_units_and_events(
            &root,
            &[("xcp:rpm".to_owned(), Vec::new())],
            &HashMap::new(),
            &events,
        )?;
        assert_eq!(saved.len(), 1);
        assert!(saved[0].points.is_empty());
        let dir = saved[0].path.parent().ok_or("缺少录制目录")?;
        let reopened = reopen_tracks(dir)?;
        assert_eq!(reopened.len(), 1);
        assert!(reopened[0].points.is_empty());
        assert_eq!(read_events(dir)?, events);
        assert_eq!(read_events(&saved[0].path)?, events);
        assert_eq!(saved[0].events()?, events);
        assert!(read_events(dir.join("missing.mf4").as_path()).is_err());
        assert!(
            save_tracks_with_units_and_events(
                &root,
                &[("xcp:rpm".to_owned(), Vec::new())],
                &HashMap::new(),
                &[],
            )
            .is_err()
        );
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }
}
