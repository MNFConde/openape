//! 工况页内的分组、折叠、排序与批量共轴模型。
use super::Page;
use crate::Workbench;
use std::collections::{HashMap, HashSet};

const UNGROUPED: &str = "";

/// 单个分组快照：组名、按页内选量顺序排列的成员、是否折叠。
///
/// 组名为空串时表示未分组，保存时固定位于每页快照末尾。
pub type GroupSnapshot = (String, Vec<String>, bool);

#[derive(Clone, Debug)]
struct GroupMeta {
    name: String,
    collapsed: bool,
}

/// 当前页已选信号的分组状态。成员归属只记录命名组，未分配或指向已删除组的信号
/// 自动归入保留的未分组组，避免与 `Page::signals` 的独立变更失配。
#[derive(Clone, Debug, Default)]
pub(super) struct PageGroups {
    named: Vec<GroupMeta>,
    assignments: HashMap<String, String>,
    ungrouped_collapsed: bool,
}

impl PageGroups {
    fn contains_named(&self, name: &str) -> bool {
        !name.is_empty() && self.named.iter().any(|group| group.name == name)
    }

    fn valid_group(&self, group: &str) -> bool {
        group.is_empty() || self.contains_named(group)
    }

    fn assigned_group(&self, id: &str) -> Option<&str> {
        self.assignments
            .get(id)
            .filter(|group| self.contains_named(group.as_str()))
            .map(String::as_str)
    }

    fn members(&self, group: &str, signals: &[String]) -> Vec<String> {
        if group.is_empty() {
            signals
                .iter()
                .filter(|id| self.assigned_group(id).is_none())
                .cloned()
                .collect()
        } else {
            signals
                .iter()
                .filter(|id| self.assigned_group(id) == Some(group))
                .cloned()
                .collect()
        }
    }

    fn blocks(&self, signals: &[String]) -> Vec<(String, Vec<String>)> {
        let mut blocks: Vec<_> = self
            .named
            .iter()
            .map(|group| (group.name.clone(), self.members(&group.name, signals)))
            .collect();
        blocks.push((UNGROUPED.to_owned(), self.members(UNGROUPED, signals)));
        blocks
    }

    fn snapshots(&self, signals: &[String]) -> Vec<GroupSnapshot> {
        let mut snapshots: Vec<_> = self
            .named
            .iter()
            .map(|group| {
                (
                    group.name.clone(),
                    self.members(&group.name, signals),
                    group.collapsed,
                )
            })
            .collect();
        snapshots.push((
            UNGROUPED.to_owned(),
            self.members(UNGROUPED, signals),
            self.ungrouped_collapsed,
        ));
        snapshots
    }

    fn apply_blocks(&mut self, blocks: &[(String, Vec<String>)]) -> Vec<String> {
        self.assignments.clear();
        let mut signals = Vec::new();
        for (name, members) in blocks {
            if !name.is_empty() {
                for id in members {
                    self.assignments.insert(id.clone(), name.clone());
                }
            }
            signals.extend(members.iter().cloned());
        }
        signals
    }

    fn ordered_signals(&self, signals: &[String]) -> Vec<String> {
        let mut ordered = Vec::with_capacity(signals.len());
        for group in &self.named {
            ordered.extend(
                signals
                    .iter()
                    .filter(|id| self.assigned_group(id) == Some(group.name.as_str()))
                    .cloned(),
            );
        }
        ordered.extend(
            signals
                .iter()
                .filter(|id| self.assigned_group(id).is_none())
                .cloned(),
        );
        ordered
    }

    pub(super) fn retain_signals(&mut self, signals: &[String]) {
        let live: HashSet<&str> = signals.iter().map(String::as_str).collect();
        let groups: HashSet<&str> = self.named.iter().map(|group| group.name.as_str()).collect();
        self.assignments
            .retain(|id, group| live.contains(id.as_str()) && groups.contains(group.as_str()));
    }

    fn collapsed(&self, group: &str) -> Option<bool> {
        if group.is_empty() {
            Some(self.ungrouped_collapsed)
        } else {
            self.named
                .iter()
                .find(|current| current.name == group)
                .map(|current| current.collapsed)
        }
    }
}

fn validate_page_groups(page: &Page, snapshots: &[GroupSnapshot]) -> Result<PageGroups, String> {
    if snapshots.is_empty() {
        return Ok(PageGroups::default());
    }
    let positions: HashMap<&str, usize> = page
        .signals
        .iter()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index))
        .collect();
    let mut groups = PageGroups::default();
    let mut names = HashSet::new();
    let mut members = HashSet::new();
    let mut saw_ungrouped = false;
    for (index, (name, group_members, collapsed)) in snapshots.iter().enumerate() {
        if name.trim() != name {
            return Err(format!("分组名称无效：{name:?}"));
        }
        if name.is_empty() {
            if saw_ungrouped {
                return Err("未分组重复".into());
            }
            if index + 1 != snapshots.len() {
                return Err("未分组必须位于最后".into());
            }
            saw_ungrouped = true;
            groups.ungrouped_collapsed = *collapsed;
        } else {
            if !names.insert(name.as_str()) {
                return Err(format!("分组名称重复：{name}"));
            }
            groups.named.push(GroupMeta {
                name: name.clone(),
                collapsed: *collapsed,
            });
        }
        let mut previous = None;
        for member in group_members {
            if member.trim().is_empty() {
                return Err(format!("分组 {name:?} 含空白成员"));
            }
            let Some(&position) = positions.get(member.as_str()) else {
                return Err(format!("分组 {name:?} 的成员不在当前工况页：{member}"));
            };
            if previous.is_some_and(|last| position <= last) {
                return Err(format!(
                    "分组 {name:?} 的成员顺序与页内选量顺序不一致：{member}"
                ));
            }
            previous = Some(position);
            if !members.insert(member.as_str()) {
                return Err(format!("分组成员重复：{member}"));
            }
            if !name.is_empty() {
                groups.assignments.insert(member.clone(), name.clone());
            }
        }
    }
    if saw_ungrouped && members.len() != page.signals.len() {
        let missing = page
            .signals
            .iter()
            .find(|id| !members.contains(id.as_str()))
            .cloned()
            .unwrap_or_default();
        return Err(format!("未分组快照未覆盖全部选量，缺少：{missing}"));
    }
    Ok(groups)
}

