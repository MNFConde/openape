use super::{WorkspaceModel, format_number, markers::MarkerKind};
use gpui::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, Theme,
        button::{Button, ButtonVariants as _},
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        h_flex,
        plot::{PlotLabel, label::Text as PlotText},
        v_flex,
    },
    *,
};
use openape_workbench::{Point as SamplePoint, Workbench};
use std::collections::VecDeque;
use std::rc::Rc;

mod library;
mod playback;
mod recordings;
use recordings::Recordings;

#[cfg(test)]
mod p8;
#[cfg(test)]
mod p904;

const LANE_HEIGHT: f32 = 204.0;
const PLOT_LEFT: f32 = 64.0;
const PLOT_RIGHT: f32 = 8.0;
const PLOT_TOP: f32 = 6.0;
const PLOT_BOTTOM: f32 = 18.0;
const TIME_ZOOM_MIN: f64 = 1.0;
const TIME_ZOOM_MAX: f64 = 64.0;
const VALUE_ZOOM_MIN: f64 = 1.0;
const VALUE_ZOOM_MAX: f64 = 64.0;
const ZOOM_STEP: f64 = 1.35;
const MAX_DOWNSAMPLE_BUCKETS: usize = 1024;
const HOVER_LIST_MAX_HEIGHT: f32 = 104.0;
const SHARED_LEGEND_MAX_HEIGHT: f32 = 84.0;
const SHARED_MIXED_HEIGHT: f32 = 286.0;
const PLAYBACK_SOURCE: usize = usize::MAX;
const SHARED_SOURCE: usize = usize::MAX - 1;
const AXIS_TICKS: usize = 3;
const TIME_TICKS: usize = 4;
const MARKER_HOVER_FRACTION: f64 = 0.012;
const MARKER_BADGE_HEIGHT: f32 = 12.0;
const MARKER_BADGE_GAP: f32 = 2.0;
const MARKER_BADGE_ROWS: usize = 3;

