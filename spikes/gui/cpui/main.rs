use std::collections::BTreeSet;
use std::env;
use std::path::PathBuf;
use std::time::Duration;

use cpui::{
    Align, App, Color, Font, LineCap, Options, Painter, Path, Rect, Sizing, StrokeStyle,
    TableColumn, Ui, Window,
};

mod workload;
use workload::Workload;

const CURVE_COUNT: usize = 8;
const CURVE_SAMPLES: usize = 1024;
const CURVE_ROWS: usize = 4;
const CURVE_COLUMNS: usize = 2;
const CALIBRATION_WINDOW: &str = "calibration-cells";
const LANE_COLORS: [u32; CURVE_COUNT] = [
    0x2563EB, 0xDC2626, 0x16A34A, 0xD97706, 0x7C3AED, 0x0891B2, 0xDB2777, 0x4F46E5,
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelPlacement {
    Docked,
    Floating,
    SeparateWindow,
}

#[derive(Default)]
struct TableState {
    selected: Option<usize>,
    selection: BTreeSet<usize>,
    column_widths: Vec<f32>,
}

struct DemoApp {
    workload: Workload,
    placement: PanelPlacement,
    table: TableState,
    docked_width: f32,
    floating_at: (f32, f32),
    floating_size: (f32, f32),
    last_main_frame: Option<Duration>,
}

impl DemoApp {
    fn new(workload: Workload) -> Self {
        Self {
            workload,
            placement: PanelPlacement::Docked,
            table: TableState::default(),
            docked_width: 560.0,
            floating_at: (440.0, 88.0),
            floating_size: (620.0, 520.0),
            last_main_frame: None,
        }
    }

    fn main_window(&mut self, ui: &mut Ui<'_>) {
        ui.column().fill().children(|ui| {
            self.main_toolbar(ui);
            self.workspace(ui);
        });
    }

    fn main_toolbar(&mut self, ui: &mut Ui<'_>) {
        let separate_open = ui.is_window_open(calibration_window());
        ui.row().w_fill().px(14).py(10).gap(8).children(|ui| {
            ui.heading("OpenAPE calibration prototype");
            ui.text(format_args!(
                "{} curves x {} samples  |  {} rows x 8 cells",
                CURVE_COUNT,
                CURVE_SAMPLES,
                self.workload.cells.len()
            ))
            .muted();
            ui.spacer();
            if separate_open {
                ui.text("Calibration window open").muted();
                if ui.button("Focus").outline().clicked() {
                    ui.open_window(calibration_window(), calibration_window_options());
                }
            } else {
                if placement_button(ui, "Dock", self.placement == PanelPlacement::Docked) {
                    self.placement = PanelPlacement::Docked;
                }
                if placement_button(ui, "Float", self.placement == PanelPlacement::Floating) {
                    self.placement = PanelPlacement::Floating;
                }
                if placement_button(
                    ui,
                    "Window",
                    self.placement == PanelPlacement::SeparateWindow,
                ) {
                    self.placement = PanelPlacement::SeparateWindow;
                    ui.open_window(calibration_window(), calibration_window_options());
                }
            }
        });
    }

    fn workspace(&mut self, ui: &mut Ui<'_>) {
        match self.placement {
            PanelPlacement::Docked => {
                let docked_width = &mut self.docked_width;
                let workload = &mut self.workload;
                let table = &mut self.table;
                ui.resizable(docked_width)
                    .size_second()
                    .min(420)
                    .max(760)
                    .min_rest(360)
                    .first(|ui| curves_panel(ui, &*workload))
                    .second(|ui| calibration_panel(ui, workload, table));
            }
            PanelPlacement::Floating => {
                curves_panel(ui, &self.workload);
                self.floating_calibration(ui);
            }
            PanelPlacement::SeparateWindow => {
                curves_panel(ui, &self.workload);
            }
        }
    }

    fn floating_calibration(&mut self, ui: &mut Ui<'_>) {
        let floating_at = &mut self.floating_at;
        let floating_size = &mut self.floating_size;
        let workload = &mut self.workload;
        let table = &mut self.table;
        let panel = ui
            .floating_panel(floating_at)
            .title("Calibration cells")
            .closable()
            .resizable(floating_size)
            .min_size(520, 360);
        let ((), response) =
            panel.children_with_response(|ui| calibration_panel(ui, workload, table));
        if response.closed() {
            self.placement = PanelPlacement::Docked;
        }
    }

    fn calibration_window(&mut self, ui: &mut Ui<'_>) {
        ui.column().fill().children(|ui| {
            ui.row().w_fill().px(12).py(10).gap(8).children(|ui| {
                ui.heading("Calibration cells");
                ui.spacer();
                if ui.button("Dock to main").outline().clicked() {
                    self.placement = PanelPlacement::Docked;
                    ui.close_window();
                }
                if ui.button("Float over main").outline().clicked() {
                    self.placement = PanelPlacement::Floating;
                    ui.close_window();
                }
            });
            calibration_panel(ui, &mut self.workload, &mut self.table);
        });
    }
}

impl App for DemoApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if ui.window() == calibration_window() {
            self.calibration_window(ui);
            return;
        }

        let elapsed = ui.elapsed();
        if self.last_main_frame != Some(elapsed) {
            self.workload.advance();
            self.last_main_frame = Some(elapsed);
        }

        self.main_window(ui);
        ui.request_repaint();
    }
}

