//! 当前回放的本机快照。人工与协作入口共享同一个导出过程。
mod chart;
mod csv;
mod html;
mod maps;
mod pdf;
mod png;
mod support;

use crate::{
    analysis::{self, AlignedSeries, Alignment, Chart, Pairing, Recording, Series, SeriesSummary},
    archive::{ExperimentArchive, ExperimentEvent, ExperimentInfo},
    recording::{Event, reopen},
};
use openape_format_mf4::{EVENT_CAUSE_TOOL, EVENT_TYPE_MARKER};
use std::{
    collections::BTreeMap,
    io::Read as _,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_REPORT_RECORDINGS: usize = 20;
const MAX_REPORT_CHARTS: usize = 128;
const MAX_REPORT_SAMPLES: usize = 1_000_000;
const MAX_REPORT_BYTES: u64 = 64 * 1024 * 1024;
const ORIGINAL_TIME_BASIS: &str = "original_time";

struct ReportTrack {
    key: String,
    source: String,
    series: Series,
    summary: SeriesSummary,
    gaps: usize,
}

struct ReportChart {
    name: String,
    title: String,
    chart: Chart,
    svg: String,
    coordinate: Option<CoordinateBasis>,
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

struct PreparedReport {
    archive: ExperimentArchive,
    report: ReportDocument,
    batch: String,
}

impl ReportDocument {
    fn analysis_json(&self) -> Result<String, String> {
        let mut chart_kinds = BTreeMap::<&'static str, usize>::new();
        for chart in &self.charts {
            *chart_kinds.entry(chart_kind(&chart.chart)).or_default() += 1;
        }
        let tracks = self
            .tracks
            .iter()
            .map(|track| {
                serde_json::json!({
                    "key": &track.key,
                    "samples": track.summary.samples,
                    "valid": track.summary.valid,
                    "missing": track.summary.missing,
                    "gaps": track.gaps,
                    "first_time_us": track.summary.first_time_us,
                    "last_time_us": track.summary.last_time_us,
                })
            })
            .collect::<Vec<_>>();
        let value = serde_json::json!({
            "schema_version": 1,
            "kind": "replay_analysis",
            "read_only": true,
            "recordings": self.source_count,
            "samples": {
                "total": self.total_samples,
                "valid": self.total_valid,
                "missing": self.total_missing,
            },
            "tracks": tracks,
            "charts": {
                "total": self.charts.len(),
                "kinds": chart_kinds,
            },
            "events": {
                "total": self.events.len(),
            },
            "limits": {
                "recordings": MAX_REPORT_RECORDINGS,
                "bytes": MAX_REPORT_BYTES,
                "samples": MAX_REPORT_SAMPLES,
                "charts": MAX_REPORT_CHARTS,
            },
        });
        serde_json::to_string(&value).map_err(|error| error.to_string())
    }
}

fn chart_kind(chart: &Chart) -> &'static str {
    match chart {
        Chart::Overlay(_) => "overlay",
        Chart::Scatter(_) => "scatter",
        Chart::Histogram(_) => "histogram",
        Chart::BoxPlot(_) => "box_plot",
        Chart::Heatmap(_) => "heatmap",
        Chart::Contours { .. } => "contours",
        Chart::Surface { .. } => "surface",
        Chart::Coverage(_) => "coverage",
        Chart::Comparison(_) => "comparison",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct EventIdentity {
    name: String,
    comment: String,
    event_type: u8,
    cause: u8,
}

impl EventIdentity {
    fn from_event(event: &Event) -> Self {
        Self {
            name: event.name.clone(),
            comment: event.comment.clone(),
            event_type: event.event_type,
            cause: event.cause,
        }
    }

    fn is_explicit(&self) -> bool {
        !self.name.trim().is_empty() || !self.comment.trim().is_empty()
    }

    fn label(&self) -> String {
        let name = if self.name.trim().is_empty() {
            "未命名事件"
        } else {
            self.name.trim()
        };
        let mut label = name.to_owned();
        if !self.comment.trim().is_empty() {
            label.push_str(" · ");
            label.push_str(self.comment.trim());
        }
        if self.event_type != EVENT_TYPE_MARKER || self.cause != EVENT_CAUSE_TOOL {
            label.push_str(&format!(
                " · 类型 {} · 原因 {}",
                self.event_type, self.cause
            ));
        }
        label
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CoordinateBasis {
    OriginalTime,
    AlignedStart,
    AlignedEvent(EventIdentity),
}

impl CoordinateBasis {
    fn label(&self) -> String {
        match self {
            Self::OriginalTime => "原始时标（各录制未重定零）".to_owned(),
            Self::AlignedStart => "对齐坐标（各录制首点=0）".to_owned(),
            Self::AlignedEvent(identity) => {
                format!("对齐坐标（事件 {} = 0）", identity.label())
            }
        }
    }

    fn svg_axis_label(&self) -> &'static str {
        match self {
            Self::OriginalTime => "原始时标 [s]",
            Self::AlignedStart | Self::AlignedEvent(_) => "对齐坐标 [s]",
        }
    }
}

struct ReportRecording {
    name: String,
    series: Series,
    events: Vec<Event>,
}

impl ReportRecording {
    fn analysis_recording(&self, event_us: Option<u64>) -> Recording {
        Recording {
            name: self.name.clone(),
            series: vec![self.series.clone()],
            event_us,
        }
    }

    fn event_anchors(&self) -> BTreeMap<EventIdentity, u64> {
        let mut anchors: BTreeMap<EventIdentity, u64> = BTreeMap::new();
        for event in &self.events {
            let identity = EventIdentity::from_event(event);
            if !identity.is_explicit() {
                continue;
            }
            anchors
                .entry(identity)
                .and_modify(|time| *time = (*time).min(event.timestamp_us))
                .or_insert(event.timestamp_us);
        }
        anchors
    }
}

/// 多轨重复记录同一标记时只显示一次。
pub fn replay_markers(paths: &[PathBuf]) -> Result<Vec<(u64, u64, String)>, String> {
    replay_markers_with_cause(paths).map(|markers| {
        markers
            .into_iter()
            .map(|(time_us, number, detail, _)| (time_us, number, detail))
            .collect()
    })
}

/// 回放标记并保留 MF4 中的事件来源原因。
pub fn replay_markers_with_cause(paths: &[PathBuf]) -> Result<Vec<(u64, u64, String, u8)>, String> {
    let mut events = std::collections::BTreeMap::new();
    for path in paths {
        let reader = openape_format_mf4::Reader::open(path).map_err(|e| e.to_string())?;
        for event in reader.events().map_err(|e| e.to_string())? {
            let (number, detail) = match event.name.parse::<u64>() {
                Ok(0) => continue,
                Ok(number) => (number, event.comment),
                Err(_) if event.name == "失败" || event.name == "回滚" => {
                    (0, format!("{} · {}", event.name, event.comment))
                }
                Err(_) => continue,
            };
            events
                .entry((
                    number,
                    detail,
                    event.cause,
                    (number == 0).then_some(event.timestamp_us),
                ))
                .or_insert(event.timestamp_us);
        }
    }
    let mut result = events
        .into_iter()
        .map(|((number, detail, cause, _), time)| (time, number, detail, cause))
        .collect::<Vec<_>>();
    result.sort_unstable();
    Ok(result)
}

/// 从用户已打开的 MF4 构建离线报告模型，不写文件。
fn prepare_replay(paths: &[PathBuf]) -> Result<PreparedReport, String> {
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
        sample_total = add_sample_total(sample_total, playback.points.len())?;
        let series = Series::from_playback(&playback);
        drop(playback);
        let summary = series.summary();
        let gaps = time_gap_count(&series.points);
        let track = ReportTrack {
            key: key.clone(),
            source,
            series: series.clone(),
            summary: summary.clone(),
            gaps,
        };

        let histogram =
            analysis::histogram(&track.series, 24).unwrap_or_else(|_| analysis::Histogram {
                id: track.series.id.clone(),
                unit: track.series.unit.clone(),
                bins: Vec::new(),
                total: summary.valid,
                missing: summary.missing,
            });
        push_chart(
            &mut archive,
            &mut charts,
            format!("{key}-histogram"),
            format!("直方图 · {key} · {}", summary.id),
            Chart::Histogram(histogram),
            None,
        )?;
        let boxes = analysis::box_plots(std::slice::from_ref(&track.series)).unwrap_or_default();
        if !boxes.is_empty() {
            push_chart(
                &mut archive,
                &mut charts,
                format!("{key}-box"),
                format!("箱线图 · {key} · {}", summary.id),
                Chart::BoxPlot(boxes),
                None,
            )?;
        }
        let time_recording = Recording {
            name: key.clone(),
            series: vec![track.series.clone()],
            event_us: None,
        };
        let time_overlay =
            analysis::overlay(std::slice::from_ref(&time_recording), Alignment::Time, None)
                .map_err(|e| e.to_string())?;
        push_chart(
            &mut archive,
            &mut charts,
            format!("{key}-time"),
            format!("原始时标曲线 · {key} · {}", summary.id),
            Chart::Overlay(time_overlay),
            Some(CoordinateBasis::OriginalTime),
        )?;

        archive.add_recording(format!("{key}.mf4"), raw)?;
        recordings.push(ReportRecording {
            name: key,
            series,
            events,
        });
        tracks.push(track);
    }

    if recordings.len() > 1 {
        let mut unit_groups: Vec<(String, Vec<&ReportRecording>)> = Vec::new();
        for recording in &recordings {
            let unit = recording.series.unit.trim().to_owned();
            if let Some((_, group)) = unit_groups
                .iter_mut()
                .find(|(existing, _)| existing == &unit)
            {
                group.push(recording);
            } else {
                unit_groups.push((unit, vec![recording]));
            }
        }
        let multiple_units = unit_groups.len() > 1;
        for (group_index, (unit, members)) in unit_groups.iter().enumerate() {
            let group = members
                .iter()
                .map(|recording| recording.analysis_recording(None))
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
                format!("原始时标叠加 · 单位 {unit_label}")
            } else {
                "原始时标叠加".to_owned()
            };
            let time_overlay =
                analysis::overlay(&group, Alignment::Time, None).map_err(|e| e.to_string())?;
            push_chart(
                &mut archive,
                &mut charts,
                format!("all-time{suffix}"),
                time_title,
                Chart::Overlay(time_overlay),
                Some(CoordinateBasis::OriginalTime),
            )?;
            if group.len() > 1 {
                let event_title = if multiple_units {
                    format!("首点对齐叠加 · 单位 {unit_label}")
                } else {
                    "首点对齐叠加".to_owned()
                };
                let start_overlay =
                    analysis::overlay(&group, Alignment::Start, None).map_err(|e| e.to_string())?;
                push_chart(
                    &mut archive,
                    &mut charts,
                    format!("all-start{suffix}"),
                    event_title,
                    Chart::Overlay(start_overlay),
                    Some(CoordinateBasis::AlignedStart),
                )?;
            }
        }

        let mut event_groups: Vec<(String, EventIdentity, Vec<Recording>)> = Vec::new();
        for recording in &recordings {
            let unit = recording.series.unit.trim().to_owned();
            for (identity, anchor) in recording.event_anchors() {
                if let Some((_, _, group)) =
                    event_groups
                        .iter_mut()
                        .find(|(group_unit, group_identity, _)| {
                            group_unit == &unit && group_identity == &identity
                        })
                {
                    group.push(recording.analysis_recording(Some(anchor)));
                } else {
                    event_groups.push((
                        unit.clone(),
                        identity,
                        vec![recording.analysis_recording(Some(anchor))],
                    ));
                }
            }
        }
        let event_groups = event_groups
            .into_iter()
            .filter(|(_, _, group)| group.len() > 1)
            .collect::<Vec<_>>();
        let multiple_events = event_groups.len() > 1;
        for (index, (unit, identity, group)) in event_groups.into_iter().enumerate() {
            let suffix = if multiple_events {
                format!("-{:02}", index + 1)
            } else {
                String::new()
            };
            let unit_label = if unit.is_empty() {
                "未声明"
            } else {
                unit.as_str()
            };
            let event_overlay =
                analysis::overlay(&group, Alignment::Event, None).map_err(|e| e.to_string())?;
            push_chart(
                &mut archive,
                &mut charts,
                format!("all-event{suffix}"),
                format!("事件对齐叠加 · 单位 {unit_label} · {}", identity.label()),
                Chart::Overlay(event_overlay),
                Some(CoordinateBasis::AlignedEvent(identity)),
            )?;
        }

        if let (Some(first), Some(second)) = (recordings.first(), recordings.get(1)) {
            push_pair_charts(&mut archive, &mut charts, first, second)?;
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

    let total_valid = tracks.iter().map(|track| track.summary.valid).sum();
    let total_missing = tracks.iter().map(|track| track.summary.missing).sum();
    let report = ReportDocument {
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
    Ok(PreparedReport {
        archive,
        report,
        batch,
    })
}

/// 只读返回与导出共用的离线分析脱敏摘要，不创建文件或目录。
pub fn replay_analysis(paths: &[PathBuf]) -> Result<String, String> {
    prepare_replay(paths)?.report.analysis_json()
}

/// 从用户已打开的 MF4 生成自包含离线报告。仅在校验通过后返回路径。
pub fn export_replay(paths: &[PathBuf], root: &Path) -> Result<PathBuf, String> {
    let PreparedReport {
        mut archive,
        mut report,
        batch,
    } = prepare_replay(paths)?;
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
    coordinate: Option<CoordinateBasis>,
) -> Result<(), String> {
    ensure_chart_budget(charts.len())?;
    let description = chart::describe(&chart);
    let svg = report_svg(
        chart.svg_with_comparison_title("录制均值对比"),
        &chart,
        coordinate.as_ref(),
        description.coverage,
    );
    archive.add_report(
        format!("{name}.png"),
        png::render_chart(&chart, coordinate.as_ref()),
    )?;
    charts.push(ReportChart {
        name,
        title,
        chart,
        svg,
        coordinate,
    });
    Ok(())
}

fn report_svg(
    mut svg: String,
    chart: &Chart,
    coordinate: Option<&CoordinateBasis>,
    coverage: chart::CoverageRatio,
) -> String {
    if let Some(coordinate) = coordinate
        && matches!(chart, Chart::Overlay(_))
    {
        svg = svg.replace("相对时间 [s]", coordinate.svg_axis_label());
    }
    let coverage_text = format!("覆盖率 {}", chart::coverage_label(coverage));
    let mut detail = support::html_escape(&coverage_text);
    let mut subtitle = String::new();
    if let Some(coordinate) = coordinate {
        let coordinate_label = coordinate.label();
        detail = format!(
            "坐标: {} · {}",
            support::html_escape(&coordinate_label),
            detail
        );
        subtitle = format!(
            r##"<text x="480" y="54" text-anchor="middle" font-size="10" fill="#6b7280">{}</text>"##,
            support::html_escape(&support::truncate_chars(&coordinate_label, 72))
        );
    }
    let overlay = format!(
        r##"<desc>{detail}</desc>{subtitle}<text x="922" y="522" text-anchor="end" font-size="11" fill="#4b5563">{}</text>"##,
        support::html_escape(&coverage_text)
    );
    if let Some(index) = svg.rfind("</svg>") {
        svg.insert_str(index, &overlay);
    } else {
        svg.push_str(&overlay);
    }
    svg
}

fn push_pair_charts(
    archive: &mut ExperimentArchive,
    charts: &mut Vec<ReportChart>,
    first: &ReportRecording,
    second: &ReportRecording,
) -> Result<(), String> {
    let x = &first.series;
    let y = &second.series;
    let scatter = analysis::xy_scatter(x, y, Pairing::Exact);
    push_chart(
        archive,
        charts,
        "all-scatter".to_owned(),
        format!("XY 散点 · 原始时标配对 · {} vs {}", x.id, y.id),
        Chart::Scatter(scatter),
        Some(CoordinateBasis::OriginalTime),
    )?;
    if let Ok(coverage) = analysis::condition_coverage(x, y, 8, 8, Pairing::Exact) {
        push_coverage_family(
            archive,
            charts,
            coverage,
            "all",
            "原始时标配对",
            &CoordinateBasis::OriginalTime,
        )?;
    }

    let first_start = align_recording(first, Alignment::Start, None)?;
    let second_start = align_recording(second, Alignment::Start, None)?;
    let scatter_start = analysis::xy_scatter_aligned(&first_start, &second_start, Pairing::Exact);
    push_chart(
        archive,
        charts,
        "all-start-scatter".to_owned(),
        format!("XY 散点 · 首点对齐配对 · {} vs {}", x.id, y.id),
        Chart::Scatter(scatter_start),
        Some(CoordinateBasis::AlignedStart),
    )?;
    if let Ok(coverage) =
        analysis::condition_coverage_aligned(&first_start, &second_start, 8, 8, Pairing::Exact)
    {
        push_coverage_family(
            archive,
            charts,
            coverage,
            "all-start",
            "首点对齐配对",
            &CoordinateBasis::AlignedStart,
        )?;
    }
    push_comparison_chart(archive, charts, &first_start, &second_start)?;

    if let Some((identity, first_event, second_event)) = shared_event(first, second) {
        let first_event = align_recording(first, Alignment::Event, Some(first_event))?;
        let second_event = align_recording(second, Alignment::Event, Some(second_event))?;
        let scatter_event =
            analysis::xy_scatter_aligned(&first_event, &second_event, Pairing::Exact);
        push_chart(
            archive,
            charts,
            "all-event-scatter".to_owned(),
            format!(
                "XY 散点 · 事件对齐配对（{}） · {} vs {}",
                identity.label(),
                x.id,
                y.id
            ),
            Chart::Scatter(scatter_event),
            Some(CoordinateBasis::AlignedEvent(identity.clone())),
        )?;
        if let Ok(coverage) =
            analysis::condition_coverage_aligned(&first_event, &second_event, 8, 8, Pairing::Exact)
        {
            let coordinate = CoordinateBasis::AlignedEvent(identity.clone());
            push_coverage_family(
                archive,
                charts,
                coverage,
                "all-event",
                &format!("事件对齐配对（{}）", identity.label()),
                &coordinate,
            )?;
        }
    }
    Ok(())
}

fn push_coverage_family(
    archive: &mut ExperimentArchive,
    charts: &mut Vec<ReportChart>,
    coverage: analysis::Coverage,
    prefix: &str,
    context: &str,
    coordinate: &CoordinateBasis,
) -> Result<(), String> {
    let pair = format!("{} × {}", coverage.x_id, coverage.y_id);
    let map = maps::density_map(&coverage)?;
    push_chart(
        archive,
        charts,
        format!("{prefix}-coverage"),
        format!("工况覆盖 · {context} · {pair}"),
        Chart::Coverage(coverage),
        Some(coordinate.clone()),
    )?;
    push_chart(
        archive,
        charts,
        format!("{prefix}-density"),
        format!("样本密度热力图 · {context} · {pair}"),
        Chart::Heatmap(map.clone()),
        Some(coordinate.clone()),
    )?;
    let levels = maps::contour_levels(&map);
    if !levels.is_empty() {
        let contours = analysis::contour_chart(&map, &levels).map_err(|error| error.to_string())?;
        push_chart(
            archive,
            charts,
            format!("{prefix}-density-contours"),
            format!("样本密度等高线 · {context} · {pair}"),
            contours,
            Some(coordinate.clone()),
        )?;
    }
    let surface =
        analysis::surface_chart(&map, maps::SURFACE_AZIMUTH_DEG, maps::SURFACE_ELEVATION_DEG)
            .map_err(|error| error.to_string())?;
    push_chart(
        archive,
        charts,
        format!("{prefix}-density-surface"),
        format!("样本密度三维图 · {context} · {pair}"),
        surface,
        Some(coordinate.clone()),
    )?;
    Ok(())
}

fn push_comparison_chart(
    archive: &mut ExperimentArchive,
    charts: &mut Vec<ReportChart>,
    before: &AlignedSeries,
    after: &AlignedSeries,
) -> Result<(), String> {
    let Some((before_map, after_map)) = maps::comparison_maps(before, after, maps::COMPARISON_BINS)
    else {
        return Ok(());
    };
    let comparison =
        analysis::compare_maps(&before_map, &after_map, 0.0).map_err(|error| error.to_string())?;
    if comparison.compared == 0 {
        return Ok(());
    }
    push_chart(
        archive,
        charts,
        "all-comparison".to_owned(),
        format!(
            "录制均值对比 · 同通道首点对齐均值 · {} → {}",
            before.recording, after.recording
        ),
        Chart::Comparison(comparison),
        Some(CoordinateBasis::AlignedStart),
    )
}

fn align_recording(
    recording: &ReportRecording,
    alignment: Alignment,
    event_us: Option<u64>,
) -> Result<AlignedSeries, String> {
    let source = recording.analysis_recording(event_us);
    analysis::align(std::slice::from_ref(&source), alignment)
        .map_err(|error| error.to_string())?
        .pop()
        .ok_or_else(|| "对齐结果为空".to_owned())
}

fn shared_event(
    first: &ReportRecording,
    second: &ReportRecording,
) -> Option<(EventIdentity, u64, u64)> {
    let second_events = second.event_anchors();
    first
        .event_anchors()
        .into_iter()
        .find_map(|(identity, first_us)| {
            second_events
                .get(&identity)
                .copied()
                .map(|second_us| (identity, first_us, second_us))
        })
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
    use openape_format_mf4::EVENT_CAUSE_USER;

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
        assert!(html.contains("100.0%（3/3）"));
        assert!(html.contains("report.pdf"));
        let time_svg = std::fs::read_to_string(dir.join("report/track-001-time.svg"))?;
        assert!(time_svg.contains("原始时标 [s]"));
        assert!(!time_svg.contains("相对时间 [s]"));
        assert!(time_svg.contains("覆盖率 100.0%（3/3）"));
        let pdf = std::fs::read(dir.join("report/report.pdf"))?;
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(pdf.windows(4).any(|window| window == b"xref"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        assert!(pdf.windows(3).any(|window| window == b"3/3"));
        let overview = std::fs::read(dir.join("report/report.png"))?;
        assert!(overview.starts_with(b"\x89PNG\r\n\x1a\n"));
        let data_csv = std::fs::read_to_string(dir.join("report/report.csv"))?;
        assert!(data_csv.contains("unit_readable"));
        assert!(data_csv.contains(",rpm,rpm,"));
        assert!(data_csv.contains("time_basis"));
        assert!(data_csv.contains(",original_time\n"));
        let summary_csv = std::fs::read_to_string(dir.join("report/summary.csv"))?;
        assert!(summary_csv.contains("coverage_percent"));
        assert!(summary_csv.contains("coverage_numerator,coverage_denominator,time_basis"));
        assert!(summary_csv.contains("100.0%"));
        assert!(summary_csv.contains(",3,3,original_time\n"));
        std::fs::write(dir.join("report/track-001-time.svg"), "edited")?;
        assert!(!ExperimentArchive::verify(&dir)?.ok());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn replay_analysis_is_bounded_read_only_and_omits_paths_text_and_units()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "openape-analysis-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let first = save_window_with_events(
            &root,
            "xcp:secret-channel",
            &[(0, 1000.), (1_000_000, 2000.)],
            "secret-unit",
            &[Event::marker(250, "7").with_comment("private-comment")],
        )?;
        let second = save_window_with_events(
            &root,
            "xcp:secret-channel",
            &[(0, 10.), (1_000_000, 20.)],
            "secret-unit",
            &[Event::marker(250, "7").with_comment("private-comment")],
        )?;
        let before = std::fs::read_dir(&root)?.count();
        assert!(replay_analysis(&[]).is_err());
        let text = replay_analysis(&[first.path.clone(), second.path])?;
        assert_eq!(std::fs::read_dir(&root)?.count(), before);
        let value: serde_json::Value = serde_json::from_str(&text)?;
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["kind"], "replay_analysis");
        assert_eq!(value["read_only"], true);
        assert_eq!(value["recordings"], 2);
        assert_eq!(value["samples"]["total"], 4);
        assert_eq!(value["samples"]["valid"], 4);
        assert_eq!(value["samples"]["missing"], 0);
        let tracks = value["tracks"].as_array().ok_or("tracks")?;
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0]["key"], "track-001");
        assert_eq!(tracks[1]["key"], "track-002");
        assert_eq!(value["events"]["total"], 1);
        assert!(value["charts"]["total"].as_u64().is_some_and(|n| n >= 8));
        for kind in ["overlay", "histogram", "comparison"] {
            assert!(
                value["charts"]["kinds"][kind]
                    .as_u64()
                    .is_some_and(|n| n > 0),
                "缺少图表类型 {kind}: {text}"
            );
        }
        let root_text = root.to_string_lossy().into_owned();
        for hidden in [
            root_text.as_str(),
            "window.mf4",
            "xcp:secret-channel",
            "secret-unit",
            "private-comment",
        ] {
            assert!(!text.contains(hidden), "摘要泄露 {hidden}: {text}");
        }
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
            "all-scatter",
            "all-coverage",
            "all-density",
            "all-start-scatter",
            "all-start-coverage",
            "all-start-density",
            "track-002-histogram",
        ] {
            assert!(dir.join(format!("report/{chart}.svg")).is_file());
            assert!(dir.join(format!("report/{chart}.png")).is_file());
        }
        assert!(!dir.join("report/all-time.svg").exists());
        assert!(!dir.join("report/all-event.svg").exists());
        assert!(!dir.join("report/all-event-01.svg").exists());
        assert!(!dir.join("report/all-event-scatter.svg").exists());
        assert!(!dir.join("report/all-comparison.svg").exists());
        let time_first = std::fs::read_to_string(dir.join("report/all-time-01.svg"))?;
        assert!(time_first.contains("track-001"));
        assert!(time_first.contains("[rpm]"));
        assert!(time_first.contains("原始时标 [s]"));
        assert!(!time_first.contains("track-002"));
        assert!(!time_first.contains("未声明"));
        let time_second = std::fs::read_to_string(dir.join("report/all-time-02.svg"))?;
        assert!(time_second.contains("track-002"));
        assert!(time_second.contains("原始时标 [s]"));
        assert!(!time_second.contains("track-001"));
        assert!(!time_second.contains("[rpm]"));
        let scatter = std::fs::read_to_string(dir.join("report/all-scatter.svg"))?;
        assert!(scatter.contains("原始时标"));
        assert!(scatter.contains("覆盖率 100.0%（4/4）"));
        let start_scatter = std::fs::read_to_string(dir.join("report/all-start-scatter.svg"))?;
        assert!(start_scatter.contains("对齐坐标"));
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
            &[Event::marker(250, "1")
                .with_comment("same")
                .with_cause(EVENT_CAUSE_USER)],
        )?;
        let dir = export_replay(&[first.path, second.path], &root)?;
        for chart in [
            "all-time",
            "all-start",
            "all-scatter",
            "all-coverage",
            "all-start-scatter",
            "all-start-coverage",
        ] {
            assert!(dir.join(format!("report/{chart}.svg")).is_file());
            assert!(dir.join(format!("report/{chart}.png")).is_file());
        }
        assert!(!dir.join("report/all-time-01.svg").exists());
        assert!(!dir.join("report/all-event.svg").exists());
        assert!(!dir.join("report/all-event-scatter.svg").exists());
        assert!(!dir.join("report/all-comparison.svg").exists());
        let overlay = std::fs::read_to_string(dir.join("report/all-time.svg"))?;
        assert!(overlay.contains("track-001"));
        assert!(overlay.contains("track-002"));
        assert!(overlay.contains("原始时标 [s]"));
        assert!(!overlay.contains("对齐坐标 [s]"));
        assert!(overlay.contains("[rpm]"));
        assert!(!overlay.contains("未声明"));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn matching_event_identity_creates_aligned_overlay_and_pair_charts()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "openape-report-event-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let first = save_window_with_events(
            &root,
            "xcp:rpm",
            &[(0, 1000.), (500_000, 1500.), (1_000_000, 2000.)],
            "rpm",
            &[Event::marker(500_000, "1")
                .with_comment("launch")
                .with_cause(EVENT_CAUSE_USER)],
        )?;
        let second = save_window_with_events(
            &root,
            "can:rpm",
            &[(1_000_000, 1500.), (1_500_000, 2000.), (2_000_000, 2500.)],
            "rpm",
            &[Event::marker(1_500_000, "1")
                .with_comment("launch")
                .with_cause(EVENT_CAUSE_USER)],
        )?;
        let dir = export_replay(&[first.path, second.path], &root)?;
        for chart in [
            "all-event",
            "all-event-scatter",
            "all-event-coverage",
            "all-event-density",
            "all-event-density-contours",
            "all-event-density-surface",
        ] {
            assert!(dir.join(format!("report/{chart}.svg")).is_file());
            assert!(dir.join(format!("report/{chart}.png")).is_file());
        }
        let overlay = std::fs::read_to_string(dir.join("report/all-event.svg"))?;
        assert!(overlay.contains("launch"));
        assert!(overlay.contains("对齐坐标 [s]"));
        assert!(overlay.contains("事件 1 · launch"));
        assert!(!overlay.contains("相对时间 [s]"));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn multi_recording_report_renders_density_contours_surface_and_comparison()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "openape-report-maps-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let first = save_window_with_unit(
            &root,
            "xcp:rpm",
            &[(0, 1000.), (1_000_000, 2000.), (2_000_000, 3000.)],
            "rpm",
        )?;
        let second =
            save_window_with_unit(&root, "xcp:rpm", &[(0, 1100.), (2_000_000, 3400.)], "rpm")?;
        let dir = export_replay(&[first.path, second.path], &root)?;
        for chart in [
            "all-density",
            "all-density-contours",
            "all-density-surface",
            "all-start-density",
            "all-start-density-contours",
            "all-start-density-surface",
            "all-comparison",
        ] {
            assert!(dir.join(format!("report/{chart}.svg")).is_file());
            assert!(dir.join(format!("report/{chart}.png")).is_file());
        }

        let density = std::fs::read_to_string(dir.join("report/all-density.svg"))?;
        assert!(density.contains("Map 热力图"));
        assert!(density.contains("样本密度"));
        assert!(density.contains("[样本数]"));
        assert!(density.contains("[rpm]"));
        assert!(density.contains("覆盖率 100.0%（64/64）"));

        let contours = std::fs::read_to_string(dir.join("report/all-density-contours.svg"))?;
        assert!(contours.contains("Map 等高线"));
        assert!(contours.contains("层级 4"));
        assert!(!contours.contains("线段 0 "));

        let surface = std::fs::read_to_string(dir.join("report/all-density-surface.svg"))?;
        assert!(surface.contains("Map 三维图"));
        assert!(surface.contains("顶点 64"));
        assert!(surface.contains("曲面单元 49"));

        let comparison = std::fs::read_to_string(dir.join("report/all-comparison.svg"))?;
        assert!(comparison.contains("录制均值对比"));
        assert!(!comparison.contains("标定前后对比"));
        assert!(comparison.contains("track-001（前）"));
        assert!(comparison.contains("track-002（后）"));
        assert!(comparison.contains("有效 2"));
        assert!(comparison.contains("缺测 1"));
        assert!(comparison.contains("覆盖率 66.7%（2/3）"));

        let html = std::fs::read_to_string(dir.join("report/report.html"))?;
        for title in [
            "样本密度热力图",
            "样本密度等高线",
            "样本密度三维图",
            "录制均值对比",
        ] {
            assert!(html.contains(title));
        }
        let png = std::fs::read(dir.join("report/all-density.png"))?;
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let pdf = std::fs::read(dir.join("report/report.pdf"))?;
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(pdf.windows(4).any(|window| window == b"xref"));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn replay_markers_merges_recordings_without_ignoring_explicit_details()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "openape-report-markers-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let first = save_window_with_events(
            &root,
            "xcp:rpm",
            &[(0, 1000.), (1_000_000, 2000.)],
            "rpm",
            &[
                Event::marker(100, "7").with_comment("first"),
                Event::marker(200, "pause").with_comment("non-numeric"),
                Event::marker(500, "2").with_comment("after"),
            ],
        )?;
        let second = save_window_with_events(
            &root,
            "can:rpm",
            &[(0, 1500.), (1_000_000, 2500.)],
            "rpm",
            &[
                Event::marker(250, "7").with_comment("first"),
                Event::marker(300, "3").with_comment("second"),
                Event::marker(400, "2").with_comment("later"),
            ],
        )?;
        let expected = vec![
            (100, 7, "first".to_owned()),
            (300, 3, "second".to_owned()),
            (400, 2, "later".to_owned()),
            (500, 2, "after".to_owned()),
        ];
        assert_eq!(
            replay_markers(&[first.path.clone(), second.path.clone()])?,
            expected
        );

        let dir = export_replay(&[first.path, second.path], &root)?;
        let archive = ExperimentArchive::open(&dir)?;
        let exported = archive
            .events
            .iter()
            .filter_map(|event| {
                event
                    .kind
                    .strip_prefix("标定 #")
                    .and_then(|number| number.parse::<u64>().ok())
                    .map(|number| (event.time_us, number, event.detail.clone()))
            })
            .collect::<Vec<_>>();
        assert_eq!(exported, expected);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn replay_markers_preserves_cause_and_legacy_signature()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "openape-report-marker-causes-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let causes = [
            openape_format_mf4::EVENT_CAUSE_USER,
            openape_format_mf4::EVENT_CAUSE_TOOL,
            openape_format_mf4::EVENT_CAUSE_ERROR,
            openape_format_mf4::EVENT_CAUSE_SCRIPT,
        ];
        let events = causes
            .into_iter()
            .enumerate()
            .map(|(index, cause)| {
                Event::marker((index as u64 + 1) * 100, (index + 1).to_string())
                    .with_cause(cause)
                    .with_comment("source")
            })
            .collect::<Vec<_>>();
        let track = save_window_with_events(
            &root,
            "xcp:rpm",
            &[(0, 1000.), (1000, 2000.)],
            "rpm",
            &events,
        )?;

        let replayed = replay_markers_with_cause(std::slice::from_ref(&track.path))?;
        assert_eq!(
            replayed.iter().map(|item| item.3).collect::<Vec<_>>(),
            causes
        );
        assert_eq!(
            replay_markers(std::slice::from_ref(&track.path))?,
            replayed
                .iter()
                .map(|(time, number, detail, _)| (*time, *number, detail.clone()))
                .collect::<Vec<_>>()
        );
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