// GPUI 同一界面线程上的所有图表累计值。实窗验收只开一个工作台。
thread_local! {
    static CHART_PAINTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static DOWNSAMPLES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(super) struct CurvePanel {
    model: Entity<WorkspaceModel>,
    focus: FocusHandle,
    _model_observer: Subscription,
    interaction: CurveInteraction,
    recordings: Recordings,
}

impl CurvePanel {
    pub(super) fn assisted_cursors(&self) -> [Option<u64>; 2] {
        self.interaction.cursors
    }
    pub(super) fn set_assisted_cursors(
        &mut self,
        values: [Option<u64>; 2],
        cx: &mut Context<Self>,
    ) {
        if values != self.interaction.cursors {
            self.interaction.clear_cursors();
            self.interaction.cursors = values;
            cx.notify();
        }
    }

    pub(super) fn new(model: Entity<WorkspaceModel>, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let model_observer = cx.observe(&model, |this, _, cx| {
            if this.model.read(cx).data.chart_hidden() {
                this.release_chart_resources();
            }
            let playback = this.model.read(cx).playback.is_some();
            if playback {
                cx.notify();
                return;
            }
            this.interaction.leave_playback();
            if this.model.read(cx).selected().is_empty() {
                this.release_chart_resources();
            }
            cx.notify();
        });
        let mut panel = Self {
            model,
            focus,
            _model_observer: model_observer,
            interaction: CurveInteraction::default(),
            recordings: Recordings::default(),
        };
        panel.refresh_recordings(cx);
        panel
    }

    fn release_chart_resources(&mut self) {
        self.interaction.reset();
    }

    fn set_chart_hidden(&mut self, hidden: bool, cx: &mut Context<Self>) {
        let changed = self.model.update(cx, |model, cx| {
            let changed = model.data.set_chart_hidden(hidden);
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            if hidden {
                self.release_chart_resources();
            }
            cx.notify();
        }
    }

    pub(super) fn preview_approved(
        &mut self,
        number: u64,
        time_us: u64,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let model = self.model.read(cx);
        let range = marker_range(model);
        let Some((start, end)) = range else {
            return Err("MCP_STOP: 当前没有图表数据".into());
        };
        let matching = model
            .markers
            .iter()
            .filter(|marker| {
                marker.kind == MarkerKind::Success
                    && marker.number == number
                    && marker.time_us == time_us
            })
            .collect::<Vec<_>>();
        if model.data.chart_hidden() || !(start..=end).contains(&time_us) || matching.len() != 1 {
            return Err("MCP_STOP: 标记不唯一或已不在当前图表范围内".into());
        }
        self.interaction.focus_marker(
            ChartMarker {
                id: matching[0].id,
                number: matching[0].number,
                kind: matching[0].kind,
                time_us,
            },
            range,
        );
        cx.notify();
        Ok(())
    }

    fn jump_marker(
        &mut self,
        direction: MarkerDirection,
        full_range: Option<(u64, u64)>,
        cx: &mut Context<Self>,
    ) {
        let markers = snapshot_markers(self.model.read(cx));
        if self
            .interaction
            .jump_marker(markers.as_slice(), direction, full_range)
            .is_some()
        {
            cx.notify();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DragState {
    cursor: Option<usize>,
    source: usize,
    last_x: f32,
    last_y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Viewport {
    time_zoom: f64,
    time_center: f64,
    value_zoom: f64,
    value_center: f64,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            time_zoom: TIME_ZOOM_MIN,
            time_center: 0.5,
            value_zoom: VALUE_ZOOM_MIN,
            value_center: 0.5,
        }
    }
}

impl Viewport {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn zoom_time(&mut self, factor: f64, anchor: f64) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let anchor = anchor.clamp(0.0, 1.0);
        let anchor_normalized =
            self.time_center + (anchor - 0.5) / self.time_zoom.clamp(TIME_ZOOM_MIN, TIME_ZOOM_MAX);
        let next_zoom = (self.time_zoom * factor).clamp(TIME_ZOOM_MIN, TIME_ZOOM_MAX);
        self.time_zoom = next_zoom;
        self.time_center =
            clamp_view_center(anchor_normalized - (anchor - 0.5) / next_zoom, next_zoom);
    }

    fn zoom_value(&mut self, factor: f64, anchor: f64) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let anchor = anchor.clamp(0.0, 1.0);
        let anchor_normalized = self.value_center
            + (0.5 - anchor) / self.value_zoom.clamp(VALUE_ZOOM_MIN, VALUE_ZOOM_MAX);
        let next_zoom = (self.value_zoom * factor).clamp(VALUE_ZOOM_MIN, VALUE_ZOOM_MAX);
        self.value_zoom = next_zoom;
        self.value_center =
            clamp_view_center(anchor_normalized - (0.5 - anchor) / next_zoom, next_zoom);
    }

    fn pan_time(&mut self, delta_fraction: f64) {
        if self.time_zoom <= TIME_ZOOM_MIN {
            self.time_center = 0.5;
            return;
        }
        self.time_center = clamp_view_center(
            self.time_center - delta_fraction / self.time_zoom,
            self.time_zoom,
        );
    }

    fn pan_value(&mut self, delta_fraction: f64) {
        if self.value_zoom <= VALUE_ZOOM_MIN {
            self.value_center = 0.5;
            return;
        }
        self.value_center = clamp_view_center(
            self.value_center + delta_fraction / self.value_zoom,
            self.value_zoom,
        );
    }

    fn time_window(&self, full_start: u64, full_end: u64) -> TimeWindow {
        if full_end <= full_start {
            return TimeWindow {
                start_us: full_start,
                end_us: full_start,
            };
        }
        let zoom = self.time_zoom.clamp(TIME_ZOOM_MIN, TIME_ZOOM_MAX);
        if zoom <= TIME_ZOOM_MIN {
            return TimeWindow {
                start_us: full_start,
                end_us: full_end,
            };
        }
        let full_span = full_end - full_start;
        let visible_span = ((full_span as f64) / zoom)
            .round()
            .clamp(1.0, full_span as f64) as u64;
        let center = clamp_view_center(self.time_center, zoom);
        let center_offset = ((full_span as f64) * center).round() as u64;
        let max_start = full_end.saturating_sub(visible_span);
        let start = full_start
            .saturating_add(center_offset)
            .saturating_sub(visible_span / 2)
            .min(max_start);
        TimeWindow {
            start_us: start,
            end_us: start.saturating_add(visible_span).min(full_end),
        }
    }

    fn focus_time(&mut self, full_start: u64, full_end: u64, time_us: u64) {
        if full_end <= full_start {
            self.time_center = 0.5;
            return;
        }
        let fraction = ((time_us.saturating_sub(full_start)) as f64
            / (full_end - full_start) as f64)
            .clamp(0.0, 1.0);
        self.time_center = clamp_view_center(fraction, self.time_zoom);
    }

    fn value_window(&self, auto_min: f64, auto_max: f64) -> (f64, f64) {
        let (minimum, maximum) = if auto_min <= auto_max {
            (auto_min, auto_max)
        } else {
            (auto_max, auto_min)
        };
        let span = maximum - minimum;
        if !span.is_finite() || span <= 0.0 {
            return (minimum - 1.0, maximum + 1.0);
        }
        let zoom = self.value_zoom.clamp(VALUE_ZOOM_MIN, VALUE_ZOOM_MAX);
        if zoom <= VALUE_ZOOM_MIN {
            return (minimum, maximum);
        }
        let visible_span = span / zoom;
        let center = minimum + span * clamp_view_center(self.value_center, zoom);
        let start = (center - visible_span / 2.0).clamp(minimum, maximum - visible_span);
        (start, start + visible_span)
    }
}

fn clamp_view_center(center: f64, zoom: f64) -> f64 {
    let half = (0.5 / zoom.max(1.0)).min(0.5);
    center.clamp(half, 1.0 - half)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkerDirection {
    Previous,
    Next,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct CurveInteraction {
    viewport: Viewport,
    hover_source: Option<usize>,
    hover_fraction: Option<f32>,
    drag: Option<DragState>,
    armed_cursor: Option<usize>,
    cursors: [Option<u64>; 2],
    preview_marker: Option<ChartMarker>,
}

impl CurveInteraction {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn leave_playback(&mut self) {
        self.armed_cursor = None;
        self.cursors = [None; 2];
        if self.hover_source == Some(PLAYBACK_SOURCE) {
            self.hover_source = None;
            self.hover_fraction = None;
        }
        if self.drag.is_some_and(|drag| drag.source == PLAYBACK_SOURCE) {
            self.drag = None;
        }
    }

    fn hover_for(&self, source: usize) -> Option<f32> {
        (self.hover_source == Some(source))
            .then_some(self.hover_fraction)
            .flatten()
    }

    fn clear_hover_and_drag(&mut self) {
        self.hover_source = None;
        self.hover_fraction = None;
        self.drag = None;
    }

    fn clear_cursors(&mut self) {
        self.armed_cursor = None;
        self.cursors = [None; 2];
        self.drag = None;
    }

    fn clear_preview_marker(&mut self) -> bool {
        self.preview_marker.take().is_some()
    }

    fn jump_marker(
        &mut self,
        markers: &[ChartMarker],
        direction: MarkerDirection,
        full_range: Option<(u64, u64)>,
    ) -> Option<ChartMarker> {
        let target = adjacent_marker(markers, self.preview_marker, direction)?;
        self.focus_marker(target, full_range);
        Some(target)
    }

    fn focus_marker(&mut self, target: ChartMarker, full_range: Option<(u64, u64)>) {
        self.preview_marker = Some(target);
        self.hover_source = None;
        self.hover_fraction = None;
        self.drag = None;
        if let Some((start, end)) = full_range {
            self.viewport.focus_time(start, end, target.time_us);
        }
    }

    fn pointer_down(
        &mut self,
        source: usize,
        cursor: Option<usize>,
        x: f64,
        y: f64,
        time_window: TimeWindow,
    ) {
        let x = x as f32;
        let y = y as f32;
        if let Some(index) = cursor {
            self.armed_cursor = None;
            self.cursors[index] = Some(time_window.time_at(f64::from(x)));
        }
        self.drag = Some(DragState {
            cursor,
            source,
            last_x: x,
            last_y: y,
        });
        self.hover_source = Some(source);
        self.hover_fraction = Some(x);
    }

    fn pointer_move(
        &mut self,
        source: usize,
        hover: Option<f32>,
        raw: (f64, f64),
        pressed: bool,
        shift: bool,
        time_window: TimeWindow,
    ) -> bool {
        if self.drag.is_some_and(|drag| drag.source != source) {
            return false;
        }
        let mut changed = false;
        if let Some(fraction) = hover {
            if self.hover_source != Some(source) || self.hover_fraction != Some(fraction) {
                self.hover_source = Some(source);
                self.hover_fraction = Some(fraction);
                changed = true;
            }
        } else if self.hover_source == Some(source) {
            self.hover_source = None;
            self.hover_fraction = None;
            changed = true;
        }
        if pressed {
            if let Some(drag) = self.drag
                && drag.source == source
            {
                let dx = raw.0 - f64::from(drag.last_x);
                let dy = raw.1 - f64::from(drag.last_y);
                if let Some(index) = drag.cursor {
                    self.cursors[index] = Some(time_window.time_at(raw.0));
                } else if shift {
                    self.viewport.pan_value(dy);
                } else {
                    self.viewport.pan_time(dx);
                }
                let x = raw.0 as f32;
                let y = raw.1 as f32;
                self.drag = Some(DragState {
                    cursor: drag.cursor,
                    source,
                    last_x: x,
                    last_y: y,
                });
                self.hover_source = Some(source);
                self.hover_fraction = Some(x);
                changed = true;
            }
        } else if self.drag.is_some_and(|drag| drag.source == source) {
            self.drag = None;
            changed = true;
        }
        changed
    }

    fn pointer_up(&mut self, source: usize) -> bool {
        if self.drag.is_some_and(|drag| drag.source == source) {
            self.drag = None;
            true
        } else {
            false
        }
    }

    fn pointer_exit(&mut self, source: usize) -> bool {
        let mut changed = false;
        if self.hover_source == Some(source) {
            self.hover_source = None;
            self.hover_fraction = None;
            changed = true;
        }
        if self.drag.is_some_and(|drag| drag.source == source) {
            self.drag = None;
            changed = true;
        }
        changed
    }

    fn zoom(&mut self, factor: f64, anchor: Option<(f64, f64)>, value_axis: bool, source: usize) {
        let (x, y) = anchor.unwrap_or((0.5, 0.5));
        if value_axis {
            self.viewport.zoom_value(factor, y);
        } else {
            self.viewport.zoom_time(factor, x);
        }
        if let Some((x, _)) = anchor {
            self.hover_source = Some(source);
            self.hover_fraction = Some(x as f32);
        } else if self.hover_source == Some(source) {
            self.hover_source = None;
            self.hover_fraction = None;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TimeWindow {
    start_us: u64,
    end_us: u64,
}

impl TimeWindow {
    fn empty(at: u64) -> Self {
        Self {
            start_us: at,
            end_us: at,
        }
    }

    fn span_us(self) -> u64 {
        self.end_us.saturating_sub(self.start_us)
    }

    fn fraction_of(self, time_us: u64) -> f64 {
        if self.end_us <= self.start_us {
            return 0.0;
        }
        let offset = time_us.saturating_sub(self.start_us);
        ((offset as f64) / (self.span_us() as f64)).clamp(0.0, 1.0)
    }

    fn time_at(self, fraction: f64) -> u64 {
        let offset = (self.span_us() as f64 * fraction.clamp(0.0, 1.0)).round() as u64;
        self.start_us.saturating_add(offset).min(self.end_us)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct SignalMeta {
    unit: String,
    period_us: u32,
}

#[derive(Clone, Debug)]
struct PreparedSeries {
    id: String,
    index: usize,
    unit: String,
    visible: Vec<(u64, f64)>,
    breaks: Vec<usize>,
    full_range: Option<(f64, f64)>,
    latest: Option<SamplePoint>,
    total_points: usize,
}

#[derive(Clone, Debug)]
struct ChartSeries {
    color_index: usize,
    points: Vec<(u64, f64)>,
    breaks: Vec<usize>,
    domain: (f64, f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChartMarker {
    id: u64,
    number: u64,
    kind: MarkerKind,
    time_us: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MarkerDetail {
    label: String,
    time_us: u64,
    detail: String,
}

impl MarkerDetail {
    fn text(&self) -> String {
        let detail = self.detail.trim();
        if detail.is_empty() {
            format!("事件 {} · {} µs", self.label, self.time_us)
        } else {
            format!("事件 {} · {} µs · {detail}", self.label, self.time_us)
        }
    }
}

#[derive(Clone, Copy)]
struct ChartColors {
    border: Hsla,
    grid: Hsla,
    muted: Hsla,
    warning: Hsla,
    warning_foreground: Hsla,
    dark: bool,
}

#[derive(Clone, Copy)]
struct ChartView {
    cursors: [Option<u64>; 2],
    time_window: TimeWindow,
    viewport: Viewport,
    hover: Option<f32>,
    preview_marker: Option<ChartMarker>,
    colors: ChartColors,
}

#[derive(Clone, Copy)]
struct PlotOptions {
    pixels: usize,
    full_range: Option<(u64, u64)>,
    viewport: Viewport,
    hover: Option<f32>,
    preview_marker: Option<ChartMarker>,
}

#[derive(Clone, Copy)]
struct ReadoutColors {
    dark: bool,
    border: Hsla,
    muted: Hsla,
    foreground: Hsla,
    warning: Hsla,
}

#[derive(Clone, Debug, PartialEq)]
struct HoverRow {
    id: String,
    color_index: usize,
    unit: String,
    sample: Option<SamplePoint>,
    stale: bool,
}

impl BasePanel for CurvePanel {
    fn panel_name(&self) -> &'static str {
        "ObservationCurvePanel"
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let view = cx.entity();
        let open_locked = {
            let model = self.model.read(cx);
            model.saving || model.recording.is_some()
        };
        let recording_area = self.recording_area(
            view.clone(),
            theme,
            open_locked,
            super::density(window).recordings,
        );
        if self.model.read(cx).data.chart_hidden() {
            let (selected_count, playback_tracks) = {
                let model = self.model.read(cx);
                (
                    model.selected().len(),
                    model.playback.as_ref().map(Vec::len),
                )
            };
            let title = if playback_tracks.is_some() {
                "MF4 回放"
            } else {
                "观测曲线"
            };
            let hint = match playback_tracks {
                Some(tracks) => {
                    format!("图表已隐藏 · {tracks} 路回放与游标资源已释放，采集、录制与历史继续")
                }
                None => format!(
                    "图表已隐藏 · {selected_count} 路引用保持不变，采集、订阅、历史与 F6 窗口录制继续"
                ),
            };
            let hint = format!(
                "{hint} · 界面累计绘制 {} 降采样 {}",
                CHART_PAINTS.get(),
                DOWNSAMPLES.get()
            );
            return v_flex()
                .w_full()
                .p_3()
                .gap_2()
                .child(recording_area)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_none()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .id("hidden-chart-status")
                                .role(gpui::accesskit::Role::Label)
                                .aria_value(hint.clone())
                                .child(hint),
                        )
                        .child(chart_toggle_button(view.clone(), true)),
                )
                .into_any_element();
        }
        let markers = snapshot_markers(self.model.read(cx));
        let preview_marker = self
            .interaction
            .preview_marker
            .filter(|marker| markers.contains(marker));
        self.interaction.preview_marker = preview_marker;
        let preview_detail =
            preview_marker.and_then(|marker| marker_detail_at(self.model.read(cx), marker));
        let readout_colors = ReadoutColors {
            dark: theme.is_dark(),
            border: theme.border,
            muted: theme.muted,
            foreground: theme.muted_foreground,
            warning: theme.warning,
        };
        let pixels = ((f32::from(window.viewport_size().width) - 520.0).max(1.0) as usize)
            .clamp(1, MAX_DOWNSAMPLE_BUCKETS);
        if let Some(tracks) = self.model.read(cx).playback.as_ref() {
            return self.render_playback(
                playback::PlaybackView {
                    tracks,
                    recording_area,
                    markers,
                    preview_detail,
                    readout_colors,
                    pixels,
                },
                cx,
            );
        }

        let (selected_count, full_range, metas, shared_entries, independent_entries) = {
            let model = self.model.read(cx);
            let selected = model.selected();
            let metas = selected
                .iter()
                .map(|id| {
                    let details = model.snapshot.signals.get(id);
                    SignalMeta {
                        unit: details
                            .map(|details| details.unit.clone())
                            .unwrap_or_default(),
                        period_us: details.map_or(0, |details| details.period_us),
                    }
                })
                .collect::<Vec<_>>();
            let shared = model.data.shared_members();
            let (shared_entries, independent_entries) = partition_shared_entries(selected, shared);
            (
                selected.len(),
                selected_time_range(&model.data, selected),
                metas,
                shared_entries,
                independent_entries,
            )
        };
        let visible_window = full_range
            .map(|(start, end)| self.interaction.viewport.time_window(start, end))
            .unwrap_or_else(|| TimeWindow::empty(0));
        let hover_source_active = self.interaction.hover_source.is_some_and(|source| {
            if source == SHARED_SOURCE {
                !shared_entries.is_empty()
            } else {
                source < selected_count
            }
        });
        let hover_info = if selected_count > 0
            && hover_source_active
            && let (Some(fraction), Some((full_start, full_end))) =
                (self.interaction.hover_fraction, full_range)
        {
            let window = self.interaction.viewport.time_window(full_start, full_end);
            let hover_time = window.time_at(f64::from(fraction));
            let rows = {
                let model = self.model.read(cx);
                build_hover_rows(&model.data, model.selected(), &metas, hover_time)
            };
            Some((hover_time, rows))
        } else {
            None
        };
        let hover_marker = if hover_source_active {
            hover_marker_detail(
                self.model.read(cx),
                &markers,
                visible_window,
                self.interaction.hover_fraction,
            )
        } else {
            None
        };
        let hover_bar = match (hover_info.as_ref(), hover_marker.as_ref()) {
            (Some((time, rows)), marker) => {
                Some(hover_readout(rows, *time, marker, readout_colors))
            }
            (None, Some(marker)) => Some(marker_hover_bar(marker, readout_colors)),
            (None, None) => None,
        };
        let preview_bar = if selected_count > 0
            && hover_info.is_none()
            && hover_marker.is_none()
            && let (Some(marker), Some(detail)) = (preview_marker, preview_detail.as_ref())
        {
            let rows = {
                let model = self.model.read(cx);
                build_hover_rows(&model.data, model.selected(), &metas, marker.time_us)
            };
            Some(marker_preview_readout(&rows, detail, readout_colors))
        } else {
            None
        };
        let marker_controls = (selected_count > 0 && !markers.is_empty()).then(|| {
            marker_nav_controls(
                view.clone(),
                markers.as_slice(),
                preview_marker,
                full_range,
                theme.muted_foreground,
            )
        });

        let mut header_tail = h_flex().flex_none().items_center().gap_1().child(
            div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .id("curve-selected-count")
                .role(gpui::accesskit::Role::Label)
                .aria_value(format!("已选 {selected_count} 路"))
                .child(format!("已选 {selected_count} 路")),
        );
        if selected_count > 0 {
            header_tail = header_tail.child(zoom_controls(
                view.clone(),
                self.interaction.viewport,
                theme.muted_foreground,
            ));
            header_tail = header_tail.child(chart_toggle_button(view.clone(), false));
            let owner = self.model.clone();
            header_tail = header_tail.child(
                Button::new("clear-curves")
                    .xsmall()
                    .ghost()
                    .label("清空")
                    .on_click(move |_, _, cx| {
                        owner.update(cx, |model, cx| {
                            model.clear_selected();
                            cx.notify();
                        });
                    }),
            );
        }
        let header = h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("观测曲线"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("滚轮时间 · Ctrl+滚轮数值 · 拖动/Shift 平移 · 单路卡片“加入共轴”"),
            )
            .child(header_tail);

        let shared_build = {
            let model = self.model.read(cx);
            prepare_shared_axis(&shared_entries, &metas, &model.data, visible_window, pixels)
        };
        let axis_note_bar = shared_build
            .as_ref()
            .and_then(|shared| shared.note.clone())
            .map(|note| {
                div()
                    .w_full()
                    .text_xs()
                    .text_color(theme.warning)
                    .child(note)
            });
        let independent_count = independent_entries.len();
        let shared_card = shared_build.map(|PreparedSharedAxis { series, legend, .. }| {
            let shared_count = legend.len();
            let hover = self.interaction.hover_for(SHARED_SOURCE);
            let chart = chart_canvas(
                view.clone(),
                SHARED_SOURCE,
                series,
                markers.clone(),
                ChartView {
                    cursors: [None; 2],
                    time_window: visible_window,
                    viewport: self.interaction.viewport,
                    hover,
                    preview_marker,
                    colors: ChartColors {
                        border: theme.border,
                        grid: theme.chart_grid,
                        muted: theme.muted_foreground,
                        warning: theme.warning,
                        warning_foreground: theme.warning_foreground,
                        dark: theme.is_dark(),
                    },
                },
            );
            let mut legend_items = h_flex().w_full().flex_wrap().items_center().gap_2();
            for (id, index, count) in legend {
                let toggle_model = self.model.clone();
                let toggle_view = view.clone();
                let toggle_id = id.clone();
                legend_items = legend_items.child(
                    h_flex()
                        .max_w(px(280.))
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .size_2()
                                .flex_none()
                                .rounded_md()
                                .bg(curve_color(index, theme.is_dark())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(format!("{id} · {count} 点")),
                        )
                        .child(
                            Button::new(("unshare-curve", index))
                                .xsmall()
                                .ghost()
                                .label("移出共轴")
                                .on_click(move |_, _, cx| {
                                    toggle_view.update(cx, |this, cx| {
                                        this.interaction.clear_hover_and_drag();
                                        cx.notify();
                                    });
                                    toggle_model.update(cx, |model, cx| {
                                        model.data.toggle_shared(&toggle_id);
                                        cx.notify();
                                    });
                                }),
                        ),
                );
            }
            let detail = if independent_count > 0 {
                format!("其余 {independent_count} 路保持独立 · 点“移出共轴”恢复独立轴")
            } else {
                "点图例中的“移出共轴”恢复独立纵轴".to_owned()
            };
            v_flex()
                .size_full()
                .p_2()
                .gap_1()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_none()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("共轴 · {shared_count} 路")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(detail),
                        ),
                )
                .child(
                    div()
                        .id("curve-shared-legend")
                        .w_full()
                        .max_h(px(SHARED_LEGEND_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .child(legend_items),
                )
                .child(div().flex_1().min_h_0().child(chart))
                .into_any_element()
        });
        let independent_list = if independent_entries.is_empty() {
            None
        } else {
            let owner = self.model.clone();
            let view_for_list = view.clone();
            let entries = independent_entries;
            let count = entries.len();
            let options = PlotOptions {
                pixels,
                full_range,
                viewport: self.interaction.viewport,
                hover: self.interaction.hover_fraction,
                preview_marker,
            };
            let list_markers = markers.clone();
            let hover_source = self.interaction.hover_source;
            Some(
                div()
                    .size_full()
                    .child(
                        uniform_list("selected-curves", count, move |range, _, cx| {
                            range
                                .filter_map(|list_index| {
                                    let (index, id) = entries.get(list_index)?;
                                    let hover = (hover_source == Some(*index))
                                        .then_some(options.hover)
                                        .flatten();
                                    Some(curve_lane(
                                        view_for_list.clone(),
                                        owner.clone(),
                                        id.clone(),
                                        *index,
                                        list_markers.clone(),
                                        PlotOptions { hover, ..options },
                                        cx,
                                    ))
                                })
                                .collect()
                        })
                        .size_full(),
                    )
                    .into_any_element(),
            )
        };

        let content: AnyElement = if selected_count == 0 {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("尚未选择曲线"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("在左侧观测信号列表单击一行即可添加，再次单击取消。"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(
                            "可同时选择多路；默认各自独立，在单路卡片点“加入共轴”显式合并，空组不会自动共轴。",
                        ),
                )
                .into_any_element()
        } else if let Some(shared) = shared_card {
            if let Some(independent) = independent_list {
                v_flex()
                    .size_full()
                    .gap_2()
                    .child(
                        div()
                            .w_full()
                            .flex_none()
                            .h(px(SHARED_MIXED_HEIGHT))
                            .child(shared),
                    )
                    .child(div().flex_1().min_h_0().child(independent))
                    .into_any_element()
            } else {
                shared
            }
        } else if let Some(independent) = independent_list {
            independent
        } else {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_color(theme.muted_foreground)
                .child("暂无可显示的曲线")
                .into_any_element()
        };

        v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(recording_area)
            .child(header)
            .children(axis_note_bar)
            .children(marker_controls)
            .children(preview_bar)
            .children(hover_bar)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }
}

fn chart_toggle_button(view: Entity<CurvePanel>, hidden: bool) -> AnyElement {
    Button::new(if hidden {
        "curve-chart-show"
    } else {
        "curve-chart-toggle"
    })
    .xsmall()
    .ghost()
    .label(if hidden {
        "显示图表"
    } else {
        "隐藏图表"
    })
    .on_click(move |_, _, cx| {
        view.update(cx, |this, cx| {
            let hidden = !this.model.read(cx).data.chart_hidden();
            this.set_chart_hidden(hidden, cx);
        });
    })
    .into_any_element()
}

fn marker_nav_controls(
    view: Entity<CurvePanel>,
    markers: &[ChartMarker],
    preview_marker: Option<ChartMarker>,
    full_range: Option<(u64, u64)>,
    muted: Hsla,
) -> AnyElement {
    let marker_count = markers.len();
    let at_edge = |direction| {
        preview_marker.is_some() && adjacent_marker(markers, preview_marker, direction).is_none()
    };
    let title = match preview_marker {
        Some(marker) if marker.kind == MarkerKind::Success => format!(
            "标定标记 #{} · {} µs · 共 {marker_count} 个",
            marker.number, marker.time_us
        ),
        Some(marker) => format!(
            "{} · {} µs · 共 {marker_count} 个",
            if marker.kind == MarkerKind::Failure {
                "失败"
            } else {
                "回滚"
            },
            marker.time_us
        ),
        None if markers.iter().all(|m| m.kind == MarkerKind::Success) => {
            format!("标定标记 {marker_count} 个 · 可前后跳转预览")
        }
        None => format!("时间标记 {marker_count} 个 · 可前后跳转预览"),
    };
    let prev_view = view.clone();
    let next_view = view.clone();
    let mut row = h_flex()
        .w_full()
        .items_center()
        .gap_1()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(muted)
                .id("curve-marker-navigation-title")
                .role(gpui::accesskit::Role::Label)
                .aria_value(title.clone())
                .child(title),
        )
        .child(
            Button::new("curve-marker-prev")
                .xsmall()
                .ghost()
                .label("上一标记")
                .disabled(at_edge(MarkerDirection::Previous))
                .tooltip("跳到上一标定标记并预览该时刻")
                .on_click(move |_, _, cx| {
                    prev_view.update(cx, |this, cx| {
                        this.jump_marker(MarkerDirection::Previous, full_range, cx);
                    });
                }),
        )
        .child(
            Button::new("curve-marker-next")
                .xsmall()
                .ghost()
                .label("下一标记")
                .disabled(at_edge(MarkerDirection::Next))
                .tooltip("跳到下一标定标记并预览该时刻")
                .on_click(move |_, _, cx| {
                    next_view.update(cx, |this, cx| {
                        this.jump_marker(MarkerDirection::Next, full_range, cx);
                    });
                }),
        );
    if preview_marker.is_some() {
        row = row.child(
            Button::new("curve-marker-clear")
                .xsmall()
                .ghost()
                .label("取消预览")
                .tooltip("保留当前视窗，仅清除标记预览")
                .on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| {
                        if this.interaction.clear_preview_marker() {
                            cx.notify();
                        }
                    });
                }),
        );
    }
    row.into_any_element()
}

fn curve_lane(
    view: Entity<CurvePanel>,
    model: Entity<WorkspaceModel>,
    id: String,
    index: usize,
    markers: Rc<Vec<ChartMarker>>,
    options: PlotOptions,
    cx: &mut App,
) -> AnyElement {
    let theme = cx.theme();
    let window = options
        .full_range
        .map(|(start, end)| options.viewport.time_window(start, end))
        .unwrap_or_else(|| TimeWindow::empty(0));
    let prepared = {
        let model = model.read(cx);
        let Some(history) = model.data.curve(&id) else {
            return v_flex()
                .w_full()
                .h(px(LANE_HEIGHT))
                .items_center()
                .justify_center()
                .text_color(theme.muted_foreground)
                .child("该信号暂无曲线历史")
                .into_any_element();
        };
        let breaks = model.data.curve_breaks(&id).unwrap_or(&[]);
        prepare_series(
            id.clone(),
            index,
            String::new(),
            Some(history),
            breaks,
            window,
            options.pixels,
        )
    };

    let latest = prepared.latest.map(|point| {
        format!(
            "原始值 {}   ·   物理值 {}   ·   {} µs",
            point.raw,
            format_number(point.value),
            point.time_us
        )
    });
    let range = prepared.full_range;
    let total_points = prepared.total_points;
    let auto_domain = value_range(&prepared.visible)
        .map(|(minimum, maximum)| padded_domain(minimum, maximum))
        .unwrap_or((-1.0, 1.0));
    let chart = chart_canvas(
        view.clone(),
        index,
        vec![ChartSeries {
            color_index: index,
            points: prepared.visible,
            breaks: prepared.breaks,
            domain: auto_domain,
        }],
        markers,
        ChartView {
            cursors: [None; 2],
            time_window: window,
            viewport: options.viewport,
            hover: options.hover,
            preview_marker: options.preview_marker,
            colors: ChartColors {
                border: theme.border,
                grid: theme.chart_grid,
                muted: theme.muted_foreground,
                warning: theme.warning,
                warning_foreground: theme.warning_foreground,
                dark: theme.is_dark(),
            },
        },
    );
    let remove_model = model.clone();
    let remove_id = id.clone();
    let share_model = model.clone();
    let share_view = view;
    let share_id = id.clone();
    let mut heading = h_flex()
        .w_full()
        .items_center()
        .gap_1()
        .child(
            div()
                .size_2()
                .flex_none()
                .rounded_md()
                .bg(curve_color(index, theme.is_dark())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(id.clone()),
        );
    if let Some((minimum, maximum)) = range {
        heading = heading.child(
            div()
                .flex_none()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format!(
                    "范围 {} – {} · {} 点",
                    format_number(minimum),
                    format_number(maximum),
                    total_points
                )),
        );
    }
    heading = heading.child(
        Button::new(("share-curve", index))
            .xsmall()
            .ghost()
            .label("加入共轴")
            .on_click(move |_, _, cx| {
                share_view.update(cx, |this, cx| {
                    this.interaction.clear_hover_and_drag();
                    cx.notify();
                });
                share_model.update(cx, |model, cx| {
                    model.data.toggle_shared(&share_id);
                    cx.notify();
                });
            }),
    );
    heading = heading.child(
        Button::new(("remove-curve", index))
            .xsmall()
            .ghost()
            .label("取消")
            .on_click(move |_, _, cx| {
                remove_model.update(cx, |model, cx| {
                    model.remove_selected(&remove_id);
                    cx.notify();
                });
            }),
    );

    v_flex()
        .w_full()
        .h(px(LANE_HEIGHT))
        .p_2()
        .child(
            v_flex()
                .size_full()
                .p_2()
                .gap_1()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(heading)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(latest.unwrap_or_else(|| "等待首个采样点".into())),
                )
                .child(div().flex_1().min_h_0().child(chart)),
        )
        .into_any_element()
}

pub(super) fn marker_range(model: &WorkspaceModel) -> Option<(u64, u64)> {
    match &model.playback {
        Some(tracks) => tracks
            .iter()
            .filter_map(|t| t.points.first().map(|v| v.0))
            .min()
            .zip(
                tracks
                    .iter()
                    .filter_map(|t| t.points.last().map(|v| v.0))
                    .max(),
            ),
        None => selected_time_range(&model.data, model.selected()),
    }
}

fn selected_time_range(data: &Workbench, selected: &[String]) -> Option<(u64, u64)> {
    let mut start = u64::MAX;
    let mut end = 0;
    let mut found = false;
    for id in selected {
        let Some(history) = data.curve(id) else {
            continue;
        };
        let (Some(first), Some(last)) = (history.front(), history.back()) else {
            continue;
        };
        start = start.min(first.time_us);
        end = end.max(last.time_us);
        found = true;
    }
    found.then_some((start, end))
}

fn snapshot_markers(model: &WorkspaceModel) -> Rc<Vec<ChartMarker>> {
    Rc::new(
        model
            .markers
            .iter()
            .map(|marker| ChartMarker {
                id: marker.id,
                number: marker.number,
                kind: marker.kind,
                time_us: marker.time_us,
            })
            .collect(),
    )
}

fn visible_markers(markers: &[ChartMarker], window: TimeWindow) -> Vec<ChartMarker> {
    let mut visible = markers
        .iter()
        .copied()
        .filter(|marker| marker.time_us >= window.start_us && marker.time_us <= window.end_us)
        .collect::<Vec<_>>();
    visible.sort_by_key(|marker| (marker.time_us, marker.id));
    visible
}

fn adjacent_marker(
    markers: &[ChartMarker],
    current: Option<ChartMarker>,
    direction: MarkerDirection,
) -> Option<ChartMarker> {
    let key = |marker: &ChartMarker| (marker.time_us, marker.id);
    let current = current
        .filter(|marker| markers.contains(marker))
        .as_ref()
        .map(key);
    let candidates = markers.iter().copied();
    match direction {
        MarkerDirection::Previous => candidates
            .filter(|marker| current.is_none_or(|at| key(marker) < at))
            .max_by_key(key),
        MarkerDirection::Next => candidates
            .filter(|marker| current.is_none_or(|at| key(marker) > at))
            .min_by_key(key),
    }
}

fn marker_at_hover(
    markers: &[ChartMarker],
    window: TimeWindow,
    hover: Option<f32>,
) -> Option<ChartMarker> {
    let hover = f64::from(hover?);
    let mut best: Option<(f64, ChartMarker)> = None;
    for &marker in markers {
        if marker.time_us < window.start_us || marker.time_us > window.end_us {
            continue;
        }
        let distance = (window.fraction_of(marker.time_us) - hover).abs();
        if distance > MARKER_HOVER_FRACTION {
            continue;
        }
        let replace = match best {
            None => true,
            Some((best_distance, best_marker)) => {
                distance < best_distance
                    || (distance == best_distance && marker.id < best_marker.id)
            }
        };
        if replace {
            best = Some((distance, marker));
        }
    }
    best.map(|(_, marker)| marker)
}

fn marker_detail_at(model: &WorkspaceModel, marker: ChartMarker) -> Option<MarkerDetail> {
    model
        .markers
        .iter()
        .find(|candidate| candidate.id == marker.id && candidate.time_us == marker.time_us)
        .map(|marker| MarkerDetail {
            label: if marker.kind == MarkerKind::Success {
                format!("#{}", marker.number)
            } else {
                marker.label.clone()
            },
            time_us: marker.time_us,
            detail: marker.detail.clone(),
        })
}

fn hover_marker_detail(
    model: &WorkspaceModel,
    markers: &[ChartMarker],
    window: TimeWindow,
    hover: Option<f32>,
) -> Option<MarkerDetail> {
    let hovered = marker_at_hover(markers, window, hover)?;
    marker_detail_at(model, hovered)
}

fn history_value_range(history: &VecDeque<SamplePoint>) -> Option<(f64, f64)> {
    let mut minimum = f64::INFINITY;
    let mut maximum = f64::NEG_INFINITY;
    for point in history {
        if !point.value.is_finite() {
            continue;
        }
        minimum = minimum.min(point.value);
        maximum = maximum.max(point.value);
    }
    (minimum <= maximum).then_some((minimum, maximum))
}

struct PreparedSharedAxis {
    series: Vec<ChartSeries>,
    legend: Vec<(String, usize, usize)>,
    note: Option<String>,
}

type IndexedSignals = Vec<(usize, String)>;

fn partition_shared_entries(
    selected: &[String],
    shared: &[String],
) -> (IndexedSignals, IndexedSignals) {
    let mut shared_entries = Vec::new();
    let mut independent_entries = Vec::new();
    for (index, id) in selected.iter().enumerate() {
        if shared.contains(id) {
            shared_entries.push((index, id.clone()));
        } else {
            independent_entries.push((index, id.clone()));
        }
    }
    (shared_entries, independent_entries)
}

fn prepare_shared_axis(
    entries: &[(usize, String)],
    metas: &[SignalMeta],
    data: &Workbench,
    window: TimeWindow,
    pixels: usize,
) -> Option<PreparedSharedAxis> {
    if entries.is_empty() {
        return None;
    }
    let prepared = entries
        .iter()
        .map(|(index, id)| {
            let meta = metas.get(*index).cloned().unwrap_or_default();
            let breaks = data.curve_breaks(id).unwrap_or(&[]);
            prepare_series(
                id.clone(),
                *index,
                meta.unit,
                data.curve(id),
                breaks,
                window,
                pixels,
            )
        })
        .collect::<Vec<_>>();
    let units = prepared
        .iter()
        .map(|series| series.unit.clone())
        .collect::<Vec<_>>();
    let ranges = prepared
        .iter()
        .map(|series| series.full_range)
        .collect::<Vec<_>>();
    let note = shared_axis_warning(&units, &ranges);
    let legend = prepared
        .iter()
        .map(|series| (series.id.clone(), series.index, series.total_points))
        .collect::<Vec<_>>();
    let domain = combined_domain(&prepared);
    let series = prepared
        .into_iter()
        .map(|series| ChartSeries {
            color_index: series.index,
            points: series.visible,
            breaks: series.breaks,
            domain,
        })
        .collect();
    Some(PreparedSharedAxis {
        series,
        legend,
        note,
    })
}

fn prepare_series(
    id: String,
    index: usize,
    unit: String,
    history: Option<&VecDeque<SamplePoint>>,
    breaks: &[usize],
    window: TimeWindow,
    pixels: usize,
) -> PreparedSeries {
    let visible = history
        .map(|history| visible_samples_segmented(history, breaks, window, pixels))
        .unwrap_or_default();
    let full_range = history.and_then(history_value_range);
    let latest = history.and_then(|history| history.back().copied());
    let total_points = history.map_or(0, |history| history.len());
    PreparedSeries {
        id,
        index,
        unit,
        visible: visible.points,
        breaks: visible.breaks,
        full_range,
        latest,
        total_points,
    }
}

fn combined_domain(series: &[PreparedSeries]) -> (f64, f64) {
    combined_points_domain(series.iter().map(|item| item.visible.as_slice()))
}

fn combined_points_domain<'a>(series: impl IntoIterator<Item = &'a [(u64, f64)]>) -> (f64, f64) {
    let mut minimum = f64::INFINITY;
    let mut maximum = f64::NEG_INFINITY;
    for item in series {
        let Some((low, high)) = value_range(item) else {
            continue;
        };
        minimum = minimum.min(low);
        maximum = maximum.max(high);
    }
    if minimum <= maximum {
        padded_domain(minimum, maximum)
    } else {
        (-1.0, 1.0)
    }
}

fn visible_slice(points: &[(u64, f64)], window: TimeWindow, pixels: usize) -> Vec<(u64, f64)> {
    if points.is_empty() || pixels == 0 {
        return Vec::new();
    }
    let start = points.partition_point(|&(time_us, _)| time_us < window.start_us);
    let end = points.partition_point(|&(time_us, _)| time_us <= window.end_us);
    if start >= end {
        return Vec::new();
    }
    DOWNSAMPLES.set(DOWNSAMPLES.get().saturating_add(1));
    openape_workbench::downsample::envelope_in_window(
        points[start..end].iter().copied(),
        window.start_us,
        window.end_us,
        pixels.min(MAX_DOWNSAMPLE_BUCKETS),
    )
}

#[cfg(test)]
fn visible_samples(
    history: &VecDeque<SamplePoint>,
    window: TimeWindow,
    pixels: usize,
) -> Vec<(u64, f64)> {
    visible_samples_segmented(history, &[], window, pixels).points
}

#[derive(Debug, Default)]
struct VisibleSamples {
    points: Vec<(u64, f64)>,
    breaks: Vec<usize>,
}

fn visible_samples_segmented(
    history: &VecDeque<SamplePoint>,
    breaks: &[usize],
    window: TimeWindow,
    pixels: usize,
) -> VisibleSamples {
    if history.is_empty() || pixels == 0 {
        return VisibleSamples::default();
    }
    let start = history.partition_point(|point| point.time_us < window.start_us);
    let end = history.partition_point(|point| point.time_us <= window.end_us);
    if start >= end {
        return VisibleSamples::default();
    }
    let pixels = pixels.min(MAX_DOWNSAMPLE_BUCKETS);
    if breaks.is_empty() {
        DOWNSAMPLES.set(DOWNSAMPLES.get().saturating_add(1));
        return VisibleSamples {
            points: openape_workbench::downsample::envelope_in_window(
                history
                    .range(start..end)
                    .map(|point| (point.time_us, point.value)),
                window.start_us,
                window.end_us,
                pixels,
            ),
            breaks: Vec::new(),
        };
    }

    let mut visible = VisibleSamples::default();
    for (segment_start, segment_end) in segment_ranges(history.len(), breaks) {
        let lo = segment_start.max(start);
        let hi = segment_end.min(end);
        if lo >= hi {
            continue;
        }
        DOWNSAMPLES.set(DOWNSAMPLES.get().saturating_add(1));
        let points = openape_workbench::downsample::envelope_in_window(
            history
                .range(lo..hi)
                .map(|point| (point.time_us, point.value)),
            window.start_us,
            window.end_us,
            pixels,
        );
        if points.is_empty() {
            continue;
        }
        if !visible.points.is_empty() {
            visible.breaks.push(visible.points.len());
        }
        visible.points.extend(points);
    }
    visible
}

fn segment_ranges(len: usize, breaks: &[usize]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::with_capacity(breaks.len() + 1);
    let mut start = 0;
    for &break_at in breaks {
        if break_at <= start || break_at >= len {
            continue;
        }
        ranges.push((start, break_at));
        start = break_at;
    }
    if start < len {
        ranges.push((start, len));
    }
    ranges
}

fn build_hover_rows(
    data: &Workbench,
    selected: &[String],
    metas: &[SignalMeta],
    time_us: u64,
) -> Vec<HoverRow> {
    data.pointer(selected, time_us)
        .into_iter()
        .enumerate()
        .map(|(index, (id, sample))| {
            let meta = metas.get(index).cloned().unwrap_or_default();
            HoverRow {
                id: id.to_owned(),
                color_index: index,
                stale: is_stale(sample, time_us, meta.period_us),
                unit: meta.unit,
                sample,
            }
        })
        .collect()
}

fn is_stale(sample: Option<SamplePoint>, time_us: u64, period_us: u32) -> bool {
    sample.is_some_and(|point| {
        period_us > 0 && time_us.saturating_sub(point.time_us) > u64::from(period_us)
    })
}

fn hover_readout(
    rows: &[HoverRow],
    hover_time: u64,
    marker: Option<&MarkerDetail>,
    colors: ReadoutColors,
) -> AnyElement {
    readout_bar(
        rows,
        format!("指针 {hover_time} µs"),
        marker.map(|detail| (detail, "curve-marker-detail")),
        colors,
        "curve-hover-list",
    )
}

fn marker_preview_readout(
    rows: &[HoverRow],
    detail: &MarkerDetail,
    colors: ReadoutColors,
) -> AnyElement {
    readout_bar(
        rows,
        format!("标记预览 · {} µs", detail.time_us),
        Some((detail, "curve-marker-preview")),
        colors,
        "curve-marker-preview-list",
    )
}

fn readout_bar(
    rows: &[HoverRow],
    title: String,
    marker: Option<(&MarkerDetail, &'static str)>,
    colors: ReadoutColors,
    list_id: &'static str,
) -> AnyElement {
    let list = div()
        .id(list_id)
        .w_full()
        .max_h(px(HOVER_LIST_MAX_HEIGHT))
        .overflow_y_scroll()
        .child(
            v_flex()
                .w_full()
                .gap_1()
                .children(rows.iter().enumerate().map(|(index, row)| {
                    let label = format!("{}: {}", row.id, hover_value(row));
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .size_2()
                                .flex_none()
                                .rounded_md()
                                .bg(curve_color(row.color_index, colors.dark)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .id((list_id, index))
                                .role(gpui::accesskit::Role::Label)
                                .aria_value(label.clone())
                                .child(label),
                        )
                })),
        );
    let mut readout = v_flex()
        .w_full()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(colors.border)
        .bg(colors.muted.opacity(0.32))
        .text_xs()
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .id((list_id, rows.len()))
                        .role(gpui::accesskit::Role::Label)
                        .aria_value(title.clone())
                        .child(title),
                )
                .child(
                    div()
                        .text_color(colors.foreground)
                        .id((list_id, rows.len() + 1))
                        .role(gpui::accesskit::Role::Label)
                        .aria_value(format!("{} 路 · 按信号顺序", rows.len()))
                        .child(format!("{} 路 · 按信号顺序", rows.len())),
                ),
        );
    if let Some((detail, id)) = marker {
        readout = readout.child(marker_detail_view(detail, colors, id));
    }
    readout.child(list).into_any_element()
}

fn marker_hover_bar(detail: &MarkerDetail, colors: ReadoutColors) -> AnyElement {
    v_flex()
        .w_full()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(colors.border)
        .bg(colors.muted.opacity(0.32))
        .text_xs()
        .child(marker_detail_view(detail, colors, "curve-marker-detail"))
        .into_any_element()
}

fn marker_detail_view(
    detail: &MarkerDetail,
    colors: ReadoutColors,
    id: &'static str,
) -> AnyElement {
    let text = detail.text();
    let body = if detail.detail.trim().is_empty() {
        format!("{} µs", detail.time_us)
    } else {
        format!("{} µs · {}", detail.time_us, detail.detail.trim())
    };
    h_flex()
        .w_full()
        .items_center()
        .gap_1()
        .id(id)
        .role(gpui::accesskit::Role::Label)
        .aria_value(text)
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.warning)
                .child(detail.label.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(colors.foreground)
                .child(body),
        )
        .into_any_element()
}

fn hover_value(row: &HoverRow) -> String {
    let unit = if row.unit.trim().is_empty() {
        String::new()
    } else {
        format!(" {}", row.unit.trim())
    };
    match (row.sample, row.stale) {
        (Some(sample), true) => format!(
            "缺测 · 末次 {} / {}{} @ {} µs",
            sample.raw,
            format_number(sample.value),
            unit,
            sample.time_us
        ),
        (Some(sample), false) => format!(
            "{} / {}{} @ {} µs",
            sample.raw,
            format_number(sample.value),
            unit,
            sample.time_us
        ),
        (None, _) => "缺测".into(),
    }
}

fn zoom_label(viewport: Viewport) -> String {
    if viewport.time_zoom <= 1.0001 && viewport.value_zoom <= 1.0001 {
        "自动".to_owned()
    } else if viewport.value_zoom <= 1.0001 {
        format!("时间 {:.1}×", viewport.time_zoom)
    } else if viewport.time_zoom <= 1.0001 {
        format!("数值 {:.1}×", viewport.value_zoom)
    } else {
        format!(
            "时间 {:.1}× · 数值 {:.1}×",
            viewport.time_zoom, viewport.value_zoom
        )
    }
}

fn zoom_controls(view: Entity<CurvePanel>, viewport: Viewport, muted: Hsla) -> AnyElement {
    let zoom_out_view = view.clone();
    let zoom_in_view = view.clone();
    let reset_view = view;
    h_flex()
        .items_center()
        .gap_1()
        .child(
            Button::new("curve-zoom-out")
                .xsmall()
                .ghost()
                .label("−")
                .on_click(move |_, _, cx| {
                    zoom_out_view.update(cx, |this, cx| {
                        this.interaction.viewport.zoom_time(1.0 / ZOOM_STEP, 0.5);
                        this.interaction.drag = None;
                        cx.notify();
                    });
                }),
        )
        .child(
            div()
                .text_sm()
                .text_color(muted)
                .child(zoom_label(viewport)),
        )
        .child(
            Button::new("curve-zoom-in")
                .xsmall()
                .ghost()
                .label("＋")
                .on_click(move |_, _, cx| {
                    zoom_in_view.update(cx, |this, cx| {
                        this.interaction.viewport.zoom_time(ZOOM_STEP, 0.5);
                        this.interaction.drag = None;
                        cx.notify();
                    });
                }),
        )
        .child(
            Button::new("curve-zoom-reset")
                .xsmall()
                .ghost()
                .label("重置")
                .on_click(move |_, _, cx| {
                    reset_view.update(cx, |this, cx| {
                        this.interaction.viewport.reset();
                        this.interaction.drag = None;
                        cx.notify();
                    });
                }),
        )
        .into_any_element()
}

fn shared_axis_warning(units: &[String], ranges: &[Option<(f64, f64)>]) -> Option<String> {
    let mut distinct_units: Vec<&str> = Vec::new();
    let mut missing_unit = false;
    for unit in units {
        let unit = unit.trim();
        if unit.is_empty() {
            missing_unit = true;
        } else if !distinct_units.iter().any(|existing| {
            // SI 前缀区分大小写。只对转速缩写保留旧工程的大小写兼容。
            *existing == unit
                || (unit.eq_ignore_ascii_case("rpm") && existing.eq_ignore_ascii_case("rpm"))
        }) {
            distinct_units.push(unit);
        }
    }
    if distinct_units.len() > 1 {
        return Some(format!(
            "单位不同：{} · 已按手动共轴叠加",
            distinct_units.join(" / ")
        ));
    }
    let mut minimum_span = f64::INFINITY;
    let mut maximum_span = 0.0_f64;
    for &(minimum, maximum) in ranges.iter().flatten() {
        let span = (maximum - minimum).abs();
        if span.is_finite() && span > 0.0 {
            minimum_span = minimum_span.min(span);
            maximum_span = maximum_span.max(span);
        }
    }
    if minimum_span.is_finite() && maximum_span / minimum_span > 1_000.0 {
        return Some("量程差异超过 1000× · 已按手动共轴叠加".into());
    }
    if missing_unit && !distinct_units.is_empty() {
        return Some("部分信号未声明单位 · 已按手动共轴叠加".into());
    }
    None
}

fn format_time_axis(time_us: u64, span_us: u64) -> String {
    if span_us >= 1_000_000 {
        format!("{:.2}s", time_us as f64 / 1_000_000.0)
    } else if span_us >= 1_000 {
        format!("{:.1}ms", time_us as f64 / 1_000.0)
    } else {
        format!("{time_us}µs")
    }
}

fn plot_bounds(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    let left = bounds.left() + px(PLOT_LEFT);
    let right = bounds.right() - px(PLOT_RIGHT);
    let top = bounds.top() + px(PLOT_TOP);
    let bottom = bounds.bottom() - px(PLOT_BOTTOM);
    let width = if right > left { right - left } else { px(1.) };
    let height = if bottom > top { bottom - top } else { px(1.) };
    Bounds::new(point(left, top), size(width, height))
}

fn plot_fraction_raw(plot: Bounds<Pixels>, position: Point<Pixels>) -> (f64, f64) {
    let width = plot.size.width.as_f32();
    let height = plot.size.height.as_f32();
    let x = ((position.x - plot.left()).as_f32() / width.max(1.0)).clamp(0.0, 1.0);
    let y = ((position.y - plot.top()).as_f32() / height.max(1.0)).clamp(0.0, 1.0);
    (f64::from(x), f64::from(y))
}

fn plot_fraction(plot: Bounds<Pixels>, position: Point<Pixels>) -> Option<(f64, f64)> {
    if position.x < plot.left()
        || position.x > plot.right()
        || position.y < plot.top()
        || position.y > plot.bottom()
    {
        return None;
    }
    Some(plot_fraction_raw(plot, position))
}

fn map_chart_point(
    plot: Bounds<Pixels>,
    time_window: TimeWindow,
    domain: (f64, f64),
    time_us: u64,
    value: f64,
) -> Option<Point<Pixels>> {
    let span = domain.1 - domain.0;
    if !value.is_finite() || !span.is_finite() || span <= 0.0 {
        return None;
    }
    let x_fraction = time_window.fraction_of(time_us) as f32;
    let y_fraction = ((value - domain.0) / span) as f32;
    if !y_fraction.is_finite() {
        return None;
    }
    Some(point(
        plot.left() + plot.size.width * x_fraction,
        plot.bottom() - plot.size.height * y_fraction,
    ))
}

fn paint_dot(window: &mut Window, center: Point<Pixels>, color: Hsla, radius: f32) {
    let dot = Bounds::new(
        point(center.x - px(radius), center.y - px(radius)),
        size(px(radius * 2.0), px(radius * 2.0)),
    );
    window.paint_quad(fill(dot, color).corner_radii(px(radius)));
}

fn paint_curve_chart(
    bounds: Bounds<Pixels>,
    series: &[ChartSeries],
    markers: &[ChartMarker],
    view: ChartView,
    window: &mut Window,
    cx: &mut App,
) {
    CHART_PAINTS.set(CHART_PAINTS.get().saturating_add(1));
    let plot = plot_bounds(bounds);
    let value_domain = series
        .first()
        .map(|item| view.viewport.value_window(item.domain.0, item.domain.1))
        .unwrap_or((-1.0, 1.0));

    let mut grid = PathBuilder::stroke(px(1.));
    for tick in 0..AXIS_TICKS {
        let fraction = tick as f32 / (AXIS_TICKS - 1) as f32;
        let y = plot.top() + plot.size.height * fraction;
        grid.move_to(point(plot.left(), y));
        grid.line_to(point(plot.right(), y));
    }
    for tick in 0..=TIME_TICKS {
        let fraction = tick as f32 / TIME_TICKS as f32;
        let x = plot.left() + plot.size.width * fraction;
        grid.move_to(point(x, plot.top()));
        grid.line_to(point(x, plot.bottom()));
    }
    if let Ok(path) = grid.build() {
        window.paint_path(path, view.colors.grid);
    }

    let mut axes = PathBuilder::stroke(px(1.));
    axes.move_to(point(plot.left(), plot.bottom()));
    axes.line_to(point(plot.right(), plot.bottom()));
    axes.move_to(point(plot.left(), plot.top()));
    axes.line_to(point(plot.left(), plot.bottom()));
    if let Ok(path) = axes.build() {
        window.paint_path(path, view.colors.border);
    }

    for item in series {
        let color = curve_color(item.color_index, view.colors.dark);
        let domain = view.viewport.value_window(item.domain.0, item.domain.1);
        let mut line = PathBuilder::stroke(px(1.5));
        let mut line_points = 0_usize;
        let mut singles = Vec::new();
        for (start, end) in segment_ranges(item.points.len(), &item.breaks) {
            let mut first = None;
            let mut count = 0_usize;
            for &(time_us, value) in &item.points[start..end] {
                let Some(position) =
                    map_chart_point(plot, view.time_window, domain, time_us, value)
                else {
                    continue;
                };
                if count == 0 {
                    first = Some(position);
                } else {
                    if count == 1
                        && let Some(first) = first.take()
                    {
                        line.move_to(first);
                    }
                    line.line_to(position);
                }
                count += 1;
            }
            match count {
                0 => {}
                1 => {
                    if let Some(center) = first {
                        singles.push(center);
                    }
                }
                _ => line_points += count,
            }
        }
        if line_points >= 2
            && let Ok(path) = line.build()
        {
            window.with_content_mask(Some(ContentMask { bounds: plot }), |window| {
                window.paint_path(path, color);
            });
        }
        for center in singles {
            window.with_content_mask(Some(ContentMask { bounds: plot }), |window| {
                paint_dot(window, center, color.into(), 2.5);
            });
        }
    }

    let hovered_marker = marker_at_hover(markers, view.time_window, view.hover);
    let previewed_marker = view.preview_marker;
    let plot_left = plot.left().as_f32();
    let plot_right = plot.right().as_f32();
    let plot_top = plot.top().as_f32();
    let plot_bottom = plot.bottom().as_f32();
    let plot_width_px = plot.size.width.as_f32();
    let mut row_right = [f32::NEG_INFINITY; MARKER_BADGE_ROWS];
    let mut badges = Vec::new();
    for marker in visible_markers(markers, view.time_window) {
        let fraction = view.time_window.fraction_of(marker.time_us) as f32;
        let x = plot_left + plot_width_px * fraction.clamp(0.0, 1.0);
        let hovered = hovered_marker == Some(marker);
        let active = hovered || previewed_marker == Some(marker);
        let mut line = PathBuilder::stroke(px(if active { 2.0 } else { 1.0 }));
        if !active {
            line = line.dash_array(&[px(4.), px(3.)]);
        }
        line.move_to(point(px(x), plot.top()));
        line.line_to(point(px(x), plot.bottom()));
        if let Ok(path) = line.build() {
            let color = if active {
                view.colors.warning
            } else {
                view.colors.warning.opacity(0.68)
            };
            window.with_content_mask(Some(ContentMask { bounds: plot }), |window| {
                window.paint_path(path, color);
            });
        }

        let label = match marker.kind {
            MarkerKind::Success => format!("#{}", marker.number),
            MarkerKind::Failure => "失败".to_owned(),
            MarkerKind::Rollback => "回滚".to_owned(),
        };
        let width = 8.0 + label.len() as f32 * 5.5;
        let min_center = plot_left + width / 2.0 + 1.0;
        let max_center = plot_right - width / 2.0 - 1.0;
        let center = if min_center <= max_center {
            x.clamp(min_center, max_center)
        } else {
            (plot_left + plot_right) / 2.0
        };
        let left = center - width / 2.0;
        let right = center + width / 2.0;
        let row = (0..MARKER_BADGE_ROWS)
            .find(|&row| row_right[row] + MARKER_BADGE_GAP <= left)
            .unwrap_or_else(|| {
                (0..MARKER_BADGE_ROWS)
                    .min_by(|&a, &b| row_right[a].total_cmp(&row_right[b]))
                    .unwrap_or(0)
            });
        row_right[row] = right;
        let max_y = (plot_bottom - MARKER_BADGE_HEIGHT - 1.0).max(plot_top);
        let y = (plot_top + 2.0 + row as f32 * (MARKER_BADGE_HEIGHT + MARKER_BADGE_GAP)).min(max_y);
        badges.push((
            label,
            Bounds::new(
                point(px(left), px(y)),
                size(px(width), px(MARKER_BADGE_HEIGHT)),
            ),
            active,
        ));
    }

    for (index, time) in view.cursors.into_iter().enumerate() {
        if let Some(us) =
            time.filter(|t| (view.time_window.start_us..=view.time_window.end_us).contains(t))
        {
            let x = plot.left() + plot.size.width * view.time_window.fraction_of(us) as f32;
            let mut line = PathBuilder::stroke(px(2.));
            line.move_to(point(x, plot.top()));
            line.line_to(point(x, plot.bottom()));
            if let Ok(path) = line.build() {
                window.paint_path(path, curve_color(index, view.colors.dark));
            }
        }
    }
    if let Some(fraction) = view.hover {
        let x = plot.left() + plot.size.width * fraction.clamp(0.0, 1.0);
        let mut crosshair = PathBuilder::stroke(px(1.));
        crosshair.move_to(point(x, plot.top()));
        crosshair.line_to(point(x, plot.bottom()));
        if let Ok(path) = crosshair.build() {
            window.with_content_mask(Some(ContentMask { bounds: plot }), |window| {
                window.paint_path(path, view.colors.muted.opacity(0.65));
            });
        }
    }

    let mut labels = Vec::with_capacity(AXIS_TICKS + TIME_TICKS + 2 + badges.len());
    let plot_height = plot.size.height.as_f32();
    for tick in 0..AXIS_TICKS {
        let fraction = tick as f64 / (AXIS_TICKS - 1) as f64;
        let value = value_domain.1 - (value_domain.1 - value_domain.0) * fraction;
        let y = PLOT_TOP + plot_height * fraction as f32 - 5.0;
        labels.push(
            PlotText::new(
                format_number(value),
                point(px(PLOT_LEFT - 4.0), px(y)),
                view.colors.muted,
            )
            .font_size(px(9.0))
            .align(TextAlign::Right),
        );
    }
    let plot_width = plot.size.width.as_f32();
    let bottom = bounds.size.height.as_f32() - PLOT_BOTTOM;
    let time_span = view.time_window.span_us();
    for tick in 0..=TIME_TICKS {
        let fraction = tick as f64 / TIME_TICKS as f64;
        let time_us = view.time_window.time_at(fraction);
        let x = PLOT_LEFT + plot_width * fraction as f32;
        let align = if tick == 0 {
            TextAlign::Left
        } else if tick == TIME_TICKS {
            TextAlign::Right
        } else {
            TextAlign::Center
        };
        labels.push(
            PlotText::new(
                format_time_axis(time_us, time_span),
                point(px(x), px(bottom + 3.0)),
                view.colors.muted,
            )
            .font_size(px(9.0))
            .align(align),
        );
    }
    if series.iter().all(|item| item.points.is_empty()) {
        labels.push(
            PlotText::new(
                "可视范围无采样点",
                point(px(PLOT_LEFT + 8.0), px(PLOT_TOP + 8.0)),
                view.colors.muted,
            )
            .font_size(px(10.0)),
        );
    }
    for (label, badge, hovered) in badges {
        let background = if hovered {
            view.colors.warning
        } else {
            view.colors.warning.opacity(0.86)
        };
        window.paint_quad(fill(badge, background).corner_radii(px(2.0)));
        labels.push(
            PlotText::new(
                label,
                point(
                    badge.center().x - bounds.left(),
                    badge.top() - bounds.top() + px(1.0),
                ),
                view.colors.warning_foreground,
            )
            .font_size(px(9.0))
            .font_weight(FontWeight::SEMIBOLD)
            .align(TextAlign::Center),
        );
    }
    PlotLabel::new(labels).paint(&bounds, window, cx);
}

fn chart_canvas(
    view: Entity<CurvePanel>,
    source: usize,
    series: Vec<ChartSeries>,
    markers: Rc<Vec<ChartMarker>>,
    chart_view: ChartView,
) -> AnyElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, cx| {
            paint_curve_chart(bounds, &series, markers.as_slice(), chart_view, window, cx);
            register_chart_events(view, source, bounds, hitbox, window, chart_view.time_window);
        },
    )
    .size_full()
    .into_any_element()
}

