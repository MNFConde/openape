//! SVG 模板、坐标轴与通用图元。
use super::plot::{
    self, Axis, BAR_RIGHT, COLORBAR_WIDTH, COLORBAR_X, PLOT_HEIGHT, PLOT_LEFT, PLOT_TOP,
    SVG_HEIGHT, SVG_WIDTH, WIDE_RIGHT, alignment_label, axis_range, grid_bounds,
    validate_comparison, validate_coverage,
};
use super::{
    BoxPlot, Comparison, Contours, Coverage, Heatmap, Histogram, Overlay, Projection3d, Result,
    Scatter, contours, maps::View, project_map,
};
mod grids;
mod series;
use grids::{comparison_svg, contours_svg, coverage_svg, heatmap_svg, surface_svg};
use series::{box_plot_svg, histogram_svg, overlay_svg, scatter_svg};
use std::fmt::Write as _;
use std::io;
use std::path::Path;

#[cfg(test)]
mod grid_geometry;

/// 可渲染为 SVG 的离线分析图。
#[derive(Debug, Clone, PartialEq)]
pub enum Chart {
    /// 多录制对齐叠加曲线。
    Overlay(Overlay),
    /// XY 散点。
    Scatter(Scatter),
    /// 直方图。
    Histogram(Histogram),
    /// 箱线图分组。
    BoxPlot(Vec<BoxPlot>),
    /// Map 热力图。
    Heatmap(Heatmap),
    /// Map 等高线。
    Contours {
        /// 原始 Map 数据与坐标轴。
        map: Heatmap,
        /// 由 `map` 计算出的等高线。
        contours: Contours,
    },
    /// Map 三维曲面投影。
    Surface {
        /// 原始 Map 数据与坐标轴。
        map: Heatmap,
        /// 由 `map` 计算出的三维投影。
        projection: Projection3d,
    },
    /// 工况覆盖。
    Coverage(Coverage),
    /// 标定前后对比。
    Comparison(Comparison),
}

impl Chart {
    /// 按统一模板渲染 SVG；输出确定，不含运行时时间戳。
    pub fn to_svg(&self) -> String {
        self.svg_with_comparison_title("标定前后对比")
    }

    pub(crate) fn svg_with_comparison_title(&self, title: &str) -> String {
        match self {
            Self::Overlay(overlay) => overlay_svg(overlay),
            Self::Scatter(scatter) => scatter_svg(scatter),
            Self::Histogram(histogram) => histogram_svg(histogram),
            Self::BoxPlot(boxes) => box_plot_svg(boxes),
            Self::Heatmap(map) => match map.validate() {
                Ok(()) => heatmap_svg(map),
                Err(error) => error_svg("Map 热力图", &error.to_string()),
            },
            Self::Contours { map, contours } => match map.validate() {
                Ok(()) => contours_svg(map, contours),
                Err(error) => error_svg("Map 等高线", &error.to_string()),
            },
            Self::Surface { map, projection } => match map.validate() {
                Ok(()) => surface_svg(map, projection),
                Err(error) => error_svg("Map 三维图", &error.to_string()),
            },
            Self::Coverage(coverage) => match validate_coverage(coverage) {
                Ok(()) => coverage_svg(coverage),
                Err(error) => error_svg("工况覆盖", &error.to_string()),
            },
            Self::Comparison(comparison) => match validate_comparison(comparison) {
                Ok(()) => comparison_svg(comparison, title),
                Err(error) => error_svg(title, &error.to_string()),
            },
        }
    }

    /// 写出 SVG 文件。
    pub fn export_svg(&self, path: &Path) -> io::Result<()> {
        std::fs::write(path, self.to_svg())
    }
}

impl From<Overlay> for Chart {
    fn from(value: Overlay) -> Self {
        Self::Overlay(value)
    }
}

impl From<Scatter> for Chart {
    fn from(value: Scatter) -> Self {
        Self::Scatter(value)
    }
}

impl From<Histogram> for Chart {
    fn from(value: Histogram) -> Self {
        Self::Histogram(value)
    }
}

impl From<Vec<BoxPlot>> for Chart {
    fn from(value: Vec<BoxPlot>) -> Self {
        Self::BoxPlot(value)
    }
}

