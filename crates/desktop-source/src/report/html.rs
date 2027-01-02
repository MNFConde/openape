//! 自包含 HTML 报告模板：汇总统计、图表内联 SVG、事件与导出文件链接。

use super::ReportDocument;
use super::chart;
use super::support::{
    format_number, format_percent, format_seconds, format_time_range, html_escape,
    unit_or_undeclared,
};
use std::fmt::Write as _;

pub(super) fn render(report: &ReportDocument) -> String {
    let mut html = String::with_capacity(32 * 1024);
    html.push_str(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="generator" content="OpenAPE">
<title>"#,
    );
    let _ = write!(&mut html, "{}", html_escape(&report.title));
    html.push_str(
        r#"</title>
<style>
:root { color-scheme: light; --ink: #111827; --text: #374151; --muted: #6b7280; --line: #d1d5db; --bg: #f8fafc; --card: #ffffff; --accent: #2563eb; }
* { box-sizing: border-box; }
body { margin: 0; padding: 28px; background: var(--bg); color: var(--text); font-family: "Segoe UI", "Microsoft YaHei", sans-serif; line-height: 1.55; }
main { max-width: 1180px; margin: 0 auto; }
header, section, figure { background: var(--card); border: 1px solid var(--line); border-radius: 10px; padding: 18px 20px; margin-bottom: 18px; }
h1 { margin: 0 0 8px; color: var(--ink); font-size: 26px; }
h2 { margin: 0 0 12px; color: var(--ink); font-size: 20px; }
h3 { margin: 0 0 10px; color: var(--ink); font-size: 16px; }
p { margin: 6px 0; }
.meta { color: var(--muted); font-size: 13px; }
.cards { display: flex; flex-wrap: wrap; gap: 10px; margin: 12px 0 0; }
.card { min-width: 132px; padding: 10px 12px; border: 1px solid var(--line); border-radius: 8px; background: #f9fafb; }
.card strong { display: block; color: var(--ink); font-size: 18px; }
.card span { color: var(--muted); font-size: 12px; }
.table-wrap { overflow-x: auto; }
table { width: 100%; border-collapse: collapse; font-size: 13px; }
th, td { padding: 8px 9px; border-bottom: 1px solid #e5e7eb; text-align: left; vertical-align: top; white-space: nowrap; }
th { color: var(--ink); background: #f9fafb; font-weight: 600; }
td.num, th.num { text-align: right; font-variant-numeric: tabular-nums; }
.undeclared, .missing { color: #b45309; }
.empty { color: var(--muted); }
.chart-svg { overflow-x: auto; }
.chart-svg svg { max-width: 100%; height: auto; background: #fff; }
figcaption { margin-top: 8px; color: var(--muted); font-size: 12px; }
figcaption a, .files a { color: var(--accent); }
.files { display: flex; flex-wrap: wrap; gap: 12px; }
footer { color: var(--muted); font-size: 12px; text-align: center; padding: 8px 0 20px; }
@media print { body { background: #fff; padding: 0; } header, section, figure { border-color: #e5e7eb; break-inside: avoid; } }
</style>
</head>
<body data-openape-template="replay-report">
<main>
"#,
    );
    let _ = write!(
        &mut html,
        r#"<header>
<h1>{}</h1>
<p class="meta">{} · 批次 {} · 软件版本 {}</p>
<p class="meta">来源录制 {} 段 · 样本 {} · 有效 {} · 缺测 {} · 事件 {} 条</p>
<div class="cards">
<div class="card"><strong>{}</strong><span>样本总数</span></div>
<div class="card"><strong>{}</strong><span>有效样本</span></div>
<div class="card"><strong class="{}">{}</strong><span>缺测样本</span></div>
<div class="card"><strong>{}（{}/{}）</strong><span>总覆盖率（有效/全部）</span></div>
<div class="card"><strong>{}</strong><span>事件标记</span></div>
</div>
</header>
"#,
        html_escape(&report.title),
        html_escape(&report.subtitle),
        html_escape(&report.batch),
        html_escape(&report.software_version),
        report.source_count,
        report.total_samples,
        report.total_valid,
        report.total_missing,
        report.events.len(),
        report.total_samples,
        report.total_valid,
        if report.total_missing > 0 {
            "missing"
        } else {
            ""
        },
        report.total_missing,
        format_percent(if report.total_samples == 0 {
            0.0
        } else {
            report.total_valid as f64 / report.total_samples as f64
        }),
        report.total_valid,
        report.total_samples,
        report.events.len(),
    );

    html.push_str(r#"<section id="summary"><h2>通道统计与缺测</h2><div class="table-wrap"><table><thead><tr>"#);
    html.push_str(
        r#"<th>录制</th><th>来源</th><th>通道</th><th>单位</th><th class="num">样本</th><th class="num">有效</th><th class="num">缺测</th><th class="num">覆盖率（有效/全部）</th><th class="num">时间缺口</th><th class="num">最小</th><th class="num">最大</th><th class="num">平均</th><th class="num">标准差</th><th class="num">中位数</th><th>原始时标范围</th>"#,
    );
    html.push_str("</tr></thead><tbody>");
    for track in &report.tracks {
        let summary = &track.summary;
        let stats = summary.stats;
        let unit = unit_or_undeclared(&summary.unit);
        let unit_class = if summary.unit.trim().is_empty() {
            "undeclared"
        } else {
            ""
        };
        let missing_class = if summary.missing > 0 { "missing" } else { "" };
        let _ = write!(
            &mut html,
            r#"<tr>
<td>{}</td><td>{}</td><td>{}</td><td class="{}">{}</td>
<td class="num">{}</td><td class="num">{}</td><td class="num {}">{}</td><td class="num">{}</td><td class="num">{}</td>
<td class="num">{}</td><td class="num">{}</td><td class="num">{}</td><td class="num">{}</td><td class="num">{}</td>
<td>{}</td>
</tr>"#,
            html_escape(&track.key),
            html_escape(&track.source),
            html_escape(&summary.id),
            unit_class,
            html_escape(&unit),
            summary.samples,
            summary.valid,
            missing_class,
            summary.missing,
            format_args!(
                "{}（{}/{}）",
                format_percent(summary.coverage),
                summary.valid,
                summary.samples
            ),
            track.gaps,
            stats.map_or_else(
                || "—".to_owned(),
                |stats| html_escape(&format_number(stats.min))
            ),
            stats.map_or_else(
                || "—".to_owned(),
                |stats| html_escape(&format_number(stats.max))
            ),
            stats.map_or_else(
                || "—".to_owned(),
                |stats| html_escape(&format_number(stats.mean))
            ),
            stats.map_or_else(
                || "—".to_owned(),
                |stats| html_escape(&format_number(stats.std_dev))
            ),
            stats.map_or_else(
                || "—".to_owned(),
                |stats| html_escape(&format_number(stats.median))
            ),
            html_escape(&format_time_range(
                summary.first_time_us,
                summary.last_time_us,
            )),
        );
    }
    if report.tracks.is_empty() {
        html.push_str(r#"<tr><td colspan="15" class="empty">没有录制数据</td></tr>"#);
    }
    html.push_str("</tbody></table></div>");
    if report.total_missing > 0 {
        let _ = write!(
            &mut html,
            r#"<p class="missing">缺测说明：非有限值不参与统计和绘图，也不插值；共 {} 个缺测样本，时间缺口按相邻有效时间差超过中位间隔 3 倍计数。</p>"#,
            report.total_missing
        );
    } else {
        html.push_str(r#"<p class="meta">缺测：0（所有已录制样本均为有限值；非有限值会按缺测单列且不插值）。</p>"#);
    }
    html.push_str("</section>\n");

    html.push_str(r#"<section id="files"><h2>导出文件</h2><div class="files">"#);
    html.push_str(r#"<a href="report.pdf">PDF 报告</a>"#);
    html.push_str(r#"<a href="report.png">PNG 总览</a>"#);
    html.push_str(r#"<a href="report.csv">CSV 逐样本数据</a>"#);
    html.push_str(r#"<a href="summary.csv">CSV 统计汇总</a>"#);
    html.push_str("</div></section>\n");

    html.push_str(r#"<section id="charts"><h2>图表</h2>"#);
    if report.charts.is_empty() {
        html.push_str(r#"<p class="empty">没有可显示的图表</p>"#);
    }
    for chart in &report.charts {
        let description = chart::describe(&chart.chart);
        let units = if description.units.is_empty() {
            "未声明".to_owned()
        } else {
            description.units.join("、")
        };
        let coordinate = chart
            .coordinate
            .as_ref()
            .map_or_else(String::new, |coordinate| {
                format!(" · 坐标：{}", coordinate.label())
            });
        let coverage = format!(" · 覆盖率 {}", chart::coverage_label(description.coverage));
        let _ = write!(
            &mut html,
            r#"<figure id="chart-{}">
<h3>{}</h3>
<div class="chart-svg">{}</div>
<figcaption>
<span>单位：{}</span> · <span class="{}">缺测：{}</span>{} · <span>{}</span>{} ·
<a href="{}.svg">SVG</a> · <a href="{}.png">PNG</a>
</figcaption>
</figure>
"#,
            html_escape(&chart.name),
            html_escape(&chart.title),
            chart.svg,
            html_escape(&units),
            if description.missing > 0 {
                "missing"
            } else {
                ""
            },
            description.missing,
            coverage,
            html_escape(&description.detail),
            html_escape(&coordinate),
            html_escape(&chart.name),
            html_escape(&chart.name),
        );
    }
    html.push_str("</section>\n");

    html.push_str(r#"<section id="events"><h2>事件标记</h2>"#);
    if report.events.is_empty() {
        html.push_str(r#"<p class="empty">无事件</p>"#);
    } else {
        html.push_str(
            r#"<div class="table-wrap"><table><thead><tr><th class="num">原始时标 (µs)</th><th class="num">原始时标 (s)</th><th class="num">编号</th><th>说明</th></tr></thead><tbody>"#,
        );
        for (time_us, number, detail) in &report.events {
            let _ = write!(
                &mut html,
                r#"<tr><td class="num">{}</td><td class="num">{}</td><td class="num">{}</td><td>{}</td></tr>"#,
                time_us,
                html_escape(&format_seconds(*time_us)),
                number,
                html_escape(detail),
            );
        }
        html.push_str("</tbody></table></div>");
    }
    html.push_str("</section>\n");
    html.push_str(r#"<footer>OpenAPE replay-report/1 · 所有统计与图表由同目录 MF4/CSV 原始数据生成，缺测不插值。</footer>"#);
    html.push_str("</main></body></html>\n");
    html
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{Chart, Histogram};

    #[test]
    fn html_is_self_contained_and_shows_units_and_missing() {
        let series = crate::analysis::Series::new("xcp:rpm", "rpm", vec![(0, f64::NAN)]);
        let summary = series.summary();
        let report = ReportDocument {
            title: "回放报告".to_owned(),
            subtitle: "离线回放".to_owned(),
            batch: "7".to_owned(),
            vehicle: "未指定车辆".to_owned(),
            condition: "离线回放".to_owned(),
            software_version: "0.5.0".to_owned(),
            source_count: 1,
            total_samples: 1,
            total_valid: 0,
            total_missing: 1,
            tracks: vec![super::super::ReportTrack {
                key: "track-001".to_owned(),
                source: "a&b.mf4".to_owned(),
                series,
                summary,
                gaps: 0,
            }],
            charts: vec![super::super::ReportChart {
                name: "track-001-histogram".to_owned(),
                title: "直方图".to_owned(),
                svg: Chart::Histogram(Histogram {
                    id: "xcp:rpm".to_owned(),
                    unit: "rpm".to_owned(),
                    bins: Vec::new(),
                    total: 0,
                    missing: 1,
                })
                .to_svg(),
                chart: Chart::Histogram(Histogram {
                    id: "xcp:rpm".to_owned(),
                    unit: "rpm".to_owned(),
                    bins: Vec::new(),
                    total: 0,
                    missing: 1,
                }),
                coordinate: None,
            }],
            events: Vec::new(),
        };
        let html = render(&report);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("data-openape-template=\"replay-report\""));
        assert!(html.contains("a&amp;b.mf4"));
        assert!(html.contains("单位：rpm"));
        assert!(html.contains("缺测：1"));
        assert!(html.contains("0.0%（0/1）"));
        assert!(html.contains("覆盖率 0.0%（0/1）"));
        assert!(html.contains("report.pdf"));
        assert!(html.contains("track-001-histogram.png"));
        assert!(html.contains("<svg"));
    }
}
