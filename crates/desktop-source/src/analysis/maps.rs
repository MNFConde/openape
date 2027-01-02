//! Map 网格、等高线、三维投影和标定差异。
use super::{AnalysisError, Result};

#[cfg(test)]
mod extreme_values;

/// 二维标定或测量网格：`values[y][x]`，缺失格为 `None`。
#[derive(Debug, Clone, PartialEq)]
pub struct Heatmap {
    /// 网格标识。
    pub id: String,
    /// 单元格数值单位。
    pub unit: String,
    /// X 轴单位。
    pub x_unit: String,
    /// Y 轴单位。
    pub y_unit: String,
    /// 严格递增的 X 轴点。
    pub x_axis: Vec<f64>,
    /// 严格递增的 Y 轴点。
    pub y_axis: Vec<f64>,
    /// 行对应 Y、列对应 X 的网格值。
    pub values: Vec<Vec<Option<f64>>>,
}

impl Heatmap {
    /// 构造并校验网格。
    pub fn new(
        id: impl Into<String>,
        unit: impl Into<String>,
        x_unit: impl Into<String>,
        y_unit: impl Into<String>,
        x_axis: Vec<f64>,
        y_axis: Vec<f64>,
        values: Vec<Vec<Option<f64>>>,
    ) -> Result<Self> {
        let map = Self {
            id: id.into(),
            unit: unit.into(),
            x_unit: x_unit.into(),
            y_unit: y_unit.into(),
            x_axis,
            y_axis,
            values,
        };
        map.validate()?;
        Ok(map)
    }

    /// 校验坐标轴、维度与网格值。
    pub fn validate(&self) -> Result<()> {
        if self.x_axis.is_empty() || self.y_axis.is_empty() {
            return Err(AnalysisError::Invalid("坐标轴为空"));
        }
        if self
            .x_axis
            .iter()
            .chain(self.y_axis.iter())
            .any(|value| !value.is_finite())
        {
            return Err(AnalysisError::NonFinite);
        }
        if self.x_axis.windows(2).any(|pair| pair[0] >= pair[1])
            || self.y_axis.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(AnalysisError::Invalid("坐标轴必须严格递增"));
        }
        if self.values.len() != self.y_axis.len() {
            return Err(AnalysisError::Invalid("网格行数与 Y 轴长度不一致"));
        }
        for row in &self.values {
            if row.len() != self.x_axis.len() {
                return Err(AnalysisError::Invalid("网格列数与 X 轴长度不一致"));
            }
            if row.iter().flatten().any(|value| !value.is_finite()) {
                return Err(AnalysisError::NonFinite);
            }
        }
        Ok(())
    }

    /// 网格值统计；无有效值时返回 `None`。
    pub fn stats(&self) -> Option<GridStats> {
        let total = self.x_axis.len() * self.y_axis.len();
        let mut valid = 0usize;
        let mut scale = 0.0f64;
        let mut normalized_sum = 0.0f64;
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        for value in self.values.iter().flatten().flatten().copied() {
            if !value.is_finite() {
                continue;
            }
            valid += 1;
            // Recompute the normalized sum when a larger magnitude arrives;
            // this keeps the accumulator bounded without losing prior cells.
            if value.abs() > scale {
                if scale > 0.0 {
                    normalized_sum *= scale / value.abs();
                }
                scale = value.abs();
            }
            if scale > 0.0 {
                normalized_sum += value / scale;
            }
            min = min.min(value);
            max = max.max(value);
        }
        if valid == 0 || total == 0 {
            return None;
        }
        Some(GridStats {
            total,
            valid,
            missing: total - valid,
            coverage: valid as f64 / total as f64,
            min,
            max,
            mean: (normalized_sum / valid as f64) * scale,
        })
    }

    /// 有效格 / 总格数。
    pub fn coverage(&self) -> f64 {
        let total = self.x_axis.len() * self.y_axis.len();
        if total == 0 {
            return 0.0;
        }
        let valid = self
            .values
            .iter()
            .flatten()
            .filter(|cell| cell.is_some())
            .count();
        valid as f64 / total as f64
    }
}

