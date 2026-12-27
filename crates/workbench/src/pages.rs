//! 工况页只保留对共享历史的有序引用。
use crate::Workbench;

pub(super) struct Page {
    name: String,
    pub(super) signals: Vec<String>,
    pub(super) shared: Vec<String>,
}

impl Page {
    pub(super) fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            signals: Vec::new(),
            shared: Vec::new(),
        }
    }
}

impl Workbench {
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
        self.pages[self.active].name = name.to_owned();
        true
    }

    /// 移动当前页，继续展示相同内容。
    pub fn move_page(&mut self, index: usize) -> bool {
        if index >= self.pages.len() {
            return false;
        }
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
        self.pages.remove(self.active);
        self.active = self.active.min(self.pages.len() - 1);
        true
    }

    /// 把当前页选量复制到目标页，目标页已有项不重复加入，共享历史不变。
    pub fn copy_selected_to_page(&mut self, target: usize) -> bool {
        if !self.can_transfer_selection(target) {
            return false;
        }
        let selected = self.pages[self.active].signals.clone();
        let target_signals = &mut self.pages[target].signals;
        for id in selected {
            if !target_signals.contains(&id) {
                target_signals.push(id);
            }
        }
        true
    }

    /// 把当前页选量移动到目标页，目标页已有项不重复加入，共享历史不变。
    pub fn move_selected_to_page(&mut self, target: usize) -> bool {
        if !self.can_transfer_selection(target) {
            return false;
        }
        let selected = std::mem::take(&mut self.pages[self.active].signals);
        self.pages[self.active].shared.clear();
        let target_signals = &mut self.pages[target].signals;
        for id in selected {
            if !target_signals.contains(&id) {
                target_signals.push(id);
            }
        }
        true
    }

    /// 把单条信号复制或移动到目标页；目标已有项保持顺序，无实际变化返回 false。
    pub fn transfer_signal(&mut self, id: &str, target: usize, move_item: bool) -> bool {
        if target >= self.pages.len() || target == self.active {
            return false;
        }
        if move_item {
            let source = &mut self.pages[self.active];
            let Some(index) = source.signals.iter().position(|current| current == id) else {
                return false;
            };
            source.signals.remove(index);
            source.shared.retain(|current| current != id);
            let target_signals = &mut self.pages[target].signals;
            if !target_signals.iter().any(|current| current == id) {
                target_signals.push(id.to_owned());
            }
            return true;
        }
        let selected = self.pages[self.active]
            .signals
            .iter()
            .any(|current| current == id);
        if !selected && !self.index.contains_key(id) {
            return false;
        }
        let target_signals = &mut self.pages[target].signals;
        if target_signals.iter().any(|current| current == id) {
            return false;
        }
        target_signals.push(id.to_owned());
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

    /// 切换当前页一条选中信号的共轴归属；未选中的信号不进入共享组。
    pub fn toggle_shared(&mut self, id: &str) -> bool {
        let page = &mut self.pages[self.active];
        if !page.signals.iter().any(|current| current == id) {
            return false;
        }
        if let Some(index) = page.shared.iter().position(|current| current == id) {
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
        mut shared: Vec<Vec<String>>,
        active: usize,
    ) -> Result<(), String> {
        use std::collections::HashSet;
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
        let mut names = HashSet::new();
        for ((name, ids), axis) in entries.iter().zip(&shared) {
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
        }
        self.pages = entries
            .into_iter()
            .zip(shared)
            .map(|((name, signals), shared)| Page {
                name,
                signals,
                shared,
            })
            .collect();
        self.active = active;
        Ok(())
    }

    /// 连接变化时清空旧代次数据，保留工况与引用。
    pub fn reset_stream(&mut self) {
        self.index.clear();
        self.rows.clear();
        self.frozen = None;
        self.status = crate::Status::Waiting;
        self.daq = 0;
        self.rejected = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, Point, Raw};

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
}
