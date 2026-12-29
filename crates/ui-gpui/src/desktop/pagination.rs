use super::WorkspaceModel;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    *,
};
use openape_desktop_source::settings::Snapshot;
use openape_workbench::AccessScope;

#[derive(Default, PartialEq, Eq)]
struct SnapshotKey {
    summary_len: usize,
    summary_ptr: usize,
    signals: usize,
    first: Option<(usize, usize, usize, usize, usize, usize)>,
}

#[derive(Default)]
pub(super) struct FilterCache {
    valid: bool,
    total: usize,
    query: String,
    snapshot: SnapshotKey,
    rows: Vec<usize>,
}

impl FilterCache {
    pub(super) fn invalidate(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shortcut {
    PagePrev,
    PageNext,
    MovePrev,
    MoveNext,
    Rename,
    Undo,
    Redo,
}

fn shortcut_for(keystroke: &Keystroke) -> Option<Shortcut> {
    let modifiers = keystroke.modifiers;
    match keystroke.key.as_str() {
        "f2" if modifiers == Modifiers::default() => Some(Shortcut::Rename),
        "pageup" if modifiers == Modifiers::control() => Some(Shortcut::PagePrev),
        "pagedown" if modifiers == Modifiers::control() => Some(Shortcut::PageNext),
        "up" if modifiers == Modifiers::alt() => Some(Shortcut::MovePrev),
        "down" if modifiers == Modifiers::alt() => Some(Shortcut::MoveNext),
        "z" if modifiers == Modifiers::control() => Some(Shortcut::Undo),
        "z" if modifiers == Modifiers::control_shift() => Some(Shortcut::Redo),
        "y" if modifiers == Modifiers::control() => Some(Shortcut::Redo),
        _ => None,
    }
}

impl Shortcut {
    fn scope(self) -> AccessScope {
        match self {
            Self::PagePrev
            | Self::PageNext
            | Self::MovePrev
            | Self::MoveNext
            | Self::Rename
            | Self::Undo
            | Self::Redo => AccessScope::Local,
        }
    }
}

const RENAME_NOTICE: &str = "正在编辑当前工况名称 · Enter 确认，Tab 离开输入后恢复切页快捷键";

pub(super) struct Pages {
    model: Entity<WorkspaceModel>,
    rename: Entity<InputState>,
    search: Entity<InputState>,
    focus: FocusHandle,
    target: Option<usize>,
    notice: String,
    _model_observer: Subscription,
    _shortcut: Subscription,
    _rename_events: Subscription,
    _search_events: Subscription,
}

impl Pages {
    pub(super) fn new(
        model: Entity<WorkspaceModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let rename = cx.new(|cx| InputState::new(window, cx).placeholder("当前工况的新名称"));
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("按 ID、别名或单位筛选信号"));
        let model_observer = cx.observe(&model, |_, _, cx| cx.notify());
        let shortcut = cx.observe_keystrokes(|this, event, window, cx| {
            if shortcut_for(&event.keystroke) != Some(Shortcut::Rename)
                || window.has_focused_input(cx)
            {
                return;
            }
            if window.has_active_dialog(cx) {
                if this.focus.is_rendered(window) {
                    this.focus_rename(window, cx);
                }
            } else {
                this.open(true, window, cx);
            }
        });
        let rename_events = cx.subscribe_in(
            &rename,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.rename_current(window, cx);
                }
            },
        );
        let search_events = cx.subscribe(&search, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.sync_filter(cx);
                cx.notify();
            }
        });
        Self {
            model,
            rename,
            search,
            focus: cx.focus_handle(),
            target: None,
            notice: String::new(),
            _model_observer: model_observer,
            _shortcut: shortcut,
            _rename_events: rename_events,
            _search_events: search_events,
        }
    }

    pub(super) fn show(panel: Entity<Self>, window: &mut Window, cx: &mut App) {
        if window.has_active_dialog(cx) {
            return;
        }
        panel.update(cx, |panel, cx| panel.open(false, window, cx));
    }

    fn open(&mut self, edit_name: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_page(window, cx);
        self.notice = if edit_name {
            RENAME_NOTICE.to_owned()
        } else {
            String::new()
        };
        self.sync_filter(cx);
        cx.notify();
        let panel = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("工况页与信号分页")
                .width(px(560.))
                .overlay_closable(false)
                .child(panel.clone())
        });
        let root_focus = self.focus.clone();
        let rename = self.rename.clone();
        window.defer(cx, move |window, cx| {
            if !window.has_active_dialog(cx) {
                return;
            }
            if edit_name {
                rename.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.select_all(window, cx);
                });
            } else {
                root_focus.focus(window, cx);
            }
        });
    }

    fn sync_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (active, count, name) = {
            let model = self.model.read(cx);
            let active = model.data.active_page();
            let count = model.data.page_names().len();
            let name = model
                .data
                .page_names()
                .nth(active)
                .unwrap_or_default()
                .to_owned();
            (active, count, name)
        };
        self.rename
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.target = if count > 1 {
            Some((active + 1) % count)
        } else {
            None
        };
    }

    fn restore_layout(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.model.update(cx, |model, cx| {
            let changed = if redo {
                model.data.redo_page_edit()
            } else {
                model.data.undo_page_edit()
            };
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            self.sync_page(window, cx);
            self.notice = if redo {
                "已重做工况编辑"
            } else {
                "已撤销工况编辑"
            }
            .into();
            cx.notify();
        } else {
            self.notice = if redo {
                "没有可重做的工况编辑"
            } else {
                "没有可撤销的工况编辑"
            }
            .into();
            cx.notify();
        }
    }

    fn switch_page(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.model.read(cx).data.page_names().len();
        if count < 2 {
            self.notice = "当前只有一个工况页".into();
            cx.notify();
            return;
        }
        self.model
            .update(cx, |model, cx| model.cycle_page(offset, cx));
        self.sync_page(window, cx);
        let (active, name) = {
            let model = self.model.read(cx);
            let active = model.data.active_page();
            let name = model
                .data
                .page_names()
                .nth(active)
                .unwrap_or_default()
                .to_owned();
            (active, name)
        };
        self.notice = format!("已切换到工况：{name}（{}/{}）", active + 1, count);
        cx.notify();
    }

    fn focus_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rename.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.notice = RENAME_NOTICE.into();
        cx.notify();
    }

    fn handle_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(shortcut) = shortcut_for(&event.keystroke) else {
            return false;
        };
        if window.has_focused_input(cx) {
            return false;
        }
        let scope = shortcut.scope();
        let allowed = self.model.read(cx).access.allows(scope);
        if !allowed {
            let reason = self
                .model
                .read(cx)
                .access
                .restriction_for(scope)
                .unwrap_or_else(|| "当前工况操作不可用".into());
            self.notice = reason;
            cx.notify();
            return true;
        }
        match shortcut {
            Shortcut::PagePrev => self.switch_page(-1, window, cx),
            Shortcut::PageNext => self.switch_page(1, window, cx),
            Shortcut::MovePrev => self.move_current(-1, cx),
            Shortcut::MoveNext => self.move_current(1, cx),
            Shortcut::Rename => self.focus_rename(window, cx),
            Shortcut::Undo => self.restore_layout(false, window, cx),
            Shortcut::Redo => self.restore_layout(true, window, cx),
        }
        true
    }

    fn sync_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_owned();
        self.model.update(cx, |model, cx| {
            if model.signal_filter() != query {
                model.set_signal_filter(&query);
                cx.notify();
            }
        });
    }

    fn rename_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.rename.read(cx).value().to_string();
        let changed = self.model.update(cx, |model, cx| {
            let changed = model.data.rename_page(&name);
            cx.notify();
            changed
        });
        if changed {
            let name = {
                let model = self.model.read(cx);
                let active = model.data.active_page();
                model
                    .data
                    .page_names()
                    .nth(active)
                    .unwrap_or_default()
                    .to_owned()
            };
            self.rename
                .update(cx, |input, cx| input.set_value(name, window, cx));
            self.focus.focus(window, cx);
            self.notice = "已重命名当前工况".into();
        } else {
            self.notice = "名称不能为空或与现有工况重复".into();
        }
        cx.notify();
    }

    fn move_current(&mut self, offset: isize, cx: &mut Context<Self>) {
        let (changed, at_boundary) = self.model.update(cx, |model, cx| {
            let active = model.data.active_page();
            let count = model.data.page_names().len();
            let Some(target) = active.checked_add_signed(offset).filter(|&to| to < count) else {
                return (false, true);
            };
            let changed = model.data.move_page(target);
            cx.notify();
            (changed, false)
        });
        if changed {
            let (active, count) = {
                let model = self.model.read(cx);
                (model.data.active_page(), model.data.page_names().len())
            };
            if count > 1 {
                self.target = Some((active + 1) % count);
            }
            self.notice = if offset < 0 {
                "当前工况已上移"
            } else {
                "当前工况已下移"
            }
            .into();
        } else if at_boundary {
            self.notice = if offset < 0 {
                "已在首个工况"
            } else {
                "已在末尾工况"
            }
            .into();
        } else {
            self.notice = "无法移动当前工况".into();
        }
        cx.notify();
    }

    fn target_page(&self, cx: &App) -> Option<usize> {
        let model = self.model.read(cx);
        let active = model.data.active_page();
        let count = model.data.page_names().len();
        if count < 2 {
            return None;
        }
        self.target
            .filter(|&index| index < count && index != active)
            .or_else(|| (0..count).find(|&index| index != active))
    }

    fn transfer(&mut self, id: &str, move_item: bool, cx: &mut Context<Self>) {
        let Some(target) = self.target_page(cx) else {
            self.notice = "至少需要两个工况页才能跨页复制或移动单条信号".into();
            cx.notify();
            return;
        };
        let target_name = self
            .model
            .read(cx)
            .data
            .page_names()
            .nth(target)
            .unwrap_or_default()
            .to_owned();
        let changed = self.model.update(cx, |model, cx| {
            let changed = model.data.transfer_signal(id, target, move_item);
            cx.notify();
            changed
        });
        let action = if move_item { "移动" } else { "复制" };
        self.notice = if changed {
            format!("已{action} {id} 到 {target_name}")
        } else {
            format!("无法{action} {id} 到 {target_name}")
        };
        cx.notify();
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.sync_filter(cx);
        cx.notify();
    }
}

