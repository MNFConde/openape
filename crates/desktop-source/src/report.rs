//! 当前回放的本机快照。人工与协作入口共享同一个导出过程。
use crate::{
    analysis::{self, Alignment, Chart, Recording},
    archive::{ExperimentArchive, ExperimentInfo},
    recording::reopen,
};
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// 多轨重复记录同一标记时只显示一次。
pub fn replay_markers(paths: &[PathBuf]) -> Result<Vec<(u64, u64, String)>, String> {
    let mut events = std::collections::BTreeMap::new();
    for path in paths {
        let reader = openape_format_mf4::Reader::open(path).map_err(|e| e.to_string())?;
        for event in reader.events().map_err(|e| e.to_string())? {
            if let Ok(number) = event.name.parse::<u64>() {
                events
                    .entry((number, event.comment))
                    .or_insert(event.timestamp_us);
            }
        }
    }
    let mut result = events
        .into_iter()
        .map(|((number, detail), time)| (time, number, detail))
        .collect::<Vec<_>>();
    result.sort_unstable();
    Ok(result)
}

/// 从用户已打开的 MF4 生成自包含离线报告。仅在校验通过后返回路径。
pub fn export_replay(paths: &[PathBuf], root: &Path) -> Result<PathBuf, String> {
    if paths.is_empty() {
        return Err("请先打开一段 MF4 回放".into());
    }
    let batch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos()
        .to_string();
    let mut archive =
        ExperimentArchive::new(ExperimentInfo::new("未指定车辆", "离线回放", &batch))?;
    let mut total = 0_u64;
    for (index, path) in paths.iter().enumerate() {
        let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !meta.is_file()
            || !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("mf4"))
        {
            return Err("只能归档已打开的普通 MF4 文件".into());
        }
        total = total.saturating_add(meta.len());
        if total > 64 * 1024 * 1024 {
            return Err("回放快照超过 64 MiB，请先选择较短分段".into());
        }
        let raw = std::fs::read(path).map_err(|e| e.to_string())?;
        let playback = reopen(path).map_err(|e| e.to_string())?;
        if std::fs::read(path).map_err(|e| e.to_string())? != raw {
            return Err("录制文件已改变，请重新打开".into());
        }
        let key = format!("track-{:03}", index + 1);
        let recording = Recording::from_playbacks(&key, &[playback]);
        let series = &recording.series[0];
        let histogram = analysis::histogram(series, 24).map_err(|e| e.to_string())?;
        archive.add_report(
            format!("{key}-histogram.svg"),
            Chart::Histogram(histogram).to_svg(),
        )?;
        let boxes = analysis::box_plots(&recording.series).map_err(|e| e.to_string())?;
        archive.add_report(format!("{key}-box.svg"), Chart::BoxPlot(boxes).to_svg())?;
        let overlay =
            analysis::overlay(&[recording], Alignment::Time, None).map_err(|e| e.to_string())?;
        archive.add_report(format!("{key}-time.svg"), Chart::Overlay(overlay).to_svg())?;
        archive.add_recording(format!("{key}.mf4"), raw)?;
    }
    for (us, number, detail) in replay_markers(paths)? {
        let mut event = crate::archive::ExperimentEvent::new(us, format!("标定 #{number}"));
        event.detail = detail;
        archive.add_event(event)?;
    }
    let dir = root.join(format!("report-{batch}"));
    archive.export(&dir)?;
    if !ExperimentArchive::verify(&dir)?.ok() {
        return Err(format!("回放报告校验失败，请检查 {}", dir.display()));
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_report_reopens_and_detects_tampering() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "openape-report-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        assert!(export_replay(&[], &root).is_err());
        let track =
            crate::recording::save_window(&root, "rpm", &[(0, 1.), (1000, 2.), (2000, 3.)])?;
        let dir = export_replay(&[track.path], &root)?;
        let archive = ExperimentArchive::open(&dir)?;
        assert!(archive.file("recordings/track-001.mf4").is_some());
        for chart in ["time", "box", "histogram"] {
            let svg = std::fs::read_to_string(dir.join(format!("report/track-001-{chart}.svg")))?;
            assert!(svg.contains("<svg"));
        }
        std::fs::write(dir.join("report/track-001-time.svg"), "edited")?;
        assert!(!ExperimentArchive::verify(&dir)?.ok());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
