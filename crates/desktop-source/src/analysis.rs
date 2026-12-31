//! 离线分析与 SVG 出图：纯计算，直接复用录制回放数据，不引入额外依赖。
//!
//! 时间戳沿用回放的微秒单位；缺失用 `None`、非有限值或配对缺测计数显式表达，
//! 不插值编造。SVG 输出确定且不含运行时时间戳，便于模板化与固定样例核对。

use crate::recording::Playback;
use std::fmt::Write as _;
use std::io;
use std::path::Path;

/// 离线分析错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalysisError {
    /// 没有可用于计算的样本或网格值。
    Empty,
    /// 参数不合法。
    Invalid(&'static str),
    /// 输入包含 NaN 或无穷。
    NonFinite,
}

impl std::fmt::Display for AnalysisError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("没有有效样本"),
            Self::Invalid(reason) => f.write_str(reason),
            Self::NonFinite => f.write_str("输入包含非有限数值"),
        }
    }
}

impl std::error::Error for AnalysisError {}

/// 分析函数统一结果类型。
pub type Result<T> = std::result::Result<T, AnalysisError>;

/// 回放通道或离线分析序列，时间沿用回放的微秒时间戳。
#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    /// 稳定通道标识，如 `xcp:rpm`、`can:00000100:Speed`。
    pub id: String,
    /// 物理单位；空字符串表示未声明。
    pub unit: String,
    /// 微秒时间戳与物理值。
    pub points: Vec<(u64, f64)>,
}

impl Series {
    /// 构造序列；非有限值在统计中计入缺测。
    pub fn new(id: impl Into<String>, unit: impl Into<String>, points: Vec<(u64, f64)>) -> Self {
        Self {
            id: id.into(),
            unit: unit.into(),
            points,
        }
    }

    /// 从实际回放通道构造，保留时间戳、通道 ID 与单位。
    pub fn from_playback(playback: &Playback) -> Self {
        Self {
            id: playback.id.clone(),
            unit: playback.unit.clone(),
            points: playback.points.clone(),
        }
    }

    /// 值统计；非有限值为缺测，无有效值时返回 `None`。标准差为总体标准差。
    pub fn stats(&self) -> Option<Stats> {
        let mut values = Vec::with_capacity(self.points.len());
        let mut missing = 0usize;
        for &(_, value) in &self.points {
            if value.is_finite() {
                values.push(value);
            } else {
                missing += 1;
            }
        }
        if values.is_empty() {
            return None;
        }
        let count = values.len();
        // Normalize before summing so finite values near f64::MAX do not
        // overflow merely because several samples share the same magnitude.
        let scale = values.iter().map(|value| value.abs()).fold(0.0, f64::max);
        let mean_scaled = if scale == 0.0 {
            0.0
        } else {
            values.iter().map(|value| value / scale).sum::<f64>() / count as f64
        };
        let variance_scaled = if scale == 0.0 {
            0.0
        } else {
            values
                .iter()
                .map(|value| {
                    let delta = value / scale - mean_scaled;
                    delta * delta
                })
                .sum::<f64>()
                / count as f64
        };
        let mean = mean_scaled * scale;
        let std_dev = variance_scaled.sqrt() * scale;
        values.sort_by(f64::total_cmp);
        Some(Stats {
            count,
            missing,
            min: values[0],
            max: values[count - 1],
            mean,
            std_dev,
            median: quantile_sorted(&values, 0.5),
        })
    }

    /// 有效样本占全部样本的比例；空序列返回 `None`。
    pub fn coverage(&self) -> Option<f64> {
        let valid = self
            .points
            .iter()
            .filter(|(_, value)| value.is_finite())
            .count();
        (!self.points.is_empty()).then_some(stats_coverage(
            valid,
            self.points.len().saturating_sub(valid),
        ))
    }

    /// 汇总统计、单位、缺测、覆盖率和首末时间，供报告与协作入口共用。
    pub fn summary(&self) -> SeriesSummary {
        let stats = self.stats();
        let samples = self.points.len();
        let valid = stats.map_or(0, |stats| stats.count);
        let missing = samples.saturating_sub(valid);
        SeriesSummary {
            id: self.id.clone(),
            unit: self.unit.clone(),
            samples,
            valid,
            missing,
            coverage: stats_coverage(valid, missing),
            first_time_us: self.points.first().map(|point| point.0),
            last_time_us: self.points.last().map(|point| point.0),
            stats,
        }
    }
}

impl From<&Playback> for Series {
    fn from(playback: &Playback) -> Self {
        Self::from_playback(playback)
    }
}

/// 单序列值统计。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stats {
    /// 有效（有限）样本数。
    pub count: usize,
    /// 非有限缺测数。
    pub missing: usize,
    /// 最小值。
    pub min: f64,
    /// 最大值。
    pub max: f64,
    /// 算术平均值。
    pub mean: f64,
    /// 总体标准差。
    pub std_dev: f64,
    /// 中位数。
    pub median: f64,
}

impl Stats {
    /// 有效样本占有效与缺测样本合计的比例；空统计返回 0。
    pub fn coverage(&self) -> f64 {
        stats_coverage(self.count, self.missing)
    }
}

/// 单序列汇总，统计、单位、缺测、覆盖率与时间范围一次计算完成。
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesSummary {
    /// 稳定通道标识。
    pub id: String,
    /// 物理单位；空字符串表示未声明。
    pub unit: String,
    /// 全部样本数，包括缺测。
    pub samples: usize,
    /// 有效（有限）样本数。
    pub valid: usize,
    /// 非有限缺测样本数。
    pub missing: usize,
    /// 有效样本 / 全部样本；空序列为 0。
    pub coverage: f64,
    /// 首个样本时间戳（微秒）。
    pub first_time_us: Option<u64>,
    /// 最后一个样本时间戳（微秒）。
    pub last_time_us: Option<u64>,
    /// 有有效样本时的值统计。
    pub stats: Option<Stats>,
}

/// 一次录制：名称、多条通道与可选事件锚点。
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    /// 录制名称，用于图例与来源标注。
    pub name: String,
    /// 录制内的通道。
    pub series: Vec<Series>,
    /// 事件锚点（微秒）；[`Alignment::Event`] 时必填。
    pub event_us: Option<u64>,
}

impl Recording {
    /// 从实际回放通道构造录制。
    pub fn from_playbacks(name: impl Into<String>, playbacks: &[Playback]) -> Self {
        Self {
            name: name.into(),
            series: playbacks.iter().map(Series::from_playback).collect(),
            event_us: None,
        }
    }

    /// 设置事件锚点（微秒）。
    pub fn with_event(mut self, event_us: u64) -> Self {
        self.event_us = Some(event_us);
        self
    }
}

/// 多次录制的对齐方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alignment {
    /// 保留各自原始时间戳。
    Time,
    /// 每个录制以最早首点对齐到 0。
    Start,
    /// 每个录制以 [`Recording::event_us`] 为 0 点，锚点前样本为负时间。
    Event,
}

/// 对齐后的序列，时间单位为相对微秒。
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedSeries {
    /// 来源录制名称。
    pub recording: String,
    /// 来源录制在输入中的索引。
    pub source: usize,
    /// 通道标识。
    pub id: String,
    /// 物理单位。
    pub unit: String,
    /// 相对微秒时间戳（可负）与物理值。
    pub points: Vec<(i64, f64)>,
}

/// 按时间或事件对齐并叠加的曲线集合。
#[derive(Debug, Clone, PartialEq)]
pub struct Overlay {
    /// 使用的对齐方式。
    pub alignment: Alignment,
    /// 相邻样本时间差超过该阈值时断线；`None` 表示不断线。
    pub gap_us: Option<u64>,
    /// 对齐后的全部通道。
    pub series: Vec<AlignedSeries>,
}

impl Overlay {
    /// 全部叠加通道的有效点 / 全部点；无样本返回 `None`。
    pub fn coverage(&self) -> Option<f64> {
        let mut valid = 0usize;
        let mut missing = 0usize;
        for series in &self.series {
            for &(_, value) in &series.points {
                if value.is_finite() {
                    valid += 1;
                } else {
                    missing += 1;
                }
            }
        }
        (valid + missing > 0).then_some(stats_coverage(valid, missing))
    }
}

/// 对齐多次录制。事件对齐要求每个录制都带锚点。
pub fn align(recordings: &[Recording], alignment: Alignment) -> Result<Vec<AlignedSeries>> {
    if recordings.is_empty() {
        return Err(AnalysisError::Invalid("没有录制"));
    }
    let mut aligned = Vec::new();
    for (source, recording) in recordings.iter().enumerate() {
        let origin = match alignment {
            Alignment::Time => 0u64,
            Alignment::Start => recording
                .series
                .iter()
                .filter_map(|series| series.points.first().map(|point| point.0))
                .min()
                .unwrap_or(0),
            Alignment::Event => recording
                .event_us
                .ok_or(AnalysisError::Invalid("事件对齐缺少锚点"))?,
        };
        for series in &recording.series {
            let mut points = Vec::with_capacity(series.points.len());
            for &(time_us, value) in &series.points {
                let relative = i128::from(time_us) - i128::from(origin);
                let relative =
                    i64::try_from(relative).map_err(|_| AnalysisError::Invalid("对齐时间溢出"))?;
                points.push((relative, value));
            }
            aligned.push(AlignedSeries {
                recording: recording.name.clone(),
                source,
                id: series.id.clone(),
                unit: series.unit.clone(),
                points,
            });
        }
    }
    Ok(aligned)
}

/// 对齐并生成叠加曲线；`gap_us` 用于在采样间隔过大处断线。
pub fn overlay(
    recordings: &[Recording],
    alignment: Alignment,
    gap_us: Option<u64>,
) -> Result<Overlay> {
    Ok(Overlay {
        alignment,
        gap_us,
        series: align(recordings, alignment)?,
    })
}

