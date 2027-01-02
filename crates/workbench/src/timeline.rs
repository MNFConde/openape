//! 时间轴预览、独立录制暂停状态与游标读数，不影响后台接收。
//!
//! 样本历史只由 [`crate::Workbench`] 的有界曲线持有；本模块不复制样本。

use crate::Point;

/// 双游标时间差与各路值差；值差仅在两端都有读数时存在。
#[derive(Clone, Debug, PartialEq)]
pub struct CursorDelta<'a> {
    /// 右游标时间减左游标时间，单位微秒，允许为负。
    pub time_us: i128,
    /// 按给定列表顺序排列的 `(ID, 右值减左值)`。
    pub values: Vec<(&'a str, Option<f64>)>,
}

impl crate::Workbench {
    /// 取单路不晚于指针时刻的最后一点，不插值也不外推。
    pub fn read_at(&self, id: &str, time_us: u64) -> Option<Point> {
        let points = self.curve(id)?;
        let end = points.partition_point(|point| point.time_us <= time_us);
        end.checked_sub(1).map(|index| points[index])
    }

    /// 按给定列表顺序返回指针读数，缺值保留为 `None`。
    pub fn pointer<'a, S: AsRef<str>>(
        &self,
        ids: &'a [S],
        time_us: u64,
    ) -> Vec<(&'a str, Option<Point>)> {
        ids.iter()
            .map(|id| {
                let id = id.as_ref();
                (id, self.read_at(id, time_us))
            })
            .collect()
    }

    /// 按给定列表顺序返回双游标时间差与值差，缺任一端时不计算值差。
    pub fn cursor_delta<'a, S: AsRef<str>>(
        &self,
        ids: &'a [S],
        left_us: u64,
        right_us: u64,
    ) -> CursorDelta<'a> {
        let mut values = Vec::with_capacity(ids.len());
        for id in ids {
            let id = id.as_ref();
            let left = self.read_at(id, left_us);
            let right = self.read_at(id, right_us);
            let delta = left.zip(right).map(|(a, b)| b.value - a.value);
            values.push((id, delta));
        }
        CursorDelta {
            time_us: i128::from(right_us) - i128::from(left_us),
            values,
        }
    }
}

/// 独立于后台接收的预览暂停与录制暂停状态，不保存样本。
///
/// 预览暂停与录制暂停互相独立；录制暂停期间仍处于录制会话中。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Timeline {
    preview_paused: bool,
    recording_active: bool,
    recording_paused: bool,
}

impl Timeline {
    /// 创建未暂停的时间轴状态。
    pub fn new() -> Self {
        Self::default()
    }

    /// 暂停预览；已暂停时保持不变。返回是否发生状态变化。
    pub fn pause_preview(&mut self) -> bool {
        let changed = !self.preview_paused;
        self.preview_paused = true;
        changed
    }

    /// 恢复预览。返回是否发生状态变化。
    pub fn resume_preview(&mut self) -> bool {
        let changed = self.preview_paused;
        self.preview_paused = false;
        changed
    }

    /// 预览是否已暂停。
    pub fn is_preview_paused(&self) -> bool {
        self.preview_paused
    }

    /// 预览是否已暂停（兼容旧名）。
    pub fn is_paused(&self) -> bool {
        self.preview_paused
    }

    /// 开始录制；已在录制（含暂停）时返回 `false`。
    pub fn start_recording(&mut self) -> bool {
        if self.recording_active {
            return false;
        }
        self.recording_active = true;
        self.recording_paused = false;
        true
    }

    /// 暂停录制；未录制或已暂停时返回 `false`。
    pub fn pause_recording(&mut self) -> bool {
        if !self.recording_active || self.recording_paused {
            return false;
        }
        self.recording_paused = true;
        true
    }

    /// 继续录制；仅录制暂停时返回 `true`。
    pub fn resume_recording(&mut self) -> bool {
        if !self.recording_paused {
            return false;
        }
        self.recording_paused = false;
        true
    }

    /// 结束录制并清除暂停状态；未录制时返回 `false`。
    pub fn stop_recording(&mut self) -> bool {
        let was_active = self.recording_active;
        self.recording_active = false;
        self.recording_paused = false;
        was_active
    }

    /// 录制会话是否进行中，包含暂停阶段。
    pub fn is_recording(&self) -> bool {
        self.recording_active
    }

    /// 录制是否已暂停。
    pub fn is_recording_paused(&self) -> bool {
        self.recording_paused
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, Raw, Workbench};
    use std::num::NonZeroUsize;

    fn point(time_us: u64, value: f64) -> Point {
        Point {
            time_us,
            raw: Raw::Can(value as i64),
            value,
        }
    }

    fn workbench(capacity: usize) -> Workbench {
        Workbench::new(NonZeroUsize::new(capacity).unwrap())
    }

