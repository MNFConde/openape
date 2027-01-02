//! Curve 与 Map 的可选只读预览，直接读取网格当前暂存值，不参与写入。

use super::{Sheet, parse_cell};
use crate::desktop::format_number;
use gpui::{
    component::{
        ActiveTheme as _, h_flex,
        plot::{PlotLabel, label::Text as PlotText},
        v_flex,
    },
    *,
};
use openape_desktop_source::editor::CalibrationMetadata;
use openape_workbench::selection::{Cell, CellRect, Selection};
use std::collections::BTreeMap;

const PREVIEW_HEIGHT: f32 = 132.0;
const PLOT_LEFT: f32 = 42.0;
const PLOT_RIGHT: f32 = 8.0;
const PLOT_TOP: f32 = 8.0;
const PLOT_BOTTOM: f32 = 16.0;
const MAX_HEATMAP_ROWS: usize = 64;
const MAX_HEATMAP_COLS: usize = 64;
const MAX_SELECTED_POINTS: usize = 128;
const HEAT_DARK: [u32; 5] = [0x1D4ED8, 0x0891B2, 0x22C55E, 0xEAB308, 0xDC2626];
const HEAT_LIGHT: [u32; 5] = [0x2563EB, 0x0891B2, 0x16A34A, 0xD97706, 0xDC2626];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// 网格对应的可选预览类型。
pub(super) enum PreviewKind {
    /// 一维 Curve 曲线。
    Curve,
    /// 二维或多维 Map 按网格行优先布局的热力图。
    Heatmap,
}

/// 按完整维度选择曲线或热力图预览；ASCII 表在网格入口禁用预览。
pub(super) fn preview_kind(shape: &[u32]) -> PreviewKind {
    if shape.len() >= 2 {
        PreviewKind::Heatmap
    } else {
        PreviewKind::Curve
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SelectedRegion {
    Empty,
    Rect(CellRect),
    Cells(Vec<Cell>),
}

impl SelectedRegion {
    fn from_selection(selection: &Selection) -> Self {
        let mut cells = selection.cells();
        let Some(first) = cells.next() else {
            return Self::Empty;
        };
        let mut list = vec![first];
        let mut last = first;
        for cell in cells {
            last = cell;
            list.push(cell);
        }
        let rect = CellRect::between(first, last);
        let expected = (last.row - first.row + 1).saturating_mul(last.col - first.col + 1);
        if expected == list.len() && rect.cells().eq(list.iter().copied()) {
            Self::Rect(rect)
        } else {
            Self::Cells(list)
        }
    }

    fn count(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Rect(rect) => rect.cells().count(),
            Self::Cells(cells) => cells.len(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PreviewCell {
    value: Option<f64>,
    invalid: bool,
}

#[derive(Debug, PartialEq)]
struct CurveScene {
    values: Vec<PreviewCell>,
    min: f64,
    max: f64,
    invalid: usize,
    selected: SelectedRegion,
    active: Option<usize>,
}

#[derive(Debug, PartialEq)]
struct HeatmapScene {
    rows: usize,
    cols: usize,
    sample_rows: usize,
    sample_cols: usize,
    samples: Vec<PreviewCell>,
    min: f64,
    max: f64,
    invalid_samples: usize,
    selected: SelectedRegion,
    active: Option<Cell>,
}

#[derive(Debug, PartialEq)]
enum Scene {
    Curve(CurveScene),
    Heatmap(HeatmapScene),
}

#[derive(Clone, Copy)]
struct PreviewColors {
    border: Hsla,
    grid: Hsla,
    muted: Hsla,
    selection: Hsla,
    selection_border: Hsla,
    active: Hsla,
    missing: Hsla,
    curve: Hsla,
    dark: bool,
}

/// 渲染只读预览面板；数据来自网格当前值，不触发写入或暂存变更。
pub(super) fn render(
    sheet_index: usize,
    sheet: &Sheet,
    active: Option<Cell>,
    preview_3d: bool,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let dark = theme.is_dark();
    let colors = PreviewColors {
        border: theme.border,
        grid: theme.chart_grid,
        muted: theme.muted_foreground,
        selection: theme.selection,
        selection_border: theme.selection.alpha(0.95),
        active: theme.accent,
        missing: theme.muted_foreground.alpha(0.28),
        curve: theme.accent,
        dark,
    };
    let scene = build_scene(sheet, active, cx);
    let unit = unit_label(sheet);
    let (title, legend) = match &scene {
        Scene::Curve(curve) => {
            let mut title = format!(
                "{} · 曲线预览 · 单位 {} · 已选 {} 格",
                sheet.name,
                unit,
                curve.selected.count()
            );
            if let Some(label) = invalid_label(curve.invalid, false) {
                title.push_str(&format!(" · {label}"));
            }
            let legend = h_flex()
                .items_center()
                .gap_1()
                .child(div().w(px(18.)).h(px(2.)).bg(theme.accent))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!(
                            "{} ~ {}",
                            format_number(curve.min),
                            format_number(curve.max)
                        )),
                )
                .into_any_element();
            (title, legend)
        }
        Scene::Heatmap(heat) => {
            let view = if preview_3d {
                "三维视图"
            } else {
                "热力图"
            };
            let mut title = format!(
                "{} · {view} · {}×{} · 单位 {} · 已选 {} 格",
                sheet.name,
                heat.rows,
                heat.cols,
                unit,
                heat.selected.count()
            );
            let sampled = heat.sample_rows != heat.rows || heat.sample_cols != heat.cols;
            if sampled {
                title.push_str(&format!(
                    " · 采样 {}×{}",
                    heat.sample_rows, heat.sample_cols
                ));
            }
            if let Some(label) = invalid_label(heat.invalid_samples, sampled) {
                title.push_str(&format!(" · {label}"));
            }
            let mut bar = h_flex().gap_0().rounded(px(2.)).overflow_hidden();
            for step in 0..=4 {
                bar = bar.child(
                    div()
                        .w(px(12.))
                        .h(px(6.))
                        .bg(heat_color(step as f32 / 4.0, dark)),
                );
            }
            let legend = h_flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format_number(heat.min)),
                )
                .child(bar)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format_number(heat.max)),
                )
                .into_any_element();
            (title, legend)
        }
    };
    v_flex()
        .id(("grid-preview", sheet_index))
        .w_full()
        .h(px(PREVIEW_HEIGHT))
        .flex_none()
        .rounded(px(4.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .h(px(20.))
                .flex_none()
                .items_center()
                .gap_2()
                .px_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .id(("grid-preview-title", sheet_index))
                        .role(gpui::accesskit::Role::Label)
                        .aria_value(title.clone())
                        .child(title),
                )
                .child(legend),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .child(scene_canvas(scene, colors, preview_3d)),
        )
        .into_any_element()
}

