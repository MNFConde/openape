//! 桌面会话的只读投影。仅接收已经解码的值，历史按订阅隔离。
pub mod assisted_view;
pub mod downsample;
pub mod identity;
pub mod operating_point;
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
mod tests;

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
