//! 当前回放的本机快照。人工与协作入口共享同一个导出过程。
mod chart;
mod csv;
mod html;
mod pdf;
mod png;
mod support;

use crate::{
    analysis::{self, Alignment, Chart, Pairing, Recording, Series, Stats},
    archive::{ExperimentArchive, ExperimentEvent, ExperimentInfo},
    recording::reopen,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read as _,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_REPORT_RECORDINGS: usize = 20;
const MAX_REPORT_CHARTS: usize = 128;
const MAX_REPORT_SAMPLES: usize = 1_000_000;
const MAX_REPORT_BYTES: u64 = 64 * 1024 * 1024;

struct ReportTrack {
    key: String,
    source: String,
    channel: String,
    unit: String,
    series: Series,
    samples: usize,
    valid: usize,
    missing: usize,
    coverage: f64,
    first_time_us: Option<u64>,
    last_time_us: Option<u64>,
    gaps: usize,
    stats: Option<Stats>,
}

struct ReportChart {
    name: String,
    title: String,
    chart: Chart,
    svg: String,
}

struct ReportDocument {
    title: String,
    subtitle: String,
    batch: String,
    vehicle: String,
    condition: String,
    software_version: String,
    source_count: usize,
    total_samples: usize,
    total_valid: usize,
    total_missing: usize,
    tracks: Vec<ReportTrack>,
    charts: Vec<ReportChart>,
    events: Vec<(u64, u64, String)>,
}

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
    if paths.len() > MAX_REPORT_RECORDINGS {
        return Err(format!(
            "批量报告最多支持 {MAX_REPORT_RECORDINGS} 段录制，当前 {} 段；请分批导出",
            paths.len()
        ));
    }
    let mut total_bytes = 0u64;
    for path in paths {
        let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !meta.is_file()
            || !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("mf4"))
        {
            return Err("只能归档已打开的普通 MF4 文件".into());
        }
        total_bytes = total_bytes.saturating_add(meta.len());
        if total_bytes > MAX_REPORT_BYTES {
            return Err("回放快照超过 64 MiB，请先选择较短分段".into());
        }
    }
    let batch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos()
        .to_string();
    let mut archive =
        ExperimentArchive::new(ExperimentInfo::new("未指定车辆", "离线回放", &batch))?;
    let mut sample_total = 0usize;
    let mut tracks = Vec::with_capacity(paths.len());
    let mut charts = Vec::new();
    let mut recordings = Vec::with_capacity(paths.len());
    let mut marker_map = BTreeMap::new();

    for (index, path) in paths.iter().enumerate() {
        let raw =
            std::fs::read(path).map_err(|e| format!("读取录制 {} 失败：{e}", path.display()))?;
        let playback =
            reopen(path).map_err(|e| format!("重开录制 {} 失败：{e}", path.display()))?;
        let unchanged = file_matches(path, &raw)
            .map_err(|e| format!("校验录制 {} 失败：{e}", path.display()))?;
        if !unchanged {
            return Err("录制文件已改变，请重新打开".into());
        }

        let key = format!("track-{:03}", index + 1);
        let source = path
            .file_name()
            .map_or_else(|| key.clone(), |name| name.to_string_lossy().into_owned());
        let events = playback.events().map_err(|e| e.to_string())?;
        for event in &events {
            if let Ok(number) = event.name.parse::<u64>() {
                marker_map
                    .entry((number, event.comment.clone()))
                    .or_insert(event.timestamp_us);
            }
        }
        let event_anchor = events
            .iter()
            .filter(|event| event.name.parse::<u64>().is_ok())
            .map(|event| event.timestamp_us)
            .min()
            .or_else(|| events.iter().map(|event| event.timestamp_us).min());
        sample_total = add_sample_total(sample_total, playback.points.len())?;
        let series = Series::from_playback(&playback);
        drop(playback);
        let samples = series.points.len();
        let missing = series
            .points
            .iter()
            .filter(|(_, value)| !value.is_finite())
            .count();
        let valid = samples.saturating_sub(missing);
        let coverage = if samples == 0 {
            0.0
        } else {
            valid as f64 / samples as f64
        };
        let first_time_us = series.points.first().map(|point| point.0);
        let last_time_us = series.points.last().map(|point| point.0);
        let gaps = time_gap_count(&series.points);
        let stats = series.stats();
        let channel = series.id.clone();
        let unit = series.unit.clone();
        let track = ReportTrack {
            key: key.clone(),
            source,
            channel,
            unit,
            series,
            samples,
            valid,
            missing,
            coverage,
            first_time_us,
            last_time_us,
            gaps,
            stats,
        };
        let recording = Recording {
            name: key.clone(),
            series: vec![track.series.clone()],
            event_us: event_anchor,
        };

        let histogram =
            analysis::histogram(&track.series, 24).unwrap_or_else(|_| analysis::Histogram {
                id: track.series.id.clone(),
                unit: track.series.unit.clone(),
                bins: Vec::new(),
                total: valid,
                missing,
            });
        push_chart(
            &mut archive,
            &mut charts,
            format!("{key}-histogram"),
            format!("直方图 · {key} · {}", track.channel),
            Chart::Histogram(histogram),
        )?;
        let boxes = analysis::box_plots(std::slice::from_ref(&track.series)).unwrap_or_default();
        push_chart(
            &mut archive,
            &mut charts,
            format!("{key}-box"),
            format!("箱线图 · {key}"),
            Chart::BoxPlot(boxes),
        )?;
        let time_overlay =
            analysis::overlay(std::slice::from_ref(&recording), Alignment::Time, None)
                .map_err(|e| e.to_string())?;
        push_chart(
            &mut archive,
            &mut charts,
            format!("{key}-time"),
            format!("时间叠加 · {key}"),
            Chart::Overlay(time_overlay),
        )?;

        archive.add_recording(format!("{key}.mf4"), raw)?;
        recordings.push(recording);
        tracks.push(track);
    }

    if recordings.len() > 1 {
        let mut units = Vec::new();
        let mut seen_units = BTreeSet::new();
        for recording in &recordings {
            for series in &recording.series {
                let unit = series.unit.trim();
                if seen_units.insert(unit) {
                    units.push(unit.to_owned());
                }
            }
        }
        let multiple_units = units.len() > 1;
        for (group_index, unit) in units.into_iter().enumerate() {
            let unit_key = unit.as_str();
            let group = recordings
                .iter()
                .filter_map(|recording| {
                    let series = recording
                        .series
                        .iter()
                        .filter(|series| series.unit.trim() == unit_key)
                        .cloned()
                        .collect::<Vec<_>>();
                    if series.is_empty() {
                        None
                    } else {
                        Some(Recording {
                            name: recording.name.clone(),
                            series,
                            event_us: recording.event_us,
                        })
                    }
                })
                .collect::<Vec<_>>();
            let suffix = if multiple_units {
                format!("-{:02}", group_index + 1)
            } else {
                String::new()
            };
            let unit_label = if unit.is_empty() {
                "未声明"
            } else {
                unit.as_str()
            };
            let time_title = if multiple_units {
                format!("多录制按时间叠加 · 单位 {unit_label}")
            } else {
                "多录制按时间叠加".to_owned()
            };
            let time_overlay =
                analysis::overlay(&group, Alignment::Time, None).map_err(|e| e.to_string())?;
            push_chart(
                &mut archive,
                &mut charts,
                format!("all-time{suffix}"),
                time_title,
                Chart::Overlay(time_overlay),
            )?;
            if group.iter().all(|recording| recording.event_us.is_some()) {
                let event_title = if multiple_units {
                    format!("多录制按事件叠加 · 单位 {unit_label}")
                } else {
                    "多录制按事件叠加".to_owned()
                };
                let event_overlay =
                    analysis::overlay(&group, Alignment::Event, None).map_err(|e| e.to_string())?;
                push_chart(
                    &mut archive,
                    &mut charts,
                    format!("all-event{suffix}"),
                    event_title,
                    Chart::Overlay(event_overlay),
                )?;
            }
        }
        if let (Some(first), Some(second)) = (recordings.first(), recordings.get(1))
            && let (Some(x), Some(y)) = (first.series.first(), second.series.first())
        {
            let scatter = analysis::xy_scatter(x, y, Pairing::Exact);
            push_chart(
                &mut archive,
                &mut charts,
                "all-scatter".to_string(),
                format!("XY 散点 · {} vs {}", x.id, y.id),
                Chart::Scatter(scatter),
            )?;
            if let Ok(coverage) = analysis::condition_coverage(x, y, 8, 8, Pairing::Exact) {
                push_chart(
                    &mut archive,
                    &mut charts,
                    "all-coverage".to_string(),
                    format!("工况覆盖 · {} × {}", x.id, y.id),
                    Chart::Coverage(coverage),
                )?;
            }
        }
    }

    let mut markers = marker_map
        .into_iter()
        .map(|((number, detail), time)| (time, number, detail))
        .collect::<Vec<_>>();
    markers.sort_unstable();
    for (time_us, number, detail) in &markers {
        let mut event = ExperimentEvent::new(*time_us, format!("标定 #{number}"));
        event.detail = detail.clone();
        archive.add_event(event)?;
    }

    let total_valid = tracks.iter().map(|track| track.valid).sum();
    let total_missing = tracks.iter().map(|track| track.missing).sum();
    let mut report = ReportDocument {
        title: "回放离线分析报告".to_owned(),
        subtitle: "离线回放".to_owned(),
        batch: batch.clone(),
        vehicle: archive.info.vehicle.clone(),
        condition: archive.info.condition.clone(),
        software_version: archive.info.software_version.clone(),
        source_count: paths.len(),
        total_samples: sample_total,
        total_valid,
        total_missing,
        tracks,
        charts,
        events: markers,
    };
    archive.add_report("report.html", html::render(&report).into_bytes())?;
    archive.add_report("report.png", png::render_report(&report))?;
    archive.add_report("report.pdf", pdf::render_report(&report))?;
    archive.add_report("report.csv", csv::render_data(&report).into_bytes())?;
    archive.add_report("summary.csv", csv::render_summary(&report).into_bytes())?;
    while let Some(chart) = report.charts.pop() {
        archive.add_report(format!("{}.svg", chart.name), chart.svg.into_bytes())?;
    }

    let dir = root.join(format!("report-{batch}"));
    archive.export(&dir)?;
    if !ExperimentArchive::verify(&dir)?.ok() {
        return Err(format!("回放报告校验失败，请检查 {}", dir.display()));
    }
    Ok(dir)
}