impl Workbench {
    fn validate_page_signal_ids(&self, ids: &[String]) -> Result<(), String> {
        let page = &self.pages[self.active];
        let mut seen = HashSet::new();
        for id in ids {
            if id.trim().is_empty() {
                return Err("信号 ID 不能为空".into());
            }
            if !seen.insert(id.as_str()) {
                return Err(format!("信号重复：{id}"));
            }
            if !page.signals.iter().any(|current| current == id) {
                return Err(format!("信号不在当前工况页：{id}"));
            }
        }
        Ok(())
    }

    /// 当前页的分组视图，按显示顺序返回（组名、成员、是否折叠）。
    ///
    /// 空组名 `""` 表示未分组，固定在末尾且即使为空也返回；成员顺序与当前页
    /// `selected()` 一致。命名空组同样保留，供界面展示与重新分配。
    pub fn page_groups(&self) -> Vec<GroupSnapshot> {
        let page = &self.pages[self.active];
        page.groups.snapshots(&page.signals)
    }

    /// 各工况按显示顺序导出完整分组快照，每页包含未分组 `""` 项。
    pub fn all_page_groups(&self) -> Vec<Vec<GroupSnapshot>> {
        self.pages
            .iter()
            .map(|page| page.groups.snapshots(&page.signals))
            .collect()
    }

    /// 原子恢复各工况分组快照；空外层表示旧工程无分组。
    ///
    /// 每组名称与成员不得重复，成员必须属于对应工况且保持页内选量顺序，
    /// 未分组项只能位于末位且存在时必须覆盖全部选量。校验失败不修改任何页；
    /// 成功恢复不写入页面撤销历史。
    pub fn restore_page_groups(&mut self, groups: Vec<Vec<GroupSnapshot>>) -> Result<(), String> {
        if groups.is_empty() {
            for page in &mut self.pages {
                page.groups = PageGroups::default();
            }
            self.page_history.bump();
            return Ok(());
        }
        if groups.len() != self.pages.len() {
            return Err(format!(
                "分组快照数量与工况页不一致：{} 页，{} 组",
                self.pages.len(),
                groups.len()
            ));
        }
        let mut restored = Vec::with_capacity(groups.len());
        for (page, snapshots) in self.pages.iter().zip(groups) {
            let groups = validate_page_groups(page, &snapshots)
                .map_err(|error| format!("工况 {} 分组无效：{error}", page.name))?;
            restored.push(groups);
        }
        for (page, groups) in self.pages.iter_mut().zip(restored) {
            page.groups = groups;
        }
        self.page_history.bump();
        Ok(())
    }

    /// 当前页信号所属组；未分组返回 `Some("")`，不在当前页返回 `None`。
    pub fn page_group_of(&self, id: &str) -> Option<&str> {
        let page = &self.pages[self.active];
        if !page.signals.iter().any(|current| current == id) {
            return None;
        }
        Some(page.groups.assigned_group(id).unwrap_or(UNGROUPED))
    }

    /// 查询当前页分组的折叠状态；未知分组返回 `None`。
    pub fn page_group_collapsed(&self, group: &str) -> Option<bool> {
        self.pages[self.active].groups.collapsed(group)
    }

    /// 新建空命名组；拒绝空白名、重复名和保留的未分组空名。不改变选量顺序。
    pub fn create_page_group(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || self.pages[self.active].groups.contains_named(name) {
            return false;
        }
        self.record_page_edit();
        self.pages[self.active].groups.named.push(GroupMeta {
            name: name.to_owned(),
            collapsed: false,
        });
        true
    }

    /// 重命名当前页命名组；保留原位置、折叠状态和成员归属。
    pub fn rename_page_group(&mut self, old: &str, new: &str) -> bool {
        let old = old.trim();
        let new = new.trim();
        if old.is_empty() || new.is_empty() {
            return false;
        }
        let groups = &self.pages[self.active].groups;
        if !groups.contains_named(old) {
            return false;
        }
        if old == new {
            return true;
        }
        if groups.contains_named(new) {
            return false;
        }
        self.record_page_edit();
        let groups = &mut self.pages[self.active].groups;
        if let Some(group) = groups.named.iter_mut().find(|group| group.name == old) {
            group.name = new.to_owned();
        }
        for target in groups.assignments.values_mut() {
            if target == old {
                *target = new.to_owned();
            }
        }
        true
    }

    /// 删除当前页命名组，组内成员回到未分组；未分组的折叠状态不受影响。
    pub fn remove_page_group(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || !self.pages[self.active].groups.contains_named(name) {
            return false;
        }
        self.record_page_edit();
        let page = &mut self.pages[self.active];
        page.groups.named.retain(|group| group.name != name);
        page.groups
            .assignments
            .retain(|_, group| group.as_str() != name);
        let ordered = page.groups.ordered_signals(&page.signals);
        page.signals = ordered;
        true
    }

    /// 设置当前页命名组或未分组 `""` 的折叠状态，返回是否发生变化。
    pub fn set_page_group_collapsed(&mut self, group: &str, collapsed: bool) -> bool {
        let Some(current) = self.pages[self.active].groups.collapsed(group) else {
            return false;
        };
        if current == collapsed {
            return false;
        }
        if !group.is_empty() && !self.pages[self.active].groups.contains_named(group) {
            return false;
        }
        self.record_page_edit();
        if group.is_empty() {
            self.pages[self.active].groups.ungrouped_collapsed = collapsed;
        } else if let Some(meta) = self.pages[self.active]
            .groups
            .named
            .iter_mut()
            .find(|meta| meta.name == group)
        {
            meta.collapsed = collapsed;
        }
        true
    }

