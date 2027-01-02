//! 将回放配对样本转换为可渲染的二维网格，供热力图、等高线、三维图与前后对比使用。

use crate::analysis::{AlignedSeries, Coverage, Heatmap};
use std::collections::BTreeSet;

const DENSITY_UNIT: &str = "样本数";
pub(super) const COMPARISON_BINS: usize = 12;
pub(super) const SURFACE_AZIMUTH_DEG: f64 = 35.0;
pub(super) const SURFACE_ELEVATION_DEG: f64 = 30.0;

const CONTOUR_LEVELS: usize = 4;

#[cfg(test)]
mod extreme_values;

/// 把工况覆盖计数转换为以分箱中心为坐标的二维密度网格。
pub(super) fn density_map(coverage: &Coverage) -> Result<Heatmap, String> {
    let x_axis = bin_centers(&coverage.x_edges, "X")?;
    let y_axis = bin_centers(&coverage.y_edges, "Y")?;
    if coverage.counts.len() != y_axis.len()
        || coverage.counts.iter().any(|row| row.len() != x_axis.len())
    {
        return Err("工况覆盖计数与分箱网格不一致".to_owned());
    }
    let values: Vec<Vec<Option<f64>>> = coverage
        .counts
        .iter()
        .map(|row| {
            row.iter()
                .map(|&count| Some(count as f64))
                .collect::<Vec<_>>()
        })
        .collect();
    Heatmap::new(
        format!("{} × {} 样本密度", coverage.x_id, coverage.y_id),
        DENSITY_UNIT,
        coverage.x_unit.clone(),
        coverage.y_unit.clone(),
        x_axis,
        y_axis,
        values,
    )
    .map_err(|error| error.to_string())
}

/// 在有效值范围内选择等高线层级；常量网格没有可区分的等高线。
pub(super) fn contour_levels(map: &Heatmap) -> Vec<f64> {
    let Some(stats) = map.stats() else {
        return Vec::new();
    };
    if stats.max <= stats.min {
        return Vec::new();
    }
    let span = stats.max - stats.min;
    (1..=CONTOUR_LEVELS)
        .map(|index| {
            let last = (CONTOUR_LEVELS + 1) as f64;
            let level = stats.min + span * index as f64 / last;
            if level.is_finite() {
                level
            } else {
                let t = index as f64 / last;
                stats.min * (1. - t) + stats.max * t
            }
        })
        .collect()
}

/// 为同通道、同单位的两次对齐录制构建共享坐标的均值网格。
///
/// 每个时间分箱只聚合有限值，缺测分箱保持 `None`。通道或单位不一致时返回 `None`，
/// 不把不同观测量误标为标定前后。
pub(super) fn comparison_maps(
    before: &AlignedSeries,
    after: &AlignedSeries,
    max_bins: usize,
) -> Option<(Heatmap, Heatmap)> {
    if max_bins == 0 || before.id != after.id || before.unit != after.unit {
        return None;
    }
    let times = before
        .points
        .iter()
        .chain(after.points.iter())
        .map(|point| point.0)
        .collect::<BTreeSet<_>>();
    if times.is_empty()
        || !before
            .points
            .iter()
            .chain(after.points.iter())
            .any(|(_, value)| value.is_finite())
    {
        return None;
    }
    let axis = time_axis(&times, max_bins)?;
    let before_values = bin_means(&before.points, &axis);
    let after_values = bin_means(&after.points, &axis);
    if before_values.iter().all(Option::is_none) || after_values.iter().all(Option::is_none) {
        return None;
    }
    let y_axis = vec![0.0];
    let before_map = Heatmap::new(
        format!("{}（前）", before.recording),
        before.unit.clone(),
        "s",
        "",
        axis.values.clone(),
        y_axis.clone(),
        vec![before_values],
    )
    .ok()?;
    let after_map = Heatmap::new(
        format!("{}（后）", after.recording),
        after.unit.clone(),
        "s",
        "",
        axis.values,
        y_axis,
        vec![after_values],
    )
    .ok()?;
    Some((before_map, after_map))
}

fn bin_centers(edges: &[f64], axis: &str) -> Result<Vec<f64>, String> {
    if edges.len() < 2 {
        return Err(format!("{axis} 分箱边界不足"));
    }
    if edges.iter().any(|value| !value.is_finite()) {
        return Err(format!("{axis} 分箱边界包含非有限数值"));
    }
    if edges.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(format!("{axis} 分箱边界必须严格递增"));
    }
    Ok(edges
        .windows(2)
        .map(|pair| crate::analysis::plot::middle(pair[0], pair[1]))
        .collect())
}

