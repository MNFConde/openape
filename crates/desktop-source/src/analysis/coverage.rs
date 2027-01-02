//! 对齐采样的工况覆盖分箱与绘图前校验。
use super::{
    AlignedSeries, AnalysisError, Pairing, Result, Series, bin_edges, bin_index, pair_timed,
};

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

pub(crate) fn validate_coverage(coverage: &Coverage) -> Result<()> {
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

#[cfg(test)]
mod bin_edges_tests;
