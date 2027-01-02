use super::super::WorkspaceModel;
use super::state::SharedState;
use gpui::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    *,
};

struct GroupCache {
    revision: u64,
    page: usize,
    groups: Vec<(String, Vec<String>, bool)>,
    selected: Vec<String>,
    shared: Vec<String>,
}

pub(super) struct GroupManager {
    model: Entity<WorkspaceModel>,
    state: SharedState,
    new_name: Entity<InputState>,
    rename: Entity<InputState>,
    notice: String,
    cache: Option<GroupCache>,
    _model_observer: Subscription,
    _new_events: Subscription,
    _rename_events: Subscription,
}

impl GroupManager {
    pub(super) fn new(
        model: Entity<WorkspaceModel>,
        state: SharedState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let new_name = cx.new(|cx| InputState::new(window, cx).placeholder("新分组名称"));
        let rename = cx.new(|cx| InputState::new(window, cx).placeholder("目标组的新名称"));
        let model_observer = cx.observe(&model, |_, _, cx| cx.notify());
        let new_events = cx.subscribe_in(
            &new_name,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.create_group(window, cx);
                }
            },
        );
        let rename_events = cx.subscribe_in(
            &rename,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.rename_group(window, cx);
                }
            },
        );
        Self {
            model,
            state,
            new_name,
            rename,
            notice: String::new(),
            cache: None,
            _model_observer: model_observer,
            _new_events: new_events,
            _rename_events: rename_events,
        }
    }

    pub(super) fn show(panel: Entity<Self>, window: &mut Window, cx: &mut App) {
        if window.has_active_dialog(cx) {
            return;
        }
        panel.update(cx, |panel, cx| {
            panel.cache = None;
            panel.notice.clear();
            panel.sync_cache(cx);
            cx.notify();
        });
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("页内分组与共轴")
                .width(px(700.))
                .overlay_closable(false)
                .child(panel.clone())
        });
    }

    fn sync_cache(&mut self, cx: &mut Context<Self>) {
        let (page, revision) = {
            let model = self.model.read(cx);
            (model.data.active_page(), model.data.page_group_revision())
        };
        let stale = self
            .cache
            .as_ref()
            .is_none_or(|cache| cache.page != page || cache.revision != revision);
        if !stale {
            return;
        }
        let (groups, selected, shared) = {
            let model = self.model.read(cx);
            (
                model.data.page_groups(),
                model.selected().to_vec(),
                model.data.shared_members().to_vec(),
            )
        };
        self.reconcile_target(&groups);
        self.cache = Some(GroupCache {
            revision,
            page,
            groups,
            selected,
            shared,
        });
    }

    fn reconcile_target(&self, groups: &[(String, Vec<String>, bool)]) {
        let active = self.state.borrow().active_group.clone();
        if !active.is_empty() && !groups.iter().any(|(name, _, _)| name == &active) {
            self.state.borrow_mut().active_group.clear();
        }
    }

    fn active_group(&self, groups: &[(String, Vec<String>, bool)]) -> String {
        let active = self.state.borrow().active_group.clone();
        if active.is_empty() || groups.iter().any(|(name, _, _)| name == &active) {
            active
        } else {
            String::new()
        }
    }

    fn set_notice(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        let message = message.into();
        self.notice = message.clone();
        self.model.update(cx, |model, cx| {
            model.notice = message;
            cx.notify();
        });
        cx.notify();
    }

    fn select_target(&mut self, group: &str, cx: &mut Context<Self>) {
        self.state.borrow_mut().active_group = group.to_owned();
        let label = if group.is_empty() { "未分组" } else { group };
        self.notice = format!("目标组：{label}");
        cx.notify();
    }

    fn create_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.set_notice("请输入分组名称", cx);
            return;
        }
        let created = self.model.update(cx, |model, cx| {
            let created = model.data.create_page_group(&name);
            cx.notify();
            created
        });
        if created {
            self.state.borrow_mut().active_group = name.clone();
            self.new_name
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.set_notice(format!("已新建分组“{name}”"), cx);
        } else {
            self.set_notice("分组名称为空或与现有分组重复", cx);
        }
    }

    fn rename_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let groups = self.current_groups(cx);
        let active = self.active_group(&groups);
        if active.is_empty() {
            self.set_notice("请先选择命名分组", cx);
            return;
        }
        let new_name = self.rename.read(cx).value().trim().to_owned();
        if new_name.is_empty() {
            self.set_notice("请输入新分组名称", cx);
            return;
        }
        let renamed = self.model.update(cx, |model, cx| {
            let renamed = model.data.rename_page_group(&active, &new_name);
            cx.notify();
            renamed
        });
        if renamed {
            self.state.borrow_mut().active_group = new_name.clone();
            self.rename
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.set_notice(format!("已重命名分组为“{new_name}”"), cx);
        } else {
            self.set_notice("分组不存在、名称为空或与现有分组重复", cx);
        }
    }

    fn remove_group(&mut self, cx: &mut Context<Self>) {
        let groups = self.current_groups(cx);
        let active = self.active_group(&groups);
        if active.is_empty() {
            self.set_notice("不能删除未分组", cx);
            return;
        }
        let removed = self.model.update(cx, |model, cx| {
            let removed = model.data.remove_page_group(&active);
            cx.notify();
            removed
        });
        if removed {
            self.state.borrow_mut().active_group.clear();
            self.set_notice(format!("已删除分组“{active}”，成员回到未分组"), cx);
        } else {
            self.set_notice("分组不存在", cx);
        }
    }

    fn move_group(&mut self, group: &str, offset: isize, cx: &mut Context<Self>) {
        let groups = self.current_groups(cx);
        if group.is_empty() {
            self.set_notice("未分组固定在末尾", cx);
            return;
        }
        let active = group.to_owned();
        self.state.borrow_mut().active_group = active.clone();
        let named: Vec<&String> = groups
            .iter()
            .filter(|(name, _, _)| !name.is_empty())
            .map(|(name, _, _)| name)
            .collect();
        let Some(index) = named.iter().position(|name| **name == active) else {
            self.set_notice("分组不存在", cx);
            return;
        };
        let Some(target) = index
            .checked_add_signed(offset)
            .filter(|index| *index < named.len())
        else {
            self.set_notice(
                if offset < 0 {
                    "已在组首"
                } else {
                    "已在组尾"
                },
                cx,
            );
            return;
        };
        let moved = self.model.update(cx, |model, cx| {
            let moved = model.data.move_page_group(&active, target);
            cx.notify();
            moved
        });
        if moved {
            self.set_notice(
                if offset < 0 {
                    format!("分组“{active}”已上移")
                } else {
                    format!("分组“{active}”已下移")
                },
                cx,
            );
        } else {
            self.set_notice("无法移动分组", cx);
        }
    }

    fn toggle_collapsed(&mut self, group: &str, collapsed: bool, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.data.set_page_group_collapsed(group, collapsed);
            cx.notify();
        });
        cx.notify();
    }

    fn assign_selected(&mut self, cx: &mut Context<Self>) {
        let groups = self.current_groups(cx);
        let active = self.active_group(&groups);
        let selected = self.model.read(cx).selected().to_vec();
        if selected.is_empty() {
            self.set_notice("请先在表格中选择信号", cx);
            return;
        }
        let result = self.model.update(cx, |model, cx| {
            let result = if active.is_empty() {
                model.data.set_page_group_members("", &selected)
            } else {
                let mut members = model
                    .data
                    .page_groups()
                    .into_iter()
                    .find(|(name, _, _)| name == &active)
                    .map(|(_, members, _)| members)
                    .unwrap_or_default();
                for id in &selected {
                    if !members.contains(id) {
                        members.push(id.clone());
                    }
                }
                model.data.set_page_group_members(&active, &members)
            };
            cx.notify();
            result
        });
        match result {
            Ok(()) => {
                let label = if active.is_empty() {
                    "未分组"
                } else {
                    active.as_str()
                };
                self.set_notice(format!("已选 {} 路加入{label}", selected.len()), cx);
            }
            Err(error) => self.set_notice(format!("分组失败 · {error}"), cx),
        }
    }

    fn unassign_selected(&mut self, cx: &mut Context<Self>) {
        let selected = self.model.read(cx).selected().to_vec();
        if selected.is_empty() {
            self.set_notice("请先在表格中选择信号", cx);
            return;
        }
        let result = self.model.update(cx, |model, cx| {
            let result = model.data.set_page_group_members("", &selected);
            cx.notify();
            result
        });
        match result {
            Ok(()) => self.set_notice(format!("已选 {} 路移回未分组", selected.len()), cx),
            Err(error) => self.set_notice(format!("移回未分组失败 · {error}"), cx),
        }
    }

    fn clear_group(&mut self, group: &str, cx: &mut Context<Self>) {
        let result = self.model.update(cx, |model, cx| {
            let result = model.data.set_page_group_members(group, &[]);
            cx.notify();
            result
        });
        match result {
            Ok(()) => self.set_notice(format!("已清空分组“{group}”，成员回到未分组"), cx),
            Err(error) => self.set_notice(format!("清空分组失败 · {error}"), cx),
        }
    }

    fn share_group(&mut self, group: &str, cx: &mut Context<Self>) {
        let (ids, result) = self.model.update(cx, |model, cx| {
            let ids = model
                .data
                .page_groups()
                .into_iter()
                .find(|(name, _, _)| name == group)
                .map(|(_, members, _)| members)
                .unwrap_or_default();
            let result = model.data.share_page_group(group);
            cx.notify();
            (ids, result)
        });
        self.finish_share(result, &ids, "已按组共轴", cx);
    }

    fn split_group(&mut self, group: &str, cx: &mut Context<Self>) {
        let (ids, before, result) = self.model.update(cx, |model, cx| {
            let ids = model
                .data
                .page_groups()
                .into_iter()
                .find(|(name, _, _)| name == group)
                .map(|(_, members, _)| members)
                .unwrap_or_default();
            let before = model.data.shared_members().len();
            let result = model.data.split_page_group(group);
            cx.notify();
            (ids, before, result)
        });
        self.finish_split(result, &ids, before, "已拆轴本组", cx);
    }

    fn share_selected(&mut self, cx: &mut Context<Self>) {
        let ids = self.model.read(cx).selected().to_vec();
        if ids.is_empty() {
            self.set_notice("请先在表格中选择信号", cx);
            return;
        }
        let result = self.model.update(cx, |model, cx| {
            let result = model.data.share_signals(&ids);
            cx.notify();
            result
        });
        self.finish_share(result, &ids, "已选共轴", cx);
    }

    fn split_selected(&mut self, cx: &mut Context<Self>) {
        let ids = self.model.read(cx).selected().to_vec();
        if ids.is_empty() {
            self.set_notice("请先在表格中选择信号", cx);
            return;
        }
        let before = self.model.read(cx).data.shared_members().len();
        let result = self.model.update(cx, |model, cx| {
            let result = model.data.split_signals(&ids);
            cx.notify();
            result
        });
        self.finish_split(result, &ids, before, "已选拆轴", cx);
    }

    fn finish_share(
        &mut self,
        result: Result<(), String>,
        ids: &[String],
        prefix: &str,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => {
                let warning = {
                    let model = self.model.read(cx);
                    share_axis_conflict_warning(&model.snapshot, &model.data, ids)
                };
                let mut message = if ids.is_empty() {
                    format!("{prefix}：没有可共轴的已选信号")
                } else {
                    format!("{prefix} {} 路", ids.len())
                };
                if let Some(warning) = warning {
                    message.push_str(&format!(" · {warning}"));
                }
                self.set_notice(message, cx);
            }
            Err(error) => self.set_notice(format!("共轴失败 · {error}"), cx),
        }
    }

    fn finish_split(
        &mut self,
        result: Result<(), String>,
        ids: &[String],
        before: usize,
        prefix: &str,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => {
                let after = self.model.read(cx).data.shared_members().len();
                let removed = before.saturating_sub(after);
                self.set_notice(
                    if removed == 0 {
                        format!("{prefix}：没有需要拆轴的信号")
                    } else {
                        format!("{prefix} {removed} 路（涉及 {} 路）", ids.len())
                    },
                    cx,
                );
            }
            Err(error) => self.set_notice(format!("拆轴失败 · {error}"), cx),
        }
    }

    fn sort_groups(&mut self, descending: bool, cx: &mut Context<Self>) {
        let changed = self.model.update(cx, |model, cx| {
            let changed = model.data.sort_page_groups(descending);
            cx.notify();
            changed
        });
        self.set_notice(
            if changed {
                if descending {
                    "分组已按名称降序"
                } else {
                    "分组已按名称升序"
                }
            } else {
                "分组顺序未变化"
            },
            cx,
        );
    }

    fn sort_target_members(&mut self, descending: bool, cx: &mut Context<Self>) {
        let groups = self.current_groups(cx);
        let active = self.active_group(&groups);
        let changed = self.model.update(cx, |model, cx| {
            let changed = model.data.sort_page_group_members(&active, descending);
            cx.notify();
            changed
        });
        let label = if active.is_empty() {
            "未分组"
        } else {
            active.as_str()
        };
        self.set_notice(
            if changed {
                if descending {
                    format!("{label}成员已按信号 ID 降序")
                } else {
                    format!("{label}成员已按信号 ID 升序")
                }
            } else {
                format!("{label}成员顺序未变化")
            },
            cx,
        );
    }

    fn sort_members(&mut self, descending: bool, cx: &mut Context<Self>) {
        let changed = self.model.update(cx, |model, cx| {
            let changed = model.data.sort_page_members(descending);
            cx.notify();
            changed
        });
        self.set_notice(
            if changed {
                if descending {
                    "本页选量已按信号 ID 降序"
                } else {
                    "本页选量已按信号 ID 升序"
                }
            } else {
                "本页选量顺序未变化"
            },
            cx,
        );
    }

    fn current_groups(&self, cx: &App) -> Vec<(String, Vec<String>, bool)> {
        self.model.read(cx).data.page_groups()
    }
}

