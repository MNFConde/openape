//! 桌面会话的只读投影。仅接收已经解码的值，历史按订阅隔离。
pub mod assisted_view;
pub mod downsample;
pub mod identity;
mod pages;
pub mod selection;
pub mod takeover;
pub mod timeline;
use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroUsize;

pub use takeover::Safety;

/// 保留 CAN 原始整数的全部精度，同时接受 DAQ 浮点量。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Raw {
    /// DBC 解码的整数。
    Can(i64),
    /// 与 cal-core 数值解码一致。
    Daq(f64),
}

impl std::fmt::Display for Raw {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Can(n) => n.fmt(f),
            Self::Daq(n) => n.fmt(f),
        }
    }
}

/// 一个物理量的采集点。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// 相对采集起点的微秒数。
    pub time_us: u64,
    /// 设备原始值。
    pub raw: Raw,
    /// 已换算的物理值。
    pub value: f64,
}

/// 工作台订阅事件。
#[derive(Debug, PartialEq)]
pub enum Event {
    /// 已解码的信号和采集点。
    Value(String, Point),
    /// 每个原始 DTO 计数一次，与其中的观测量个数无关。
    DaqReceived,
    /// 服务端正常结束流。
    End,
    /// 连接或订阅失败。
    Failed(String),
}

/// 完整工程记录的启动视图。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceView {
    /// 观测量与 CAN。
    #[default]
    Observation,
    /// 独立标定。
    Calibration,
    /// 同屏观测与标定。
    Mixed,
}

/// 一次订阅内按首次出现顺序排列的信号及其有界历史。
pub struct Workbench {
    pages: Vec<pages::Page>,
    active: usize,
    page_history: pages::PageHistory,
    status: Status,
    daq: u64,
    rejected: u64,
    capacity: NonZeroUsize,
    table_generation: u64,
    index: HashMap<String, usize>,
    rows: Vec<(String, VecDeque<Point>)>,
    breaks: HashMap<String, Vec<usize>>,
    pending_breaks: HashSet<String>,
    signal_refs: HashMap<String, usize>,
    history_released: HashSet<String>,
    frozen: Option<FrozenView>,
    /// 当前工作台视图，不参与采集。
    pub view: WorkspaceView,
    chart_hidden: bool,
}

/// 暂停预览时冻结的表格与曲线快照，底层仍继续接收数据。
struct FrozenView {
    index: HashMap<String, usize>,
    rows: Vec<(String, VecDeque<Point>)>,
    breaks: HashMap<String, Vec<usize>>,
}

/// 只读流生命周期。
#[derive(Debug, PartialEq)]
pub enum Status {
    /// 尚未收到样本。
    Waiting,
    /// 接收中。
    Live,
    /// 正常结束。
    Ended,
    /// 失败原因。
    Failed(String),
}

impl Workbench {
    /// 按订阅顺序处理，终止后不再接受旧流消息。
    pub fn apply(&mut self, event: Event) {
        if matches!(self.status, Status::Ended | Status::Failed(_)) {
            return;
        }
        self.status = match event {
            Event::Value(id, p) => {
                if !self.push(&id, p) {
                    self.rejected += 1;
                }
                Status::Live
            }
            Event::DaqReceived => {
                self.daq += 1;
                Status::Live
            }
            Event::End => Status::Ended,
            Event::Failed(reason) => Status::Failed(reason),
        };
    }

    /// 当前流状态。
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// 原始 DTO 与拒收点数。
    pub fn counts(&self) -> (u64, u64) {
        (self.daq, self.rejected)
    }

    /// 每路至少保留一个点。
    pub fn new(capacity: NonZeroUsize) -> Self {
        Self {
            pages: vec![pages::Page::new("工况 1")],
            active: 0,
            page_history: pages::PageHistory::default(),
            status: Status::Waiting,
            daq: 0,
            rejected: 0,
            capacity,
            table_generation: 0,
            index: HashMap::new(),
            rows: Vec::new(),
            breaks: HashMap::new(),
            pending_breaks: HashSet::new(),
            signal_refs: HashMap::new(),
            history_released: HashSet::new(),
            frozen: None,
            view: WorkspaceView::default(),
            chart_hidden: false,
        }
    }