fn unit_label(sheet: &Sheet) -> String {
    let metadata = sheet.metadata.borrow();
    if metadata.unit().is_empty() {
        "-".to_owned()
    } else {
        metadata.unit().to_owned()
    }
}

fn invalid_label(invalid: usize, sampled: bool) -> Option<String> {
    match (invalid, sampled) {
        (0, _) => None,
        (count, true) => Some(format!("采样非法 {count} 格")),
        (count, false) => Some(format!("非法 {count} 格")),
    }
}

fn build_scene(sheet: &Sheet, active: Option<Cell>, cx: &App) -> Scene {
    match preview_kind(&sheet.shape) {
        PreviewKind::Curve => build_curve(sheet, active, cx),
        PreviewKind::Heatmap => build_heatmap(sheet, active, cx),
    }
}

fn build_curve(sheet: &Sheet, active: Option<Cell>, cx: &App) -> Scene {
    let width = sheet.width;
    let values = (0..width)
        .map(|index| read_cell(sheet, index, cx))
        .collect();
    let selected = SelectedRegion::from_selection(&sheet.selection.borrow().selection);
    let active = active
        .filter(|cell| cell.row == 0 && cell.col < width)
        .map(|cell| cell.col);
    Scene::Curve(curve_scene(values, selected, active))
}

fn curve_scene(
    values: Vec<PreviewCell>,
    selected: SelectedRegion,
    active: Option<usize>,
) -> CurveScene {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut invalid = 0usize;
    for cell in &values {
        if cell.invalid {
            invalid += 1;
        }
        if let Some(value) = cell.value {
            min = min.min(value);
            max = max.max(value);
        }
    }
    let (min, max) = if min.is_finite() && max.is_finite() {
        (min, max)
    } else {
        (0.0, 0.0)
    };
    CurveScene {
        values,
        min,
        max,
        invalid,
        selected,
        active,
    }
}

fn build_heatmap(sheet: &Sheet, active: Option<Cell>, cx: &App) -> Scene {
    // 网格以最后一维为列、其余维度乘积为行；热力图沿用同一行优先布局。
    let rows = sheet.rows;
    let cols = sheet.width;
    let sample_rows = rows.clamp(1, MAX_HEATMAP_ROWS);
    let sample_cols = cols.clamp(1, MAX_HEATMAP_COLS);
    let mut samples = Vec::with_capacity(sample_rows * sample_cols);
    for sample_row in 0..sample_rows {
        let row = sample_position(rows, sample_rows, sample_row);
        for sample_col in 0..sample_cols {
            let col = sample_position(cols, sample_cols, sample_col);
            let cell = read_cell(sheet, row * cols + col, cx);
            samples.push(cell);
        }
    }
    let selected = SelectedRegion::from_selection(&sheet.selection.borrow().selection);
    let active = active.filter(|cell| cell.row < rows && cell.col < cols);
    Scene::Heatmap(heatmap_scene(
        rows,
        cols,
        sample_rows,
        sample_cols,
        samples,
        selected,
        active,
    ))
}

