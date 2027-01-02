//! SVG、PNG、PDF 共用的绘图计算。保留各后端的坐标精度与文字格式。
use super::{Alignment, Histogram, Overlay, Projection3d};
pub(crate) use super::{coverage::validate_coverage, fraction, maps::validate_comparison};

#[cfg(test)]
mod outer_edges;

pub(crate) const SVG_WIDTH: f64 = 960.0;
pub(crate) const SVG_HEIGHT: f64 = 540.0;
pub(crate) const PLOT_LEFT: f64 = 80.0;
pub(crate) const PLOT_TOP: f64 = 64.0;
pub(crate) const PLOT_HEIGHT: f64 = 390.0;
pub(crate) const WIDE_RIGHT: f64 = 910.0;
pub(crate) const BAR_RIGHT: f64 = 880.0;
pub(crate) const COLORBAR_X: f64 = 906.0;
pub(crate) const COLORBAR_WIDTH: f64 = 16.0;

pub(crate) struct Axis {
    pub(crate) label: String,
    pub(crate) min: f64,
    pub(crate) max: f64,
    pub(crate) ticks: Vec<f64>,
}

impl Axis {
    pub(crate) fn linear(label: String, min: f64, max: f64) -> Self {
        Self {
            label,
            min,
            max,
            ticks: linear_ticks(min, max, 5),
        }
    }

    pub(crate) fn sampled(label: String, bounds: &[f64], centers: &[f64], limit: usize) -> Self {
        Self {
            label,
            min: bounds.first().copied().unwrap_or(0.0),
            max: bounds.last().copied().unwrap_or(1.0),
            ticks: sampled_values(centers, limit),
        }
    }