    // 拒绝非法值或同一路倒序数据。允许不同信号拥有各自的时钟进度。
    fn push(&mut self, id: &str, point: Point) -> bool {
        if id.is_empty() || !point.value.is_finite() {
            return false;
        }
        let released = self.history_released.contains(id);
        let index = match self.index.get(id) {
            Some(&i) => i,
            None => {
                let i = self.rows.len();
                self.index.insert(id.to_owned(), i);
                self.rows.push((id.to_owned(), VecDeque::new()));
                i
            }
        };
        let pending = self.pending_breaks.contains(id);
        let history = &mut self.rows[index].1;
        let last_time = history.back().map(|last| last.time_us);
        let starts_segment = pending && last_time.is_some();
        if !starts_segment && last_time.is_some_and(|last| point.time_us < last) {
            return false;
        }
        if released || (starts_segment && last_time.is_some_and(|last| point.time_us < last)) {
            history.clear();
            self.breaks.remove(id);
            self.pending_breaks.remove(id);
        } else {
            if history.len() == self.capacity.get() {
                history.pop_front();
                if let Some(breaks) = self.breaks.get_mut(id) {
                    breaks.retain_mut(|break_at| {
                        *break_at = break_at.saturating_sub(1);
                        *break_at > 0
                    });
                }
            }
            if starts_segment && !history.is_empty() {
                let break_at = history.len();
                let breaks = self.breaks.entry(id.to_owned()).or_default();
                if breaks.last() != Some(&break_at) {
                    breaks.push(break_at);
                }
            }
            self.pending_breaks.remove(id);
        }
        history.push_back(point);
        true
    }

    fn sync_signal_refs(&mut self) {
        let mut next: HashMap<String, usize> = HashMap::new();
        for page in &self.pages {
            for id in &page.signals {
                *next.entry(id.clone()).or_default() += 1;
            }
        }
        let released = self
            .signal_refs
            .keys()
            .filter(|id| !next.contains_key(*id))
            .cloned()
            .collect::<Vec<_>>();
        for id in released {
            self.release_history(&id);
            self.history_released.insert(id);
        }
        self.history_released
            .retain(|id| !next.contains_key(id.as_str()));
        self.signal_refs = next;
    }

    fn release_history(&mut self, id: &str) {
        if let Some(&index) = self.index.get(id)
            && let Some((_, history)) = self.rows.get_mut(index)
        {
            Self::keep_last_point(history);
        }
        self.breaks.remove(id);
        if let Some(frozen) = &mut self.frozen
            && let Some(&index) = frozen.index.get(id)
            && let Some((_, history)) = frozen.rows.get_mut(index)
        {
            Self::keep_last_point(history);
            frozen.breaks.remove(id);
        }
    }

    fn keep_last_point(history: &mut VecDeque<Point>) {
        if let Some(last) = history.back().copied() {
            *history = VecDeque::from([last]);
        }
    }

    /// 曲线按选择顺序显示，未知信号不进入列表。
    pub fn selected(&self) -> &[String] {
        &self.pages[self.active].signals
    }

    /// 切换一条曲线，返回切换后的状态。
    pub fn toggle(&mut self, id: &str) -> bool {
        if let Some(i) = self.pages[self.active]
            .signals
            .iter()
            .position(|current| current == id)
        {
            self.record_page_edit();
            self.pages[self.active].signals.remove(i);
            self.pages[self.active]
                .shared
                .retain(|current| current != id);
            self.sync_signal_refs();
            return false;
        }
        if !self.index.contains_key(id) {
            return false;
        }
        self.record_page_edit();
        self.pages[self.active].signals.push(id.to_owned());
        self.sync_signal_refs();
        true
    }

    /// 删除当前页的一条曲线；最后一份引用移除时释放长历史，只保留表格最后一点。
    pub fn remove(&mut self, id: &str) {
        if !self.pages[self.active]
            .signals
            .iter()
            .any(|current| current == id)
        {
            return;
        }
        self.record_page_edit();
        self.pages[self.active]
            .signals
            .retain(|current| current != id);
        self.pages[self.active]
            .shared
            .retain(|current| current != id);
        self.sync_signal_refs();
    }

    /// 清空当前页选择；失去最后引用的信号释放长历史，只保留表格最后一点。
    pub fn clear(&mut self) {
        let page = &self.pages[self.active];
        if page.signals.is_empty() && page.shared.is_empty() {
            return;
        }
        self.record_page_edit();
        self.pages[self.active].signals.clear();
        self.pages[self.active].shared.clear();
        self.sync_signal_refs();
    }

    /// 表格结构的缓存键。追加只改变行数，重置可能替换同一行号的对象。
    /// 仅在同一 Workbench 实例内比较，数值刷新不令行映射失效。
    pub fn table_key(&self) -> (u64, usize) {
        (self.table_generation, self.visible_rows().len())
    }

