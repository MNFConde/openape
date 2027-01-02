#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod gui_log;
mod workload;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Duration,
};

use nsh_base::{
    dock::{DockAreaLayout, DockLayout, DockPanel, DockPlacement, DockRegion, DockTab, dock_area},
    input,
};
use nsh_core::{
    desktop::WindowKind,
    element::desktop::{open_window, window as desktop_window},
    prelude::*,
};
use nsh_platform_gpui::{AppOptions, AppSource, Root, run_app, set_ui_sets};
use workload::Workload;

const CURVES_PANEL: &str = "curves";
const CELLS_PANEL: &str = "cells";
const CURVE_FRAME_MS: u64 = 16;
const CURVE_POINTS: usize = 1_024;
const LANES: usize = 8;

const CHANNEL_COLORS: [u32; LANES] = [
    0x58A6FF, 0xF778BA, 0x3FB950, 0xD29922, 0xA371F7, 0xFF7B72, 0x39C5CF, 0xE3B341,
];

struct AppState {
    workload: Rc<RefCell<Workload>>,
    drafts: RefCell<HashMap<(usize, usize), String>>,
    rows: usize,
    frame: Signal<u64>,
    revision: Signal<u64>,
    running: Signal<bool>,
    status: Signal<String>,
    layout: Signal<DockAreaLayout>,
    main_curve_area: Signal<(f32, f32)>,
    detail_sequence: Cell<u64>,
}

impl AppState {
    fn cell_text(&self, row: usize, column: usize) -> String {
        self.revision.get();
        if let Some(draft) = self.drafts.borrow().get(&(row, column)) {
            return draft.clone();
        }
        self.workload
            .borrow()
            .cells
            .get(row)
            .and_then(|cells| cells.get(column))
            .copied()
            .map(format_value)
            .unwrap_or_default()
    }

    fn set_draft(&self, row: usize, column: usize, input: &str) {
        self.drafts
            .borrow_mut()
            .insert((row, column), input.to_owned());
        self.revision.update(|revision| {
            *revision = revision.wrapping_add(1);
        });
    }

    fn commit_cell(&self, row: usize, column: usize, input: &str) {
        let parsed = input.trim().parse::<f32>();
        let accepted = parsed
            .ok()
            .filter(|value| value.is_finite() && (0.0_f32..=1.0_f32).contains(value));
        self.drafts.borrow_mut().remove(&(row, column));

        if let Some(value) = accepted {
            let mut workload = self.workload.borrow_mut();
            let changed = workload
                .cells
                .get_mut(row)
                .and_then(|cells| cells.get_mut(column));
            if let Some(slot) = changed {
                *slot = value;
                drop(workload);
                self.status.set(format!(
                    "accepted row {} column {} = {}",
                    row + 1,
                    column + 1,
                    format_value(value)
                ));
                self.revision.update(|revision| {
                    *revision = revision.wrapping_add(1);
                });
                return;
            }
        }

        self.status.set(format!(
            "rejected row {} column {}: enter a finite value in 0..=1",
            row + 1,
            column + 1
        ));
        self.revision.update(|revision| {
            *revision = revision.wrapping_add(1);
        });
    }
}

fn format_value(value: f32) -> String {
    format!("{value:.6}")
}

fn panel_title(id: &str) -> &'static str {
    match id {
        CURVES_PANEL => "8 curves",
        CELLS_PANEL => "Calibration cells",
        _ => "Panel",
    }
}

#[component]
fn App() -> impl IntoElement {
    let workload = Rc::new(RefCell::new(Workload::load()));
    let rows = workload.borrow().cells.len();

    let state = Rc::new(AppState {
        workload,
        drafts: RefCell::new(HashMap::new()),
        rows,
        frame: signal(0_u64),
        revision: signal(0_u64),
        running: signal(true),
        status: signal(String::from("ready")),
        layout: signal(main_workspace_layout()),
        main_curve_area: signal((0.0_f32, 0.0_f32)),
        detail_sequence: Cell::new(0),
    });

    drive_workload(state.clone());
    shell(state)
}

