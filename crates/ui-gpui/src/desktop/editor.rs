//! 标定对话框只编辑物理值。提交需要再次确认完全相同的文本。
use gpui::prelude::FluentBuilder as _;
use gpui::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        v_flex,
    },
    *,
};
use openape_desktop_source::editor::{Action, CalibrationSnapshot, Editor, EditorError};
use openape_workbench::AccessScope;
mod point;
enum PageSelection {
    Save,
    Load,
    All,
}
fn action_scope(action: &Action) -> AccessScope {
    match action {
        Action::Inspect => AccessScope::Local,
        Action::Acquire | Action::Release | Action::Read(_) | Action::Commit(_) => {
            AccessScope::Device
        }
    }
}

pub(super) struct Form {
    point: point::Controls,
    model: Entity<super::WorkspaceModel>,
    pub(super) editor: Option<Editor>,
    names: Entity<InputState>,
    filter: Entity<InputState>,
    comparisons: bool,
    sides: [Entity<InputState>; 2],
    _lease_clock: Option<Task<()>>,
    _filter_events: Subscription,
    _names_events: Subscription,
    dedicated: bool,
    catalog_offset: usize,
    pub(super) draft: Entity<TextareaState>,
    pub(super) grid: Option<super::grid::Grid>,
    available: Vec<AvailableCalibration>,
    confirmation: Option<String>,
    pub(super) report: String,
    last_failure: Option<EditorError>,
}

struct AvailableCalibration {
    symbol: String,
    label: String,
}

/// 可供 MCP 审批的本机编辑器状态；仅包含人工草稿与本地网格预览。
///
/// 不包含设备地址、写权凭据或任何可执行写入动作。执行端应在用户确认后
/// 重新捕获快照并要求完全匹配，避免审批期间编辑器内容发生变化。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct AssistLocalSnapshot {
    pub(super) calibration: CalibrationSnapshot,
    pub(super) selection: String,
    pub(super) grid_text: Option<String>,
    pub(super) grid_preview: Option<String>,
    pub(super) grid_state: Option<String>,
    pub(super) draft_text: String,
    pub(super) staged_uncommitted: bool,
}
impl AssistLocalSnapshot {
    pub(super) fn matches(&self, current: &Self) -> bool {
        self == current
    }
}

fn has_uncommitted_local_edits(editor_staged: bool, grid_preview: Option<&str>) -> bool {
    editor_staged || grid_preview.is_some_and(|preview| preview != "（无暂存修改）")
}

fn lease_status(observation: Option<(&str, u64)>) -> String {
    match observation {
        Some((holder, remaining_ms)) => {
            format!("最近确认的写权持有人：{holder} · 预计剩余 {remaining_ms} ms · 到期需复查")
        }
        None => "尚无已确认的写权观测 · 查询写权后显示持有人与剩余期限 · 到期需复查".into(),
    }
}

fn calibration_diff(editor: Option<&Editor>, grid: Option<&super::grid::Grid>, cx: &App) -> String {
    let mut sections = Vec::new();
    if let Some(editor) = editor {
        let staged = editor.staged_text();
        if !staged.is_empty() {
            sections.push(
                editor
                    .preview_detailed(&staged)
                    .map(|preview| format!("批次差异\n{preview}"))
                    .unwrap_or_else(|error| format!("批次差异暂不可用：{}", error.into_report())),
            );
        }
    }
    if let Some(grid) = grid {
        let preview = grid.preview_changes(cx);
        if preview != "（无暂存修改）" {
            sections.push(format!("网格草稿差异\n{preview}"));
        }
    }
    if sections.is_empty() {
        "（无暂存修改）".into()
    } else {
        sections.join("\n\n")
    }
}

