//! 报告模板中的图表绘制：PNG 与 PDF 共用同一套布局、单位和缺测标注。

use super::CoordinateBasis;
use super::support::{
    axis_label, format_number, format_percent, format_signed, truncate_chars, unit_or_undeclared,
};
use crate::analysis::{
    Alignment, BoxPlot, Chart, Comparison, Contours, Coverage, Heatmap, Histogram, Overlay,
    Projection3d, Scatter,
};

pub(super) const WIDTH: f32 = 960.0;
pub(super) const HEIGHT: f32 = 540.0;

const PLOT_LEFT: f32 = 80.0;
const PLOT_TOP: f32 = 64.0;
const PLOT_HEIGHT: f32 = 390.0;
const WIDE_RIGHT: f32 = 910.0;
const BAR_RIGHT: f32 = 880.0;
const COLORBAR_X: f32 = 906.0;
const COLORBAR_WIDTH: f32 = 16.0;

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

pub(super) fn describe(chart: &Chart) -> ChartDescription {
    match chart {
        Chart::Overlay(overlay) => describe_overlay(overlay),
        Chart::Scatter(scatter) => describe_scatter(scatter),
        Chart::Histogram(histogram) => describe_histogram(histogram),
        Chart::BoxPlot(boxes) => describe_box(boxes),
        Chart::Heatmap(map) => describe_heatmap(map),
        Chart::Contours { map, contours } => describe_contours(map, contours),
        Chart::Surface { map, projection } => describe_surface(map, projection),
        Chart::Coverage(coverage) => describe_coverage(coverage),
        Chart::Comparison(comparison) => describe_comparison(comparison),
    }
}

pub(super) fn metadata(
    chart: &Chart,
    coordinate: Option<&CoordinateBasis>,
) -> Vec<(String, String)> {
    let description = describe(chart);
    vec![
        ("Title".to_owned(), description.title),
        (
            "Units".to_owned(),
            if description.units.is_empty() {
                "未声明".to_owned()
            } else {
                description.units.join(", ")
            },
        ),
        ("Missing".to_owned(), description.missing.to_string()),
        ("Coverage".to_owned(), coverage_label(description.coverage)),
        (
            "CoverageNumerator".to_owned(),
            description.coverage.numerator.to_string(),
        ),
        (
            "CoverageDenominator".to_owned(),
            description.coverage.denominator.to_string(),
        ),
        (
            "Coordinate".to_owned(),
            coordinate.map_or_else(|| "—".to_owned(), CoordinateBasis::label),
        ),
        ("Detail".to_owned(), description.detail),
        ("Template".to_owned(), "openape-analysis/1".to_owned()),
    ]
}

fn describe_overlay(overlay: &Overlay) -> ChartDescription {
    let mut units = Vec::new();
    for series in &overlay.series {
        push_unit(&mut units, &series.unit);
    }
    let coverage = overlay_coverage(overlay);
    let missing = coverage.denominator.saturating_sub(coverage.numerator);
    let mut detail = format!(
        "对齐: {} · 通道 {} · 有效 {} · 全部 {} · 缺测 {}",
        alignment_label(overlay.alignment),
        overlay.series.len(),
        coverage.numerator,
        coverage.denominator,
        missing
    );
    if let Some(gap) = overlay.gap_us {
        detail.push_str(&format!(
            " · 断线阈值 {} ms",
            format_number(gap as f64 / 1000.0)
        ));
    }
    ChartDescription {
        title: format!("多录制对齐叠加（{}）", alignment_label(overlay.alignment)),
        units,
        missing,
        coverage,
        detail,
    }
}

fn describe_scatter(scatter: &Scatter) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &scatter.x_unit);
    push_unit(&mut units, &scatter.y_unit);
    let coverage = scatter_coverage(scatter);
    let missing = coverage.denominator.saturating_sub(coverage.numerator);
    ChartDescription {
        title: format!("XY 散点：{} vs {}", scatter.x_id, scatter.y_id),
        units,
        missing,
        coverage,
        detail: format!(
            "配对 {}（每对计 2 点） · 全部样本 {} · X 未配对 {} · Y 未配对 {} · 非有限跳过 {}",
            scatter.points.len(),
            coverage.denominator,
            scatter.x_missing,
            scatter.y_missing,
            scatter.skipped
        ),
    }
}

fn describe_histogram(histogram: &Histogram) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &histogram.unit);
    let coverage = histogram_coverage(histogram);
    ChartDescription {
        title: format!("直方图：{}", histogram.id),
        units,
        missing: histogram.missing,
        coverage,
        detail: format!(
            "有效 {} · 全部 {} · 缺测 {} · 分箱 {}",
            histogram.total,
            coverage.denominator,
            histogram.missing,
            histogram.bins.len()
        ),
    }
}

fn describe_box(boxes: &[BoxPlot]) -> ChartDescription {
    let mut units = Vec::new();
    for plot in boxes {
        push_unit(&mut units, &plot.unit);
    }
    let coverage = box_coverage(boxes);
    let missing = coverage.denominator.saturating_sub(coverage.numerator);
    ChartDescription {
        title: "箱线图".to_owned(),
        units,
        missing,
        coverage,
        detail: format!(
            "分组 {} · 有效 {} · 全部 {} · 缺测 {}",
            boxes.len(),
            coverage.numerator,
            coverage.denominator,
            missing
        ),
    }
}

fn describe_heatmap(map: &Heatmap) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &map.unit);
    push_unit(&mut units, &map.x_unit);
    push_unit(&mut units, &map.y_unit);
    let stats = map.stats();
    let coverage = map_coverage(map);
    let missing = coverage.denominator.saturating_sub(coverage.numerator);
    ChartDescription {
        title: format!("Map 热力图：{}", map.id),
        units,
        missing,
        coverage,
        detail: match stats {
            Some(stats) => format!(
                "有效 {} · 全部 {} · 缺测 {} · 覆盖率 {} · 范围 [{}, {}]{}",
                coverage.numerator,
                coverage.denominator,
                missing,
                coverage_label(coverage),
                format_number(stats.min),
                format_number(stats.max),
                unit_suffix(&map.unit)
            ),
            None => format!(
                "有效 0 · 全部 {} · 缺测 {} · 覆盖率 {}",
                coverage.denominator,
                missing,
                coverage_label(coverage)
            ),
        },
    }
}

