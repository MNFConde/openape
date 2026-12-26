//! 单段信号的保极值降采样。

/// 按时间桶对单个连续信号段降采样，最多使用 `pixels` 个桶。
///
/// 输入点按时间不递减排列；断链、重配和缺口由调用方分段后分别处理。
/// 非空桶保留首、末、最小和最大点，按原始顺序去重；相同极值取最早出现者。
/// 空桶不生成点，`pixels` 为零时返回空。
pub fn envelope(points: &[(u64, f64)], pixels: usize) -> Vec<(u64, f64)> {
    if points.is_empty() || pixels == 0 {
        return Vec::new();
    }

    let start = points[0].0;
    let span = points[points.len() - 1].0.saturating_sub(start);
    let pixel_scale = pixels as u128;
    let last_bucket = pixel_scale - 1;

    let mut result = Vec::with_capacity(points.len().min(pixels.saturating_mul(4)));
    let mut current_bucket = 0;
    let mut first_index = 0;
    let mut last_index = 0;
    let mut min_index = 0;
    let mut max_index = 0;

    for (index, &(time, value)) in points.iter().enumerate().skip(1) {
        let bucket = bucket_index(time, start, span, pixel_scale, last_bucket);
        if bucket != current_bucket {
            emit_bucket(
                &mut result,
                points,
                [first_index, last_index, min_index, max_index],
            );
            current_bucket = bucket;
            first_index = index;
            last_index = index;
            min_index = index;
            max_index = index;
            continue;
        }

        last_index = index;
        if value < points[min_index].1 {
            min_index = index;
        }
        if value > points[max_index].1 {
            max_index = index;
        }
    }

    emit_bucket(
        &mut result,
        points,
        [first_index, last_index, min_index, max_index],
    );
    result
}

fn bucket_index(time: u64, start: u64, span: u64, pixel_scale: u128, last_bucket: u128) -> usize {
    if span == 0 {
        return 0;
    }
    let offset = u128::from(time.saturating_sub(start));
    let scaled = offset * pixel_scale / u128::from(span);
    scaled.min(last_bucket) as usize
}

fn emit_bucket(output: &mut Vec<(u64, f64)>, points: &[(u64, f64)], mut indices: [usize; 4]) {
    indices.sort_unstable();
    let mut previous = None;
    for index in indices {
        if previous == Some(index) {
            continue;
        }
        previous = Some(index);
        output.push(points[index]);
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
}