fn placement_button(ui: &mut Ui<'_>, label: &str, active: bool) -> bool {
    if active {
        ui.button(label).primary().clicked()
    } else {
        ui.button(label).outline().clicked()
    }
}

fn calibration_window() -> Window {
    Window::named(CALIBRATION_WINDOW)
}

fn calibration_window_options() -> Options {
    Options::new("OpenAPE calibration cells")
        .size(1040, 720)
        .min_size(640, 360)
}

fn curves_panel(ui: &mut Ui<'_>, workload: &Workload) {
    ui.column().fill().p(10).gap(8).children(|ui| {
        for chart_row in 0..CURVE_ROWS {
            ui.row().fill().gap(8).children(|ui| {
                for chart_column in 0..CURVE_COLUMNS {
                    let lane = chart_row * CURVE_COLUMNS + chart_column;
                    let color = Color::hex(LANE_COLORS[lane]);
                    ui.canvas(Sizing::FILL, Sizing::FILL).paint(move |painter| {
                        paint_curve(painter, lane, color, workload.curve(lane));
                    });
                }
            });
        }
    });
}

fn paint_curve<I>(painter: &mut Painter<'_>, lane: usize, color: Color, samples: I)
where
    I: Iterator<Item = f32>,
{
    let (width, height) = painter.size();
    if width <= 0.0 || height <= 0.0 {
        return;
    }

    let (background, grid, caption) = {
        let theme = painter.theme();
        (
            theme.background,
            theme.border.alpha(0.65),
            theme.muted_foreground,
        )
    };
    painter.rect(Rect::new(0.0, 0.0, width, height), background);
    painter.text(
        Font::ui(12.0).bold(),
        (10.0, 7.0),
        format_args!("lane {lane}"),
        color,
    );
    if width >= 72.0 {
        painter.text(Font::mono(10.0), (width - 38.0, 8.0), "0..1", caption);
    }

    let plot_left = 12.0;
    let plot_right = (width - 12.0).max(plot_left);
    let plot_top = 28.0;
    let plot_bottom = (height - 10.0).max(plot_top);
    let plot_width = plot_right - plot_left;
    let plot_height = plot_bottom - plot_top;

    for grid_line in 0..=4 {
        let ratio = grid_line as f32 / 4.0;
        let y = plot_top + plot_height * ratio;
        painter.line((plot_left, y), (plot_right, y), 1.0, grid);
    }

    let mut curve = Path::new();
    let x_denominator = CURVE_SAMPLES.saturating_sub(1) as f32;
    for (sample_index, sample) in samples.take(CURVE_SAMPLES).enumerate() {
        if !sample.is_finite() {
            continue;
        }
        let x = plot_left + plot_width * sample_index as f32 / x_denominator;
        let y = plot_bottom - plot_height * sample.clamp(0.0, 1.0);
        if curve.is_empty() {
            curve.move_to(x, y);
        } else {
            curve.line_to(x, y);
        }
    }

    if !curve.is_empty() {
        painter.stroke_path(&curve, StrokeStyle::new(1.5).cap(LineCap::Round), color);
    }
}

fn calibration_panel(ui: &mut Ui<'_>, workload: &mut Workload, state: &mut TableState) {
    let columns = [
        TableColumn::new("Row").w(68).align(Align::End),
        TableColumn::new("Cell 0").w(112).resizable(),
        TableColumn::new("Cell 1").w(112).resizable(),
        TableColumn::new("Cell 2").w(112).resizable(),
        TableColumn::new("Cell 3").w(112).resizable(),
        TableColumn::new("Cell 4").w(112).resizable(),
        TableColumn::new("Cell 5").w(112).resizable(),
        TableColumn::new("Cell 6").w(112).resizable(),
        TableColumn::new("Cell 7").w(112).resizable(),
    ];
    let row_count = workload.cells.len();
    let selected_count = state.selection.len();
    let cells = &mut workload.cells;
    let selected = &mut state.selected;
    let selection = &mut state.selection;
    let column_widths = &mut state.column_widths;

    ui.column().fill().p(10).gap(8).children(|ui| {
        ui.row().w_fill().gap(8).children(|ui| {
            ui.heading("Calibration cells");
            ui.spacer();
            ui.text(format_args!("{selected_count} selected"))
                .muted()
                .text_sm();
        });
        ui.text("Only rows near the viewport are built and painted.")
            .muted()
            .text_sm();
        ui.table(&columns, row_count)
            .row_height(30)
            .h_fill()
            .scrollbar_gutter()
            .selected(selected)
            .selection(selection)
            .column_widths(column_widths)
            .show(|row, row_index| {
                row.text(format_args!("{row_index:05}")).mono().muted();
                for value in &mut cells[row_index] {
                    row.cell(|ui| {
                        ui.number_input(value, 0.0..=1.0)
                            .step(0.01)
                            .decimals(3)
                            .small()
                            .w_fill();
                    });
                }
            });
    });
}

fn parse_demo_argument() -> Result<PathBuf, String> {
    let mut arguments = env::args_os().skip(1);
    let flag = arguments
        .next()
        .ok_or_else(|| "usage: cpui-m7-03-demo --demo <capture.txt>".to_owned())?;
    if flag.to_str() != Some("--demo") {
        return Err("usage: cpui-m7-03-demo --demo <capture.txt>".to_owned());
    }
    let capture_path = arguments
        .next()
        .ok_or_else(|| "usage: cpui-m7-03-demo --demo <capture.txt>".to_owned())?;
    if capture_path.is_empty() {
        return Err("capture path must not be empty".to_owned());
    }
    if arguments.next().is_some() {
        return Err("unexpected extra command-line argument".to_owned());
    }
    Ok(PathBuf::from(capture_path))
}

fn main() -> Result<(), cpui::Error> {
    let capture_path = parse_demo_argument().unwrap_or_else(|message| {
        eprintln!("{message}");
        std::process::exit(2);
    });
    let workload = Workload::load();
    let title = capture_path
        .file_name()
        .and_then(|name| name.to_str())
        .map_or_else(
            || "OpenAPE M7-03 CPUI".to_owned(),
            |name| format!("OpenAPE M7-03 CPUI - {name}"),
        );
    let options = Options::new(title).size(1440, 900).min_size(900, 600);
    cpui::run(options, DemoApp::new(workload))
}