fn describe_contours(map: &Heatmap, contours: &Contours) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &map.unit);
    push_unit(&mut units, &map.x_unit);
    push_unit(&mut units, &map.y_unit);
    let coverage = map_coverage(map);
    let missing = coverage.denominator.saturating_sub(coverage.numerator);
    ChartDescription {
        title: format!("Map 等高线：{}", map.id),
        units,
        missing,
        coverage,
        detail: format!(
            "层级 {} · 线段 {} · 全部单元 {} · 缺测单元 {} · 覆盖率 {} · 值单位 {}",
            contours.levels.len(),
            contours.segments.len(),
            coverage.denominator,
            contours.missing_cells,
            coverage_label(coverage),
            if map.unit.is_empty() {
                "未声明".to_owned()
            } else {
                format!("[{}]", map.unit)
            }
        ),
    }
}

fn describe_surface(map: &Heatmap, projection: &Projection3d) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &map.unit);
    push_unit(&mut units, &map.x_unit);
    push_unit(&mut units, &map.y_unit);
    let coverage = map_coverage(map);
    let missing = coverage.denominator.saturating_sub(coverage.numerator);
    ChartDescription {
        title: format!("Map 三维图：{}", map.id),
        units,
        missing,
        coverage,
        detail: format!(
            "顶点 {} · 曲面单元 {} · 全部单元 {} · 缺测单元 {} · 覆盖率 {} · Z 范围 [{}, {}]{} · X{} · Y{}",
            projection.points.len(),
            projection.faces.len(),
            coverage.denominator,
            projection.missing_cells,
            coverage_label(coverage),
            format_number(projection.min_value),
            format_number(projection.max_value),
            unit_suffix(&map.unit),
            unit_suffix(&map.x_unit),
            unit_suffix(&map.y_unit)
        ),
    }
}

fn describe_coverage(coverage: &Coverage) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &coverage.x_unit);
    push_unit(&mut units, &coverage.y_unit);
    let ratio = condition_coverage_ratio(coverage);
    ChartDescription {
        title: format!("工况覆盖：{} × {}", coverage.x_id, coverage.y_id),
        units,
        missing: coverage.missing,
        coverage: ratio,
        detail: format!(
            "样本 {} · 占用 {} · 全部 {} · 覆盖率 {} · 缺测 {}",
            coverage.samples,
            coverage.occupied,
            coverage.cells(),
            coverage_label(ratio),
            coverage.missing
        ),
    }
}

fn describe_comparison(comparison: &Comparison) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &comparison.unit);
    push_unit(&mut units, &comparison.x_unit);
    push_unit(&mut units, &comparison.y_unit);
    let coverage = comparison_coverage(comparison);
    ChartDescription {
        title: format!(
            "录制均值对比：{} → {}",
            comparison.before_id, comparison.after_id
        ),
        units,
        missing: comparison.missing,
        coverage,
        detail: format!(
            "有效 {} · 全部 {} · 变化 {}（|Δ|>{}） · 缺测 {} · 覆盖率 {} · 平均 Δ {} · 最大 |Δ| {}",
            comparison.compared,
            coverage.denominator,
            comparison.changed,
            format_number(comparison.tolerance),
            comparison.missing,
            coverage_label(coverage),
            format_signed(comparison.mean_delta),
            format_number(comparison.max_abs_delta)
        ),
    }
}

fn overlay_coverage(overlay: &Overlay) -> CoverageRatio {
    let mut valid = 0usize;
    let mut missing = 0usize;
    for series in &overlay.series {
        for &(_, value) in &series.points {
            if value.is_finite() {
                valid += 1;
            } else {
                missing += 1;
            }
        }
    }
    CoverageRatio::new(valid, valid.saturating_add(missing))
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

fn push_unit(units: &mut Vec<String>, unit: &str) {
    if !unit.trim().is_empty() && !units.iter().any(|existing| existing == unit) {
        units.push(unit.to_owned());
    }
}

fn unit_suffix(unit: &str) -> String {
    if unit.trim().is_empty() {
        String::new()
    } else {
        format!(" [{unit}]")
    }
}

fn alignment_label(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::Time => "按时间",
        Alignment::Start => "按起点",
        Alignment::Event => "按事件",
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
            Err(error) => paint_error("工况覆盖", &error, painter),
        },
        Chart::Comparison(comparison) => match validate_comparison(comparison) {
            Ok(()) => {
                paint_comparison(comparison, painter);
                paint_coordinate(coordinate, painter);
            }
            Err(error) => paint_error("录制均值对比", &error, painter),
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

#[derive(Clone)]
struct Axis {
    label: String,
    min: f64,
    max: f64,
    ticks: Vec<f64>,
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
    let ratio = if max > min {
        (value - min) / (max - min)
    } else {
        0.5
    };
    frame.left + ratio.clamp(0.0, 1.0) as f32 * frame.width
}

fn map_y(value: f64, min: f64, max: f64, frame: &Frame) -> f32 {
    let ratio = if max > min {
        (value - min) / (max - min)
    } else {
        0.5
    };
    frame.top + (1.0 - ratio.clamp(0.0, 1.0) as f32) * frame.height
}

fn axis_range(min: f64, max: f64) -> (f64, f64) {
    if min == max {
        let pad = if min == 0.0 { 1.0 } else { min.abs() * 0.1 };
        (min - pad, max + pad)
    } else {
        let pad = (max - min) * 0.05;
        (min - pad, max + pad)
    }
}

fn linear_ticks(min: f64, max: f64, count: usize) -> Vec<f64> {
    if count < 2 || min == max {
        return vec![min];
    }
    (0..count)
        .map(|index| min + (max - min) * index as f64 / (count - 1) as f64)
        .collect()
}

fn sampled_values(values: &[f64], max_count: usize) -> Vec<f64> {
    if values.is_empty() || max_count == 0 {
        return Vec::new();
    }
    if values.len() <= max_count {
        return values.to_vec();
    }
    if max_count == 1 {
        return vec![values[0]];
    }
    let last = values.len() - 1;
    (0..max_count)
        .map(|index| values[index * last / (max_count - 1)])
        .collect()
}

fn grid_bounds(axis: &[f64]) -> Vec<f64> {
    if axis.is_empty() {
        return Vec::new();
    }
    if axis.len() == 1 {
        return vec![axis[0] - 0.5, axis[0] + 0.5];
    }
    let mut bounds = Vec::with_capacity(axis.len() + 1);
    bounds.push(axis[0] - (axis[1] - axis[0]) / 2.0);
    for pair in axis.windows(2) {
        bounds.push((pair[0] + pair[1]) / 2.0);
    }
    let last = axis.len() - 1;
    bounds.push(axis[last] + (axis[last] - axis[last - 1]) / 2.0);
    bounds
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
    let t = t.clamp(0.0, 1.0);
    let low = (239, 246, 255);
    let mid = (96, 165, 250);
    let high = (30, 64, 175);
    if t <= 0.5 {
        mix(low, mid, t * 2.0)
    } else {
        mix(mid, high, (t - 0.5) * 2.0)
    }
}

pub(super) fn diverging_color(t: f64) -> Rgb {
    let t = t.clamp(-1.0, 1.0);
    let neutral = (248, 250, 252);
    let negative = (29, 78, 216);
    let positive = (185, 28, 28);
    if t < 0.0 {
        mix(neutral, negative, -t)
    } else {
        mix(neutral, positive, t)
    }
}

fn mix(left: (u8, u8, u8), right: (u8, u8, u8), t: f64) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let blend = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * t).round() as u8;
    Rgb(
        blend(left.0, right.0),
        blend(left.1, right.1),
        blend(left.2, right.2),
    )
}

