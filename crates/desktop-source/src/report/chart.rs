//! 报告模板中的图表绘制：PNG 与 PDF 共用同一套布局、单位和缺测标注。

use super::CoordinateBasis;
use super::support::{
    axis_label, format_number, format_percent, format_signed, truncate_chars, unit_or_undeclared,
};
use crate::analysis::{
    Alignment, BoxPlot, Chart, Comparison, Contours, Coverage, Heatmap, Histogram, Overlay,
    Projection3d, Scatter,
};

use crate::analysis::plot::{
    self, Axis, alignment_label, axis_range, grid_bounds, validate_comparison, validate_coverage,
};

mod description;
mod grids;
mod series;

pub(super) use description::{describe, metadata};
use grids::{paint_comparison, paint_contours, paint_coverage, paint_heatmap, paint_surface};
use series::{paint_box_plot, paint_histogram, paint_overlay, paint_scatter};

pub(super) const WIDTH: f32 = plot::SVG_WIDTH as f32;
pub(super) const HEIGHT: f32 = plot::SVG_HEIGHT as f32;

const PLOT_LEFT: f32 = plot::PLOT_LEFT as f32;
const PLOT_TOP: f32 = plot::PLOT_TOP as f32;
const PLOT_HEIGHT: f32 = plot::PLOT_HEIGHT as f32;
const WIDE_RIGHT: f32 = plot::WIDE_RIGHT as f32;
const BAR_RIGHT: f32 = plot::BAR_RIGHT as f32;
const COLORBAR_X: f32 = plot::COLORBAR_X as f32;
const COLORBAR_WIDTH: f32 = plot::COLORBAR_WIDTH as f32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub(super) const WHITE: Self = Self(255, 255, 255);
    pub(super) const TITLE: Self = Self(17, 24, 39);
    pub(super) const TEXT: Self = Self(55, 65, 81);
    pub(super) const AXIS: Self = Self(156, 163, 175);
    pub(super) const GRID: Self = Self(229, 231, 235);
    pub(super) const MISSING_BG: Self = Self(243, 244, 246);
    pub(super) const MISSING_LINE: Self = Self(209, 213, 219);
    pub(super) const BLUE: Self = Self(37, 99, 235);
    pub(super) const BLUE_DARK: Self = Self(29, 78, 216);
    pub(super) const SURFACE_BG: Self = Self(248, 250, 252);
    pub(super) const SURFACE_STROKE: Self = Self(51, 65, 85);
    pub(super) const ERROR_BG: Self = Self(255, 247, 237);
    pub(super) const ERROR_STROKE: Self = Self(253, 186, 116);
    pub(super) const ERROR_TEXT: Self = Self(154, 52, 18);
    pub(super) const MUTED: Self = Self(107, 114, 128);
}