    /// 精确替换命名组成员，原子校验当前页已选 ID。
    ///
    /// 未列出的原成员回到未分组，列出的 ID 从其他组移入并按 `ids` 顺序排列。
    /// `group` 为空串时把 `ids` 移回未分组，其余未分组信号保留。重复、空白或
    /// 不在当前页的 ID 整批拒绝；无实际变化不记录撤销历史。
    pub fn set_page_group_members(&mut self, group: &str, ids: &[String]) -> Result<(), String> {
        if !self.pages[self.active].groups.valid_group(group) {
            return Err(format!("分组不存在：{group}"));
        }
        self.validate_page_signal_ids(ids)?;
        let page = &self.pages[self.active];
        let mut current = page.groups.clone();
        current.retain_signals(&page.signals);
        let selected: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let mut blocks = current.blocks(&page.signals);
        if group.is_empty() {
            for (name, members) in &mut blocks {
                if !name.is_empty() {
                    members.retain(|id| !selected.contains(id.as_str()));
                }
            }
            if let Some((_, members)) = blocks.last_mut() {
                for id in ids {
                    if !members.iter().any(|current| current == id) {
                        members.push(id.clone());
                    }
                }
            }
        } else {
            let mut released = Vec::new();
            for (name, members) in &mut blocks {
                if name == group {
                    released = members
                        .iter()
                        .filter(|id| !selected.contains(id.as_str()))
                        .cloned()
                        .collect();
                    *members = ids.to_vec();
                } else {
                    members.retain(|id| !selected.contains(id.as_str()));
                }
            }
            if let Some((_, members)) = blocks.last_mut() {
                members.extend(released);
            }
        }
        let mut next = current;
        let next_signals = next.apply_blocks(&blocks);
        if next_signals == page.signals && next.assignments == page.groups.assignments {
            return Ok(());
        }
        self.record_page_edit();
        let page = &mut self.pages[self.active];
        page.groups = next;
        page.signals = next_signals;
        Ok(())
    }

    /// 调整命名组显示顺序；`index` 为命名组区间内下标，未分组恒定末位。
    pub fn move_page_group(&mut self, group: &str, index: usize) -> bool {
        if group.is_empty() {
            return false;
        }
        let groups = &self.pages[self.active].groups;
        let Some(from) = groups
            .named
            .iter()
            .position(|current| current.name == group)
        else {
            return false;
        };
        if index >= groups.named.len() {
            return false;
        }
        if from == index {
            return true;
        }
        self.record_page_edit();
        let page = &mut self.pages[self.active];
        let moved = page.groups.named.remove(from);
        page.groups.named.insert(index, moved);
        let ordered = page.groups.ordered_signals(&page.signals);
        page.signals = ordered;
        true
    }

    /// 按组名排序当前页命名组，未分组恒定末位；同步页内信号顺序。
    pub fn sort_page_groups(&mut self, descending: bool) -> bool {
        let groups = &self.pages[self.active].groups;
        let mut sorted = groups.named.clone();
        if descending {
            sorted.sort_by(|left, right| right.name.cmp(&left.name));
        } else {
            sorted.sort_by(|left, right| left.name.cmp(&right.name));
        }
        if sorted
            .iter()
            .map(|group| &group.name)
            .eq(groups.named.iter().map(|group| &group.name))
        {
            return false;
        }
        self.record_page_edit();
        let page = &mut self.pages[self.active];
        page.groups.named = sorted;
        let ordered = page.groups.ordered_signals(&page.signals);
        page.signals = ordered;
        true
    }

    /// 按信号 ID 排序指定分组的成员，保持组显示顺序并同步页内信号顺序。
    pub fn sort_page_group_members(&mut self, group: &str, descending: bool) -> bool {
        let page = &self.pages[self.active];
        if !page.groups.valid_group(group) {
            return false;
        }
        let mut blocks = page.groups.blocks(&page.signals);
        let Some((_, members)) = blocks.iter_mut().find(|(name, _)| name == group) else {
            return false;
        };
        let before = members.clone();
        if descending {
            members.sort_by(|left, right| right.cmp(left));
        } else {
            members.sort();
        }
        if *members == before {
            return false;
        }
        self.record_page_edit();
        let page = &mut self.pages[self.active];
        let mut next = page.groups.clone();
        page.signals = next.apply_blocks(&blocks);
        page.groups = next;
        true
    }

    /// 按信号 ID 排序每个分组的成员，保持命名组与未分组的显示顺序。
    pub fn sort_page_members(&mut self, descending: bool) -> bool {
        let page = &self.pages[self.active];
        let mut blocks = page.groups.blocks(&page.signals);
        for (_, members) in &mut blocks {
            if descending {
                members.sort_by(|left, right| right.cmp(left));
            } else {
                members.sort();
            }
        }
        let next_signals: Vec<String> = blocks
            .iter()
            .flat_map(|(_, members)| members.iter().cloned())
            .collect();
        if next_signals == page.signals {
            return false;
        }
        self.record_page_edit();
        let page = &mut self.pages[self.active];
        let mut next = page.groups.clone();
        page.signals = next.apply_blocks(&blocks);
        page.groups = next;
        true
    }

    /// 把指定分组（含未分组 `""`）的全部成员并入当前页共轴集合。
    pub fn share_page_group(&mut self, group: &str) -> Result<(), String> {
        let page = &self.pages[self.active];
        if !page.groups.valid_group(group) {
            return Err(format!("分组不存在：{group}"));
        }
        let members = page.groups.members(group, &page.signals);
        self.share_signals(&members)
    }

    /// 把指定分组成员移出当前页共轴集合，其他组的共轴成员保持不变。
    pub fn split_page_group(&mut self, group: &str) -> Result<(), String> {
        let page = &self.pages[self.active];
        if !page.groups.valid_group(group) {
            return Err(format!("分组不存在：{group}"));
        }
        let members = page.groups.members(group, &page.signals);
        self.split_signals(&members)
    }

    /// 批量追加当前页已选信号到共轴集合；重复输入或未选信号整批拒绝。
    pub fn share_signals(&mut self, ids: &[String]) -> Result<(), String> {
        self.validate_page_signal_ids(ids)?;
        let page = &self.pages[self.active];
        if ids
            .iter()
            .all(|id| page.shared.iter().any(|current| current == id))
        {
            return Ok(());
        }
        let mut next = page.shared.clone();
        for id in ids {
            if !next.contains(id) {
                next.push(id.clone());
            }
        }
        self.record_page_edit();
        self.pages[self.active].shared = next;
        Ok(())
    }

