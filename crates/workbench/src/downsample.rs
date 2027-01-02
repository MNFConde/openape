//! 单段信号的保极值降采样。

/// 按时间桶对单个连续信号段降采样，最多使用 `pixels` 个桶。
///
/// 输入点按时间不递减排列；桶宽由显式可视时间范围
/// `window_start_us..=window_end_us` 和 `pixels` 决定。断链、重配和缺口由调用方
/// 分段后分别处理。非空桶保留首、末、最小和最大点，按原始顺序去重；相同极值取
/// 最早出现者。空桶不生成点，`pixels` 为零时返回空。
pub fn envelope_in_window<I>(
    points: I,
    window_start_us: u64,
    window_end_us: u64,
    pixels: usize,
) -> Vec<(u64, f64)>
where
    I: IntoIterator<Item = (u64, f64)>,
{
    if pixels == 0 || window_start_us > window_end_us {
        return Vec::new();
    }
    let points = points.into_iter();
    let capacity = points.size_hint().0.min(pixels.saturating_mul(4));
    let span = window_end_us - window_start_us;
    let pixel_scale = pixels as u128;
    let last_bucket = pixel_scale - 1;
    let mut result = Vec::with_capacity(capacity);
    let mut current_bucket = None;
    let mut candidates = [(0_usize, 0_u64, 0.0_f64); 4];

    for (index, (time, value)) in points.enumerate() {
        if time < window_start_us || time > window_end_us {
            continue;
        }
        let bucket = bucket_index(time, window_start_us, span, pixel_scale, last_bucket);
        if current_bucket != Some(bucket) {
            if current_bucket.is_some() {
                emit_bucket(&mut result, candidates);
            }
            current_bucket = Some(bucket);
            candidates = [(index, time, value); 4];
            continue;
        }
        candidates[1] = (index, time, value);
        if value < candidates[2].2 {
            candidates[2] = (index, time, value);
        }
        if value > candidates[3].2 {
            candidates[3] = (index, time, value);
        }
    }
    if current_bucket.is_some() {
        emit_bucket(&mut result, candidates);
    }
    result
}

/// 按样本首末时间范围降采样，等价于以首末时间作为可视窗口调用
/// [`envelope_in_window`]。
pub fn envelope(points: &[(u64, f64)], pixels: usize) -> Vec<(u64, f64)> {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return Vec::new();
    };
    envelope_in_window(points.iter().copied(), first.0, last.0, pixels)
}

fn bucket_index(time: u64, start: u64, span: u64, pixel_scale: u128, last_bucket: u128) -> usize {
    if span == 0 {
        return 0;
    }
    let offset = u128::from(time.saturating_sub(start));
    let scaled = offset * pixel_scale / u128::from(span);
    scaled.min(last_bucket) as usize
}