/// 二维网格统计与覆盖率。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridStats {
    /// 总格数。
    pub total: usize,
    /// 有效格数。
    pub valid: usize,
    /// 缺测格数。
    pub missing: usize,
    /// 有效格 / 总格数。
    pub coverage: f64,
    /// 最小值。
    pub min: f64,
    /// 最大值。
    pub max: f64,
    /// 平均值。
    pub mean: f64,
}

/// 等高线线段，坐标在 Map 的原始 X/Y 轴空间。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContourSegment {
    /// 等高线层级值。
    pub level: f64,
    /// 线段起点 `(x, y)`。
    pub from: (f64, f64),
    /// 线段终点 `(x, y)`。
    pub to: (f64, f64),
}

/// 等高线结果与缺测单元统计。
#[derive(Debug, Clone, PartialEq)]
pub struct Contours {
    /// X 轴单位。
    pub x_unit: String,
    /// Y 轴单位。
    pub y_unit: String,
    /// 数值单位。
    pub value_unit: String,
    /// 请求的层级，保持输入顺序。
    pub levels: Vec<f64>,
    /// 等高线线段。
    pub segments: Vec<ContourSegment>,
    /// 四角任一缺测而跳过的网格单元数。
    pub missing_cells: usize,
}

/// 用行进方格法计算等高线线段；缺测单元跳过并计数。
pub fn contours(map: &Heatmap, levels: &[f64]) -> Result<Contours> {
    map.validate()?;
    if levels.is_empty() {
        return Err(AnalysisError::Invalid("等高线层级为空"));
    }
    if levels.iter().any(|level| !level.is_finite()) {
        return Err(AnalysisError::NonFinite);
    }
    let mut segments = Vec::new();
    let mut missing_cells = 0usize;
    for (row, values_row) in map
        .values
        .iter()
        .enumerate()
        .take(map.y_axis.len().saturating_sub(1))
    {
        let next_row = &map.values[row + 1];
        let y0 = map.y_axis[row];
        let y1 = map.y_axis[row + 1];
        for (col, &v00) in values_row
            .iter()
            .enumerate()
            .take(map.x_axis.len().saturating_sub(1))
        {
            let (Some(v00), Some(v10), Some(v01), Some(v11)) =
                (v00, values_row[col + 1], next_row[col], next_row[col + 1])
            else {
                missing_cells += 1;
                continue;
            };
            let x0 = map.x_axis[col];
            let x1 = map.x_axis[col + 1];
            for &level in levels {
                emit_cell_segments(&mut segments, level, [v00, v10, v11, v01], x0, x1, y0, y1);
            }
        }
    }
    Ok(Contours {
        x_unit: map.x_unit.clone(),
        y_unit: map.y_unit.clone(),
        value_unit: map.unit.clone(),
        levels: levels.to_vec(),
        segments,
        missing_cells,
    })
}

/// 三维投影后的网格点，屏幕坐标归一化到 `[0, 1]`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectedPoint {
    /// 网格行（Y 轴索引）。
    pub row: usize,
    /// 网格列（X 轴索引）。
    pub col: usize,
    /// 归一化屏幕横坐标 `[0, 1]`，向右增大。
    pub x: f64,
    /// 归一化屏幕纵坐标 `[0, 1]`，向上增大。
    pub y: f64,
    /// 深度，值越大越远。
    pub depth: f64,
    /// 原始数值。
    pub value: f64,
}

/// Map 的三维曲面投影结果。
#[derive(Debug, Clone, PartialEq)]
pub struct Projection3d {
    /// 方位角（度）。
    pub azimuth_deg: f64,
    /// 俯仰角（度）。
    pub elevation_deg: f64,
    /// 有效网格点。
    pub points: Vec<ProjectedPoint>,
    /// 有效四角单元，按深度从远到近排序，索引指向 `points`。
    pub faces: Vec<[usize; 4]>,
    /// 有效值最小值。
    pub min_value: f64,
    /// 有效值最大值。
    pub max_value: f64,
    /// 至少一角缺测的单元数。
    pub missing_cells: usize,
}

