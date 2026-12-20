#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod gui_log;
mod workload;
use workload::Workload;

extern crate gpui_kit as gpui;

use std::{cell::RefCell, rc::Rc};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    chart::LineChart,
    dock::{
        BasePanel, DockArea, DockLayout, DockPlacement, DockSkin, Panel, PanelControl, PanelEvent,
        PanelStyle, panel_handle,
    },
    h_flex,
    input::{Input, InputEvent, InputState},
    table::{Column, DataTable, TableDelegate, TableEvent, TableState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

const CURVE_COUNT: usize = 8;
const CURVE_POINTS: usize = 1024;
const CALIBRATION_COLUMNS: usize = CURVE_COUNT + 1;

actions!(openape_m7_03, [EditCell, CancelCellEdit]);

#[derive(Clone)]
struct SharedWorkload(Rc<RefCell<Workload>>);

impl SharedWorkload {
    fn new(workload: Workload) -> Self {
        Self(Rc::new(RefCell::new(workload)))
    }
}

struct DemoModel {
    workload: SharedWorkload,
    frame: u64,
    next_window_serial: usize,
}

impl DemoModel {
    fn advance(&mut self) {
        self.workload.0.borrow_mut().advance();
        self.frame += 1;
    }

    fn claim_window_serial(&mut self) -> usize {
        self.next_window_serial += 1;
        self.next_window_serial
    }
}

fn curve_color(lane: usize) -> Rgba {
    match lane {
        0 => rgb(0x2563EB),
        1 => rgb(0xDC2626),
        2 => rgb(0x16A34A),
        3 => rgb(0xD97706),
        4 => rgb(0x7C3AED),
        5 => rgb(0x0891B2),
        6 => rgb(0xDB2777),
        _ => rgb(0x4B5563),
    }
}

struct CurvePanel {
    model: Entity<DemoModel>,
    focus: FocusHandle,
    _model_observer: Subscription,
}

impl CurvePanel {
    fn new(model: Entity<DemoModel>, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let model_observer = cx.observe(&model, |_, _, cx| cx.notify());
        Self {
            model,
            focus,
            _model_observer: model_observer,
        }
    }
}

impl BasePanel for CurvePanel {
    fn panel_name(&self) -> &'static str {
        "CurvePanel"
    }
}

impl Panel for CurvePanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "曲线"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl EventEmitter<PanelEvent> for CurvePanel {}

impl Focusable for CurvePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CurvePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let frame = model.frame;
        let curves = (0..CURVE_COUNT)
            .map(|lane| {
                model
                    .workload
                    .0
                    .borrow_mut()
                    .curve(lane)
                    .collect::<Vec<f32>>()
            })
            .collect::<Vec<_>>();

        let layers = curves
            .into_iter()
            .enumerate()
            .map(|(lane, points)| {
                let chart = LineChart::new(points.into_iter().enumerate())
                    .id(("curve-chart", lane))
                    .x(|(index, _): &(usize, f32)| index.to_string())
                    .y(|(_, value): &(usize, f32)| *value)
                    .linear()
                    .stroke(curve_color(lane))
                    .y_domain(0.0, 1.0)
                    .point_count(CURVE_POINTS)
                    .x_axis(false)
                    .grid(lane == 0)
                    .interactive(false)
                    .appear(false)
                    .accessibility_label(format!("曲线 {}", lane + 1));

                div()
                    .id(("curve-layer", lane))
                    .absolute()
                    .inset_0()
                    .child(chart)
                    .into_any_element()
            })
            .collect::<Vec<_>>();

        let legend = (0..CURVE_COUNT).map(|lane| {
            h_flex()
                .items_center()
                .gap_1()
                .child(div().size_2().rounded_md().bg(curve_color(lane)))
                .child(format!("C{}", lane + 1))
        });

        v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("8 路滚动曲线"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("采集 tick {frame} · 每路 {CURVE_POINTS} 点")),
                    ),
            )
            .child(h_flex().flex_wrap().gap_3().text_sm().children(legend))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .children(layers),
            )
    }
}