    /// 批量移出当前页已选信号的共轴归属，保持其余共轴成员顺序。
    pub fn split_signals(&mut self, ids: &[String]) -> Result<(), String> {
        self.validate_page_signal_ids(ids)?;
        let selected: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let page = &self.pages[self.active];
        if !page.shared.iter().any(|id| selected.contains(id.as_str())) {
            return Ok(());
        }
        let next: Vec<String> = page
            .shared
            .iter()
            .filter(|id| !selected.contains(id.as_str()))
            .cloned()
            .collect();
        self.record_page_edit();
        self.pages[self.active].shared = next;
        Ok(())
    }

    /// 精确设置当前页共轴成员及顺序；空列表清空共轴，非法或未选 ID 整批拒绝。
    pub fn set_shared_members(&mut self, ids: &[String]) -> Result<(), String> {
        self.validate_page_signal_ids(ids)?;
        if self.pages[self.active].shared.as_slice() == ids {
            return Ok(());
        }
        self.record_page_edit();
        self.pages[self.active].shared = ids.to_vec();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, Point, Raw};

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

    fn strings(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    type PageState = (
        Vec<String>,
        Vec<Vec<GroupSnapshot>>,
        Vec<String>,
        Vec<String>,
        Vec<String>,
    );

    fn page_state(w: &Workbench) -> PageState {
        (
            w.page_names().map(str::to_owned).collect(),
            w.all_page_groups(),
            w.selected().to_vec(),
            w.shared_members().to_vec(),
            w.page_calibrations("A").to_vec(),
        )
    }

    #[test]
    fn page_groups_partition_selected_members_and_validate_batch_assignment() {
        let mut w = Workbench::new(16.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c"]);
        assert!(!w.create_page_group(" "));
        assert!(w.create_page_group(" 动力 "));
        assert!(!w.create_page_group("动力"));
        assert_eq!(
            w.page_groups(),
            vec![
                ("动力".into(), Vec::<String>::new(), false),
                ("".into(), Vec::<String>::new(), false)
            ]
        );

        assert!(w.toggle("can:a"));
        assert!(w.toggle("can:b"));
        assert!(w.toggle("can:c"));
        assert_eq!(
            w.page_groups(),
            vec![
                ("动力".into(), Vec::<String>::new(), false),
                ("".into(), strings(&["can:a", "can:b", "can:c"]), false)
            ]
        );
        assert_eq!(w.page_group_of("can:a"), Some(""));
        assert_eq!(w.page_group_of("can:missing"), None);

        w.set_page_group_members("动力", &strings(&["can:c", "can:a"]))
            .unwrap();
        assert_eq!(w.selected(), ["can:c", "can:a", "can:b"]);
        assert_eq!(
            w.page_groups(),
            vec![
                ("动力".into(), strings(&["can:c", "can:a"]), false),
                ("".into(), strings(&["can:b"]), false)
            ]
        );
        assert_eq!(w.page_group_of("can:c"), Some("动力"));
        assert_eq!(w.page_group_of("can:b"), Some(""));

        w.set_page_group_members("动力", &strings(&["can:b"]))
            .unwrap();
        assert_eq!(w.selected(), ["can:b", "can:c", "can:a"]);
        assert_eq!(
            w.page_groups(),
            vec![
                ("动力".into(), strings(&["can:b"]), false),
                ("".into(), strings(&["can:c", "can:a"]), false)
            ]
        );

        w.set_page_group_members("", &strings(&["can:b"])).unwrap();
        assert_eq!(w.selected(), ["can:c", "can:a", "can:b"]);
        assert_eq!(
            w.page_groups(),
            vec![
                ("动力".into(), Vec::<String>::new(), false),
                ("".into(), strings(&["can:c", "can:a", "can:b"]), false)
            ]
        );

        let before = page_state(&w);
        assert_eq!(
            w.set_page_group_members("未知", &strings(&["can:a"])),
            Err("分组不存在：未知".to_owned())
        );
        assert!(
            w.set_page_group_members("动力", &strings(&["can:a", "can:a"]))
                .is_err()
        );
        assert!(
            w.set_page_group_members("动力", &strings(&["can:missing"]))
                .is_err()
        );
        assert!(w.set_page_group_members("动力", &[String::new()]).is_err());
        assert_eq!(page_state(&w), before);

        w.set_page_group_members("动力", &strings(&["can:c", "can:b"]))
            .unwrap();
        w.set_page_group_members("动力", &strings(&["can:b"]))
            .unwrap();
        assert_eq!(w.selected(), ["can:b", "can:a", "can:c"]);
    }

    #[test]
    fn groups_collapse_sort_and_selection_order_are_independent_per_page() {
        let mut w = Workbench::new(16.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "xcp:rpm"]);
        assert!(w.toggle("can:a"));
        assert!(w.toggle("can:b"));
        assert!(w.toggle("xcp:rpm"));
        assert!(w.create_page_group("beta"));
        assert!(w.create_page_group("alpha"));
        w.set_page_group_members("beta", &strings(&["can:b", "can:a"]))
            .unwrap();
        w.set_page_group_members("alpha", &strings(&["xcp:rpm"]))
            .unwrap();
        assert_eq!(w.selected(), ["can:b", "can:a", "xcp:rpm"]);
        assert!(w.set_page_group_collapsed("beta", true));
        assert!(w.set_page_group_collapsed("", true));
        assert!(!w.set_page_group_collapsed("beta", true));
        assert!(!w.set_page_group_collapsed("missing", true));
        assert_eq!(w.page_group_collapsed("beta"), Some(true));
        assert_eq!(w.page_group_collapsed(""), Some(true));
        assert_eq!(w.page_group_collapsed("missing"), None);

        assert!(w.add_page("第二页"));
        assert!(w.toggle("xcp:rpm"));
        assert!(w.toggle("can:a"));
        assert!(w.create_page_group("beta"));
        w.set_page_group_members("beta", &strings(&["can:a"]))
            .unwrap();
        assert_eq!(
            w.page_groups(),
            vec![
                ("beta".into(), strings(&["can:a"]), false),
                ("".into(), strings(&["xcp:rpm"]), false)
            ]
        );
        w.share_page_group("beta").unwrap();
        assert_eq!(w.shared_members(), ["can:a"]);

        assert!(w.show_page(0));
        assert_eq!(
            w.page_groups(),
            vec![
                ("beta".into(), strings(&["can:b", "can:a"]), true),
                ("alpha".into(), strings(&["xcp:rpm"]), false),
                ("".into(), Vec::<String>::new(), true)
            ]
        );
        assert!(w.shared_members().is_empty());
        assert!(w.sort_page_groups(false));
        assert!(!w.sort_page_groups(false));
        assert_eq!(w.selected(), ["xcp:rpm", "can:b", "can:a"]);
        assert!(w.sort_page_group_members("beta", false));
        assert!(!w.sort_page_group_members("beta", false));
        assert_eq!(w.selected(), ["xcp:rpm", "can:a", "can:b"]);
        assert!(!w.sort_page_group_members("alpha", false));
        assert!(w.sort_page_groups(true));
        assert_eq!(w.selected(), ["can:a", "can:b", "xcp:rpm"]);
        assert!(w.move_page_group("beta", 0));
        assert!(w.move_page_group("beta", 0));
        assert!(!w.move_page_group("beta", 2));
        assert!(!w.move_page_group("", 0));
        assert_eq!(w.selected(), ["can:a", "can:b", "xcp:rpm"]);

        assert!(w.create_page_group("empty"));
        assert!(!w.sort_page_group_members("empty", false));
        assert!(!w.sort_page_members(false));
        assert!(w.sort_page_members(true));
        assert!(!w.sort_page_members(true));
        assert!(w.show_page(1));
        assert_eq!(
            w.page_groups()[0],
            ("beta".into(), strings(&["can:a"]), false)
        );
        assert_eq!(w.shared_members(), ["can:a"]);
    }

    #[test]
    fn batch_axis_operations_are_atomic_and_page_local() {
        let mut w = Workbench::new(16.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "xcp:rpm", "A/rpm", "B/rpm"]);
        w.restore_pages(
            vec![
                (
                    "甲".into(),
                    strings(&["can:a", "can:b", "xcp:rpm", "A/rpm", "B/rpm"]),
                ),
                ("乙".into(), strings(&["A/rpm", "B/rpm", "can:a"])),
            ],
            0,
        )
        .unwrap();
        assert!(!w.can_undo_page_edit());
        assert!(w.create_page_group("g1"));
        assert!(w.create_page_group("g2"));
        w.set_page_group_members("g1", &strings(&["can:a", "can:b"]))
            .unwrap();
        w.set_page_group_members("g2", &strings(&["xcp:rpm", "A/rpm"]))
            .unwrap();

        w.share_page_group("g1").unwrap();
        assert_eq!(w.shared_members(), ["can:a", "can:b"]);
        w.share_signals(&strings(&["xcp:rpm", "can:a"])).unwrap();
        assert_eq!(w.shared_members(), ["can:a", "can:b", "xcp:rpm"]);
        w.share_page_group("g2").unwrap();
        assert_eq!(w.shared_members(), ["can:a", "can:b", "xcp:rpm", "A/rpm"]);
        w.split_page_group("g1").unwrap();
        assert_eq!(w.shared_members(), ["xcp:rpm", "A/rpm"]);
        w.share_page_group("").unwrap();
        assert_eq!(w.shared_members(), ["xcp:rpm", "A/rpm", "B/rpm"]);
        w.split_signals(&strings(&["A/rpm", "B/rpm"])).unwrap();
        assert_eq!(w.shared_members(), ["xcp:rpm"]);
        w.set_shared_members(&strings(&["can:b", "A/rpm"])).unwrap();
        assert_eq!(w.shared_members(), ["can:b", "A/rpm"]);
        w.share_signals(&strings(&["can:b"])).unwrap();
        assert_eq!(w.shared_members(), ["can:b", "A/rpm"]);

        let before = page_state(&w);
        assert!(w.share_page_group("missing").is_err());
        assert!(w.split_page_group("missing").is_err());
        assert!(w.share_signals(&strings(&["can:a", "can:a"])).is_err());
        assert!(w.split_signals(&strings(&["can:missing"])).is_err());
        assert!(w.set_shared_members(&strings(&["can:missing"])).is_err());
        w.share_signals(&[]).unwrap();
        w.split_signals(&[]).unwrap();
        assert_eq!(page_state(&w), before);
        assert_eq!(w.table().row_count(), 5);
        assert_eq!(w.counts(), (0, 0));

        assert!(w.show_page(1));
        assert_eq!(
            w.page_groups(),
            vec![("".into(), strings(&["A/rpm", "B/rpm", "can:a"]), false)]
        );
        assert!(w.shared_members().is_empty());
        assert!(w.create_page_group("g1"));
        w.set_page_group_members("g1", &strings(&["A/rpm"]))
            .unwrap();
        w.share_page_group("g1").unwrap();
        assert_eq!(w.shared_members(), ["A/rpm"]);
        assert!(w.show_page(0));
        assert_eq!(w.shared_members(), ["can:b", "A/rpm"]);
    }