impl From<Heatmap> for Chart {
    fn from(value: Heatmap) -> Self {
        Self::Heatmap(value)
    }
}

impl From<Coverage> for Chart {
    fn from(value: Coverage) -> Self {
        Self::Coverage(value)
    }
}

impl From<Comparison> for Chart {
    fn from(value: Comparison) -> Self {
        Self::Comparison(value)
    }
}

/// 计算等高线并生成可直接导出的图表。
pub fn contour_chart(map: &Heatmap, levels: &[f64]) -> Result<Chart> {
    let contours = contours(map, levels)?;
    Ok(Chart::Contours {
        map: map.clone(),
        contours,
    })
}

/// 计算三维投影并生成可直接导出的图表。
pub fn surface_chart(map: &Heatmap, azimuth_deg: f64, elevation_deg: f64) -> Result<Chart> {
    let projection = project_map(map, azimuth_deg, elevation_deg)?;
    Ok(Chart::Surface {
        map: map.clone(),
        projection,
    })
}

const SERIES_COLORS: [&str; 8] = [
    "#2563eb", "#dc2626", "#16a34a", "#d97706", "#7c3aed", "#0891b2", "#db2777", "#4b5563",
];
const AXIS_COLOR: &str = "#9ca3af";
const GRID_COLOR: &str = "#e5e7eb";
const TEXT_COLOR: &str = "#374151";
const TITLE_COLOR: &str = "#111827";