fn paint_overlay(
    overlay: &Overlay,
    coordinate: Option<&CoordinateBasis>,
    painter: &mut impl Painter,
) {
    if let Some(first) = overlay.series.first() {
        let unit = first.unit.trim();
        if overlay
            .series
            .iter()
            .any(|series| series.unit.trim() != unit)
        {
            paint_error(
                "多录制对齐叠加",
                "不同单位不能共用同一纵轴：请按单位拆分叠加",
                painter,
            );
            return;
        }
    }
    paint_background(painter);
    let title = format!(
        "Overlay ({}) · {} series",
        alignment_label(overlay.alignment),
        overlay.series.len()
    );
    paint_title(painter, &title);
    paint_coordinate(coordinate, painter);
    let frame = Frame::new(false);
    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    let mut valid_count = 0usize;
    let mut missing_count = 0usize;
    for series in &overlay.series {
        for &(time_us, value) in &series.points {
            if !value.is_finite() {
                missing_count += 1;
                continue;
            }
            let time_s = time_us as f64 / 1_000_000.0;
            x_min = x_min.min(time_s);
            x_max = x_max.max(time_s);
            y_min = y_min.min(value);
            y_max = y_max.max(value);
            valid_count += 1;
        }
    }
    let coverage = overlay_coverage(overlay);
    let mut note = format!(
        "Alignment: {} · Series {} · Valid {} · Missing {} · 覆盖率 {}",
        alignment_label(overlay.alignment),
        overlay.series.len(),
        valid_count,
        missing_count,
        coverage_label(coverage)
    );
    if let Some(gap) = overlay.gap_us {
        note.push_str(&format!(
            " · Gap threshold {} ms",
            format_number(gap as f64 / 1000.0)
        ));
    }
    if valid_count == 0 {
        paint_empty(painter, &frame, &note);
        return;
    }
    let (x_range_min, x_range_max) = axis_range(x_min, x_max);
    let (y_range_min, y_range_max) = axis_range(y_min, y_max);
    let y_label = axis_label(
        "Value",
        overlay
            .series
            .first()
            .map(|series| series.unit.as_str())
            .unwrap_or(""),
    );
    let x_axis = Axis {
        label: coordinate
            .map_or_else(
                || alignment_axis_label(overlay.alignment),
                CoordinateBasis::svg_axis_label,
            )
            .to_owned(),
        min: x_range_min,
        max: x_range_max,
        ticks: linear_ticks(x_range_min, x_range_max, 5),
    };
    let y_axis = Axis {
        label: y_label,
        min: y_range_min,
        max: y_range_max,
        ticks: linear_ticks(y_range_min, y_range_max, 5),
    };
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let mut legend = Vec::new();
    for (index, series) in overlay.series.iter().enumerate() {
        let color = SERIES_COLORS[index % SERIES_COLORS.len()];
        let mut run = Vec::new();
        let mut last_time: Option<i64> = None;
        for &(time_us, value) in &series.points {
            if !value.is_finite() {
                paint_finite_line(painter, &run, color, 1.8);
                run.clear();
                last_time = None;
                continue;
            }
            if let (Some(gap), Some(last)) = (overlay.gap_us, last_time)
                && time_us.abs_diff(last) > gap
            {
                paint_finite_line(painter, &run, color, 1.8);
                run.clear();
            }
            run.push((
                map_x(
                    time_us as f64 / 1_000_000.0,
                    x_range_min,
                    x_range_max,
                    &frame,
                ),
                map_y(value, y_range_min, y_range_max, &frame),
            ));
            last_time = Some(time_us);
        }
        paint_finite_line(painter, &run, color, 1.8);
        legend.push((
            format!(
                "{} / {} [{}]",
                series.recording,
                series.id,
                unit_or_undeclared(&series.unit)
            ),
            color,
        ));
    }
    draw_legend(painter, &frame, &legend);
    paint_footer(painter, &note);
}

