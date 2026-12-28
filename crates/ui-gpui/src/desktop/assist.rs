//! 默认关闭。每次开放只接收一个请求，确认按钮绑定这一条请求的序号。
use super::*;
use openape_desktop_source::assist::Intent;
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) struct Panel {
    generation: u64,
    waiting: Option<tokio::task::AbortHandle>,
    pending: Option<Intent>,
    stop: Option<Option<oneshot::Sender<()>>>,
    label: String,
    restart: Option<tokio::sync::watch::Receiver<()>>,
}

impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(task) = self.waiting.take() {
            task.abort();
        }
    }
}

impl Workspace {
    fn invite(&mut self, port: u16, cx: &mut Context<Self>) {
        let panel = &mut self.assist;
        if panel.waiting.is_some() || panel.pending.is_some() || panel.stop.is_some() {
            return;
        }
        let mut restart = self.model.read(cx).restart.clone();
        restart.borrow_and_update();
        panel.restart = Some(restart);
        panel.generation += 1;
        let id = panel.generation;
        panel.label = format!("等待一条本机请求 · {port}");
        let task = tokio::spawn(Intent::listen(port));
        panel.waiting = Some(task.abort_handle());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                let panel = &mut view.assist;
                if panel.generation != id {
                    return;
                }
                panel.waiting = None;
                match result {
                    Ok(Ok(intent)) => {
                        panel.label = intent.summary();
                        panel.pending = Some(intent);
                    }
                    Ok(Err(e)) => panel.label = e,
                    Err(e) => panel.label = e.to_string(),
                }
                cx.notify();
            });
            cx.background_executor()
                .timer(Duration::from_secs(30))
                .await;
            let _ = this.update(cx, |view, cx| view.decide(id, false, cx));
        })
        .detach();
    }

    fn decide(&mut self, id: u64, accept: bool, cx: &mut Context<Self>) {
        let panel = &mut self.assist;
        if id != panel.generation {
            return;
        }
        let Some(intent) = panel.pending.take() else {
            return;
        };
        let accept = accept
            && panel
                .restart
                .take()
                .is_some_and(|watch| matches!(watch.has_changed(), Ok(false)));
        let (stop, rx) = oneshot::channel();
        panel.stop = Some(Some(stop));
        let port = self.model.read(cx).port;
        panel.label = if accept {
            format!("执行中 · {}", intent.summary())
        } else {
            "拒绝中".into()
        };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = tokio::spawn(async move {
                if accept {
                    intent.approve(port, rx).await
                } else {
                    intent.reject().await
                }
            })
            .await;
            let _ = this.update(cx, |view, cx| {
                let panel = &mut view.assist;
                panel.stop = None;
                panel.label = match outcome {
                    Ok(Ok(s)) => s,
                    Ok(Err(e)) => format!("未完成 · {e}"),
                    Err(_) => "结果未知，请核对设备与审计".into(),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn assist_bar(&self, port: u16, cx: &Context<Self>) -> impl IntoElement {
        use gpui::component::button::Button;
        let panel = &self.assist;
        let id = panel.generation;
        let mut row = h_flex()
            .w_full()
            .gap_2()
            .px_4()
            .child(format!("AI · 本机 #{id}"));
        if panel.pending.is_some() {
            row = row
                .child(
                    Button::new("deny-ai")
                        .label("拒绝")
                        .on_click(cx.listener(move |view, _, _, cx| view.decide(id, false, cx))),
                )
                .child(
                    Button::new("allow-ai")
                        .label("确认本次")
                        .on_click(cx.listener(move |view, _, _, cx| view.decide(id, true, cx))),
                );
        } else if panel.waiting.is_some() || panel.stop.is_some() {
            row = row.child(
                Button::new("stop-ai")
                    .label("人工接管")
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let panel = &mut view.assist;
                        if panel.generation != id {
                            return;
                        }
                        if let Some(task) = panel.waiting.take() {
                            task.abort();
                            panel.generation += 1;
                            panel.label = "已关闭".into();
                        } else if let Some(stop) = panel.stop.as_mut() {
                            if let Some(tx) = stop.take() {
                                let _ = tx.send(());
                            }
                            panel.label = "停止新操作，等待在途结果".into();
                        }
                        cx.notify();
                    })),
            );
        } else {
            row = row.child(
                Button::new("invite-ai")
                    .label("允许一次请求")
                    .on_click(cx.listener(move |view, _, _, cx| view.invite(port, cx))),
            );
        }
        row.child(
            div()
                .flex_1()
                .child(panel.label.lines().next().unwrap_or_default().to_owned()),
        )
    }
}