/// 将 Map 投影为三维曲面；角度为有限值且至少一个有效网格点。
pub fn project_map(map: &Heatmap, azimuth_deg: f64, elevation_deg: f64) -> Result<Projection3d> {
    map.validate()?;
    if !azimuth_deg.is_finite() || !elevation_deg.is_finite() {
        return Err(AnalysisError::NonFinite);
    }
    let mut min_value = f64::INFINITY;
    let mut max_value = f64::NEG_INFINITY;
    for value in map.values.iter().flatten().flatten().copied() {
        min_value = min_value.min(value);
        max_value = max_value.max(value);
    }
    if !min_value.is_finite() || !max_value.is_finite() {
        return Err(AnalysisError::Empty);
    }
    let view = View::new(azimuth_deg, elevation_deg);
    let mut min_sx = f64::INFINITY;
    let mut max_sx = f64::NEG_INFINITY;
    let mut min_sy = f64::INFINITY;
    let mut max_sy = f64::NEG_INFINITY;
    for nx in [-1.0, 1.0] {
        for ny in [-1.0, 1.0] {
            for nz in [-1.0, 1.0] {
                let (sx, sy, _) = view.project(nx, ny, nz);
                min_sx = min_sx.min(sx);
                max_sx = max_sx.max(sx);
                min_sy = min_sy.min(sy);
                max_sy = max_sy.max(sy);
            }
        }
    }
    let x_min = map.x_axis[0];
    let x_max = map.x_axis[map.x_axis.len() - 1];
    let y_min = map.y_axis[0];
    let y_max = map.y_axis[map.y_axis.len() - 1];
    let mut index_grid = vec![vec![None; map.x_axis.len()]; map.y_axis.len()];
    let mut points = Vec::new();
    for (row, values) in map.values.iter().enumerate() {
        let ny = normalize_axis(map.y_axis[row], y_min, y_max);
        for (col, value) in values.iter().enumerate() {
            let Some(value) = value else {
                continue;
            };
            let nx = normalize_axis(map.x_axis[col], x_min, x_max);
            let nz = normalize_axis(*value, min_value, max_value);
            let (sx, sy, depth) = view.project(nx, ny, nz);
            let index = points.len();
            index_grid[row][col] = Some(index);
            points.push(ProjectedPoint {
                row,
                col,
                x: super::fraction(sx, min_sx, max_sx),
                y: super::fraction(sy, min_sy, max_sy),
                depth,
                value: *value,
            });
        }
    }
    let mut faces = Vec::new();
    let mut missing_cells = 0usize;
    for rows_pair in index_grid.windows(2) {
        for (top, bottom) in rows_pair[0].windows(2).zip(rows_pair[1].windows(2)) {
            match (top[0], top[1], bottom[1], bottom[0]) {
                (Some(a), Some(b), Some(c), Some(d)) => faces.push([a, b, c, d]),
                _ => missing_cells += 1,
            }
        }
    }
    faces.sort_by(|left, right| {
        let left_depth = left.iter().map(|&index| points[index].depth).sum::<f64>() / 4.0;
        let right_depth = right.iter().map(|&index| points[index].depth).sum::<f64>() / 4.0;
        right_depth.total_cmp(&left_depth)
    });
    Ok(Projection3d {
        azimuth_deg,
        elevation_deg,
        points,
        faces,
        min_value,
        max_value,
        missing_cells,
    })
}