struct CellEdit {
    row: usize,
    value_column: usize,
    input: Entity<InputState>,
    rejected: Option<SharedString>,
    _events: Subscription,
}

struct EditableCells {
    workload: SharedWorkload,
    model: WeakEntity<DemoModel>,
    editing: Option<CellEdit>,
}

impl EditableCells {
    fn value(&self, row: usize, value_column: usize) -> Option<f32> {
        let column = value_column.checked_sub(1)?;
        self.workload
            .0
            .borrow()
            .cells
            .get(row)
            .map(|cells| cells[column])
    }

    fn set_value(&mut self, row: usize, value_column: usize, text: &str) -> bool {
        let Some(column) = value_column.checked_sub(1) else {
            return false;
        };
        if column >= CURVE_COUNT {
            return false;
        }
        let Ok(value) = text.trim().parse::<f32>() else {
            return false;
        };
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return false;
        }
        let mut workload = self.workload.0.borrow_mut();
        let Some(cells) = workload.cells.get_mut(row) else {
            return false;
        };
        cells[column] = value;
        true
    }

    fn begin_edit(
        table: &mut TableState<Self>,
        row: usize,
        value_column: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if !(1..=CURVE_COUNT).contains(&value_column) {
            return;
        }
        let Some(value) = table.delegate().value(row, value_column) else {
            return;
        };
        if table
            .delegate()
            .editing
            .as_ref()
            .is_some_and(|edit| edit.row == row && edit.value_column == value_column)
        {
            return;
        }

        let input = cx.new(|cx| InputState::new(window, cx).default_value(format!("{value:.6}")));
        let events =
            cx.subscribe_in(
                &input,
                window,
                move |table, input, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => {
                        let value = input.read(cx).value();
                        if table.delegate_mut().set_value(row, value_column, &value) {
                            let model = table.delegate().model.clone();
                            Self::end_edit(table, window, cx);
                            cx.defer(move |cx| {
                                if let Some(model) = model.upgrade() {
                                    model.update(cx, |_, cx| cx.notify());
                                }
                            });
                        } else if let Some(edit) = &mut table.delegate_mut().editing {
                            edit.rejected = Some(value);
                            cx.notify();
                        }
                    }
                    InputEvent::Blur => {
                        table.delegate_mut().editing = None;
                        cx.notify();
                    }
                    InputEvent::Change => {
                        let value = input.read(cx).value();
                        if let Some(edit) = &mut table.delegate_mut().editing {
                            if edit
                                .rejected
                                .as_ref()
                                .is_some_and(|rejected| rejected != &value)
                            {
                                edit.rejected = None;
                                cx.notify();
                            }
                        }
                    }
                    InputEvent::Focus => {}
                },
            );

        table.delegate_mut().editing = Some(CellEdit {
            row,
            value_column,
            input: input.clone(),
            rejected: None,
            _events: events,
        });
        if !table.visible_range().rows().contains(&row) {
            table.scroll_to_row(row, cx);
        }
        table.scroll_to_col(value_column, cx);
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    fn end_edit(
        table: &mut TableState<Self>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        table.delegate_mut().editing = None;
        table.focus_handle(cx).focus(window, cx);
        cx.notify();
    }
}

impl TableDelegate for EditableCells {
    fn columns_count(&self, _: &App) -> usize {
        CALIBRATION_COLUMNS
    }

