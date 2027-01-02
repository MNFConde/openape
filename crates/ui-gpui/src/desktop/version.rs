//! 标定页的离线版本面板，不持有设备执行器。
use super::*;
use gpui::component::{
    button::Button,
    input::{Input, InputState},
};
use openape_desktop_source::{
    version_request::{Reason, Request},
    versions::{
        Side, SourceMode,
        command::{Desk, Failure, Inputs},
    },
};

fn version_label(id: &'static str, value: String) -> impl IntoElement {
    div()
        .id(id)
        .role(gpui::accesskit::Role::Label)
        .aria_value(value.clone())
        .child(value)
}

pub(super) enum Origin {
    Human(String),
    Approval(String),
}

pub(super) struct Panel {
    pub(super) desk: Desk,
    pub(super) open: bool,
    directory: Entity<InputState>,
    numbers: [Entity<InputState>; 4],
    mode: Option<SourceMode>,
    reason: Reason,
    notice: String,
    cursor: usize,
}

impl Panel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let mut input =
            |hint: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        Self {
            desk: Desk::default(),
            open: false,
            directory: input("本地已有目录（绝对路径）"),
            numbers: ["0", "1", "2", "0"].map(input),
            mode: None,
            reason: Reason::Tuning,
            notice: "基线取读回值，分支取读回值和已加入批次的修改。未加入批次的编辑不会进入版本。"
                .into(),
            cursor: 0,
        }
    }
    fn number(&self, index: usize, default: u32, cx: &App) -> Result<u32, Failure> {
        let text = self.numbers[index].read(cx).value();
        let s = text.trim();
        if s.is_empty() {
            return Ok(default);
        }
        s.parse().map_err(|_| Failure::Argument)
    }
    fn version(&self, index: usize, cx: &App) -> Result<u16, Failure> {
        self.number(index, [0, 1, 2, 0][index], cx)?
            .try_into()
            .map_err(|_| Failure::Argument)
    }
    fn request(&self, action: Action, cx: &App) -> Result<Request, Failure> {
        let id = |n| self.version(n, cx);
        let offset = || self.number(3, 0, cx);
        Ok(match action {
            Action::Baseline => Request::Baseline {},
            Action::Branch => Request::Branch {
                parent: id(0)?,
                reason: self.reason,
            },
            Action::Preview | Action::Merge => {
                let (base, left, right) = (id(0)?, id(1)?, id(2)?);
                if matches!(action, Action::Merge) {
                    Request::Merge { base, left, right }
                } else {
                    Request::Preview {
                        base,
                        left,
                        right,
                        offset: offset()?,
                    }
                }
            }
            Action::Restore => Request::Restore {
                parent: id(0)?,
                target: id(2)?,
            },
            Action::History => Request::History {
                offset: self.version(3, cx)?,
            },
            Action::Save => Request::Save {},
            Action::Open => Request::Open {},
        })
    }
}

#[derive(Clone, Copy)]
enum Action {
    Baseline,
    Branch,
    Preview,
    Merge,
    Restore,
    History,
    Save,
    Open,
}

impl Workspace {
    fn version_inputs(&self, cx: &App) -> Result<Inputs, Failure> {
        let editor = self
            .form
            .read(cx)
            .assist_local_snapshot(cx)
            .map_err(|_| Failure::Busy)?;
        let model = self.model.read(cx);
        let epoch = format!(
            "{:?}",
            (
                model.port,
                model.stream_serial,
                model.catalog_revision,
                model.replay_generation,
                model.data.status(),
                &model.links,
                self.version.mode
            )
        );
        let folder = self.version.directory.read(cx).value();
        Inputs::capture(
            editor.calibration,
            self.version.mode.unwrap_or(SourceMode::ElfOnly),
            folder.as_ref(),
            &epoch,
            &[
                &editor.selection,
                &editor.draft_text,
                editor.grid_text.as_deref().unwrap_or_default(),
                editor.grid_preview.as_deref().unwrap_or_default(),
                editor.grid_state.as_deref().unwrap_or_default(),
            ],
        )
    }

    /// 主控将请求与初次指纹一并冻结，批准时再次取值并比对，空值一律拒绝。
    pub(super) fn version_fingerprint(&self, cx: &App) -> Option<String> {
        let inputs = self.version_inputs(cx).ok()?;
        self.version.desk.fingerprint(&inputs).ok()
    }