#[cfg(test)]
mod time_bins;

struct TimeAxis {
    values: Vec<f64>,
    exact: Option<Vec<i64>>,
    start: i64,
    span_us: u64,
}

impl TimeAxis {
    fn index(&self, time: i64) -> usize {
        if let Some(exact) = &self.exact {
            return exact.binary_search(&time).unwrap_or(0);
        }
        let bins = self.values.len();
        if bins <= 1 || self.span_us == 0 || time <= self.start {
            return 0;
        }
        // 先按整数微秒分箱。两个 u64 的乘积可由 u128 精确容纳。
        let elapsed = u128::from(time.abs_diff(self.start));
        let slot = elapsed * bins as u128 / u128::from(self.span_us);
        slot.min((bins - 1) as u128) as usize
    }
}

fn time_axis(times: &BTreeSet<i64>, max_bins: usize) -> Option<TimeAxis> {
    if times.len() <= max_bins {
        let exact = times.iter().copied().collect::<Vec<_>>();
        let values: Vec<f64> = exact
            .iter()
            .map(|&time| time as f64 / 1_000_000.0)
            .collect();
        return Some(TimeAxis {
            values,
            exact: Some(exact),
            start: 0,
            span_us: 0,
        });
    }
    let start = *times.first()?;
    let end = *times.last()?;
    let span_us = end.abs_diff(start);
    let values: Vec<f64> = (0..max_bins)
        .map(|index| {
            let center_us = start as f64 + span_us as f64 * (index as f64 + 0.5) / max_bins as f64;
            center_us / 1_000_000.0
        })
        .collect();
    Some(TimeAxis {
        values,
        exact: None,
        start,
        span_us,
    })
}

