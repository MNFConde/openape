mod workload;

use eframe::{App, NativeOptions, Renderer};
use egui::{
    Align2, CentralPanel, Color32, Context, DragValue, FontId, Id, Label, Panel, Pos2, Rect,
    RichText, ScrollArea, Sense, Stroke, Ui, ViewportBuilder, ViewportId, WidgetText, pos2, vec2,
};
use egui_dock::{DockArea, DockState, NodeIndex, Style, TabViewer};
use workload::Workload;

const CURVE_POINT_COUNT: usize = 1024;
const LANE_COUNT: usize = 8;
const TABLE_COLUMN_WIDTH: f32 = 92.0;
const TABLE_ROW_HEADER_WIDTH: f32 = 64.0;

fn main() -> eframe::Result {
    let native_options = NativeOptions {
        renderer: Renderer::Glow,
        viewport: ViewportBuilder::default()
            .with_inner_size(vec2(1440.0, 900.0))
            .with_min_inner_size(vec2(960.0, 640.0)),
        ..NativeOptions::default()
    };

    eframe::run_native(
        "OpenAPE egui prototype",
        native_options,
        Box::new(|_creation_context| Ok(Box::new(PrototypeApp::new()))),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Tab {
    Curves,
    Cells,
}

struct PrototypeApp {
    workload: Workload,
    dock_state: DockState<Tab>,
    native_curves_open: bool,
}

impl PrototypeApp {
    fn new() -> Self {
        let mut dock_state = DockState::new(vec![Tab::Curves]);
        dock_state
            .main_surface_mut()
            .split_right(NodeIndex::root(), 0.55, vec![Tab::Cells]);

        Self {
            workload: Workload::load(),
            dock_state,
            native_curves_open: false,
        }
    }

    fn show_root_ui(&mut self, ui: &mut Ui) {
        Panel::top("prototype_toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("OpenAPE egui prototype");
                ui.separator();

                let button_text = if self.native_curves_open {
                    "Close native curves window"
                } else {
                    "Open native curves window"
                };
                if ui.button(button_text).clicked() {
                    self.native_curves_open = !self.native_curves_open;
                }

                ui.separator();
                ui.label("Drag tabs to split, float, or redock.");
            });
        });

        CentralPanel::default().show(ui, |ui| {
            let dock_style = Style::from_egui(ui.style().as_ref());
            let available_rect = ui.available_rect_before_wrap();
            let mut viewer = PrototypeTabViewer {
                workload: &mut self.workload,
            };

            DockArea::new(&mut self.dock_state)
                .id(Id::unique("openape_eguisp_main_dock"))
                .style(dock_style)
                .window_bounds(available_rect)
                .show_close_buttons(false)
                .show_leaf_close_all_buttons(false)
                .show_tab_name_on_hover(true)
                .show_inside(ui, &mut viewer);
        });
    }

    fn show_native_curves_window(&mut self, ctx: &Context) {
        if !self.native_curves_open {
            return;
        }

        let workload = &self.workload;
        let close_requested = ctx.show_viewport_immediate(
            ViewportId::from_hash_of("openape_eguisp_native_curves"),
            ViewportBuilder::default()
                .with_title("OpenAPE - Live Curves")
                .with_inner_size(vec2(1100.0, 760.0))
                .with_min_inner_size(vec2(640.0, 420.0)),
            |ui, _viewport_class| {
                let mut close_requested = ui.input(|input| input.viewport().close_requested());

                CentralPanel::default().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong("8 live curves");
                        ui.separator();
                        ui.label("Native eframe viewport");
                        if ui.button("Close window").clicked() {
                            close_requested = true;
                        }
                    });
                    ui.separator();
                    show_curves(workload, ui);
                });

                close_requested
            },
        );

        if close_requested {
            self.native_curves_open = false;
        }
    }
}

impl App for PrototypeApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.workload.advance();
        self.show_root_ui(ui);

        let ctx = ui.ctx().clone();
        self.show_native_curves_window(&ctx);
        ctx.request_repaint();
    }
}

struct PrototypeTabViewer<'a> {
    workload: &'a mut Workload,
}

impl TabViewer for PrototypeTabViewer<'_> {
    type Tab = Tab;

    fn id(&mut self, tab: &mut Self::Tab) -> Id {
        Id::unique(*tab)
    }

    fn title(&mut self, tab: &mut Self::Tab) -> WidgetText {
        match tab {
            Tab::Curves => "Curves",
            Tab::Cells => "Cells",
        }
        .into()
    }

    fn ui(&mut self, ui: &mut Ui, tab: &mut Self::Tab) {
        match tab {
            Tab::Curves => show_curves(self.workload, ui),
            Tab::Cells => show_cells(self.workload, ui),
        }
    }

    fn is_closeable(&self, _tab: &Self::Tab) -> bool {
        false
    }

    fn scroll_bars(&self, _tab: &Self::Tab) -> [bool; 2] {
        [false, false]
    }
}