fn panel_dock(panel: &'static str, size: f32) -> DockRegion {
    let mut dock = DockRegion::new(DockLayout::tabs().panel(panel).active_index(0));
    dock.size = Some(px(size));
    dock.open = Some(true);
    dock.collapsible = Some(true);
    dock
}

fn main_workspace_layout() -> DockAreaLayout {
    DockAreaLayout::new(DockLayout::tabs().panel(CELLS_PANEL).active_index(0))
        .with_dock(DockPlacement::Left, panel_dock(CURVES_PANEL, 520.0))
}

fn detail_workspace_layout() -> DockAreaLayout {
    DockAreaLayout::new(DockLayout::tabs().panel(CURVES_PANEL).active_index(0))
        .with_dock(DockPlacement::Bottom, panel_dock(CELLS_PANEL, 300.0))
}

fn drive_workload(state: Rc<AppState>) {
    set_interval(Duration::from_millis(CURVE_FRAME_MS), move || {
        if !state.running.get_untracked() {
            return;
        }

        state.workload.borrow_mut().advance();
        state.frame.update(|frame| {
            *frame = frame.wrapping_add(1);
        });
    });
}

fn shell(state: Rc<AppState>) -> impl IntoElement {
    view()
        .size_full()
        .flex_col()
        .bg(rgb(0x0B0F17))
        .text_color(rgb(0xE6EDF3))
        .child(toolbar(state.clone()))
        .child(view().flex_1().min_h_0().child(workspace(
            state.layout.clone(),
            state.main_curve_area.clone(),
            state,
        )))
}