/// 标定前后 Map 对比结果，`delta = after - before`。
#[derive(Debug, Clone, PartialEq)]
pub struct Comparison {
    /// 前值标识。
    pub before_id: String,
    /// 后值标识。
    pub after_id: String,
    /// 数值单位；前后单位不一致时拒绝比较。
    pub unit: String,
    /// X 轴单位。
    pub x_unit: String,
    /// Y 轴单位。
    pub y_unit: String,
    /// 共同的 X 轴。
    pub x_axis: Vec<f64>,
    /// 共同的 Y 轴。
    pub y_axis: Vec<f64>,
    /// 前值网格 `[y][x]`。
    pub before: Vec<Vec<Option<f64>>>,
    /// 后值网格 `[y][x]`。
    pub after: Vec<Vec<Option<f64>>>,
    /// 差值网格 `[y][x]`；任一侧缺测时为 `None`。
    pub delta: Vec<Vec<Option<f64>>>,
    /// 判定为变化的最小绝对差值。
    pub tolerance: f64,
    /// 两侧均有效并参与对比的格数。
    pub compared: usize,
    /// 至少一侧缺测的格数。
    pub missing: usize,
    /// 两侧均有效格中 `|delta| > tolerance` 的数量。
    pub changed: usize,
    /// 最大绝对差值。
    pub max_abs_delta: f64,
    /// 有效格的有符号平均差值。
    pub mean_delta: f64,
}

impl Comparison {
    /// 网格总格数。
    pub fn cells(&self) -> usize {
        self.before.iter().map(Vec::len).sum()
    }

    /// 两侧均有效格 / 总格数。
    pub fn coverage(&self) -> f64 {
        let cells = self.cells();
        if cells == 0 {
            0.0
        } else {
            self.compared as f64 / cells as f64
        }
    }
}

/// 对比前后两个 Map。坐标轴、轴单位与数值单位必须一致，`tolerance >= 0`。
pub fn compare_maps(before: &Heatmap, after: &Heatmap, tolerance: f64) -> Result<Comparison> {
    before.validate()?;
    after.validate()?;
    if !tolerance.is_finite() {
        return Err(AnalysisError::NonFinite);
    }
    if tolerance < 0.0 {
        return Err(AnalysisError::Invalid("对比容差不能为负"));
    }
    if before.x_axis != after.x_axis || before.y_axis != after.y_axis {
        return Err(AnalysisError::Invalid("标定前后坐标轴不一致"));
    }
    if before.unit != after.unit || before.x_unit != after.x_unit || before.y_unit != after.y_unit {
        return Err(AnalysisError::Invalid("标定前后单位不一致"));
    }
    let mut delta = Vec::with_capacity(before.values.len());
    let mut compared = 0usize;
    let mut missing = 0usize;
    let mut changed = 0usize;
    let mut max_abs_delta = 0.0f64;
    let mut sum_delta = 0.0f64;
    for (before_row, after_row) in before.values.iter().zip(&after.values) {
        let mut delta_row = Vec::with_capacity(before_row.len());
        for (&old, &new) in before_row.iter().zip(after_row) {
            match (old, new) {
                (Some(old), Some(new)) => {
                    let value = new - old;
                    if !value.is_finite() {
                        return Err(AnalysisError::NonFinite);
                    }
                    compared += 1;
                    sum_delta += value;
                    max_abs_delta = max_abs_delta.max(value.abs());
                    if value.abs() > tolerance {
                        changed += 1;
                    }
                    delta_row.push(Some(value));
                }
                _ => {
                    missing += 1;
                    delta_row.push(None);
                }
            }
        }
        delta.push(delta_row);
    }
    let mean_delta = if compared == 0 {
        0.0
    } else if sum_delta.is_finite() {
        sum_delta / compared as f64
    } else {
        // 仅在累加溢出时重算，保留常规输入的舍入次序。
        let scaled = delta
            .iter()
            .flatten()
            .flatten()
            .map(|v| v / max_abs_delta)
            .sum::<f64>();
        (scaled / compared as f64).clamp(-1., 1.) * max_abs_delta
    };
    Ok(Comparison {
        before_id: before.id.clone(),
        after_id: after.id.clone(),
        unit: before.unit.clone(),
        x_unit: before.x_unit.clone(),
        y_unit: before.y_unit.clone(),
        x_axis: before.x_axis.clone(),
        y_axis: before.y_axis.clone(),
        before: before.values.clone(),
        after: after.values.clone(),
        delta,
        tolerance,
        compared,
        missing,
        changed,
        max_abs_delta,
        mean_delta,
    })
}