fn sample_position(total: usize, samples: usize, sample: usize) -> usize {
    // 非聚合降采样均匀覆盖首尾行列，避免大表末端数据永远不可见。
    if total <= 1 || samples <= 1 {
        return total.saturating_sub(1) / 2;
    }
    let last = total - 1;
    sample.min(samples - 1).saturating_mul(last) / (samples - 1)
}

fn heatmap_scene(
    rows: usize,
    cols: usize,
    sample_rows: usize,
    sample_cols: usize,
    samples: Vec<PreviewCell>,
    selected: SelectedRegion,
    active: Option<Cell>,
) -> HeatmapScene {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut invalid_samples = 0usize;
    for cell in &samples {
        if cell.invalid {
            invalid_samples += 1;
        }
        if let Some(value) = cell.value {
            min = min.min(value);
            max = max.max(value);
        }
    }
    let (min, max) = if min.is_finite() && max.is_finite() {
        (min, max)
    } else {
        (0.0, 0.0)
    };
    HeatmapScene {
        rows,
        cols,
        sample_rows,
        sample_cols,
        samples,
        min,
        max,
        invalid_samples,
        selected,
        active,
    }
}

fn read_cell(sheet: &Sheet, index: usize, cx: &App) -> PreviewCell {
    let raw = sheet.value(index, cx);
    preview_cell(&raw, &sheet.metadata.borrow())
}

fn preview_cell(raw: &str, metadata: &CalibrationMetadata) -> PreviewCell {
    match parse_cell(metadata, raw) {
        Ok(value) => PreviewCell {
            value: Some(value),
            invalid: false,
        },
        Err(_) => PreviewCell {
            value: None,
            invalid: true,
        },
    }
}

fn scene_canvas(scene: Scene, colors: PreviewColors, preview_3d: bool) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| match &scene {
            Scene::Curve(curve) => paint_curve(bounds, curve, colors, window, cx),
            Scene::Heatmap(heat) if preview_3d => paint_surface(bounds, heat, colors, window),
            Scene::Heatmap(heat) => paint_heatmap(bounds, heat, colors, window, cx),
        },
    )
    .size_full()
    .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SurfacePoint {
    x: f32,
    y: f32,
}

fn surface_point(
    row: usize,
    col: usize,
    rows: usize,
    cols: usize,
    height: f32,
    width: f32,
    canvas_height: f32,
) -> SurfacePoint {
    let row_axis = if rows <= 1 {
        0.0
    } else {
        row as f32 / (rows - 1) as f32
    };
    let col_axis = if cols <= 1 {
        0.0
    } else {
        col as f32 / (cols - 1) as f32
    };
    SurfacePoint {
        x: width * (0.5 + (col_axis - row_axis) * 0.38),
        y: canvas_height * (0.56 + (col_axis + row_axis - 1.0) * 0.20 - height * 0.36),
    }
}

fn valid_surface_edges(samples: &[PreviewCell], rows: usize, cols: usize) -> Vec<(usize, usize)> {
    let mut edges = Vec::new();
    for row in 0..rows {
        for col in 0..cols {
            let index = row * cols + col;
            if samples.get(index).is_none_or(|cell| cell.value.is_none()) {
                continue;
            }
            if col + 1 < cols
                && samples
                    .get(index + 1)
                    .is_some_and(|cell| cell.value.is_some())
            {
                edges.push((index, index + 1));
            }
            if row + 1 < rows
                && samples
                    .get(index + cols)
                    .is_some_and(|cell| cell.value.is_some())
            {
                edges.push((index, index + cols));
            }
        }
    }
    edges
}

fn paint_surface(
    bounds: Bounds<Pixels>,
    scene: &HeatmapScene,
    colors: PreviewColors,
    window: &mut Window,
) {
    let width = bounds.size.width.as_f32();
    let height = bounds.size.height.as_f32();
    let rows = scene.sample_rows.max(1);
    let cols = scene.sample_cols.max(1);
    let normalized = scene
        .samples
        .iter()
        .map(|cell| {
            cell.value
                .and_then(|value| normalize(value, scene.min, scene.max))
        })
        .collect::<Vec<_>>();

    let mut meshes: [PathBuilder; 5] = std::array::from_fn(|_| PathBuilder::stroke(px(1.0)));
    for (from, to) in valid_surface_edges(&scene.samples, rows, cols) {
        let from_row = from / cols;
        let from_col = from % cols;
        let to_row = to / cols;
        let to_col = to % cols;
        let a = surface_point(
            from_row,
            from_col,
            rows,
            cols,
            normalized[from].unwrap_or(0.5),
            width,
            height,
        );
        let b = surface_point(
            to_row,
            to_col,
            rows,
            cols,
            normalized[to].unwrap_or(0.5),
            width,
            height,
        );
        let level = ((normalized[from].unwrap_or(0.5) + normalized[to].unwrap_or(0.5)) * 2.0)
            .round() as usize;
        let mesh = &mut meshes[level.min(4)];
        mesh.move_to(point(bounds.left() + px(a.x), bounds.top() + px(a.y)));
        mesh.line_to(point(bounds.left() + px(b.x), bounds.top() + px(b.y)));
    }
    for (level, mesh) in meshes.into_iter().enumerate() {
        if let Ok(path) = mesh.build() {
            window.paint_path(path, heat_color(level as f32 / 4.0, colors.dark));
        }
    }

    for (index, value) in normalized.iter().enumerate() {
        let Some(value) = value else { continue };
        let projected = surface_point(
            index / cols,
            index % cols,
            rows,
            cols,
            *value,
            width,
            height,
        );
        paint_dot(
            window,
            point(
                bounds.left() + px(projected.x),
                bounds.top() + px(projected.y),
            ),
            heat_color(*value, colors.dark),
            2.4,
        );
    }
}

