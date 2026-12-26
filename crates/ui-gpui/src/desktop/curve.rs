use super::{WorkspaceModel, format_number};
use gpui::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        chart::LineChart,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        h_flex, v_flex,
    },
    *,
};

pub(super) struct CurvePanel {
    model: Entity<WorkspaceModel>,
    focus: FocusHandle,
    _model_observer: Subscription,
}

impl CurvePanel {
    pub(super) fn new(model: Entity<WorkspaceModel>, cx: &mut Context<Self>) -> Self {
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
        let pixels = (f32::from(window.viewport_size().width) - 520.0).max(1.0) as usize;
        if let Some(playback) = self.model.read(cx).playback.as_ref() {
            let points = openape_workbench::downsample::envelope(&playback.points, pixels);
            let name = format!("MF4 回放 · {} · {} 点", playback.id, playback.points.len());
            return v_flex()
                .size_full()
                .p_3()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .size_2()
                                .rounded_md()
                                .bg(curve_color(0, theme.is_dark())),
                        )
                        .child(name),
                )
                .child(plot(points, playback.id.clone(), 0, cx))
                .into_any_element();
        }
        let selected_count = self.model.read(cx).selected().len();

        let mut header_tail = h_flex().items_center().gap_2().child(
            div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(format!("已选 {selected_count} 路")),
        );
        if selected_count > 0 {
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
            .justify_between()
            .items_center()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("观测曲线"))
            .child(header_tail);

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
                        .child("可同时选择多路；每路使用独立纵轴，避免不同量纲互相压平。"),
                )
                .into_any_element()
        } else {
            let owner = self.model.clone();
            div()
                .size_full()
                .child(
                    uniform_list("selected-curves", selected_count, move |range, _, cx| {
                        range
                            .filter_map(|index| {
                                let id = owner.read(cx).selected().get(index)?.clone();
                                Some(curve_lane(owner.clone(), id, index, pixels, cx))
                            })
                            .collect()
                    })
                    .size_full(),
                )
                .into_any_element()
        };

        v_flex()
            .size_full()
            .p_3()
            .gap_3()
            .child(header)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }
}

fn curve_lane(
    model: Entity<WorkspaceModel>,
    id: String,
    index: usize,
    pixels: usize,
    cx: &mut App,
) -> AnyElement {
    let theme = cx.theme();
    let (points, latest_raw) = {
        let model = model.read(cx);
        let Some(history) = model.data.curve(&id) else {
            return v_flex()
                .w_full()
                .h(px(248.))
                .items_center()
                .justify_center()
                .text_color(theme.muted_foreground)
                .child("该信号暂无曲线历史")
                .into_any_element();
        };
        let points = history
            .iter()
            .map(|point| (point.time_us, point.value))
            .collect::<Vec<_>>();
        let latest_raw = history.back().map(|point| point.raw.to_string());
        (points, latest_raw)
    };

    let latest = points.last().map(|(time_us, value)| {
        format!(
            "原始值 {}   ·   物理值 {}   ·   {} µs",
            latest_raw.as_deref().unwrap_or("—"),
            format_number(*value),
            time_us
        )
    });
    let range = value_range(&points);
    let remove_model = model.clone();
    let remove_id = id.clone();
    let mut heading = h_flex()
        .w_full()
        .items_center()
        .gap_2()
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
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(format!(
                    "范围 {} – {} · {} 点",
                    format_number(minimum),
                    format_number(maximum),
                    points.len()
                )),
        );
    }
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

    let chart = plot(
        openape_workbench::downsample::envelope(&points, pixels),
        id,
        index,
        cx,
    );

    v_flex()
        .w_full()
        .h(px(248.))
        .p_2()
        .child(
            v_flex()
                .size_full()
                .p_3()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(heading)
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(latest.unwrap_or_else(|| "等待首个采样点".into())),
                )
                .child(div().flex_1().min_h_0().child(chart)),
        )
        .into_any_element()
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

fn plot(points: Vec<(u64, f64)>, id: String, index: usize, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let range = value_range(&points);
    let domain = range
        .map(|(minimum, maximum)| padded_domain(minimum, maximum))
        .unwrap_or((-1.0, 1.0));

    if points.len() < 2 {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child("等待更多采样点")
            .into_any_element()
    } else {
        let count = points.len();
        let chart = LineChart::new(points)
            .id(SharedString::from(format!("curve-chart:{id}")))
            .x(|sample: &(u64, f64)| sample.0.to_string())
            .y(|sample: &(u64, f64)| sample.1)
            .linear()
            .stroke(curve_color(index, theme.is_dark()))
            .y_domain(domain.0, domain.1)
            .y_axis(true)
            .y_tick_count(5)
            .y_tick_format(format_number)
            .grid(true)
            .x_axis(false)
            .point_count(count)
            .name(id.clone())
            .tooltip_title(|sample: &(u64, f64)| format!("{} µs", sample.0).into())
            .tooltip_value(|_, value| format_number(value).into())
            .interactive(true)
            .appear(false)
            .accessibility_label(format!("{id} 物理值曲线"));
        div().size_full().child(chart).into_any_element()
    }
}