fn cursor_for_pointer_down(
    source: usize,
    control: bool,
    alt: bool,
    armed: Option<usize>,
) -> Option<usize> {
    if source != PLAYBACK_SOURCE {
        None
    } else if control {
        Some(0)
    } else if alt {
        Some(1)
    } else {
        armed
    }
}

fn register_chart_events(
    view: Entity<CurvePanel>,
    source: usize,
    bounds: Bounds<Pixels>,
    hitbox: Hitbox,
    window: &mut Window,
    time_window: TimeWindow,
) {
    let plot = plot_bounds(bounds);

    let down_view = view.clone();
    let down_hitbox = hitbox.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if !phase.bubble()
            || event.button != MouseButton::Left
            || !down_hitbox.is_hovered_at(event.position, window)
        {
            return;
        }
        let Some((x, y)) = plot_fraction(plot, event.position) else {
            return;
        };
        down_view.update(cx, |this, cx| {
            let cursor = cursor_for_pointer_down(
                source,
                event.modifiers.control,
                event.modifiers.alt,
                this.interaction.armed_cursor,
            );
            this.interaction
                .pointer_down(source, cursor, x, y, time_window);
            cx.notify();
        });
    });

    let move_view = view.clone();
    let move_hitbox = hitbox.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if !phase.bubble() {
            return;
        }
        let hover = move_hitbox
            .is_hovered_at(event.position, window)
            .then(|| plot_fraction(plot, event.position).map(|(x, _)| x as f32))
            .flatten();
        let raw = plot_fraction_raw(plot, event.position);
        let pressed = event.pressed_button == Some(MouseButton::Left);
        let shift = event.modifiers.shift;
        move_view.update(cx, |this, cx| {
            if this
                .interaction
                .pointer_move(source, hover, raw, pressed, shift, time_window)
            {
                cx.notify();
            }
        });
    });

    let up_view = view.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
        if !phase.bubble() || event.button != MouseButton::Left {
            return;
        }
        up_view.update(cx, |this, cx| {
            if this.interaction.pointer_up(source) {
                cx.notify();
            }
        });
    });

    let exit_view = view.clone();
    window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
        if !phase.bubble() {
            return;
        }
        exit_view.update(cx, |this, cx| {
            if this.interaction.pointer_exit(source) {
                cx.notify();
            }
        });
    });

    let scroll_view = view;
    let scroll_hitbox = hitbox;
    window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
        if !phase.capture() || !scroll_hitbox.should_handle_scroll(window) {
            return;
        }
        let delta_y = event.delta.pixel_delta(window.line_height()).y.as_f32();
        if delta_y == 0.0 {
            return;
        }
        let strength = (delta_y.abs() / 48.0).clamp(0.25, 3.0);
        let factor = 1.12_f64.powf(f64::from(strength));
        let factor = if delta_y > 0.0 { factor } else { 1.0 / factor };
        let anchor = plot_fraction(plot, event.position);
        let value_axis = event.modifiers.control || event.modifiers.platform;
        scroll_view.update(cx, |this, cx| {
            this.interaction.zoom(factor, anchor, value_axis, source);
            cx.notify();
        });
        window.prevent_default();
        cx.stop_propagation();
    });
}

