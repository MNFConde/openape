//! MF4 回放图与游标读数，共用曲线画布和标记交互。
use super::*;
use openape_desktop_source::recording::Playback;
pub(super) struct PlaybackView<'a> {
    pub tracks: &'a [Playback],
    pub recording_area: AnyElement,
    pub markers: Rc<Vec<ChartMarker>>,
    pub preview_detail: Option<MarkerDetail>,
    pub readout_colors: ReadoutColors,
    pub pixels: usize,
}
impl CurvePanel {
    pub(super) fn render_playback(
        &self,
        input: PlaybackView<'_>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let PlaybackView {
            tracks,
            recording_area,
            markers,
            preview_detail,
            readout_colors,
            pixels,
        } = input;
        let theme = cx.theme();
        let view = cx.entity();
        let preview_marker = self.interaction.preview_marker;
        let start = tracks
            .iter()
            .filter_map(|t| t.points.first().map(|v| v.0))
            .min()
            .unwrap_or_default();
        let end = tracks
            .iter()
            .filter_map(|t| t.points.last().map(|v| v.0))
            .max()
            .unwrap_or(start);
        let window = self.interaction.viewport.time_window(start, end);
        let hover = self.interaction.hover_for(PLAYBACK_SOURCE);
        let hover_detail = hover_marker_detail(self.model.read(cx), &markers, window, hover);
        let focus_detail = if hover.is_some() {
            hover_detail.as_ref()
        } else {
            preview_detail.as_ref()
        };
        let visible = tracks
            .iter()
            .map(|track| visible_slice(&track.points, window, pixels))
            .collect::<Vec<_>>();
        let domain = combined_points_domain(visible.iter().map(Vec::as_slice));
        let series = visible
            .into_iter()
            .enumerate()
            .map(|(color_index, points)| ChartSeries {
                color_index,
                points,
                breaks: Vec::new(),
                domain,
            })
            .collect();
        let chart = chart_canvas(
            view.clone(),
            PLAYBACK_SOURCE,
            series,
            markers.clone(),
            ChartView {
                cursors: self.interaction.cursors,
                time_window: window,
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
        let name = format!("MF4 回放 · {} 路 · Ctrl 拖动 A，Alt 拖动 B", tracks.len());
        let pointer = hover
            .map(|x| window.time_at(f64::from(x)))
            .or(preview_marker.map(|marker| marker.time_us));
        let mut readouts = v_flex()
            .id("mf4-readouts")
            .max_h(px(146.))
            .overflow_y_scroll();
        let summary = playback_cursor_summary(self.interaction.cursors);
        readouts = readouts.child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .id("playback-delta")
                .role(gpui::accesskit::Role::Label)
                .aria_value(summary.clone())
                .child(summary),
        );
        if !markers.is_empty() {
            readouts = readouts.child(marker_nav_controls(
                view.clone(),
                markers.as_slice(),
                preview_marker,
                Some((start, end)),
                theme.muted_foreground,
            ));
        }
        if let Some(detail) = focus_detail {
            readouts = readouts.child(marker_detail_view(
                detail,
                readout_colors,
                "playback-marker-detail",
            ));
        }
        for (index, t) in tracks.iter().enumerate() {
            let label = playback_track_readout(t, pointer, self.interaction.cursors);
            readouts = readouts.child(
                div()
                    .text_xs()
                    .text_color(curve_color(index, theme.is_dark()))
                    .id(("playback-value", index))
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(label.clone())
                    .child(label),
            );
        }
        v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(recording_area)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .size_2()
                            .rounded_md()
                            .bg(curve_color(0, theme.is_dark())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .id("mf4-playback-title")
                            .role(gpui::accesskit::Role::Label)
                            .aria_value(name.clone())
                            .child(name),
                    )
                    .children(
                        ["游标 A", "游标 B"]
                            .into_iter()
                            .enumerate()
                            .map(|(index, label)| {
                                let armed = self.interaction.armed_cursor == Some(index);
                                Button::new(("place-cursor", index))
                                    .xsmall()
                                    .ghost()
                                    .label(if armed {
                                        format!("放置 {label}")
                                    } else {
                                        label.to_string()
                                    })
                                    .tooltip("点击后在图上单击或拖动，再次点击取消")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.interaction.armed_cursor = (!armed).then_some(index);
                                        cx.notify();
                                    }))
                            }),
                    )
                    .child(
                        Button::new("clear-cursors")
                            .xsmall()
                            .ghost()
                            .label("清除游标")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.interaction.clear_cursors();
                                cx.notify();
                            })),
                    )
                    .child(zoom_controls(
                        view.clone(),
                        self.interaction.viewport,
                        theme.muted_foreground,
                    ))
                    .child(chart_toggle_button(view.clone(), false)),
            )
            .child(readouts)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(chart),
            )
            .into_any_element()
    }
}
fn sample_at(points: &[(u64, f64)], time_us: u64) -> Option<(u64, f64)> {
    let end = points.partition_point(|&(time, _)| time <= time_us);
    end.checked_sub(1).map(|index| points[index])
}