fn share_axis_conflict_warning(
    snapshot: &openape_desktop_source::settings::Snapshot,
    data: &openape_workbench::Workbench,
    shared_targets: &[String],
) -> Option<String> {
    if shared_targets.is_empty() {
        return None;
    }
    axis_conflict_warning_for(snapshot, data, data.shared_members())
}

fn axis_conflict_warning_for(
    snapshot: &openape_desktop_source::settings::Snapshot,
    data: &openape_workbench::Workbench,
    ids: &[String],
) -> Option<String> {
    if ids.len() < 2 {
        return None;
    }
    let mut distinct_units: Vec<&str> = Vec::new();
    let mut missing_unit = false;
    let mut ranges = Vec::new();
    for id in ids {
        let unit = snapshot
            .signals
            .get(id)
            .map(|details| details.unit.trim())
            .unwrap_or("");
        if unit.is_empty() {
            missing_unit = true;
        } else if !distinct_units.iter().any(|existing| {
            *existing == unit
                || (unit.eq_ignore_ascii_case("rpm") && existing.eq_ignore_ascii_case("rpm"))
        }) {
            distinct_units.push(unit);
        }
        let range = data.curve(id).and_then(|history| {
            let mut minimum = f64::INFINITY;
            let mut maximum = f64::NEG_INFINITY;
            let mut seen = false;
            for point in history {
                if point.value.is_finite() {
                    minimum = minimum.min(point.value);
                    maximum = maximum.max(point.value);
                    seen = true;
                }
            }
            seen.then_some((minimum, maximum))
        });
        ranges.push(range);
    }
    if distinct_units.len() > 1 {
        return Some(format!(
            "单位冲突：{} · 已按手动共轴保留，物理值不换算",
            distinct_units.join(" / ")
        ));
    }
    let mut minimum_span = f64::INFINITY;
    let mut maximum_span = 0.0_f64;
    for (minimum, maximum) in ranges.into_iter().flatten() {
        let span = (maximum - minimum).abs();
        if span.is_finite() && span > 0.0 {
            minimum_span = minimum_span.min(span);
            maximum_span = maximum_span.max(span);
        }
    }
    if minimum_span.is_finite() && maximum_span / minimum_span > 1_000.0 {
        return Some("量程差异超过 1000× · 已按手动共轴保留，物理值不换算".into());
    }
    if missing_unit && !distinct_units.is_empty() {
        return Some("部分信号未声明单位 · 已按手动共轴保留".into());
    }
    None
}