fn file_matches(path: &Path, expected: &[u8]) -> std::io::Result<bool> {
    let mut file = std::fs::File::open(path)?;
    let mut buffer = [0u8; 8192];
    let mut offset = 0usize;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(offset == expected.len());
        }
        let Some(end) = offset.checked_add(read) else {
            return Ok(false);
        };
        let Some(expected_slice) = expected.get(offset..end) else {
            return Ok(false);
        };
        if &buffer[..read] != expected_slice {
            return Ok(false);
        }
        offset = end;
    }
}

fn add_sample_total(total: usize, samples: usize) -> Result<usize, String> {
    let next = total.saturating_add(samples);
    if next > MAX_REPORT_SAMPLES {
        return Err(format!(
            "报告样本总数超过上限 {MAX_REPORT_SAMPLES}，请缩短录制或分批导出"
        ));
    }
    Ok(next)
}

fn ensure_chart_budget(count: usize) -> Result<(), String> {
    if count >= MAX_REPORT_CHARTS {
        return Err(format!(
            "报告图表数量超过上限 {MAX_REPORT_CHARTS}，请减少录制段数或分批导出"
        ));
    }
    Ok(())
}

fn push_chart(
    archive: &mut ExperimentArchive,
    charts: &mut Vec<ReportChart>,
    name: String,
    title: String,
    chart: Chart,
) -> Result<(), String> {
    ensure_chart_budget(charts.len())?;
    let svg = chart.to_svg();
    archive.add_report(format!("{name}.png"), png::render_chart(&chart))?;
    charts.push(ReportChart {
        name,
        title,
        chart,
        svg,
    });
    Ok(())
}