    fn rows_count(&self, _: &App) -> usize {
        self.workload.0.borrow().cells.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        if col_ix == 0 {
            Column::new("row", "#")
                .width(px(72.))
                .fixed_left()
                .movable(false)
                .text_right()
        } else {
            Column::new(format!("cell-{}", col_ix - 1), format!("C{col_ix}"))
                .width(px(112.))
                .text_right()
        }
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        div().id(("calibration-row", row_ix))
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        if col_ix == 0 {
            Some(format!("第 {} 行", row_ix + 1).into())
        } else {
            self.value(row_ix, col_ix)
                .map(|value| format!("{value:.6}").into())
        }
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        if col_ix == 0 {
            return div()
                .text_color(cx.theme().muted_foreground)
                .child(format!("{:04}", row_ix + 1))
                .into_any_element();
        }

        let editing_here = self
            .editing
            .as_ref()
            .is_some_and(|edit| edit.row == row_ix && edit.value_column == col_ix);
        if editing_here {
            let edit = self.editing.as_ref().expect("editing state exists");
            let input = edit.input.clone();
            let rejected = edit.rejected.is_some();
            let danger = cx.theme().danger;
            return div()
                .id("calibration-cell-editor")
                .key_context("CellEditor")
                .w_full()
                .on_action(cx.listener(|table, _: &CancelCellEdit, window, cx| {
                    Self::end_edit(table, window, cx);
                }))
                .when(rejected, |this| this.border_1().border_color(danger))
                .child(
                    Input::new(&input)
                        .xsmall()
                        .aria_label("标定值，请输入 0 到 1 之间的数")
                        .bordered(false),
                )
                .into_any_element();
        }

        let value = self.value(row_ix, col_ix).unwrap_or_default();
        div().child(format!("{value:.6}")).into_any_element()
    }
}

struct TablePanel {
    table: Entity<TableState<EditableCells>>,
    _table_events: Subscription,
    _model_observer: Subscription,
}

impl TablePanel {
    fn new(model: Entity<DemoModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let workload = model.read(cx).workload.clone();
        let delegate = EditableCells {
            workload,
            model: model.downgrade(),
            editing: None,
        };
        let table = cx.new(|cx| {
            TableState::new(delegate, window, cx)
                .cell_selectable(true)
                .row_header(false)
                .row_selectable(false)
                .sortable(false)
        });
        let table_events = cx.subscribe_in(&table, window, |_, table, event, window, cx| {
            if let TableEvent::DoubleClickedCell(row, col) = event {
                let row = *row;
                let col = *col;
                table.update(cx, |table, cx| {
                    EditableCells::begin_edit(table, row, col, window, cx);
                });
            }
        });
        let model_observer = cx.observe(&model, |_, _, cx| cx.notify());

        Self {
            table,
            _table_events: table_events,
            _model_observer: model_observer,
        }
    }
}

impl BasePanel for TablePanel {
    fn panel_name(&self) -> &'static str {
        "CalibrationTablePanel"
    }
}

impl Panel for TablePanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "标定表"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl EventEmitter<PanelEvent> for TablePanel {}

impl Focusable for TablePanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.table.focus_handle(cx)
    }
}

impl Render for TablePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row_count = self.table.read(cx).delegate().rows_count(cx);
        let editing = self.table.read(cx).delegate().editing.is_some();

        v_flex()
            .id("calibration-table-panel")
            .key_context("TablePanel")
            .size_full()
            .p_3()
            .gap_2()
            .on_action(cx.listener(|this, _: &EditCell, window, cx| {
                this.table.update(cx, |table, cx| {
                    if let Some((row, col)) = table.selected_cell() {
                        EditableCells::begin_edit(table, row, col, window, cx);
                    }
                });
            }))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("虚拟化标定表"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{row_count} 行 · 8 个可编辑值")),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(if editing {
                        cx.theme().accent
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(if editing {
                        "输入 0 到 1 的 f32。Enter 保存，Esc 或失焦取消。"
                    } else {
                        "双击单元格或选中后按 F2 编辑。表格只绘制可见行。"
                    }),
            )
            .child(
                div().flex_1().min_h_0().child(
                    DataTable::new(&self.table)
                        .stripe(true)
                        .accessibility_label("标定值表格"),
                ),
            )
    }
}

struct InspectorPanel {
    focus: FocusHandle,
}

impl InspectorPanel {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
        }
    }
}

impl BasePanel for InspectorPanel {
    fn panel_name(&self) -> &'static str {
        "InspectorPanel"
    }
}