impl Render for GroupManager {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_cache(cx);
        let theme = cx.theme();
        let Some(cache) = self.cache.as_ref() else {
            return div().child("暂无分组").into_any_element();
        };
        let groups = cache.groups.clone();
        let selected = cache.selected.clone();
        let shared = cache.shared.clone();
        let active = self.active_group(&groups);
        let active_is_named = !active.is_empty();
        let named_count = groups
            .iter()
            .filter(|(name, _, _)| !name.is_empty())
            .count();
        let active_members = groups
            .iter()
            .find(|(name, _, _)| name == &active)
            .map_or(0, |(_, members, _)| members.len());
        let page_name = {
            let model = self.model.read(cx);
            model
                .data
                .page_names()
                .nth(model.data.active_page())
                .unwrap_or_default()
                .to_owned()
        };

        let mut target_buttons = h_flex().flex_wrap().gap_1();
        for (index, (name, members, _)) in groups.iter().enumerate() {
            let label = if name.is_empty() {
                format!("未分组 ({})", members.len())
            } else {
                format!("{name} ({})", members.len())
            };
            let button = Button::new(("group-target", index)).xsmall().label(label);
            let button = if *name == active {
                button.primary()
            } else {
                button.ghost()
            };
            let target = name.clone();
            target_buttons = target_buttons.child(
                button.on_click(cx.listener(move |this, _, _, cx| this.select_target(&target, cx))),
            );
        }