/// 从录制时间间隔推断标称采样周期。
///
/// 至少需要三个正间隔且其中不少于一半落在同一量级，才认为周期已知；
/// 样本不足、间隔混杂或暂停占多数时返回 `None`，调用方不得据此猜测缺测。
pub(super) fn playback_period_us(points: &[(u64, f64)]) -> Option<u64> {
    const MIN_INTERVALS: usize = 3;
    const MIN_MATCHES: usize = 2;

    // 鼠标移动会触发重绘，均匀抽取至多 128 个相邻间隔，避免反复扫描整段录制。
    let mut buffer = [0_u64; 128];
    let stride = points.len().saturating_sub(1).div_ceil(buffer.len()).max(1);
    let mut used = 0;
    for pair in points.windows(2).step_by(stride) {
        let delta = pair[1].0.saturating_sub(pair[0].0);
        if delta > 0 {
            buffer[used] = delta;
            used += 1;
        }
    }
    let intervals = &mut buffer[..used];
    if intervals.len() < MIN_INTERVALS {
        return None;
    }
    let quartile = (intervals.len() - 1) / 4;
    let (_, typical, _) = intervals.select_nth_unstable(quartile);
    let typical = *typical;
    let lower = typical.saturating_mul(2).div_ceil(3);
    let upper = typical.saturating_mul(3) / 2;
    let total = intervals.len();
    let mut count = 0;
    for index in 0..total {
        let delta = intervals[index];
        if (lower..=upper).contains(&delta) {
            intervals[count] = delta;
            count += 1;
        }
    }
    let matched = &mut intervals[..count];
    if matched.len() < MIN_MATCHES || matched.len().saturating_mul(2) < total {
        return None;
    }
    let middle = matched.len() / 2;
    let (_, period, _) = matched.select_nth_unstable(middle);
    Some(*period)
}

pub(super) fn playback_value_at(
    points: &[(u64, f64)],
    time_us: u64,
    period_us: Option<u64>,
    unit: &str,
) -> String {
    let Some((last_time, _)) = points.last() else {
        return "缺测".into();
    };
    if time_us > *last_time {
        return "缺测".into();
    }
    let Some((sample_time, value)) = sample_at(points, time_us) else {
        return "缺测".into();
    };
    let unit = if unit.trim().is_empty() {
        String::new()
    } else {
        format!(" {}", unit.trim())
    };
    let stale =
        period_us.is_some_and(|period| period > 0 && time_us.saturating_sub(sample_time) > period);
    if stale {
        format!(
            "缺测 · 末次 {}{} @ {} µs",
            format_number(value),
            unit,
            sample_time
        )
    } else {
        format!("{}{} @ {} µs", format_number(value), unit, sample_time)
    }
}

pub(super) fn playback_track_readout(
    track: &Playback,
    pointer: Option<u64>,
    cursors: [Option<u64>; 2],
) -> String {
    let period_us = playback_period_us(&track.points);
    let at = |time: Option<u64>| {
        time.map_or_else(
            || "—".to_string(),
            |us| playback_value_at(&track.points, us, period_us, &track.unit),
        )
    };
    let pointer_time = pointer.map_or_else(|| "—".to_owned(), |us| format!("{us} µs"));
    format!(
        "{}    指针 {}  {}    A {}    B {}",
        track.id,
        pointer_time,
        at(pointer),
        at(cursors[0]),
        at(cursors[1])
    )
}

pub(super) fn playback_cursor_summary(cursors: [Option<u64>; 2]) -> String {
    match cursors {
        [Some(a), Some(b)] => format!(
            "A {a} µs    B {b} µs    Δt {} µs",
            i128::from(b) - i128::from(a)
        ),
        [Some(a), None] => format!("A {a} µs    B 未设置    Δt —"),
        [None, Some(b)] => format!("A 未设置    B {b} µs    Δt —"),
        [None, None] => "A 未设置    B 未设置    Δt —".into(),
    }
}