fn time_gap_count(points: &[(u64, f64)]) -> usize {
    let mut intervals = points
        .windows(2)
        .filter_map(|pair| pair[1].0.checked_sub(pair[0].0).filter(|&gap| gap > 0))
        .collect::<Vec<_>>();
    if intervals.is_empty() {
        return 0;
    }
    intervals.sort_unstable();
    let typical = intervals[(intervals.len() - 1) / 2] as f64;
    let threshold = typical * 3.0;
    points
        .windows(2)
        .filter(|pair| (pair[1].0.saturating_sub(pair[0].0) as f64) > threshold)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::{Event, save_window_with_events, save_window_with_unit};

    #[test]
    fn replay_report_reopens_and_detects_tampering() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "openape-report-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        assert!(export_replay(&[], &root).is_err());
        let track = save_window_with_unit(&root, "rpm", &[(0, 1.), (1000, 2.), (2000, 3.)], "rpm")?;
        let dir = export_replay(&[track.path], &root)?;
        let archive = ExperimentArchive::open(&dir)?;
        assert!(archive.file("recordings/track-001.mf4").is_some());
        assert!(archive.file("report/report.html").is_some());
        assert!(archive.file("report/report.png").is_some());
        assert!(archive.file("report/report.pdf").is_some());
        assert!(archive.file("report/report.csv").is_some());
        assert!(archive.file("report/summary.csv").is_some());
        for chart in ["time", "box", "histogram"] {
            let svg = std::fs::read_to_string(dir.join(format!("report/track-001-{chart}.svg")))?;
            assert!(svg.contains("<svg"));
            let png = std::fs::read(dir.join(format!("report/track-001-{chart}.png")))?;
            assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        }
        let html = std::fs::read_to_string(dir.join("report/report.html"))?;
        assert!(html.contains("data-openape-template=\"replay-report\""));
        assert!(html.contains("[rpm]"));
        assert!(html.contains("report.pdf"));
        let pdf = std::fs::read(dir.join("report/report.pdf"))?;
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(pdf.windows(4).any(|window| window == b"xref"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let overview = std::fs::read(dir.join("report/report.png"))?;
        assert!(overview.starts_with(b"\x89PNG\r\n\x1a\n"));
        let data_csv = std::fs::read_to_string(dir.join("report/report.csv"))?;
        assert!(data_csv.contains("unit_readable"));
        assert!(data_csv.contains(",rpm,rpm,"));
        let summary_csv = std::fs::read_to_string(dir.join("report/summary.csv"))?;
        assert!(summary_csv.contains("coverage_percent"));
        assert!(summary_csv.contains("100.0%"));
        std::fs::write(dir.join("report/track-001-time.svg"), "edited")?;
        assert!(!ExperimentArchive::verify(&dir)?.ok());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn multi_recording_report_aligns_events_and_marks_undeclared_units()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "openape-report-multi-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let first = save_window_with_events(
            &root,
            "xcp:rpm",
            &[(0, 1000.), (1_000_000, 2000.)],
            "rpm",
            &[Event::marker(250, "1").with_comment("first")],
        )?;
        let second = save_window_with_events(
            &root,
            "can:speed",
            &[(0, 10.), (1_000_000, 20.)],
            "",
            &[Event::marker(250, "2").with_comment("second")],
        )?;
        let dir = export_replay(&[first.path, second.path], &root)?;
        for chart in [
            "all-time-01",
            "all-time-02",
            "all-event-01",
            "all-event-02",
            "all-scatter",
            "all-coverage",
            "track-002-histogram",
        ] {
            assert!(dir.join(format!("report/{chart}.svg")).is_file());
            assert!(dir.join(format!("report/{chart}.png")).is_file());
        }
        assert!(!dir.join("report/all-time.svg").exists());
        assert!(!dir.join("report/all-event.svg").exists());
        let time_first = std::fs::read_to_string(dir.join("report/all-time-01.svg"))?;
        assert!(time_first.contains("track-001"));
        assert!(time_first.contains("[rpm]"));
        assert!(!time_first.contains("track-002"));
        assert!(!time_first.contains("未声明"));
        let time_second = std::fs::read_to_string(dir.join("report/all-time-02.svg"))?;
        assert!(time_second.contains("track-002"));
        assert!(!time_second.contains("track-001"));
        assert!(!time_second.contains("[rpm]"));
        let summary = std::fs::read_to_string(dir.join("report/summary.csv"))?;
        assert!(summary.contains("can:speed,,未声明,"));
        let archive = ExperimentArchive::open(&dir)?;
        assert!(archive.events.iter().any(|event| event.kind == "标定 #1"));
        assert!(archive.events.iter().any(|event| event.kind == "标定 #2"));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn same_unit_recordings_keep_combined_overlay() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "openape-report-same-unit-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let first = save_window_with_events(
            &root,
            "xcp:rpm",
            &[(0, 1000.), (1_000_000, 2000.)],
            "rpm",
            &[Event::marker(250, "1")],
        )?;
        let second = save_window_with_events(
            &root,
            "can:rpm",
            &[(0, 1500.), (1_000_000, 2500.)],
            "rpm",
            &[Event::marker(250, "2")],
        )?;
        let dir = export_replay(&[first.path, second.path], &root)?;
        for chart in ["all-time", "all-event"] {
            assert!(dir.join(format!("report/{chart}.svg")).is_file());
            assert!(dir.join(format!("report/{chart}.png")).is_file());
        }
        assert!(!dir.join("report/all-time-01.svg").exists());
        let overlay = std::fs::read_to_string(dir.join("report/all-time.svg"))?;
        assert!(overlay.contains("track-001"));
        assert!(overlay.contains("track-002"));
        assert!(overlay.contains("[rpm]"));
        assert!(!overlay.contains("未声明"));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn report_limits_fail_with_actionable_messages() {
        let root = std::env::temp_dir().join(format!(
            "openape-report-limits-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir(&root).expect("temp dir");
        let paths = (0..=MAX_REPORT_RECORDINGS)
            .map(|index| root.join(format!("track-{index}.mf4")))
            .collect::<Vec<_>>();
        let error = export_replay(&paths, &root).expect_err("batch limit");
        assert!(error.contains("批量报告最多支持"));
        assert!(error.contains("分批导出"));
        let error = add_sample_total(MAX_REPORT_SAMPLES, 1).expect_err("sample limit");
        assert!(error.contains("样本总数超过上限"));
        assert_eq!(add_sample_total(0, 10).expect("sample budget"), 10);
        let error = ensure_chart_budget(MAX_REPORT_CHARTS).expect_err("chart limit");
        assert!(error.contains("图表数量超过上限"));
        assert!(ensure_chart_budget(MAX_REPORT_CHARTS - 1).is_ok());
        std::fs::remove_dir_all(root).expect("cleanup");
    }
}
