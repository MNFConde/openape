use self::state::SharedState;
use super::{WorkspaceModel, format_number};
use gpui::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        h_flex,
        table::{Column, DataTable, TableDelegate, TableState},
        v_flex,
    },
    *,
};
use std::cell::RefCell;
use std::rc::Rc;

mod groups;
mod state;
mod view;

pub(super) struct SelectionPanel {
    model: Entity<WorkspaceModel>,
    table: Entity<TableState<MeasurementTable>>,
    groups: Entity<groups::GroupManager>,
    state: SharedState,
    _model_observer: Subscription,
}

impl SelectionPanel {
    pub(super) fn new(
        model: Entity<WorkspaceModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = Rc::new(RefCell::new(state::PanelState::default()));
        let delegate = MeasurementTable {
            model: model.clone(),
            state: state.clone(),
        };
        let table = cx.new(|cx| {
            TableState::new(delegate, window, cx)
                .row_selectable(false)
                .col_selectable(false)
                .cell_selectable(false)
                .select_on_modifier_click(false)
                .sortable(false)
                .col_movable(false)
                .col_resizable(false)
        });
        let groups =
            cx.new(|cx| groups::GroupManager::new(model.clone(), state.clone(), window, cx));
        let model_observer = cx.observe(&model, |this, _, cx| {
            if this.model.read(cx).data.table().row_count() == 0 {
                this.state.borrow_mut().view.invalidate();
            }
            cx.notify();
        });

        Self {
            model,
            table,
            groups,
            state,
            _model_observer: model_observer,
        }
    }
}

impl BasePanel for SelectionPanel {
    fn panel_name(&self) -> &'static str {
        "ObservationSelectionPanel"
    }
}

impl Panel for SelectionPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "观测信号"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl EventEmitter<PanelEvent> for SelectionPanel {}

impl Focusable for SelectionPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.table.focus_handle(cx)
    }
}

impl Render for SelectionPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (rows, selected) = {
            let model = self.model.read(cx);
            (model.data.table().row_count(), model.selected().len())
        };
        let theme = cx.theme();
        let hint = if rows == 0 {
            "等待 XCP / CAN 观测信号；收到首条样本后即可选择。"
        } else {
            "单击行选择或取消曲线；页内分组支持折叠、排序、批量共轴与拆轴。"
        };

        v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("观测信号"))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{rows} 路 · 已选 {selected}")),
                            )
                            .child(
                                Button::new("manage-signal-groups")
                                    .xsmall()
                                    .ghost()
                                    .label("分组与共轴")
                                    .tooltip("页内分组、折叠、排序与批量共轴")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        groups::GroupManager::show(this.groups.clone(), window, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(hint),
            )
            .child(
                div().flex_1().min_h_0().child(
                    DataTable::new(&self.table)
                        .stripe(true)
                        .bordered(false)
                        .scrollbar_visible(true, true)
                        .accessibility_label("XCP 与 CAN 观测信号列表"),
                ),
            )
    }
}

struct MeasurementTable {
    model: Entity<WorkspaceModel>,
    state: SharedState,
}

impl TableDelegate for MeasurementTable {
    fn columns_count(&self, _: &App) -> usize {
        8
    }

