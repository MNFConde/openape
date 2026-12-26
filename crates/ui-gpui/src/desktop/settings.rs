use super::*;
use gpui::component::{
    button::Button,
    input::{Input, InputState, Textarea, TextareaState},
};
use openape_desktop_source::settings::{Action, execute};

pub(super) struct Settings {
    model: Entity<WorkspaceModel>,
    document: Entity<TextareaState>,
    event: Entity<InputState>,
    divider: Entity<InputState>,
    signals: Entity<InputState>,
    message: String,
    busy: bool,
}

impl Settings {
    pub fn new(model: Entity<WorkspaceModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            model,
            document: cx.new(|cx| TextareaState::new(window, cx)),
            event: cx.new(|cx| InputState::new(window, cx).default_value("0")),
            divider: cx.new(|cx| InputState::new(window, cx).default_value("1")),
            signals: cx
                .new(|cx| InputState::new(window, cx).placeholder("工程观测量 ID，空格分隔")),
            message: String::new(),
            busy: false,
        };
        panel.send(Action::Inspect, cx);
        panel
    }

    fn send(&mut self, action: Action, cx: &mut Context<Self>) {
        if !matches!(action, Action::Inspect)
            && let Some(reason) = self.model.read(cx).access.restriction()
        {
            self.message = reason;
            cx.notify();
            return;
        }
        if self.busy {
            return;
        }
        self.busy = true;
        self.message = "处理中…".into();
        cx.notify();
        let port = self.model.read(cx).port;
        let resubscribe = matches!(action, Action::Connect | Action::Capture { .. });
        let task = tokio::spawn(execute(port, action));
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |panel, cx| {
                panel.busy = false;
                match result {
                    Ok(snapshot) => {
                        panel.message = snapshot.summary.clone();
                        panel.model.update(cx, |model, cx| {
                            model.snapshot = snapshot;
                            if resubscribe {
                                model.subscribe(cx);
                            }
                            cx.notify();
                        });
                    }
                    Err(e) => panel.message = format!("操作未确认，请先刷新核对。{e}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn capture(&mut self, cx: &mut Context<Self>) {
        let event = self.event.read(cx).value().trim().parse();
        let divider = self.divider.read(cx).value().trim().parse();
        let ids = self
            .signals
            .read(cx)
            .value()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if let (Ok(event), Ok(divider)) = (event, divider) {
            self.send(
                Action::Capture {
                    event,
                    divider,
                    ids,
                },
                cx,
            );
        } else {
            self.message = "事件范围 0–65535，预分频范围 1–255".into();
            cx.notify();
        }
    }
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut actions = h_flex().gap_2();
        for (label, action) in [
            ("刷新", Action::Inspect),
            ("重载工程", Action::Load),
            ("连接 ECU", Action::Connect),
            ("断开连接", Action::Disconnect),
        ] {
            actions = actions.child(
                Button::new(label)
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.send(action.clone(), cx))),
            );
        }
        let mut ids: Vec<_> = self.model.read(cx).snapshot.signals.keys().collect();
        ids.sort_unstable();
        let sample = ids
            .into_iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join("   ");
        v_flex().px_4().py_2().gap_2().text_sm()
            .child(actions.child(div().flex_1().truncate().child(self.message.clone())))
            .child(h_flex().gap_2()
                .child("完整 TOML")
                .child(div().flex_1().child(Textarea::new(&self.document).aria_label("完整连接配置").h(px(74.))))
                .child(Button::new("replace-config").label("替换配置").on_click(cx.listener(|this,_,_,cx| {
                    let doc = this.document.read(cx).value().to_string();
                    this.send(Action::Configure(doc),cx);
                }))))
            .child("断开后可替换完整配置。首行 schema_version=1，按需填写 channel 或 xcp_udp、daq_event 和 address_extension。")
            .child(h_flex().gap_2().child("事件").child(Input::new(&self.event).w(px(86.)))
                .child("预分频").child(Input::new(&self.divider).w(px(72.)))
                .child(div().flex_1().child(Input::new(&self.signals)))
                .child(Button::new("replace-list").label("替换全部 DAQ 列表").on_click(cx.listener(|this,_,_,cx| this.capture(cx)))))
            .child(div().truncate().child(format!("工程 ID 示例   {sample}")))
    }
}