fn toolbar(state: Rc<AppState>) -> impl IntoElement {
    let pause_press_state = state.clone();
    let pause_label_state = state.clone();
    let detail_state = state.clone();
    let frame_state = state.clone();

    view()
        .h(px(52.0))
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(16.0))
        .bg(rgb(0x101722))
        .border_b_1()
        .border_b_color(rgb(0x263244))
        .child(
            text("OpenAPE · NSH / GPUI spike")
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xF0F6FC)),
        )
        .child(
            view()
                .h(px(30.0))
                .px(px(12.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .bg(rgb(0x238636))
                .cursor_pointer()
                .on_press(move || {
                    pause_press_state
                        .running
                        .update(|running| *running = !*running);
                })
                .child(
                    text(move || {
                        if pause_label_state.running.get() {
                            "Pause"
                        } else {
                            "Resume"
                        }
                    })
                    .text_size(px(13.0))
                    .text_color(rgb(0xFFFFFF)),
                ),
        )
        .child(
            view()
                .h(px(30.0))
                .px(px(12.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(0x3B4B63))
                .bg(rgb(0x182233))
                .cursor_pointer()
                .on_press(move || open_detail_window(detail_state.clone()))
                .child(
                    text("Open detail window")
                        .text_size(px(13.0))
                        .text_color(rgb(0xDDE7F3)),
                ),
        )
        .child(
            text(move || {
                format!(
                    "advance calls {} · timer request {} ms",
                    frame_state.frame.get(),
                    CURVE_FRAME_MS
                )
            })
            .flex_1()
            .text_size(px(12.0))
            .text_color(rgb(0x8B949E)),
        )
        .child(
            text("drag tabs to split/dock · drag dock edge to resize")
                .text_size(px(12.0))
                .text_color(rgb(0x8B949E)),
        )
}

fn workspace(
    layout: Signal<DockAreaLayout>,
    curve_area: Signal<(f32, f32)>,
    state: Rc<AppState>,
) -> impl IntoElement {
    let layout_value = layout.clone();
    let layout_output = layout;
    let panel_state = state;

    dock_area()
        .size_full()
        .compact(false)
        .layout(move || layout_value.get())
        .tab_bar_class("flex-row items-center h-10 px-2 gap-1")
        .handle_class("bg-white opacity-20")
        .render_tab(|tab: &DockTab| {
            let selected = tab.active;
            view()
                .h(px(30.0))
                .px(px(12.0))
                .flex()
                .items_center()
                .rounded(px(6.0))
                .bg(if selected {
                    rgb(0x263449)
                } else {
                    rgb(0x151D2B)
                })
                .child(
                    text(panel_title(tab.panel.as_str()))
                        .text_size(px(13.0))
                        .text_color(if selected {
                            rgb(0xF0F6FC)
                        } else {
                            rgb(0x9DA7B5)
                        }),
                )
        })
        .render_panel(move |panel: &DockPanel| match panel.id.as_str() {
            CURVES_PANEL => curve_panel(panel_state.clone(), curve_area.clone()).into_element(),
            CELLS_PANEL => cells_panel(panel_state.clone()).into_element(),
            _ => text(format!("Unknown panel {}", panel.id)).into_element(),
        })
        .render_empty(|_: &DockPlacement| {
            text("Drag a tab here to rebuild the dock layout")
                .text_size(px(13.0))
                .text_color(rgb(0x8B949E))
        })
        .on_layout_change(move |next: &DockAreaLayout| {
            layout_output.set(next.clone());
        })
}

fn curve_panel(state: Rc<AppState>, area: Signal<(f32, f32)>) -> impl IntoElement {
    let draw_state = state.clone();
    let layout_area = area.clone();
    let frame_state = state;

    view()
        .size_full()
        .flex_col()
        .bg(rgb(0x0D1117))
        .child(
            view()
                .h(px(38.0))
                .px(px(12.0))
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .border_b_1()
                .border_b_color(rgb(0x21262D))
                .child(
                    text("Workload::curve(0..8) · 1024 points · fixed 0..1 lanes")
                        .text_size(px(12.0))
                        .text_color(rgb(0x8B949E)),
                )
                .child(
                    text(move || format!("advance calls {}", frame_state.frame.get()))
                        .text_size(px(12.0))
                        .text_color(rgb(0x8B949E)),
                ),
        )
        .child(
            canvas(move || {
                let _ = draw_state.frame.get();
                let (width, height) = area.get();
                if width <= 0.0 || height <= 0.0 {
                    return Painter::new();
                }
                draw_curves(&draw_state, width, height)
            })
            .flex_1()
            .min_h_0()
            .bg(rgb(0x0D1117))
            .on_layout(move |frame: &Bounds<Points>| {
                layout_area.set((frame.size.width.0, frame.size.height.0));
            }),
        )
}

fn draw_curves(state: &AppState, width: f32, height: f32) -> Painter {
    let workload = state.workload.borrow();
    let lane_height = height / LANES as f32;
    let plot_left = 48.0_f32;
    let plot_right = (width - 8.0).max(plot_left + 1.0);
    let plot_width = plot_right - plot_left;

    let mut painter = Painter::new()
        .fill_color(rgb(0x0D1117))
        .fill_rect(0.0, 0.0, width, height)
        .font("12px monospace");

    for lane in 0..LANES {
        let lane_top = lane as f32 * lane_height;
        let plot_top = lane_top + 5.0;
        let plot_bottom = lane_top + lane_height - 5.0;
        let plot_height = (plot_bottom - plot_top).max(1.0);

        painter = painter
            .fill_color(rgba(0xFFFFFF14))
            .fill_rect(plot_left, plot_top, plot_width, 1.0)
            .fill_color(rgb(0x7D8590))
            .fill_text(&format!("CH{}", lane + 1), 8.0, plot_top + 15.0);

        let mut path = painter.begin_path();
        for (point, value) in workload.curve(lane).take(CURVE_POINTS).enumerate() {
            let x = plot_left + point as f32 / (CURVE_POINTS - 1) as f32 * plot_width;
            let y = plot_bottom - value.clamp(0.0, 1.0) * plot_height;
            path = if point == 0 {
                path.move_to(x, y)
            } else {
                path.line_to(x, y)
            };
        }

        painter = path
            .stroke_color(rgb(CHANNEL_COLORS[lane]))
            .line_width(1.5)
            .stroke();
    }

    painter
}

fn cells_panel(state: Rc<AppState>) -> impl IntoElement {
    let list_state = state.clone();
    let status_state = state.clone();
    let rows = state.rows;

    view()
        .size_full()
        .flex_col()
        .bg(rgb(0x0D1117))
        .child(table_header())
        .child(
            list(rows, move |row| {
                let row_state = list_state.clone();
                let row_number = row;

                view()
                    .h(px(30.0))
                    .flex_row()
                    .items_center()
                    .border_1()
                    .border_color(rgb(0x1C2430))
                    .bg(rgb(0x0F151E))
                    .child(
                        text(move || format!("{:>5}", row_number.index() + 1))
                            .w(px(56.0))
                            .px(px(8.0))
                            .text_size(px(12.0))
                            .text_color(rgb(0x7D8590)),
                    )
                    .children((0..LANES).map(move |column| {
                        let change_state = row_state.clone();
                        let submit_state = row_state.clone();
                        let value_state = row_state.clone();
                        view().flex_1().min_w_0().h_full().p(px(2.0)).child(
                            input()
                                .value(move || value_state.cell_text(row_number.index(), column))
                                .on_change(move |raw: &str| {
                                    change_state.set_draft(row_number.index(), column, raw);
                                })
                                .on_submit(move |raw: &str| {
                                    submit_state.commit_cell(row_number.index(), column, raw);
                                })
                                .select_text_on_focus(true)
                                .h(px(26.0))
                                .px(px(6.0))
                                .text_size(px(12.0))
                                .text_color(rgb(0xE6EDF3))
                                .bg(rgb(0x161D29))
                                .border_1()
                                .border_color(rgb(0x303B4D)),
                        )
                    }))
            })
            .estimated_item_size(px(30.0))
            .flex_1()
            .min_h_0(),
        )
        .child(
            view()
                .h(px(34.0))
                .px(px(12.0))
                .flex_row()
                .items_center()
                .border_t_1()
                .border_t_color(rgb(0x21262D))
                .child(
                    text(move || {
                        format!(
                            "{} rows × 8 · edit a field and press Enter · last: {}",
                            rows,
                            status_state.status.get()
                        )
                    })
                    .text_size(px(12.0))
                    .text_color(rgb(0x8B949E)),
                ),
        )
}

fn table_header() -> impl IntoElement {
    view()
        .h(px(34.0))
        .flex_row()
        .items_center()
        .bg(rgb(0x151D29))
        .border_b_1()
        .border_b_color(rgb(0x303B4D))
        .child(
            text("row")
                .w(px(56.0))
                .px(px(8.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0x9DA7B5)),
        )
        .children((0..LANES).map(|column| {
            view().flex_1().min_w_0().px(px(8.0)).child(
                text(format!("CH {}", column + 1))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0x9DA7B5)),
            )
        }))
}

