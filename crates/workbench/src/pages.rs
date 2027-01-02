//! 工况页只保留对共享历史的有序引用。
mod groups;
use crate::Workbench;
use std::collections::{HashSet, VecDeque};

const MAX_PAGE_CALIBRATIONS: usize = 256;
const MAX_PAGE_HISTORY: usize = 64;

#[derive(Clone)]
pub(super) struct Page {
    name: String,
    pub(super) signals: Vec<String>,
    pub(super) shared: Vec<String>,
    calibrations_a: Vec<String>,
    calibrations_b: Vec<String>,
    groups: groups::PageGroups,
}

impl Page {
    pub(super) fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            signals: Vec::new(),
            shared: Vec::new(),
            calibrations_a: Vec::new(),
            calibrations_b: Vec::new(),
            groups: groups::PageGroups::default(),
        }
    }

    fn calibrations(&self, channel: &str) -> &[String] {
        match channel {
            "A" => &self.calibrations_a,
            "B" => &self.calibrations_b,
            _ => &[],
        }
    }
}

#[derive(Clone)]
struct PageLayout {
    pages: Vec<Page>,
    active: usize,
}

#[derive(Default)]
pub(super) struct PageHistory {
    undo: VecDeque<PageLayout>,
    redo: VecDeque<PageLayout>,
    revision: u64,
}

impl PageHistory {
    fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

fn push_layout(history: &mut VecDeque<PageLayout>, layout: PageLayout) {
    if history.len() >= MAX_PAGE_HISTORY {
        history.pop_front();
    }
    history.push_back(layout);
}

fn validate_calibration_symbols(symbols: &[String]) -> Result<(), String> {
    if symbols.len() > MAX_PAGE_CALIBRATIONS {
        return Err(format!(
            "单页单通道最多 {MAX_PAGE_CALIBRATIONS} 个标定量符号，当前 {} 个",
            symbols.len()
        ));
    }
    let mut seen = HashSet::new();
    for symbol in symbols {
        if symbol.is_empty()
            || symbol.chars().any(|ch| {
                ch.is_whitespace() || ch.is_control() || matches!(ch, '=' | ',' | ';' | '，' | '；')
            })
        {
            return Err(format!("标定量符号无效：{symbol:?}"));
        }
        if !seen.insert(symbol.as_str()) {
            return Err(format!("标定量符号重复：{symbol}"));
        }
    }
    Ok(())
}

impl Workbench {
    fn page_layout(&self) -> PageLayout {
        PageLayout {
            pages: self.pages.clone(),
            active: self.active,
        }
    }

    fn restore_page_layout(&mut self, layout: PageLayout) {
        self.pages = layout.pages;
        self.active = layout.active;
        self.sync_signal_refs();
    }

    pub(super) fn record_page_edit(&mut self) {
        for page in &mut self.pages {
            page.groups.retain_signals(&page.signals);
        }
        let layout = self.page_layout();
        push_layout(&mut self.page_history.undo, layout);
        self.page_history.redo.clear();
        self.page_history.bump();
    }

    /// 撤销最近一次工况页布局或成员编辑，只还原页面元数据、活跃页与引用；
    /// 最后引用移除时已释放的长历史不会恢复。
    pub fn undo_page_edit(&mut self) -> bool {
        let Some(layout) = self.page_history.undo.pop_back() else {
            return false;
        };
        let current = self.page_layout();
        push_layout(&mut self.page_history.redo, current);
        self.restore_page_layout(layout);
        self.page_history.bump();
        true
    }

    /// 重做最近一次撤销的工况页编辑；已释放的长历史不会恢复，只从保留的最后一点继续。
    pub fn redo_page_edit(&mut self) -> bool {
        let Some(layout) = self.page_history.redo.pop_back() else {
            return false;
        };
        let current = self.page_layout();
        push_layout(&mut self.page_history.undo, current);
        self.restore_page_layout(layout);
        self.page_history.bump();
        true
    }

    /// 是否存在可撤销的工况页编辑。
    pub fn can_undo_page_edit(&self) -> bool {
        !self.page_history.undo.is_empty()
    }

    /// 是否存在可重做的工况页编辑。
    pub fn can_redo_page_edit(&self) -> bool {
        !self.page_history.redo.is_empty()
    }

    /// 当前页分组、折叠、排序、选量与共轴状态的缓存版本号。
    pub fn page_group_revision(&self) -> u64 {
        self.page_history.revision
    }

    /// 页名按显示次序排列。
    pub fn page_names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.pages.iter().map(|p| p.name.as_str())
    }

    /// 当前页下标。
    pub fn active_page(&self) -> usize {
        self.active
    }

    /// 新建并切换至空工况页，拒绝空名和重复名称。
    pub fn add_page(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || self.page_names().any(|n| n == name) {
            return false;
        }
        self.record_page_edit();
        self.active = self.pages.len();
        self.pages.push(Page::new(name));
        true
    }

    /// 切换可见信号集，不改变订阅。
    pub fn show_page(&mut self, index: usize) -> bool {
        if index >= self.pages.len() {
            return false;
        }
        self.active = index;
        true
    }

    /// 重命名当前页。
    pub fn rename_page(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty()
            || self
                .pages
                .iter()
                .enumerate()
                .any(|(i, p)| i != self.active && p.name == name)
        {
            return false;
        }
        if self.pages[self.active].name == name {
            return true;
        }
        self.record_page_edit();
        self.pages[self.active].name = name.to_owned();
        true
    }

    /// 移动当前页，继续展示相同内容。
    pub fn move_page(&mut self, index: usize) -> bool {
        if index >= self.pages.len() {
            return false;
        }
        if index == self.active {
            return true;
        }
        self.record_page_edit();
        let page = self.pages.remove(self.active);
        self.pages.insert(index, page);
        self.active = index;
        true
    }

    /// 关闭当前页，至少保留一页。
    pub fn close_page(&mut self) -> bool {
        if self.pages.len() == 1 {
            return false;
        }
        self.record_page_edit();
        self.pages.remove(self.active);
        self.active = self.active.min(self.pages.len() - 1);
        self.sync_signal_refs();
        true
    }

    /// 把当前页选量复制到目标页，目标页已有项不重复加入，共享历史不变。
    pub fn copy_selected_to_page(&mut self, target: usize) -> bool {
        if !self.can_transfer_selection(target) {
            return false;
        }
        if self.pages[self.active]
            .signals
            .iter()
            .all(|id| self.pages[target].signals.contains(id))
        {
            return true;
        }
        self.record_page_edit();
        let selected = self.pages[self.active].signals.clone();
        let target_signals = &mut self.pages[target].signals;
        for id in selected {
            if !target_signals.contains(&id) {
                target_signals.push(id);
            }
        }
        self.sync_signal_refs();
        true
    }

    /// 把当前页选量移动到目标页，目标页已有项不重复加入，共享历史不变。
    pub fn move_selected_to_page(&mut self, target: usize) -> bool {
        if !self.can_transfer_selection(target) {
            return false;
        }
        self.record_page_edit();
        let source = &mut self.pages[self.active];
        let selected = std::mem::take(&mut source.signals);
        source.shared.clear();
        source.groups.retain_signals(&source.signals);
        let target_signals = &mut self.pages[target].signals;
        for id in selected {
            if !target_signals.contains(&id) {
                target_signals.push(id);
            }
        }
        self.sync_signal_refs();
        true
    }

    /// 把单条信号复制或移动到目标页；目标已有项保持顺序，无实际变化返回 false。
    pub fn transfer_signal(&mut self, id: &str, target: usize, move_item: bool) -> bool {
        if target >= self.pages.len() || target == self.active {
            return false;
        }
        if move_item {
            let Some(index) = self.pages[self.active]
                .signals
                .iter()
                .position(|current| current == id)
            else {
                return false;
            };
            self.record_page_edit();
            let source = &mut self.pages[self.active];
            source.signals.remove(index);
            source.shared.retain(|current| current != id);
            source.groups.retain_signals(&source.signals);
            let target_signals = &mut self.pages[target].signals;
            if !target_signals.iter().any(|current| current == id) {
                target_signals.push(id.to_owned());
            }
            self.sync_signal_refs();
            return true;
        }
        let selected = self.pages[self.active]
            .signals
            .iter()
            .any(|current| current == id);
        if !selected && !self.index.contains_key(id) {
            return false;
        }
        if self.pages[target]
            .signals
            .iter()
            .any(|current| current == id)
        {
            return false;
        }
        self.record_page_edit();
        let target_signals = &mut self.pages[target].signals;
        target_signals.push(id.to_owned());
        self.sync_signal_refs();
        true
    }

    fn can_transfer_selection(&self, target: usize) -> bool {
        target < self.pages.len()
            && target != self.active
            && !self.pages[self.active].signals.is_empty()
    }