fn paint_scatter(
    scatter: &Scatter,
    coordinate: Option<&CoordinateBasis>,
    painter: &mut impl Painter,
) {
    paint_background(painter);
    paint_title(
        painter,
        &format!("XY Scatter: {} vs {}", scatter.x_id, scatter.y_id),
    );
    paint_coordinate(coordinate, painter);
    let frame = Frame::new(false);
    let valid: Vec<(f64, f64)> = scatter
        .points
        .iter()
        .copied()
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .collect();
    let coverage = scatter_coverage(scatter);
    let note = format!(
        "Paired {} · X missing {} · Y missing {} · Skipped {} · 覆盖率 {}",
        valid.len(),
        scatter.x_missing,
        scatter.y_missing,
        scatter.skipped,
        coverage_label(coverage)
    );
    if valid.is_empty() {
        paint_empty(painter, &frame, &note);
        return;
    }
    let x_min = valid
        .iter()
        .map(|point| point.0)
        .fold(f64::INFINITY, f64::min);
    let x_max = valid
        .iter()
        .map(|point| point.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let y_min = valid
        .iter()
        .map(|point| point.1)
        .fold(f64::INFINITY, f64::min);
    let y_max = valid
        .iter()
        .map(|point| point.1)
        .fold(f64::NEG_INFINITY, f64::max);
    let (x_range_min, x_range_max) = axis_range(x_min, x_max);
    let (y_range_min, y_range_max) = axis_range(y_min, y_max);
    let x_axis = Axis {
        label: axis_label(&scatter.x_id, &scatter.x_unit),
        min: x_range_min,
        max: x_range_max,
        ticks: linear_ticks(x_range_min, x_range_max, 5),
    };
    let y_axis = Axis {
        label: axis_label(&scatter.y_id, &scatter.y_unit),
        min: y_range_min,
        max: y_range_max,
        ticks: linear_ticks(y_range_min, y_range_max, 5),
    };
    draw_axes(painter, &frame, &x_axis, &y_axis);
    for &(x, y) in &valid {
        painter.circle(
            map_x(x, x_range_min, x_range_max, &frame),
            map_y(y, y_range_min, y_range_max, &frame),
            2.8,
            Some(Rgb::BLUE),
            None,
        );
    }
    paint_footer(painter, &note);
}

fn paint_histogram(histogram: &Histogram, painter: &mut impl Painter) {
    paint_background(painter);
    paint_title(painter, &format!("Histogram: {}", histogram.id));
    let frame = Frame::new(false);
    let coverage = histogram_coverage(histogram);
    let note = format!(
        "Valid {} · Missing {} · Bins {} · 覆盖率 {}",
        histogram.total,
        histogram.missing,
        histogram.bins.len(),
        coverage_label(coverage)
    );
    if histogram.bins.is_empty() {
        paint_empty(painter, &frame, &note);
        return;
    }
    let x_min = histogram.bins[0].lower;
    let x_max = histogram.bins[histogram.bins.len() - 1].upper;
    let max_count = histogram
        .bins
        .iter()
        .map(|bin| bin.count)
        .max()
        .unwrap_or(0);
    let y_max = if max_count == 0 {
        1.0
    } else {
        max_count as f64
    };
    let y_ticks: Vec<f64> = if max_count <= 8 {
        (0..=max_count).map(|count| count as f64).collect()
    } else {
        linear_ticks(0.0, y_max, 5)
    };
    let x_axis = Axis {
        label: axis_label(&histogram.id, &histogram.unit),
        min: x_min,
        max: x_max,
        ticks: linear_ticks(x_min, x_max, 5),
    };
    let y_axis = Axis {
        label: "Count".to_owned(),
        min: 0.0,
        max: y_max,
        ticks: y_ticks,
    };
    draw_axes(painter, &frame, &x_axis, &y_axis);
    for bin in &histogram.bins {
        if bin.count == 0 {
            continue;
        }
        let x0 = map_x(bin.lower, x_min, x_max, &frame);
        let x1 = map_x(bin.upper, x_min, x_max, &frame);
        let width = (x1 - x0).max(0.5);
        let height = bin.count as f64 / y_max * f64::from(frame.height);
        let y = frame.top + frame.height - height as f32;
        painter.rect(
            x0,
            y,
            width,
            height as f32,
            Some(Rgb(59, 130, 246)),
            Some((Rgb::BLUE_DARK, 0.8)),
        );
        if histogram.bins.len() <= 24 {
            painter.text(
                x0 + width / 2.0,
                y - 3.0,
                &bin.count.to_string(),
                12.0,
                Rgb::TEXT,
                TextAnchor::Middle,
            );
        }
    }
    paint_footer(painter, &note);
}

fn paint_box_plot(boxes: &[BoxPlot], painter: &mut impl Painter) {
    if let Some(first) = boxes.first() {
        let unit = first.unit.trim();
        if boxes.iter().any(|plot| plot.unit.trim() != unit) {
            paint_error(
                "箱线图",
                "不同单位不能共用同一纵轴：请按单位拆分叠加",
                painter,
            );
            return;
        }
    }
    paint_background(painter);
    paint_title(painter, "Box Plot");
    let frame = Frame::new(false);
    let coverage = box_coverage(boxes);
    if boxes.is_empty() {
        paint_empty(
            painter,
            &frame,
            &format!("Groups 0 · 覆盖率 {}", coverage_label(coverage)),
        );
        return;
    }
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    let mut total = 0usize;
    let mut missing = 0usize;
    for plot in boxes {
        y_min = y_min.min(plot.lower_whisker);
        y_max = y_max.max(plot.upper_whisker);
        for &outlier in &plot.outliers {
            y_min = y_min.min(outlier);
            y_max = y_max.max(outlier);
        }
        total += plot.count;
        missing += plot.missing;
    }
    let (y_range_min, y_range_max) = axis_range(y_min, y_max);
    let y_label = axis_label(
        "Value",
        boxes.first().map(|plot| plot.unit.as_str()).unwrap_or(""),
    );
    let x_axis = Axis {
        label: String::new(),
        min: 0.0,
        max: boxes.len() as f64,
        ticks: Vec::new(),
    };
    let y_axis = Axis {
        label: y_label,
        min: y_range_min,
        max: y_range_max,
        ticks: linear_ticks(y_range_min, y_range_max, 5),
    };
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let slot = frame.width / boxes.len() as f32;
    for (index, plot) in boxes.iter().enumerate() {
        let center = frame.left + slot * (index as f32 + 0.5);
        let half = (slot * 0.28).min(34.0);
        let color = SERIES_COLORS[index % SERIES_COLORS.len()];
        let y_upper = map_y(plot.upper_whisker, y_range_min, y_range_max, &frame);
        let y_lower = map_y(plot.lower_whisker, y_range_min, y_range_max, &frame);
        let y_q1 = map_y(plot.q1, y_range_min, y_range_max, &frame);
        let y_q3 = map_y(plot.q3, y_range_min, y_range_max, &frame);
        let y_median = map_y(plot.median, y_range_min, y_range_max, &frame);
        painter.line(center, y_upper, center, y_lower, Rgb::TEXT, 1.2);
        painter.line(
            center - half * 0.5,
            y_upper,
            center + half * 0.5,
            y_upper,
            Rgb::TEXT,
            1.2,
        );
        painter.line(
            center - half * 0.5,
            y_lower,
            center + half * 0.5,
            y_lower,
            Rgb::TEXT,
            1.2,
        );
        let box_top = y_q3.min(y_q1);
        let box_height = (y_q3 - y_q1).abs().max(0.8);
        painter.rect(
            center - half,
            box_top,
            half * 2.0,
            box_height,
            Some(mix((color.0, color.1, color.2), (255, 255, 255), 0.65)),
            Some((color, 1.4)),
        );
        painter.line(center - half, y_median, center + half, y_median, color, 2.2);
        for &outlier in &plot.outliers {
            let py = map_y(outlier, y_range_min, y_range_max, &frame);
            painter.circle(center, py, 2.6, Some(Rgb::WHITE), Some((color, 1.2)));
        }
        let label = axis_label(&plot.id, &plot.unit);
        let short = if label.chars().count() <= 18 {
            label
        } else {
            format!("{}…", label.chars().take(17).collect::<String>())
        };
        painter.text(
            center,
            frame.top + frame.height + 18.0,
            &short,
            12.0,
            Rgb::TEXT,
            TextAnchor::Middle,
        );
    }
    paint_footer(
        painter,
        &format!(
            "Groups {} · Valid {} · Missing {} · 覆盖率 {}",
            boxes.len(),
            total,
            missing,
            coverage_label(coverage)
        ),
    );
}

fn paint_heatmap_cells(
    map: &Heatmap,
    frame: &Frame,
    min: f64,
    max: f64,
    label_cells: bool,
    painter: &mut impl Painter,
) {
    let x_bounds = grid_bounds(&map.x_axis);
    let y_bounds = grid_bounds(&map.y_axis);
    for_each_grid_cell(
        &x_bounds,
        &y_bounds,
        frame,
        |row, col, left, top, width, height| {
            let value = map
                .values
                .get(row)
                .and_then(|values| values.get(col))
                .copied()
                .flatten();
            match value {
                Some(value) if value.is_finite() => {
                    let t = if max > min {
                        (value - min) / (max - min)
                    } else {
                        0.5
                    };
                    let fill = sequential_color(t);
                    painter.rect(
                        left,
                        top,
                        width,
                        height,
                        Some(fill),
                        Some((Rgb::WHITE, 1.0)),
                    );
                    if label_cells {
                        let text_color = if t > 0.55 { Rgb::WHITE } else { Rgb::TITLE };
                        painter.text(
                            left + width / 2.0,
                            top + height / 2.0 + 4.0,
                            &format_number(value),
                            12.0,
                            text_color,
                            TextAnchor::Middle,
                        );
                    }
                }
                _ => {
                    draw_missing_cell(painter, left, top, width, height);
                    if label_cells {
                        painter.text(
                            left + width / 2.0,
                            top + height / 2.0 + 4.0,
                            "Missing",
                            12.0,
                            Rgb::MUTED,
                            TextAnchor::Middle,
                        );
                    }
                }
            }
        },
    );
}

fn paint_heatmap(map: &Heatmap, painter: &mut impl Painter) {
    paint_background(painter);
    paint_title(painter, &format!("Map Heatmap: {}", map.id));
    let frame = Frame::new(true);
    let x_bounds = grid_bounds(&map.x_axis);
    let y_bounds = grid_bounds(&map.y_axis);
    let x_min = x_bounds.first().copied().unwrap_or(0.0);
    let x_max = x_bounds.last().copied().unwrap_or(1.0);
    let y_min = y_bounds.first().copied().unwrap_or(0.0);
    let y_max = y_bounds.last().copied().unwrap_or(1.0);
    let x_axis = Axis {
        label: axis_label("X", &map.x_unit),
        min: x_min,
        max: x_max,
        ticks: sampled_values(&map.x_axis, 8),
    };
    let y_axis = Axis {
        label: axis_label("Y", &map.y_unit),
        min: y_min,
        max: y_max,
        ticks: sampled_values(&map.y_axis, 8),
    };
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let stats = map.stats();
    let coverage = map_coverage(map);
    let (min, max) = stats.map_or((0.0, 0.0), |stats| (stats.min, stats.max));
    let label_cells = map.values.iter().map(Vec::len).sum::<usize>() <= 64;
    paint_heatmap_cells(map, &frame, min, max, label_cells, painter);
    if let Some(stats) = stats {
        let middle = stats.min + (stats.max - stats.min) / 2.0;
        draw_colorbar(
            painter,
            &frame,
            &format_number(stats.min),
            &format_number(middle),
            &format_number(stats.max),
            &axis_label("Value", &map.unit),
            false,
        );
        paint_footer(
            painter,
            &format!(
                "Valid {} · Missing {} · Coverage {} · Range [{}, {}]{}",
                coverage.numerator,
                coverage.denominator.saturating_sub(coverage.numerator),
                coverage_label(coverage),
                format_number(stats.min),
                format_number(stats.max),
                unit_suffix(&map.unit)
            ),
        );
    } else {
        paint_footer(
            painter,
            &format!(
                "Valid 0 · Missing {} · Coverage {}",
                coverage.denominator,
                coverage_label(coverage)
            ),
        );
    }
}

fn paint_contours(map: &Heatmap, contours: &Contours, painter: &mut impl Painter) {
    paint_background(painter);
    paint_title(painter, &format!("Map Contours: {}", map.id));
    let frame = Frame::new(true);
    let x_bounds = grid_bounds(&map.x_axis);
    let y_bounds = grid_bounds(&map.y_axis);
    let x_min = x_bounds.first().copied().unwrap_or(0.0);
    let x_max = x_bounds.last().copied().unwrap_or(1.0);
    let y_min = y_bounds.first().copied().unwrap_or(0.0);
    let y_max = y_bounds.last().copied().unwrap_or(1.0);
    let x_axis = Axis {
        label: axis_label("X", &map.x_unit),
        min: x_min,
        max: x_max,
        ticks: sampled_values(&map.x_axis, 8),
    };
    let y_axis = Axis {
        label: axis_label("Y", &map.y_unit),
        min: y_min,
        max: y_max,
        ticks: sampled_values(&map.y_axis, 8),
    };
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let stats = map.stats();
    let coverage = map_coverage(map);
    let (min, max) = stats.map_or((0.0, 0.0), |stats| (stats.min, stats.max));
    for_each_grid_cell(
        &x_bounds,
        &y_bounds,
        &frame,
        |row, col, left, top, width, height| {
            let value = map
                .values
                .get(row)
                .and_then(|values| values.get(col))
                .copied()
                .flatten();
            match value {
                Some(value) if value.is_finite() => {
                    let t = if max > min {
                        (value - min) / (max - min)
                    } else {
                        0.5
                    };
                    let base = sequential_color(t);
                    let fill = mix((base.0, base.1, base.2), (255, 255, 255), 0.65);
                    painter.rect(
                        left,
                        top,
                        width,
                        height,
                        Some(fill),
                        Some((Rgb::WHITE, 0.8)),
                    );
                }
                _ => draw_missing_cell(painter, left, top, width, height),
            }
        },
    );
    for segment in &contours.segments {
        let level_index = contours
            .levels
            .iter()
            .position(|&level| level == segment.level)
            .unwrap_or(0);
        let color = SERIES_COLORS[level_index % SERIES_COLORS.len()];
        painter.line(
            map_x(segment.from.0, x_min, x_max, &frame),
            map_y(segment.from.1, y_min, y_max, &frame),
            map_x(segment.to.0, x_min, x_max, &frame),
            map_y(segment.to.1, y_min, y_max, &frame),
            color,
            1.8,
        );
    }
    if let Some(stats) = stats {
        let middle = stats.min + (stats.max - stats.min) / 2.0;
        draw_colorbar(
            painter,
            &frame,
            &format_number(stats.min),
            &format_number(middle),
            &format_number(stats.max),
            &axis_label("Value", &map.unit),
            false,
        );
    }
    paint_footer(
        painter,
        &format!(
            "Levels {} · Segments {} · Missing cells {} · Total cells {} · Coverage {} · Unit {}",
            contours.levels.len(),
            contours.segments.len(),
            contours.missing_cells,
            coverage.denominator,
            coverage_label(coverage),
            unit_or_undeclared(&map.unit)
        ),
    );
}

fn paint_surface(map: &Heatmap, projection: &Projection3d, painter: &mut impl Painter) {
    paint_background(painter);
    paint_title(painter, &format!("Map 3D Surface: {}", map.id));
    let frame = Frame::new(true);
    let coverage = map_coverage(map);
    if projection.points.is_empty() {
        paint_empty(
            painter,
            &frame,
            &format!("No valid samples · 覆盖率 {}", coverage_label(coverage)),
        );
        return;
    }
    painter.rect(
        frame.left,
        frame.top,
        frame.width,
        frame.height,
        Some(Rgb::SURFACE_BG),
        Some((Rgb::AXIS, 1.0)),
    );
    for face in &projection.faces {
        let mut corners = [(0.0_f32, 0.5_f32); 4];
        let mut sum = 0.0_f64;
        let mut valid = true;
        for (slot, &index) in corners.iter_mut().zip(face) {
            let Some(point) = projection.points.get(index) else {
                valid = false;
                break;
            };
            *slot = (point.x as f32, point.y as f32);
            sum += point.value;
        }
        if !valid {
            continue;
        }
        let average = sum / 4.0;
        let t = if projection.max_value > projection.min_value {
            (average - projection.min_value) / (projection.max_value - projection.min_value)
        } else {
            0.5
        };
        let fill = sequential_color(t);
        let polygon: Vec<(f32, f32)> = corners
            .iter()
            .map(|(x, y)| {
                (
                    frame.left + x * frame.width,
                    frame.top + (1.0 - y) * frame.height,
                )
            })
            .collect();
        painter.polygon(&polygon, Some(fill), Some((Rgb::SURFACE_STROKE, 0.6)));
    }
    let middle = projection.min_value + (projection.max_value - projection.min_value) / 2.0;
    draw_colorbar(
        painter,
        &frame,
        &format_number(projection.min_value),
        &format_number(middle),
        &format_number(projection.max_value),
        &axis_label("Z", &map.unit),
        false,
    );
    paint_footer(
        painter,
        &format!(
            "Points {} · Faces {} · Missing cells {} · Total cells {} · Coverage {} · Z range [{}, {}]{} · X{} · Y{}",
            projection.points.len(),
            projection.faces.len(),
            projection.missing_cells,
            coverage.denominator,
            coverage_label(coverage),
            format_number(projection.min_value),
            format_number(projection.max_value),
            unit_suffix(&map.unit),
            unit_suffix(&map.x_unit),
            unit_suffix(&map.y_unit)
        ),
    );
}

fn validate_coverage(coverage: &Coverage) -> Result<(), String> {
    if coverage.x_edges.len() < 2 || coverage.y_edges.len() < 2 {
        return Err("覆盖分箱边界不足".to_owned());
    }
    if coverage
        .x_edges
        .iter()
        .chain(coverage.y_edges.iter())
        .any(|value| !value.is_finite())
    {
        return Err("输入包含非有限数值".to_owned());
    }
    if coverage.x_edges.windows(2).any(|pair| pair[0] >= pair[1])
        || coverage.y_edges.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err("覆盖分箱边界必须严格递增".to_owned());
    }
    if coverage.counts.len() != coverage.y_edges.len() - 1
        || coverage
            .counts
            .iter()
            .any(|row| row.len() != coverage.x_edges.len() - 1)
    {
        return Err("覆盖计数与分箱边界不一致".to_owned());
    }
    Ok(())
}