fn open_detail_window(state: Rc<AppState>) {
    let sequence = state.detail_sequence.get().wrapping_add(1);
    state.detail_sequence.set(sequence);
    let content_state = state.clone();
    let layout = signal(detail_workspace_layout());
    let curve_area = signal((0.0_f32, 0.0_f32));
    let window = desktop_window()
        .id(format!("curve-detail-{sequence}"))
        .kind(WindowKind::Normal)
        .title("OpenAPE curves — detail")
        .default_size(size(px(960.0), px(660.0)))
        .content(move || detail_window(content_state.clone(), layout, curve_area));

    let opened = open_window(window).is_some();
    state.status.set(if opened {
        format!("detail window {sequence} opened")
    } else {
        String::from("detail window unavailable on this backend")
    });
}

fn detail_window(
    state: Rc<AppState>,
    layout: Signal<DockAreaLayout>,
    curve_area: Signal<(f32, f32)>,
) -> impl IntoElement {
    view()
        .size_full()
        .flex_col()
        .bg(rgb(0x0B0F17))
        .text_color(rgb(0xE6EDF3))
        .child(toolbar(state.clone()))
        .child(
            view()
                .flex_1()
                .min_h_0()
                .child(workspace(layout, curve_area, state)),
        )
}

fn main() -> std::process::ExitCode {
    gui_log::init();
    set_ui_sets(vec![nsh_base::registry()]);

    let options = AppOptions {
        app_id: String::from("dev.openape.nsh-spike"),
        title: String::from("OpenAPE · NSH / GPUI prototype"),
        size: (1_440, 900),
        ..AppOptions::default()
    };

    run_app(AppSource::Rust(Root::of::<App>()), options)
}