    /// 表格只访问可见行。
    pub fn table(&self) -> Table<'_> {
        Table(self.visible_rows())
    }

    /// 取单路历史。未出现的信号没有曲线。
    pub fn curve(&self, id: &str) -> Option<&VecDeque<Point>> {
        self.visible_index()
            .get(id)
            .map(|&i| &self.visible_rows()[i].1)
    }

    /// 单路历史的显式分段边界；每个值是新段在曲线中的起始下标。
    pub fn curve_breaks(&self, id: &str) -> Option<&[usize]> {
        let index = *self.visible_index().get(id)?;
        if !self
            .visible_rows()
            .get(index)
            .is_some_and(|(row_id, _)| row_id == id)
        {
            return None;
        }
        Some(self.visible_breaks().get(id).map_or(&[], Vec::as_slice))
    }

    /// F6 窗口录制读取共享历史，不受图表显示或隐藏影响。
    pub fn history(&self, id: &str) -> Option<&VecDeque<Point>> {
        self.curve(id)
    }

    /// 图表视图当前是否隐藏。该状态仅用于展示，不改变选量、历史或采集计数。
    pub fn chart_hidden(&self) -> bool {
        self.chart_hidden
    }

    /// 设置图表显示或隐藏，返回是否发生变化。共享历史始终保留。
    pub fn set_chart_hidden(&mut self, hidden: bool) -> bool {
        if self.chart_hidden == hidden {
            return false;
        }
        self.chart_hidden = hidden;
        true
    }

    /// 暂停后表格与曲线停留在暂停时的内容，恢复直接显示最新数据。
    pub fn set_preview_paused(&mut self, paused: bool) {
        if paused {
            if self.frozen.is_none() {
                self.frozen = Some(FrozenView {
                    index: self.index.clone(),
                    rows: self.rows.clone(),
                    breaks: self.breaks.clone(),
                });
            }
        } else {
            self.frozen = None;
        }
    }

    /// 当前预览是否处于暂停状态。
    pub fn preview_paused(&self) -> bool {
        self.frozen.is_some()
    }

    /// 清理指定来源的历史与索引，保留工况页及其他来源。
    pub fn reset_source(&mut self, prefix: &str) {
        if !matches!(prefix, "A/" | "B/") {
            return;
        }
        self.table_generation = self.table_generation.wrapping_add(1);
        Self::retain_source(&mut self.index, &mut self.rows, prefix);
        self.breaks.retain(|id, _| !id.starts_with(prefix));
        self.pending_breaks.retain(|id| !id.starts_with(prefix));
        if let Some(frozen) = &mut self.frozen {
            Self::retain_source(&mut frozen.index, &mut frozen.rows, prefix);
            frozen.breaks.retain(|id, _| !id.starts_with(prefix));
        }
    }

    /// 开始新的采集代次：保留既有曲线，并让下一个样本开启新段。
    ///
    /// `prefix` 为空作用于全部信号，其余只接受 `A/` 与 `B/`。若新样本时间
    /// 早于旧段末点，说明时间原点已重置，该路旧历史仍会清空以保持时间轴有序。
    pub fn begin_stream(&mut self, prefix: &str) {
        if !prefix.is_empty() && !matches!(prefix, "A/" | "B/") {
            return;
        }
        self.mark_stream_break(prefix);
        if prefix.is_empty() {
            self.frozen = None;
            self.status = Status::Waiting;
            self.daq = 0;
            self.rejected = 0;
        }
    }

    /// 在下一点到达前插入断链、重配或缺口分段边界，不丢弃既有样本。
    pub fn mark_stream_break(&mut self, prefix: &str) {
        if !prefix.is_empty() && !matches!(prefix, "A/" | "B/") {
            return;
        }
        for (id, history) in &self.rows {
            if !history.is_empty() && (prefix.is_empty() || id.starts_with(prefix)) {
                self.pending_breaks.insert(id.clone());
            }
        }
    }

    fn retain_source(
        index: &mut HashMap<String, usize>,
        rows: &mut Vec<(String, VecDeque<Point>)>,
        prefix: &str,
    ) {
        rows.retain(|(id, _)| !id.starts_with(prefix));
        index.clear();
        index.extend(
            rows.iter()
                .enumerate()
                .map(|(i, (id, _))| (id.to_owned(), i)),
        );
    }

    fn visible_rows(&self) -> &[(String, VecDeque<Point>)] {
        match &self.frozen {
            Some(frozen) => &frozen.rows,
            None => &self.rows,
        }
    }

    fn visible_index(&self) -> &HashMap<String, usize> {
        match &self.frozen {
            Some(frozen) => &frozen.index,
            None => &self.index,
        }
    }

    fn visible_breaks(&self) -> &HashMap<String, Vec<usize>> {
        match &self.frozen {
            Some(frozen) => &frozen.breaks,
            None => &self.breaks,
        }
    }
}