        let mut group_rows = v_flex()
            .id("group-manager-list")
            .max_h(px(210.))
            .overflow_y_scroll()
            .gap_1();
        for (index, (name, members, collapsed)) in groups.iter().enumerate() {
            let shared_count = members
                .iter()
                .filter(|id| shared.iter().any(|current| current == *id))
                .count();
            let title = if name.is_empty() {
                "未分组".to_owned()
            } else {
                name.clone()
            };
            let summary = if shared_count > 0 {
                format!("{title} · {} 路 · 共轴 {shared_count}", members.len())
            } else {
                format!("{title} · {} 路", members.len())
            };
            let mut row = h_flex().w_full().items_center().gap_1().child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .id(("group-summary", index))
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(summary.clone())
                    .child(summary),
            );
            let group = name.clone();
            let next_collapsed = !*collapsed;
            row = row.child(
                Button::new(("group-collapse", index))
                    .xsmall()
                    .ghost()
                    .label(if *collapsed { "展开" } else { "折叠" })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_collapsed(&group, next_collapsed, cx);
                    })),
            );
            if !name.is_empty() {
                let group = name.clone();
                row = row.child(
                    Button::new(("group-up", index))
                        .xsmall()
                        .ghost()
                        .label("上移")
                        .disabled(index == 0)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.move_group(&group, -1, cx);
                        })),
                );
                let group = name.clone();
                row = row.child(
                    Button::new(("group-down", index))
                        .xsmall()
                        .ghost()
                        .label("下移")
                        .disabled(index + 1 >= named_count)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.move_group(&group, 1, cx);
                        })),
                );
                let group = name.clone();
                row = row.child(
                    Button::new(("group-clear", index))
                        .xsmall()
                        .ghost()
                        .label("清空")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.clear_group(&group, cx);
                        })),
                );
            }
            let group = name.clone();
            row = row.child(
                Button::new(("group-share", index))
                    .xsmall()
                    .ghost()
                    .label("按组共轴")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.share_group(&group, cx);
                    })),
            );
            let group = name.clone();
            row = row.child(
                Button::new(("group-split", index))
                    .xsmall()
                    .ghost()
                    .label("拆轴本组")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.split_group(&group, cx);
                    })),
            );
            group_rows = group_rows.child(row);
        }

        let assign_label = if active.is_empty() {
            "已选移回未分组"
        } else {
            "已选加入目标组"
        };
        let notice = if self.notice.is_empty() {
            "分组只作用于当前页已选信号；未选行由表格派生，不写入工程。共轴不改变订阅、历史或录制。"
                .to_owned()
        } else {
            self.notice.clone()
        };

        v_flex()
            .gap_2()
            .text_sm()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("当前页：{page_name}")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "已选 {} 路 · 命名组 {named_count} 个 · 共轴 {} 路",
                                selected.len(),
                                shared.len()
                            )),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_none().child("目标组"))
                    .child(target_buttons),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.new_name).aria_label("新分组名称")),
                    )
                    .child(
                        Button::new("group-create")
                            .xsmall()
                            .label("新建组")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.create_group(window, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.rename).aria_label("目标组新名称")),
                    )
                    .child(
                        Button::new("group-rename")
                            .xsmall()
                            .label("重命名目标组")
                            .disabled(!active_is_named)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.rename_group(window, cx);
                            })),
                    )
                    .child(
                        Button::new("group-remove")
                            .xsmall()
                            .ghost()
                            .label("删除目标组")
                            .disabled(!active_is_named)
                            .on_click(cx.listener(|this, _, _, cx| this.remove_group(cx))),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        Button::new("group-assign")
                            .xsmall()
                            .label(assign_label)
                            .disabled(selected.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.assign_selected(cx))),
                    )
                    .child(
                        Button::new("group-unassign")
                            .xsmall()
                            .ghost()
                            .label("已选移出分组")
                            .disabled(selected.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.unassign_selected(cx))),
                    )
                    .child(
                        Button::new("group-share-selected")
                            .xsmall()
                            .ghost()
                            .label("已选共轴")
                            .disabled(selected.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.share_selected(cx))),
                    )
                    .child(
                        Button::new("group-split-selected")
                            .xsmall()
                            .ghost()
                            .label("已选拆轴")
                            .disabled(selected.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.split_selected(cx))),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("排序"),
                    )
                    .child(
                        Button::new("group-sort-asc")
                            .xsmall()
                            .ghost()
                            .label("组升序")
                            .disabled(named_count < 2)
                            .on_click(cx.listener(|this, _, _, cx| this.sort_groups(false, cx))),
                    )
                    .child(
                        Button::new("group-sort-desc")
                            .xsmall()
                            .ghost()
                            .label("组降序")
                            .disabled(named_count < 2)
                            .on_click(cx.listener(|this, _, _, cx| this.sort_groups(true, cx))),
                    )
                    .child(
                        Button::new("group-members-asc")
                            .xsmall()
                            .ghost()
                            .label("目标组内升序")
                            .disabled(active_members < 2)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.sort_target_members(false, cx)),
                            ),
                    )
                    .child(
                        Button::new("group-members-desc")
                            .xsmall()
                            .ghost()
                            .label("目标组内降序")
                            .disabled(active_members < 2)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.sort_target_members(true, cx)),
                            ),
                    )
                    .child(
                        Button::new("group-page-asc")
                            .xsmall()
                            .ghost()
                            .label("本页升序")
                            .disabled(selected.len() < 2)
                            .on_click(cx.listener(|this, _, _, cx| this.sort_members(false, cx))),
                    )
                    .child(
                        Button::new("group-page-desc")
                            .xsmall()
                            .ghost()
                            .label("本页降序")
                            .disabled(selected.len() < 2)
                            .on_click(cx.listener(|this, _, _, cx| this.sort_members(true, cx))),
                    ),
            )
            .child(group_rows)
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .id("group-settings-status")
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(notice.clone())
                    .child(notice),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{axis_conflict_warning_for, share_axis_conflict_warning};
    use openape_desktop_source::settings::{Details, Snapshot};
    use openape_workbench::{Event, Point as SamplePoint, Raw, Workbench};
    use std::num::NonZeroUsize;

    fn sample(time_us: u64, value: f64) -> SamplePoint {
        SamplePoint {
            time_us,
            raw: Raw::Daq(value),
            value,
        }
    }

    fn snapshot_with_units(units: &[(&str, &str)]) -> Snapshot {
        let mut snapshot = Snapshot::default();
        for (id, unit) in units {
            snapshot.signals.insert(
                (*id).to_owned(),
                Details {
                    unit: (*unit).to_owned(),
                    ..Details::default()
                },
            );
        }
        snapshot
    }

    #[test]
    fn group_axis_warning_reports_different_units_while_chart_hidden() {
        let ids = vec!["A/voltage".to_owned(), "B/voltage".to_owned()];
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages(vec![("电压".to_owned(), ids.clone())], 0)
            .expect("工况");
        data.apply(Event::Value(ids[0].clone(), sample(0, 1.0)));
        data.apply(Event::Value(ids[1].clone(), sample(0, 1_000.0)));
        assert!(data.set_chart_hidden(true));
        assert!(data.chart_hidden());

        let snapshot = snapshot_with_units(&[("A/voltage", "mV"), ("B/voltage", "MV")]);
        let warning = axis_conflict_warning_for(&snapshot, &data, &ids).expect("应提示单位冲突");
        assert!(warning.contains("单位冲突"), "{warning}");
        assert!(warning.contains("mV / MV"), "{warning}");
        assert!(warning.contains("物理值不换算"), "{warning}");
        assert_eq!(data.curve(&ids[0]).expect("A 历史")[0].value, 1.0);
        assert_eq!(data.curve(&ids[1]).expect("B 历史")[0].value, 1_000.0);

        let compatible = snapshot_with_units(&[("A/voltage", "rpm"), ("B/voltage", "RPM")]);
        assert_eq!(axis_conflict_warning_for(&compatible, &data, &ids), None);
    }

    #[test]
    fn group_share_warning_includes_existing_shared_axis_members() {
        let ids = vec!["A/voltage".to_owned(), "B/voltage".to_owned()];
        let mut data = Workbench::new(NonZeroUsize::new(2).expect("需保留两个采样点"));
        data.restore_pages(vec![("电压".to_owned(), ids.clone())], 0)
            .expect("工况");
        data.apply(Event::Value(ids[0].clone(), sample(0, 1.0)));
        data.apply(Event::Value(ids[1].clone(), sample(0, 1_000.0)));
        data.share_signals(&ids[..1]).expect("先共轴一路");

        let snapshot = snapshot_with_units(&[("A/voltage", "mV"), ("B/voltage", "MV")]);
        data.share_signals(&ids[1..]).expect("单信号组并入共轴");
        let warning = share_axis_conflict_warning(&snapshot, &data, &ids[1..])
            .expect("既有共轴成员与新成员也应提示单位冲突");
        assert!(warning.contains("单位冲突"), "{warning}");
        assert!(warning.contains("mV / MV"), "{warning}");
        assert_eq!(share_axis_conflict_warning(&snapshot, &data, &[]), None);

        data.apply(Event::Value(ids[0].clone(), sample(10, 0.0)));
        data.apply(Event::Value(ids[1].clone(), sample(10, 3_000.0)));
        let compatible = snapshot_with_units(&[("A/voltage", "rpm"), ("B/voltage", "RPM")]);
        let warning = share_axis_conflict_warning(&compatible, &data, &ids[1..])
            .expect("既有共轴成员与新成员也应提示量程冲突");
        assert!(warning.contains("量程差异超过 1000×"), "{warning}");
    }
}