    pub(super) fn version_request(
        &mut self,
        request: &Request,
        origin: Origin,
        cx: &mut Context<Self>,
    ) -> Result<String, Failure> {
        if matches!(request, Request::Baseline {} | Request::Branch { .. })
            && self.version.mode.is_none()
        {
            return Err(Failure::Mode);
        }
        let inputs = self.version_inputs(cx)?;
        let panel = &mut self.version;
        let result = match origin {
            Origin::Approval(token) => panel.desk.approved(*request, &inputs, &token),
            Origin::Human(token) => {
                if panel.desk.fingerprint(&inputs)? != token {
                    return Err(Failure::Changed);
                }
                panel.desk.manual(*request, &inputs, &self.history_dir)
            }
        };
        if result.is_ok() {
            if matches!(request, Request::Merge { .. }) {
                panel.cursor = 0;
            }
            panel.notice = if panel.desk.review().is_some() {
                "合并尚未发布，请人工逐单元裁决。".into()
            } else {
                "操作完成，仅改变本地版本，不写入 ECU。".into()
            };
        }
        cx.notify();
        result
    }

    fn version_click(&mut self, action: Action, cx: &mut Context<Self>) {
        let result = self.version.request(action, cx).and_then(|request| {
            let token = self
                .version_fingerprint(cx)
                .ok_or_else(|| self.version_inputs(cx).err().unwrap_or(Failure::Busy))?;
            self.version_request(&request, Origin::Human(token), cx)
        });
        if let Err(e) = result {
            self.version.notice = e.to_string();
        }
        cx.notify();
    }

    pub(super) fn version_bar(&self, cx: &Context<Self>) -> AnyElement {
        let pending = self.version.desk.review().is_some();
        h_flex()
            .gap_2()
            .px_3()
            .flex_none()
            .child(
                Button::new("versions-open-panel")
                    .small()
                    .label(if pending {
                        "版本 · 待人工裁决"
                    } else {
                        "标定版本"
                    })
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.version.open = true;
                        cx.notify();
                    })),
            )
            .child(if pending {
                "合并未发布，请逐项查看冲突"
            } else {
                "主通道 · 离线基线、分支与合并"
            })
            .into_any_element()
    }

    pub(super) fn version_panel(&self, cx: &Context<Self>) -> AnyElement {
        let panel = &self.version;
        let count = panel.desk.history().map_or(0, |h| h.revisions().len());
        let title = format!(
            "主通道 · 本地标定版本 · {count} 个版本{}",
            if panel.desk.dirty() {
                " · 未保存"
            } else {
                ""
            }
        );
        v_flex()
            .id("version-scroll")
            .size_full()
            .overflow_y_scroll()
            .gap_3()
            .p_4()
            .child(
                h_flex()
                    .justify_between()
                    .child(version_label("version-title", title))
                    .child(
                        Button::new("version-close")
                            .label("返回工作台")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.version.open = false;
                                cx.notify();
                            })),
                    ),
            )
            .child("本地操作，不写 ECU。保存文件为 openape.versions；打开前请先保存本次修改。")
            .child(self.version_settings(cx))
            .child(self.version_commands(cx))
            .child(
                div()
                    .id("version-status")
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(panel.notice.clone())
                    .text_color(cx.theme().muted_foreground)
                    .child(panel.notice.clone()),
            )
            .child(self.version_conflicts(cx))
            .children(panel.desk.rows().iter().enumerate().map(|(index, row)| {
                div()
                    .id(("version-row", index))
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(row.clone())
                    .text_sm()
                    .child(row.clone())
            }))
            .into_any_element()
    }

    fn version_settings(&self, cx: &Context<Self>) -> AnyElement {
        let panel = &self.version;
        let pending = panel.desk.review().is_some();
        let mut row = h_flex().flex_wrap().gap_2();
        for (id, label, mode) in [
            ("version-elf", "仅 ELF", SourceMode::ElfOnly),
            ("version-a2l", "带 A2L", SourceMode::WithA2l),
        ] {
            row = row.child(
                Button::new(id)
                    .small()
                    .label(label)
                    .selected(panel.mode == Some(mode))
                    .disabled(pending)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.version.mode = Some(mode);
                        cx.notify();
                    })),
            );
        }
        for (id, reason) in [
            ("version-tune", Reason::Tuning),
            ("version-validate", Reason::Validation),
            ("version-correct", Reason::Correction),
        ] {
            row = row.child(
                Button::new(id)
                    .small()
                    .label(reason.label())
                    .selected(panel.reason == reason)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.version.reason = reason;
                        cx.notify();
                    })),
            );
        }
        v_flex()
            .gap_2()
            .child(
                Input::new(&panel.directory)
                    .aria_label("标定版本目录")
                    .disabled(pending),
            )
            .child("来源模式（建立基线和分支前必选） / 分支或本次裁决的理由")
            .child(row)
            .into_any_element()
    }

    fn version_commands(&self, cx: &Context<Self>) -> AnyElement {
        let mut fields = h_flex().gap_2().flex_wrap();
        for (input, title) in
            self.version
                .numbers
                .iter()
                .zip(["基线 / 父版", "左版", "右版 / 还原目标", "起始序号"])
        {
            fields = fields
                .child(title)
                .child(div().w(px(90.)).child(Input::new(input).aria_label(title)));
        }
        let mut buttons = h_flex().gap_2().flex_wrap();
        for (id, label, action) in [
            ("version-base", "建立基线", Action::Baseline),
            ("version-branch", "追加分支", Action::Branch),
            ("version-preview", "三方预览", Action::Preview),
            ("version-merge", "发起合并", Action::Merge),
            ("version-restore", "追加还原点", Action::Restore),
            ("version-history", "查看历史", Action::History),
            ("version-save", "保存版本", Action::Save),
            ("version-open", "校验重开", Action::Open),
        ] {
            let disabled = self.version.desk.review().is_some()
                && !matches!(action, Action::History | Action::Preview);
            buttons = buttons.child(
                Button::new(id)
                    .small()
                    .label(label)
                    .disabled(disabled)
                    .on_click(cx.listener(move |view, _, _, cx| view.version_click(action, cx))),
            );
        }
        v_flex()
            .gap_2()
            .child(fields)
            .child(buttons)
            .child(
                "从 0 编号，每页 16 条。基线只读，分支包含已加入批次的编辑，未暂存的输入不计入。",
            )
            .into_any_element()
    }
}