/// 表格投影，无需复制采样历史。
pub struct Table<'a>(&'a [(String, VecDeque<Point>)]);
impl<'a> Table<'a> {
    /// 有样本的信号数。
    pub fn row_count(&self) -> usize {
        self.0.len()
    }

    /// 行号越界时返回空。
    pub fn row(&self, index: usize) -> Option<(&'a str, Point)> {
        let (id, history) = self.0.get(index)?;
        Some((id, *history.back()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_tracks_daq_and_terminal_events() {
        let mut w = Workbench::new(NonZeroUsize::MIN);
        assert_eq!(w.status(), &Status::Waiting);
        w.apply(Event::DaqReceived);
        assert_eq!(w.status(), &Status::Live);
        w.apply(Event::Value("rpm".into(), point(1)));
        w.apply(Event::Value("rpm".into(), point(0)));
        w.apply(Event::End);
        w.apply(Event::DaqReceived);
        assert_eq!(w.status(), &Status::Ended);
        assert_eq!(w.counts(), (1, 1));
        let mut w = Workbench::new(NonZeroUsize::MIN);
        w.apply(Event::Failed("offline".into()));
        w.apply(Event::End);
        assert_eq!(w.status(), &Status::Failed("offline".into()));
    }

    #[test]
    fn raw_values_keep_integer_precision_and_fractional_samples() {
        assert_eq!(Raw::Can(i64::MAX).to_string(), "9223372036854775807");
        assert_eq!(Raw::Daq(-1.25).to_string(), "-1.25");
    }

    fn point(time_us: u64) -> Point {
        Point {
            time_us,
            raw: Raw::Can(-12),
            value: 2.5,
        }
    }

    #[test]
    fn mixing_daq_and_can_selections_preserves_history() {
        let mut w = Workbench::new(NonZeroUsize::MIN);
        assert!(!w.toggle("missing"));
        for id in ["can:100:rpm", "xcp:rpm"] {
            w.apply(Event::Value(id.into(), point(1)));
            assert!(w.toggle(id));
        }
        assert_eq!(w.selected(), ["can:100:rpm", "xcp:rpm"]);
        assert!(!w.toggle("can:100:rpm"));
        assert_eq!(w.selected(), ["xcp:rpm"]);
        w.remove("xcp:rpm");
        assert!(w.selected().is_empty());
        assert!(w.toggle("xcp:rpm"));
        w.clear();
        assert!(w.selected().is_empty());
        assert_eq!(w.curve("can:100:rpm").unwrap().len(), 1);
    }

    #[test]
    fn curve_keeps_last_two_in_order() {
        let mut w = Workbench::new(NonZeroUsize::new(2).unwrap());
        assert!(w.curve("a").is_none());
        for t in [2, 3, 4] {
            assert!(w.push("a", point(t)));
        }
        assert!(!w.push("a", point(1)));
        assert_eq!(w.curve("a").unwrap(), &[point(3), point(4)]);
    }

    #[test]
    fn visible_rows_keep_identity_and_latest_value() {
        let mut w = Workbench::new(NonZeroUsize::MIN);
        assert!(!w.push("", point(0)));
        assert!(!w.push(
            "invalid",
            Point {
                value: f64::NAN,
                ..point(0)
            }
        ));
        assert_eq!(w.table().row_count(), 0);
        for i in 0..10_000 {
            assert!(w.push(&format!("can:{i}"), point(10_000 - i)));
        }
        assert!(w.push("can:0", point(10_001)));
        let t = w.table();
        assert_eq!(t.row_count(), 10_000);
        assert_eq!(t.row(0), Some(("can:0", point(10_001))));
        assert_eq!(t.row(9999), Some(("can:9999", point(1))));
        assert_eq!(t.row(10_000), None);
    }

    #[test]
    fn preview_pause_freezes_views_while_accepting_counts() {
        let mut w = Workbench::new(NonZeroUsize::new(8).unwrap());
        w.apply(Event::Value("a".into(), point(1)));
        assert!(w.toggle("a"));
        w.set_preview_paused(true);
        assert!(w.preview_paused());
        w.set_preview_paused(true);
        w.apply(Event::Value("a".into(), point(2)));
        w.apply(Event::Value("b".into(), point(3)));
        w.apply(Event::DaqReceived);
        w.apply(Event::Value("a".into(), point(0)));
        assert_eq!(w.counts(), (1, 1));
        assert_eq!(w.table().row_count(), 1);
        assert_eq!(w.table().row(0), Some(("a", point(1))));
        assert_eq!(w.curve("a").unwrap(), &[point(1)]);
        assert!(w.curve("b").is_none());
        w.set_preview_paused(false);
        assert!(!w.preview_paused());
        assert_eq!(w.table().row_count(), 2);
        assert_eq!(w.table().row(0), Some(("a", point(2))));
        assert_eq!(w.table().row(1), Some(("b", point(3))));
        assert_eq!(w.curve("a").unwrap(), &[point(1), point(2)]);
        assert_eq!(w.curve("b").unwrap(), &[point(3)]);
    }

    #[test]
    fn table_key_tracks_visible_structure_without_scanning_samples() {
        let mut w = Workbench::new(NonZeroUsize::MIN);
        w.apply(Event::Value("A/a".into(), point(1)));
        let key = w.table_key();
        w.apply(Event::Value("A/a".into(), point(2)));
        assert_eq!(key, w.table_key());
        w.set_preview_paused(true);
        w.apply(Event::Value("B/b".into(), point(2)));
        assert_eq!(key, w.table_key());
        w.set_preview_paused(false);
        let both = w.table_key();
        assert_ne!(both, key);
        w.reset_source("A/");
        w.apply(Event::Value("A/c".into(), point(3)));
        assert_ne!(both, w.table_key());
        let reset = w.table_key();
        w.reset_stream();
        w.apply(Event::Value("A/a".into(), point(1)));
        w.apply(Event::Value("B/b".into(), point(1)));
        assert_ne!(reset, w.table_key());
    }

    #[test]
    fn reset_stream_clears_preview_freeze() {
        let mut w = Workbench::new(NonZeroUsize::MIN);
        w.apply(Event::Value("a".into(), point(1)));
        w.set_preview_paused(true);
        assert!(w.preview_paused());
        w.reset_stream();
        assert!(!w.preview_paused());
        assert_eq!(w.table().row_count(), 0);
        assert!(w.curve("a").is_none());
        w.apply(Event::Value("a".into(), point(5)));
        assert_eq!(w.table().row(0), Some(("a", point(5))));
        assert_eq!(w.curve("a").unwrap(), &[point(5)]);
    }

    #[test]
    fn hiding_chart_is_display_only_and_keeps_window_capture_history() {
        let mut w = Workbench::new(NonZeroUsize::new(4).unwrap());
        w.apply(Event::Value("rpm".into(), point(1)));
        assert!(w.toggle("rpm"));
        assert!(!w.chart_hidden());

        assert!(w.set_chart_hidden(true));
        assert!(w.chart_hidden());
        assert!(!w.set_chart_hidden(true));
        assert_eq!(w.selected(), ["rpm"]);

        w.apply(Event::Value("rpm".into(), point(2)));
        w.apply(Event::DaqReceived);
        assert_eq!(w.status(), &Status::Live);
        assert_eq!(w.counts(), (1, 0));
        assert_eq!(w.selected(), ["rpm"]);
        assert_eq!(w.history("rpm").map(VecDeque::len), Some(2));
        assert_eq!(w.curve("rpm").map(VecDeque::len), Some(2));

        assert!(w.set_chart_hidden(false));
        assert!(!w.chart_hidden());
        assert_eq!(w.selected(), ["rpm"]);
        assert_eq!(w.history("rpm").map(VecDeque::len), Some(2));
    }

    #[test]
    fn reset_source_clears_only_a_or_b_rows_and_rebuilds_index() {
        let mut w = Workbench::new(8.try_into().unwrap());
        for id in ["A/rpm", "B/rpm", "can:rpm"] {
            w.apply(Event::Value(id.into(), point(1)));
        }
        w.apply(Event::DaqReceived);
        w.apply(Event::Value("A/rpm".into(), point(0)));
        w.restore_pages_with_shared(
            vec![
                (
                    "甲".into(),
                    vec!["A/rpm".into(), "A/未采样".into(), "B/rpm".into()],
                ),
                ("乙".into(), vec!["A/未采样".into(), "can:rpm".into()]),
            ],
            vec![
                vec!["A/rpm".into(), "A/未采样".into()],
                vec!["A/未采样".into()],
            ],
            0,
        )
        .unwrap();

        for prefix in ["", "A", "can:", "C/"] {
            w.reset_source(prefix);
        }
        assert_eq!(w.table().row_count(), 3);

        w.reset_source("A/");

        assert_eq!(w.table().row_count(), 2);
        assert_eq!(w.table().row(0), Some(("B/rpm", point(1))));
        assert_eq!(w.table().row(1), Some(("can:rpm", point(1))));
        assert!(w.curve("A/rpm").is_none());
        assert!(w.curve("A/未采样").is_none());
        assert_eq!(w.curve("B/rpm").unwrap(), &[point(1)]);
        assert_eq!(w.counts(), (1, 1));
        assert_eq!(w.selected(), ["A/rpm", "A/未采样", "B/rpm"]);
        assert_eq!(w.shared_members(), ["A/rpm", "A/未采样"]);
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["甲", "乙"]);

        assert!(w.push("B/rpm", point(2)));
        assert!(w.push("A/rpm", point(3)));
        assert_eq!(w.curve("B/rpm").unwrap(), &[point(1), point(2)]);
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(3)]);
        assert_eq!(w.table().row(0), Some(("B/rpm", point(2))));
        assert_eq!(w.table().row(2), Some(("A/rpm", point(3))));
    }