pub(super) fn filtered_signal_ids(model: &WorkspaceModel) -> Vec<String> {
    refresh_filter_cache(model);
    let cache = model.filter_cache.borrow();
    let table = model.data.table();
    cache
        .rows
        .iter()
        .filter_map(|&index| table.row(index).map(|(id, _)| id.to_owned()))
        .collect()
}

fn refresh_filter_cache(model: &WorkspaceModel) {
    let total = model.data.table().row_count();
    let query = model.signal_filter().trim();
    let snapshot = snapshot_key(&model.snapshot);
    let mut cache = model.filter_cache.borrow_mut();
    if cache.valid && cache.total == total && cache.query == query && cache.snapshot == snapshot {
        return;
    }
    cache.rows.clear();
    if query.is_empty() {
        cache.rows.extend(0..total);
    } else {
        let query = query.to_lowercase();
        let table = model.data.table();
        for index in 0..total {
            if let Some((id, _)) = table.row(index)
                && matches_signal(&model.snapshot, id, &query)
            {
                cache.rows.push(index);
            }
        }
    }
    cache.total = total;
    cache.query = query.to_owned();
    cache.snapshot = snapshot;
    cache.valid = true;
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

impl Render for Pages {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (active, page_names, selected, signals, total_rows, local_allowed) = {
            let model = self.model.read(cx);
            let active = model.data.active_page();
            let page_names: Vec<String> = model.data.page_names().map(str::to_owned).collect();
            let selected = model.selected().to_vec();
            let total_rows = model.data.table().row_count();
            let signals = filtered_signal_ids(model);
            let local_allowed = model.access.allows(AccessScope::Local);
            (
                active,
                page_names,
                selected,
                signals,
                total_rows,
                local_allowed,
            )
        };
        let count = page_names.len();
        let target = self
            .target
            .filter(|&index| index < count && index != active)
            .or_else(|| (0..count).find(|&index| index != active));
        let mut target_buttons = Vec::new();
        for (index, name) in page_names.iter().enumerate() {
            if index == active {
                continue;
            }
            let mut button = Button::new(format!("page-target-{index}"))
                .xsmall()
                .label(name.clone())
                .disabled(!local_allowed);
            button = if Some(index) == target {
                button.primary()
            } else {
                button.ghost()
            };
            let name = name.clone();
            target_buttons.push(
                button
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.target = Some(index);
                        this.notice = format!("目标页：{name}");
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }

        let notice = if self.notice.is_empty() {
            "选择目标页后，可在信号行复制或移动单条。".to_owned()
        } else {
            self.notice.clone()
        };
        let visible_count = signals.len();
        let mut signal_rows = v_flex()
            .id("pagination-signal-list")
            .max_h(px(190.))
            .overflow_y_scroll()
            .gap_1();
        if signals.is_empty() {
            let text = if total_rows == 0 {
                "暂无可分页的观测信号"
            } else {
                "无匹配信号"
            };
            signal_rows = signal_rows.child(div().text_color(theme.muted_foreground).child(text));
        } else {
            for (index, id) in signals.iter().enumerate() {
                let member = selected.iter().any(|current| current == id);
                let copy_id = id.clone();
                let move_id = id.clone();
                signal_rows = signal_rows.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().min_w_0().truncate().child(id.clone()))
                        .when(member, |row| {
                            row.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("本页"),
                            )
                        })
                        .child(
                            Button::new(format!("signal-copy-{index}"))
                                .xsmall()
                                .label("复制")
                                .disabled(!local_allowed)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.transfer(&copy_id, false, cx);
                                })),
                        )
                        .child(
                            Button::new(format!("signal-move-{index}"))
                                .xsmall()
                                .label("移到")
                                .disabled(!local_allowed)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.transfer(&move_id, true, cx);
                                })),
                        ),
                );
            }
        }

        v_flex()
            .gap_2()
            .text_sm()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.handle_shortcut(event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(format!(
                        "当前工况 · {}/{}",
                        active + 1,
                        count
                    )))
                    .child(
                        Button::new("page-up")
                            .xsmall()
                            .label("上移")
                            .tooltip("上移当前工况  Alt+↑")
                            .disabled(!local_allowed)
                            .on_click(cx.listener(|this, _, _, cx| this.move_current(-1, cx))),
                    )
                    .child(
                        Button::new("page-down")
                            .xsmall()
                            .label("下移")
                            .tooltip("下移当前工况  Alt+↓")
                            .disabled(!local_allowed)
                            .on_click(cx.listener(|this, _, _, cx| this.move_current(1, cx))),
                    )
                    .child(
                        Button::new("page-undo")
                            .xsmall()
                            .label("撤销")
                            .tooltip("撤销工况编辑  Ctrl+Z")
                            .disabled(
                                !local_allowed || !self.model.read(cx).data.can_undo_page_edit(),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.restore_layout(false, window, cx)
                            })),
                    )
                    .child(
                        Button::new("page-redo")
                            .xsmall()
                            .label("重做")
                            .tooltip("重做工况编辑  Ctrl+Y / Ctrl+Shift+Z")
                            .disabled(
                                !local_allowed || !self.model.read(cx).data.can_redo_page_edit(),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.restore_layout(true, window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("快捷键：Ctrl+PgUp/PgDn 切页 · F2 重命名 · Alt+↑/↓ 调整顺序 · Ctrl+Z / Ctrl+Y 撤销/重做；输入框聚焦时不响应。"),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.rename).aria_label("工况页名称")),
                    )
                    .child(
                        Button::new("page-rename")
                            .xsmall()
                            .label("重命名")
                            .tooltip("重命名当前工况  F2")
                            .disabled(!local_allowed)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.rename_current(window, cx);
                            })),
                    ),
            )
            .child(if count > 1 {
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("目标页"))
                    .child(h_flex().flex_wrap().gap_1().children(target_buttons))
                    .into_any_element()
            } else {
                div()
                    .text_color(theme.muted_foreground)
                    .child("至少需要两个工况页才能跨页复制或移动单条信号。")
                    .into_any_element()
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.search).aria_label("筛选信号")),
                    )
                    .child(
                        Button::new("clear-filter")
                            .xsmall()
                            .label("清除筛选")
                            .disabled(!local_allowed)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_filter(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("匹配 {visible_count} / {total_rows} 路")),
            )
            .child(signal_rows)
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(notice),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::shortcut_for;
    use gpui::Keystroke;
    use openape_workbench::{Access, AccessScope};

    #[test]
    fn page_shortcuts_stay_local_when_device_access_is_blocked() {
        for source in [
            "f2",
            "ctrl-pageup",
            "ctrl-pagedown",
            "alt-up",
            "alt-down",
            "ctrl-z",
            "ctrl-shift-z",
            "ctrl-y",
        ] {
            let shortcut =
                shortcut_for(&Keystroke::parse(source).expect("测试键位")).expect("工况快捷键");
            assert_eq!(shortcut.scope(), AccessScope::Local, "{source}");
        }
        assert!(shortcut_for(&Keystroke::parse("shift-f2").expect("测试键位")).is_none());
        for access in [
            Access::Unknown,
            Access::Held("cli:alice@instance-1".into(), 17),
        ] {
            assert!(access.allows(AccessScope::Local));
        }
    }
}