/// 两条序列按时间配对的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pairing {
    /// 只配对时间戳完全相同的样本；同时间戳按顺序一对一配对。
    Exact,
    /// 一对一匹配时间差不超过容差的最近样本；等距时取较早者。
    Nearest {
        /// 允许的最大时间差（微秒）。
        tolerance_us: u64,
    },
}

/// XY 散点与配对缺测统计。
#[derive(Debug, Clone, PartialEq)]
pub struct Scatter {
    /// X 通道标识。
    pub x_id: String,
    /// X 物理单位。
    pub x_unit: String,
    /// Y 通道标识。
    pub y_id: String,
    /// Y 物理单位。
    pub y_unit: String,
    /// 配对后的 `(x, y)`，按时间升序。
    pub points: Vec<(f64, f64)>,
    /// X 中未配对的有限样本数。
    pub x_missing: usize,
    /// Y 中未配对的有限样本数。
    pub y_missing: usize,
    /// 非有限值跳过的样本数（X 与 Y 合计）。
    pub skipped: usize,
}

impl Scatter {
    /// 配对消耗的样本占两序列全部样本的比例；无样本返回 `None`。
    pub fn coverage(&self) -> Option<f64> {
        let paired = self.points.len().saturating_mul(2);
        let total = paired
            .saturating_add(self.x_missing)
            .saturating_add(self.y_missing)
            .saturating_add(self.skipped);
        (total > 0).then_some(paired as f64 / total as f64)
    }
}

/// 按时间配对两条序列并生成 XY 散点数据。
pub fn xy_scatter(x: &Series, y: &Series, pairing: Pairing) -> Scatter {
    let paired = pair_series(x, y, pairing);
    Scatter {
        x_id: x.id.clone(),
        x_unit: x.unit.clone(),
        y_id: y.id.clone(),
        y_unit: y.unit.clone(),
        points: paired.points,
        x_missing: paired.x_missing,
        y_missing: paired.y_missing,
        skipped: paired.skipped,
    }
}

/// 按 `align` 生成的时间或事件坐标配对两条序列并生成 XY 散点。
pub fn xy_scatter_aligned(x: &AlignedSeries, y: &AlignedSeries, pairing: Pairing) -> Scatter {
    let paired = pair_timed(&x.points, &y.points, pairing);
    Scatter {
        x_id: x.id.clone(),
        x_unit: x.unit.clone(),
        y_id: y.id.clone(),
        y_unit: y.unit.clone(),
        points: paired.points,
        x_missing: paired.x_missing,
        y_missing: paired.y_missing,
        skipped: paired.skipped,
    }
}

/// 直方图分箱。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HistogramBin {
    /// 下界（含）。
    pub lower: f64,
    /// 上界（最后一箱含）。
    pub upper: f64,
    /// 落入该箱的有效样本数。
    pub count: usize,
}

/// 直方图及其缺测统计。
#[derive(Debug, Clone, PartialEq)]
pub struct Histogram {
    /// 来源通道标识。
    pub id: String,
    /// 物理单位。
    pub unit: String,
    /// 等宽分箱；值恒定时按 1.0 宽度展开。
    pub bins: Vec<HistogramBin>,
    /// 有效样本数。
    pub total: usize,
    /// 非有限缺测数。
    pub missing: usize,
}

impl Histogram {
    /// 有效样本 / 全部样本；空直方图为 0。
    pub fn coverage(&self) -> f64 {
        stats_coverage(self.total, self.missing)
    }
}

/// 计算直方图；`bins` 必须大于 0。
pub fn histogram(series: &Series, bins: usize) -> Result<Histogram> {
    if bins == 0 {
        return Err(AnalysisError::Invalid("直方图分箱数必须大于 0"));
    }
    let mut values = Vec::with_capacity(series.points.len());
    let mut missing = 0usize;
    for &(_, value) in &series.points {
        if value.is_finite() {
            values.push(value);
        } else {
            missing += 1;
        }
    }
    if values.is_empty() {
        return Err(AnalysisError::Empty);
    }
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let edges = bin_edges(min, max, bins);
    let mut counts = vec![0usize; bins];
    for &value in &values {
        counts[bin_index(value, &edges, bins)] += 1;
    }
    let bins = edges
        .windows(2)
        .zip(counts)
        .map(|(edge, count)| HistogramBin {
            lower: edge[0],
            upper: edge[1],
            count,
        })
        .collect();
    Ok(Histogram {
        id: series.id.clone(),
        unit: series.unit.clone(),
        bins,
        total: values.len(),
        missing,
    })
}

/// 箱线图统计；四分位使用线性插值，须外为离群值。
#[derive(Debug, Clone, PartialEq)]
pub struct BoxPlot {
    /// 来源分组或通道标识。
    pub id: String,
    /// 物理单位。
    pub unit: String,
    /// 下须（非离群最小值）。
    pub lower_whisker: f64,
    /// 第一四分位数。
    pub q1: f64,
    /// 中位数。
    pub median: f64,
    /// 第三四分位数。
    pub q3: f64,
    /// 上须（非离群最大值）。
    pub upper_whisker: f64,
    /// 超过 1.5 倍四分位距的离群值，升序。
    pub outliers: Vec<f64>,
    /// 有效样本数。
    pub count: usize,
    /// 非有限缺测数。
    pub missing: usize,
}

impl BoxPlot {
    /// 有效样本 / 全部样本；空分组为 0。
    pub fn coverage(&self) -> f64 {
        stats_coverage(self.count, self.missing)
    }
}

/// 计算单组箱线图统计。
pub fn box_plot(series: &Series) -> Result<BoxPlot> {
    let mut values = Vec::with_capacity(series.points.len());
    let mut missing = 0usize;
    for &(_, value) in &series.points {
        if value.is_finite() {
            values.push(value);
        } else {
            missing += 1;
        }
    }
    if values.is_empty() {
        return Err(AnalysisError::Empty);
    }
    values.sort_by(f64::total_cmp);
    let q1 = quantile_sorted(&values, 0.25);
    let median = quantile_sorted(&values, 0.5);
    let q3 = quantile_sorted(&values, 0.75);
    let iqr = q3 - q1;
    let low_fence = q1 - 1.5 * iqr;
    let high_fence = q3 + 1.5 * iqr;
    let mut outliers = Vec::new();
    let mut lower_whisker: Option<f64> = None;
    let mut upper_whisker: Option<f64> = None;
    for &value in &values {
        if value < low_fence || value > high_fence {
            outliers.push(value);
        } else {
            if lower_whisker.is_none() {
                lower_whisker = Some(value);
            }
            upper_whisker = Some(value);
        }
    }
    Ok(BoxPlot {
        id: series.id.clone(),
        unit: series.unit.clone(),
        lower_whisker: lower_whisker.unwrap_or(values[0]),
        q1,
        median,
        q3,
        upper_whisker: upper_whisker.unwrap_or(values[values.len() - 1]),
        outliers,
        count: values.len(),
        missing,
    })
}