    /// 当前页显式共轴的成员，未列入的信号保持独立纵轴。
    pub fn shared_members(&self) -> &[String] {
        &self.pages[self.active].shared
    }

    /// 当前页没有任何信号和标定量，允许执行“删除空页”。
    pub fn page_is_empty(&self) -> bool {
        let page = &self.pages[self.active];
        page.signals.is_empty() && page.calibrations_a.is_empty() && page.calibrations_b.is_empty()
    }

    /// 当前页指定通道（A/B）的有序标定量符号；未知通道返回空。
    pub fn page_calibrations(&self, channel: &str) -> &[String] {
        self.pages[self.active].calibrations(channel)
    }

    /// 替换当前页指定通道的有序标定量符号，校验通过后一次生效。
    pub fn set_page_calibrations(
        &mut self,
        channel: &str,
        symbols: Vec<String>,
    ) -> Result<(), String> {
        if !matches!(channel, "A" | "B") {
            return Err(format!("标定通道必须是 A 或 B：{channel}"));
        }
        validate_calibration_symbols(&symbols)?;
        if self.pages[self.active].calibrations(channel) == symbols.as_slice() {
            return Ok(());
        }
        self.record_page_edit();
        let page = &mut self.pages[self.active];
        if channel == "A" {
            page.calibrations_a = symbols;
        } else {
            page.calibrations_b = symbols;
        }
        Ok(())
    }

    /// 切换当前页一条选中信号的共轴归属；未选中的信号不进入共享组。
    pub fn toggle_shared(&mut self, id: &str) -> bool {
        let page = &self.pages[self.active];
        if !page.signals.iter().any(|current| current == id) {
            return false;
        }
        let index = page.shared.iter().position(|current| current == id);
        self.record_page_edit();
        let page = &mut self.pages[self.active];
        if let Some(index) = index {
            page.shared.remove(index);
            return false;
        }
        page.shared.push(id.to_owned());
        true
    }
}

impl Workbench {
    /// 各工况按显示顺序导出，只取对象引用。
    pub fn page_members(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.pages
            .iter()
            .map(|p| (p.name.as_str(), p.signals.as_slice()))
    }

    /// 各工况按显示顺序导出显式共轴成员。
    pub fn page_shared_members(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.pages
            .iter()
            .map(|p| (p.name.as_str(), p.shared.as_slice()))
    }

    /// 各工况按显示顺序导出 A/B 两通道标定量符号。
    pub fn page_calibration_members(&self) -> impl Iterator<Item = (&str, &[String], &[String])> {
        self.pages.iter().map(|p| {
            (
                p.name.as_str(),
                p.calibrations_a.as_slice(),
                p.calibrations_b.as_slice(),
            )
        })
    }

    /// 汇总全部分页在指定通道的首现标定量符号；按页序与页内顺序去重。
    pub fn all_page_calibrations(&self, channel: &str) -> Result<Vec<String>, String> {
        if !matches!(channel, "A" | "B") {
            return Err(format!("标定通道必须是 A 或 B：{channel}"));
        }
        let mut seen = HashSet::new();
        let mut symbols = Vec::new();
        for page in &self.pages {
            for symbol in page.calibrations(channel) {
                if !seen.insert(symbol.as_str()) {
                    continue;
                }
                if seen.len() > MAX_PAGE_CALIBRATIONS {
                    return Err(format!(
                        "全部分页单通道最多 {MAX_PAGE_CALIBRATIONS} 个去重标定量符号，当前 {} 个",
                        seen.len()
                    ));
                }
                symbols.push(symbol.clone());
            }
        }
        Ok(symbols)
    }

    /// 工程可在首次采样前恢复引用，整个布局校验后才生效。
    pub fn restore_pages(
        &mut self,
        entries: Vec<(String, Vec<String>)>,
        active: usize,
    ) -> Result<(), String> {
        self.restore_pages_with_shared(entries, Vec::new(), active)
    }

    /// 校验选量及每页共轴组后才整体恢复；共轴组为空表示该页全部独立。
    pub fn restore_pages_with_shared(
        &mut self,
        entries: Vec<(String, Vec<String>)>,
        shared: Vec<Vec<String>>,
        active: usize,
    ) -> Result<(), String> {
        self.restore_pages_with_shared_and_calibrations(
            entries,
            shared,
            Vec::new(),
            Vec::new(),
            active,
        )
    }

    /// 校验选量、共轴组及两通道标定量后整体恢复；空列表表示该页默认空配置。
    pub fn restore_pages_with_shared_and_calibrations(
        &mut self,
        entries: Vec<(String, Vec<String>)>,
        mut shared: Vec<Vec<String>>,
        mut calibrations_a: Vec<Vec<String>>,
        mut calibrations_b: Vec<Vec<String>>,
        active: usize,
    ) -> Result<(), String> {
        if active >= entries.len() {
            return Err("当前工况页不存在".into());
        }
        if shared.is_empty() {
            shared = vec![Vec::new(); entries.len()];
        } else if shared.len() != entries.len() {
            return Err(format!(
                "共轴组数量与工况页不一致：{} 页，{} 组",
                entries.len(),
                shared.len()
            ));
        }
        if calibrations_a.is_empty() {
            calibrations_a = vec![Vec::new(); entries.len()];
        } else if calibrations_a.len() != entries.len() {
            return Err(format!(
                "通道 A 标定量组数量与工况页不一致：{} 页，{} 组",
                entries.len(),
                calibrations_a.len()
            ));
        }
        if calibrations_b.is_empty() {
            calibrations_b = vec![Vec::new(); entries.len()];
        } else if calibrations_b.len() != entries.len() {
            return Err(format!(
                "通道 B 标定量组数量与工况页不一致：{} 页，{} 组",
                entries.len(),
                calibrations_b.len()
            ));
        }
        let mut names = HashSet::new();
        for (index, ((name, ids), axis)) in entries.iter().zip(&shared).enumerate() {
            if name.trim().is_empty() || name.trim() != name || !names.insert(name) {
                return Err(format!("工况名称无效或重复：{name}"));
            }
            let mut members = HashSet::new();
            if ids
                .iter()
                .any(|id| id.trim().is_empty() || !members.insert(id))
            {
                return Err(format!("工况 {name} 含空白或重复信号"));
            }
            let mut axes = HashSet::new();
            for id in axis {
                if id.trim().is_empty() || !axes.insert(id) {
                    return Err(format!("工况 {name} 含空白或重复共轴成员"));
                }
                if !members.contains(id) {
                    return Err(format!("工况 {name} 的共轴成员 {id} 未选中"));
                }
            }
            validate_calibration_symbols(&calibrations_a[index])
                .map_err(|error| format!("工况 {name} 通道 A {error}"))?;
            validate_calibration_symbols(&calibrations_b[index])
                .map_err(|error| format!("工况 {name} 通道 B {error}"))?;
        }
        self.pages = entries
            .into_iter()
            .enumerate()
            .map(|(index, (name, signals))| Page {
                name,
                signals,
                shared: std::mem::take(&mut shared[index]),
                calibrations_a: std::mem::take(&mut calibrations_a[index]),
                calibrations_b: std::mem::take(&mut calibrations_b[index]),
                groups: groups::PageGroups::default(),
            })
            .collect();
        self.active = active;
        self.page_history.clear();
        self.page_history.bump();
        self.sync_signal_refs();
        Ok(())
    }

    /// 连接变化时清空旧代次数据，保留工况、引用与历史释放状态。
    pub fn reset_stream(&mut self) {
        self.table_generation = self.table_generation.wrapping_add(1);
        self.index.clear();
        self.rows.clear();
        self.breaks.clear();
        self.pending_breaks.clear();
        self.frozen = None;
        self.status = crate::Status::Waiting;
        self.daq = 0;
        self.rejected = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, Point, Raw, Status};