    #[test]
    fn reset_source_cleans_paused_snapshot_and_live_history() {
        let mut w = Workbench::new(8.try_into().unwrap());
        w.apply(Event::Value("A/rpm".into(), point(1)));
        w.apply(Event::Value("B/rpm".into(), point(1)));
        w.apply(Event::Value("can:rpm".into(), point(1)));
        assert!(w.toggle("A/rpm"));
        assert!(w.toggle("B/rpm"));
        assert!(w.toggle_shared("A/rpm"));
        w.set_preview_paused(true);
        w.apply(Event::Value("A/rpm".into(), point(2)));
        w.apply(Event::Value("B/rpm".into(), point(2)));
        w.apply(Event::DaqReceived);

        w.reset_source("B/");

        assert!(w.preview_paused());
        assert_eq!(w.table().row_count(), 2);
        assert_eq!(w.table().row(0), Some(("A/rpm", point(1))));
        assert_eq!(w.table().row(1), Some(("can:rpm", point(1))));
        assert!(w.curve("B/rpm").is_none());
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(1)]);
        assert_eq!(w.curve("can:rpm").unwrap(), &[point(1)]);
        assert_eq!(w.counts(), (1, 0));
        assert_eq!(w.selected(), ["A/rpm", "B/rpm"]);
        assert_eq!(w.shared_members(), ["A/rpm"]);

        w.set_preview_paused(false);
        assert_eq!(w.table().row_count(), 2);
        assert_eq!(w.table().row(0), Some(("A/rpm", point(2))));
        assert_eq!(w.table().row(1), Some(("can:rpm", point(1))));
        assert!(w.curve("B/rpm").is_none());
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(1), point(2)]);
    }

    #[test]
    fn last_reference_release_keeps_tail_and_reselect_resumes() {
        let mut w = Workbench::new(8.try_into().unwrap());
        for t in 1..=3 {
            assert!(w.push("rpm", point(t)));
        }
        assert_eq!(w.curve("rpm").unwrap(), &[point(1), point(2), point(3)]);
        assert!(w.toggle("rpm"));
        assert!(w.toggle_shared("rpm"));
        assert!(w.push("rpm", point(4)));
        assert!(w.add_page("第二页"));
        assert!(w.toggle("rpm"));
        assert!(w.push("rpm", point(5)));
        assert_eq!(w.curve("rpm").unwrap().len(), 5);

        assert!(w.show_page(0));
        assert!(!w.toggle("rpm"));
        assert!(w.shared_members().is_empty());
        assert!(w.push("rpm", point(6)));
        assert_eq!(w.curve("rpm").unwrap().len(), 6);

        assert!(w.show_page(1));
        w.remove("rpm");
        assert!(w.selected().is_empty());
        assert_eq!(w.curve("rpm").unwrap(), &[point(6)]);
        assert_eq!(w.table().row(0), Some(("rpm", point(6))));
        assert!(w.push("rpm", point(7)));
        assert!(!w.push("rpm", point(5)));
        assert_eq!(w.curve("rpm").unwrap(), &[point(7)]);
        assert_eq!(w.table().row(0), Some(("rpm", point(7))));

        assert!(w.toggle("rpm"));
        assert!(w.push("rpm", point(8)));
        assert!(w.push("rpm", point(9)));
        assert_eq!(w.curve("rpm").unwrap(), &[point(7), point(8), point(9)]);
        assert_eq!(w.table().row(0), Some(("rpm", point(9))));

        w.clear();
        assert_eq!(w.curve("rpm").unwrap(), &[point(9)]);
        assert!(w.push("rpm", point(10)));
        assert_eq!(w.curve("rpm").unwrap(), &[point(10)]);
    }

    #[test]
    fn preview_pause_and_reset_preserve_released_history_state() {
        let mut w = Workbench::new(8.try_into().unwrap());
        for t in 1..=3 {
            assert!(w.push("A/rpm", point(t)));
        }
        assert!(w.toggle("A/rpm"));
        w.set_preview_paused(true);
        assert!(w.push("A/rpm", point(4)));
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(1), point(2), point(3)]);

        w.remove("A/rpm");
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(3)]);
        assert!(w.push("A/rpm", point(5)));
        w.set_preview_paused(false);
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(5)]);
        assert_eq!(w.table().row(0), Some(("A/rpm", point(5))));

        w.set_preview_paused(true);
        assert!(w.push("A/rpm", point(6)));
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(5)]);
        w.reset_stream();
        assert!(!w.preview_paused());
        assert_eq!(w.table().row_count(), 0);
        assert!(w.curve("A/rpm").is_none());
        assert!(w.push("A/rpm", point(7)));
        assert!(w.push("A/rpm", point(8)));
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(8)]);
        assert!(w.selected().is_empty());

        assert!(w.toggle("A/rpm"));
        assert!(w.push("A/rpm", point(9)));
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(8), point(9)]);
        w.reset_stream();
        assert_eq!(w.selected(), ["A/rpm"]);
        assert!(w.push("A/rpm", point(10)));
        assert!(w.push("A/rpm", point(11)));
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(10), point(11)]);

        w.reset_source("A/");
        assert_eq!(w.table().row_count(), 0);
        assert!(w.push("A/rpm", point(12)));
        assert!(w.push("A/rpm", point(13)));
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(12), point(13)]);

        w.remove("A/rpm");
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(13)]);
        w.reset_source("A/");
        assert_eq!(w.table().row_count(), 0);
        assert!(w.push("A/rpm", point(14)));
        assert!(w.push("A/rpm", point(15)));
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(15)]);
        assert!(w.selected().is_empty());
    }

    #[test]
    fn begin_stream_keeps_history_for_continuous_times_and_resets_on_origin_restart() {
        let mut w = Workbench::new(8.try_into().unwrap());
        assert!(w.push("A/rpm", point(0)));
        assert!(w.push("A/rpm", point(10)));
        assert!(w.toggle("A/rpm"));

        w.begin_stream("A/");
        assert!(w.push("A/rpm", point(20)));
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(0), point(10), point(20)]);
        assert_eq!(w.curve_breaks("A/rpm"), Some(&[2_usize][..]));
        assert_eq!(w.selected(), ["A/rpm"]);

        w.begin_stream("A/");
        assert!(w.push("A/rpm", point(5)));
        assert_eq!(w.curve("A/rpm").unwrap(), &[point(5)]);
        assert!(
            w.curve_breaks("A/rpm")
                .is_some_and(|breaks| breaks.is_empty())
        );
    }

    #[test]
    fn stream_break_indexes_follow_ring_buffer_trimming() {
        let mut w = Workbench::new(NonZeroUsize::new(4).unwrap());
        for time in [0, 10] {
            assert!(w.push("rpm", point(time)));
        }
        w.begin_stream("");
        for time in [20, 30, 40] {
            assert!(w.push("rpm", point(time)));
        }
        assert_eq!(
            w.curve("rpm")
                .unwrap()
                .iter()
                .map(|point| point.time_us)
                .collect::<Vec<_>>(),
            [10, 20, 30, 40]
        );
        assert_eq!(w.curve_breaks("rpm"), Some(&[1_usize][..]));
    }

    #[test]
    fn begin_stream_resets_session_state_without_dropping_history() {
        let mut w = Workbench::new(NonZeroUsize::new(4).unwrap());
        w.apply(Event::Value("rpm".into(), point(1)));
        w.apply(Event::DaqReceived);
        w.set_preview_paused(true);

        w.begin_stream("");
        assert_eq!(w.status(), &Status::Waiting);
        assert_eq!(w.counts(), (0, 0));
        assert!(!w.preview_paused());
        assert_eq!(w.curve("rpm").unwrap(), &[point(1)]);
        assert!(
            w.curve_breaks("rpm")
                .is_some_and(|breaks| breaks.is_empty())
        );

        w.apply(Event::Value("rpm".into(), point(2)));
        assert_eq!(w.curve("rpm").unwrap(), &[point(1), point(2)]);
        assert_eq!(w.curve_breaks("rpm"), Some(&[1_usize][..]));
    }
}