fn bin_means(points: &[(i64, f64)], axis: &TimeAxis) -> Vec<Option<f64>> {
    let mut means = vec![0.0f64; axis.values.len()];
    let mut counts = vec![0usize; axis.values.len()];
    for &(time, value) in points {
        if !value.is_finite() {
            continue;
        }
        let index = axis.index(time);
        let count = counts[index] + 1;
        // Weighted incremental mean avoids overflowing a sum of finite values.
        let mean = means[index];
        means[index] = if mean.is_sign_positive() == value.is_sign_positive() {
            mean + (value - mean) / count as f64
        } else {
            mean * (counts[index] as f64 / count as f64) + value / count as f64
        };
        counts[index] = count;
    }
    means
        .into_iter()
        .zip(counts)
        .map(|(mean, count)| if count == 0 { None } else { Some(mean) })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::compare_maps;

    fn sample_coverage() -> Coverage {
        Coverage {
            x_id: "xcp:rpm".to_owned(),
            x_unit: "rpm".to_owned(),
            y_id: "can:load".to_owned(),
            y_unit: "%".to_owned(),
            x_edges: vec![0.0, 1.0, 2.0],
            y_edges: vec![10.0, 20.0, 30.0],
            counts: vec![vec![1, 0], vec![2, 3]],
            samples: 6,
            missing: 2,
            occupied: 3,
        }
    }

    #[test]
    fn density_map_keeps_counts_units_and_contour_levels() {
        let map = density_map(&sample_coverage()).expect("density map");
        assert_eq!(map.x_axis, vec![0.5, 1.5]);
        assert_eq!(map.y_axis, vec![15.0, 25.0]);
        assert_eq!(
            map.values,
            vec![vec![Some(1.0), Some(0.0)], vec![Some(2.0), Some(3.0)],]
        );
        assert_eq!(map.unit, DENSITY_UNIT);
        assert_eq!(map.x_unit, "rpm");
        assert_eq!(map.y_unit, "%");
        let levels = contour_levels(&map);
        assert_eq!(levels.len(), 4);
        for (level, expected) in levels.iter().zip([0.6, 1.2, 1.8, 2.4]) {
            assert!((*level - expected).abs() < 1e-12, "{level} != {expected}");
        }
        assert!(
            !crate::analysis::contours(&map, &[0.6, 1.8])
                .expect("contours")
                .segments
                .is_empty()
        );
        let crate::analysis::Chart::Surface { projection, .. } =
            crate::analysis::surface_chart(&map, SURFACE_AZIMUTH_DEG, SURFACE_ELEVATION_DEG)
                .expect("surface")
        else {
            panic!("surface chart variant");
        };
        assert_eq!(projection.points.len(), 4);
        assert_eq!(projection.faces.len(), 1);
    }

    #[test]
    fn density_map_rejects_invalid_bins() {
        let mut coverage = sample_coverage();
        coverage.x_edges = vec![0.0, 0.0, 1.0];
        assert!(density_map(&coverage).unwrap_err().contains("严格递增"));
        let mut coverage = sample_coverage();
        coverage.y_edges.pop();
        assert!(density_map(&coverage).unwrap_err().contains("不一致"));
        let constant = Heatmap::new(
            "constant",
            DENSITY_UNIT,
            "rpm",
            "%",
            vec![0.0, 1.0],
            vec![0.0, 1.0],
            vec![vec![Some(2.0), Some(2.0)], vec![Some(2.0), Some(2.0)]],
        )
        .expect("constant map");
        assert!(contour_levels(&constant).is_empty());
    }

    #[test]
    fn comparison_maps_preserve_missing_and_reject_incompatible_series() {
        let before = AlignedSeries {
            recording: "track-001".to_owned(),
            source: 0,
            id: "xcp:rpm".to_owned(),
            unit: "rpm".to_owned(),
            points: vec![(0, 10.0), (1_000_000, f64::NAN), (2_000_000, 30.0)],
        };
        let after = AlignedSeries {
            recording: "track-002".to_owned(),
            source: 1,
            id: "xcp:rpm".to_owned(),
            unit: "rpm".to_owned(),
            points: vec![(0, 12.0), (2_000_000, 36.0)],
        };
        let (before_map, after_map) =
            comparison_maps(&before, &after, COMPARISON_BINS).expect("comparison maps");
        assert_eq!(before_map.x_axis, vec![0.0, 1.0, 2.0]);
        assert_eq!(before_map.values, vec![vec![Some(10.0), None, Some(30.0)]]);
        assert_eq!(after_map.values, vec![vec![Some(12.0), None, Some(36.0)]]);
        assert_eq!(before_map.unit, "rpm");
        assert_eq!(before_map.x_unit, "s");
        let comparison = compare_maps(&before_map, &after_map, 0.0).expect("comparison");
        assert_eq!(comparison.compared, 2);
        assert_eq!(comparison.missing, 1);
        assert_eq!(comparison.changed, 2);
        assert_eq!(comparison.mean_delta, 4.0);
        assert_eq!(comparison.max_abs_delta, 6.0);

        let mut different_channel = after.clone();
        different_channel.id = "can:rpm".to_owned();
        assert!(comparison_maps(&before, &different_channel, COMPARISON_BINS).is_none());
        let mut different_unit = after.clone();
        different_unit.unit = "rad/s".to_owned();
        assert!(comparison_maps(&before, &different_unit, COMPARISON_BINS).is_none());
    }

    #[test]
    fn comparison_maps_bucket_long_series_on_a_strict_axis() {
        let before = AlignedSeries {
            recording: "track-001".to_owned(),
            source: 0,
            id: "xcp:rpm".to_owned(),
            unit: "rpm".to_owned(),
            points: (0..20)
                .map(|index| (index * 1_000_000, index as f64))
                .collect(),
        };
        let after = before.clone();
        let (before_map, after_map) = comparison_maps(&before, &after, 4).expect("comparison maps");
        assert_eq!(before_map.x_axis.len(), 4);
        assert!(before_map.x_axis.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(before_map.values, after_map.values);
        assert!(before_map.values.iter().flatten().all(Option::is_some));
    }

    #[test]
    fn comparison_bucket_mean_stays_finite_for_extreme_samples() {
        let before = AlignedSeries {
            recording: "track-001".to_owned(),
            source: 0,
            id: "xcp:torque".to_owned(),
            unit: "Nm".to_owned(),
            points: vec![(0, f64::MAX), (1, f64::MAX)],
        };
        let after = AlignedSeries {
            recording: "track-002".to_owned(),
            source: 1,
            id: before.id.clone(),
            unit: before.unit.clone(),
            points: vec![(0, f64::MAX), (1, f64::MAX)],
        };

        let (before_map, after_map) = comparison_maps(&before, &after, 1).expect("comparison maps");
        assert_eq!(before_map.values, vec![vec![Some(f64::MAX)]]);
        assert_eq!(after_map.values, vec![vec![Some(f64::MAX)]]);
        assert_eq!(
            compare_maps(&before_map, &after_map, 0.0)
                .expect("comparison")
                .changed,
            0
        );
    }
}

#[cfg(test)]
mod grid_tests;