    #[test]
    fn all_page_groups_round_trip_and_restore_is_atomic() {
        let mut w = Workbench::new(16.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "xcp:rpm", "A/rpm", "B/rpm"]);
        w.restore_pages(
            vec![
                ("甲".into(), strings(&["can:a", "can:b", "xcp:rpm"])),
                ("乙".into(), strings(&["A/rpm", "B/rpm", "can:a"])),
            ],
            0,
        )
        .unwrap();
        assert!(w.create_page_group("beta"));
        assert!(w.create_page_group("alpha"));
        w.set_page_group_members("beta", &strings(&["can:a", "can:b"]))
            .unwrap();
        w.set_page_group_members("alpha", &strings(&["xcp:rpm"]))
            .unwrap();
        assert!(w.set_page_group_collapsed("beta", true));
        assert!(w.set_page_group_collapsed("", true));
        assert!(w.show_page(1));
        assert!(w.create_page_group("channel"));
        w.set_page_group_members("channel", &strings(&["A/rpm"]))
            .unwrap();
        assert!(w.set_page_group_collapsed("channel", true));
        let snapshot = w.all_page_groups();
        assert_eq!(
            snapshot[0],
            vec![
                ("beta".into(), strings(&["can:a", "can:b"]), true),
                ("alpha".into(), strings(&["xcp:rpm"]), false),
                ("".into(), Vec::<String>::new(), true)
            ]
        );
        assert_eq!(
            snapshot[1],
            vec![
                ("channel".into(), strings(&["A/rpm"]), true),
                ("".into(), strings(&["B/rpm", "can:a"]), false)
            ]
        );