fn curve_plot(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    let left = bounds.left() + px(PLOT_LEFT);
    let right = bounds.right() - px(PLOT_RIGHT);
    let top = bounds.top() + px(PLOT_TOP);
    let bottom = bounds.bottom() - px(PLOT_BOTTOM);
    let width = if right > left { right - left } else { px(1.) };
    let height = if bottom > top { bottom - top } else { px(1.) };
    Bounds::new(point(left, top), size(width, height))
}

fn normalize(value: f64, min: f64, max: f64) -> Option<f32> {
    if !value.is_finite() || !min.is_finite() || !max.is_finite() {
        return None;
    }
    if max <= min {
        return Some(0.5);
    }
    Some(((value - min) / (max - min)).clamp(0.0, 1.0) as f32)
}

fn curve_domain(min: f64, max: f64) -> (f64, f64) {
    if max > min {
        (min, max)
    } else {
        let pad = if min == 0.0 { 1.0 } else { min.abs() * 0.1 };
        (min - pad, max + pad)
    }
}

fn curve_x(plot: Bounds<Pixels>, index: usize, len: usize) -> Pixels {
    if len <= 1 {
        return plot.left() + plot.size.width * 0.5;
    }
    let fraction = index as f32 / (len - 1) as f32;
    plot.left() + plot.size.width * fraction
}

fn curve_y(plot: Bounds<Pixels>, value: f64, domain: (f64, f64)) -> Option<Pixels> {
    let fraction = normalize(value, domain.0, domain.1)?;
    Some(plot.bottom() - plot.size.height * fraction)
}

fn curve_band(plot: Bounds<Pixels>, len: usize, start: usize, end: usize) -> (Pixels, Pixels) {
    if len <= 1 {
        return (plot.left(), plot.right());
    }
    let step = plot.size.width.as_f32() / (len - 1) as f32;
    let last = (len - 1) as f32;
    let start_fraction = (start as f32 - 0.5).clamp(0.0, last);
    let end_fraction = (end as f32 + 0.5).clamp(0.0, last);
    let left = plot.left() + px(step * start_fraction);
    let right = plot.left() + px(step * end_fraction);
    if right > left {
        (left, right)
    } else {
        (left, left + px(1.))
    }
}

fn rect_ends(rect: &CellRect) -> (Cell, Cell) {
    let first = rect.cells().next().unwrap_or(Cell::new(0, 0));
    let last = rect.cells().last().unwrap_or(first);
    (first, last)
}

fn merge_cols(mut cols: Vec<usize>) -> Vec<(usize, usize)> {
    cols.sort_unstable();
    cols.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for col in cols {
        match runs.last_mut() {
            Some((_, end)) if *end + 1 == col => *end = col,
            _ => runs.push((col, col)),
        }
    }
    runs
}

fn curve_selected_runs(region: &SelectedRegion, width: usize) -> Vec<(usize, usize)> {
    if width == 0 {
        return Vec::new();
    }
    let mut cols = Vec::new();
    match region {
        SelectedRegion::Empty => {}
        SelectedRegion::Rect(rect) => {
            let (first, last) = rect_ends(rect);
            if first.row == 0 && first.col < width {
                let end = last.col.min(width - 1);
                cols.extend(first.col..=end);
            }
        }
        SelectedRegion::Cells(cells) => {
            for cell in cells {
                if cell.row == 0 && cell.col < width {
                    cols.push(cell.col);
                }
            }
        }
    }
    merge_cols(cols)
}

fn heat_selected_runs(
    region: &SelectedRegion,
    rows: usize,
    cols: usize,
) -> Vec<(usize, usize, usize)> {
    let mut runs = Vec::new();
    if rows == 0 || cols == 0 {
        return runs;
    }
    match region {
        SelectedRegion::Empty => {}
        SelectedRegion::Rect(rect) => {
            let (first, last) = rect_ends(rect);
            let row_start = first.row.min(rows - 1);
            let row_end = last.row.min(rows - 1);
            let col_start = first.col.min(cols - 1);
            let col_end = last.col.min(cols - 1);
            for row in row_start..=row_end {
                runs.push((row, col_start, col_end));
            }
        }
        SelectedRegion::Cells(cells) => {
            let mut by_row: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
            for cell in cells {
                if cell.row < rows && cell.col < cols {
                    by_row.entry(cell.row).or_default().push(cell.col);
                }
            }
            for (row, cols) in by_row {
                for (start, end) in merge_cols(cols) {
                    runs.push((row, start, end));
                }
            }
        }
    }
    runs
}

