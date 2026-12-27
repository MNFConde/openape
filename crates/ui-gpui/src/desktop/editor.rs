//! 标定对话框只编辑物理值。提交需要再次确认完全相同的文本。
use gpui::{
    component::{
        ActiveTheme as _, Sizable as _, WindowExt,
        button::{Button, ButtonVariants as _},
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
    available: Vec<AvailableCalibration>,
    confirmation: Option<String>,
    report: String,
}

struct AvailableCalibration {
    symbol: String,
    label: String,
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
            available: Vec::new(),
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
        let action = match action {
            Action::Read(names) => match manual_symbols(&names) {
                Ok(symbols) => {
                    let normalized = symbols.join(" ");
                    self.names.update(cx, |input, cx| {
                        input.set_value(normalized.clone(), window, cx);
                    });
                    Action::Read(normalized)
                }
                Err(message) => {
                    self.confirmation = None;
                    self.report = message;
                    cx.notify();
                    return;
                }
            },
            action => action,
        };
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
        let commit_text = if let Action::Commit(text) = &action {
            Some(text.clone())
        } else {
            None
        };
        let inspect = matches!(action, Action::Inspect);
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
                        if inspect
                            && let Ok(text) = &result
                        {
                            this.available = parse_available(text);
                        }
                        if let (Some(names), Ok(text)) = (&names, &result) {
                            this.grid = super::grid::Grid::from_read(&editor, names, window, cx);
                            this.draft.update(cx, |input, cx| {
                                input.set_value(text.clone(), window, cx);
                            });
                            this.report = match &this.grid {
                                Some(grid) => format!(
                                    "已读取。{}。下方橙色为暂存修改；提交前不会写入，核对后再整批提交。",
                                    grid.summary()
                                ),
                                None => "已读取。按原顺序编辑物理值，核对后整批提交。".into(),
                            };
                        } else {
                            if commit && result.is_ok()
                                && let Some(grid) = &this.grid
                            {
                                grid.mark_committed(commit_text.as_deref().unwrap_or_default(), cx);
                            }
                            this.report = match &result {
                                Ok(text) => text.clone(),
                                Err(e) if commit => {
                                    format!("请核对审计和实际值，勿直接重发。{e}")
                                }
                                Err(e) if names.is_some() => {
                                    format!(
                                        "读取手工选量失败，请核对符号是否存在；当前网格若仍有显示，请重新读取后再提交：{e}"
                                    )
                                }
                                Err(e) => e.clone(),
                            };
                        }
                        this.editor = Some(editor);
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
                    self.report = match &self.grid {
                        Some(grid) => format!(
                            "将向当前 ECU 写入以下暂存修改（原始 → 暂存）。核对后再次点击确认写入。\n{}\n\nEditor 批次预览：\n{changes}",
                            grid.preview_changes(cx)
                        ),
                        None => format!(
                            "将向当前 ECU 写入以下改动。核对后再次点击确认写入。\n{changes}"
                        ),
                    };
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

    fn add_symbol(&mut self, symbol: &str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.names.read(cx).value().to_string();
        let mut symbols = if current.trim().is_empty() {
            Vec::new()
        } else {
            match manual_symbols(&current) {
                Ok(symbols) => symbols,
                Err(message) => {
                    self.report = message;
                    cx.notify();
                    return;
                }
            }
        };
        if symbols.iter().any(|item| item == symbol) {
            self.report = format!("{symbol} 已在手工选量中");
            cx.notify();
            return;
        }
        if symbols.len() >= 256 {
            self.report = "一次最多读取 256 项".into();
            cx.notify();
            return;
        }
        symbols.push(symbol.to_owned());
        let normalized = symbols.join(" ");
        self.names.update(cx, |input, cx| {
            input.set_value(normalized, window, cx);
        });
        self.report = format!("已加入选量 {symbol}（尚未读取）");
        cx.notify();
    }
}

impl Render for Form {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = v_flex()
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
            .child(div().text_xs().text_color(cx.theme().muted_foreground).child(
                "手工选量：支持空格、逗号、分号或换行；重复符号按首次顺序去重，最多 256 项。读取会替换当前暂存。",
            ))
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
            .child(
                h_flex().gap_2().child(
                    Button::new("clear-symbols")
                        .xsmall()
                        .ghost()
                        .label("清空选量")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.names.update(cx, |input, cx| {
                                input.set_value("", window, cx);
                            });
                            this.confirmation = None;
                            this.report = "已清空手工选量；当前暂存草稿未变。".into();
                            cx.notify();
                        })),
                ),
            );
        if !self.available.is_empty() {
            let mut catalog = h_flex()
                .id("calibration-catalog")
                .w_full()
                .max_h(px(88.))
                .overflow_y_scroll()
                .flex_wrap()
                .gap_1();
            for (index, item) in self.available.iter().enumerate() {
                let symbol = item.symbol.clone();
                catalog = catalog.child(
                    Button::new(("pick-calibration", index))
                        .xsmall()
                        .ghost()
                        .label(item.label.clone())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.add_symbol(&symbol, window, cx);
                        })),
                );
            }
            root = root.child(catalog);
        }
        root.child(match &self.grid {
            Some(grid) => grid.view(window, cx),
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

fn manual_symbols(input: &str) -> Result<Vec<String>, String> {
    let mut symbols = Vec::new();
    for part in input.split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | '，' | ';' | '；'))
    {
        let symbol = part.trim();
        if symbol.is_empty() {
            continue;
        }
        if symbol.contains('=') {
            return Err(format!("标定量符号 {symbol:?} 含有歧义字符 ="));
        }
        if !symbols.iter().any(|item| item == symbol) {
            symbols.push(symbol.to_owned());
        }
    }
    if symbols.is_empty() {
        return Err("请手工输入至少一个标定量符号".into());
    }
    if symbols.len() > 256 {
        return Err(format!("一次最多读取 256 项，当前 {} 项", symbols.len()));
    }
    Ok(symbols)
}

fn parse_available(text: &str) -> Vec<AvailableCalibration> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("- ")?;
            let mut segments = rest.split(" | ");
            let symbol = segments.next()?.trim();
            if symbol.is_empty() {
                return None;
            }
            let mut name = "";
            let mut shape = "";
            let mut unit = "";
            for segment in segments {
                if let Some(value) = segment.strip_prefix("name=") {
                    name = value.trim();
                } else if let Some(value) = segment.strip_prefix("shape=") {
                    shape = value.trim();
                } else if let Some(value) = segment.strip_prefix("unit=") {
                    unit = value.trim();
                }
            }
            let mut details = Vec::new();
            if !name.is_empty() && name != "-" && name != symbol {
                details.push(name);
            }
            if !shape.is_empty() && shape != "-" {
                details.push(shape);
            }
            if !unit.is_empty() && unit != "-" {
                details.push(unit);
            }
            let label = if details.is_empty() {
                symbol.to_owned()
            } else {
                format!("{symbol} · {}", details.join(" · "))
            };
            Some(AvailableCalibration {
                symbol: symbol.to_owned(),
                label,
            })
        })
        .collect()
}
