//! 离线分析与 SVG 出图：纯计算，直接复用录制回放数据，不引入额外依赖。
//!
//! 时间戳沿用回放的微秒单位；缺失用 `None`、非有限值或配对缺测计数显式表达，
//! 不插值编造。SVG 输出确定且不含运行时时间戳，便于模板化与固定样例核对。

use crate::recording::Playback;

mod coverage;
mod maps;
pub(crate) mod plot;
mod svg;

pub use coverage::{Coverage, condition_coverage, condition_coverage_aligned};
pub use maps::{
    Comparison, ContourSegment, Contours, GridStats, Heatmap, ProjectedPoint, Projection3d,
    compare_maps, contours, project_map,
};
pub use svg::{Chart, contour_chart, surface_chart};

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
        let (valid, missing) = self.sample_counts();
        (valid + missing > 0).then_some(stats_coverage(valid, missing))
    }

    pub(crate) fn sample_counts(&self) -> (usize, usize) {
        let mut valid = 0;
        let mut missing = 0;
        for (_, value) in self.series.iter().flat_map(|s| &s.points) {
            if value.is_finite() {
                valid += 1;
            } else {
                missing += 1;
            }
        }
        (valid, missing)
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

/// 统一图表与投影的区间映射，极值跨零时先缩放，避免有限数相减溢出。
pub(crate) fn fraction(value: f64, min: f64, max: f64) -> f64 {
    if max > min {
        let span = max - min;
        let ratio = if span.is_finite() {
            (value - min) / span
        } else {
            (value * 0.5 - min * 0.5) / (max * 0.5 - min * 0.5)
        };
        ratio.clamp(0.0, 1.0)
    } else {
        0.5
    }
}

#[cfg(test)]
mod tests;