fn heat_cell_rect(
    plot: Bounds<Pixels>,
    rows: usize,
    cols: usize,
    row: usize,
    start_col: usize,
    end_col: usize,
) -> Bounds<Pixels> {
    let rows_f = rows.max(1) as f32;
    let cols_f = cols.max(1) as f32;
    let plot_left = plot.left().as_f32();
    let plot_top = plot.top().as_f32();
    let plot_width = plot.size.width.as_f32();
    let plot_height = plot.size.height.as_f32();
    let x0 = plot_left + plot_width * (start_col as f32 / cols_f);
    let x1 = plot_left + plot_width * ((end_col + 1) as f32 / cols_f);
    let y0 = plot_top + plot_height * (row as f32 / rows_f);
    let y1 = plot_top + plot_height * ((row + 1) as f32 / rows_f);
    Bounds::new(
        point(px(x0), px(y0)),
        size(px((x1 - x0).max(1.0)), px((y1 - y0).max(1.0))),
    )
}

fn heat_color(normalized: f32, dark: bool) -> Hsla {
    let palette = if dark { HEAT_DARK } else { HEAT_LIGHT };
    let scaled = normalized.clamp(0.0, 1.0) * (palette.len() - 1) as f32;
    let lower = (scaled.floor() as usize).min(palette.len() - 2);
    let fraction = scaled - lower as f32;
    let from = rgb(palette[lower]);
    let to = rgb(palette[lower + 1]);
    Hsla::from(Rgba {
        r: from.r + (to.r - from.r) * fraction,
        g: from.g + (to.g - from.g) * fraction,
        b: from.b + (to.b - from.b) * fraction,
        a: 1.0,
    })
}

fn paint_dot(window: &mut Window, center: Point<Pixels>, color: Hsla, radius: f32) {
    let bounds = Bounds::new(
        point(center.x - px(radius), center.y - px(radius)),
        size(px(radius * 2.0), px(radius * 2.0)),
    );
    window.paint_quad(fill(bounds, color).corner_radii(px(radius)));
}

fn paint_curve(
    bounds: Bounds<Pixels>,
    scene: &CurveScene,
    colors: PreviewColors,
    window: &mut Window,
    cx: &mut App,
) {
    let plot = curve_plot(bounds);
    let len = scene.values.len();
    let runs = curve_selected_runs(&scene.selected, len);

    for (start, end) in &runs {
        let (left, right) = curve_band(plot, len, *start, *end);
        window.paint_quad(fill(
            Bounds::new(
                point(left, plot.top()),
                size((right - left).max(px(1.)), plot.size.height),
            ),
            colors.selection.alpha(0.18),
        ));
    }

    let mut grid = PathBuilder::stroke(px(1.));
    for tick in 0..=2 {
        let fraction = tick as f32 / 2.0;
        let y = plot.top() + plot.size.height * fraction;
        grid.move_to(point(plot.left(), y));
        grid.line_to(point(plot.right(), y));
        let x = plot.left() + plot.size.width * fraction;
        grid.move_to(point(x, plot.top()));
        grid.line_to(point(x, plot.bottom()));
    }
    if let Ok(path) = grid.build() {
        window.paint_path(path, colors.grid);
    }

    let mut axes = PathBuilder::stroke(px(1.));
    axes.move_to(point(plot.left(), plot.bottom()));
    axes.line_to(point(plot.right(), plot.bottom()));
    axes.move_to(point(plot.left(), plot.top()));
    axes.line_to(point(plot.left(), plot.bottom()));
    if let Ok(path) = axes.build() {
        window.paint_path(path, colors.border);
    }

    let domain = curve_domain(scene.min, scene.max);
    let mut line = PathBuilder::stroke(px(1.5));
    let mut connected = false;
    let mut valid_count = 0usize;
    let mut only_point = None;
    for (index, cell) in scene.values.iter().enumerate() {
        let Some(position) = cell
            .value
            .and_then(|value| curve_y(plot, value, domain))
            .map(|y| point(curve_x(plot, index, len), y))
        else {
            connected = false;
            continue;
        };
        if connected {
            line.line_to(position);
        } else {
            line.move_to(position);
            connected = true;
        }
        valid_count += 1;
        only_point = Some(position);
    }
    if valid_count >= 2 {
        if let Ok(path) = line.build() {
            window.with_content_mask(Some(ContentMask { bounds: plot }), |window| {
                window.paint_path(path, colors.curve);
            });
        }
    } else if let Some(center) = only_point {
        paint_dot(window, center, colors.curve, 2.5);
    }

    let selected_cols = runs
        .iter()
        .map(|(start, end)| end - start + 1)
        .sum::<usize>();
    if selected_cols <= MAX_SELECTED_POINTS {
        for (start, end) in &runs {
            for col in *start..=*end {
                if let Some(cell) = scene.values.get(col)
                    && let Some(value) = cell.value
                    && let Some(y) = curve_y(plot, value, domain)
                {
                    paint_dot(
                        window,
                        point(curve_x(plot, col, len), y),
                        colors.selection_border,
                        2.4,
                    );
                }
            }
        }
    }

    let mut outlines = PathBuilder::stroke(px(1.));
    for (start, end) in &runs {
        let (left, right) = curve_band(plot, len, *start, *end);
        outlines.move_to(point(left, plot.top()));
        outlines.line_to(point(left, plot.bottom()));
        outlines.move_to(point(right, plot.top()));
        outlines.line_to(point(right, plot.bottom()));
    }
    if let Ok(path) = outlines.build() {
        window.with_content_mask(Some(ContentMask { bounds: plot }), |window| {
            window.paint_path(path, colors.selection_border);
        });
    }

    if let Some(col) = scene.active
        && let Some(cell) = scene.values.get(col)
        && let Some(value) = cell.value
        && let Some(y) = curve_y(plot, value, domain)
    {
        paint_dot(
            window,
            point(curve_x(plot, col, len), y),
            colors.active,
            3.4,
        );
    }

    let mut labels = Vec::new();
    let middle = (domain.0 + domain.1) / 2.0;
    for (fraction, value) in [(0.0_f32, domain.1), (0.5, middle), (1.0, domain.0)] {
        let y = PLOT_TOP + plot.size.height.as_f32() * fraction - 5.0;
        labels.push(
            PlotText::new(
                format_number(value),
                point(px(PLOT_LEFT - 4.0), px(y)),
                colors.muted,
            )
            .font_size(px(9.0))
            .align(TextAlign::Right),
        );
    }
    let bottom = bounds.size.height.as_f32() - PLOT_BOTTOM;
    for (fraction, label, align) in [
        (0.0_f32, 1usize, TextAlign::Left),
        (0.5, len.div_ceil(2).max(1), TextAlign::Center),
        (1.0, len.max(1), TextAlign::Right),
    ] {
        let x = PLOT_LEFT + plot.size.width.as_f32() * fraction;
        labels.push(
            PlotText::new(
                format!("列 {label}"),
                point(px(x), px(bottom + 3.0)),
                colors.muted,
            )
            .font_size(px(9.0))
            .align(align),
        );
    }
    if valid_count == 0 {
        labels.push(
            PlotText::new(
                "暂无可绘制的有限数值",
                point(px(PLOT_LEFT + 8.0), px(PLOT_TOP + 8.0)),
                colors.muted,
            )
            .font_size(px(9.0)),
        );
    }
    PlotLabel::new(labels).paint(&bounds, window, cx);
}