fn paint_coverage(
    coverage: &Coverage,
    coordinate: Option<&CoordinateBasis>,
    painter: &mut impl Painter,
) {
    paint_background(painter);
    paint_title(
        painter,
        &format!("Condition Coverage: {} x {}", coverage.x_id, coverage.y_id),
    );
    paint_coordinate(coordinate, painter);
    let frame = Frame::new(true);
    let x_min = coverage.x_edges[0];
    let x_max = coverage.x_edges[coverage.x_edges.len() - 1];
    let y_min = coverage.y_edges[0];
    let y_max = coverage.y_edges[coverage.y_edges.len() - 1];
    let x_axis = Axis {
        label: axis_label(&coverage.x_id, &coverage.x_unit),
        min: x_min,
        max: x_max,
        ticks: sampled_values(&coverage.x_edges, 6),
    };
    let y_axis = Axis {
        label: axis_label(&coverage.y_id, &coverage.y_unit),
        min: y_min,
        max: y_max,
        ticks: sampled_values(&coverage.y_edges, 6),
    };
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let actual_max = coverage.counts.iter().flatten().copied().max().unwrap_or(0);
    let scale_max = actual_max.max(1);
    let label_cells = coverage.cells() <= 100;
    for (row, counts) in coverage.counts.iter().enumerate() {
        let Some(&row_top) = coverage.y_edges.get(row + 1) else {
            continue;
        };
        let top = map_y(row_top, y_min, y_max, &frame);
        let height = (map_y(coverage.y_edges[row], y_min, y_max, &frame) - top).max(0.5);
        for (col, &count) in counts.iter().enumerate() {
            let Some(&col_right) = coverage.x_edges.get(col + 1) else {
                continue;
            };
            let left = map_x(coverage.x_edges[col], x_min, x_max, &frame);
            let width = (map_x(col_right, x_min, x_max, &frame) - left).max(0.5);
            let (fill, text_color) = if count == 0 {
                (Rgb::WHITE, Rgb::AXIS)
            } else {
                let t = count as f64 / scale_max as f64;
                (
                    sequential_color(t),
                    if t > 0.55 { Rgb::WHITE } else { Rgb::TITLE },
                )
            };
            painter.rect(
                left,
                top,
                width,
                height,
                Some(fill),
                Some((Rgb::MISSING_LINE, 0.8)),
            );
            if label_cells {
                painter.text(
                    left + width / 2.0,
                    top + height / 2.0 + 4.0,
                    &count.to_string(),
                    12.0,
                    text_color,
                    TextAnchor::Middle,
                );
            }
        }
    }
    draw_colorbar(
        painter,
        &frame,
        "0",
        &format_number((scale_max / 2) as f64),
        &format_number(scale_max as f64),
        "Samples",
        false,
    );
    paint_footer(
        painter,
        &format!(
            "Samples {} · Occupied {}/{} · Coverage {} · Missing {}",
            coverage.samples,
            coverage.occupied,
            coverage.cells(),
            coverage_label(condition_coverage_ratio(coverage)),
            coverage.missing
        ),
    );
}