impl Panel for InspectorPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "原型说明"
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl EventEmitter<PanelEvent> for InspectorPanel {}

impl Focusable for InspectorPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for InspectorPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .p_4()
            .gap_3()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("M7-03 · GPUI Kit"))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "曲线与表格共享同一个 Workload。8 条曲线每帧各读取 1024 点，主窗口按帧刷新，混合压测由独立采集线程推进。",
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "表格使用 DataTable 的可见区虚拟化；双击或 F2 进入行内编辑，输入必须为 0..=1 的有限 f32。",
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "拖动标签页可重排、拆分或停靠到边缘；该原型未接布局持久化和拖出独立窗口。",
                    ),
            )
    }
}

struct WorkspaceWindow {
    model: Entity<DemoModel>,
    area: Entity<DockArea>,
    serial: usize,
    _model_observer: Subscription,
}

impl WorkspaceWindow {
    fn new(
        model: Entity<DemoModel>,
        serial: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (area, skin) =
            DockSkin::dock_area(format!("openape-gsp-{serial}"), Some(1), window, cx);
        skin.set_panel_style(PanelStyle::TabBar, cx);

        let curve_panel = cx.new(|cx| CurvePanel::new(model.clone(), cx));
        let table_panel = cx.new(|cx| TablePanel::new(model.clone(), window, cx));
        let inspector_panel = cx.new(|cx| InspectorPanel::new(cx));

        let center = DockLayout::h_split()
            .child(
                DockLayout::tabs().panel_view(panel_handle(curve_panel), cx),
                None,
            )
            .child(
                DockLayout::tabs().panel_view(panel_handle(table_panel), cx),
                None,
            );
        let right_dock = DockLayout::tabs().panel_view(panel_handle(inspector_panel), cx);

        area.update(cx, |area, cx| {
            area.set_center(center, window, cx);
            area.set_dock(DockPlacement::Right, right_dock, window, cx);
            area.set_dock_size(DockPlacement::Right, px(260.), window, cx);
        });

        let model_observer = cx.observe(&model, |_, _, cx| cx.notify());
        Self {
            model,
            area,
            serial,
            _model_observer: model_observer,
        }
    }
}

impl Render for WorkspaceWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 主窗口只推进一次共享采样，附加窗口只观察同一份状态。
        if self.serial == 1 {
            cx.on_next_frame(window, |this, _, cx| {
                this.model.update(cx, |model, cx| {
                    model.advance();
                    cx.notify();
                });
            });
        }
        let frame = self.model.read(cx).frame;

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                h_flex()
                    .h(px(44.))
                    .px_3()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("OpenAPE GSP #{}", self.serial)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("共享采集 tick {frame}")),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("open-new-window")
                            .small()
                            .primary()
                            .label("新窗口")
                            .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                                let serial = this
                                    .model
                                    .update(cx, |model, _| model.claim_window_serial());
                                open_demo_window(cx, this.model.clone(), serial);
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.area.clone()))
    }
}

fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f2", EditCell, Some("TablePanel > DataTable")),
        KeyBinding::new("escape", CancelCellEdit, Some("CellEditor > Input")),
    ]);
}

fn open_demo_window(cx: &mut App, model: Entity<DemoModel>, serial: usize) {
    let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
    gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(format!("OpenAPE GSP #{serial}").into()),
                ..Default::default()
            }),
            window_min_size: Some(size(px(900.), px(600.))),
            ..Default::default()
        },
        cx,
        move |window, cx| cx.new(|cx| WorkspaceWindow::new(model, serial, window, cx)),
    )
    .detach_and_log_err(cx);
}

fn main() {
    gui_log::init();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);

            let shared = SharedWorkload::new(Workload::load());
            let model = cx.new(|_| DemoModel {
                workload: shared,
                frame: 0,
                next_window_serial: 0,
            });

            let serial = model.update(cx, |model, _| model.claim_window_serial());
            open_demo_window(cx, model, serial);
            cx.activate(true);
        });
}