const SERIES_COLORS: [Rgb; 8] = [
    Rgb(37, 99, 235),
    Rgb(220, 38, 38),
    Rgb(22, 163, 74),
    Rgb(217, 119, 6),
    Rgb(124, 58, 237),
    Rgb(8, 145, 178),
    Rgb(219, 39, 119),
    Rgb(75, 85, 99),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TextAnchor {
    Start,
    Middle,
    End,
}

/// 报告绘图后端：坐标以 960×540 画布计，`y` 向下，文字 `y` 为基线。
pub(super) trait Painter {
    fn rect(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        fill: Option<Rgb>,
        stroke: Option<(Rgb, f32)>,
    );
    fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Rgb, width: f32);
    fn polyline(&mut self, points: &[(f32, f32)], color: Rgb, width: f32);
    fn polygon(&mut self, points: &[(f32, f32)], fill: Option<Rgb>, stroke: Option<(Rgb, f32)>);
    fn circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        fill: Option<Rgb>,
        stroke: Option<(Rgb, f32)>,
    );
    fn text(&mut self, x: f32, y: f32, text: &str, size: f32, color: Rgb, anchor: TextAnchor);
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ChartDescription {
    pub(super) title: String,
    pub(super) units: Vec<String>,
    pub(super) missing: usize,
    pub(super) coverage: CoverageRatio,
    pub(super) detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CoverageRatio {
    pub(super) numerator: usize,
    pub(super) denominator: usize,
}

impl CoverageRatio {
    fn new(numerator: usize, denominator: usize) -> Self {
        Self {
            numerator,
            denominator,
        }
    }

    pub(super) fn percent(self) -> f64 {
        if self.denominator == 0 {
            0.0
        } else {
            self.numerator as f64 / self.denominator as f64
        }
    }
}

pub(super) fn coverage_label(coverage: CoverageRatio) -> String {
    format!(
        "{}（{}/{}）",
        format_percent(coverage.percent()),
        coverage.numerator,
        coverage.denominator
    )
}

fn scatter_coverage(scatter: &Scatter) -> CoverageRatio {
    let pairs = scatter
        .points
        .iter()
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .count();
    let valid = pairs.saturating_mul(2);
    let total = valid
        .saturating_add(scatter.x_missing)
        .saturating_add(scatter.y_missing)
        .saturating_add(scatter.skipped);
    CoverageRatio::new(valid, total)
}

fn histogram_coverage(histogram: &Histogram) -> CoverageRatio {
    CoverageRatio::new(
        histogram.total,
        histogram.total.saturating_add(histogram.missing),
    )
}

fn box_coverage(boxes: &[BoxPlot]) -> CoverageRatio {
    let mut valid = 0usize;
    let mut missing = 0usize;
    for plot in boxes {
        valid = valid.saturating_add(plot.count);
        missing = missing.saturating_add(plot.missing);
    }
    CoverageRatio::new(valid, valid.saturating_add(missing))
}

fn map_coverage(map: &Heatmap) -> CoverageRatio {
    let total = map.x_axis.len().saturating_mul(map.y_axis.len());
    let mut valid = 0usize;
    for row in &map.values {
        for value in row {
            if let Some(value) = value
                && value.is_finite()
            {
                valid += 1;
            }
        }
    }
    CoverageRatio::new(valid.min(total), total)
}

fn condition_coverage_ratio(coverage: &Coverage) -> CoverageRatio {
    CoverageRatio::new(coverage.occupied, coverage.cells())
}

fn comparison_coverage(comparison: &Comparison) -> CoverageRatio {
    CoverageRatio::new(comparison.compared, comparison.cells())
}

fn unit_suffix(unit: &str) -> String {
    if unit.trim().is_empty() {
        String::new()
    } else {
        format!(" [{unit}]")
    }
}

fn alignment_axis_label(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::Time => "原始时标 [s]",
        Alignment::Start | Alignment::Event => "对齐坐标 [s]",
    }
}

fn paint_coordinate(coordinate: Option<&CoordinateBasis>, painter: &mut impl Painter) {
    if let Some(coordinate) = coordinate {
        let label = truncate_chars(&coordinate.label(), 72);
        painter.text(
            WIDTH / 2.0,
            54.0,
            &label,
            10.0,
            Rgb::MUTED,
            TextAnchor::Middle,
        );
    }
}

pub(super) fn paint(
    chart: &Chart,
    coordinate: Option<&CoordinateBasis>,
    painter: &mut impl Painter,
) {
    match chart {
        Chart::Overlay(overlay) => paint_overlay(overlay, coordinate, painter),
        Chart::Scatter(scatter) => paint_scatter(scatter, coordinate, painter),
        Chart::Histogram(histogram) => paint_histogram(histogram, painter),
        Chart::BoxPlot(boxes) => paint_box_plot(boxes, painter),
        Chart::Heatmap(map) => match map.validate() {
            Ok(()) => {
                paint_heatmap(map, painter);
                paint_coordinate(coordinate, painter);
            }
            Err(error) => paint_error("Map 热力图", &error.to_string(), painter),
        },
        Chart::Contours { map, contours } => match map.validate() {
            Ok(()) => {
                paint_contours(map, contours, painter);
                paint_coordinate(coordinate, painter);
            }
            Err(error) => paint_error("Map 等高线", &error.to_string(), painter),
        },
        Chart::Surface { map, projection } => match map.validate() {
            Ok(()) => {
                paint_surface(map, projection, painter);
                paint_coordinate(coordinate, painter);
            }
            Err(error) => paint_error("Map 三维图", &error.to_string(), painter),
        },
        Chart::Coverage(coverage) => match validate_coverage(coverage) {
            Ok(()) => paint_coverage(coverage, coordinate, painter),
            Err(error) => paint_error("工况覆盖", &error.to_string(), painter),
        },
        Chart::Comparison(comparison) => match validate_comparison(comparison) {
            Ok(()) => {
                paint_comparison(comparison, painter);
                paint_coordinate(coordinate, painter);
            }
            Err(error) => paint_error("录制均值对比", &error.to_string(), painter),
        },
    }
}