#[derive(Clone, Copy)]
struct Frame {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

impl Frame {
    fn new(colorbar: bool) -> Self {
        let right = if colorbar { BAR_RIGHT } else { WIDE_RIGHT };
        Self {
            left: PLOT_LEFT,
            top: PLOT_TOP,
            width: right - PLOT_LEFT,
            height: PLOT_HEIGHT,
        }
    }
}

#[derive(Clone, Copy)]
struct PlotRange {
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
}

fn escape_xml(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

fn format_number(value: f64) -> String {
    if !value.is_finite() {
        return "缺测".to_owned();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    let magnitude = value.abs();
    if !(1e-4..1e6).contains(&magnitude) {
        return format!("{value:.3e}");
    }
    let formatted = format!("{value:.4}");
    formatted
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

fn signed_number(value: f64) -> String {
    let formatted = format_number(value);
    if value > 0.0 {
        format!("+{formatted}")
    } else {
        formatted
    }
}

fn percent(value: f64) -> String {
    format!("{:.1}%", value * 100.0)
}

fn axis_label(name: &str, unit: &str) -> String {
    if unit.is_empty() {
        name.to_owned()
    } else {
        format!("{name} [{unit}]")
    }
}

fn unit_suffix(unit: &str) -> String {
    if unit.is_empty() {
        String::new()
    } else {
        format!(" [{unit}]")
    }
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    short.push('…');
    short
}

fn svg_start(title: &str) -> String {
    let mut output = String::with_capacity(4096);
    let _ = write!(
        output,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {} {}" font-family="sans-serif" data-openape-template="analysis">"#,
        SVG_WIDTH, SVG_HEIGHT, SVG_WIDTH, SVG_HEIGHT
    );
    let _ = write!(
        output,
        r##"<rect x="0" y="0" width="{}" height="{}" fill="#ffffff"/>"##,
        SVG_WIDTH, SVG_HEIGHT
    );
    let _ = write!(
        output,
        r#"<text x="{}" y="36" text-anchor="middle" font-size="19" font-weight="600" fill="{}">{}</text>"#,
        SVG_WIDTH / 2.0,
        TITLE_COLOR,
        escape_xml(title)
    );
    output
}

fn svg_end(mut output: String) -> String {
    output.push_str("</svg>");
    output
}

fn footer(output: &mut String, text: &str) {
    let _ = write!(
        output,
        r##"<text x="{}" y="{}" font-size="11" fill="#4b5563">{}</text>"##,
        PLOT_LEFT,
        SVG_HEIGHT - 18.0,
        escape_xml(text)
    );
}

fn empty_plot(output: &mut String, frame: &Frame) {
    let _ = write!(
        output,
        r##"<rect x="{}" y="{}" width="{}" height="{}" fill="#f9fafb" stroke="{}"/>"##,
        frame.left, frame.top, frame.width, frame.height, AXIS_COLOR
    );
    let _ = write!(
        output,
        r##"<text x="{}" y="{}" text-anchor="middle" font-size="14" fill="#6b7280">无有效样本</text>"##,
        frame.left + frame.width / 2.0,
        frame.top + frame.height / 2.0
    );
}

fn error_svg(title: &str, message: &str) -> String {
    let mut output = svg_start(title);
    output.push_str(
        r##"<rect x="80" y="64" width="800" height="390" fill="#fff7ed" stroke="#fdba74"/>"##,
    );
    let _ = write!(
        output,
        r##"<text x="480" y="260" text-anchor="middle" font-size="15" fill="#9a3412">{}</text>"##,
        escape_xml(message)
    );
    footer(&mut output, "SVG 未渲染：输入数据无效");
    svg_end(output)
}

fn map_x(value: f64, min: f64, max: f64, frame: &Frame) -> f64 {
    let ratio = plot::fraction(value, min, max);
    frame.left + ratio * frame.width
}

fn map_y(value: f64, min: f64, max: f64, frame: &Frame) -> f64 {
    let ratio = plot::fraction(value, min, max);
    frame.top + (1.0 - ratio) * frame.height
}

fn draw_axes(output: &mut String, frame: &Frame, x: &Axis, y: &Axis) {
    for &tick in &x.ticks {
        let px = map_x(tick, x.min, x.max, frame);
        let _ = write!(
            output,
            r#"<line x1="{px:.2}" y1="{:.2}" x2="{px:.2}" y2="{:.2}" stroke="{GRID_COLOR}" stroke-width="1"/>"#,
            frame.top,
            frame.top + frame.height
        );
        let _ = write!(
            output,
            r#"<text x="{px:.2}" y="{:.2}" text-anchor="middle" font-size="11" fill="{TEXT_COLOR}">{}</text>"#,
            frame.top + frame.height + 18.0,
            escape_xml(&format_number(tick))
        );
    }
    for &tick in &y.ticks {
        let py = map_y(tick, y.min, y.max, frame);
        let _ = write!(
            output,
            r#"<line x1="{:.2}" y1="{py:.2}" x2="{:.2}" y2="{py:.2}" stroke="{GRID_COLOR}" stroke-width="1"/>"#,
            frame.left,
            frame.left + frame.width
        );
        let _ = write!(
            output,
            r#"<text x="{:.2}" y="{:.2}" text-anchor="end" font-size="11" fill="{TEXT_COLOR}">{}</text>"#,
            frame.left - 8.0,
            py + 4.0,
            escape_xml(&format_number(tick))
        );
    }
    let _ = write!(
        output,
        r#"<rect x="{}" y="{}" width="{}" height="{}" fill="none" stroke="{}" stroke-width="1"/>"#,
        frame.left, frame.top, frame.width, frame.height, AXIS_COLOR
    );
    if !x.label.is_empty() {
        let _ = write!(
            output,
            r#"<text x="{}" y="{}" text-anchor="middle" font-size="13" fill="{}">{}</text>"#,
            frame.left + frame.width / 2.0,
            frame.top + frame.height + 44.0,
            TITLE_COLOR,
            escape_xml(&x.label)
        );
    }
    if !y.label.is_empty() {
        let cx = 24.0;
        let cy = frame.top + frame.height / 2.0;
        let _ = write!(
            output,
            r#"<text x="{cx}" y="{cy:.2}" text-anchor="middle" font-size="13" fill="{TITLE_COLOR}" transform="rotate(-90 {cx} {cy:.2})">{}</text>"#,
            escape_xml(&y.label)
        );
    }
}

fn sequential_color(t: f64) -> String {
    let (red, green, blue) = plot::sequential_color(t);
    format!("#{red:02x}{green:02x}{blue:02x}")
}
fn diverging_color(t: f64) -> String {
    let (red, green, blue) = plot::diverging_color(t);
    format!("#{red:02x}{green:02x}{blue:02x}")
}
fn missing_pattern(output: &mut String) {
    output.push_str(
        r##"<defs><pattern id="missing-hatch" width="8" height="8" patternUnits="userSpaceOnUse" patternTransform="rotate(45)"><rect width="8" height="8" fill="#f3f4f6"/><line x1="0" y1="0" x2="0" y2="8" stroke="#d1d5db" stroke-width="2"/></pattern></defs>"##,
    );
}

fn draw_colorbar(
    output: &mut String,
    frame: &Frame,
    low: &str,
    mid: &str,
    high: &str,
    title: &str,
    diverging: bool,
) {
    let stops = if diverging {
        [
            (0.0, diverging_color(-1.0)),
            (0.5, diverging_color(0.0)),
            (1.0, diverging_color(1.0)),
        ]
    } else {
        [
            (0.0, sequential_color(0.0)),
            (0.5, sequential_color(0.5)),
            (1.0, sequential_color(1.0)),
        ]
    };
    let _ = write!(
        output,
        r#"<defs><linearGradient id="scale-gradient" x1="0" y1="1" x2="0" y2="0">"#
    );
    for (offset, color) in stops {
        let _ = write!(
            output,
            r#"<stop offset="{}%" stop-color="{}"/>"#,
            offset * 100.0,
            color
        );
    }
    output.push_str("</linearGradient></defs>");
    let x = COLORBAR_X;
    let top = frame.top;
    let height = frame.height;
    let _ = write!(
        output,
        r#"<rect x="{x}" y="{top}" width="{COLORBAR_WIDTH}" height="{height}" fill="url(#scale-gradient)" stroke="{}"/>"#,
        AXIS_COLOR
    );
    let _ = write!(
        output,
        r#"<text x="{}" y="{}" text-anchor="middle" font-size="11" fill="{}">{}</text>"#,
        x + COLORBAR_WIDTH / 2.0,
        top - 12.0,
        TEXT_COLOR,
        escape_xml(title)
    );
    let labels = [
        (top + 4.0, high),
        (top + height / 2.0 + 4.0, mid),
        (top + height + 4.0, low),
    ];
    for (label_y, label) in labels {
        let _ = write!(
            output,
            r#"<text x="{}" y="{label_y:.2}" font-size="10" fill="{}">{}</text>"#,
            x + COLORBAR_WIDTH + 6.0,
            TEXT_COLOR,
            escape_xml(label)
        );
    }
}

fn draw_legend(output: &mut String, frame: &Frame, items: &[(String, String)]) {
    if items.is_empty() {
        return;
    }
    const MAX_ITEMS: usize = 10;
    let shown = items.len().min(MAX_ITEMS);
    let mut labels: Vec<String> = items
        .iter()
        .take(shown)
        .map(|(label, _)| truncate_label(label, 34))
        .collect();
    if items.len() > shown {
        labels.push(format!("其余 {} 项", items.len() - shown));
    }
    let max_chars = labels
        .iter()
        .map(|label| label.chars().count())
        .max()
        .unwrap_or(0);
    let width = (max_chars as f64 * 6.4 + 42.0).min(300.0);
    let height = labels.len() as f64 * 18.0 + 10.0;
    let x = frame.left + frame.width - width - 8.0;
    let y = frame.top + 8.0;
    let _ = write!(
        output,
        r##"<rect x="{x:.2}" y="{y:.2}" width="{width:.2}" height="{height:.2}" fill="#ffffff" fill-opacity="0.88" stroke="#d1d5db" stroke-width="0.8"/>"##
    );
    for (index, label) in labels.iter().enumerate() {
        let line_y = y + 9.0 + index as f64 * 18.0;
        if index < shown {
            let color = items
                .get(index)
                .map(|(_, color)| color.as_str())
                .unwrap_or("#6b7280");
            let _ = write!(
                output,
                r#"<line x1="{:.2}" y1="{line_y:.2}" x2="{:.2}" y2="{line_y:.2}" stroke="{color}" stroke-width="2.4"/>"#,
                x + 8.0,
                x + 26.0
            );
        }
        let _ = write!(
            output,
            r#"<text x="{:.2}" y="{:.2}" font-size="11" fill="{}">{}</text>"#,
            x + 32.0,
            line_y + 4.0,
            TEXT_COLOR,
            escape_xml(label)
        );
    }
}