impl Form {
    pub fn new(
        model: Entity<super::WorkspaceModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("筛选符号、别名、维度或单位"));
        let names = cx.new(|cx| InputState::new(window, cx).placeholder("标定量符号，以空格分隔"));
        let filter_events = cx.subscribe(&filter, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.catalog_offset = 0;
                cx.notify();
            }
        });
        let names_events = cx.subscribe(&names, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.confirmation = None;
                cx.notify();
            }
        });
        Self {
            filter,
            comparisons: false,
            sides: ["参考页号或左侧数据集 JSON", "工作页号或右侧数据集 JSON"]
                .map(|title| cx.new(|cx| InputState::new(window, cx).placeholder(title))),
            _lease_clock: None,
            _filter_events: filter_events,
            _names_events: names_events,
            dedicated: false,
            catalog_offset: 0,
            editor: Some(
                Editor::new(model.read(cx).port)
                    .with_timed_commits(model.read(cx).commits.clone())
                    .with_non_success_events(model.read(cx).non_success_events.clone()),
            ),
            model,
            names,
            draft: cx.new(|cx| TextareaState::new(window, cx)),
            confirmation: None,
            point: Default::default(),
            grid: None,
            available: Vec::new(),
            last_failure: None,
            report:
                "查询写权和标定量后，申请写权并读取原值。关闭窗口不会释放写权，请用完主动释放。"
                    .into(),
        }
    }

    pub(super) fn set_dedicated(
        &mut self,
        dedicated: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dedicated = dedicated;
        self.confirmation = None;
        if dedicated && self.available.is_empty() && self.grid.is_none() {
            self.run(Action::Inspect, window, cx);
        }
        cx.notify();
    }

    pub(super) fn show(
        form: Entity<Self>,
        window: &mut Window,
        cx: &mut App,
        restore: Option<(WeakEntity<super::Workspace>, super::WorkspaceView)>,
    ) {
        if !window.has_active_dialog(cx) {
            form.update(cx, |form, _| form.confirmation = None);
            let model = form.read(cx).model.read(cx);
            let title = model.channel.identity().map_or_else(
                || "标定 · 物理值".to_owned(),
                |(source, _)| {
                    format!(
                        "标定 · {} 端口 {} · 仅写入本通道",
                        source.trim_end_matches('/'),
                        model.port
                    )
                },
            );
            window.open_dialog(cx, move |dialog, _, _| {
                let restore = restore.clone();
                dialog
                    .on_close(move |_, window, cx| {
                        if let Some((workspace, view)) = &restore {
                            let _ = workspace
                                .update(cx, |workspace, cx| workspace.set_view(*view, window, cx));
                        }
                    })
                    .title(title.clone())
                    .width(px(760.))
                    .overlay_closable(false)
                    .child(form.clone())
            });
        }
    }

    fn run(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let denied = self
            .model
            .read(cx)
            .access
            .restriction_for(action_scope(&action));
        if let Some(reason) = denied {
            self.confirmation = None;
            self.report = reason;
            cx.notify();
            return;
        }
        if self.editor.is_none() {
            self.report = "上次操作尚未完成，请等待回执后重试。".into();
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
            self.grid
                .as_ref()
                .and_then(|grid| grid.text(cx).ok())
                .or_else(|| Some(text.clone()))
        } else {
            None
        };
        let inspect = matches!(action, Action::Inspect);
        self.last_failure = None;
        self.report = "处理中，请等待回执…".into();
        cx.notify();
        let task = tokio::spawn(async move {
            let result = editor.run_detailed(action).await;
            (editor, result)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((editor, result)) => {
                        let result = result.map_err(|error| {
                            let report = error.report();
                            this.last_failure = Some(error);
                            report
                        });
                        if inspect
                            && let Ok(text) = &result
                        {
                            this.available = parse_available(text);
                            this.catalog_offset = 0;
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
                                None => {
                                    let mut report = String::from("已读取。按原顺序编辑物理值，核对后整批提交。");
                                    for name in names.split_whitespace() {
                                        if let Some(meta) = editor.metadata(name) {
                                            let raw = meta.raw_hex().unwrap_or_else(|| "-".into());
                                            let unit = if meta.unit().is_empty() { "-" } else {meta.unit()};
                                            report.push_str(&format!("\n{name} · 单位 {unit} · 量程 {} · 原始字节 {raw}",meta.range_label()));
                                        }
                                    }
                                    report
                                },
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
                        this.refresh_lease_clock(cx);
                    }
                    Err(e) => this.report = format!("操作结果未知，需重新连接并核对审计。{e}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_lease_clock(&mut self, cx: &mut Context<Self>) {
        self._lease_clock = None;
        let Some((_, remaining)) = self.editor.as_ref().and_then(Editor::lease_observation) else {
            return;
        };
        if remaining == 0 {
            return;
        }
        // 只刷新界面，既不查询也不续租。新观测替换旧任务，过期后停止。
        self._lease_clock = Some(cx.spawn(async move |this, cx| {
            let mut delay = remaining;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(delay.min(1000)))
                    .await;
                let Ok(Some(left)) = this.update(cx, |form, cx| {
                    let (_, left) = form.editor.as_ref()?.lease_observation()?;
                    cx.notify();
                    Some(left)
                }) else {
                    break;
                };
                if left == 0 {
                    break;
                }
                delay = left;
            }
        }));
    }

    pub(super) fn selection_input(&self, cx: &App) -> String {
        self.names.read(cx).value().to_string()
    }

    pub(super) fn assist_calibration_snapshot(&self) -> Result<CalibrationSnapshot, String> {
        self.editor
            .as_ref()
            .map(Editor::snapshot)
            .ok_or_else(|| "MCP_STOP: 标定编辑器忙，需等待当前操作".into())
    }

    /// 捕获本地人工编辑器的审批状态。只读取 GPUI 草稿和 Editor 快照，不触达设备。
    pub(super) fn assist_local_snapshot(&self, cx: &App) -> Result<AssistLocalSnapshot, String> {
        if self.confirmation.is_some() {
            return Err("MCP_STOP: 当前编辑器已有待确认写入，请先取消或完成人工确认".into());
        }
        let calibration = self
            .editor
            .as_ref()
            .map(Editor::snapshot)
            .ok_or_else(|| "MCP_STOP: 标定编辑器忙，需等待当前操作".to_owned())?;
        let grid_text = self.grid.as_ref().map(|grid| grid.text(cx)).transpose()?;
        let grid_preview = self.grid.as_ref().map(|grid| grid.preview_changes(cx));
        let grid_state = self.grid.as_ref().map(super::grid::Grid::assist_state);
        Ok(AssistLocalSnapshot {
            staged_uncommitted: has_uncommitted_local_edits(
                !calibration.staged_is_empty(),
                grid_preview.as_deref(),
            ),
            calibration,
            selection: self.selection_input(cx),
            grid_text,
            grid_preview,
            grid_state,
            draft_text: self.draft.read(cx).value().to_string(),
        })
    }

    /// 在给定本地审批快照仍完全匹配时设置单表单元格选区；最多 256 格、零基坐标。
    /// 仅变更桌面选区，不触达设备。成功后调用方应重新捕获快照供后续操作审批。
    pub(super) fn assist_select_grid_cells(
        &mut self,
        expected: &AssistLocalSnapshot,
        sheet: &str,
        cells: &[(usize, usize)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        self.verify_assist_local_snapshot(expected, cx)?;
        let grid = self
            .grid
            .as_ref()
            .ok_or_else(|| "MCP_STOP: 当前没有打开的标定网格".to_owned())?;
        let result = grid.assist_select_cells(sheet, cells)?;
        cx.notify();
        window.refresh();
        Ok(result)
    }

    /// 在给定本地审批快照仍完全匹配时撤销最近一批网格草稿，不提交设备。
    pub(super) fn assist_undo_grid(
        &mut self,
        expected: &AssistLocalSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        self.verify_assist_local_snapshot(expected, cx)?;
        let grid = self
            .grid
            .as_ref()
            .ok_or_else(|| "MCP_STOP: 当前没有打开的标定网格".to_owned())?;
        let result = grid.assist_undo(window, cx)?;
        cx.notify();
        window.refresh();
        Ok(result)
    }

    fn verify_assist_local_snapshot(
        &self,
        expected: &AssistLocalSnapshot,
        cx: &App,
    ) -> Result<(), String> {
        if self.confirmation.is_some() {
            return Err("MCP_STOP: 当前编辑器已有待确认写入，请先取消或完成人工确认".into());
        }
        let current = self.assist_local_snapshot(cx)?;
        if !expected.matches(&current) {
            return Err("MCP_STOP: 本地编辑器状态已变化，请重新捕获并审批快照".into());
        }
        Ok(())
    }

    pub(super) fn assist_calibration_selection(&self, cx: &App) -> Result<Vec<String>, String> {
        let text = self.names.read(cx).value().to_string();
        if text.trim().is_empty() {
            return Err("MCP_STOP: 当前标定选量为空，需重新审批".into());
        }
        manual_symbols(&text).map_err(|_| "MCP_STOP: 当前标定选量无效，需重新审批".into())
    }

    pub(super) fn load_selection(
        &mut self,
        expected: &str,
        symbols: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.editor.is_none()
            || self.confirmation.is_some()
            || self.selection_input(cx) != expected
        {
            return Err("MCP_STOP: 编辑器忙、待确认或选量已改变，请核对后重新审批".into());
        }
        self.names.update(cx, |input, cx| {
            input.set_value(symbols.join(" "), window, cx)
        });
        self.report = format!("AI 已载入 {} 项，未读取设备。", symbols.len());
        cx.notify();
        Ok(())
    }

    fn page_symbols(&mut self, mode: PageSelection, window: &mut Window, cx: &mut Context<Self>) {
        self.confirmation = None;
        let (owner, channel) = match &self.model.read(cx).channel {
            super::channels::Channel::Secondary(target) => {
                let Some(owner) = target.upgrade() else {
                    return;
                };
                (owner, "B")
            }
            _ => (self.model.clone(), "A"),
        };
        let data = &owner.read(cx).data;
        let page = data
            .page_names()
            .nth(data.active_page())
            .unwrap_or_default()
            .to_owned();
        if matches!(mode, PageSelection::Save) {
            let text = self.names.read(cx).value().to_string();
            let symbols = if text.trim().is_empty() {
                Ok(Vec::new())
            } else {
                manual_symbols(&text)
            };
            self.report = match symbols.and_then(|symbols| {
                owner.update(cx, |model, cx| {
                    model.data.set_page_calibrations(channel, symbols)?;
                    cx.notify();
                    Ok(())
                })
            }) {
                Ok(()) => {
                    format!("已更新「{page}」通道 {channel} 的标定选量。导出工程可保留分页。")
                }
                Err(reason) => reason,
            };
        } else {
            let (scope, names) = if matches!(mode, PageSelection::All) {
                match data.all_page_calibrations(channel) {
                    Ok(items) if !items.is_empty() => (
                        format!("全部工况（去重后 {} 项）", items.len()),
                        items.join(" "),
                    ),
                    Ok(_) => {
                        self.report = format!("通道 {channel} 各页均无标定选量，保留当前输入。");
                        cx.notify();
                        return;
                    }
                    Err(reason) => {
                        self.report = reason;
                        cx.notify();
                        return;
                    }
                }
            } else {
                (
                    format!("「{page}」"),
                    data.page_calibrations(channel).join(" "),
                )
            };
            self.names
                .update(cx, |input, cx| input.set_value(names, window, cx));
            self.report = format!("已载入{scope}通道 {channel} 的标定选量，尚未读取设备。");
        }
        cx.notify();
    }

    fn submit(&mut self, stage_only: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            self.report = "上次操作尚未完成，本次未提交。".into();
            cx.notify();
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
        self.last_failure = None;
        let count = match editor.stage_detailed(&text) {
            Ok(n) => n,
            Err(error) => {
                self.confirmation = None;
                self.report = error.report();
                self.last_failure = Some(error);
                cx.notify();
                return;
            }
        };
        if stage_only || count == 0 {
            self.confirmation = None;
            self.report = format!("已暂存 {count} 项，尚未写入。可读取其他标定量继续编辑。");
            cx.notify();
            return;
        }
        let text = editor.staged_text();
        if self.confirmation.as_ref() == Some(&text) {
            self.run(Action::Commit(text), window, cx);
        } else {
            match editor.preview_detailed(&text) {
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
                    self.report = error.report();
                    self.last_failure = Some(error);
                }
            }
            cx.notify();
        }
    }

    fn compare_datasets(&mut self, cx: &mut Context<Self>) {
        self.confirmation = None;
        self.report = Editor::compare_datasets(
            &self.sides[0].read(cx).value(),
            &self.sides[1].read(cx).value(),
        )
        .unwrap_or_else(|error| error);
        cx.notify();
    }

    fn compare_pages(&mut self, cx: &mut Context<Self>) {
        self.confirmation = None;
        if !self.model.read(cx).access.allows(AccessScope::Device) {
            return;
        }
        let [Ok(reference), Ok(working)] = self
            .sides
            .each_ref()
            .map(|input| input.read(cx).value().trim().parse::<u8>())
        else {
            self.report = "请输入 0～255 的参考页号和工作页号".into();
            cx.notify();
            return;
        };
        let Some(mut editor) = self.editor.take() else {
            return;
        };
        self.report = format!("正在比较页 {reference} 与 {working}，等待恢复回执");
        cx.notify();
        let task = tokio::spawn(async move {
            let result = editor.compare_pages(reference, working).await;
            (editor, result)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok((editor, report)) => {
                        view.editor = Some(editor);
                        view.report = report.unwrap_or_else(|error| error);
                    }
                    Err(_) => view.report = "页比较中断，请核对设备当前页和写权".into(),
                }
                cx.notify();
            });
        })
        .detach();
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
            if self.dedicated {
                symbols.retain(|item| item != symbol);
                self.names.update(cx, |input, cx| {
                    input.set_value(symbols.join(" "), window, cx)
                });
                self.report = format!("已从下次读取中移除 {symbol}，已暂存的修改保持不变");
            } else {
                self.report = format!("{symbol} 已在手工选量中");
            }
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
        let device_allowed = self.model.read(cx).access.allows(AccessScope::Device);
        let lease_text = lease_status(self.editor.as_ref().and_then(Editor::lease_observation));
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
                        Button::new("acquire")
                            .label("申请写权")
                            .disabled(!device_allowed)
                            .on_click(
                                cx.listener(|this, _, w, cx| this.run(Action::Acquire, w, cx)),
                            ),
                    )
                    .child(
                        Button::new("release")
                            .label("释放写权")
                            .disabled(!device_allowed)
                            .on_click(
                                cx.listener(|this, _, w, cx| this.run(Action::Release, w, cx)),
                            ),
                    )
                    .child(
                        div()
                            .id("calibration-lease-status")
                            .role(gpui::accesskit::Role::Label)
                            .aria_value(lease_text.clone())
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(lease_text),
                    ),
            )
            .child(div().text_xs().text_color(cx.theme().muted_foreground).child(
                "手工选量：支持空格、逗号、分号或换行；重复符号按首次顺序去重，最多 256 项。读取会替换当前编辑内容，已加入批次的修改会保留。",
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
                            .disabled(!device_allowed)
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
                )
                .child(Button::new("save-page-symbols").xsmall().label("保存本页选量").on_click(cx.listener(|this, _, w, cx| this.page_symbols(PageSelection::Save, w, cx))))
                .child(Button::new("load-page-symbols").xsmall().label("载入本页选量").on_click(cx.listener(|this, _, w, cx| this.page_symbols(PageSelection::Load, w, cx))))
                .child(Button::new("load-all-page-symbols").xsmall().label("汇总各页").on_click(cx.listener(|this, _, w, cx| this.page_symbols(PageSelection::All, w, cx))))
                .child(Button::new("stage").xsmall().label("加入批次").on_click(cx.listener(|this, _, w, cx| this.submit(true, w, cx))))
                .child(Button::new("clear-stage").xsmall().label("清空批次").on_click(cx.listener(|this, _, _, cx| {
                    if let Some(editor) = this.editor.as_mut() {
                        editor.clear_staged();
                        this.confirmation = None;
                        this.report = "批次已清空。当前编辑仍保留，核对时将重新加入。".into();
                        cx.notify();
                    }
                }))),
            );
        if !self.dedicated && !self.available.is_empty() {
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
        let editor = root
            .child(match &self.grid {
                Some(grid) => self.point_view(grid, window, cx),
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
                    .disabled(self.confirmation.is_some() && !device_allowed)
                    .on_click(cx.listener(|this, _, w, cx| this.submit(false, w, cx))),
            )
            .when(
                self.last_failure
                    .as_ref()
                    .and_then(EditorError::diagnostic)
                    .is_some(),
                |editor| {
                    editor.child(
                        Button::new("copy-calibration-diagnostic")
                            .label("复制最近标定错误 JSON")
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(json) = this
                                    .last_failure
                                    .as_ref()
                                    .and_then(EditorError::diagnostic_json)
                                {
                                    cx.write_to_clipboard(ClipboardItem::new_string(json));
                                }
                            })),
                    )
                },
            )
            .child(
                div()
                    .id("calibration-report")
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(self.report.clone())
                    .h(px(110.))
                    .overflow_y_scroll()
                    .child(self.report.clone()),
            );
        if !self.dedicated {
            return editor.into_any_element();
        }
        const PAGE: usize = 48;
        let query = self.filter.read(cx).value().trim().to_lowercase();
        let selected = manual_symbols(&self.names.read(cx).value()).unwrap_or_default();
        let matches: Vec<_> = self
            .available
            .iter()
            .enumerate()
            .filter(|(_, item)| query.is_empty() || item.label.to_lowercase().contains(&query))
            .collect();
        let count = matches.len();
        let start = self
            .catalog_offset
            .min(count.saturating_sub(1) / PAGE * PAGE);
        let end = (start + PAGE).min(count);
        let mut list = v_flex()
            .id("calibration-symbols")
            .h(px(440.))
            .overflow_y_scroll()
            .gap_1();
        for &(index, item) in &matches[start..end] {
            let symbol = item.symbol.clone();
            let prefix = if selected.contains(&symbol) {
                "✓  "
            } else {
                ""
            };
            list = list.child(
                Button::new(("catalog-row", index))
                    .small()
                    .ghost()
                    .w_full()
                    .tooltip(item.label.clone())
                    .label(format!("{prefix}{}", item.label))
                    .on_click(cx.listener(move |this, _, w, cx| this.add_symbol(&symbol, w, cx))),
            );
        }
        if count == 0 {
            list = list.child(if self.available.is_empty() {
                "暂无标定量，请查询写权与标定量"
            } else {
                "没有匹配的标定量"
            });
        }
        let sidebar =
            v_flex()
                .w(px(300.))
                .flex_none()
                .gap_2()
                .child(format!(
                    "标定量 · 已选 {} / {}",
                    selected.len(),
                    self.available.len()
                ))
                .child(
                    Button::new("compare-toggle")
                        .xsmall()
                        .label(if self.comparisons {
                            "收起差异比较"
                        } else {
                            "页与数据集比较"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.comparisons = !this.comparisons;
                            cx.notify();
                        })),
                )
                .when(self.comparisons, |column| {
                    column
                        .child(Input::new(&self.sides[0]).aria_label("参考页号或左侧数据集 JSON"))
                        .child(Input::new(&self.sides[1]).aria_label("工作页号或右侧数据集 JSON"))
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("compare-pages")
                                        .xsmall()
                                        .label("切页比较并恢复")
                                        .disabled(!device_allowed || self.editor.is_none())
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.compare_pages(cx)),
                                        ),
                                )
                                .child(
                                    Button::new("compare-datasets")
                                        .xsmall()
                                        .label("比较数据集")
                                        .disabled(self.editor.is_none())
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.compare_datasets(cx)),
                                        ),
                                ),
                        )
                })
                .child(Input::new(&self.filter).aria_label("筛选标定量"))
                .child(list)
                .child(
                    h_flex()
                        .justify_between()
                        .child(Button::new("cal-prev").xsmall().label("上一组").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.catalog_offset = start.saturating_sub(PAGE);
                                cx.notify();
                            }),
                        ))
                        .child(format!(
                            "{}–{end} / {count}",
                            start + usize::from(count > 0)
                        ))
                        .child(Button::new("cal-next").xsmall().label("下一组").on_click(
                            cx.listener(move |this, _, _, cx| {
                                if end < count {
                                    this.catalog_offset = end;
                                    cx.notify();
                                }
                            }),
                        )),
                );
        let diff = calibration_diff(self.editor.as_ref(), self.grid.as_ref(), cx);
        v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_3()
                    .child(sidebar)
                    .child(div().flex_1().min_w_0().child(editor)),
            )
            .child(
                v_flex()
                    .id("calibration-diff-list")
                    .w_full()
                    .gap_1()
                    .child("差异清单")
                    .child(
                        div()
                            .id("calibration-diff-content")
                            .role(gpui::accesskit::Role::Label)
                            .aria_value(diff.clone())
                            .h(px(96.))
                            .overflow_y_scroll()
                            .child(diff),
                    ),
            )
            .into_any_element()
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
            let mut alias = "";
            let mut shape = "";
            let mut unit = "";
            for segment in segments {
                if let Some(value) = segment.strip_prefix("name=") {
                    name = value.trim();
                } else if let Some(value) = segment.strip_prefix("alias=") {
                    alias = value.trim();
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
            if !alias.is_empty() && alias != "-" && alias != name && alias != symbol {
                details.push(alias);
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

#[cfg(test)]
mod tests {
    use super::{AccessScope, Action, action_scope, has_uncommitted_local_edits, lease_status};
    use openape_workbench::Access;

    #[test]
    fn inspect_stays_available_when_device_actions_are_locked() {
        let locked = [
            Access::Unknown,
            Access::Held("cli:alice@instance-1".into(), 17),
        ];
        assert_eq!(action_scope(&Action::Inspect), AccessScope::Local);
        for access in &locked {
            assert!(access.allows(action_scope(&Action::Inspect)));
            for action in [
                Action::Acquire,
                Action::Release,
                Action::Read("rpm".into()),
                Action::Commit("rpm = 1".into()),
            ] {
                assert_eq!(action_scope(&action), AccessScope::Device);
                assert!(!access.allows(action_scope(&action)));
            }
        }
        assert!(Access::Free.allows(AccessScope::Device));
    }

    #[test]
    fn local_snapshot_marks_editor_and_grid_edits_without_device_actions() {
        assert!(!has_uncommitted_local_edits(false, None));
        assert!(!has_uncommitted_local_edits(false, Some("（无暂存修改）")));
        assert!(has_uncommitted_local_edits(true, None));
        assert!(has_uncommitted_local_edits(false, Some("行 1 列 1：1 → 2")));
    }

    #[test]
    fn lease_status_uses_only_confirmed_holder_and_remaining_time() {
        assert_eq!(
            lease_status(Some(("desktop:alice", 12_345))),
            "最近确认的写权持有人：desktop:alice · 预计剩余 12345 ms · 到期需复查"
        );
        assert_eq!(
            lease_status(None),
            "尚无已确认的写权观测 · 查询写权后显示持有人与剩余期限 · 到期需复查"
        );
    }
}