fn validate_comparison(comparison: &Comparison) -> Result<(), String> {
    if comparison.x_axis.is_empty() || comparison.y_axis.is_empty() {
        return Err("对比坐标轴为空".to_owned());
    }
    if comparison
        .x_axis
        .iter()
        .chain(comparison.y_axis.iter())
        .any(|value| !value.is_finite())
    {
        return Err("输入包含非有限数值".to_owned());
    }
    if comparison.x_axis.windows(2).any(|pair| pair[0] >= pair[1])
        || comparison.y_axis.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err("对比坐标轴必须严格递增".to_owned());
    }
    let rows = comparison.y_axis.len();
    let cols = comparison.x_axis.len();
    let shape_ok = comparison.before.len() == rows
        && comparison.after.len() == rows
        && comparison.delta.len() == rows
        && comparison.before.iter().all(|row| row.len() == cols)
        && comparison.after.iter().all(|row| row.len() == cols)
        && comparison.delta.iter().all(|row| row.len() == cols);
    if !shape_ok {
        return Err("对比网格维度与坐标轴不一致".to_owned());
    }
    Ok(())
}

fn paint_comparison(comparison: &Comparison, painter: &mut impl Painter) {
    paint_background(painter);
    paint_title(
        painter,
        &format!(
            "Recording Mean Comparison: {} -> {}",
            comparison.before_id, comparison.after_id
        ),
    );
    let frame = Frame::new(true);
    let x_bounds = grid_bounds(&comparison.x_axis);
    let y_bounds = grid_bounds(&comparison.y_axis);
    let x_min = x_bounds.first().copied().unwrap_or(0.0);
    let x_max = x_bounds.last().copied().unwrap_or(1.0);
    let y_min = y_bounds.first().copied().unwrap_or(0.0);
    let y_max = y_bounds.last().copied().unwrap_or(1.0);
    let x_axis = Axis {
        label: axis_label("X", &comparison.x_unit),
        min: x_min,
        max: x_max,
        ticks: sampled_values(&comparison.x_axis, 8),
    };
    let y_axis = Axis {
        label: axis_label("Y", &comparison.y_unit),
        min: y_min,
        max: y_max,
        ticks: sampled_values(&comparison.y_axis, 8),
    };
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let label_cells = comparison.cells() <= 64;
    for_each_grid_cell(
        &x_bounds,
        &y_bounds,
        &frame,
        |row, col, left, top, width, height| {
            let delta = comparison
                .delta
                .get(row)
                .and_then(|values| values.get(col))
                .copied()
                .flatten();
            match delta {
                Some(value) if value.is_finite() => {
                    let t = if comparison.max_abs_delta > 0.0 {
                        (value / comparison.max_abs_delta).clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    let fill = diverging_color(t);
                    painter.rect(
                        left,
                        top,
                        width,
                        height,
                        Some(fill),
                        Some((Rgb::WHITE, 1.0)),
                    );
                    if label_cells {
                        let text_color = if t.abs() > 0.55 {
                            Rgb::WHITE
                        } else {
                            Rgb::TITLE
                        };
                        painter.text(
                            left + width / 2.0,
                            top + height / 2.0 + 4.0,
                            &format_signed(value),
                            12.0,
                            text_color,
                            TextAnchor::Middle,
                        );
                    }
                }
                _ => {
                    draw_missing_cell(painter, left, top, width, height);
                    if label_cells {
                        painter.text(
                            left + width / 2.0,
                            top + height / 2.0 + 4.0,
                            "Missing",
                            12.0,
                            Rgb::MUTED,
                            TextAnchor::Middle,
                        );
                    }
                }
            }
        },
    );
    let max_label = format_number(comparison.max_abs_delta);
    let low = if comparison.max_abs_delta > 0.0 {
        format!("-{max_label}")
    } else {
        "0".to_owned()
    };
    let high = if comparison.max_abs_delta > 0.0 {
        format!("+{max_label}")
    } else {
        "0".to_owned()
    };
    draw_colorbar(
        painter,
        &frame,
        &low,
        "0",
        &high,
        &axis_label("d", &comparison.unit),
        true,
    );
    paint_footer(
        painter,
        &format!(
            "Compared {} · Total {} · Changed {} (|d|>{}) · Missing {} · Coverage {} · Mean d {} · Max |d| {}",
            comparison.compared,
            comparison.cells(),
            comparison.changed,
            format_number(comparison.tolerance),
            comparison.missing,
            coverage_label(comparison_coverage(comparison)),
            format_signed(comparison.mean_delta),
            format_number(comparison.max_abs_delta)
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::AlignedSeries;
    use openape_format_mf4::{EVENT_CAUSE_TOOL, EVENT_TYPE_MARKER};

    #[derive(Default)]
    struct RecordingPainter {
        texts: Vec<String>,
        rects: usize,
        lines: usize,
        polygons: usize,
        polylines: usize,
    }

    impl Painter for RecordingPainter {
        fn rect(
            &mut self,
            _x: f32,
            _y: f32,
            _width: f32,
            _height: f32,
            _fill: Option<Rgb>,
            _stroke: Option<(Rgb, f32)>,
        ) {
            self.rects += 1;
        }

        fn line(&mut self, _x1: f32, _y1: f32, _x2: f32, _y2: f32, _color: Rgb, _width: f32) {
            self.lines += 1;
        }

        fn polyline(&mut self, _points: &[(f32, f32)], _color: Rgb, _width: f32) {
            self.polylines += 1;
        }

        fn polygon(
            &mut self,
            _points: &[(f32, f32)],
            _fill: Option<Rgb>,
            _stroke: Option<(Rgb, f32)>,
        ) {
            self.polygons += 1;
        }

        fn circle(
            &mut self,
            _cx: f32,
            _cy: f32,
            _radius: f32,
            _fill: Option<Rgb>,
            _stroke: Option<(Rgb, f32)>,
        ) {
        }

        fn text(
            &mut self,
            _x: f32,
            _y: f32,
            text: &str,
            _size: f32,
            _color: Rgb,
            _anchor: TextAnchor,
        ) {
            self.texts.push(text.to_owned());
        }
    }

    #[test]
    fn descriptions_count_units_and_missing() {
        let map = Heatmap::new(
            "map",
            "Nm",
            "rpm",
            "%",
            vec![0.0, 1.0],
            vec![0.0, 1.0],
            vec![vec![Some(0.0), None], vec![Some(1.0), Some(2.0)]],
        )
        .expect("map");
        let description = describe(&Chart::Heatmap(map));
        assert_eq!(description.missing, 1);
        assert_eq!(description.units, vec!["Nm", "rpm", "%"]);
        assert_eq!(
            description.coverage,
            CoverageRatio {
                numerator: 3,
                denominator: 4,
            }
        );
        assert!(description.detail.contains("覆盖率 75.0%（3/4）"));
    }

    #[test]
    fn coverage_keeps_sample_and_grid_denominators() {
        let scatter = Scatter {
            x_id: "xcp:rpm".to_owned(),
            x_unit: "rpm".to_owned(),
            y_id: "can:speed".to_owned(),
            y_unit: "km/h".to_owned(),
            points: vec![(1000.0, 10.0)],
            x_missing: 1,
            y_missing: 0,
            skipped: 1,
        };
        let description = describe(&Chart::Scatter(scatter));
        assert_eq!(
            description.coverage,
            CoverageRatio {
                numerator: 2,
                denominator: 4,
            }
        );
        assert!(description.detail.contains("全部样本 4"));

        let coverage = Coverage {
            x_id: "xcp:rpm".to_owned(),
            x_unit: "rpm".to_owned(),
            y_id: "can:load".to_owned(),
            y_unit: "%".to_owned(),
            x_edges: vec![0.0, 1.0],
            y_edges: vec![0.0, 1.0],
            counts: vec![vec![1]],
            samples: 1,
            missing: 0,
            occupied: 1,
        };
        let description = describe(&Chart::Coverage(coverage));
        assert_eq!(
            description.coverage,
            CoverageRatio {
                numerator: 1,
                denominator: 1,
            }
        );
    }

    #[test]
    fn mixed_unit_overlay_is_rejected_instead_of_sharing_axis() {
        let overlay = Overlay {
            alignment: Alignment::Time,
            gap_us: None,
            series: vec![
                AlignedSeries {
                    recording: "track-001".to_owned(),
                    source: 0,
                    id: "xcp:rpm".to_owned(),
                    unit: "rpm".to_owned(),
                    points: vec![(0, 1000.0)],
                },
                AlignedSeries {
                    recording: "track-002".to_owned(),
                    source: 1,
                    id: "can:speed".to_owned(),
                    unit: "km/h".to_owned(),
                    points: vec![(0, 12.0)],
                },
            ],
        };
        let mut painter = RecordingPainter::default();
        paint(&Chart::Overlay(overlay), None, &mut painter);
        assert_eq!(painter.polylines, 0);
        assert!(
            painter
                .texts
                .iter()
                .any(|text| text.contains("不同单位不能共用同一纵轴"))
        );
    }

    #[test]
    fn overlay_axes_distinguish_original_time_and_aligned_coordinates() {
        let original = Overlay {
            alignment: Alignment::Time,
            gap_us: None,
            series: vec![AlignedSeries {
                recording: "track-001".to_owned(),
                source: 0,
                id: "xcp:rpm".to_owned(),
                unit: "rpm".to_owned(),
                points: vec![(1_000, 1000.0)],
            }],
        };
        let mut painter = RecordingPainter::default();
        paint(
            &Chart::Overlay(original),
            Some(&CoordinateBasis::OriginalTime),
            &mut painter,
        );
        assert!(painter.texts.iter().any(|text| text == "原始时标 [s]"));

        let identity = super::super::EventIdentity {
            name: "1".to_owned(),
            comment: "launch".to_owned(),
            event_type: EVENT_TYPE_MARKER,
            cause: EVENT_CAUSE_TOOL,
        };
        let aligned = Overlay {
            alignment: Alignment::Event,
            gap_us: None,
            series: vec![AlignedSeries {
                recording: "track-001".to_owned(),
                source: 0,
                id: "xcp:rpm".to_owned(),
                unit: "rpm".to_owned(),
                points: vec![(-1_000, 1000.0), (0, 1500.0)],
            }],
        };
        let coordinate = CoordinateBasis::AlignedEvent(identity);
        let mut painter = RecordingPainter::default();
        paint(&Chart::Overlay(aligned), Some(&coordinate), &mut painter);
        assert!(painter.texts.iter().any(|text| text == "对齐坐标 [s]"));
        assert!(painter.texts.iter().any(|text| text.contains("launch")));
        assert!(
            painter
                .texts
                .iter()
                .any(|text| text.contains("覆盖率 100.0%（2/2）"))
        );
    }

    #[test]
    fn map_contours_surface_and_comparison_paint_expected_marks() {
        let before = Heatmap::new(
            "before",
            "Nm",
            "rpm",
            "%",
            vec![0.0, 1.0, 2.0],
            vec![0.0, 1.0],
            vec![
                vec![Some(0.0), Some(1.0), Some(2.0)],
                vec![Some(1.0), Some(2.0), Some(3.0)],
            ],
        )
        .expect("before map");
        let after = Heatmap::new(
            "after",
            "Nm",
            "rpm",
            "%",
            vec![0.0, 1.0, 2.0],
            vec![0.0, 1.0],
            vec![
                vec![Some(0.5), Some(1.5), Some(2.5)],
                vec![Some(1.5), Some(2.5), Some(3.5)],
            ],
        )
        .expect("after map");

        let mut painter = RecordingPainter::default();
        paint(
            &Chart::Heatmap(before.clone()),
            Some(&CoordinateBasis::OriginalTime),
            &mut painter,
        );
        assert!(painter.rects > 0);
        assert!(
            painter
                .texts
                .iter()
                .any(|text| text.contains("Map Heatmap: before"))
        );
        assert!(painter.texts.iter().any(|text| text.contains("[Nm]")));
        assert!(painter.texts.iter().any(|text| text.contains("原始时标")));

        let contours = crate::analysis::contours(&before, &[0.5, 1.5, 2.5]).expect("contours");
        let mut painter = RecordingPainter::default();
        paint(
            &Chart::Contours {
                map: before.clone(),
                contours,
            },
            None,
            &mut painter,
        );
        assert!(painter.lines > 0);
        assert!(
            painter
                .texts
                .iter()
                .any(|text| text.contains("Map Contours: before"))
        );
        assert!(painter.texts.iter().any(|text| text.contains("Levels 3")));

        let projection = crate::analysis::project_map(&before, 35.0, 30.0).expect("projection");
        let mut painter = RecordingPainter::default();
        paint(
            &Chart::Surface {
                map: before.clone(),
                projection,
            },
            None,
            &mut painter,
        );
        assert_eq!(painter.polygons, 2);
        assert!(
            painter
                .texts
                .iter()
                .any(|text| text.contains("Map 3D Surface: before"))
        );

        let comparison = crate::analysis::compare_maps(&before, &after, 0.1).expect("comparison");
        let mut painter = RecordingPainter::default();
        paint(&Chart::Comparison(comparison), None, &mut painter);
        assert!(painter.rects > 0);
        assert!(
            painter
                .texts
                .iter()
                .any(|text| text.contains("Recording Mean Comparison: before -> after"))
        );
        assert!(painter.texts.iter().any(|text| text.contains("Compared 6")));
    }
}