impl Workspace {
    fn version_conflicts(&self, cx: &Context<Self>) -> AnyElement {
        let panel = &self.version;
        let Some((plan, choices)) = panel.desk.review() else {
            return div().into_any_element();
        };
        let Some((index, total, detail)) = panel.desk.conflict(panel.cursor) else {
            return div().into_any_element();
        };
        let mut controls = h_flex().flex_wrap().gap_2().child(
            Button::new("version-prev")
                .label("上一冲突")
                .disabled(panel.cursor == 0)
                .on_click(cx.listener(|view, _, _, cx| {
                    view.version.cursor = view.version.cursor.saturating_sub(1);
                    cx.notify();
                })),
        );
        for (id, label, side) in [
            ("version-left", "保留左值", Side::Left),
            ("version-right", "保留右值", Side::Right),
        ] {
            controls = controls.child(
                Button::new(id)
                    .label(label)
                    .selected(choices.get(&index).is_some_and(|v| v.side == side))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let panel = &mut view.version;
                        if let Err(e) = panel.desk.choose(index, side, panel.reason) {
                            panel.notice = e.to_string();
                        }
                        cx.notify();
                    })),
            );
        }
        let selection = choices
            .get(&index)
            .map_or("尚未选择", |d| d.reason.as_str());
        v_flex()
            .gap_2()
            .child(version_label(
                "version-counter",
                format!(
                    "基线 #{} · 左 #{} / 右 #{} · 冲突 {}/{} · 已裁决 {} · 当前理由 {selection}",
                    plan.base,
                    plan.left,
                    plan.right,
                    panel.cursor + 1,
                    total,
                    choices.len()
                ),
            ))
            .child(version_label("version-detail", detail))
            .child(
                controls
                    .child(
                        Button::new("version-next")
                            .label("下一冲突")
                            .disabled(panel.cursor + 1 >= total)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.version.cursor = (view.version.cursor + 1).min(total - 1);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("version-submit")
                            .label("确认裁决并追加合并")
                            .disabled(choices.len() != total)
                            .on_click(cx.listener(|view, _, _, cx| {
                                let result = view.version_inputs(cx).and_then(|input| {
                                    view.version.desk.commit_review(&input, &view.history_dir)
                                });
                                view.version.notice = result.map_or_else(
                                    |e| e.to_string(),
                                    |_| "已人工裁决，请保存合并版本。".into(),
                                );
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("version-cancel")
                            .label("放弃合并")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.version.desk.cancel_review();
                                view.version.notice = "已放弃合并，未产生新版本。".into();
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }
}
