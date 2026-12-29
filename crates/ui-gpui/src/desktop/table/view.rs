use super::super::WorkspaceModel;
use super::state::SharedState;
use openape_desktop_source::settings::Snapshot;
use std::collections::{HashMap, HashSet};

const UNGROUPED_LABEL: &str = "未分组";
const UNSELECTED_LABEL: &str = "未选信号";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GroupKind {
    Named,
    Ungrouped,
    Unselected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GroupRow {
    pub(super) group: String,
    pub(super) kind: GroupKind,
    pub(super) label: String,
    pub(super) total: usize,
    pub(super) visible: usize,
    pub(super) shared: usize,
    pub(super) collapsed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SignalRow {
    pub(super) id: String,
    pub(super) table_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Row {
    Group(GroupRow),
    Signal(SignalRow),
}

#[derive(Clone, Default, PartialEq, Eq)]
struct SnapshotKey {
    summary_len: usize,
    summary_ptr: usize,
    signals: usize,
    first: Option<(usize, usize, usize, usize, usize, usize)>,
}

#[derive(Default)]
pub(super) struct ViewCache {
    valid: bool,
    page: usize,
    revision: u64,
    query: String,
    total: usize,
    head: Option<String>,
    tail: Option<String>,
    unselected_collapsed: bool,
    snapshot: SnapshotKey,
    rows: Vec<Row>,
}

impl ViewCache {
    pub(super) fn invalidate(&mut self) {
        self.valid = false;
    }
}

pub(super) fn visible_row_count(model: &WorkspaceModel, state: &SharedState) -> usize {
    ensure(model, state);
    state.borrow().view.rows.len()
}

pub(super) fn visible_row(
    model: &WorkspaceModel,
    state: &SharedState,
    index: usize,
) -> Option<Row> {
    ensure(model, state);
    state.borrow().view.rows.get(index).cloned()
}

fn ensure(model: &WorkspaceModel, state: &SharedState) {
    let unselected_collapsed = state.borrow().unselected_collapsed;
    let stale = {
        let state = state.borrow();
        !key_matches(model, &state.view, unselected_collapsed)
    };
    if stale {
        let cache = build_cache(model, unselected_collapsed);
        state.borrow_mut().view = cache;
    }
}

fn key_matches(model: &WorkspaceModel, cache: &ViewCache, unselected_collapsed: bool) -> bool {
    if !cache.valid || cache.unselected_collapsed != unselected_collapsed {
        return false;
    }
    if cache.page != model.data.active_page() || cache.revision != model.data.page_group_revision()
    {
        return false;
    }
    if cache.query != model.signal_filter().trim() {
        return false;
    }
    let table = model.data.table();
    let total = table.row_count();
    if cache.total != total {
        return false;
    }
    if cache.head.as_deref() != table.row(0).map(|(id, _)| id) {
        return false;
    }
    if cache.tail.as_deref()
        != total
            .checked_sub(1)
            .and_then(|index| table.row(index))
            .map(|(id, _)| id)
    {
        return false;
    }
    cache.snapshot == snapshot_key(&model.snapshot)
}

fn build_cache(model: &WorkspaceModel, unselected_collapsed: bool) -> ViewCache {
    let page = model.data.active_page();
    let revision = model.data.page_group_revision();
    let query = model.signal_filter().trim().to_owned();
    let query_lower = query.to_lowercase();
    let table = model.data.table();
    let total = table.row_count();
    let selected = model.data.selected().to_vec();
    let shared = model.data.shared_members().to_vec();
    let groups = model.data.page_groups();
    let snapshot = snapshot_key(&model.snapshot);
    let sampled: HashMap<&str, usize> = (0..total)
        .filter_map(|index| table.row(index).map(|(id, _)| (id, index)))
        .collect();
    let selected_set: HashSet<&str> = selected.iter().map(String::as_str).collect();
    let shared_set: HashSet<&str> = shared.iter().map(String::as_str).collect();
    let mut rows = Vec::new();
    let mut seen = HashSet::new();

    if groups.iter().all(|(name, _, _)| name.is_empty()) {
        for index in 0..total {
            let Some((id, _)) = table.row(index) else {
                continue;
            };
            if query_lower.is_empty() || matches_signal(&model.snapshot, id, &query_lower) {
                rows.push(Row::Signal(SignalRow {
                    id: id.to_owned(),
                    table_index: Some(index),
                }));
            }
        }
    } else {
        for (name, members, collapsed) in groups.iter().filter(|(name, _, _)| !name.is_empty()) {
            let matching: Vec<&String> = members
                .iter()
                .filter(|id| {
                    query_lower.is_empty() || matches_signal(&model.snapshot, id, &query_lower)
                })
                .collect();
            if !query_lower.is_empty() && matching.is_empty() {
                continue;
            }
            let shared_count = members
                .iter()
                .filter(|id| shared_set.contains(id.as_str()))
                .count();
            rows.push(Row::Group(GroupRow {
                group: name.clone(),
                kind: GroupKind::Named,
                label: name.clone(),
                total: members.len(),
                visible: matching.len(),
                shared: shared_count,
                collapsed: *collapsed,
            }));
            if !*collapsed {
                for id in matching {
                    if seen.insert(id.clone()) {
                        rows.push(Row::Signal(SignalRow {
                            id: id.clone(),
                            table_index: sampled.get(id.as_str()).copied(),
                        }));
                    }
                }
            }
            seen.extend(members.iter().cloned());
        }

        if let Some((_, members, collapsed)) = groups.iter().find(|(name, _, _)| name.is_empty()) {
            let matching: Vec<&String> = members
                .iter()
                .filter(|id| {
                    query_lower.is_empty() || matches_signal(&model.snapshot, id, &query_lower)
                })
                .collect();
            if !members.is_empty() && (query_lower.is_empty() || !matching.is_empty()) {
                let shared_count = members
                    .iter()
                    .filter(|id| shared_set.contains(id.as_str()))
                    .count();
                rows.push(Row::Group(GroupRow {
                    group: String::new(),
                    kind: GroupKind::Ungrouped,
                    label: UNGROUPED_LABEL.to_owned(),
                    total: members.len(),
                    visible: matching.len(),
                    shared: shared_count,
                    collapsed: *collapsed,
                }));
                if !*collapsed {
                    for id in matching {
                        if seen.insert(id.clone()) {
                            rows.push(Row::Signal(SignalRow {
                                id: id.clone(),
                                table_index: sampled.get(id.as_str()).copied(),
                            }));
                        }
                    }
                }
                seen.extend(members.iter().cloned());
            }
        }

        let mut unselected_total = 0usize;
        let mut unselected_rows = Vec::new();
        for index in 0..total {
            let Some((id, _)) = table.row(index) else {
                continue;
            };
            if selected_set.contains(id) || seen.contains(id) {
                continue;
            }
            unselected_total += 1;
            if query_lower.is_empty() || matches_signal(&model.snapshot, id, &query_lower) {
                unselected_rows.push((id.to_owned(), index));
            }
        }
        if unselected_total > 0 && (query_lower.is_empty() || !unselected_rows.is_empty()) {
            rows.push(Row::Group(GroupRow {
                group: String::new(),
                kind: GroupKind::Unselected,
                label: UNSELECTED_LABEL.to_owned(),
                total: unselected_total,
                visible: unselected_rows.len(),
                shared: 0,
                collapsed: unselected_collapsed,
            }));
            if !unselected_collapsed {
                rows.extend(unselected_rows.into_iter().map(|(id, table_index)| {
                    Row::Signal(SignalRow {
                        id,
                        table_index: Some(table_index),
                    })
                }));
            }
        }
    }

    ViewCache {
        valid: true,
        page,
        revision,
        query,
        total,
        head: table.row(0).map(|(id, _)| id.to_owned()),
        tail: total
            .checked_sub(1)
            .and_then(|index| table.row(index))
            .map(|(id, _)| id.to_owned()),
        unselected_collapsed,
        snapshot,
        rows,
    }
}

pub(super) fn group_heading(group: &GroupRow, filter_active: bool) -> String {
    let mut heading = if filter_active && group.visible != group.total {
        format!("{} · {}/{} 路", group.label, group.visible, group.total)
    } else {
        format!("{} · {} 路", group.label, group.total)
    };
    if group.shared > 0 {
        heading.push_str(&format!(" · 共轴 {}", group.shared));
    }
    if group.collapsed {
        heading.push_str(" · 已折叠");
    }
    heading
}

fn snapshot_key(snapshot: &Snapshot) -> SnapshotKey {
    let first = snapshot.signals.iter().next().map(|(id, details)| {
        (
            id.as_ptr() as usize,
            id.len(),
            details.alias.as_ptr() as usize,
            details.alias.len(),
            details.unit.as_ptr() as usize,
            details.unit.len(),
        )
    });
    SnapshotKey {
        summary_len: snapshot.summary.len(),
        summary_ptr: snapshot.summary.as_ptr() as usize,
        signals: snapshot.signals.len(),
        first,
    }
}

fn matches_signal(snapshot: &Snapshot, id: &str, query: &str) -> bool {
    if id.to_lowercase().contains(query) {
        return true;
    }
    snapshot.signals.get(id).is_some_and(|details| {
        details.alias.to_lowercase().contains(query) || details.unit.to_lowercase().contains(query)
    })
}