    pub(crate) fn frequency(label: &str, histogram: &Histogram) -> Self {
        let count = histogram
            .bins
            .iter()
            .map(|bin| bin.count)
            .max()
            .unwrap_or(0);
        let max = count.max(1) as f64;
        let ticks = if count <= 8 {
            (0..=count).map(|v| v as f64).collect()
        } else {
            linear_ticks(0.0, max, 5)
        };
        Self {
            label: label.to_owned(),
            min: 0.0,
            max,
            ticks,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Extent {
    pub(crate) x_min: f64,
    pub(crate) x_max: f64,
    pub(crate) y_min: f64,
    pub(crate) y_max: f64,
    pub(crate) valid_count: usize,
    pub(crate) missing_count: usize,
}

pub(crate) fn overlay_extent(overlay: &Overlay) -> Extent {
    extent(overlay.series.iter().flat_map(|series| {
        series
            .points
            .iter()
            .map(|&(us, value)| (us as f64 / 1_000_000.0, value))
    }))
}

pub(crate) fn extent(points: impl Iterator<Item = (f64, f64)>) -> Extent {
    let (mut x_min, mut x_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut valid_count, mut missing_count) = (0, 0);
    for (x, y) in points {
        if x.is_finite() && y.is_finite() {
            x_min = x_min.min(x);
            x_max = x_max.max(x);
            y_min = y_min.min(y);
            y_max = y_max.max(y);
            valid_count += 1;
        } else {
            missing_count += 1;
        }
    }
    Extent {
        x_min,
        x_max,
        y_min,
        y_max,
        valid_count,
        missing_count,
    }
}

/// 缺测或超过断线阈值时分段。等于阈值仍相连，保留孤立点。
pub(crate) fn runs(
    points: &[(i64, f64)],
    gap_us: Option<u64>,
) -> impl Iterator<Item = &[(i64, f64)]> {
    points
        .split(|(_, y)| !y.is_finite())
        .filter(|part| !part.is_empty())
        .flat_map(move |part| {
            part.chunk_by(move |a, b| gap_us.is_none_or(|gap| a.0.abs_diff(b.0) <= gap))
        })
}

/// 色标保持普通数值原有的舍入次序。
pub(crate) fn middle(min: f64, max: f64) -> f64 {
    let span = max - min;
    if span.is_finite() {
        min + span / 2.0
    } else {
        min.midpoint(max)
    }
}

pub(crate) fn axis_range(min: f64, max: f64) -> (f64, f64) {
    let pad = if min == max {
        if min == 0.0 {
            1.0
        } else {
            (min.abs() * 0.1).max(f64::from_bits(1))
        }
    } else if (max - min).is_finite() {
        (max - min) * 0.05
    } else {
        max * 0.05 - min * 0.05
    };
    ((min - pad).max(f64::MIN), (max + pad).min(f64::MAX))
}

fn linear_ticks(min: f64, max: f64, count: usize) -> Vec<f64> {
    if count < 2 || min == max {
        return vec![min];
    }
    (0..count)
        .map(|index| {
            let last = (count - 1) as f64;
            let tick = min + (max - min) * index as f64 / last;
            // 普通范围维持原计算次序，跨度或中间乘积溢出才改用加权值。
            if tick.is_finite() {
                tick
            } else {
                let t = index as f64 / last;
                min * (1.0 - t) + max * t
            }
        })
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

fn half_step(a: f64, b: f64) -> f64 {
    let step = b - a;
    if step.is_finite() {
        step / 2.
    } else {
        b / 2. - a / 2.
    }
}

pub(crate) fn grid_bounds(axis: &[f64]) -> Vec<f64> {
    if axis.is_empty() {
        return Vec::new();
    }
    if axis.len() == 1 {
        let value = axis[0];
        let (lower, upper) = (value - 0.5, value + 0.5);
        // 当 0.5 已小于浮点分辨率时仍为单格留出可见范围。
        if lower == upper {
            let (min, max) = axis_range(value, value);
            return vec![min, max];
        }
        return vec![lower, upper];
    }
    let mut bounds = Vec::with_capacity(axis.len() + 1);
    bounds.push((axis[0] - half_step(axis[0], axis[1])).max(f64::MIN));
    for pair in axis.windows(2) {
        bounds.push(pair[0].midpoint(pair[1]));
    }
    let last = axis.len() - 1;
    bounds.push((axis[last] + half_step(axis[last - 1], axis[last])).min(f64::MAX));
    bounds
}

pub(crate) fn alignment_label(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::Time => "按时间",
        Alignment::Start => "按起点",
        Alignment::Event => "按事件",
    }
}

pub(crate) fn mix(left: (u8, u8, u8), right: (u8, u8, u8), t: f64) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    let blend = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * t).round() as u8;
    (
        blend(left.0, right.0),
        blend(left.1, right.1),
        blend(left.2, right.2),
    )
}

#[cfg(test)]
mod palette_tests;

pub(crate) fn sequential_color(t: f64) -> (u8, u8, u8) {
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

pub(crate) fn diverging_color(t: f64) -> (u8, u8, u8) {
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

/// 略过引用缺失顶点的面。两种后端在相同精度下计算色阶，最后再转换屏幕坐标。
pub(crate) fn surface_faces(
    projection: &Projection3d,
) -> impl Iterator<Item = ([(f64, f64); 4], f64)> + '_ {
    projection.faces.iter().filter_map(|face| {
        let mut corners = [(0.0, 0.0); 4];
        let mut values = [0.0; 4];
        for (i, &index) in face.iter().enumerate() {
            let point = projection.points.get(index)?;
            corners[i] = (point.x, point.y);
            values[i] = point.value;
        }
        let sum = values.iter().sum::<f64>();
        let average = if sum.is_finite() {
            sum / 4.0
        } else {
            values.iter().map(|v| v / 4.0).sum()
        };
        Some((
            corners,
            fraction(average, projection.min_value, projection.max_value),
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_and_grid_edges_keep_endpoints_and_nonuniform_intervals() {
        assert!(sampled_values(&[], 3).is_empty());
        assert!(sampled_values(&[1.0], 0).is_empty());
        let values = [-7.0, -2.0, 1.0, 4.0, 8.0, 17.0];
        assert_eq!(sampled_values(&values, 1), [-7.0]);
        assert_eq!(sampled_values(&values, 3), [-7.0, 1.0, 17.0]);
        assert_eq!(sampled_values(&values, 6), values);
        assert!(grid_bounds(&[]).is_empty());
        assert_eq!(grid_bounds(&[2.0]), [1.5, 2.5]);
        assert_eq!(grid_bounds(&[-2.0, 0.0, 6.0]), [-3.0, -1.0, 3.0, 9.0]);
    }

    #[test]
    fn constant_and_extreme_axes_keep_finite_ticks() {
        assert_eq!(axis_range(0.0, 0.0), (-1.0, 1.0));
        assert_eq!(axis_range(-10.0, -10.0), (-11.0, -9.0));
        assert_eq!(linear_ticks(4.0, 4.0, 5), [4.0]);
        assert_eq!(linear_ticks(-1.0, 1.0, 1), [-1.0]);
        assert_eq!(linear_ticks(-1.0, 1.0, 5), [-1.0, -0.5, 0.0, 0.5, 1.0]);
        let m = f64::MAX;
        assert_eq!(axis_range(-m, m), (-m, m));
        assert_eq!(grid_bounds(&[-m, m]), [-m, 0.0, m]);
        assert_eq!(linear_ticks(-m, m, 3), [-m, 0.0, m]);
        assert_eq!(fraction(0.0, -m, m), 0.5);
        assert_eq!(middle(-m, m), 0.0);
        for tiny in [f64::from_bits(1), -f64::from_bits(1)] {
            let (lo, hi) = axis_range(tiny, tiny);
            assert!(lo < tiny && tiny < hi);
            assert_eq!(fraction(tiny, lo, hi), 0.5);
        }
        for value in [-m, m] {
            let edges = grid_bounds(&[value]);
            assert!(edges.iter().all(|v| v.is_finite()));
            assert!(edges[0] < edges[1]);
        }
    }

    #[test]
    fn gaps_split_only_beyond_threshold_and_never_bridge_missing_samples() {
        let points = [
            (i64::MIN, 1.),
            (-2, 2.),
            (0, 3.),
            (1, f64::NAN),
            (2, 4.),
            (5, 5.),
            (6, f64::INFINITY),
        ];
        assert_eq!(
            runs(&points, Some(2)).collect::<Vec<_>>(),
            [&points[..1], &points[1..3], &points[4..5], &points[5..6]]
        );
        assert_eq!(
            runs(&points, None).collect::<Vec<_>>(),
            [&points[..3], &points[4..6]]
        );
    }
}

#[cfg(test)]
mod rendering_tests;