fn value_range(points: &[(u64, f64)]) -> Option<(f64, f64)> {
    let mut minimum = f64::INFINITY;
    let mut maximum = f64::NEG_INFINITY;
    for &(_, value) in points {
        if !value.is_finite() {
            continue;
        }
        minimum = minimum.min(value);
        maximum = maximum.max(value);
    }
    (minimum <= maximum).then_some((minimum, maximum))
}

fn padded_domain(minimum: f64, maximum: f64) -> (f64, f64) {
    let span = maximum - minimum;
    let padding = if span > 0.0 {
        span * 0.08
    } else {
        minimum.abs().max(1.0) * 0.08
    };
    (minimum - padding, maximum + padding)
}

pub(super) fn curve_color(index: usize, dark: bool) -> Rgba {
    const DARK: [u32; 8] = [
        0x60A5FA, 0xFB7185, 0x4ADE80, 0xFBBF24, 0xC4B5FD, 0x22D3EE, 0xF472B6, 0xCBD5E1,
    ];
    const LIGHT: [u32; 8] = [
        0x2563EB, 0xDC2626, 0x16A34A, 0xD97706, 0x7C3AED, 0x0891B2, 0xDB2777, 0x4B5563,
    ];
    let palette = if dark { DARK } else { LIGHT };
    rgb(palette[index % palette.len()])
}

#[cfg(test)]
mod tests;