/// 计算多组箱线图统计；至少需要一组。
pub fn box_plots(series: &[Series]) -> Result<Vec<BoxPlot>> {
    if series.is_empty() {
        return Err(AnalysisError::Invalid("没有箱线图分组"));
    }
    series.iter().map(box_plot).collect()
}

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
    let span_x = max_sx - min_sx;
    let span_y = max_sy - min_sy;
    let normalize_screen = |value: f64, min: f64, span: f64| {
        if span > 0.0 {
            (value - min) / span
        } else {
            0.5
        }
    };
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
            let nz = if max_value > min_value {
                (value - min_value) / (max_value - min_value) * 2.0 - 1.0
            } else {
                0.0
            };
            let (sx, sy, depth) = view.project(nx, ny, nz);
            let index = points.len();
            index_grid[row][col] = Some(index);
            points.push(ProjectedPoint {
                row,
                col,
                x: normalize_screen(sx, min_sx, span_x),
                y: normalize_screen(sy, min_sy, span_y),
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

/// 工况覆盖：X/Y 配对样本的二维分箱计数。
#[derive(Debug, Clone, PartialEq)]
pub struct Coverage {
    /// X 通道标识。
    pub x_id: String,
    /// X 物理单位。
    pub x_unit: String,
    /// Y 通道标识。
    pub y_id: String,
    /// Y 物理单位。
    pub y_unit: String,
    /// X 分箱边界。
    pub x_edges: Vec<f64>,
    /// Y 分箱边界。
    pub y_edges: Vec<f64>,
    /// `counts[y][x]`。
    pub counts: Vec<Vec<usize>>,
    /// 进入分箱的有效配对数。
    pub samples: usize,
    /// 未能配对或非有限而缺测的样本数。
    pub missing: usize,
    /// 被占用的分箱数。
    pub occupied: usize,
}

impl Coverage {
    /// 分箱总数。
    pub fn cells(&self) -> usize {
        self.counts.iter().map(Vec::len).sum()
    }

    /// 被占用分箱 / 总分箱。
    pub fn coverage(&self) -> f64 {
        let cells = self.cells();
        if cells == 0 {
            0.0
        } else {
            self.occupied as f64 / cells as f64
        }
    }
}

/// 按 X/Y 配对样本计算工况覆盖。配对后无样本时返回错误。
pub fn condition_coverage(
    x: &Series,
    y: &Series,
    x_bins: usize,
    y_bins: usize,
    pairing: Pairing,
) -> Result<Coverage> {
    condition_coverage_timed(
        SeriesLabels {
            id: &x.id,
            unit: &x.unit,
        },
        &x.points,
        SeriesLabels {
            id: &y.id,
            unit: &y.unit,
        },
        &y.points,
        x_bins,
        y_bins,
        pairing,
    )
}

/// 按 `align` 生成的时间或事件坐标配对两条序列，再计算工况覆盖。
pub fn condition_coverage_aligned(
    x: &AlignedSeries,
    y: &AlignedSeries,
    x_bins: usize,
    y_bins: usize,
    pairing: Pairing,
) -> Result<Coverage> {
    condition_coverage_timed(
        SeriesLabels {
            id: &x.id,
            unit: &x.unit,
        },
        &x.points,
        SeriesLabels {
            id: &y.id,
            unit: &y.unit,
        },
        &y.points,
        x_bins,
        y_bins,
        pairing,
    )
}

#[derive(Clone, Copy)]
struct SeriesLabels<'a> {
    id: &'a str,
    unit: &'a str,
}

fn condition_coverage_timed<Tx, Ty>(
    x: SeriesLabels<'_>,
    x_points: &[(Tx, f64)],
    y: SeriesLabels<'_>,
    y_points: &[(Ty, f64)],
    x_bins: usize,
    y_bins: usize,
    pairing: Pairing,
) -> Result<Coverage>
where
    Tx: Copy + Into<i128>,
    Ty: Copy + Into<i128>,
{
    if x_bins == 0 || y_bins == 0 {
        return Err(AnalysisError::Invalid("工况覆盖分箱数必须大于 0"));
    }
    let paired = pair_timed(x_points, y_points, pairing);
    if paired.points.is_empty() {
        return Err(AnalysisError::Empty);
    }
    let x_min = paired
        .points
        .iter()
        .map(|point| point.0)
        .fold(f64::INFINITY, f64::min);
    let x_max = paired
        .points
        .iter()
        .map(|point| point.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let y_min = paired
        .points
        .iter()
        .map(|point| point.1)
        .fold(f64::INFINITY, f64::min);
    let y_max = paired
        .points
        .iter()
        .map(|point| point.1)
        .fold(f64::NEG_INFINITY, f64::max);
    let x_edges = bin_edges(x_min, x_max, x_bins);
    let y_edges = bin_edges(y_min, y_max, y_bins);
    let mut counts = vec![vec![0usize; x_bins]; y_bins];
    for &(x_value, y_value) in &paired.points {
        let x_index = bin_index(x_value, &x_edges, x_bins);
        let y_index = bin_index(y_value, &y_edges, y_bins);
        counts[y_index][x_index] += 1;
    }
    let occupied = counts.iter().flatten().filter(|&&count| count > 0).count();
    Ok(Coverage {
        x_id: x.id.to_owned(),
        x_unit: x.unit.to_owned(),
        y_id: y.id.to_owned(),
        y_unit: y.unit.to_owned(),
        x_edges,
        y_edges,
        counts,
        samples: paired.points.len(),
        missing: paired.x_missing + paired.y_missing + paired.skipped,
        occupied,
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
    } else {
        sum_delta / compared as f64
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

struct Paired {
    points: Vec<(f64, f64)>,
    x_missing: usize,
    y_missing: usize,
    skipped: usize,
}

fn pair_series(x: &Series, y: &Series, pairing: Pairing) -> Paired {
    pair_timed(&x.points, &y.points, pairing)
}

fn pair_timed<Tx, Ty>(x_points: &[(Tx, f64)], y_points: &[(Ty, f64)], pairing: Pairing) -> Paired
where
    Tx: Copy + Into<i128>,
    Ty: Copy + Into<i128>,
{
    let (xs, x_skipped) = finite_sorted(x_points);
    let (ys, y_skipped) = finite_sorted(y_points);
    let tolerance = match pairing {
        Pairing::Exact => 0,
        Pairing::Nearest { tolerance_us } => tolerance_us,
    };
    let times: Vec<i128> = ys.iter().map(|&(time_us, _)| time_us).collect();
    let mut used = vec![false; ys.len()];
    let mut points = Vec::new();
    let mut x_missing = 0usize;
    for &(time_us, x_value) in &xs {
        match nearest_unused(&times, time_us, tolerance, &used) {
            Some(index) => {
                used[index] = true;
                points.push((x_value, ys[index].1));
            }
            None => x_missing += 1,
        }
    }
    let y_missing = used.iter().filter(|&&used| !used).count();
    Paired {
        points,
        x_missing,
        y_missing,
        skipped: x_skipped + y_skipped,
    }
}

fn finite_sorted<T>(points: &[(T, f64)]) -> (Vec<(i128, f64)>, usize)
where
    T: Copy + Into<i128>,
{
    let mut sorted: Vec<(i128, f64)> = Vec::with_capacity(points.len());
    let mut skipped = 0usize;
    for &(time_us, value) in points {
        if value.is_finite() {
            sorted.push((time_us.into(), value));
        } else {
            skipped += 1;
        }
    }
    sorted.sort_by_key(|&(time_us, _)| time_us);
    (sorted, skipped)
}

fn nearest_unused(times: &[i128], target: i128, tolerance: u64, used: &[bool]) -> Option<usize> {
    let split = times.partition_point(|&time| time < target);
    let mut left = split.checked_sub(1);
    let mut right = (split < times.len()).then_some(split);
    while let Some(index) = left {
        if used[index] {
            left = index.checked_sub(1);
        } else {
            break;
        }
    }
    while let Some(index) = right {
        if used[index] {
            right = index.checked_add(1).filter(|&next| next < times.len());
        } else {
            break;
        }
    }
    let left_candidate = left.map(|index| (target.abs_diff(times[index]), index));
    let right_candidate = right.map(|index| (target.abs_diff(times[index]), index));
    let tolerance = u128::from(tolerance);
    match (left_candidate, right_candidate) {
        (Some(l), Some(r)) => {
            let (distance, index) = if l.0 <= r.0 { l } else { r };
            (distance <= tolerance).then_some(index)
        }
        (Some(l), None) => (l.0 <= tolerance).then_some(l.1),
        (None, Some(r)) => (r.0 <= tolerance).then_some(r.1),
        (None, None) => None,
    }
}

fn stats_coverage(valid: usize, missing: usize) -> f64 {
    let total = valid.saturating_add(missing);
    if total == 0 {
        0.0
    } else {
        valid as f64 / total as f64
    }
}

fn quantile_sorted(sorted: &[f64], probability: f64) -> f64 {
    let position = (sorted.len() - 1) as f64 * probability;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    let weight = position - lower as f64;
    sorted[lower] * (1.0 - weight) + sorted[upper] * weight
}

fn bin_edges(min: f64, max: f64, bins: usize) -> Vec<f64> {
    if max > min {
        (0..=bins)
            .map(|index| {
                let t = index as f64 / bins as f64;
                min * (1.0 - t) + max * t
            })
            .collect()
    } else {
        (0..=bins).map(|index| min + index as f64).collect()
    }
}

fn bin_index(value: f64, edges: &[f64], bins: usize) -> usize {
    let first = edges[0];
    let last = edges[bins];
    let scale = first.abs().max(last.abs()).max(value.abs());
    if scale == 0.0 || last <= first {
        return 0;
    }
    let width = (last / scale - first / scale) / bins as f64;
    if width <= 0.0 {
        return 0;
    }
    let index = ((value / scale - first / scale) / width).floor();
    if !index.is_finite() || index <= 0.0 {
        return 0;
    }
    if index >= bins as f64 {
        return bins - 1;
    }
    index as usize
}

fn normalize_axis(value: f64, min: f64, max: f64) -> f64 {
    if max > min {
        (value - min) / (max - min) * 2.0 - 1.0
    } else {
        0.0
    }
}

#[derive(Clone, Copy)]
struct View {
    sin_az: f64,
    cos_az: f64,
    sin_el: f64,
    cos_el: f64,
}

impl View {
    fn new(azimuth_deg: f64, elevation_deg: f64) -> Self {
        let azimuth = azimuth_deg.to_radians();
        let elevation = elevation_deg.to_radians();
        Self {
            sin_az: azimuth.sin(),
            cos_az: azimuth.cos(),
            sin_el: elevation.sin(),
            cos_el: elevation.cos(),
        }
    }

    fn project(&self, nx: f64, ny: f64, nz: f64) -> (f64, f64, f64) {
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
        let t = (level - a) / (b - a);
        hits.push((ax + (bx - ax) * t, ay + (by - ay) * t));
    }
    match hits.as_slice() {
        [a, b] => segments.push(ContourSegment {
            level,
            from: *a,
            to: *b,
        }),
        [p0, p1, p2, p3] => {
            let center = values.iter().sum::<f64>() / 4.0;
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

const SVG_WIDTH: f64 = 960.0;
const SVG_HEIGHT: f64 = 540.0;
const PLOT_LEFT: f64 = 80.0;
const PLOT_TOP: f64 = 64.0;
const PLOT_HEIGHT: f64 = 390.0;
const WIDE_RIGHT: f64 = 910.0;
const BAR_RIGHT: f64 = 880.0;
const COLORBAR_X: f64 = 906.0;
const COLORBAR_WIDTH: f64 = 16.0;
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

struct AxisSpec {
    label: String,
    min: f64,
    max: f64,
    ticks: Vec<f64>,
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
    let ratio = if max > min {
        (value - min) / (max - min)
    } else {
        0.5
    };
    frame.left + ratio.clamp(0.0, 1.0) * frame.width
}

fn map_y(value: f64, min: f64, max: f64, frame: &Frame) -> f64 {
    let ratio = if max > min {
        (value - min) / (max - min)
    } else {
        0.5
    };
    frame.top + (1.0 - ratio.clamp(0.0, 1.0)) * frame.height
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

fn draw_axes(output: &mut String, frame: &Frame, x: &AxisSpec, y: &AxisSpec) {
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

fn hex(red: u8, green: u8, blue: u8) -> String {
    format!("#{red:02x}{green:02x}{blue:02x}")
}

fn mix(left: (u8, u8, u8), right: (u8, u8, u8), t: f64) -> String {
    let t = t.clamp(0.0, 1.0);
    let blend = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * t).round() as u8;
    hex(
        blend(left.0, right.0),
        blend(left.1, right.1),
        blend(left.2, right.2),
    )
}

fn sequential_color(t: f64) -> String {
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

fn diverging_color(t: f64) -> String {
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

fn alignment_label(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::Time => "按时间",
        Alignment::Start => "按起点",
        Alignment::Event => "按事件",
    }
}

fn flush_run(
    output: &mut String,
    frame: &Frame,
    run: &mut Vec<(f64, f64)>,
    color: &str,
    range: PlotRange,
) {
    if run.is_empty() {
        return;
    }
    if run.len() == 1 {
        let (x, y) = run[0];
        let px = map_x(x, range.x_min, range.x_max, frame);
        let py = map_y(y, range.y_min, range.y_max, frame);
        let _ = write!(
            output,
            r#"<circle cx="{px:.2}" cy="{py:.2}" r="2.5" fill="{color}"/>"#
        );
    } else {
        let _ = write!(
            output,
            r#"<polyline fill="none" stroke="{color}" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round" points=""#
        );
        for (index, &(x, y)) in run.iter().enumerate() {
            if index > 0 {
                output.push(' ');
            }
            let _ = write!(
                output,
                "{:.2},{:.2}",
                map_x(x, range.x_min, range.x_max, frame),
                map_y(y, range.y_min, range.y_max, frame)
            );
        }
        output.push_str(r#""/>"#);
    }
    run.clear();
}

fn overlay_svg(overlay: &Overlay) -> String {
    let title = format!("多录制对齐叠加（{}）", alignment_label(overlay.alignment));
    let mut output = svg_start(&title);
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
    if valid_count == 0 {
        empty_plot(&mut output, &frame);
        footer(&mut output, "无有效样本");
        return svg_end(output);
    }
    let (x_range_min, x_range_max) = axis_range(x_min, x_max);
    let (y_range_min, y_range_max) = axis_range(y_min, y_max);
    let x_axis = AxisSpec {
        label: "相对时间 [s]".to_owned(),
        min: x_range_min,
        max: x_range_max,
        ticks: linear_ticks(x_range_min, x_range_max, 5),
    };
    let y_axis = AxisSpec {
        label: "值".to_owned(),
        min: y_range_min,
        max: y_range_max,
        ticks: linear_ticks(y_range_min, y_range_max, 5),
    };
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    let range = PlotRange {
        x_min: x_range_min,
        x_max: x_range_max,
        y_min: y_range_min,
        y_max: y_range_max,
    };
    let mut legend = Vec::new();
    for (index, series) in overlay.series.iter().enumerate() {
        let color = SERIES_COLORS[index % SERIES_COLORS.len()];
        let mut run = Vec::new();
        let mut last_time: Option<i64> = None;
        for &(time_us, value) in &series.points {
            if !value.is_finite() {
                flush_run(&mut output, &frame, &mut run, color, range);
                last_time = None;
                continue;
            }
            if let (Some(gap), Some(last)) = (overlay.gap_us, last_time)
                && time_us.abs_diff(last) > gap
            {
                flush_run(&mut output, &frame, &mut run, color, range);
            }
            run.push((time_us as f64 / 1_000_000.0, value));
            last_time = Some(time_us);
        }
        flush_run(&mut output, &frame, &mut run, color, range);
        legend.push((
            format!(
                "{} / {}",
                series.recording,
                axis_label(&series.id, &series.unit)
            ),
            color.to_owned(),
        ));
    }
    draw_legend(&mut output, &frame, &legend);
    let mut note = format!(
        "对齐: {} · 通道 {} · 有效点 {} · 缺测点 {}",
        alignment_label(overlay.alignment),
        overlay.series.len(),
        valid_count,
        missing_count
    );
    if let Some(gap) = overlay.gap_us {
        let _ = write!(
            note,
            " · 断线阈值 {} ms",
            format_number(gap as f64 / 1000.0)
        );
    }
    footer(&mut output, &note);
    svg_end(output)
}

fn scatter_svg(scatter: &Scatter) -> String {
    let mut output = svg_start(&format!("XY 散点：{} vs {}", scatter.x_id, scatter.y_id));
    let frame = Frame::new(false);
    let valid: Vec<(f64, f64)> = scatter
        .points
        .iter()
        .copied()
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .collect();
    let note = format!(
        "配对 {} · X 缺测 {} · Y 缺测 {} · 跳过 {}",
        valid.len(),
        scatter.x_missing,
        scatter.y_missing,
        scatter.skipped
    );
    if valid.is_empty() {
        empty_plot(&mut output, &frame);
        footer(&mut output, &note);
        return svg_end(output);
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
    let x_axis = AxisSpec {
        label: axis_label(&scatter.x_id, &scatter.x_unit),
        min: x_range_min,
        max: x_range_max,
        ticks: linear_ticks(x_range_min, x_range_max, 5),
    };
    let y_axis = AxisSpec {
        label: axis_label(&scatter.y_id, &scatter.y_unit),
        min: y_range_min,
        max: y_range_max,
        ticks: linear_ticks(y_range_min, y_range_max, 5),
    };
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    for &(x, y) in &valid {
        let px = map_x(x, x_range_min, x_range_max, &frame);
        let py = map_y(y, y_range_min, y_range_max, &frame);
        let _ = write!(
            output,
            r##"<circle cx="{px:.2}" cy="{py:.2}" r="2.8" fill="#2563eb" fill-opacity="0.72"/>"##
        );
    }
    footer(&mut output, &note);
    svg_end(output)
}

fn histogram_svg(histogram: &Histogram) -> String {
    let mut output = svg_start(&format!("直方图：{}", histogram.id));
    let frame = Frame::new(false);
    let note = format!(
        "有效 {} · 缺测 {} · 分箱 {}",
        histogram.total,
        histogram.missing,
        histogram.bins.len()
    );
    if histogram.bins.is_empty() {
        empty_plot(&mut output, &frame);
        footer(&mut output, &note);
        return svg_end(output);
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
    let y_ticks = if max_count <= 8 {
        (0..=max_count).map(|count| count as f64).collect()
    } else {
        linear_ticks(0.0, y_max, 5)
    };
    let x_axis = AxisSpec {
        label: axis_label(&histogram.id, &histogram.unit),
        min: x_min,
        max: x_max,
        ticks: linear_ticks(x_min, x_max, 5),
    };
    let y_axis = AxisSpec {
        label: "频数".to_owned(),
        min: 0.0,
        max: y_max,
        ticks: y_ticks,
    };
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    for bin in &histogram.bins {
        if bin.count == 0 {
            continue;
        }
        let x0 = map_x(bin.lower, x_min, x_max, &frame);
        let x1 = map_x(bin.upper, x_min, x_max, &frame);
        let width = (x1 - x0).max(0.5);
        let height = bin.count as f64 / y_max * frame.height;
        let y = frame.top + frame.height - height;
        let _ = write!(
            output,
            r##"<rect x="{x0:.2}" y="{y:.2}" width="{width:.2}" height="{height:.2}" fill="#3b82f6" stroke="#1d4ed8" stroke-width="0.8"/>"##
        );
        if histogram.bins.len() <= 24 {
            let _ = write!(
                output,
                r#"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="{}">{}</text>"#,
                x0 + width / 2.0,
                y - 3.0,
                TEXT_COLOR,
                bin.count
            );
        }
    }
    footer(&mut output, &note);
    svg_end(output)
}

fn box_plot_svg(boxes: &[BoxPlot]) -> String {
    let mut output = svg_start("箱线图");
    let frame = Frame::new(false);
    if boxes.is_empty() {
        empty_plot(&mut output, &frame);
        footer(&mut output, "分组 0");
        return svg_end(output);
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
    let same_unit = boxes.windows(2).all(|pair| pair[0].unit == pair[1].unit);
    let y_label = if same_unit {
        axis_label("值", &boxes[0].unit)
    } else {
        "值（各组单位见横轴）".to_owned()
    };
    let x_axis = AxisSpec {
        label: String::new(),
        min: 0.0,
        max: boxes.len() as f64,
        ticks: Vec::new(),
    };
    let y_axis = AxisSpec {
        label: y_label,
        min: y_range_min,
        max: y_range_max,
        ticks: linear_ticks(y_range_min, y_range_max, 5),
    };
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    let slot = frame.width / boxes.len() as f64;
    for (index, plot) in boxes.iter().enumerate() {
        let center = frame.left + slot * (index as f64 + 0.5);
        let half = (slot * 0.28).min(34.0);
        let color = SERIES_COLORS[index % SERIES_COLORS.len()];
        let y_upper = map_y(plot.upper_whisker, y_range_min, y_range_max, &frame);
        let y_lower = map_y(plot.lower_whisker, y_range_min, y_range_max, &frame);
        let y_q1 = map_y(plot.q1, y_range_min, y_range_max, &frame);
        let y_q3 = map_y(plot.q3, y_range_min, y_range_max, &frame);
        let y_median = map_y(plot.median, y_range_min, y_range_max, &frame);
        let _ = write!(
            output,
            r##"<line x1="{center:.2}" y1="{y_upper:.2}" x2="{center:.2}" y2="{y_lower:.2}" stroke="#374151" stroke-width="1.2"/>"##
        );
        let _ = write!(
            output,
            r##"<line x1="{:.2}" y1="{y_upper:.2}" x2="{:.2}" y2="{y_upper:.2}" stroke="#374151" stroke-width="1.2"/>"##,
            center - half * 0.5,
            center + half * 0.5
        );
        let _ = write!(
            output,
            r##"<line x1="{:.2}" y1="{y_lower:.2}" x2="{:.2}" y2="{y_lower:.2}" stroke="#374151" stroke-width="1.2"/>"##,
            center - half * 0.5,
            center + half * 0.5
        );
        let box_top = y_q3.min(y_q1);
        let box_height = (y_q3 - y_q1).abs().max(0.8);
        let _ = write!(
            output,
            r#"<rect x="{:.2}" y="{box_top:.2}" width="{:.2}" height="{box_height:.2}" fill="{color}" fill-opacity="0.25" stroke="{color}" stroke-width="1.4"/>"#,
            center - half,
            half * 2.0
        );
        let _ = write!(
            output,
            r#"<line x1="{:.2}" y1="{y_median:.2}" x2="{:.2}" y2="{y_median:.2}" stroke="{color}" stroke-width="2.2"/>"#,
            center - half,
            center + half
        );
        for &outlier in &plot.outliers {
            let py = map_y(outlier, y_range_min, y_range_max, &frame);
            let _ = write!(
                output,
                r##"<circle cx="{center:.2}" cy="{py:.2}" r="2.6" fill="#ffffff" stroke="{color}" stroke-width="1.2"/>"##
            );
        }
        let label = axis_label(&plot.id, &plot.unit);
        let _ = write!(
            output,
            r#"<text x="{center:.2}" y="{:.2}" text-anchor="middle" font-size="11" fill="{}">{}</text>"#,
            frame.top + frame.height + 18.0,
            TEXT_COLOR,
            escape_xml(&label)
        );
    }
    footer(
        &mut output,
        &format!("分组 {} · 有效 {} · 缺测 {}", boxes.len(), total, missing),
    );
    svg_end(output)
}

fn draw_grid_cells<F>(
    output: &mut String,
    frame: &Frame,
    x_bounds: &[f64],
    y_bounds: &[f64],
    mut draw_cell: F,
) where
    F: FnMut(&mut String, usize, usize, f64, f64, f64, f64),
{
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
            draw_cell(output, row, col, left, top, width, height);
        }
    }
}

fn heatmap_svg(map: &Heatmap) -> String {
    let mut output = svg_start(&format!("Map 热力图：{}", map.id));
    let frame = Frame::new(true);
    let x_bounds = grid_bounds(&map.x_axis);
    let y_bounds = grid_bounds(&map.y_axis);
    let x_min = x_bounds[0];
    let x_max = x_bounds[x_bounds.len() - 1];
    let y_min = y_bounds[0];
    let y_max = y_bounds[y_bounds.len() - 1];
    let x_axis = AxisSpec {
        label: axis_label("X", &map.x_unit),
        min: x_min,
        max: x_max,
        ticks: sampled_values(&map.x_axis, 8),
    };
    let y_axis = AxisSpec {
        label: axis_label("Y", &map.y_unit),
        min: y_min,
        max: y_max,
        ticks: sampled_values(&map.y_axis, 8),
    };
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    missing_pattern(&mut output);
    let stats = map.stats();
    let (min, max) = stats.map_or((0.0, 0.0), |stats| (stats.min, stats.max));
    let label_cells = map.values.iter().map(Vec::len).sum::<usize>() <= 64;
    draw_grid_cells(
        &mut output,
        &frame,
        &x_bounds,
        &y_bounds,
        |output, row, col, left, top, width, height| {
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
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="{fill}" stroke="#ffffff" stroke-width="1"/>"##
                    );
                    if label_cells {
                        let text_color = if t > 0.55 { "#ffffff" } else { "#111827" };
                        let _ = write!(
                            output,
                            r#"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="{text_color}">{}</text>"#,
                            left + width / 2.0,
                            top + height / 2.0 + 3.5,
                            escape_xml(&format_number(value))
                        );
                    }
                }
                _ => {
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="url(#missing-hatch)" stroke="#d1d5db" stroke-width="0.8"/>"##
                    );
                    if label_cells {
                        let _ = write!(
                            output,
                            r##"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="#6b7280">缺测</text>"##,
                            left + width / 2.0,
                            top + height / 2.0 + 3.5
                        );
                    }
                }
            }
        },
    );
    if let Some(stats) = stats {
        let middle = stats.min + (stats.max - stats.min) / 2.0;
        draw_colorbar(
            &mut output,
            &frame,
            &format_number(stats.min),
            &format_number(middle),
            &format_number(stats.max),
            &axis_label("值", &map.unit),
            false,
        );
        footer(
            &mut output,
            &format!(
                "有效 {} · 缺测 {} · 覆盖率 {} · 范围 [{}, {}]{}",
                stats.valid,
                stats.missing,
                percent(stats.coverage),
                format_number(stats.min),
                format_number(stats.max),
                unit_suffix(&map.unit)
            ),
        );
    } else {
        let _ = write!(
            output,
            r##"<text x="{}" y="{}" text-anchor="middle" font-size="12" fill="#6b7280">无有效数值</text>"##,
            frame.left + frame.width / 2.0,
            frame.top + frame.height / 2.0
        );
        footer(
            &mut output,
            &format!(
                "有效 0 · 缺测 {} · 覆盖率 0.0%",
                map.values.iter().map(Vec::len).sum::<usize>()
            ),
        );
    }
    svg_end(output)
}

fn contours_svg(map: &Heatmap, contours: &Contours) -> String {
    let mut output = svg_start(&format!("Map 等高线：{}", map.id));
    let frame = Frame::new(false);
    let x_bounds = grid_bounds(&map.x_axis);
    let y_bounds = grid_bounds(&map.y_axis);
    let x_min = x_bounds[0];
    let x_max = x_bounds[x_bounds.len() - 1];
    let y_min = y_bounds[0];
    let y_max = y_bounds[y_bounds.len() - 1];
    let x_axis = AxisSpec {
        label: axis_label("X", &map.x_unit),
        min: x_min,
        max: x_max,
        ticks: sampled_values(&map.x_axis, 8),
    };
    let y_axis = AxisSpec {
        label: axis_label("Y", &map.y_unit),
        min: y_min,
        max: y_max,
        ticks: sampled_values(&map.y_axis, 8),
    };
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    missing_pattern(&mut output);
    let stats = map.stats();
    let (min, max) = stats.map_or((0.0, 0.0), |stats| (stats.min, stats.max));
    draw_grid_cells(
        &mut output,
        &frame,
        &x_bounds,
        &y_bounds,
        |output, row, col, left, top, width, height| {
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
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="{}" fill-opacity="0.3" stroke="#ffffff" stroke-width="0.8"/>"##,
                        sequential_color(t)
                    );
                }
                _ => {
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="url(#missing-hatch)" stroke="#d1d5db" stroke-width="0.8"/>"##
                    );
                }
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
        let x1 = map_x(segment.from.0, x_min, x_max, &frame);
        let y1 = map_y(segment.from.1, y_min, y_max, &frame);
        let x2 = map_x(segment.to.0, x_min, x_max, &frame);
        let y2 = map_y(segment.to.1, y_min, y_max, &frame);
        let _ = write!(
            output,
            r#"<line x1="{x1:.2}" y1="{y1:.2}" x2="{x2:.2}" y2="{y2:.2}" stroke="{color}" stroke-width="1.8" stroke-linecap="round"/>"#
        );
    }
    let coverage = map.stats().map_or(0.0, |stats| stats.coverage);
    let value_unit = if map.unit.is_empty() {
        "未声明".to_owned()
    } else {
        format!("[{}]", map.unit)
    };
    footer(
        &mut output,
        &format!(
            "层级 {} · 线段 {} · 缺测单元 {} · 覆盖率 {} · 值单位 {}",
            contours.levels.len(),
            contours.segments.len(),
            contours.missing_cells,
            percent(coverage),
            value_unit
        ),
    );
    svg_end(output)
}

fn surface_svg(map: &Heatmap, projection: &Projection3d) -> String {
    let mut output = svg_start(&format!("Map 三维图：{}", map.id));
    let frame = Frame::new(true);
    if projection.points.is_empty() {
        empty_plot(&mut output, &frame);
        footer(&mut output, "无有效样本");
        return svg_end(output);
    }
    let _ = write!(
        output,
        r##"<rect x="{}" y="{}" width="{}" height="{}" fill="#f8fafc" stroke="{}"/>"##,
        frame.left, frame.top, frame.width, frame.height, AXIS_COLOR
    );
    for face in &projection.faces {
        let mut corners = [(0.0, 0.5); 4];
        let mut sum = 0.0f64;
        let mut valid = true;
        for (slot, &index) in corners.iter_mut().zip(face) {
            let Some(point) = projection.points.get(index) else {
                valid = false;
                break;
            };
            *slot = (point.x, point.y);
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
        let mut points_attr = String::new();
        for (index, (x, y)) in corners.iter().enumerate() {
            if index > 0 {
                points_attr.push(' ');
            }
            let _ = write!(
                points_attr,
                "{:.2},{:.2}",
                frame.left + x * frame.width,
                frame.top + (1.0 - y) * frame.height
            );
        }
        let _ = write!(
            output,
            r##"<polygon points="{points_attr}" fill="{fill}" fill-opacity="0.88" stroke="#334155" stroke-width="0.5"/>"##
        );
    }
    let view = View::new(projection.azimuth_deg, projection.elevation_deg);
    let origin = (frame.left + 40.0, frame.top + frame.height - 32.0);
    let scale = 34.0;
    for (label, nx, ny, nz) in [
        ("X", 1.0, 0.0, 0.0),
        ("Y", 0.0, 1.0, 0.0),
        ("Z", 0.0, 0.0, 1.0),
    ] {
        let (sx, sy, _) = view.project(nx, ny, nz);
        let end_x = origin.0 + sx * scale;
        let end_y = origin.1 - sy * scale;
        let _ = write!(
            output,
            r##"<line x1="{:.2}" y1="{:.2}" x2="{end_x:.2}" y2="{end_y:.2}" stroke="#111827" stroke-width="1.2"/>"##,
            origin.0, origin.1
        );
        let _ = write!(
            output,
            r##"<text x="{end_x:.2}" y="{:.2}" text-anchor="middle" font-size="11" fill="#111827">{label}</text>"##,
            end_y - 4.0
        );
    }
    let middle = projection.min_value + (projection.max_value - projection.min_value) / 2.0;
    draw_colorbar(
        &mut output,
        &frame,
        &format_number(projection.min_value),
        &format_number(middle),
        &format_number(projection.max_value),
        &axis_label("Z", &map.unit),
        false,
    );
    footer(
        &mut output,
        &format!(
            "顶点 {} · 曲面单元 {} · 缺测单元 {} · Z 范围 [{}, {}]{} · X{} · Y{}",
            projection.points.len(),
            projection.faces.len(),
            projection.missing_cells,
            format_number(projection.min_value),
            format_number(projection.max_value),
            unit_suffix(&map.unit),
            unit_suffix(&map.x_unit),
            unit_suffix(&map.y_unit)
        ),
    );
    svg_end(output)
}

fn validate_coverage(coverage: &Coverage) -> Result<()> {
    if coverage.x_edges.len() < 2 || coverage.y_edges.len() < 2 {
        return Err(AnalysisError::Invalid("覆盖分箱边界不足"));
    }
    if coverage
        .x_edges
        .iter()
        .chain(coverage.y_edges.iter())
        .any(|value| !value.is_finite())
    {
        return Err(AnalysisError::NonFinite);
    }
    if coverage.x_edges.windows(2).any(|pair| pair[0] >= pair[1])
        || coverage.y_edges.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(AnalysisError::Invalid("覆盖分箱边界必须严格递增"));
    }
    if coverage.counts.len() != coverage.y_edges.len() - 1
        || coverage
            .counts
            .iter()
            .any(|row| row.len() != coverage.x_edges.len() - 1)
    {
        return Err(AnalysisError::Invalid("覆盖计数与分箱边界不一致"));
    }
    Ok(())
}

fn coverage_svg(coverage: &Coverage) -> String {
    let mut output = svg_start(&format!("工况覆盖：{} × {}", coverage.x_id, coverage.y_id));
    let frame = Frame::new(true);
    let x_min = coverage.x_edges[0];
    let x_max = coverage.x_edges[coverage.x_edges.len() - 1];
    let y_min = coverage.y_edges[0];
    let y_max = coverage.y_edges[coverage.y_edges.len() - 1];
    let x_axis = AxisSpec {
        label: axis_label(&coverage.x_id, &coverage.x_unit),
        min: x_min,
        max: x_max,
        ticks: sampled_values(&coverage.x_edges, 6),
    };
    let y_axis = AxisSpec {
        label: axis_label(&coverage.y_id, &coverage.y_unit),
        min: y_min,
        max: y_max,
        ticks: sampled_values(&coverage.y_edges, 6),
    };
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    let actual_max = coverage.counts.iter().flatten().copied().max().unwrap_or(0);
    let scale_max = actual_max.max(1);
    let label_cells = coverage.cells() <= 100;
    for (row, counts) in coverage.counts.iter().enumerate() {
        let top = map_y(coverage.y_edges[row + 1], y_min, y_max, &frame);
        let height = (map_y(coverage.y_edges[row], y_min, y_max, &frame) - top).max(0.5);
        for (col, &count) in counts.iter().enumerate() {
            let left = map_x(coverage.x_edges[col], x_min, x_max, &frame);
            let width = (map_x(coverage.x_edges[col + 1], x_min, x_max, &frame) - left).max(0.5);
            let (fill, text_color) = if count == 0 {
                ("#ffffff".to_owned(), "#9ca3af")
            } else {
                let t = count as f64 / scale_max as f64;
                (
                    sequential_color(t),
                    if t > 0.55 { "#ffffff" } else { "#111827" },
                )
            };
            let _ = write!(
                output,
                r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="{fill}" stroke="#d1d5db" stroke-width="0.8"/>"##
            );
            if label_cells {
                let _ = write!(
                    output,
                    r#"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="{text_color}">{count}</text>"#,
                    left + width / 2.0,
                    top + height / 2.0 + 3.5
                );
            }
        }
    }
    draw_colorbar(
        &mut output,
        &frame,
        "0",
        &format_number((scale_max / 2) as f64),
        &format_number(scale_max as f64),
        "样本数",
        false,
    );
    footer(
        &mut output,
        &format!(
            "样本 {} · 占用 {}/{} · 覆盖率 {} · 缺测 {}",
            coverage.samples,
            coverage.occupied,
            coverage.cells(),
            percent(coverage.coverage()),
            coverage.missing
        ),
    );
    svg_end(output)
}

fn validate_comparison(comparison: &Comparison) -> Result<()> {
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

fn comparison_svg(comparison: &Comparison, title: &str) -> String {
    let mut output = svg_start(&format!(
        "{title}：{} → {}",
        comparison.before_id, comparison.after_id
    ));
    let frame = Frame::new(true);
    let x_bounds = grid_bounds(&comparison.x_axis);
    let y_bounds = grid_bounds(&comparison.y_axis);
    let x_min = x_bounds[0];
    let x_max = x_bounds[x_bounds.len() - 1];
    let y_min = y_bounds[0];
    let y_max = y_bounds[y_bounds.len() - 1];
    let x_axis = AxisSpec {
        label: axis_label("X", &comparison.x_unit),
        min: x_min,
        max: x_max,
        ticks: sampled_values(&comparison.x_axis, 8),
    };
    let y_axis = AxisSpec {
        label: axis_label("Y", &comparison.y_unit),
        min: y_min,
        max: y_max,
        ticks: sampled_values(&comparison.y_axis, 8),
    };
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    missing_pattern(&mut output);
    let label_cells = comparison.cells() <= 64;
    draw_grid_cells(
        &mut output,
        &frame,
        &x_bounds,
        &y_bounds,
        |output, row, col, left, top, width, height| {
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
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="{fill}" stroke="#ffffff" stroke-width="1"/>"##
                    );
                    if label_cells {
                        let text_color = if t.abs() > 0.55 { "#ffffff" } else { "#111827" };
                        let _ = write!(
                            output,
                            r#"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="{text_color}">{}</text>"#,
                            left + width / 2.0,
                            top + height / 2.0 + 3.5,
                            escape_xml(&signed_number(value))
                        );
                    }
                }
                _ => {
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="url(#missing-hatch)" stroke="#d1d5db" stroke-width="0.8"/>"##
                    );
                    if label_cells {
                        let _ = write!(
                            output,
                            r##"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="#6b7280">缺测</text>"##,
                            left + width / 2.0,
                            top + height / 2.0 + 3.5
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
        &mut output,
        &frame,
        &low,
        "0",
        &high,
        &axis_label("Δ", &comparison.unit),
        true,
    );
    footer(
        &mut output,
        &format!(
            "有效 {} · 变化 {}（|Δ|>{}） · 缺测 {} · 覆盖率 {} · 平均 Δ {} · 最大 |Δ| {}",
            comparison.compared,
            comparison.changed,
            format_number(comparison.tolerance),
            comparison.missing,
            percent(comparison.coverage()),
            signed_number(comparison.mean_delta),
            format_number(comparison.max_abs_delta)
        ),
    );
    svg_end(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::{open_playback, save_tracks_with_units};
    use std::collections::HashMap;
    use std::error::Error;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_CASE: AtomicU64 = AtomicU64::new(0);

    struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn workspace(name: &str) -> (Cleanup, PathBuf) {
        let case = NEXT_CASE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "openape-analysis-{name}-{}-{case}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        (Cleanup(path.clone()), path)
    }

    #[test]
    fn series_summary_matches_fixed_samples_and_coverage() {
        let series = Series::new(
            "xcp:temp",
            "°C",
            vec![
                (10, -2.0),
                (20, 0.0),
                (30, 2.0),
                (40, 6.0),
                (50, f64::NAN),
                (60, f64::INFINITY),
            ],
        );
        let summary = series.summary();
        assert_eq!(summary.id, "xcp:temp");
        assert_eq!(summary.unit, "°C");
        assert_eq!(summary.samples, 6);
        assert_eq!(summary.valid, 4);
        assert_eq!(summary.missing, 2);
        assert!((summary.coverage - 4.0 / 6.0).abs() < 1e-12);
        assert_eq!(summary.first_time_us, Some(10));
        assert_eq!(summary.last_time_us, Some(60));
        let stats = summary.stats.expect("有效样本统计");
        assert_eq!((stats.count, stats.missing), (4, 2));
        assert_eq!(stats.min, -2.0);
        assert_eq!(stats.max, 6.0);
        assert_eq!(stats.mean, 1.5);
        assert_eq!(stats.median, 1.0);
        assert!((stats.std_dev - 8.75_f64.sqrt()).abs() < 1e-12);
        assert!((stats.coverage() - 4.0 / 6.0).abs() < 1e-12);
        assert!((series.coverage().expect("序列覆盖率") - 4.0 / 6.0).abs() < 1e-12);
        assert!((histogram(&series, 4).expect("直方图").coverage() - 4.0 / 6.0).abs() < 1e-12);
        assert!((box_plot(&series).expect("箱线图").coverage() - 4.0 / 6.0).abs() < 1e-12);

        let empty = Series::new("xcp:empty", "", Vec::new());
        let empty_summary = empty.summary();
        assert_eq!(empty_summary.samples, 0);
        assert_eq!(empty_summary.coverage, 0.0);
        assert_eq!(empty_summary.first_time_us, None);
        assert_eq!(empty_summary.last_time_us, None);
        assert!(empty_summary.stats.is_none());
        assert_eq!(empty.coverage(), None);
    }

    #[test]
    fn finite_extreme_samples_keep_stats_histogram_and_grid_mean_finite() {
        let extreme = f64::MAX;
        let series = Series::new(
            "xcp:extreme",
            "V",
            vec![(0, extreme), (1, extreme), (2, -extreme)],
        );
        let stats = series.stats().expect("finite samples have statistics");
        assert!(stats.mean.is_finite());
        assert!(stats.std_dev.is_finite());
        assert!((stats.mean - extreme / 3.0).abs() <= extreme * 1e-15);

        let histogram = histogram(&series, 2).expect("finite range has histogram bins");
        assert_eq!(histogram.bins.iter().map(|bin| bin.count).sum::<usize>(), 3);
        assert!(
            histogram
                .bins
                .iter()
                .all(|bin| bin.lower.is_finite() && bin.upper.is_finite())
        );

        let map = Heatmap::new(
            "xcp:extreme-map",
            "V",
            "rpm",
            "%",
            vec![0.0, 1.0],
            vec![0.0],
            vec![vec![Some(extreme), Some(extreme)]],
        )
        .expect("finite map");
        assert_eq!(map.stats().expect("grid stats").mean, extreme);
    }

    #[test]
    fn aligned_pairing_supports_event_relative_negative_times()
    -> std::result::Result<(), Box<dyn Error>> {
        let x = Recording {
            name: "run-a".to_owned(),
            series: vec![Series::new(
                "xcp:x",
                "rpm",
                vec![(1_000, 10.0), (2_000, 20.0), (3_000, 30.0)],
            )],
            event_us: Some(2_000),
        };
        let y = Recording {
            name: "run-b".to_owned(),
            series: vec![Series::new(
                "xcp:y",
                "%",
                vec![(1_000, 1.0), (2_000, 2.0), (3_000, 3.0)],
            )],
            event_us: Some(3_000),
        };
        let aligned_x = align(std::slice::from_ref(&x), Alignment::Event)?;
        let aligned_y = align(std::slice::from_ref(&y), Alignment::Event)?;
        let overlaid = overlay(&[x, y], Alignment::Event, None)?;
        assert_eq!(overlaid.coverage(), Some(1.0));
        assert_eq!(
            aligned_x[0]
                .points
                .iter()
                .map(|point| point.0)
                .collect::<Vec<_>>(),
            vec![-1_000, 0, 1_000]
        );
        assert_eq!(
            aligned_y[0]
                .points
                .iter()
                .map(|point| point.0)
                .collect::<Vec<_>>(),
            vec![-2_000, -1_000, 0]
        );

        let scatter = xy_scatter_aligned(&aligned_x[0], &aligned_y[0], Pairing::Exact);
        assert_eq!(scatter.points, vec![(10.0, 2.0), (20.0, 3.0)]);
        assert_eq!(
            (scatter.x_missing, scatter.y_missing, scatter.skipped),
            (1, 1, 0)
        );
        assert!((scatter.coverage().expect("配对覆盖率") - 2.0 / 3.0).abs() < 1e-12);

        let coverage =
            condition_coverage_aligned(&aligned_x[0], &aligned_y[0], 2, 2, Pairing::Exact)?;
        assert_eq!(coverage.samples, 2);
        assert_eq!(coverage.missing, 2);
        assert_eq!(coverage.counts, vec![vec![1, 0], vec![0, 1]]);
        assert_eq!(coverage.occupied, 2);
        assert_eq!(coverage.coverage(), 0.5);
        Ok(())
    }

    #[test]
    fn replay_data_drives_stats_units_and_alignment_overlay()
    -> std::result::Result<(), Box<dyn Error>> {
        let (_cleanup, root) = workspace("replay-overlay");
        let units = HashMap::from([
            ("xcp:rpm".to_owned(), "rpm".to_owned()),
            ("can:00000100:Speed".to_owned(), "km/h".to_owned()),
        ]);
        let saved = save_tracks_with_units(
            &root,
            &[
                (
                    "xcp:rpm".to_owned(),
                    vec![
                        (1_000_000, 1000.0),
                        (2_000_000, 2000.0),
                        (3_000_000, 3000.0),
                    ],
                ),
                (
                    "can:00000100:Speed".to_owned(),
                    vec![(1_500_000, 10.0), (2_500_000, 15.0)],
                ),
            ],
            &units,
        )?;
        let dir = saved[0].path.parent().ok_or("缺少录制目录")?;
        let playbacks = open_playback(dir)?;
        assert_eq!(playbacks.len(), 2);
        let rpm = Series::from_playback(&playbacks[0]);
        assert_eq!(rpm.id, "xcp:rpm");
        assert_eq!(rpm.unit, "rpm");
        let stats = rpm.stats().ok_or("缺少统计")?;
        assert_eq!(stats.count, 3);
        assert_eq!(stats.missing, 0);
        assert_eq!(stats.min, 1000.0);
        assert_eq!(stats.max, 3000.0);
        assert_eq!(stats.mean, 2000.0);
        assert_eq!(stats.median, 2000.0);
        assert!((stats.std_dev - (2_000_000.0_f64 / 3.0).sqrt()).abs() < 1e-9);

        let first = Recording::from_playbacks("run-a", &playbacks).with_event(1_000_000);
        let second = Recording {
            name: "run-b".to_owned(),
            series: vec![rpm.clone()],
            event_us: Some(2_000_000),
        };
        let event_aligned = align(&[first.clone(), second.clone()], Alignment::Event)?;
        assert_eq!(event_aligned.len(), 3);
        assert_eq!(
            event_aligned[0]
                .points
                .iter()
                .map(|point| point.0)
                .collect::<Vec<_>>(),
            vec![0, 1_000_000, 2_000_000]
        );
        assert_eq!(
            event_aligned[2]
                .points
                .iter()
                .map(|point| point.0)
                .collect::<Vec<_>>(),
            vec![-1_000_000, 0, 1_000_000]
        );
        let time_aligned = align(std::slice::from_ref(&first), Alignment::Time)?;
        assert_eq!(time_aligned[0].points[0].0, 1_000_000);
        let start_aligned = align(&[first.clone(), second.clone()], Alignment::Start)?;
        assert_eq!(start_aligned[0].points[0].0, 0);
        assert_eq!(start_aligned[2].points[0].0, 0);
        assert!(align(std::slice::from_ref(&second), Alignment::Event).is_ok());
        assert!(
            align(
                &[Recording {
                    name: "no-event".to_owned(),
                    series: vec![rpm.clone()],
                    event_us: None,
                }],
                Alignment::Event
            )
            .is_err()
        );
        assert!(align(&[], Alignment::Time).is_err());

        let chart = Chart::Overlay(overlay(
            &[first.clone(), second],
            Alignment::Event,
            Some(1_500_000),
        )?);
        let svg = chart.to_svg();
        assert!(svg.starts_with("<svg "));
        assert!(svg.ends_with("</svg>"));
        assert!(svg.contains("xcp:rpm [rpm]"));
        assert!(svg.contains("can:00000100:Speed [km/h]"));
        assert!(svg.contains("按事件"));
        assert!(svg.contains("断线阈值 1500 ms"));
        assert!(svg.contains("<polyline"));

        let broken = Chart::Overlay(overlay(&[first], Alignment::Event, Some(500_000))?);
        let broken_svg = broken.to_svg();
        assert!(!broken_svg.contains("<polyline"));
        assert!(broken_svg.contains("<circle"));
        Ok(())
    }

    #[test]
    fn xy_scatter_counts_missing_and_renders_units() {
        let x = Series::new(
            "xcp:rpm",
            "rpm",
            vec![
                (0, 1000.0),
                (1, 2000.0),
                (1, 2500.0),
                (2, 3000.0),
                (3, f64::NAN),
            ],
        );
        let y = Series::new("xcp:load", "%", vec![(0, 10.0), (1, 20.0), (3, 30.0)]);
        let exact = xy_scatter(&x, &y, Pairing::Exact);
        assert_eq!(exact.points, vec![(1000.0, 10.0), (2000.0, 20.0)]);
        assert_eq!(exact.x_missing, 2);
        assert_eq!(exact.y_missing, 1);
        assert_eq!(exact.skipped, 1);
        assert_eq!(exact.coverage(), Some(0.5));
        let nearest = xy_scatter(&x, &y, Pairing::Nearest { tolerance_us: 1 });
        assert_eq!(
            nearest.points,
            vec![(1000.0, 10.0), (2000.0, 20.0), (3000.0, 30.0)]
        );
        assert_eq!(nearest.x_missing, 1);
        assert_eq!(nearest.y_missing, 0);
        assert_eq!(nearest.skipped, 1);
        assert_eq!(nearest.coverage(), Some(0.75));
        let svg = Chart::Scatter(exact).to_svg();
        assert!(svg.contains("xcp:rpm [rpm]"));
        assert!(svg.contains("xcp:load [%]"));
        assert!(svg.contains("X 缺测 2"));
        assert!(svg.contains("Y 缺测 1"));
        assert!(svg.contains("跳过 1"));
    }

    #[test]
    fn histogram_and_box_plot_match_fixed_samples() -> std::result::Result<(), Box<dyn Error>> {
        let (_cleanup, root) = workspace("hist-box");
        let saved = save_tracks_with_units(
            &root,
            &[(
                "xcp:temp".to_owned(),
                vec![
                    (0, 10.0),
                    (1, 12.0),
                    (2, 12.0),
                    (3, 13.0),
                    (4, 14.0),
                    (5, 100.0),
                ],
            )],
            &HashMap::from([("xcp:temp".to_owned(), "°C".to_owned())]),
        )?;
        let playbacks = open_playback(saved[0].path.parent().ok_or("缺少目录")?)?;
        let series = Series::from_playback(&playbacks[0]);
        assert_eq!(series.unit, "°C");

        let hist = histogram(&series, 5)?;
        assert_eq!(hist.total, 6);
        assert_eq!(hist.bins.len(), 5);
        assert_eq!(hist.bins.iter().map(|bin| bin.count).sum::<usize>(), 6);
        assert_eq!(hist.bins[0].lower, 10.0);
        assert_eq!(hist.bins[4].upper, 100.0);
        assert_eq!(hist.bins[0].count, 5);
        assert_eq!(hist.bins[4].count, 1);
        let hist_svg = Chart::Histogram(hist).to_svg();
        assert!(hist_svg.contains("xcp:temp [°C]"));
        assert!(hist_svg.contains("有效 6 · 缺测 0 · 分箱 5"));

        let boxed = box_plot(&series)?;
        assert_eq!(boxed.count, 6);
        assert_eq!(boxed.missing, 0);
        assert_eq!(boxed.q1, 12.0);
        assert_eq!(boxed.median, 12.5);
        assert_eq!(boxed.q3, 13.75);
        assert_eq!(boxed.lower_whisker, 10.0);
        assert_eq!(boxed.upper_whisker, 14.0);
        assert_eq!(boxed.outliers, vec![100.0]);
        let box_svg = Chart::BoxPlot(vec![boxed]).to_svg();
        assert!(box_svg.contains("xcp:temp [°C]"));
        assert!(box_svg.contains("分组 1 · 有效 6 · 缺测 0"));

        let with_missing = Series::new("xcp:temp", "°C", vec![(0, 1.0), (1, f64::NAN), (2, 3.0)]);
        let stats = with_missing.stats().ok_or("缺少统计")?;
        assert_eq!((stats.count, stats.missing), (2, 1));
        assert!(histogram(&Series::new("empty", "", vec![(0, f64::NAN)]), 4).is_err());
        assert!(histogram(&series, 0).is_err());
        assert!(box_plots(&[]).is_err());
        Ok(())
    }

    #[test]
    fn map_heatmap_contours_surface_and_comparison() -> std::result::Result<(), Box<dyn Error>> {
        let before = Heatmap::new(
            "xcp:map",
            "Nm",
            "rpm",
            "%",
            vec![0.0, 50.0, 100.0],
            vec![0.0, 50.0],
            vec![
                vec![Some(0.0), Some(1.0), Some(2.0)],
                vec![Some(0.0), Some(1.0), None],
            ],
        )?;
        let stats = before.stats().ok_or("缺少网格统计")?;
        assert_eq!(stats.total, 6);
        assert_eq!(stats.valid, 5);
        assert_eq!(stats.missing, 1);
        assert!((stats.coverage - 5.0 / 6.0).abs() < 1e-12);
        assert_eq!(stats.min, 0.0);
        assert_eq!(stats.max, 2.0);
        assert_eq!(stats.mean, 0.8);
        assert!((before.coverage() - 5.0 / 6.0).abs() < 1e-12);

        let linear = Heatmap::new(
            "xcp:linear",
            "V",
            "x",
            "y",
            vec![0.0, 1.0],
            vec![0.0, 1.0],
            vec![vec![Some(0.0), Some(1.0)], vec![Some(0.0), Some(1.0)]],
        )?;
        let line = contours(&linear, &[0.5])?;
        assert_eq!(line.segments.len(), 1);
        assert_eq!(line.segments[0].level, 0.5);
        assert!((line.segments[0].from.0 - 0.5).abs() < 1e-12);
        assert!((line.segments[0].to.0 - 0.5).abs() < 1e-12);
        assert!((line.segments[0].from.1 - 0.0).abs() < 1e-12);
        assert!((line.segments[0].to.1 - 1.0).abs() < 1e-12);
        assert_eq!(line.missing_cells, 0);

        let level_contours = contours(&before, &[0.5, 1.5])?;
        assert_eq!(level_contours.missing_cells, 1);
        assert_eq!(level_contours.segments.len(), 1);
        assert!(contours(&before, &[]).is_err());

        let projection = project_map(&before, 35.0, 30.0)?;
        assert_eq!(projection.points.len(), 5);
        assert_eq!(projection.faces.len(), 1);
        assert_eq!(projection.missing_cells, 1);
        assert_eq!(projection.min_value, 0.0);
        assert_eq!(projection.max_value, 2.0);
        assert!(projection.points.iter().all(|point| {
            (0.0..=1.0).contains(&point.x)
                && (0.0..=1.0).contains(&point.y)
                && point.depth.is_finite()
        }));

        let after = Heatmap::new(
            "xcp:map_v2",
            "Nm",
            "rpm",
            "%",
            vec![0.0, 50.0, 100.0],
            vec![0.0, 50.0],
            vec![
                vec![Some(0.0), Some(1.5), Some(2.0)],
                vec![Some(0.25), Some(1.0), None],
            ],
        )?;
        let comparison = compare_maps(&before, &after, 0.1)?;
        assert_eq!(comparison.compared, 5);
        assert_eq!(comparison.missing, 1);
        assert_eq!(comparison.changed, 2);
        assert_eq!(comparison.max_abs_delta, 0.5);
        assert!((comparison.mean_delta - 0.15).abs() < 1e-12);
        assert!((comparison.coverage() - 5.0 / 6.0).abs() < 1e-12);
        assert_eq!(comparison.delta[1][2], None);
        assert!(compare_maps(&before, &after, -0.1).is_err());
        let changed_unit = Heatmap::new(
            "xcp:map_v3",
            "kNm",
            "rpm",
            "%",
            vec![0.0, 50.0, 100.0],
            vec![0.0, 50.0],
            vec![
                vec![Some(0.0), Some(1.0), Some(2.0)],
                vec![Some(0.0), Some(1.0), Some(0.0)],
            ],
        )?;
        assert!(compare_maps(&before, &changed_unit, 0.1).is_err());

        let heat_svg = Chart::Heatmap(before.clone()).to_svg();
        assert!(heat_svg.contains("url(#missing-hatch)"));
        assert!(heat_svg.contains("xcp:map"));
        assert!(heat_svg.contains("rpm"));
        assert!(heat_svg.contains("覆盖率 83.3%"));
        assert!(heat_svg.contains("缺测 1"));
        let contour_svg = contour_chart(&before, &[0.5, 1.5])?.to_svg();
        assert!(contour_svg.contains("Map 等高线"));
        assert!(contour_svg.contains("线段 1"));
        assert!(contour_svg.contains("缺测单元 1"));
        let surface_svg = surface_chart(&before, 35.0, 30.0)?.to_svg();
        assert!(surface_svg.contains("Map 三维图"));
        assert!(surface_svg.contains("曲面单元 1"));
        assert!(surface_svg.contains("缺测单元 1"));
        let diff_svg = Chart::Comparison(comparison).to_svg();
        assert!(diff_svg.contains("标定前后对比"));
        assert!(diff_svg.contains("xcp:map → xcp:map_v2"));
        assert!(diff_svg.contains("变化 2"));
        assert!(diff_svg.contains("覆盖率 83.3%"));
        assert!(diff_svg.contains("Δ [Nm]"));
        Ok(())
    }

    #[test]
    fn operating_condition_coverage_counts_bins_and_missing()
    -> std::result::Result<(), Box<dyn Error>> {
        let x = Series::new(
            "xcp:rpm",
            "rpm",
            vec![(0, 0.0), (1, 0.0), (2, 10.0), (3, f64::NAN)],
        );
        let y = Series::new(
            "xcp:load",
            "%",
            vec![(0, 0.0), (1, 0.0), (2, 10.0), (3, 5.0)],
        );
        let coverage = condition_coverage(&x, &y, 2, 2, Pairing::Exact)?;
        assert_eq!(coverage.samples, 3);
        assert_eq!(coverage.missing, 2);
        assert_eq!(coverage.counts, vec![vec![2, 0], vec![0, 1]]);
        assert_eq!(coverage.occupied, 2);
        assert_eq!(coverage.cells(), 4);
        assert!((coverage.coverage() - 0.5).abs() < 1e-12);
        let svg = Chart::Coverage(coverage).to_svg();
        assert!(svg.contains("工况覆盖"));
        assert!(svg.contains("xcp:rpm [rpm]"));
        assert!(svg.contains("xcp:load [%]"));
        assert!(svg.contains("占用 2/4"));
        assert!(svg.contains("覆盖率 50.0%"));
        assert!(condition_coverage(&x, &y, 0, 2, Pairing::Exact).is_err());
        Ok(())
    }

    #[test]
    fn svg_escapes_text_is_deterministic_and_exports() -> std::result::Result<(), Box<dyn Error>> {
        let (_cleanup, root) = workspace("svg-export");
        std::fs::create_dir_all(&root)?;
        let series = Series::new("xcp:r<&\">", "µ<&>", vec![(0, 1.0), (1, 2.0)]);
        let hist = histogram(&series, 2)?;
        let chart: Chart = hist.into();
        let first = chart.to_svg();
        let second = chart.to_svg();
        assert_eq!(first, second);
        assert!(!first.contains("xcp:r<&"));
        assert!(first.contains("xcp:r&lt;&amp;&quot;&gt;"));
        assert!(first.contains("µ&lt;&amp;&gt;"));
        let path = root.join("histogram.svg");
        chart.export_svg(&path)?;
        assert_eq!(std::fs::read_to_string(&path)?, first);

        let odd = Heatmap::new(
            "map<&>",
            "Nm<",
            "x&",
            "y\"",
            vec![0.0, 1.0],
            vec![0.0],
            vec![vec![Some(0.5), Some(1.0)]],
        )?;
        let odd_svg = Chart::Heatmap(odd).to_svg();
        assert!(odd_svg.contains("map&lt;&amp;&gt;"));
        assert!(odd_svg.contains("y&quot;"));

        let invalid = Heatmap {
            id: "broken".to_owned(),
            unit: String::new(),
            x_unit: String::new(),
            y_unit: String::new(),
            x_axis: Vec::new(),
            y_axis: Vec::new(),
            values: Vec::new(),
        };
        let invalid_svg = Chart::Heatmap(invalid).to_svg();
        assert!(invalid_svg.starts_with("<svg "));
        assert!(invalid_svg.ends_with("</svg>"));
        assert!(invalid_svg.contains("坐标轴为空"));
        Ok(())
    }
}