    fn ingest(w: &mut Workbench, id: &str, time_us: u64, value: f64) {
        w.apply(Event::Value(id.to_owned(), point(time_us, value)));
    }

    #[test]
    fn read_at_uses_bounded_curve_and_never_extrapolates() {
        let mut w = workbench(8);
        for (time, value) in [(10, 1.0), (20, 3.0), (20, 4.0), (30, 5.0)] {
            ingest(&mut w, "a", time, value);
        }
        assert_eq!(w.read_at("a", 0), None);
        assert_eq!(w.read_at("a", 10), Some(point(10, 1.0)));
        assert_eq!(w.read_at("a", 15), Some(point(10, 1.0)));
        assert_eq!(w.read_at("a", 20), Some(point(20, 4.0)));
        assert_eq!(w.read_at("a", 30), Some(point(30, 5.0)));
        assert_eq!(w.read_at("a", 100), Some(point(30, 5.0)));
        assert_eq!(w.read_at("missing", 20), None);

        let mut bounded = workbench(2);
        for time in [10_u32, 20, 30] {
            ingest(&mut bounded, "a", time.into(), f64::from(time));
        }
        assert_eq!(bounded.read_at("a", 15), None);
        assert_eq!(bounded.read_at("a", 25), Some(point(20, 20.0)));
    }

    #[test]
    fn pointer_preserves_order_and_missing_values() {
        let mut w = workbench(8);
        ingest(&mut w, "a", 10, 1.0);
        ingest(&mut w, "b", 5, 2.0);
        ingest(&mut w, "a", 20, 3.0);
        ingest(&mut w, "a", 20, 4.0);
        let ids = ["b", "missing", "a"];
        assert_eq!(
            w.pointer(&ids, 15),
            vec![
                ("b", Some(point(5, 2.0))),
                ("missing", None),
                ("a", Some(point(10, 1.0))),
            ]
        );
        assert_eq!(
            w.pointer(&ids, 20),
            vec![
                ("b", Some(point(5, 2.0))),
                ("missing", None),
                ("a", Some(point(20, 4.0))),
            ]
        );
    }

    #[test]
    fn dual_cursors_report_signed_time_and_only_complete_value_deltas() {
        let mut w = workbench(8);
        for (id, time, value) in [
            ("a", 0, 1.0),
            ("a", 100, 3.0),
            ("b", 100, 7.0),
            ("c", 50, 10.0),
            ("c", 150, 14.0),
        ] {
            ingest(&mut w, id, time, value);
        }

        let delta = w.cursor_delta(&["a", "b", "c", "missing"], 100, 50);
        assert_eq!(delta.time_us, -50);
        assert_eq!(
            delta.values,
            [
                ("a", Some(-2.0)),
                ("b", None),
                ("c", Some(0.0)),
                ("missing", None),
            ]
        );

        let delta = w.cursor_delta(&["a", "b", "c", "missing"], 50, 100);
        assert_eq!(delta.time_us, 50);
        assert_eq!(
            delta.values,
            [
                ("a", Some(2.0)),
                ("b", None),
                ("c", Some(0.0)),
                ("missing", None),
            ]
        );

        let empty = w.cursor_delta::<&str>(&[], 10, 25);
        assert_eq!(empty.time_us, 15);
        assert!(empty.values.is_empty());
    }

    #[test]
    fn preview_and_recording_pause_states_are_independent() {
        let mut t = Timeline::new();
        assert!(!t.is_paused());
        assert!(!t.is_preview_paused());
        assert!(!t.is_recording());
        assert!(!t.is_recording_paused());
        assert!(!t.pause_recording());
        assert!(!t.resume_recording());
        assert!(!t.stop_recording());

        assert!(t.pause_preview());
        assert!(!t.pause_preview());
        assert!(t.is_paused());
        assert!(t.is_preview_paused());
        assert!(!t.is_recording());

        assert!(t.start_recording());
        assert!(!t.start_recording());
        assert!(t.is_recording());
        assert!(!t.is_recording_paused());
        assert!(t.is_preview_paused());

        assert!(t.pause_recording());
        assert!(!t.pause_recording());
        assert!(t.is_recording_paused());
        assert!(t.is_recording());
        assert!(!t.start_recording());

        assert!(t.resume_preview());
        assert!(!t.resume_preview());
        assert!(!t.is_preview_paused());
        assert!(t.is_recording_paused());

        assert!(t.resume_recording());
        assert!(!t.resume_recording());
        assert!(!t.is_recording_paused());
        assert!(t.is_recording());

        assert!(t.pause_preview());
        assert!(t.pause_recording());
        assert!(t.stop_recording());
        assert!(!t.stop_recording());
        assert!(!t.is_recording());
        assert!(!t.is_recording_paused());
        assert!(t.is_preview_paused());
    }
}