#[derive(Clone, Copy)]
struct Frame {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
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

fn paint_background(painter: &mut impl Painter) {
    painter.rect(0.0, 0.0, WIDTH, HEIGHT, Some(Rgb::WHITE), None);
}

fn paint_title(painter: &mut impl Painter, title: &str) {
    painter.text(
        WIDTH / 2.0,
        36.0,
        title,
        18.0,
        Rgb::TITLE,
        TextAnchor::Middle,
    );
}

fn paint_footer(painter: &mut impl Painter, text: &str) {
    painter.text(PLOT_LEFT, 522.0, text, 12.0, Rgb::TEXT, TextAnchor::Start);
}

fn paint_empty(painter: &mut impl Painter, frame: &Frame, note: &str) {
    painter.rect(
        frame.left,
        frame.top,
        frame.width,
        frame.height,
        Some(Rgb(249, 250, 251)),
        Some((Rgb::AXIS, 1.0)),
    );
    painter.text(
        frame.left + frame.width / 2.0,
        frame.top + frame.height / 2.0,
        "无有效样本",
        14.0,
        Rgb::MUTED,
        TextAnchor::Middle,
    );
    paint_footer(painter, note);
}

fn paint_error(title: &str, message: &str, painter: &mut impl Painter) {
    paint_background(painter);
    paint_title(painter, title);
    painter.rect(
        PLOT_LEFT,
        PLOT_TOP,
        800.0,
        PLOT_HEIGHT,
        Some(Rgb::ERROR_BG),
        Some((Rgb::ERROR_STROKE, 1.0)),
    );
    painter.text(
        WIDTH / 2.0,
        260.0,
        message,
        14.0,
        Rgb::ERROR_TEXT,
        TextAnchor::Middle,
    );
    paint_footer(painter, "未渲染：输入数据无效");
}

fn paint_finite_line(painter: &mut impl Painter, points: &[(f32, f32)], color: Rgb, width: f32) {
    match points {
        [] => {}
        [only] => painter.circle(only.0, only.1, 2.8, Some(color), None),
        _ => painter.polyline(points, color, width),
    }
}

fn map_x(value: f64, min: f64, max: f64, frame: &Frame) -> f32 {
    let ratio = plot::fraction(value, min, max);
    frame.left + ratio as f32 * frame.width
}

fn map_y(value: f64, min: f64, max: f64, frame: &Frame) -> f32 {
    let ratio = plot::fraction(value, min, max);
    frame.top + (1.0 - ratio as f32) * frame.height
}

fn draw_axes(painter: &mut impl Painter, frame: &Frame, x: &Axis, y: &Axis) {
    for &tick in &x.ticks {
        let px = map_x(tick, x.min, x.max, frame);
        painter.line(px, frame.top, px, frame.top + frame.height, Rgb::GRID, 1.0);
        painter.text(
            px,
            frame.top + frame.height + 18.0,
            &format_number(tick),
            12.0,
            Rgb::TEXT,
            TextAnchor::Middle,
        );
    }
    for &tick in &y.ticks {
        let py = map_y(tick, y.min, y.max, frame);
        painter.line(frame.left, py, frame.left + frame.width, py, Rgb::GRID, 1.0);
        painter.text(
            frame.left - 8.0,
            py + 4.0,
            &format_number(tick),
            12.0,
            Rgb::TEXT,
            TextAnchor::End,
        );
    }
    painter.rect(
        frame.left,
        frame.top,
        frame.width,
        frame.height,
        None,
        Some((Rgb::AXIS, 1.0)),
    );
    if !x.label.is_empty() {
        painter.text(
            frame.left + frame.width / 2.0,
            frame.top + frame.height + 44.0,
            &x.label,
            12.0,
            Rgb::TITLE,
            TextAnchor::Middle,
        );
    }
    if !y.label.is_empty() {
        painter.text(
            frame.left,
            frame.top - 14.0,
            &y.label,
            12.0,
            Rgb::TITLE,
            TextAnchor::Start,
        );
    }
}

fn draw_colorbar(
    painter: &mut impl Painter,
    frame: &Frame,
    low: &str,
    mid: &str,
    high: &str,
    title: &str,
    diverging: bool,
) {
    let strips = 32usize;
    for index in 0..strips {
        let top_ratio = 1.0 - index as f64 / strips as f64;
        let bottom_ratio = 1.0 - (index + 1) as f64 / strips as f64;
        let middle = (top_ratio + bottom_ratio) / 2.0;
        let color = if diverging {
            diverging_color(middle * 2.0 - 1.0)
        } else {
            sequential_color(middle)
        };
        let y = frame.top + frame.height * index as f32 / strips as f32;
        let height = frame.height / strips as f32 + 0.6;
        painter.rect(COLORBAR_X, y, COLORBAR_WIDTH, height, Some(color), None);
    }
    painter.rect(
        COLORBAR_X,
        frame.top,
        COLORBAR_WIDTH,
        frame.height,
        None,
        Some((Rgb::AXIS, 1.0)),
    );
    painter.text(
        COLORBAR_X + COLORBAR_WIDTH / 2.0,
        frame.top - 12.0,
        title,
        12.0,
        Rgb::TEXT,
        TextAnchor::Middle,
    );
    for (label_y, label) in [
        (frame.top + 4.0, high),
        (frame.top + frame.height / 2.0 + 4.0, mid),
        (frame.top + frame.height + 4.0, low),
    ] {
        painter.text(
            COLORBAR_X + COLORBAR_WIDTH + 6.0,
            label_y,
            label,
            12.0,
            Rgb::TEXT,
            TextAnchor::Start,
        );
    }
}

fn draw_legend(painter: &mut impl Painter, frame: &Frame, items: &[(String, Rgb)]) {
    if items.is_empty() {
        return;
    }
    const MAX_ITEMS: usize = 10;
    let shown = items.len().min(MAX_ITEMS);
    let mut labels: Vec<String> = items
        .iter()
        .take(shown)
        .map(|(label, _)| {
            if label.chars().count() <= 34 {
                label.clone()
            } else {
                format!("{}…", label.chars().take(33).collect::<String>())
            }
        })
        .collect();
    if items.len() > shown {
        labels.push(format!("其余 {} 项", items.len() - shown));
    }
    let max_chars = labels
        .iter()
        .map(|label| label.chars().count())
        .max()
        .unwrap_or(0);
    let width = (max_chars as f32 * 6.8 + 42.0).min(300.0);
    let height = labels.len() as f32 * 20.0 + 10.0;
    let x = frame.left + frame.width - width - 8.0;
    let y = frame.top + 8.0;
    painter.rect(
        x,
        y,
        width,
        height,
        Some(Rgb::WHITE),
        Some((Rgb::MISSING_LINE, 0.8)),
    );
    for (index, label) in labels.iter().enumerate() {
        let line_y = y + 10.0 + index as f32 * 20.0;
        if index < shown {
            let color = items
                .get(index)
                .map(|(_, color)| *color)
                .unwrap_or(Rgb(107, 114, 128));
            painter.line(x + 8.0, line_y, x + 26.0, line_y, color, 2.4);
        }
        painter.text(
            x + 32.0,
            line_y + 4.0,
            label,
            12.0,
            Rgb::TEXT,
            TextAnchor::Start,
        );
    }
}

fn draw_missing_cell(painter: &mut impl Painter, left: f32, top: f32, width: f32, height: f32) {
    painter.rect(
        left,
        top,
        width,
        height,
        Some(Rgb::MISSING_BG),
        Some((Rgb::MISSING_LINE, 0.8)),
    );
    painter.line(
        left,
        top,
        left + width,
        top + height,
        Rgb::MISSING_LINE,
        0.8,
    );
    painter.line(
        left + width,
        top,
        left,
        top + height,
        Rgb::MISSING_LINE,
        0.8,
    );
}

fn for_each_grid_cell(
    x_bounds: &[f64],
    y_bounds: &[f64],
    frame: &Frame,
    mut draw: impl FnMut(usize, usize, f32, f32, f32, f32),
) {
    let (Some(&x_min), Some(&x_max)) = (x_bounds.first(), x_bounds.last()) else {
        return;
    };
    let (Some(&y_min), Some(&y_max)) = (y_bounds.first(), y_bounds.last()) else {
        return;
    };
    for row in 0..y_bounds.len().saturating_sub(1) {
        let top = map_y(y_bounds[row + 1], y_min, y_max, frame);
        let height = (map_y(y_bounds[row], y_min, y_max, frame) - top).max(0.5);
        for col in 0..x_bounds.len().saturating_sub(1) {
            let left = map_x(x_bounds[col], x_min, x_max, frame);
            let width = (map_x(x_bounds[col + 1], x_min, x_max, frame) - left).max(0.5);
            draw(row, col, left, top, width, height);
        }
    }
}

pub(super) fn sequential_color(t: f64) -> Rgb {
    Rgb::from(plot::sequential_color(t))
}
pub(super) fn diverging_color(t: f64) -> Rgb {
    Rgb::from(plot::diverging_color(t))
}
impl From<(u8, u8, u8)> for Rgb {
    fn from((r, g, b): (u8, u8, u8)) -> Self {
        Self(r, g, b)
    }
}
fn mix(left: (u8, u8, u8), right: (u8, u8, u8), t: f64) -> Rgb {
    Rgb::from(plot::mix(left, right, t))
}
#[cfg(test)]
mod tests;