/// 独占交互权投影。没有新鲜的服务端状态时仅允许查看。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Access {
    /// 刚启动、失联或等待操作收尾。
    #[default]
    Unknown,
    /// 已刷新连接状态且没有独占会话。
    Free,
    /// 其他会话占用中，含审计署名及剩余秒数。
    Held(String, u64),
}

impl Access {
    /// 设备、工程和录制入口共用的禁用说明。
    pub fn restriction(&self) -> Option<String> {
        match self {
            Self::Unknown => Some("正在核对连接与操作权，仅可查看".into()),
            Self::Free => None,
            Self::Held(owner, secs) => Some(format!("{owner} 独占中 · 剩余 {secs} 秒 · 仅可查看")),
        }
    }

    /// 当前连接与独占状态是否允许指定范围的动作。
    pub fn allows(&self, scope: AccessScope) -> bool {
        match scope {
            AccessScope::Local => true,
            AccessScope::Device => matches!(self, Self::Free),
            AccessScope::Takeover => matches!(self, Self::Held(..)),
        }
    }

    /// 指定范围的禁用说明；本地查看和工况页始终可用。
    pub fn restriction_for(&self, scope: AccessScope) -> Option<String> {
        match scope {
            AccessScope::Local => None,
            AccessScope::Device => self.restriction(),
            AccessScope::Takeover => match self {
                Self::Held(..) => None,
                Self::Unknown => Some("正在核对连接与操作权，暂不可接管".into()),
                Self::Free => Some("当前没有其他独占会话，无需接管".into()),
            },
        }
    }
}