fn emit_bucket(output: &mut Vec<(u64, f64)>, mut candidates: [(usize, u64, f64); 4]) {
    candidates.sort_unstable_by_key(|candidate| candidate.0);
    let mut previous = None;
    for (index, time, value) in candidates {
        if previous == Some(index) {
            continue;
        }
        previous = Some(index);
        output.push((time, value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_and_zero_pixels_return_empty() {
        assert!(envelope(&[], 8).is_empty());
        assert!(envelope(&[(0, 1.0), (1, 2.0)], 0).is_empty());
        assert!(envelope(&[], 0).is_empty());
    }

    #[test]
    fn single_bucket_keeps_first_last_extrema_in_original_order() {
        let points = [(0, 3.0), (1, 1.0), (2, 5.0), (3, 2.0), (4, 4.0)];

        assert_eq!(
            envelope(&points, 1),
            vec![(0, 3.0), (1, 1.0), (2, 5.0), (4, 4.0)]
        );
    }

    #[test]
    fn tied_extrema_keep_earliest_occurrence() {
        let points = [(0, 9.0), (1, 1.0), (2, 9.0), (3, 1.0), (4, 5.0)];

        assert_eq!(envelope(&points, 1), vec![(0, 9.0), (1, 1.0), (4, 5.0)]);
    }

    #[test]
    fn duplicate_candidates_are_deduplicated_in_original_order() {
        let points = [(0, 2.0), (1, 2.0), (2, 2.0)];

        assert_eq!(envelope(&points, 1), vec![(0, 2.0), (2, 2.0)]);
    }

    #[test]
    fn multiple_buckets_keep_the_same_extrema_rules() {
        let points = [
            (0, 3.0),
            (1, 1.0),
            (2, 5.0),
            (3, 2.0),
            (4, 4.0),
            (5, 6.0),
            (6, 8.0),
            (7, 7.0),
            (8, 6.0),
            (9, 9.0),
        ];

        assert_eq!(
            envelope(&points, 2),
            vec![(0, 3.0), (1, 1.0), (2, 5.0), (4, 4.0), (5, 6.0), (9, 9.0),]
        );
    }

    #[test]
    fn empty_buckets_do_not_create_points() {
        let points = [(0, 1.0), (1, 2.0), (9, 3.0), (10, 4.0)];

        assert_eq!(
            envelope(&points, 4),
            vec![(0, 1.0), (1, 2.0), (9, 3.0), (10, 4.0)]
        );
    }

    #[test]
    fn identical_timestamps_use_one_bucket() {
        let points = [
            (u64::MAX, 3.0),
            (u64::MAX, 1.0),
            (u64::MAX, 5.0),
            (u64::MAX, 2.0),
            (u64::MAX, 4.0),
        ];

        assert_eq!(
            envelope(&points, 16),
            vec![
                (u64::MAX, 3.0),
                (u64::MAX, 1.0),
                (u64::MAX, 5.0),
                (u64::MAX, 4.0),
            ]
        );
        assert_eq!(
            envelope(&[(u64::MAX, 7.0)], usize::MAX),
            vec![(u64::MAX, 7.0)]
        );
    }

    #[test]
    fn extreme_time_and_pixel_counts_do_not_overflow() {
        let points = [(0, 1.0), (u64::MAX - 1, 2.0), (u64::MAX, 3.0)];

        assert_eq!(
            envelope(&points, usize::MAX),
            vec![(0, 1.0), (u64::MAX - 1, 2.0), (u64::MAX, 3.0)]
        );
    }

    #[test]
    fn window_bucket_width_uses_visible_range_and_skips_empty_buckets() {
        let points = [
            (0, 3.0),
            (10, 1.0),
            (20, 5.0),
            (30, 2.0),
            (40, 4.0),
            (50, 2.5),
        ];

        let windowed = envelope_in_window(points.iter().copied(), 0, 1_000, 8);
        assert_eq!(windowed, vec![(0, 3.0), (10, 1.0), (20, 5.0), (50, 2.5)]);
        assert_eq!(envelope(&points, 8), points.to_vec());
        assert!(windowed.iter().all(|point| points.contains(point)));
        assert!(windowed.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(envelope_in_window(points[..0].iter().copied(), 0, 1_000, 8).is_empty());
        assert!(envelope_in_window(points.iter().copied(), 0, 1_000, 0).is_empty());
    }

    #[test]
    fn points_outside_window_are_filtered_and_inverted_range_is_empty() {
        let points = [
            (0, 99.0),
            (50, -99.0),
            (100, 3.0),
            (110, 1.0),
            (190, 5.0),
            (200, 2.0),
            (210, -99.0),
            (500, 99.0),
        ];

        let windowed = envelope_in_window(points.iter().copied(), 100, 200, 4);
        assert_eq!(
            windowed,
            vec![(100, 3.0), (110, 1.0), (190, 5.0), (200, 2.0)]
        );
        assert!(windowed.iter().all(|point| points.contains(point)));
        assert!(windowed.windows(2).all(|pair| pair[0].0 < pair[1].0));

        assert!(envelope_in_window(points.iter().copied(), 300, 400, 4).is_empty());
        assert!(envelope_in_window(points.iter().copied(), 200, 100, 4).is_empty());
        assert!(envelope_in_window(points[..1].iter().copied(), 100, 100, 4).is_empty());
    }

    #[test]
    fn window_offset_aligns_buckets_without_inventing_points() {
        let points = [
            (1_000, 3.0),
            (1_010, 1.0),
            (1_900, 5.0),
            (1_910, 2.0),
            (1_920, 4.0),
            (1_930, 6.0),
        ];

        let windowed = envelope_in_window(points.iter().copied(), 1_000, 2_000, 8);
        assert_eq!(
            windowed,
            vec![
                (1_000, 3.0),
                (1_010, 1.0),
                (1_900, 5.0),
                (1_910, 2.0),
                (1_930, 6.0),
            ]
        );
        assert!(windowed.iter().all(|point| points.contains(point)));
        assert!(windowed.windows(2).all(|pair| pair[0].0 < pair[1].0));
    }

    #[test]
    fn dense_window_output_is_bounded_and_preserves_extrema_order() {
        let points = (0..200_000_u64)
            .map(|index| {
                let value = if index == 50_000 {
                    -100.0
                } else if index == 150_000 {
                    100.0
                } else {
                    (index % 7) as f64
                };
                (index * 10, value)
            })
            .collect::<Vec<_>>();
        let window_start = 100_000;
        let window_end = 1_500_000;
        let pixels = 128;
        let windowed = envelope_in_window(points.iter().copied(), window_start, window_end, pixels);

        assert!(!windowed.is_empty());
        assert!(windowed.len() <= pixels * 4);
        assert!(windowed.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(windowed.contains(&(500_000, -100.0)));
        assert!(windowed.contains(&(1_500_000, 100.0)));
        assert!(
            windowed
                .iter()
                .all(|point| points[(point.0 / 10) as usize] == *point)
        );
    }
}