        let pages = w
            .page_members()
            .map(|(name, signals)| (name.to_owned(), signals.to_vec()))
            .collect();
        let mut target = Workbench::new(16.try_into().unwrap());
        target.restore_pages(pages, 0).unwrap();
        assert!(!target.can_undo_page_edit());
        target.restore_page_groups(snapshot.clone()).unwrap();
        assert_eq!(target.all_page_groups(), snapshot);
        assert!(!target.can_undo_page_edit());
        assert_eq!(target.selected(), ["can:a", "can:b", "xcp:rpm"]);
        assert!(target.shared_members().is_empty());

        target.restore_page_groups(Vec::new()).unwrap();
        assert_eq!(
            target.all_page_groups(),
            vec![
                vec![("".into(), strings(&["can:a", "can:b", "xcp:rpm"]), false)],
                vec![("".into(), strings(&["A/rpm", "B/rpm", "can:a"]), false)]
            ]
        );
        assert!(!target.can_undo_page_edit());
        target
            .restore_page_groups(vec![Vec::new(), Vec::new()])
            .unwrap();
        assert_eq!(
            target.all_page_groups(),
            vec![
                vec![("".into(), strings(&["can:a", "can:b", "xcp:rpm"]), false)],
                vec![("".into(), strings(&["A/rpm", "B/rpm", "can:a"]), false)]
            ]
        );