/// 工作台动作的权限范围。本地查看、工况页与工程文件不受设备独占限制。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessScope {
    /// 本地查看、筛选、图表/主题、工况页与本地工程文件操作。
    Local,
    /// 连接、读取、写入、配置、采集、录制启动等主动设备操作。
    Device,
    /// 人工接管异主独占会话。
    Takeover,
}

#[cfg(test)]
mod access_tests {
    use super::{Access, AccessScope};

    fn held() -> Access {
        Access::Held("cli:alice@instance-1".into(), 17)
    }

    #[test]
    fn local_view_and_pages_stay_allowed_under_every_lock_state() {
        for access in [Access::Unknown, Access::Free, held()] {
            assert!(access.allows(AccessScope::Local));
            assert_eq!(access.restriction_for(AccessScope::Local), None);
        }
    }

    #[test]
    fn device_operations_require_fresh_free_access() {
        for access in [Access::Unknown, held()] {
            assert!(!access.allows(AccessScope::Device));
            assert_eq!(
                access.restriction_for(AccessScope::Device),
                access.restriction()
            );
        }
        assert_eq!(
            Access::Unknown.restriction().as_deref(),
            Some("正在核对连接与操作权，仅可查看")
        );
        assert_eq!(
            held().restriction().as_deref(),
            Some("cli:alice@instance-1 独占中 · 剩余 17 秒 · 仅可查看")
        );
        assert!(Access::Free.allows(AccessScope::Device));
        assert_eq!(Access::Free.restriction_for(AccessScope::Device), None);
    }

    #[test]
    fn takeover_requires_an_observed_foreign_holder() {
        assert!(!Access::Unknown.allows(AccessScope::Takeover));
        assert!(
            Access::Unknown
                .restriction_for(AccessScope::Takeover)
                .is_some()
        );
        assert!(!Access::Free.allows(AccessScope::Takeover));
        assert!(
            Access::Free
                .restriction_for(AccessScope::Takeover)
                .is_some()
        );
        assert!(held().allows(AccessScope::Takeover));
        assert_eq!(held().restriction_for(AccessScope::Takeover), None);
    }
}