fn paint_heatmap(
    bounds: Bounds<Pixels>,
    scene: &HeatmapScene,
    colors: PreviewColors,
    window: &mut Window,
    cx: &mut App,
) {
    let inset_width = bounds.size.width - px(4.);
    let inset_height = bounds.size.height - px(4.);
    let plot = Bounds::new(
        point(bounds.left() + px(2.), bounds.top() + px(2.)),
        size(
            if inset_width > px(1.) {
                inset_width
            } else {
                px(1.)
            },
            if inset_height > px(1.) {
                inset_height
            } else {
                px(1.)
            },
        ),
    );
    let rows = scene.rows.max(1);
    let cols = scene.cols.max(1);
    let sample_rows = scene.sample_rows.max(1);
    let sample_cols = scene.sample_cols.max(1);
    let cell_width = plot.size.width.as_f32() / sample_cols as f32;
    let cell_height = plot.size.height.as_f32() / sample_rows as f32;
    let gap = if sample_rows >= 2 && sample_cols >= 2 && cell_width >= 5.0 && cell_height >= 5.0 {
        1.0
    } else {
        0.0
    };
    let mut has_value = false;
    for sample_row in 0..sample_rows {
        for sample_col in 0..sample_cols {
            let cell = scene
                .samples
                .get(sample_row * sample_cols + sample_col)
                .copied()
                .unwrap_or(PreviewCell {
                    value: None,
                    invalid: false,
                });
            let color = match cell.value {
                Some(value) => {
                    has_value = true;
                    normalize(value, scene.min, scene.max)
                        .map(|normalized| heat_color(normalized, colors.dark))
                        .unwrap_or(colors.missing)
                }
                None => colors.missing,
            };
            let x = plot.left() + px(cell_width * sample_col as f32);
            let y = plot.top() + px(cell_height * sample_row as f32);
            window.paint_quad(fill(
                Bounds::new(
                    point(x, y),
                    size(
                        px((cell_width - gap).max(1.0)),
                        px((cell_height - gap).max(1.0)),
                    ),
                ),
                color,
            ));
        }
    }
    window.paint_quad(outline(plot, colors.border, BorderStyle::Solid));

    for (row, start, end) in heat_selected_runs(&scene.selected, rows, cols) {
        let rect = heat_cell_rect(plot, rows, cols, row, start, end);
        window.paint_quad(quad(
            rect,
            px(0.),
            colors.selection.alpha(0.2),
            Edges::all(px(1.5)),
            colors.selection_border,
            BorderStyle::Solid,
        ));
    }
    if let Some(cell) = scene.active {
        let rect = heat_cell_rect(plot, rows, cols, cell.row, cell.col, cell.col);
        window.paint_quad(quad(
            rect,
            px(0.),
            colors.active.alpha(0.0),
            Edges::all(px(2.0)),
            colors.active,
            BorderStyle::Solid,
        ));
    }
    if !has_value {
        PlotLabel::new(vec![
            PlotText::new("暂无可绘制的有限数值", point(px(8.), px(8.)), colors.muted)
                .font_size(px(9.0)),
        ])
        .paint(&bounds, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PreviewCell, PreviewKind, SelectedRegion, curve_band, curve_domain, curve_scene,
        curve_selected_runs, heat_cell_rect, heat_color, heat_selected_runs, heatmap_scene,
        invalid_label, merge_cols, normalize, preview_cell, preview_kind, sample_position,
        surface_point, valid_surface_edges,
    };
    use gpui::{Bounds, point, px, size};
    use openape_desktop_source::editor::CalibrationMetadata;
    use openape_workbench::selection::{Cell, Selection};

    fn select(a: (usize, usize), b: (usize, usize), rows: usize, cols: usize) -> Selection {
        let mut selection = Selection::new(rows, cols);
        assert!(selection.begin(Cell::new(a.0, a.1), false, false));
        assert!(selection.drag_to(Cell::new(b.0, b.1)));
        selection.finish();
        selection
    }

    #[test]
    fn preview_kind_uses_shape_dimensions() {
        assert_eq!(preview_kind(&[]), PreviewKind::Curve);
        assert_eq!(preview_kind(&[16]), PreviewKind::Curve);
        assert_eq!(preview_kind(&[2, 3]), PreviewKind::Heatmap);
        assert_eq!(preview_kind(&[2, 3, 4]), PreviewKind::Heatmap);
    }

    #[test]
    fn preview_cells_reject_invalid_range_and_non_finite_values() {
        let ranged = CalibrationMetadata::new(false, None, Some(-1.0), Some(10.0));
        assert_eq!(
            preview_cell(" 5 ", &ranged),
            PreviewCell {
                value: Some(5.0),
                invalid: false
            }
        );
        assert_eq!(
            preview_cell("11", &ranged),
            PreviewCell {
                value: None,
                invalid: true
            }
        );
        assert_eq!(
            preview_cell("NaN", &ranged),
            PreviewCell {
                value: None,
                invalid: true
            }
        );

        let ascii = CalibrationMetadata::new(true, None, Some(0.0), Some(255.0));
        assert_eq!(preview_cell("65", &ascii).value, Some(65.0));
        assert_eq!(
            preview_cell("1", &ascii),
            PreviewCell {
                value: None,
                invalid: true
            }
        );
    }

    #[test]
    fn curve_scene_uses_only_valid_values_for_domain_and_counts() {
        let scene = curve_scene(
            vec![
                PreviewCell {
                    value: Some(2.0),
                    invalid: false,
                },
                PreviewCell {
                    value: None,
                    invalid: true,
                },
                PreviewCell {
                    value: Some(-4.0),
                    invalid: false,
                },
                PreviewCell {
                    value: Some(1.0),
                    invalid: false,
                },
            ],
            SelectedRegion::Empty,
            Some(2),
        );
        assert_eq!(scene.min, -4.0);
        assert_eq!(scene.max, 2.0);
        assert_eq!(scene.invalid, 1);
        assert_eq!(scene.values.len(), 4);
        assert_eq!(scene.active, Some(2));
    }

    #[test]
    fn heatmap_scene_tracks_sampled_invalids_and_domain() {
        let scene = heatmap_scene(
            8,
            6,
            2,
            2,
            vec![
                PreviewCell {
                    value: Some(1.0),
                    invalid: false,
                },
                PreviewCell {
                    value: None,
                    invalid: true,
                },
                PreviewCell {
                    value: Some(5.0),
                    invalid: false,
                },
                PreviewCell {
                    value: None,
                    invalid: true,
                },
            ],
            SelectedRegion::Empty,
            Some(Cell::new(7, 5)),
        );
        assert_eq!(scene.rows, 8);
        assert_eq!(scene.cols, 6);
        assert_eq!(scene.sample_rows, 2);
        assert_eq!(scene.sample_cols, 2);
        assert_eq!(scene.min, 1.0);
        assert_eq!(scene.max, 5.0);
        assert_eq!(scene.invalid_samples, 2);
        assert_eq!(scene.active, Some(Cell::new(7, 5)));
    }

    #[test]
    fn heatmap_sampling_includes_first_and_last_indices() {
        assert_eq!(
            [0, 1, 2].map(|sample| sample_position(5, 3, sample)),
            [0, 2, 4]
        );
        assert_eq!(sample_position(100, 64, 63), 99);
        assert_eq!(sample_position(1, 1, 0), 0);
    }

    #[test]
    fn projected_surface_uses_height_and_skips_edges_touching_missing_values() {
        let low = surface_point(0, 0, 2, 2, 0.0, 100.0, 100.0);
        let high = surface_point(0, 0, 2, 2, 1.0, 100.0, 100.0);
        assert!(high.y < low.y);

        let samples = [
            PreviewCell {
                value: Some(1.0),
                invalid: false,
            },
            PreviewCell {
                value: None,
                invalid: true,
            },
            PreviewCell {
                value: Some(3.0),
                invalid: false,
            },
            PreviewCell {
                value: Some(4.0),
                invalid: false,
            },
        ];
        assert_eq!(valid_surface_edges(&samples, 2, 2), vec![(0, 2), (2, 3)]);
    }

    #[test]
    fn invalid_labels_distinguish_downsampled_counts() {
        assert_eq!(invalid_label(0, true), None);
        assert_eq!(invalid_label(3, false), Some("非法 3 格".to_owned()));
        assert_eq!(invalid_label(3, true), Some("采样非法 3 格".to_owned()));
    }

    #[test]
    fn selected_region_folds_rectangles_and_keeps_sparse_cells() {
        let rect = select((2, 2), (1, 1), 3, 4);
        let region = SelectedRegion::from_selection(&rect);
        assert!(matches!(region, SelectedRegion::Rect(_)));
        assert_eq!(region.count(), 4);

        let mut sparse = Selection::new(3, 4);
        assert!(sparse.begin(Cell::new(0, 0), false, false));
        sparse.finish();
        assert!(sparse.begin(Cell::new(2, 3), true, false));
        sparse.finish();
        let region = SelectedRegion::from_selection(&sparse);
        assert!(matches!(region, SelectedRegion::Cells(_)));
        assert_eq!(region.count(), 2);

        let empty = Selection::new(3, 4);
        assert_eq!(
            SelectedRegion::from_selection(&empty),
            SelectedRegion::Empty
        );
    }

    #[test]
    fn selection_runs_merge_reverse_and_sparse_columns() {
        assert_eq!(merge_cols(vec![3, 1, 2, 2, 5]), vec![(1, 3), (5, 5)]);

        let reverse = SelectedRegion::from_selection(&select((0, 4), (0, 2), 1, 6));
        assert_eq!(curve_selected_runs(&reverse, 6), vec![(2, 4)]);

        let map = SelectedRegion::from_selection(&select((2, 3), (1, 1), 3, 4));
        assert_eq!(heat_selected_runs(&map, 3, 4), vec![(1, 1, 3), (2, 1, 3)]);

        let mut sparse = Selection::new(2, 5);
        assert!(sparse.begin(Cell::new(0, 0), false, false));
        sparse.finish();
        assert!(sparse.begin(Cell::new(0, 2), true, false));
        sparse.finish();
        let region = SelectedRegion::from_selection(&sparse);
        assert_eq!(
            heat_selected_runs(&region, 2, 5),
            vec![(0, 0, 0), (0, 2, 2)]
        );
    }

    #[test]
    fn curve_band_and_heat_rect_stay_inside_plot() {
        let plot = Bounds::new(point(px(10.), px(20.)), size(px(100.), px(80.)));
        let (left, right) = curve_band(plot, 5, 0, 0);
        assert_eq!(left, px(10.));
        assert_eq!(right, px(22.5));
        let (left, right) = curve_band(plot, 5, 4, 4);
        assert_eq!(right, px(110.));
        assert!(left >= px(10.) && left < right);
        assert_eq!(curve_band(plot, 1, 0, 0), (px(10.), px(110.)));

        let cell = heat_cell_rect(plot, 2, 4, 1, 1, 2);
        assert_eq!(cell.left(), px(35.));
        assert_eq!(cell.right(), px(85.));
        assert_eq!(cell.top(), px(60.));
        assert_eq!(cell.bottom(), px(100.));
    }

    #[test]
    fn normalization_domain_and_heat_palette_are_bounded() {
        assert_eq!(normalize(5.0, 0.0, 10.0), Some(0.5));
        assert_eq!(normalize(20.0, 0.0, 10.0), Some(1.0));
        assert_eq!(normalize(5.0, 5.0, 5.0), Some(0.5));
        assert_eq!(normalize(f64::NAN, 0.0, 1.0), None);

        assert_eq!(curve_domain(0.0, 10.0), (0.0, 10.0));
        let (min, max) = curve_domain(5.0, 5.0);
        assert!(min < 5.0 && max > 5.0);
        let (min, max) = curve_domain(0.0, 0.0);
        assert_eq!((min, max), (-1.0, 1.0));

        assert_eq!(heat_color(-1.0, true), heat_color(0.0, true));
        assert_eq!(heat_color(2.0, false), heat_color(1.0, false));
        assert_ne!(heat_color(0.0, true), heat_color(1.0, true));
    }
}
