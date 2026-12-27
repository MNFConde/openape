use super::{WorkspaceModel, format_number, pagination};
use gpui::{
    component::{
        ActiveTheme as _,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        h_flex,
        table::{Column, DataTable, TableDelegate, TableState},
        v_flex,
    },
    *,
};

pub(super) struct SelectionPanel {
    model: Entity<WorkspaceModel>,
    table: Entity<TableState<MeasurementTable>>,
    _model_observer: Subscription,
}

impl SelectionPanel {
    pub(super) fn new(
        model: Entity<WorkspaceModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let delegate = MeasurementTable {
            model: model.clone(),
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
        let model_observer = cx.observe(&model, |_, _, cx| cx.notify());

        Self {
            model,
            table,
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
            "单击行选择或取消曲线；可同时选择多路，每路保持独立纵轴。"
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
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(format!("{rows} 路 · 已选 {selected}")),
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
}

impl TableDelegate for MeasurementTable {
    fn columns_count(&self, _: &App) -> usize {
        8
    }

    fn rows_count(&self, cx: &App) -> usize {
        pagination::visible_row_count(self.model.read(cx))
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
        let row_id = {
            let model = self.model.read(cx);
            pagination::visible_row(model, row_ix).map(|(id, _)| id.to_owned())
        };
        let selected = row_id
            .as_ref()
            .is_some_and(|id| self.model.read(cx).is_selected(id));

        let mut row = div().id(("observation-row", row_ix)).cursor_pointer();
        if selected {
            row = row.bg(cx.theme().accent.opacity(0.14));
        }

        let Some(id) = row_id else {
            return row;
        };
        let owner = self.model.clone();
        row.on_click(move |_, _, cx| {
            owner.update(cx, |model, cx| {
                model.toggle_selected(&id);
                cx.notify();
            });
        })
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let model = self.model.read(cx);
        let Some((id, _)) = pagination::visible_row(model, row_ix) else {
            return div().into_any_element();
        };
        let selected = model.selected().iter().position(|key| key == id);
        let theme = cx.theme();

        let cell = div().w_full().min_w_0();
        let cell = match col_ix {
            0 => match selected {
                Some(index) => cell
                    .text_color(super::curve::curve_color(index, theme.is_dark()))
                    .child("●"),
                None => cell.text_color(theme.muted_foreground).child("○"),
            },
            _ => cell
                .truncate()
                .child(self.cell_label(row_ix, col_ix, cx).unwrap_or_default()),
        };
        cell.into_any_element()
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, cx: &App) -> Option<SharedString> {
        let model = self.model.read(cx);
        let (id, point) = pagination::visible_row(model, row_ix)?;
        let label = match col_ix {
            0 => if model.is_selected(id) {
                "已选择"
            } else {
                "未选择"
            }
            .to_owned(),
            1 => id.to_owned(),
            2 => point.raw.to_string(),
            3 => format_number(point.value),
            _ => {
                let details = model.snapshot.signals.get(id)?;
                match col_ix {
                    4 => details.alias.clone(),
                    5 => details.unit.clone(),
                    6 => details.description(point.raw).to_owned(),
                    7 if details.period_us > 0 => details.period_us.to_string(),
                    _ => return None,
                }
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
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("等待观测信号"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("daemon 收到 XCP 或 CAN 样本后会显示在这里"),
            )
    }
}