pub(crate) fn validate_comparison(comparison: &Comparison) -> Result<()> {
    if comparison.x_axis.is_empty() || comparison.y_axis.is_empty() {
        return Err(AnalysisError::Invalid("对比坐标轴为空"));
    }
    if comparison
        .x_axis
        .iter()
        .chain(comparison.y_axis.iter())
        .any(|value| !value.is_finite())
    {
        return Err(AnalysisError::NonFinite);
    }
    if comparison.x_axis.windows(2).any(|pair| pair[0] >= pair[1])
        || comparison.y_axis.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(AnalysisError::Invalid("对比坐标轴必须严格递增"));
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
        return Err(AnalysisError::Invalid("对比网格维度与坐标轴不一致"));
    }
    Ok(())
}

fn normalize_axis(value: f64, min: f64, max: f64) -> f64 {
    super::fraction(value, min, max) * 2.0 - 1.0
}

#[derive(Clone, Copy)]
pub(super) struct View {
    sin_az: f64,
    cos_az: f64,
    sin_el: f64,
    cos_el: f64,
}

impl View {
    pub(super) fn new(azimuth_deg: f64, elevation_deg: f64) -> Self {
        let azimuth = azimuth_deg.to_radians();
        let elevation = elevation_deg.to_radians();
        Self {
            sin_az: azimuth.sin(),
            cos_az: azimuth.cos(),
            sin_el: elevation.sin(),
            cos_el: elevation.cos(),
        }
    }

    pub(super) fn project(&self, nx: f64, ny: f64, nz: f64) -> (f64, f64, f64) {
        let rx = nx * self.cos_az - ny * self.sin_az;
        let ry = nx * self.sin_az + ny * self.cos_az;
        let screen_x = rx;
        let screen_y = ry * self.sin_el + nz * self.cos_el;
        let depth = ry * self.cos_el - nz * self.sin_el;
        (screen_x, screen_y, depth)
    }
}

fn emit_cell_segments(
    segments: &mut Vec<ContourSegment>,
    level: f64,
    values: [f64; 4],
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
) {
    let edges = [
        (0, 1, (x0, y0), (x1, y0)),
        (1, 2, (x1, y0), (x1, y1)),
        (2, 3, (x1, y1), (x0, y1)),
        (3, 0, (x0, y1), (x0, y0)),
    ];
    let mut hits: Vec<(f64, f64)> = Vec::with_capacity(4);
    for (a_index, b_index, (ax, ay), (bx, by)) in edges {
        let a = values[a_index];
        let b = values[b_index];
        if (a < level) == (b < level) {
            continue;
        }
        let t = if (b - a).is_finite() {
            (level - a) / (b - a)
        } else {
            (level * 0.5 - a * 0.5) / (b * 0.5 - a * 0.5)
        };
        let interpolate = |start: f64, end: f64| {
            let span = end - start;
            if span.is_finite() {
                start + span * t
            } else {
                start * (1. - t) + end * t
            }
        };
        hits.push((interpolate(ax, bx), interpolate(ay, by)));
    }
    match hits.as_slice() {
        [a, b] => segments.push(ContourSegment {
            level,
            from: *a,
            to: *b,
        }),
        [p0, p1, p2, p3] => {
            let sum = values.iter().sum::<f64>();
            let center = if sum.is_finite() {
                sum / 4.
            } else {
                values.iter().map(|v| v / 4.).sum()
            };
            let c0_low = values[0] < level;
            let pair_around_c1_c3 = if center < level { c0_low } else { !c0_low };
            if pair_around_c1_c3 {
                segments.push(ContourSegment {
                    level,
                    from: *p0,
                    to: *p1,
                });
                segments.push(ContourSegment {
                    level,
                    from: *p2,
                    to: *p3,
                });
            } else {
                segments.push(ContourSegment {
                    level,
                    from: *p3,
                    to: *p0,
                });
                segments.push(ContourSegment {
                    level,
                    from: *p1,
                    to: *p2,
                });
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod geometry_tests;
