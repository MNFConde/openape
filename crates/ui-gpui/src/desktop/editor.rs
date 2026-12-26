//! 标定对话框只编辑物理值。提交需要再次确认完全相同的文本。
use gpui::{
    component::{
        WindowExt,
        button::Button,
        h_flex,
        input::{Input, InputState, Textarea, TextareaState},
        v_flex,
    },
    *,
};
use openape_desktop_source::editor::{Action, Editor};

pub(super) struct Form {
    model: Entity<super::WorkspaceModel>,
    editor: Option<Editor>,
    names: Entity<InputState>,
    draft: Entity<TextareaState>,
    grid: Option<super::grid::Grid>,
    confirmation: Option<String>,
    report: String,
}

impl Form {
    pub fn new(
        model: Entity<super::WorkspaceModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            editor: Some(Editor::new(model.read(cx).port)),
            model,
            names: cx.new(|cx| InputState::new(window, cx).placeholder("标定量符号，以空格分隔")),
            draft: cx.new(|cx| TextareaState::new(window, cx)),
            confirmation: None,
            grid: None,
            report:
                "查询写权和标定量后，申请写权并读取原值。关闭窗口不会释放写权，请用完主动释放。"
                    .into(),
        }
    }

    pub fn show(form: Entity<Self>, window: &mut Window, cx: &mut App) {
        if !window.has_active_dialog(cx) {
            form.update(cx, |form, _| form.confirmation = None);
            window.open_dialog(cx, move |dialog, _, _| {
                dialog
                    .title("标定 · 物理值")
                    .width(px(760.))
                    .overlay_closable(false)
                    .child(form.clone())
            });
        }
    }

    fn run(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(action, Action::Inspect)
            && let Some(reason) = self.model.read(cx).access.restriction()
        {
            self.confirmation = None;
            self.report = reason;
            cx.notify();
            return;
        }
        let Some(mut editor) = self.editor.take() else {
            return;
        };
        self.confirmation = None;
        let names = if let Action::Read(names) = &action {
            Some(names.clone())
        } else {
            None
        };
        let commit = matches!(action, Action::Commit(_));
        self.report = "处理中，请等待回执…".into();
        cx.notify();
        let task = tokio::spawn(async move {
            let result = editor.run(action).await;
            (editor, result)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((editor, result)) => {
                        if let (Some(names), Ok(_)) = (&names, &result) {
                            this.grid = super::grid::Grid::from_read(&editor, names, window, cx);
                        }
                        this.editor = Some(editor);
                        this.report = match result {
                            Ok(text) if names.is_some() => {
                                this.draft
                                    .update(cx, |input, cx| input.set_value(text, window, cx));
                                "已读取。按原顺序编辑物理值，核对后整批提交。".into()
                            }
                            Ok(text) => text,
                            Err(e) if commit => format!("请核对审计和实际值，勿直接重发。{e}"),
                            Err(e) => e,
                        };
                    }
                    Err(e) => this.report = format!("操作结果未知，需重新连接并核对审计。{e}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let text = match &self.grid {
            Some(grid) => match grid.text(cx) {
                Ok(text) => text,
                Err(e) => {
                    self.confirmation = None;
                    self.report = e;
                    cx.notify();
                    return;
                }
            },
            None => self.draft.read(cx).value().to_string(),
        };
        if text.trim().is_empty() {
            return;
        }
        if self.confirmation.as_ref() == Some(&text) {
            self.run(Action::Commit(text), window, cx);
        } else {
            match editor.preview(&text) {
                Ok(changes) => {
                    self.report =
                        format!("将向当前 ECU 写入以下改动。核对后再次点击确认写入。\n{changes}");
                    self.confirmation = Some(text);
                }
                Err(error) => {
                    self.confirmation = None;
                    self.report = error;
                }
            }
            cx.notify();
        }
    }
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_2()
            .text_sm()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("inspect").label("查询写权与标定量").on_click(
                            cx.listener(|this, _, w, cx| this.run(Action::Inspect, w, cx)),
                        ),
                    )
                    .child(
                        Button::new("acquire").label("申请写权").on_click(
                            cx.listener(|this, _, w, cx| this.run(Action::Acquire, w, cx)),
                        ),
                    )
                    .child(
                        Button::new("release").label("释放写权").on_click(
                            cx.listener(|this, _, w, cx| this.run(Action::Release, w, cx)),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.names).aria_label("标定量符号")),
                    )
                    .child(
                        Button::new("read")
                            .label("读取并替换草稿")
                            .on_click(cx.listener(|this, _, w, cx| {
                                let names = this.names.read(cx).value().to_string();
                                this.run(Action::Read(names), w, cx);
                            })),
                    ),
            )
            .child(match &self.grid {
                Some(grid) => grid.view(),
                None => Textarea::new(&self.draft)
                    .aria_label("标定物理值草稿")
                    .h(px(136.))
                    .into_any_element(),
            })
            .child(
                Button::new("commit")
                    .label(if self.confirmation.is_some() {
                        "确认写入"
                    } else {
                        "核对批次"
                    })
                    .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
            )
            .child(
                div()
                    .id("calibration-report")
                    .h(px(110.))
                    .overflow_y_scroll()
                    .child(self.report.clone()),
            )
    }
}