    #[test]
    fn pages_share_one_history_and_keep_separate_order() {
        let mut w = Workbench::new(3.try_into().unwrap());
        let sample = |t| {
            Event::Value(
                "can:rpm".into(),
                Point {
                    time_us: t,
                    raw: Raw::Can(3),
                    value: 3.,
                },
            )
        };
        w.apply(sample(1));
        assert!(w.toggle("can:rpm"));
        assert!(!w.add_page(" 工况 1 "));
        assert!(w.add_page("冷车"));
        assert!(w.selected().is_empty());
        assert!(w.toggle("can:rpm"));
        w.apply(sample(2));
        assert!(w.rename_page("热车"));
        assert!(w.move_page(0));
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["热车", "工况 1"]);
        assert!(!w.show_page(2));
        w.clear();
        assert!(w.close_page());
        assert!(!w.close_page());
        assert_eq!(w.selected(), ["can:rpm"]);
        assert_eq!(w.curve("can:rpm").unwrap().len(), 2);
        assert!(w.table().row(1).is_none());
    }

    fn layout(w: &Workbench) -> Vec<(String, Vec<String>)> {
        w.page_members()
            .map(|(name, signals)| (name.to_owned(), signals.to_vec()))
            .collect()
    }

    fn seed(w: &mut Workbench, ids: &[&str]) {
        for (index, id) in ids.iter().enumerate() {
            w.apply(Event::Value(
                (*id).into(),
                Point {
                    time_us: index as u64,
                    raw: Raw::Can(index as i64),
                    value: index as f64,
                },
            ));
        }
    }

    fn can_point(time_us: u64, value: i32) -> Point {
        Point {
            time_us,
            raw: Raw::Can(i64::from(value)),
            value: f64::from(value),
        }
    }

    fn daq_point(time_us: u64, value: f64) -> Point {
        Point {
            time_us,
            raw: Raw::Daq(value),
            value,
        }
    }

    fn history_times(w: &Workbench, id: &str) -> Vec<u64> {
        w.curve(id)
            .expect("共享历史存在")
            .iter()
            .map(|point| point.time_us)
            .collect()
    }

    #[test]
    fn shared_pages_and_hidden_charts_keep_one_continuous_history() {
        let mut w = Workbench::new(16.try_into().unwrap());
        w.apply(Event::Value("can:rpm".into(), can_point(10, 1000)));
        w.apply(Event::Value("xcp:rpm".into(), daq_point(10, 10.0)));
        assert!(w.toggle("can:rpm"));
        assert!(w.toggle("xcp:rpm"));
        assert!(w.toggle_shared("can:rpm"));
        assert!(w.toggle_shared("xcp:rpm"));

        assert!(w.add_page("对比"));
        assert!(w.toggle("xcp:rpm"));
        assert!(w.toggle("can:rpm"));

        assert!(w.add_page("归档"));
        assert!(w.toggle("can:rpm"));
        assert!(w.toggle("xcp:rpm"));
        assert!(w.toggle_shared("can:rpm"));

        w.apply(Event::Value("can:rpm".into(), can_point(20, 2000)));
        w.apply(Event::Value("xcp:rpm".into(), daq_point(20, 20.0)));
        w.apply(Event::DaqReceived);
        assert_eq!(w.counts(), (1, 0));

        for (page, expected) in [
            (0, ["can:rpm", "xcp:rpm"]),
            (1, ["xcp:rpm", "can:rpm"]),
            (2, ["can:rpm", "xcp:rpm"]),
        ] {
            assert!(w.show_page(page));
            assert_eq!(w.selected(), expected);
            assert_eq!(history_times(&w, "can:rpm"), [10, 20]);
            assert_eq!(history_times(&w, "xcp:rpm"), [10, 20]);
            assert_eq!(w.table().row_count(), 2);
        }

        assert!(w.show_page(2));
        w.remove("xcp:rpm");
        w.clear();
        assert!(w.selected().is_empty());
        assert_eq!(history_times(&w, "can:rpm"), [10, 20]);

        assert!(w.show_page(0));
        assert!(w.close_page());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["对比", "归档"]);
        assert_eq!(w.selected(), ["xcp:rpm", "can:rpm"]);
        assert!(w.shared_members().is_empty());

        w.apply(Event::Value("can:rpm".into(), can_point(30, 3000)));
        w.apply(Event::Value("xcp:rpm".into(), daq_point(30, 30.0)));
        w.apply(Event::DaqReceived);
        assert_eq!(w.counts(), (2, 0));
        assert_eq!(history_times(&w, "can:rpm"), [10, 20, 30]);
        assert_eq!(history_times(&w, "xcp:rpm"), [10, 20, 30]);
        assert_eq!(w.table().row_count(), 2);

        w.set_preview_paused(true);
        w.apply(Event::Value("can:rpm".into(), can_point(40, 4000)));
        w.apply(Event::Value("xcp:rpm".into(), daq_point(40, 40.0)));
        w.apply(Event::DaqReceived);
        assert_eq!(w.counts(), (3, 0));
        assert_eq!(history_times(&w, "can:rpm"), [10, 20, 30]);
        assert_eq!(w.table().row_count(), 2);

        assert!(w.show_page(1));
        assert!(w.selected().is_empty());
        assert!(w.toggle("xcp:rpm"));
        assert!(w.toggle("can:rpm"));
        assert_eq!(history_times(&w, "can:rpm"), [10, 20, 30]);

        w.set_preview_paused(false);
        assert_eq!(history_times(&w, "can:rpm"), [10, 20, 30, 40]);
        assert_eq!(history_times(&w, "xcp:rpm"), [10, 20, 30, 40]);
        assert_eq!(w.table().row_count(), 2);
        assert_eq!(w.counts(), (3, 0));
        assert_eq!(w.selected(), ["xcp:rpm", "can:rpm"]);

        assert!(w.show_page(0));
        assert_eq!(w.selected(), ["xcp:rpm", "can:rpm"]);
        assert_eq!(history_times(&w, "can:rpm"), [10, 20, 30, 40]);
    }

    #[test]
    fn hidden_pages_closed_charts_and_paused_preview_keep_background_capture_running() {
        let mut w = Workbench::new(16.try_into().unwrap());
        w.apply(Event::Value("can:rpm".into(), can_point(10, 1000)));
        w.apply(Event::Value("xcp:rpm".into(), daq_point(10, 10.0)));
        assert!(w.toggle("can:rpm"));
        assert!(w.toggle("xcp:rpm"));
        assert!(w.toggle_shared("can:rpm"));
        assert!(w.toggle_shared("xcp:rpm"));

        assert!(w.add_page("隐藏页"));
        assert!(w.toggle("can:rpm"));
        assert!(w.toggle("xcp:rpm"));
        assert!(w.add_page("空图页"));
        assert!(w.selected().is_empty());
        assert_eq!(w.counts(), (0, 0));

        assert!(w.show_page(1));
        w.clear();
        assert!(w.show_page(2));
        w.apply(Event::Value("can:rpm".into(), can_point(20, 2000)));
        w.apply(Event::Value("xcp:rpm".into(), daq_point(20, 20.0)));
        w.apply(Event::DaqReceived);
        assert_eq!(w.status(), &Status::Live);
        assert_eq!(w.counts(), (1, 0));
        assert_eq!(history_times(&w, "can:rpm"), [10, 20]);
        assert_eq!(history_times(&w, "xcp:rpm"), [10, 20]);

        assert!(w.show_page(0));
        assert_eq!(w.selected(), ["can:rpm", "xcp:rpm"]);
        w.remove("xcp:rpm");
        assert_eq!(w.selected(), ["can:rpm"]);
        assert_eq!(w.shared_members(), ["can:rpm"]);
        w.apply(Event::Value("can:rpm".into(), can_point(30, 3000)));
        w.apply(Event::Value("xcp:rpm".into(), daq_point(30, 30.0)));
        w.apply(Event::DaqReceived);
        assert_eq!(w.counts(), (2, 0));
        assert_eq!(w.table().row_count(), 2);

        w.set_preview_paused(true);
        w.apply(Event::Value("can:rpm".into(), can_point(40, 4000)));
        w.apply(Event::Value("xcp:rpm".into(), daq_point(40, 40.0)));
        w.apply(Event::DaqReceived);
        assert_eq!(w.counts(), (3, 0));
        assert_eq!(history_times(&w, "can:rpm"), [10, 20, 30]);
        assert_eq!(w.table().row(0), Some(("can:rpm", can_point(30, 3000))));
        assert_eq!(w.table().row(1), Some(("xcp:rpm", daq_point(30, 30.0))));

        assert!(w.show_page(1));
        assert!(w.selected().is_empty());
        w.apply(Event::Value("can:rpm".into(), can_point(50, 5000)));
        w.apply(Event::Value("xcp:rpm".into(), daq_point(50, 50.0)));
        w.apply(Event::DaqReceived);
        assert_eq!(w.counts(), (4, 0));
        assert_eq!(history_times(&w, "can:rpm"), [10, 20, 30]);

        assert!(w.show_page(0));
        w.remove("can:rpm");
        assert!(w.selected().is_empty());
        assert!(w.shared_members().is_empty());
        w.apply(Event::Value("can:rpm".into(), can_point(60, 6000)));
        w.apply(Event::Value("xcp:rpm".into(), daq_point(60, 60.0)));
        w.apply(Event::DaqReceived);
        assert_eq!(w.status(), &Status::Live);
        assert_eq!(w.counts(), (5, 0));
        assert_eq!(history_times(&w, "can:rpm"), [30]);
        assert_eq!(history_times(&w, "xcp:rpm"), [30]);

        w.set_preview_paused(false);
        assert_eq!(history_times(&w, "can:rpm"), [60]);
        assert_eq!(history_times(&w, "xcp:rpm"), [60]);
        assert_eq!(w.table().row_count(), 2);
        assert_eq!(w.table().row(0), Some(("can:rpm", can_point(60, 6000))));
        assert_eq!(w.table().row(1), Some(("xcp:rpm", daq_point(60, 60.0))));

        assert!(w.toggle("can:rpm"));
        assert!(w.toggle("xcp:rpm"));
        assert_eq!(w.selected(), ["can:rpm", "xcp:rpm"]);
        assert_eq!(history_times(&w, "can:rpm"), [60]);

        assert!(w.show_page(1));
        assert!(w.selected().is_empty());
        assert!(w.toggle("can:rpm"));
        assert!(w.toggle("xcp:rpm"));
        assert_eq!(history_times(&w, "xcp:rpm"), [60]);
        assert_eq!(w.counts(), (5, 0));
    }

    type PageState = (String, Vec<String>, Vec<String>, Vec<String>, Vec<String>);

    fn state(w: &Workbench) -> (usize, Vec<PageState>) {
        let pages = w
            .page_members()
            .zip(w.page_shared_members())
            .zip(w.page_calibration_members())
            .map(
                |(((name, signals), (_, shared)), (_, calibrations_a, calibrations_b))| {
                    (
                        name.to_owned(),
                        signals.to_vec(),
                        shared.to_vec(),
                        calibrations_a.to_vec(),
                        calibrations_b.to_vec(),
                    )
                },
            )
            .collect();
        (w.active_page(), pages)
    }

    #[test]
    fn copy_selected_to_page_deduplicates_and_preserves_shared_history() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c"]);
        assert!(w.toggle("can:a"));
        assert!(w.toggle("can:b"));
        assert!(w.toggle("can:c"));
        assert!(w.add_page("目标"));
        assert!(w.toggle("can:b"));
        assert!(w.show_page(0));
        assert!(w.copy_selected_to_page(1));
        assert_eq!(
            layout(&w),
            vec![
                (
                    "工况 1".into(),
                    vec!["can:a".into(), "can:b".into(), "can:c".into()]
                ),
                (
                    "目标".into(),
                    vec!["can:b".into(), "can:a".into(), "can:c".into()]
                ),
            ]
        );
        assert_eq!(w.curve("can:a").unwrap().len(), 1);
        assert_eq!(w.table().row_count(), 3);
    }

    #[test]
    fn move_selected_to_page_deduplicates_and_preserves_shared_history() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c", "can:d"]);
        assert!(w.toggle("can:a"));
        assert!(w.toggle("can:b"));
        assert!(w.toggle("can:c"));
        assert!(w.add_page("目标"));
        assert!(w.toggle("can:b"));
        assert!(w.toggle("can:d"));
        assert!(w.show_page(0));
        assert!(w.move_selected_to_page(1));
        assert_eq!(
            layout(&w),
            vec![
                ("工况 1".into(), vec![]),
                (
                    "目标".into(),
                    vec![
                        "can:b".into(),
                        "can:d".into(),
                        "can:a".into(),
                        "can:c".into(),
                    ]
                ),
            ]
        );
        assert_eq!(w.curve("can:a").unwrap().len(), 1);
        assert_eq!(w.table().row_count(), 4);
    }

    #[test]
    fn invalid_page_transfers_leave_all_pages_unchanged() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b"]);
        assert!(w.toggle("can:a"));
        assert!(w.toggle("can:b"));
        assert!(w.add_page("目标"));
        assert!(w.toggle("can:b"));
        assert!(w.show_page(0));
        let before = layout(&w);
        assert!(!w.copy_selected_to_page(0));
        assert!(!w.copy_selected_to_page(2));
        assert!(!w.move_selected_to_page(0));
        assert!(!w.move_selected_to_page(2));
        assert_eq!(layout(&w), before);
        assert!(w.add_page("空页"));
        let before_empty = layout(&w);
        assert!(!w.copy_selected_to_page(0));
        assert!(!w.move_selected_to_page(0));
        assert_eq!(layout(&w), before_empty);
    }

    #[test]
    fn transfer_signal_copies_selected_or_known_and_preserves_target_order() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c"]);
        assert!(w.toggle("can:a"));
        assert!(w.add_page("目标"));
        assert!(w.toggle("can:b"));
        assert!(w.show_page(0));

        assert!(w.transfer_signal("can:c", 1, false));
        assert!(w.transfer_signal("can:a", 1, false));
        assert_eq!(
            layout(&w),
            vec![
                ("工况 1".into(), vec!["can:a".into()]),
                (
                    "目标".into(),
                    vec!["can:b".into(), "can:c".into(), "can:a".into()]
                ),
            ]
        );
        assert_eq!(w.selected(), ["can:a"]);
        assert_eq!(w.table().row_count(), 3);

        let before = layout(&w);
        assert!(!w.transfer_signal("can:a", 1, false));
        assert!(!w.transfer_signal("can:b", 1, false));
        assert!(!w.transfer_signal("missing", 1, false));
        assert!(!w.transfer_signal("can:c", 0, false));
        assert!(!w.transfer_signal("can:c", 2, false));
        assert_eq!(layout(&w), before);
    }

    #[test]
    fn transfer_signal_move_cleans_only_that_shared_member_and_dedupes() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c"]);
        assert!(w.toggle("can:a"));
        assert!(w.toggle("can:b"));
        assert!(w.toggle("can:c"));
        assert!(w.toggle_shared("can:a"));
        assert!(w.toggle_shared("can:b"));
        assert!(w.add_page("目标"));
        assert!(w.toggle("can:b"));
        assert!(w.toggle_shared("can:b"));
        assert!(w.show_page(0));

        assert!(w.transfer_signal("can:a", 1, true));
        assert_eq!(w.selected(), ["can:b", "can:c"]);
        assert_eq!(w.shared_members(), ["can:b"]);
        assert!(w.show_page(1));
        assert_eq!(w.selected(), ["can:b", "can:a"]);
        assert_eq!(w.shared_members(), ["can:b"]);
        assert!(w.show_page(0));

        let before = layout(&w);
        assert!(!w.transfer_signal("can:a", 1, true));
        assert!(!w.transfer_signal("missing", 1, true));
        assert!(!w.transfer_signal("can:c", 0, true));
        assert!(!w.transfer_signal("can:c", 2, true));
        assert_eq!(layout(&w), before);

        assert!(w.transfer_signal("can:b", 1, true));
        assert_eq!(w.selected(), ["can:c"]);
        assert!(w.shared_members().is_empty());
        assert!(w.transfer_signal("can:c", 1, true));
        assert!(w.selected().is_empty());
        assert!(w.show_page(1));
        assert_eq!(w.selected(), ["can:b", "can:a", "can:c"]);
        assert_eq!(w.shared_members(), ["can:b"]);
    }

    #[test]
    fn transfer_signal_leaves_other_pages_and_unsampled_references_intact() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a"]);
        w.restore_pages_with_shared(
            vec![
                ("甲".into(), vec!["can:a".into(), "can:未采样".into()]),
                ("乙".into(), vec!["can:未采样".into()]),
            ],
            vec![
                vec!["can:a".into(), "can:未采样".into()],
                vec!["can:未采样".into()],
            ],
            0,
        )
        .unwrap();

        assert!(w.transfer_signal("can:a", 1, true));
        assert_eq!(w.selected(), ["can:未采样"]);
        assert_eq!(w.shared_members(), ["can:未采样"]);
        assert!(w.show_page(1));
        assert_eq!(w.selected(), ["can:未采样", "can:a"]);
        assert_eq!(w.shared_members(), ["can:未采样"]);

        assert!(w.add_page("丙"));
        assert!(w.show_page(0));
        assert!(w.transfer_signal("can:未采样", 2, false));
        assert_eq!(w.selected(), ["can:未采样"]);
        assert_eq!(w.shared_members(), ["can:未采样"]);
        assert!(w.show_page(2));
        assert_eq!(w.selected(), ["can:未采样"]);
        assert!(w.shared_members().is_empty());
    }

    #[test]
    fn shared_group_requires_selected_members_and_cleans_on_deselect_or_delete() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c", "can:d"]);
        assert!(w.toggle("can:a"));
        assert!(w.toggle("can:b"));
        assert!(w.toggle("can:c"));
        assert!(w.shared_members().is_empty());
        assert!(!w.toggle_shared("can:d"));
        assert!(!w.toggle_shared("missing"));
        assert!(w.shared_members().is_empty());
        assert!(w.toggle_shared("can:b"));
        assert!(w.toggle_shared("can:a"));
        assert_eq!(w.shared_members(), ["can:b", "can:a"]);
        assert!(!w.toggle_shared("can:a"));
        assert_eq!(w.shared_members(), ["can:b"]);

        assert!(!w.toggle("can:b"));
        assert!(w.shared_members().is_empty());
        assert!(w.toggle("can:b"));
        assert!(w.toggle_shared("can:b"));
        w.remove("can:b");
        assert!(w.shared_members().is_empty());

        assert_eq!(w.selected(), ["can:a", "can:c"]);
        assert!(w.toggle_shared("can:a"));
        w.clear();
        assert!(w.selected().is_empty());
        assert!(w.shared_members().is_empty());
    }

    #[test]
    fn shared_groups_are_page_local_and_selection_transfer_cleans_source() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c", "can:d"]);
        assert!(w.toggle("can:a"));
        assert!(w.toggle("can:b"));
        assert!(w.toggle_shared("can:a"));
        assert!(w.toggle_shared("can:b"));
        assert!(w.add_page("目标"));
        assert!(w.toggle("can:c"));
        assert!(w.toggle_shared("can:c"));
        assert_eq!(w.shared_members(), ["can:c"]);
        assert!(w.show_page(0));
        assert_eq!(w.shared_members(), ["can:a", "can:b"]);

        assert!(w.move_selected_to_page(1));
        assert!(w.shared_members().is_empty());
        assert!(w.show_page(1));
        assert_eq!(w.selected(), ["can:c", "can:a", "can:b"]);
        assert_eq!(w.shared_members(), ["can:c"]);

        assert!(w.show_page(0));
        assert!(w.toggle("can:b"));
        assert!(w.toggle("can:d"));
        assert!(w.toggle_shared("can:b"));
        assert!(w.copy_selected_to_page(1));
        assert_eq!(w.shared_members(), ["can:b"]);
        assert!(w.show_page(1));
        assert_eq!(w.shared_members(), ["can:c"]);
    }

    #[test]
    fn restore_shared_validates_all_pages_before_switching() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b"]);
        assert!(w.toggle("can:a"));
        assert!(w.toggle_shared("can:a"));
        let before_names = w.page_names().map(str::to_owned).collect::<Vec<_>>();
        assert!(
            w.restore_pages_with_shared(
                vec![
                    ("甲".into(), vec!["can:a".into()]),
                    ("乙".into(), vec!["can:b".into()]),
                ],
                vec![vec!["can:a".into()], vec!["can:a".into()]],
                0,
            )
            .is_err()
        );
        assert_eq!(
            w.page_names().map(str::to_owned).collect::<Vec<_>>(),
            before_names
        );
        assert_eq!(w.selected(), ["can:a"]);
        assert_eq!(w.shared_members(), ["can:a"]);

        w.restore_pages_with_shared(
            vec![
                ("甲".into(), vec!["can:a".into(), "can:b".into()]),
                ("乙".into(), vec!["can:b".into()]),
            ],
            vec![vec!["can:b".into()], Vec::new()],
            1,
        )
        .unwrap();
        assert!(w.shared_members().is_empty());
        assert!(w.show_page(0));
        assert_eq!(w.shared_members(), ["can:b"]);
        w.restore_pages(vec![("旧页".into(), vec!["can:a".into()])], 0)
            .unwrap();
        assert!(w.shared_members().is_empty());
    }

    #[test]
    fn page_calibrations_keep_channel_order_limits_and_validation() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["A/speed", "B/speed"]);
        assert!(w.page_calibrations("A").is_empty());
        assert!(w.page_calibrations("B").is_empty());
        assert!(w.page_calibrations("C").is_empty());

        w.set_page_calibrations("A", vec!["torque".into(), "speed".into()])
            .unwrap();
        w.set_page_calibrations("B", vec!["rpm".into()]).unwrap();
        assert_eq!(w.page_calibrations("A"), ["torque", "speed"]);
        assert_eq!(w.page_calibrations("B"), ["rpm"]);
        assert!(w.selected().is_empty());
        assert_eq!(w.table().row_count(), 2);
        assert_eq!(w.counts(), (0, 0));
        assert_eq!(w.curve("A/speed").unwrap().len(), 1);

        let before_a = w.page_calibrations("A").to_vec();
        let before_b = w.page_calibrations("B").to_vec();
        assert!(w.set_page_calibrations("C", vec!["x".into()]).is_err());
        assert!(w.set_page_calibrations("A", vec!["".into()]).is_err());
        assert!(w.set_page_calibrations("A", vec!["a b".into()]).is_err());
        assert!(w.set_page_calibrations("A", vec!["a=b".into()]).is_err());
        assert!(
            w.set_page_calibrations("A", vec!["dup".into(), "dup".into()])
                .is_err()
        );
        assert_eq!(w.page_calibrations("A"), before_a.as_slice());
        assert_eq!(w.page_calibrations("B"), before_b.as_slice());

        let max: Vec<String> = (0..256).map(|index| format!("cal_{index}")).collect();
        w.set_page_calibrations("A", max.clone()).unwrap();
        assert_eq!(w.page_calibrations("A").len(), 256);
        let mut over = max;
        over.push("one_too_many".into());
        assert!(w.set_page_calibrations("A", over).is_err());
        assert_eq!(w.page_calibrations("A").len(), 256);

        w.set_page_calibrations("A", Vec::new()).unwrap();
        assert!(w.page_calibrations("A").is_empty());
        assert_eq!(w.page_calibrations("B"), ["rpm"]);
    }

    #[test]
    fn page_calibrations_are_page_local_and_keep_live_history() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["A/rpm", "B/rpm", "can:rpm"]);
        assert!(w.toggle("A/rpm"));
        assert!(w.add_page("高速"));
        w.set_page_calibrations("A", vec!["speed".into()]).unwrap();
        w.set_page_calibrations("B", vec!["torque".into(), "speed".into()])
            .unwrap();
        assert!(w.show_page(0));
        assert!(w.page_calibrations("A").is_empty());
        w.set_page_calibrations("A", vec!["speed".into()]).unwrap();
        w.set_page_calibrations("B", vec!["speed".into()]).unwrap();
        assert_eq!(w.table().row_count(), 3);
        assert_eq!(w.counts(), (0, 0));
        assert_eq!(w.curve("A/rpm").unwrap().len(), 1);
        assert_eq!(w.selected(), ["A/rpm"]);

        assert!(w.move_page(1));
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["高速", "工况 1"]);
        assert_eq!(w.page_calibrations("A"), ["speed"]);
        assert_eq!(w.page_calibrations("B"), ["speed"]);
        assert!(w.show_page(0));
        assert_eq!(w.page_calibrations("B"), ["torque", "speed"]);
        w.reset_stream();
        assert_eq!(w.page_calibrations("A"), ["speed"]);
        assert_eq!(w.page_calibrations("B"), ["torque", "speed"]);
    }

    #[test]
    fn all_page_calibrations_dedupe_in_page_order_and_isolate_channels() {
        let mut w = Workbench::new(8.try_into().unwrap());
        assert_eq!(w.all_page_calibrations("A").unwrap(), Vec::<String>::new());
        assert_eq!(w.all_page_calibrations("B").unwrap(), Vec::<String>::new());
        assert!(w.all_page_calibrations("C").is_err());
        assert!(w.all_page_calibrations("").is_err());

        assert!(w.add_page("第二页"));
        assert!(w.add_page("第三页"));
        assert!(w.show_page(0));
        w.set_page_calibrations("A", vec!["zeta".to_owned(), "alpha".to_owned()])
            .unwrap();
        w.set_page_calibrations("B", vec!["only_b".to_owned()])
            .unwrap();

        assert!(w.show_page(1));
        w.set_page_calibrations("A", vec!["alpha".to_owned(), "beta".to_owned()])
            .unwrap();
        w.set_page_calibrations("B", vec!["gain_b".to_owned()])
            .unwrap();

        assert!(w.show_page(2));
        w.set_page_calibrations("A", vec!["beta".to_owned(), "gamma".to_owned()])
            .unwrap();
        w.set_page_calibrations("B", vec!["gain_b".to_owned(), "other_b".to_owned()])
            .unwrap();

        assert_eq!(
            w.all_page_calibrations("A").unwrap(),
            vec![
                "zeta".to_owned(),
                "alpha".to_owned(),
                "beta".to_owned(),
                "gamma".to_owned()
            ]
        );
        assert_eq!(
            w.all_page_calibrations("B").unwrap(),
            vec![
                "only_b".to_owned(),
                "gain_b".to_owned(),
                "other_b".to_owned()
            ]
        );

        assert!(w.show_page(0));
        w.set_page_calibrations("A", Vec::new()).unwrap();
        w.set_page_calibrations("B", Vec::new()).unwrap();
        assert_eq!(
            w.all_page_calibrations("A").unwrap(),
            vec!["alpha".to_owned(), "beta".to_owned(), "gamma".to_owned()]
        );
        assert_eq!(
            w.all_page_calibrations("B").unwrap(),
            vec!["gain_b".to_owned(), "other_b".to_owned()]
        );

        assert!(w.show_page(1));
        assert!(w.close_page());
        assert_eq!(
            w.all_page_calibrations("A").unwrap(),
            vec!["beta".to_owned(), "gamma".to_owned()]
        );
        assert_eq!(
            w.all_page_calibrations("B").unwrap(),
            vec!["gain_b".to_owned(), "other_b".to_owned()]
        );
    }

    #[test]
    fn all_page_calibrations_track_removal_undo_and_redo() {
        let mut w = Workbench::new(8.try_into().unwrap());
        assert!(w.add_page("第二页"));
        assert!(w.show_page(0));
        w.set_page_calibrations("A", vec!["shared".to_owned(), "first".to_owned()])
            .unwrap();
        assert!(w.show_page(1));
        w.set_page_calibrations("A", vec!["shared".to_owned(), "second".to_owned()])
            .unwrap();
        assert_eq!(
            w.all_page_calibrations("A").unwrap(),
            vec!["shared".to_owned(), "first".to_owned(), "second".to_owned()]
        );

        assert!(w.show_page(0));
        w.set_page_calibrations("A", vec!["shared".to_owned()])
            .unwrap();
        assert_eq!(
            w.all_page_calibrations("A").unwrap(),
            vec!["shared".to_owned(), "second".to_owned()]
        );
        assert!(w.undo_page_edit());
        assert_eq!(
            w.all_page_calibrations("A").unwrap(),
            vec!["shared".to_owned(), "first".to_owned(), "second".to_owned()]
        );
        assert!(w.redo_page_edit());
        assert_eq!(
            w.all_page_calibrations("A").unwrap(),
            vec!["shared".to_owned(), "second".to_owned()]
        );

        assert!(w.show_page(1));
        assert!(w.close_page());
        assert_eq!(
            w.all_page_calibrations("A").unwrap(),
            vec!["shared".to_owned()]
        );
        assert!(w.undo_page_edit());
        assert_eq!(
            w.all_page_calibrations("A").unwrap(),
            vec!["shared".to_owned(), "second".to_owned()]
        );
        assert!(w.redo_page_edit());
        assert_eq!(
            w.all_page_calibrations("A").unwrap(),
            vec!["shared".to_owned()]
        );

        w.set_page_calibrations("A", Vec::new()).unwrap();
        assert_eq!(w.all_page_calibrations("A").unwrap(), Vec::<String>::new());
        assert!(w.undo_page_edit());
        assert_eq!(
            w.all_page_calibrations("A").unwrap(),
            vec!["shared".to_owned()]
        );
        assert!(w.redo_page_edit());
        assert_eq!(w.all_page_calibrations("A").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn all_page_calibrations_reject_union_over_limit() {
        let mut w = Workbench::new(8.try_into().unwrap());
        assert!(w.add_page("第二页"));
        let first: Vec<String> = (0..200).map(|index| format!("cal_{index}")).collect();
        let second: Vec<String> = (200..256).map(|index| format!("cal_{index}")).collect();
        assert!(w.show_page(0));
        w.set_page_calibrations("A", first).unwrap();
        assert!(w.show_page(1));
        w.set_page_calibrations("A", second).unwrap();

        let all = w.all_page_calibrations("A").unwrap();
        assert_eq!(all.len(), 256);
        assert_eq!(all.first().map(String::as_str), Some("cal_0"));
        assert_eq!(all.last().map(String::as_str), Some("cal_255"));
        assert!(w.all_page_calibrations("B").unwrap().is_empty());

        let over: Vec<String> = (200..257).map(|index| format!("cal_{index}")).collect();
        w.set_page_calibrations("A", over).unwrap();
        let error = w.all_page_calibrations("A").unwrap_err();
        assert!(error.contains("256"), "{error}");
        assert!(error.contains("257"), "{error}");

        assert!(w.undo_page_edit());
        assert_eq!(w.all_page_calibrations("A").unwrap().len(), 256);
    }

    #[test]
    fn calibration_restore_is_atomic_and_legacy_restore_clears_it() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["A/rpm"]);
        w.set_page_calibrations("A", vec!["old_a".into()]).unwrap();
        w.set_page_calibrations("B", vec!["old_b".into()]).unwrap();
        assert!(
            w.restore_pages_with_shared_and_calibrations(
                vec![("甲".into(), vec!["A/rpm".into()]), ("乙".into(), vec![]),],
                vec![Vec::new(), Vec::new()],
                vec![vec!["new_a".into()], vec!["dup".into()]],
                vec![Vec::new(), vec!["dup".into(), "dup".into()]],
                1,
            )
            .is_err()
        );
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1"]);
        assert_eq!(w.page_calibrations("A"), ["old_a"]);
        assert_eq!(w.page_calibrations("B"), ["old_b"]);
        assert!(
            w.restore_pages_with_shared_and_calibrations(
                vec![("甲".into(), vec![])],
                Vec::new(),
                vec![Vec::new(), Vec::new()],
                Vec::new(),
                0,
            )
            .is_err()
        );
        assert_eq!(w.page_calibrations("A"), ["old_a"]);
        assert_eq!(w.page_calibrations("B"), ["old_b"]);

        w.restore_pages_with_shared_and_calibrations(
            vec![
                ("甲".into(), vec!["A/rpm".into()]),
                ("乙".into(), vec!["B/rpm".into()]),
            ],
            vec![Vec::new(), Vec::new()],
            vec![vec!["speed".into()], Vec::new()],
            vec![Vec::new(), vec!["torque".into(), "speed".into()]],
            1,
        )
        .unwrap();
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["甲", "乙"]);
        assert_eq!(w.page_calibrations("B"), ["torque", "speed"]);
        assert!(w.page_calibrations("A").is_empty());

        w.restore_pages(vec![("旧页".into(), vec!["A/rpm".into()])], 0)
            .unwrap();
        assert!(w.page_calibrations("A").is_empty());
        assert!(w.page_calibrations("B").is_empty());
    }

    #[test]
    fn failed_page_operations_and_restores_keep_previous_state() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "A/rpm", "B/rpm"]);
        w.restore_pages_with_shared_and_calibrations(
            vec![
                ("低速".into(), vec!["can:a".into(), "A/rpm".into()]),
                (
                    "高速".into(),
                    vec!["can:b".into(), "B/rpm".into(), "can:a".into()],
                ),
            ],
            vec![vec!["can:a".into()], vec!["can:b".into()]],
            vec![vec!["cal_a".into()], vec!["cal_a".into(), "cal_b".into()]],
            vec![Vec::new(), vec!["cal_b".into()]],
            1,
        )
        .unwrap();
        let before = state(&w);
        let counts = w.counts();

        assert!(!w.add_page(""));
        assert!(!w.add_page(" 低速 "));
        assert!(!w.rename_page(""));
        assert!(!w.rename_page(" 低速 "));
        assert!(!w.show_page(2));
        assert!(!w.move_page(2));
        assert!(!w.copy_selected_to_page(1));
        assert!(!w.copy_selected_to_page(2));
        assert!(!w.move_selected_to_page(1));
        assert!(!w.move_selected_to_page(2));
        assert!(!w.transfer_signal("can:a", 1, true));
        assert!(!w.transfer_signal("missing", 0, true));
        assert!(!w.transfer_signal("can:a", 0, false));
        assert!(w.set_page_calibrations("C", vec!["x".into()]).is_err());
        assert!(
            w.set_page_calibrations("A", vec!["dup".into(), "dup".into()])
                .is_err()
        );
        assert_eq!(state(&w), before);

        for (entries, shared, calibrations_a, calibrations_b, active) in [
            (
                vec![
                    ("甲".into(), vec!["can:a".into()]),
                    ("乙".into(), vec!["can:b".into()]),
                ],
                vec![vec!["can:a".into()], vec!["can:a".into()]],
                vec![Vec::new(), Vec::new()],
                vec![Vec::new(), Vec::new()],
                0,
            ),
            (
                vec![
                    ("甲".into(), vec!["can:a".into()]),
                    ("甲".into(), vec!["can:b".into()]),
                ],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                0,
            ),
            (
                vec![("甲".into(), vec!["can:a".into()])],
                Vec::new(),
                vec![vec!["ok".into()], Vec::new()],
                Vec::new(),
                0,
            ),
            (
                vec![("甲".into(), vec!["can:a".into()])],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                1,
            ),
        ] {
            assert!(
                w.restore_pages_with_shared_and_calibrations(
                    entries,
                    shared,
                    calibrations_a,
                    calibrations_b,
                    active,
                )
                .is_err()
            );
            assert_eq!(state(&w), before);
        }
        assert_eq!(w.counts(), counts);
        assert_eq!(w.table().row_count(), 4);
        assert_eq!(w.curve("can:a").unwrap().len(), 1);
    }

    #[test]
    fn undo_and_redo_restore_all_page_edits_atomically() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c", "A/rpm", "B/rpm"]);
        let mut states = vec![state(&w)];

        assert!(w.toggle("can:a"));
        states.push(state(&w));
        assert!(w.toggle("can:b"));
        states.push(state(&w));
        assert!(w.toggle_shared("can:a"));
        states.push(state(&w));
        w.set_page_calibrations("A", vec!["speed".into(), "torque".into()])
            .unwrap();
        states.push(state(&w));
        w.set_page_calibrations("B", vec!["rpm".into()]).unwrap();
        states.push(state(&w));

        assert!(w.add_page("高速"));
        states.push(state(&w));
        assert!(w.toggle("A/rpm"));
        states.push(state(&w));
        assert!(w.toggle("B/rpm"));
        states.push(state(&w));
        assert!(w.toggle_shared("B/rpm"));
        states.push(state(&w));
        w.set_page_calibrations("A", vec!["cal_a".into()]).unwrap();
        states.push(state(&w));

        assert!(w.transfer_signal("B/rpm", 0, false));
        states.push(state(&w));
        assert!(w.transfer_signal("B/rpm", 0, true));
        states.push(state(&w));
        assert!(w.copy_selected_to_page(0));
        states.push(state(&w));

        assert!(w.add_page("冷车"));
        states.push(state(&w));
        assert!(w.toggle("can:c"));
        states.push(state(&w));
        assert!(w.copy_selected_to_page(1));
        states.push(state(&w));
        assert!(w.move_selected_to_page(1));
        states.push(state(&w));

        assert!(w.toggle("can:a"));
        states.push(state(&w));
        w.remove("can:a");
        states.push(state(&w));
        assert!(w.toggle("can:b"));
        states.push(state(&w));
        assert!(w.toggle_shared("can:b"));
        states.push(state(&w));
        assert!(!w.toggle_shared("can:b"));
        states.push(state(&w));

        assert!(w.move_page(0));
        states.push(state(&w));
        assert!(w.rename_page("冷车工况"));
        states.push(state(&w));
        assert!(!w.toggle("can:b"));
        states.push(state(&w));
        assert!(w.toggle("can:c"));
        states.push(state(&w));
        w.clear();
        states.push(state(&w));
        assert!(w.close_page());
        states.push(state(&w));

        let table_rows = w.table().row_count();
        let counts = w.counts();
        assert_eq!(table_rows, 5);
        assert_eq!(counts, (0, 0));

        for expected in states.iter().rev().skip(1) {
            assert!(w.can_undo_page_edit());
            assert!(w.undo_page_edit());
            assert_eq!(&state(&w), expected);
        }
        assert!(!w.can_undo_page_edit());
        assert!(!w.undo_page_edit());
        assert!(w.can_redo_page_edit());
        assert_eq!(&state(&w), &states[0]);
        assert_eq!(w.table().row_count(), table_rows);
        assert_eq!(w.counts(), counts);

        for expected in states.iter().skip(1) {
            assert!(w.can_redo_page_edit());
            assert!(w.redo_page_edit());
            assert_eq!(&state(&w), expected);
        }
        assert!(!w.can_redo_page_edit());
        assert!(!w.redo_page_edit());
        assert_eq!(&state(&w), states.last().unwrap());
        assert_eq!(w.table().row_count(), table_rows);
        assert_eq!(w.counts(), counts);
    }

    #[test]
    fn show_page_is_not_recorded_and_keeps_redo_available() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a"]);
        assert!(w.add_page("目标"));
        assert!(w.toggle("can:a"));
        assert!(w.show_page(0));
        assert!(w.show_page(1));
        assert!(w.show_page(0));

        assert!(w.undo_page_edit());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1", "目标"]);
        assert_eq!(w.active_page(), 1);
        assert!(w.selected().is_empty());

        assert!(w.undo_page_edit());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1"]);
        assert_eq!(w.active_page(), 0);
        assert!(!w.can_undo_page_edit());
        assert!(w.can_redo_page_edit());

        assert!(w.show_page(0));
        assert!(w.can_redo_page_edit());
        assert!(w.redo_page_edit());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1", "目标"]);
        assert_eq!(w.active_page(), 1);
        assert!(w.can_redo_page_edit());
        assert!(w.redo_page_edit());
        // 重做恢复撤销前浏览的页，选量仍归目标页。
        assert_eq!(w.active_page(), 0);
        assert!(w.page_is_empty());
        assert!(w.show_page(1));
        assert_eq!(w.selected(), ["can:a"]);
        assert!(!w.can_redo_page_edit());
    }

    #[test]
    fn failed_and_noop_page_edits_do_not_pollute_history() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b"]);

        assert!(!w.add_page(""));
        assert!(!w.add_page("工况 1"));
        assert!(!w.show_page(1));
        assert!(!w.rename_page(""));
        assert!(!w.move_page(1));
        assert!(!w.close_page());
        assert!(!w.toggle("missing"));
        w.remove("missing");
        w.clear();
        assert!(!w.toggle_shared("can:a"));
        assert!(!w.copy_selected_to_page(1));
        assert!(!w.move_selected_to_page(1));
        assert!(!w.transfer_signal("can:a", 0, false));
        assert!(w.set_page_calibrations("C", vec!["x".into()]).is_err());
        assert!(
            w.set_page_calibrations("A", vec!["bad symbol".into()])
                .is_err()
        );
        assert!(w.set_page_calibrations("A", Vec::new()).is_ok());
        assert!(!w.can_undo_page_edit());
        assert!(!w.can_redo_page_edit());

        assert!(w.toggle("can:a"));
        assert!(w.add_page("目标"));
        assert!(w.undo_page_edit());
        assert!(w.can_undo_page_edit());
        assert!(w.can_redo_page_edit());

        let before = state(&w);
        assert!(!w.add_page("工况 1"));
        assert!(w.rename_page(" 工况 1 "));
        assert!(w.show_page(0));
        assert!(w.move_page(0));
        w.remove("missing");
        assert!(!w.toggle_shared("can:b"));
        assert!(!w.copy_selected_to_page(0));
        assert!(!w.copy_selected_to_page(2));
        assert!(!w.move_selected_to_page(0));
        assert!(!w.move_selected_to_page(2));
        assert!(!w.transfer_signal("can:a", 0, false));
        assert!(!w.transfer_signal("missing", 0, false));
        assert!(w.set_page_calibrations("A", Vec::new()).is_ok());
        assert!(
            w.set_page_calibrations("A", vec!["dup".into(), "dup".into()])
                .is_err()
        );
        assert_eq!(state(&w), before);
        assert!(w.can_undo_page_edit());
        assert!(w.can_redo_page_edit());

        assert!(w.redo_page_edit());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1", "目标"]);
        assert!(!w.can_redo_page_edit());
        assert!(w.undo_page_edit());
        assert!(w.undo_page_edit());
        assert!(!w.can_undo_page_edit());
        w.clear();
        assert!(!w.can_undo_page_edit());

        assert!(w.toggle("can:a"));
        assert!(w.add_page("副本"));
        assert!(w.toggle("can:a"));
        assert!(w.show_page(0));
        let before_copy = state(&w);
        assert!(w.copy_selected_to_page(1));
        assert_eq!(state(&w), before_copy);
        assert!(w.undo_page_edit());
        assert!(w.undo_page_edit());
        assert!(w.undo_page_edit());
        assert!(!w.can_undo_page_edit());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1"]);
        assert!(w.selected().is_empty());
    }

    #[test]
    fn page_history_is_bounded_and_new_edit_discards_redo() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a"]);
        assert!(w.add_page("起始"));
        for index in 0..(MAX_PAGE_HISTORY + 8) {
            assert!(w.rename_page(&format!("p{index}")));
        }
        let final_state = state(&w);

        let mut undone = 0;
        while w.undo_page_edit() {
            undone += 1;
        }
        assert_eq!(undone, MAX_PAGE_HISTORY);
        assert!(!w.can_undo_page_edit());
        assert!(w.can_redo_page_edit());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1", "p7"]);
        assert_eq!(w.active_page(), 1);

        let mut redone = 0;
        while w.redo_page_edit() {
            redone += 1;
        }
        assert_eq!(redone, MAX_PAGE_HISTORY);
        assert_eq!(state(&w), final_state);
        assert!(!w.can_redo_page_edit());

        assert!(w.undo_page_edit());
        assert!(w.can_redo_page_edit());
        assert!(w.rename_page("新名称"));
        assert!(!w.can_redo_page_edit());
        assert!(w.undo_page_edit());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1", "p70"]);
        assert!(w.can_undo_page_edit());
        assert!(w.can_redo_page_edit());
    }

    #[test]
    fn restore_project_clears_page_history() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b"]);
        assert!(w.toggle("can:a"));
        assert!(w.add_page("目标"));
        assert!(w.undo_page_edit());
        assert!(w.can_undo_page_edit());
        assert!(w.can_redo_page_edit());
        let before = state(&w);

        assert!(
            w.restore_pages_with_shared(
                vec![
                    ("甲".into(), vec!["can:a".into()]),
                    ("乙".into(), vec!["can:b".into()]),
                ],
                vec![vec!["can:b".into()]],
                0,
            )
            .is_err()
        );
        assert_eq!(state(&w), before);
        assert!(w.can_undo_page_edit());
        assert!(w.can_redo_page_edit());

        w.restore_pages_with_shared_and_calibrations(
            vec![
                ("甲".into(), vec!["can:a".into()]),
                ("乙".into(), vec!["can:b".into()]),
            ],
            vec![vec!["can:a".into()], Vec::new()],
            vec![vec!["cal_a".into()], Vec::new()],
            vec![Vec::new(), vec!["cal_b".into()]],
            1,
        )
        .unwrap();
        assert!(!w.can_undo_page_edit());
        assert!(!w.can_redo_page_edit());
        assert!(!w.undo_page_edit());
        assert!(!w.redo_page_edit());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["甲", "乙"]);
        assert_eq!(w.active_page(), 1);

        assert!(w.toggle("can:a"));
        assert!(w.can_undo_page_edit());
        w.restore_pages(vec![("旧页".into(), vec!["can:b".into()])], 0)
            .unwrap();
        assert!(!w.can_undo_page_edit());
        assert!(!w.can_redo_page_edit());
    }

    #[test]
    fn undo_redo_preserves_pause_state_and_resumes_released_tail() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c"]);
        assert!(w.toggle("can:a"));
        w.set_preview_paused(true);
        w.apply(Event::Value(
            "can:a".into(),
            Point {
                time_us: 9,
                raw: Raw::Can(9),
                value: 9.,
            },
        ));
        w.apply(Event::DaqReceived);
        let counts = w.counts();
        assert_eq!(counts, (1, 0));

        assert!(w.add_page("目标"));
        assert!(w.toggle("can:b"));
        assert!(w.toggle_shared("can:b"));
        w.set_page_calibrations("A", vec!["cal".into()]).unwrap();
        assert!(w.transfer_signal("can:b", 0, true));

        for _ in 0..6 {
            assert!(w.preview_paused());
            assert_eq!(w.counts(), counts);
            assert_eq!(w.table().row_count(), 3);
            assert_eq!(w.curve("can:a").unwrap().len(), 1);
            assert!(w.undo_page_edit());
        }
        assert!(!w.can_undo_page_edit());
        for _ in 0..6 {
            assert!(w.preview_paused());
            assert_eq!(w.counts(), counts);
            assert_eq!(w.table().row_count(), 3);
            assert_eq!(w.curve("can:a").unwrap().len(), 1);
            assert!(w.redo_page_edit());
        }
        assert!(!w.can_redo_page_edit());
        assert!(w.preview_paused());
        assert_eq!(w.counts(), counts);
        assert_eq!(w.curve("can:a").unwrap().len(), 1);

        w.set_preview_paused(false);
        assert_eq!(history_times(&w, "can:a"), [9]);
        assert_eq!(w.counts(), counts);
        assert_eq!(w.table().row_count(), 3);

        for _ in 0..5 {
            assert!(w.undo_page_edit());
        }
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1"]);
        assert_eq!(w.selected(), ["can:a"]);
        assert!(w.toggle("can:b"));
        assert_eq!(w.curve("can:b").unwrap().len(), 1);
        w.apply(Event::Value("can:b".into(), can_point(10, 10)));
        assert_eq!(history_times(&w, "can:b"), [1, 10]);
    }

    #[test]
    fn closing_last_reference_releases_history_and_resumes_after_undo_redo() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a"]);
        for t in [10, 20, 30] {
            w.apply(Event::Value("can:a".into(), can_point(t, 1)));
        }
        assert_eq!(history_times(&w, "can:a"), [0, 10, 20, 30]);
        assert!(w.toggle("can:a"));
        assert!(w.toggle_shared("can:a"));
        w.apply(Event::Value("can:a".into(), can_point(40, 1)));
        assert_eq!(history_times(&w, "can:a"), [0, 10, 20, 30, 40]);

        assert!(w.add_page("副本"));
        assert!(w.show_page(0));
        assert!(w.copy_selected_to_page(1));
        w.apply(Event::Value("can:a".into(), can_point(50, 1)));
        assert_eq!(history_times(&w, "can:a"), [0, 10, 20, 30, 40, 50]);

        assert!(w.show_page(0));
        w.remove("can:a");
        assert!(w.selected().is_empty());
        assert!(w.shared_members().is_empty());
        w.apply(Event::Value("can:a".into(), can_point(60, 1)));
        assert_eq!(history_times(&w, "can:a"), [0, 10, 20, 30, 40, 50, 60]);

        assert!(w.show_page(1));
        assert!(w.close_page());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1"]);
        assert!(w.selected().is_empty());
        assert_eq!(history_times(&w, "can:a"), [60]);
        assert_eq!(w.table().row(0), Some(("can:a", can_point(60, 1))));

        assert!(w.undo_page_edit());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1", "副本"]);
        assert_eq!(w.selected(), ["can:a"]);
        assert_eq!(history_times(&w, "can:a"), [60]);
        w.apply(Event::Value("can:a".into(), can_point(70, 1)));
        assert_eq!(history_times(&w, "can:a"), [60, 70]);

        assert!(w.redo_page_edit());
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["工况 1"]);
        assert_eq!(history_times(&w, "can:a"), [70]);
        assert!(w.undo_page_edit());
        w.apply(Event::Value("can:a".into(), can_point(80, 1)));
        assert_eq!(history_times(&w, "can:a"), [70, 80]);
    }

    #[test]
    fn move_and_project_restore_track_last_reference_history() {
        let mut w = Workbench::new(8.try_into().unwrap());
        seed(&mut w, &["can:a"]);
        for t in [10, 20] {
            w.apply(Event::Value("can:a".into(), can_point(t, 1)));
        }
        assert!(w.toggle("can:a"));
        assert!(w.add_page("目标"));
        assert!(w.show_page(0));
        assert!(w.transfer_signal("can:a", 1, true));
        assert!(w.selected().is_empty());
        assert_eq!(history_times(&w, "can:a"), [0, 10, 20]);
        w.apply(Event::Value("can:a".into(), can_point(30, 1)));
        assert_eq!(history_times(&w, "can:a"), [0, 10, 20, 30]);

        assert!(w.show_page(1));
        assert!(w.move_selected_to_page(0));
        assert!(w.selected().is_empty());
        assert_eq!(history_times(&w, "can:a"), [0, 10, 20, 30]);
        w.apply(Event::Value("can:a".into(), can_point(40, 1)));
        assert_eq!(history_times(&w, "can:a"), [0, 10, 20, 30, 40]);

        assert!(w.show_page(0));
        w.restore_pages(vec![("改名".into(), vec!["can:a".into()])], 0)
            .unwrap();
        w.apply(Event::Value("can:a".into(), can_point(50, 1)));
        assert_eq!(history_times(&w, "can:a"), [0, 10, 20, 30, 40, 50]);

        assert!(
            w.restore_pages(vec![("坏".into(), vec!["can:a".into(), "can:a".into()])], 0)
                .is_err()
        );
        w.apply(Event::Value("can:a".into(), can_point(60, 1)));
        assert_eq!(history_times(&w, "can:a"), [0, 10, 20, 30, 40, 50, 60]);

        w.restore_pages(vec![("其他".into(), vec!["can:b".into()])], 0)
            .unwrap();
        assert_eq!(w.page_names().collect::<Vec<_>>(), ["其他"]);
        assert_eq!(w.selected(), ["can:b"]);
        assert_eq!(history_times(&w, "can:a"), [60]);
        assert_eq!(w.table().row(0), Some(("can:a", can_point(60, 1))));
        w.apply(Event::Value("can:a".into(), can_point(70, 1)));
        assert_eq!(history_times(&w, "can:a"), [70]);

        w.restore_pages(vec![("恢复".into(), vec!["can:a".into()])], 0)
            .unwrap();
        assert_eq!(w.selected(), ["can:a"]);
        w.apply(Event::Value("can:a".into(), can_point(80, 1)));
        assert_eq!(history_times(&w, "can:a"), [70, 80]);
        assert_eq!(w.table().row(0), Some(("can:a", can_point(80, 1))));
    }

    #[test]
    fn calibration_only_page_is_not_empty_on_either_channel() {
        let mut w = Workbench::new(8.try_into().unwrap());
        for channel in ["A", "B"] {
            assert!(w.page_is_empty());
            w.set_page_calibrations(channel, vec!["gain".into()])
                .unwrap();
            assert!(!w.page_is_empty());
            assert!(w.undo_page_edit());
        }
    }
}
