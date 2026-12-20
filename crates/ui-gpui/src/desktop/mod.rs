mod curve;
mod table;

use gpui::component::{ActiveTheme as _, h_flex, v_flex};
use gpui::*;
use openape_desktop_source::subscribe;
use openape_workbench::{Status, Workbench};
use std::{num::NonZeroUsize, time::Duration};

struct Workspace {
    data: Workbench,
    selected: usize,
    port: u16,
    _stream: Task<()>,
}

impl Workspace {
    fn new(port: u16, cx: &mut Context<Self>) -> Self {
        let mut rx = subscribe(port, Vec::new());
        let task = cx.spawn(async move |this, cx| {
            let mut events = Vec::new();
            while rx.recv_many(&mut events, 4096).await != 0 {
                if this
                    .update(cx, |view, cx| {
                        for event in events.drain(..) {
                            view.data.apply(event);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            }
        });
        Self {
            data: Workbench::new(NonZeroUsize::new(1024).unwrap_or(NonZeroUsize::MIN)),
            selected: 0,
            port,
            _stream: task,
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (daq, rejected) = self.data.counts();
        let status = match self.data.status() {
            Status::Waiting => format!("等待数据 · 127.0.0.1:{}", self.port),
            Status::Live => "接收中".into(),
            Status::Ended => "订阅结束".into(),
            Status::Failed(reason) => format!("订阅失败 · {reason}"),
        };
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .p_5()
            .gap_4()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("OpenAPE   /   观测"),
                    )
                    .child(format!(
                        "CAN  {}     ·     DAQ 原始帧  {}     ·     拒收  {}",
                        self.data.table().row_count(),
                        daq,
                        rejected
                    )),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    .child(table::panel(cx.entity(), self.data.table().row_count()))
                    .child(curve::panel(&self.data, self.selected)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(status),
            )
    }
}

pub(super) fn run(port: u16) {
    gpui::application()
        .with_assets(gpui::assets::Assets)
        .run(move |cx| {
            gpui::init(cx);
            let bounds = Bounds::centered(None, size(px(1200.), px(760.)), cx);
            gpui::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("OpenAPE · 观测工作台".into()),
                        ..Default::default()
                    }),
                    window_min_size: Some(size(px(840.), px(480.))),
                    ..Default::default()
                },
                cx,
                move |_, cx| cx.new(|cx| Workspace::new(port, cx)),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
