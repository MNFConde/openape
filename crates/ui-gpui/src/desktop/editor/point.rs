use super::*;
use crate::desktop::grid::Grid;
use openape_desktop_source::{
    operating_point::{Rejection, fingerprint},
    point_request::Request,
};

pub(super) struct Controls {
    picks: [usize; 5],
    expanded: bool,
    choosing: Option<usize>,
    message: String,
    timer: Option<Task<()>>,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            picks: [0, 0, 1, 1, 2],
            expanded: false,
            choosing: None,
            message: String::new(),
            timer: None,
        }
    }
}

impl Form {
    pub(in crate::desktop) fn point_error(&mut self, error: Rejection, cx: &mut Context<Self>) {
        self.point.message = error.to_string();
        cx.notify();
    }
    fn point_stamp(&self, cx: &App) -> Result<String, Rejection> {
        let m = self.model.read(cx);
        if self.confirmation.is_some() || m.taking {
            return Err(Rejection::Busy);
        }
        let grid = self.grid.as_ref().ok_or(Rejection::Binding)?;
        let inputs = grid.point_inputs(cx)?;
        let snapshot = self.editor.as_ref().ok_or(Rejection::Busy)?.snapshot();
        let access = match &m.access {
            openape_workbench::Access::Held(owner, _) => Some(owner.as_str()),
            _ => None,
        };
        Ok(fingerprint(&[
            &inputs,
            access.unwrap_or_default(),
            &format!("{:?}", self.point.picks),
            &format!("{:?}", std::mem::discriminant(&m.access)),
            m.takeover.as_deref().unwrap_or_default(),
            &self.selection_input(cx),
            &format!("{snapshot:?}"),
            &format!("{:?}", m.point_source()),
            &format!("{:?}", m.data.selected()),
            &format!(
                "{:?}",
                (
                    m.point_paused(),
                    m.point.revision,
                    m.point.replay_breaks.is_some(),
                    m.playback.is_some(),
                    m.taking
                )
            ),
        ]))
    }
    pub(in crate::desktop) fn point_fingerprint(&self, cx: &App) -> Result<String, Rejection> {
        let stamp = self.point_stamp(cx)?;
        let revision = self
            .grid
            .as_ref()
            .ok_or(Rejection::Binding)?
            .point_revision();
        Ok(fingerprint(&[&stamp, &revision.to_string()]))
    }
    pub(in crate::desktop) fn run_point(
        &mut self,
        r: &Request,
        cx: &mut Context<Self>,
    ) -> Result<String, Rejection> {
        let stamp = self.point_stamp(cx)?;
        let grid = self.grid.as_ref().ok_or(Rejection::Binding)?;
        let result = self
            .model
            .update(cx, |m, cx| grid.point_command(*r, stamp, m, cx))?;
        if let Request::Bind {
            sheet,
            x,
            y,
            x_axis,
            y_axis,
        } = *r
        {
            self.point.choosing = None;
            self.point.picks =
                [sheet, x, y.unwrap_or(1), x_axis, y_axis.unwrap_or(2)].map(usize::from);
            self.point.timer = Some(cx.spawn(async move |this, cx| {
                let mut previous = None;
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(125))
                        .await;
                    if !matches!(
                        this.update(cx, |form, cx| {
                            if form.grid.as_ref().and_then(Grid::bound_request).is_none() {
                                return false;
                            }
                            let key = form.model.read(cx).point_render_key();
                            if previous != Some(key) {
                                previous = Some(key);
                                cx.notify();
                            }
                            true
                        }),
                        Ok(true)
                    ) {
                        break;
                    }
                }
            }));
        }
        self.point.message = match r {
            Request::Apply { .. } => "已应用到当前草稿，未写设备",
            Request::Undo { .. } => "已撤销工作点草稿批次",
            Request::Interpolate { .. } | Request::Smooth { .. } => "请核对下方差异后再应用",
            Request::Bind { .. } => "已绑定，重新绑定会清空驻留",
            Request::Query { .. } => "已刷新当前工作点",
        }
        .into();
        self.point.expanded = true;
        cx.notify();
        Ok(result)
    }

    pub(super) fn point_view(
        &self,
        grid: &Grid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let m = self.model.read(cx);
        if matches!(m.channel, crate::desktop::channels::Channel::Secondary(_)) {
            return grid.view(window, cx);
        }
        let status = grid.point_status(m, cx);
        let mut panel = v_flex().gap_1().child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(
                    Button::new("operating-point")
                        .xsmall()
                        .label(if self.point.expanded {
                            "收起工作点"
                        } else {
                            "工作点与框选编辑"
                        })
                        .on_click(cx.listener(|form, _, _, cx| {
                            form.point.expanded = !form.point.expanded;
                            cx.notify();
                        })),
                )
                .child(point_label("point-position", status.unwrap_or_default())),
        );
        if self.point.expanded {
            panel = panel
                .child(self.point_toolbar(grid, cx))
                .child(point_label("point-result", self.point.message.clone()));
            if let Some(heat) = grid.point_overview() {
                panel = panel.child(heat);
            }
            if let Some(text) = grid.point_diff() {
                panel = panel.child(
                    div()
                        .id("point-diff")
                        .max_h(px(112.))
                        .overflow_y_scroll()
                        .child(point_label("point-preview-text", text)),
                );
            }
        }
        panel.child(grid.view(window, cx)).into_any_element()
    }
    fn point_toolbar(&self, grid: &Grid, cx: &mut Context<Self>) -> AnyElement {
        let names = grid.point_names();
        let signals = self.model.read(cx).data.selected();
        let mut row = h_flex().gap_1().flex_wrap();
        let mut menu = None;
        let mut picks = [0u8; 5];
        for (i, title) in ["目标", "X 信号", "Y 信号", "X 轴", "Y 轴"]
            .into_iter()
            .enumerate()
        {
            let options = if i == 1 || i == 2 {
                signals
            } else {
                names.as_slice()
            };
            let count = options.len().min(256);
            let n = self.point.picks[i] % count.max(1);
            picks[i] = n as u8;
            let name = options.get(n).map_or("未选量", String::as_str);
            let open = self.point.choosing == Some(i);
            if open {
                menu = Some(self.point_menu(i, options, cx));
            }
            row = row.child(
                Button::new(("point-pick", i))
                    .xsmall()
                    .label(format!("{title} {n} · {name} ▾"))
                    .disabled(count == 0)
                    .on_click(cx.listener(move |form, _, _, cx| {
                        form.point.choosing = (!open).then_some(i);
                        cx.notify();
                    })),
            );
        }
        let [sheet, x, y, x_axis, y_axis] = picks;
        let map = grid.point_is_map(sheet);
        let bind = Request::Bind {
            sheet,
            x,
            y: map.then_some(y),
            x_axis,
            y_axis: map.then_some(y_axis),
        };
        let ready = grid.point_ready(bind, self.model.read(cx), cx);
        let mut actions = h_flex().gap_1().flex_wrap();
        for (id, label, req) in [
            ("point-bind", "绑定并重置驻留", bind),
            ("point-query", "查询", Request::Query { sheet }),
            (
                "point-interpolate",
                "插值预览",
                Request::Interpolate { sheet },
            ),
            ("point-smooth", "平滑预览", Request::Smooth { sheet }),
            ("point-apply", "应用到草稿", Request::Apply { sheet }),
            ("point-undo", "撤销工作点编辑", Request::Undo { sheet }),
        ] {
            actions = actions.child(
                Button::new(id)
                    .xsmall()
                    .label(label)
                    .disabled(match req {
                        Request::Bind { .. } => signals.is_empty() || bind.validate().is_err(),
                        Request::Apply { .. } => !ready || !grid.point_pending(),
                        Request::Undo { .. } => !ready || !grid.point_undoable(sheet),
                        _ => !ready,
                    })
                    .on_click(cx.listener(
                        move |form, _, _, cx| match form.point_fingerprint(cx) {
                            Ok(frozen) => cx.emit(crate::desktop::operating_point::Manual {
                                request: req,
                                frozen,
                            }),
                            Err(e) => form.point_error(e, cx),
                        },
                    )),
            );
        }
        v_flex().gap_1().child("按零基序号选表与信号 · Curve 忽略 Y · 轴须为已读且未修改的一维表 · 框选最多 256 格")
            .child(row).children(menu).child(actions).into_any_element()
    }
    fn point_menu(&self, field: usize, options: &[String], cx: &Context<Self>) -> AnyElement {
        let mut list = h_flex()
            .id(("point-menu", field))
            .w_full()
            .max_h(px(100.))
            .overflow_y_scroll()
            .flex_wrap()
            .gap_1();
        for (index, name) in options.iter().take(256).enumerate() {
            list = list.child(
                Button::new(("point-option", field * 256 + index))
                    .xsmall()
                    .ghost()
                    .label(format!("{index} · {name}"))
                    .on_click(cx.listener(move |form, _, _, cx| {
                        form.point.picks[field] = index;
                        form.point.choosing = None;
                        cx.notify();
                    })),
            );
        }
        list.into_any_element()
    }
}

fn point_label(id: &'static str, text: String) -> impl IntoElement {
    div()
        .id(id)
        .role(gpui::accesskit::Role::Label)
        .aria_value(text.clone())
        .child(text)
}
