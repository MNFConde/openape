//! 桌面会话的只读投影。仅接收已经解码的值，历史按订阅隔离。
pub mod downsample;
pub mod identity;
mod pages;
pub mod selection;
pub mod timeline;
use std::collections::{HashMap, VecDeque};
use std::num::NonZeroUsize;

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

/// 一次订阅内按首次出现顺序排列的信号及其有界历史。
pub struct Workbench {
    pages: Vec<pages::Page>,
    active: usize,
    status: Status,
    daq: u64,
    rejected: u64,
    capacity: NonZeroUsize,
    index: HashMap<String, usize>,
    rows: Vec<(String, VecDeque<Point>)>,
    frozen: Option<FrozenView>,
}

/// 暂停预览时冻结的表格与曲线快照，底层仍继续接收数据。
struct FrozenView {
    index: HashMap<String, usize>,
    rows: Vec<(String, VecDeque<Point>)>,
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
            status: Status::Waiting,
            daq: 0,
            rejected: 0,
            capacity,
            index: HashMap::new(),
            rows: Vec::new(),
            frozen: None,
        }
    }

    // 拒绝非法值或同一路倒序数据。允许不同信号拥有各自的时钟进度。
    fn push(&mut self, id: &str, point: Point) -> bool {
        if id.is_empty() || !point.value.is_finite() {
            return false;
        }
        let index = match self.index.get(id) {
            Some(&i) => i,
            None => {
                let i = self.rows.len();
                self.index.insert(id.to_owned(), i);
                self.rows.push((id.to_owned(), VecDeque::new()));
                i
            }
        };
        let history = &mut self.rows[index].1;
        if history
            .back()
            .is_some_and(|last| point.time_us < last.time_us)
        {
            return false;
        }
        if history.len() == self.capacity.get() {
            history.pop_front();
        }
        history.push_back(point);
        true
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
            self.pages[self.active].signals.remove(i);
            self.pages[self.active]
                .shared
                .retain(|current| current != id);
            return false;
        }
        if !self.index.contains_key(id) {
            return false;
        }
        self.pages[self.active].signals.push(id.to_owned());
        true
    }

    /// 删除一条曲线，不丢弃其历史。
    pub fn remove(&mut self, id: &str) {
        self.pages[self.active]
            .signals
            .retain(|current| current != id);
        self.pages[self.active]
            .shared
            .retain(|current| current != id);
    }

    /// 恢复空选择，保留全部信号和历史。
    pub fn clear(&mut self) {
        self.pages[self.active].signals.clear();
        self.pages[self.active].shared.clear();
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

    /// 暂停后表格与曲线停留在暂停时的内容，恢复直接显示最新数据。
    pub fn set_preview_paused(&mut self, paused: bool) {
        if paused {
            if self.frozen.is_none() {
                self.frozen = Some(FrozenView {
                    index: self.index.clone(),
                    rows: self.rows.clone(),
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
}
