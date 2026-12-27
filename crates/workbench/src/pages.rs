//! 工况页只保留对共享历史的有序引用。
use crate::Workbench;

pub(super) struct Page {
    name: String,
    pub(super) signals: Vec<String>,
}

impl Page {
    pub(super) fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            signals: Vec::new(),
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
}

impl Workbench {
    /// 各工况按显示顺序导出，只取对象引用。
    pub fn page_members(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.pages
            .iter()
            .map(|p| (p.name.as_str(), p.signals.as_slice()))
    }

    /// 工程可在首次采样前恢复引用，整个布局校验后才生效。
    pub fn restore_pages(
        &mut self,
        entries: Vec<(String, Vec<String>)>,
        active: usize,
    ) -> Result<(), String> {
        use std::collections::HashSet;
        if active >= entries.len() {
            return Err("当前工况页不存在".into());
        }
        let mut names = HashSet::new();
        for (name, ids) in &entries {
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
        }
        self.pages = entries
            .into_iter()
            .map(|(name, signals)| Page { name, signals })
            .collect();
        self.active = active;
        Ok(())
    }

    /// 连接变化时清空旧代次数据，保留工况与引用。
    pub fn reset_stream(&mut self) {
        self.index.clear();
        self.rows.clear();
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
}