fn show_curves(workload: &Workload, ui: &mut Ui) {
    ScrollArea::vertical()
        .id_salt("curve_grid_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let row_spacing = ui.spacing().item_spacing.y;
            let available_height = ui.available_height();
            let panel_height = ((available_height - row_spacing * 3.0) / 4.0).max(116.0);

            ui.columns(2, |columns| {
                for row in 0..4 {
                    show_lane_panel(&mut columns[0], workload, row, panel_height);
                    show_lane_panel(&mut columns[1], workload, row + 4, panel_height);
                }
            });
        });
}

fn show_lane_panel(ui: &mut Ui, workload: &Workload, lane: usize, panel_height: f32) {
    let (panel_rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), panel_height), Sense::hover());
    let plot_rect = Rect::from_min_max(
        pos2(panel_rect.left(), panel_rect.top() + 24.0),
        panel_rect.max,
    );

    let painter = ui.painter();
    painter.rect_filled(plot_rect, 3.0, Color32::from_rgb(20, 24, 31));
    painter.text(
        pos2(panel_rect.left() + 4.0, panel_rect.top() + 10.0),
        Align2::LEFT_CENTER,
        format!("Lane {lane}"),
        FontId::proportional(13.0),
        ui.visuals().text_color(),
    );

    for fraction in [0.25_f32, 0.5, 0.75] {
        let y = plot_rect.bottom() - fraction * plot_rect.height();
        painter.line_segment(
            [pos2(plot_rect.left(), y), pos2(plot_rect.right(), y)],
            Stroke::new(1.0, Color32::from_white_alpha(24)),
        );
    }

    let inner_rect = plot_rect.shrink2(vec2(8.0, 6.0));
    let points = workload
        .curve(lane)
        .take(CURVE_POINT_COUNT)
        .enumerate()
        .map(|(index, value)| {
            let x_fraction = index as f32 / (CURVE_POINT_COUNT - 1) as f32;
            let x = inner_rect.left() + x_fraction * inner_rect.width();
            let y = inner_rect.bottom() - value.clamp(0.0, 1.0) * inner_rect.height();
            Pos2::new(x, y)
        })
        .collect::<Vec<_>>();

    if points.len() >= 2 {
        painter.line(points, Stroke::new(1.5, lane_color(lane)));
    }
}

fn lane_color(lane: usize) -> Color32 {
    match lane % LANE_COUNT {
        0 => Color32::from_rgb(76, 158, 255),
        1 => Color32::from_rgb(64, 205, 190),
        2 => Color32::from_rgb(132, 204, 22),
        3 => Color32::from_rgb(250, 204, 21),
        4 => Color32::from_rgb(251, 146, 60),
        5 => Color32::from_rgb(244, 114, 182),
        6 => Color32::from_rgb(167, 139, 250),
        _ => Color32::from_rgb(248, 113, 113),
    }
}

fn show_cells(workload: &mut Workload, ui: &mut Ui) {
    let row_count = workload.cells.len();
    let total_rows = row_count.saturating_add(1);
    let row_height = ui.spacing().interact_size.y.max(24.0);
    let horizontal_spacing = ui.spacing().item_spacing.x;
    let table_width = TABLE_ROW_HEADER_WIDTH + TABLE_COLUMN_WIDTH * 8.0 + horizontal_spacing * 8.0;

    ui.horizontal(|ui| {
        ui.strong("Cells");
        ui.separator();
        ui.label(format!(
            "{row_count} rows x 8 columns; only visible rows are instantiated"
        ));
    });
    ui.separator();

    ScrollArea::both()
        .id_salt("cells_table_scroll")
        .auto_shrink([false, false])
        .show_rows(ui, row_height, total_rows, |ui, row_range| {
            for table_row in row_range {
                ui.push_id(table_row, |ui| {
                    ui.horizontal(|ui| {
                        ui.set_min_width(table_width);

                        if table_row == 0 {
                            ui.add_sized(
                                [TABLE_ROW_HEADER_WIDTH, row_height],
                                Label::new(RichText::new("Row").strong()),
                            );
                            for lane in 0..8 {
                                ui.add_sized(
                                    [TABLE_COLUMN_WIDTH, row_height],
                                    Label::new(RichText::new(format!("Lane {lane}")).strong()),
                                );
                            }
                            return;
                        }

                        let row_index = table_row - 1;
                        let Some(row) = workload.cells.get_mut(row_index) else {
                            return;
                        };

                        ui.add_sized(
                            [TABLE_ROW_HEADER_WIDTH, row_height],
                            Label::new(format!("{row_index:05}")),
                        );
                        for value in row.iter_mut() {
                            ui.add_sized(
                                [TABLE_COLUMN_WIDTH, row_height],
                                DragValue::new(value)
                                    .range(0.0..=1.0)
                                    .speed(0.001)
                                    .fixed_decimals(4),
                            );
                        }
                    });
                });
            }
        });
}

#[test]
fn render_docked_panels_without_display() {
    let mut app = PrototypeApp::new();
    let ctx = Context::default();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
        ..Default::default()
    };
    let mut result = ctx.run_ui(input, |ui| app.show_root_ui(ui));
    result.textures_delta.clear();
    assert!(result.shapes.len() > 8);
    for tab in [Tab::Curves, Tab::Cells] {
        assert!(app.dock_state.find_tab(&tab).is_some());
    }
}