    fn rows_count(&self, cx: &App) -> usize {
        view::visible_row_count(self.model.read(cx), &self.state)
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        match col_ix {
            0 => Column::new("selected", "选")
                .width(px(40.))
                .fixed_left()
                .resizable(false)
                .movable(false)
                .selectable(false)
                .text_center(),
            1 => Column::new("signal", "观测信号")
                .width(px(220.))
                .resizable(false)
                .movable(false),
            2 => Column::new("raw", "原始值")
                .width(px(96.))
                .resizable(false)
                .movable(false)
                .text_right(),
            3 => Column::new("physical", "物理值")
                .width(px(110.))
                .resizable(false)
                .movable(false)
                .text_right(),
            4 => Column::new("alias", "别名").width(px(160.)),
            5 => Column::new("unit", "单位").width(px(80.)),
            6 => Column::new("meaning", "值含义").width(px(140.)),
            _ => Column::new("period", "声明周期 μs").width(px(110.)),
        }
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let row = {
            let model = self.model.read(cx);
            view::visible_row(model, &self.state, row_ix)
        };
        let mut row_div = div().id(("observation-row", row_ix));
        match row {
            Some(view::Row::Group(group)) => {
                row_div = row_div.cursor_pointer().bg(cx.theme().muted.opacity(0.18));
                if group.collapsed {
                    row_div = row_div.opacity(0.85);
                }
                let owner = self.model.clone();
                let shared_state = self.state.clone();
                let group_name = group.group;
                let next_collapsed = !group.collapsed;
                let kind = group.kind;
                row_div.on_click(move |_, _, cx| {
                    match kind {
                        view::GroupKind::Unselected => {
                            shared_state.borrow_mut().unselected_collapsed = next_collapsed;
                        }
                        view::GroupKind::Named | view::GroupKind::Ungrouped => {
                            owner.update(cx, |model, cx| {
                                model
                                    .data
                                    .set_page_group_collapsed(&group_name, next_collapsed);
                                cx.notify();
                            });
                        }
                    }
                    cx.notify(owner.entity_id());
                })
            }
            Some(view::Row::Signal(signal)) => {
                if self.model.read(cx).is_selected(&signal.id) {
                    row_div = row_div.bg(cx.theme().accent.opacity(0.14));
                }
                let owner = self.model.clone();
                let id = signal.id;
                row_div.cursor_pointer().on_click(move |_, _, cx| {
                    owner.update(cx, |model, cx| {
                        model.toggle_selected(&id);
                        cx.notify();
                    });
                })
            }
            None => row_div,
        }
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let row = {
            let model = self.model.read(cx);
            view::visible_row(model, &self.state, row_ix)
        };
        let Some(row) = row else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let cell = div().w_full().min_w_0();
        let cell = match row {
            view::Row::Group(group) => match col_ix {
                0 => cell
                    .text_color(theme.muted_foreground)
                    .child(if group.collapsed { "▸" } else { "▾" }),
                1 => {
                    let filter_active = !self.model.read(cx).signal_filter().trim().is_empty();
                    cell.truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(view::group_heading(&group, filter_active))
                }
                2 if group.shared > 0 => cell
                    .truncate()
                    .text_right()
                    .text_color(theme.accent)
                    .child(format!("共轴 {}", group.shared)),
                _ => cell,
            },
            view::Row::Signal(signal) => {
                let model = self.model.read(cx);
                let selected = model.selected().iter().position(|key| key == &signal.id);
                let point = signal_point(model, &signal);
                match col_ix {
                    0 => match selected {
                        Some(index) => cell
                            .text_color(super::curve::curve_color(index, theme.is_dark()))
                            .child("●"),
                        None => cell.text_color(theme.muted_foreground).child("○"),
                    },
                    2 | 3 => cell.truncate().text_right().child(
                        self.signal_label(model, &signal, point, col_ix)
                            .unwrap_or_default(),
                    ),
                    _ => cell.truncate().child(
                        self.signal_label(model, &signal, point, col_ix)
                            .unwrap_or_default(),
                    ),
                }
            }
        };
        cell.into_any_element()
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, cx: &App) -> Option<SharedString> {
        let model = self.model.read(cx);
        let row = view::visible_row(model, &self.state, row_ix)?;
        let label = match row {
            view::Row::Group(group) => match col_ix {
                0 => if group.collapsed {
                    "已折叠"
                } else {
                    "已展开"
                }
                .to_owned(),
                1 => view::group_heading(&group, !model.signal_filter().trim().is_empty()),
                2 if group.shared > 0 => format!("共轴 {} 路", group.shared),
                _ => return None,
            },
            view::Row::Signal(signal) => {
                let point = signal_point(model, &signal);
                self.signal_label(model, &signal, point, col_ix)?
            }
        };
        Some(label.into())
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let (rows, filtered) = {
            let model = self.model.read(cx);
            (
                model.data.table().row_count(),
                !model.signal_filter().trim().is_empty(),
            )
        };
        let title = if rows == 0 {
            "等待观测信号"
        } else if filtered {
            "没有匹配的观测信号"
        } else {
            "暂无可显示的观测信号"
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(if rows == 0 {
                        "daemon 收到 XCP 或 CAN 样本后会显示在这里"
                    } else if filtered {
                        "请调整筛选条件或清除筛选"
                    } else {
                        "展开已折叠的分组后可查看信号"
                    }),
            )
    }
}

impl MeasurementTable {
    fn signal_label(
        &self,
        model: &WorkspaceModel,
        signal: &view::SignalRow,
        point: Option<openape_workbench::Point>,
        col_ix: usize,
    ) -> Option<String> {
        Some(match col_ix {
            0 => if model.is_selected(&signal.id) {
                "已选择"
            } else {
                "未选择"
            }
            .to_owned(),
            1 => signal.id.clone(),
            2 => point.map_or_else(|| "—".to_owned(), |point| point.raw.to_string()),
            3 => point.map_or_else(|| "—".to_owned(), |point| format_number(point.value)),
            4 => model.snapshot.signals.get(&signal.id)?.alias.clone(),
            5 => model.snapshot.signals.get(&signal.id)?.unit.clone(),
            6 => {
                let details = model.snapshot.signals.get(&signal.id)?;
                point
                    .map(|point| details.description(point.raw).to_owned())
                    .unwrap_or_else(|| "等待采样".to_owned())
            }
            7 => {
                let details = model.snapshot.signals.get(&signal.id)?;
                if details.period_us > 0 {
                    details.period_us.to_string()
                } else {
                    return None;
                }
            }
            _ => return None,
        })
    }
}

fn signal_point(
    model: &WorkspaceModel,
    signal: &view::SignalRow,
) -> Option<openape_workbench::Point> {
    let table = model.data.table();
    if let Some(index) = signal.table_index
        && let Some((id, point)) = table.row(index)
        && id == signal.id
    {
        return Some(point);
    }
    (0..table.row_count()).find_map(|index| {
        let (id, point) = table.row(index)?;
        (id == signal.id).then_some(point)
    })
}