        target.restore_page_groups(snapshot.clone()).unwrap();
        let before = page_state(&target);
        let invalid = vec![
            vec![snapshot[0].clone()],
            vec![
                vec![
                    ("dup".into(), strings(&["can:a"]), false),
                    ("dup".into(), strings(&["can:b"]), false),
                    ("".into(), strings(&["xcp:rpm"]), false),
                ],
                snapshot[1].clone(),
            ],
            vec![
                vec![
                    ("one".into(), strings(&["can:a"]), false),
                    ("two".into(), strings(&["can:a", "can:b"]), false),
                    ("".into(), strings(&["xcp:rpm"]), false),
                ],
                snapshot[1].clone(),
            ],
            vec![
                vec![
                    ("one".into(), strings(&["can:a", "can:missing"]), false),
                    ("".into(), strings(&["can:b", "xcp:rpm"]), false),
                ],
                snapshot[1].clone(),
            ],
            vec![
                vec![
                    ("one".into(), strings(&["can:b", "can:a"]), false),
                    ("".into(), strings(&["xcp:rpm"]), false),
                ],
                snapshot[1].clone(),
            ],
            vec![
                vec![
                    ("".into(), Vec::<String>::new(), false),
                    ("one".into(), strings(&["can:a", "can:b", "xcp:rpm"]), false),
                ],
                snapshot[1].clone(),
            ],
            vec![
                vec![
                    ("one".into(), strings(&["can:a"]), false),
                    ("".into(), strings(&["can:b"]), false),
                ],
                snapshot[1].clone(),
            ],
            vec![
                vec![
                    (" bad".into(), strings(&["can:a"]), false),
                    ("".into(), strings(&["can:b", "xcp:rpm"]), false),
                ],
                snapshot[1].clone(),
            ],
        ];
        for groups in invalid {
            assert!(target.restore_page_groups(groups).is_err());
            assert_eq!(page_state(&target), before);
            assert!(!target.can_undo_page_edit());
        }
    }

    #[test]
    fn copy_move_and_transfer_keep_group_boundaries_and_legacy_restore_resets() {
        let mut w = Workbench::new(16.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c"]);
        w.restore_pages(
            vec![
                ("甲".into(), strings(&["can:a", "can:b"])),
                ("乙".into(), strings(&["can:c"])),
            ],
            0,
        )
        .unwrap();
        assert!(w.create_page_group("源组"));
        w.set_page_group_members("源组", &strings(&["can:a"]))
            .unwrap();
        w.share_signals(&strings(&["can:a"])).unwrap();
        assert!(w.show_page(1));
        assert!(w.create_page_group("目标组"));
        w.set_page_group_members("目标组", &strings(&["can:c"]))
            .unwrap();
        assert!(w.show_page(0));
        assert!(w.copy_selected_to_page(1));
        assert!(w.show_page(1));
        assert_eq!(w.selected(), ["can:c", "can:a", "can:b"]);
        assert_eq!(
            w.page_groups(),
            vec![
                ("目标组".into(), strings(&["can:c"]), false),
                ("".into(), strings(&["can:a", "can:b"]), false)
            ]
        );
        assert!(w.show_page(0));
        assert_eq!(
            w.page_groups(),
            vec![
                ("源组".into(), strings(&["can:a"]), false),
                ("".into(), strings(&["can:b"]), false)
            ]
        );
        assert!(w.transfer_signal("can:b", 1, true));
        assert_eq!(w.selected(), ["can:a"]);
        assert_eq!(
            w.page_groups(),
            vec![
                ("源组".into(), strings(&["can:a"]), false),
                ("".into(), Vec::<String>::new(), false)
            ]
        );
        assert!(w.move_selected_to_page(1));
        assert!(w.selected().is_empty());
        assert_eq!(
            w.page_groups(),
            vec![
                ("源组".into(), Vec::<String>::new(), false),
                ("".into(), Vec::<String>::new(), false)
            ]
        );
        assert!(w.shared_members().is_empty());
        assert!(w.show_page(1));
        assert_eq!(
            w.page_groups(),
            vec![
                ("目标组".into(), strings(&["can:c"]), false),
                ("".into(), strings(&["can:a", "can:b"]), false)
            ]
        );
        assert!(w.shared_members().is_empty());
        w.reset_stream();
        assert_eq!(
            w.page_groups()[0],
            ("目标组".into(), strings(&["can:c"]), false)
        );
        w.restore_pages(vec![("旧页".into(), strings(&["can:a"]))], 0)
            .unwrap();
        assert_eq!(
            w.page_groups(),
            vec![("".into(), strings(&["can:a"]), false)]
        );
    }

    #[test]
    fn undo_redo_restore_groups_collapse_and_shared_axis() {
        let mut w = Workbench::new(16.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c"]);
        w.restore_pages(
            vec![("工况 1".into(), strings(&["can:a", "can:b", "can:c"]))],
            0,
        )
        .unwrap();
        let mut states = vec![page_state(&w)];

        assert!(w.create_page_group("beta"));
        states.push(page_state(&w));
        assert!(w.create_page_group("alpha"));
        states.push(page_state(&w));
        w.set_page_group_members("beta", &strings(&["can:c", "can:a"]))
            .unwrap();
        states.push(page_state(&w));
        w.set_page_group_members("alpha", &strings(&["can:b"]))
            .unwrap();
        states.push(page_state(&w));
        assert!(w.set_page_group_collapsed("beta", true));
        states.push(page_state(&w));
        assert!(w.sort_page_groups(false));
        states.push(page_state(&w));
        assert!(w.move_page_group("beta", 0));
        states.push(page_state(&w));
        w.share_page_group("beta").unwrap();
        states.push(page_state(&w));
        w.split_signals(&strings(&["can:c"])).unwrap();
        states.push(page_state(&w));
        assert!(w.remove_page_group("beta"));
        states.push(page_state(&w));

        let rows = w.table().row_count();
        let counts = w.counts();
        for expected in states.iter().rev().skip(1) {
            assert!(w.undo_page_edit());
            assert_eq!(&page_state(&w), expected);
        }
        assert!(!w.can_undo_page_edit());
        for expected in states.iter().skip(1) {
            assert!(w.redo_page_edit());
            assert_eq!(&page_state(&w), expected);
        }
        assert!(!w.can_redo_page_edit());
        assert_eq!(w.table().row_count(), rows);
        assert_eq!(w.counts(), counts);
    }

    #[test]
    fn noop_group_and_axis_edits_do_not_record_history() {
        let mut w = Workbench::new(16.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b", "can:c"]);
        w.restore_pages(
            vec![("工况 1".into(), strings(&["can:a", "can:b", "can:c"]))],
            0,
        )
        .unwrap();
        assert!(!w.can_undo_page_edit());

        assert!(!w.create_page_group(""));
        assert!(!w.rename_page_group("missing", "x"));
        assert!(!w.rename_page_group("", "x"));
        assert!(!w.remove_page_group("missing"));
        assert!(!w.move_page_group("missing", 0));
        assert!(!w.move_page_group("", 0));
        assert!(!w.set_page_group_collapsed("missing", true));
        assert!(!w.sort_page_groups(false));
        assert!(!w.sort_page_members(false));
        assert!(w.set_page_group_members("missing", &[]).is_err());
        assert!(w.share_page_group("missing").is_err());
        assert!(w.split_page_group("missing").is_err());
        w.share_signals(&[]).unwrap();
        w.split_signals(&[]).unwrap();
        w.set_shared_members(&[]).unwrap();
        assert!(!w.can_undo_page_edit());

        assert!(w.create_page_group("g"));
        assert!(w.set_page_group_collapsed("g", true));
        let created = (
            w.all_page_groups(),
            w.selected().to_vec(),
            w.shared_members().to_vec(),
        );
        assert!(w.rename_page_group("g", " g "));
        assert!(w.move_page_group("g", 0));
        assert!(!w.sort_page_groups(false));
        assert!(!w.sort_page_group_members("g", false));
        w.set_page_group_members("g", &[]).unwrap();
        w.share_signals(&[]).unwrap();
        assert_eq!(
            (
                w.all_page_groups(),
                w.selected().to_vec(),
                w.shared_members().to_vec()
            ),
            created
        );
        assert!(w.undo_page_edit());
        assert!(!w.page_groups()[0].2);
        assert!(w.undo_page_edit());
        assert_eq!(
            w.page_groups(),
            vec![("".into(), strings(&["can:a", "can:b", "can:c"]), false)]
        );
        assert!(!w.can_undo_page_edit());

        let mut axis = Workbench::new(16.try_into().unwrap());
        seed(&mut axis, &["can:a", "can:b"]);
        axis.restore_pages(vec![("工况 1".into(), strings(&["can:a", "can:b"]))], 0)
            .unwrap();
        axis.set_shared_members(&strings(&["can:a", "can:b"]))
            .unwrap();
        axis.share_signals(&strings(&["can:a", "can:b"])).unwrap();
        axis.split_signals(&strings(&["can:a"])).unwrap();
        axis.undo_page_edit();
        assert_eq!(axis.shared_members(), ["can:a", "can:b"]);
        axis.split_signals(&strings(&["can:a"])).unwrap();
        axis.split_signals(&strings(&["can:a"])).unwrap();
        axis.undo_page_edit();
        assert_eq!(axis.shared_members(), ["can:a", "can:b"]);
    }

    #[test]
    fn group_revision_changes_only_after_effective_edits() {
        let mut w = Workbench::new(16.try_into().unwrap());
        seed(&mut w, &["can:a", "can:b"]);
        let initial = w.page_group_revision();
        assert!(!w.toggle("missing"));
        assert_eq!(w.page_group_revision(), initial);

        assert!(w.toggle("can:a"));
        let selected = w.page_group_revision();
        assert!(selected > initial);
        assert!(w.show_page(0));
        assert_eq!(w.page_group_revision(), selected);
        assert!(!w.create_page_group(""));
        assert_eq!(w.page_group_revision(), selected);

        assert!(w.create_page_group("g"));
        let created = w.page_group_revision();
        assert!(created > selected);
        w.set_page_group_members("g", &strings(&["can:a"])).unwrap();
        let assigned = w.page_group_revision();
        assert!(assigned > created);
        axis_revision_checks(&mut w, assigned);

        let before_restore = w.page_group_revision();
        assert!(
            w.restore_page_groups(vec![vec![("bad".into(), strings(&["missing"]), false)]])
                .is_err()
        );
        assert_eq!(w.page_group_revision(), before_restore);
        w.restore_page_groups(Vec::new()).unwrap();
        assert!(w.page_group_revision() > before_restore);
    }

    fn axis_revision_checks(w: &mut Workbench, before: u64) {
        assert!(w.set_page_group_collapsed("g", true));
        let collapsed = w.page_group_revision();
        assert!(collapsed > before);
        assert!(w.share_page_group("g").is_ok());
        assert!(w.page_group_revision() > collapsed);
        let after_share = w.page_group_revision();
        assert!(w.share_page_group("g").is_ok());
        assert_eq!(w.page_group_revision(), after_share);
        assert!(w.undo_page_edit());
        assert!(w.page_group_revision() > after_share);
        let after_undo = w.page_group_revision();
        assert!(w.redo_page_edit());
        assert!(w.page_group_revision() > after_undo);
    }

    #[test]
    fn hidden_chart_keeps_group_shared_axis_and_acquisition_counts() {
        let mut w = Workbench::new(16.try_into().unwrap());
        seed(&mut w, &["A/rpm", "B/rpm", "can:rpm"]);
        w.restore_pages(
            vec![
                ("工况".into(), strings(&["A/rpm", "B/rpm", "can:rpm"])),
                ("复用".into(), strings(&["A/rpm"])),
            ],
            0,
        )
        .unwrap();
        assert!(w.create_page_group("动力"));
        w.set_page_group_members("动力", &strings(&["A/rpm", "B/rpm"]))
            .unwrap();
        w.share_page_group("动力").unwrap();
        let groups = w.page_groups();
        let revision = w.page_group_revision();
        assert!(w.set_chart_hidden(true));
        let before = w.counts();
        let before_a = w.curve("A/rpm").expect("A 历史").len();
        let before_b = w.curve("B/rpm").expect("B 历史").len();

        for (time, a, b) in [(10, 1.0, 2.0), (20, 3.0, 4.0)] {
            w.apply(Event::Value(
                "A/rpm".into(),
                Point {
                    time_us: time,
                    raw: Raw::Daq(a),
                    value: a,
                },
            ));
            w.apply(Event::Value(
                "B/rpm".into(),
                Point {
                    time_us: time,
                    raw: Raw::Daq(b),
                    value: b,
                },
            ));
            w.apply(Event::DaqReceived);
        }

        assert!(w.chart_hidden());
        assert_eq!(w.counts(), (before.0 + 2, before.1));
        assert_eq!(w.curve("A/rpm").expect("A 历史").len(), before_a + 2);
        assert_eq!(w.curve("B/rpm").expect("B 历史").len(), before_b + 2);
        assert_eq!(w.shared_members(), ["A/rpm", "B/rpm"]);
        assert_eq!(w.page_groups(), groups);
        assert_eq!(w.page_group_revision(), revision);
        assert_eq!(w.selected(), ["A/rpm", "B/rpm", "can:rpm"]);

        assert!(w.set_chart_hidden(false));
        assert_eq!(w.shared_members(), ["A/rpm", "B/rpm"]);
        assert_eq!(w.page_group_revision(), revision);
        assert_eq!(
            w.curve("A/rpm")
                .expect("A 历史")
                .back()
                .map(|point| point.time_us),
            Some(20)
        );
    }

    #[test]
    fn hidden_chart_allows_batch_group_sorting_and_keeps_pages_isolated() {
        let mut w = Workbench::new(16.try_into().unwrap());
        seed(
            &mut w,
            &["A/xcp:rpm", "B/xcp:rpm", "can:0x100:rpm", "can:0x200:rpm"],
        );
        w.restore_pages(
            vec![
                (
                    "观测".into(),
                    strings(&["B/xcp:rpm", "can:0x100:rpm", "A/xcp:rpm"]),
                ),
                ("对照".into(), strings(&["A/xcp:rpm", "can:0x200:rpm"])),
            ],
            0,
        )
        .unwrap();
        assert!(w.create_page_group("z_b"));
        w.set_page_group_members("z_b", &strings(&["B/xcp:rpm", "can:0x100:rpm"]))
            .unwrap();
        assert!(w.create_page_group("a_a"));
        w.set_page_group_members("a_a", &strings(&["A/xcp:rpm"]))
            .unwrap();
        assert!(w.show_page(1));
        assert!(w.create_page_group("other"));
        w.set_page_group_members("other", &strings(&["can:0x200:rpm"]))
            .unwrap();
        assert!(w.show_page(0));
        assert!(w.set_chart_hidden(true));

        assert!(w.sort_page_groups(false));
        assert_eq!(w.selected(), ["A/xcp:rpm", "B/xcp:rpm", "can:0x100:rpm"]);
        assert!(w.sort_page_group_members("z_b", true));
        assert_eq!(w.selected(), ["A/xcp:rpm", "can:0x100:rpm", "B/xcp:rpm"]);
        w.share_page_group("z_b").unwrap();
        assert_eq!(w.shared_members(), ["can:0x100:rpm", "B/xcp:rpm"]);
        w.split_page_group("z_b").unwrap();
        assert!(w.shared_members().is_empty());
        assert!(w.set_page_group_collapsed("a_a", true));

        let before = w.counts();
        for id in ["A/xcp:rpm", "B/xcp:rpm", "can:0x100:rpm", "can:0x200:rpm"] {
            w.apply(Event::Value(
                id.into(),
                Point {
                    time_us: 10,
                    raw: Raw::Can(10),
                    value: 10.0,
                },
            ));
        }
        w.apply(Event::DaqReceived);
        assert!(w.chart_hidden());
        assert_eq!(w.counts(), (before.0 + 1, before.1));
        assert_eq!(w.table().row_count(), 4);
        assert_eq!(
            w.curve("A/xcp:rpm")
                .and_then(|history| history.back())
                .map(|point| point.time_us),
            Some(10)
        );
        assert_eq!(
            w.curve("B/xcp:rpm")
                .and_then(|history| history.back())
                .map(|point| point.time_us),
            Some(10)
        );

        assert!(w.show_page(1));
        assert_eq!(
            w.page_groups(),
            vec![
                ("other".into(), strings(&["can:0x200:rpm"]), false),
                ("".into(), strings(&["A/xcp:rpm"]), false)
            ]
        );
        assert!(w.show_page(0));
        assert_eq!(
            w.page_groups(),
            vec![
                ("a_a".into(), strings(&["A/xcp:rpm"]), true),
                (
                    "z_b".into(),
                    strings(&["can:0x100:rpm", "B/xcp:rpm"]),
                    false
                ),
                ("".into(), Vec::<String>::new(), false)
            ]
        );
        assert!(w.shared_members().is_empty());
    }
}
