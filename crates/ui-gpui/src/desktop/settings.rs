use super::*;
use gpui::component::{
    Disableable as _, WindowExt,
    button::Button,
    input::{Input, InputState, Position, Textarea, TextareaState},
};
use openape_desktop_source::settings::{Action, EventDirectory, execute};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    None,
    Request,
    Configure,
    Events,
    Export,
    Import,
}

#[derive(Clone)]
struct ConfigIssue {
    field: Option<String>,
    line: Option<usize>,
    column: Option<usize>,
    detail: String,
}

pub(super) struct Settings {
    model: Entity<WorkspaceModel>,
    document: Entity<TextareaState>,
    applied_config: Option<String>,
    config_issue: Option<ConfigIssue>,
    _draft_observer: Subscription,
    package: Entity<InputState>,
    folder: Entity<InputState>,
    import_folder: Entity<InputState>,
    page_name: Entity<InputState>,
    directory: EventDirectory,
    list: usize,
    event: Entity<InputState>,
    divider: Entity<InputState>,
    signals: Entity<InputState>,
    message: String,
    pending: Pending,
}

impl Settings {
    pub fn new(
        model: Entity<WorkspaceModel>,
        config: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let document = cx.new(|cx| TextareaState::new(window, cx).default_value(config.clone()));
        let draft_observer = cx.observe(&document, |_, _, cx| cx.notify());
        let applied_config = (!config.trim().is_empty()).then_some(config);
        let mut panel = Self {
            model,
            document,
            applied_config,
            config_issue: None,
            _draft_observer: draft_observer,
            package: cx
                .new(|cx| InputState::new(window, cx).placeholder("便携包完整路径（.openape）")),
            folder: cx.new(|cx| {
                InputState::new(window, cx).placeholder("工程目录绝对路径（依赖解析基准）")
            }),
            import_folder: cx.new(|cx| {
                InputState::new(window, cx).placeholder("不存在或为空的导入目标绝对路径")
            }),
            page_name: cx.new(|cx| InputState::new(window, cx).placeholder("当前工况的新名称")),
            directory: Default::default(),
            list: 0,
            event: cx.new(|cx| InputState::new(window, cx).default_value("0")),
            divider: cx.new(|cx| InputState::new(window, cx).default_value("1")),
            signals: cx
                .new(|cx| InputState::new(window, cx).placeholder("工程观测量 ID，空格分隔")),
            message: String::new(),
            pending: Pending::None,
        };
        panel.send(Action::Inspect, window, cx);
        panel
    }

    pub fn show(panel: Entity<Self>, window: &mut Window, cx: &mut App) {
        if !window.has_active_dialog(cx) {
            let title = format!(
                "工程与连接 · 本机端口 {}",
                panel.read(cx).model.read(cx).port
            );
            let cancel_panel = panel.clone();
            window.open_dialog(cx, move |dialog, _, _| {
                let cancel_panel = cancel_panel.clone();
                dialog
                    .title(title.clone())
                    .width(px(920.))
                    .overlay_closable(false)
                    .on_ok(|_, _, _| false)
                    .on_cancel(move |_, window, cx| {
                        if cancel_panel.read(cx).busy() {
                            return false;
                        }
                        cancel_panel.update(cx, |panel, cx| {
                            let dirty = panel.is_dirty(cx);
                            panel.revert_draft(window, cx);
                            panel.message = if dirty {
                                "已取消未应用的配置修改；已应用配置保持不变".into()
                            } else {
                                "已关闭配置窗口；未发送应用请求".into()
                            };
                            cx.notify();
                        });
                        true
                    })
                    .child(panel.clone())
            });
        }
    }

    fn busy(&self) -> bool {
        self.pending != Pending::None
    }

    fn is_dirty(&self, cx: &App) -> bool {
        let draft = self.draft_text(cx);
        self.applied_config.as_deref() != Some(draft.as_str())
            && !(self.applied_config.is_none() && draft.trim().is_empty())
    }

    fn draft_text(&self, cx: &App) -> String {
        self.document.read(cx).value().to_string()
    }

    fn revert_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let applied = self.applied_config.clone().unwrap_or_default();
        self.document
            .update(cx, |input, cx| input.set_value(applied, window, cx));
        self.config_issue = None;
    }

    fn cancel_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let dirty = self.is_dirty(cx);
        self.revert_draft(window, cx);
        self.message = if dirty {
            "已取消未应用的配置修改；已应用配置保持不变".into()
        } else {
            "已关闭配置窗口；未发送应用请求".into()
        };
        cx.notify();
        window.close_dialog(cx);
    }

    fn focus_issue(&mut self, issue: &ConfigIssue, window: &mut Window, cx: &mut Context<Self>) {
        let Some(line) = issue.line else {
            return;
        };
        let column = issue.column.unwrap_or_default();
        self.document.update(cx, |input, cx| {
            input.set_cursor_position(
                Position::new(
                    u32::try_from(line).unwrap_or(u32::MAX),
                    u32::try_from(column).unwrap_or(u32::MAX),
                ),
                window,
                cx,
            );
        });
    }

    fn show_config_error(&mut self, error: &str, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.draft_text(cx);
        let issue = locate_config_issue(&draft, error);
        self.focus_issue(&issue, window, cx);
        self.config_issue = Some(issue);
    }

    fn apply_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let draft = self.draft_text(cx);
        if draft.trim().is_empty() {
            let issue = ConfigIssue {
                field: Some("schema_version".into()),
                line: Some(0),
                column: Some(0),
                detail: "配置草稿为空；请从 schema_version = 2 开始填写".into(),
            };
            self.focus_issue(&issue, window, cx);
            self.config_issue = Some(issue);
            self.message = "配置草稿为空，未发送应用请求".into();
            cx.notify();
            return;
        }
        if self.applied_config.as_deref() == Some(draft.as_str()) {
            self.config_issue = None;
            self.message = "配置草稿与已应用配置一致，无需重复应用".into();
            cx.notify();
            return;
        }
        self.config_issue = None;
        self.send(Action::Configure(draft), window, cx);
    }

    fn transfer(&mut self, export: bool, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let file = std::path::PathBuf::from(self.package.read(cx).value().trim());
        let project_dir = std::path::PathBuf::from(self.folder.read(cx).value().trim());
        let dir = if export {
            project_dir.clone()
        } else {
            std::path::PathBuf::from(self.import_folder.read(cx).value().trim())
        };
        if !file.is_absolute() || !dir.is_absolute() {
            self.message = if export {
                "导出需要便携包和工程目录的绝对路径".into()
            } else {
                "导入需要便携包和导入目标的绝对路径".into()
            };
            cx.notify();
            return;
        }
        if !export && project_dir.is_absolute() && project_dir == dir {
            self.message = "导入目标不能与工程目录相同；请选择新的空目录".into();
            cx.notify();
            return;
        }
        let config = self.document.read(cx).value().to_string();
        let layout = openape_desktop_source::project::Layout::capture(&self.model.read(cx).data);
        self.pending = if export {
            Pending::Export
        } else {
            Pending::Import
        };
        self.message = if export {
            "正在校验当前配置草稿与依赖文件…".into()
        } else {
            "正在完整校验便携包与空目录条件…".into()
        };
        cx.notify();
        let task = tokio::task::spawn_blocking(move || -> Result<String, String> {
            if export {
                if file.exists() {
                    return Err("文件已存在，请指定新文件名".into());
                }
                let project = layout.pack(&config, &dir)?;
                project.export(&file)?;
                Ok(format!("已导出工况和 {} 个依赖文件", project.files.len()))
            } else {
                openape_desktop_source::project::extract(&file, &dir)?;
                Ok(
                    "已导入空目录；当前会话、工程与配置草稿均未替换，确认来源后可在新窗口打开"
                        .into(),
                )
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |panel, cx| {
                panel.pending = Pending::None;
                panel.message = match result {
                    Ok(message) => message,
                    Err(e) if export => {
                        format!("导出失败，当前工程与已应用配置保持不变：{e}")
                    }
                    Err(e) => {
                        format!("导入失败，目标工程与当前会话均未替换：{e}")
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn project_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy();
        v_flex().gap_2()
            .child("便携工程 · 导出使用当前配置草稿；a2l、dbc、elf 只从 TOML 顶层读取，相对路径以工程目录为基准。仅打开可信工程。")
            .child(h_flex().gap_2()
                .child(div().w(px(96.)).child("便携包"))
                .child(div().flex_1().child(Input::new(&self.package).disabled(busy)))
                .child(Button::new("pack").label("导出新包").disabled(busy).loading(self.pending == Pending::Export).on_click(cx.listener(move |this,_,_,cx|this.transfer(true,cx)))))
            .child(h_flex().gap_2()
                .child(div().w(px(96.)).child("工程目录"))
                .child(div().flex_1().child(Input::new(&self.folder).disabled(busy)))
                .child(Button::new("open-dir").label("新窗口打开工程").disabled(busy).on_click(cx.listener(|this,_,_,cx|{
                    if this.busy(){return;}
                    let dir=std::path::PathBuf::from(this.folder.read(cx).value().trim());
                    if !dir.is_absolute(){
                        this.message="字段“工程目录”无效：请输入绝对路径".into();
                    }else if !dir.join("project.toml").is_file(){
                        this.message=format!("字段“工程目录”无效：{} 中没有 project.toml", dir.display());
                    }else{
                        this.message=match std::env::current_exe().and_then(|exe|std::process::Command::new(exe).arg("--workbench-project").arg(dir).spawn()){
                            Ok(_)=>"已请求新窗口打开工程；当前会话、工程与配置草稿保持不变".into(),
                            Err(e)=>format!("无法打开工程：{e}")
                        };
                    }
                    cx.notify();
                }))))
            .child(h_flex().gap_2()
                .child(div().w(px(96.)).child("导入目标"))
                .child(div().flex_1().child(Input::new(&self.import_folder).disabled(busy)))
                .child(Button::new("unpack").label("导入到空目录").disabled(busy).loading(self.pending == Pending::Import).on_click(cx.listener(|this,_,_,cx|this.transfer(false,cx)))))
            .child("导入目标须不存在或为空；先校验完整包与 project.toml，再写入目录。任何失败都不替换当前工程、已应用配置或草稿。")
            .child(h_flex().gap_2().child(div().w(px(96.)).child("工况名称")).child(div().flex_1().child(Input::new(&self.page_name).disabled(busy)))
                .child(Button::new("rename").label("重命名当前工况").disabled(busy).on_click(cx.listener(|this,_,_,cx|{
                    if this.busy(){return;}
                    let name=this.page_name.read(cx).value().to_string();
                    let changed=this.model.update(cx,|model,cx|{let ok=model.data.rename_page(&name);cx.notify();ok});
                    this.message=if changed{"已更改工况名"}else{"字段“工况名称”无效：请使用非空且不重复的名称"}.into();
                    cx.notify();
                })))
                .children([("向前移动",-1isize),("向后移动",1)].into_iter().map(|(label,offset)|Button::new(label).label(label).disabled(busy).on_click(cx.listener(move|this,_,_,cx|{
                    if this.busy(){return;}
                    this.model.update(cx,|model,cx|{if let Some(to)=model.data.active_page().checked_add_signed(offset){model.data.move_page(to);cx.notify();}});
                })))))
            .into_any_element()
    }

    fn send(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        if !matches!(action, Action::Inspect)
            && let Some(reason) = self.model.read(cx).access.restriction()
        {
            self.message = reason;
            cx.notify();
            return;
        }
        if !matches!(action, Action::Inspect) {
            if self.model.read(cx).recording_uses_channel(cx) {
                self.message = "请先停止包含本通道的录制，再修改连接与采集配置。".into();
                cx.notify();
                return;
            }
            self.directory = EventDirectory::default();
            self.list = 0;
        }
        let submitted = match &action {
            Action::Configure(config) => Some(config.clone()),
            _ => None,
        };
        self.pending = if submitted.is_some() {
            Pending::Configure
        } else {
            Pending::Request
        };
        self.message = if submitted.is_some() {
            "正在校验并应用配置，处理中已锁定草稿与重复操作…".into()
        } else {
            "处理中；等待回执前已禁用重复请求…".into()
        };
        cx.notify();
        let port = self.model.read(cx).port;
        let resubscribe = matches!(action, Action::Connect | Action::Capture { .. });
        let task = tokio::spawn(execute(port, action));
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.pending = Pending::None;
                match result {
                    Ok(snapshot) => {
                        if let Some(config) = submitted.as_deref() {
                            panel.applied_config = Some(config.to_owned());
                            panel.config_issue = None;
                        }
                        panel.message = snapshot.summary.clone();
                        panel.model.update(cx, |model, cx| {
                            model.install_snapshot(snapshot, cx);
                            if resubscribe {
                                model.subscribe(cx);
                            }
                            cx.notify();
                        });
                    }
                    Err(e) if submitted.is_some() => {
                        panel.message =
                            "配置应用未确认；草稿已保留，当前已应用基线未改动。请按错误定位核对后再决定是否重试。"
                                .into();
                        panel.show_config_error(&e, window, cx);
                    }
                    Err(e) => panel.message = format!("操作未确认，请先刷新核对。{e}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn events(&mut self, target: Option<u32>, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        if let Some(reason) = self.model.read(cx).access.restriction() {
            self.message = reason;
            cx.notify();
            return;
        }
        if target.is_some() && self.model.read(cx).recording_uses_channel(cx) {
            self.message = "请先停止包含本通道的录制，再切换 DAQ 事件。".into();
            cx.notify();
            return;
        }
        let change = target.map(|id| (self.directory.clone(), self.list, id));
        let port = self.model.read(cx).port;
        self.pending = Pending::Events;
        self.message = "核对 ECU 事件…".into();
        cx.notify();
        let job = tokio::spawn(EventDirectory::fetch(port, change));
        cx.spawn(async move |this, cx| {
            let result = job.await.map_err(|e| e.to_string()).and_then(|v| v);
            let _ = this.update(cx, |panel, cx| {
                panel.pending = Pending::None;
                match result {
                    Ok(dir) => {
                        panel.list = panel.list.min(dir.lists.len().saturating_sub(1));
                        panel.message = if dir.lists.is_empty() {
                            "尚无活动列表，请先配置选量".into()
                        } else {
                            format!("{} 个可用事件，点击名称切换当前列表", dir.options.len())
                        };
                        panel.directory = dir;
                    }
                    Err(e) => {
                        panel.message = e;
                        panel.directory = Default::default();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn event_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy();
        let mut row = h_flex().id("event-list").gap_2().overflow_x_scroll().child(
            Button::new("query-events")
                .label("查询 ECU 事件")
                .disabled(busy)
                .on_click(cx.listener(|this, _, _, cx| this.events(None, cx))),
        );
        let current = self.directory.lists.get(self.list).copied();
        let count = self.directory.lists.len();
        if count > 0 {
            row = row.child(
                Button::new("next-daq")
                    .label(format!("列表 {}/{} ▸", self.list + 1, count))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.busy() {
                            return;
                        }
                        let count = this.directory.lists.len();
                        if count > 0 {
                            this.list = (this.list + 1) % count;
                            cx.notify();
                        }
                    })),
            );
        }
        for (id, name, _) in &self.directory.options {
            let id = *id;
            let mark = if current == Some(id) { "✓ " } else { "" };
            let label = format!("{mark}{name} ({id})");
            if current.is_some() {
                row = row.child(
                    Button::new(("daq-event", id as usize))
                        .label(label)
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| this.events(Some(id), cx))),
                );
            } else {
                row = row.child(label);
            }
        }
        row.into_any_element()
    }

    fn capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let event = self.event.read(cx).value().trim().parse::<u16>();
        let divider = self.divider.read(cx).value().trim().parse::<u8>();
        let ids = self
            .signals
            .read(cx)
            .value()
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let event = match event {
            Ok(event) => event,
            Err(_) => {
                self.message = "字段“事件”无效：请输入 0–65535 的整数；未发送请求".into();
                cx.notify();
                return;
            }
        };
        let divider = match divider {
            Ok(0) | Err(_) => {
                self.message = "字段“预分频”无效：请输入 1–255 的整数；未发送请求".into();
                cx.notify();
                return;
            }
            Ok(divider) => divider,
        };
        if ids.is_empty() {
            self.message = "字段“工程观测量”为空：请至少填写一个 ID；未发送请求".into();
            cx.notify();
            return;
        }
        self.send(
            Action::Capture {
                event,
                divider,
                ids,
            },
            window,
            cx,
        );
    }
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy();
        let draft = self.draft_text(cx);
        let dirty = self.is_dirty(cx);
        let draft_state = if self.applied_config.is_none() && draft.trim().is_empty() {
            "尚无已应用配置"
        } else if dirty {
            "有未应用修改"
        } else {
            "与已应用配置一致"
        };
        let dependency_keys = top_level_dependency_keys(&draft);
        let declared = if dependency_keys.is_empty() {
            "草稿尚未声明 a2l / dbc / elf".to_owned()
        } else {
            format!("草稿已声明 {}", dependency_keys.join(" / "))
        };
        let base = self.folder.read(cx).value().trim().to_string();
        let dependency_hint = if base.is_empty() {
            format!(
                "{declared}；相对路径以“工程目录”为基准（请先填写），绝对路径也会读取并内嵌，包内统一改写为 dependencies/ 相对路径；导入后重定向到导入目录。"
            )
        } else {
            format!(
                "{declared}；相对路径以 {base} 为基准，绝对路径也会读取并内嵌，包内统一改写为 dependencies/ 相对路径；导入后重定向到导入目录。"
            )
        };
        let issue = self.config_issue.clone();
        let mut actions = h_flex().gap_2();
        for (label, action) in [
            ("刷新", Action::Inspect),
            ("重载工程", Action::Load),
            ("连接 ECU", Action::Connect),
            ("断开连接", Action::Disconnect),
        ] {
            actions = actions.child(Button::new(label).label(label).disabled(busy).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.send(action.clone(), window, cx);
                }),
            ));
        }
        actions = actions.child(
            Button::new("resubscribe")
                .label("重新订阅")
                .disabled(busy)
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.model.read(cx).recording_uses_channel(cx) {
                        this.message = "请先停止包含本通道的录制。".into();
                    } else {
                        this.model.update(cx, |model, cx| model.subscribe(cx));
                        this.message = "已重新发起本通道的订阅，请核对接收状态。".into();
                    }
                    cx.notify();
                })),
        );
        let mut ids: Vec<_> = self.model.read(cx).catalog_ids.iter().collect();
        ids.sort_unstable();
        let sample = ids
            .into_iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join("   ");
        let mut config_section = v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child("连接配置草稿")
                    .child(div().flex_1().child(draft_state))
                    .child(if dirty {
                        "修改仅在本窗口中，点击“应用配置”才会发送"
                    } else {
                        "未修改"
                    }),
            )
            .child(
                div().flex_1().child(
                    Textarea::new(&self.document)
                        .aria_label("完整连接配置草稿")
                        .h(px(150.))
                        .disabled(busy),
                ),
            )
            .child(dependency_hint);
        if let Some(issue) = issue {
            config_section = config_section.child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(format!(
                        "错误定位 · {} · {}",
                        issue_location(&issue),
                        issue.detail
                    )))
                    .child(
                        Button::new("locate-config-error")
                            .label("定位错误行")
                            .disabled(busy || issue.line.is_none())
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(issue) = this.config_issue.clone() {
                                    this.focus_issue(&issue, window, cx);
                                }
                            })),
                    ),
            );
        }
        config_section = config_section.child(
            h_flex()
                .gap_2()
                .child(div().flex_1().child(
                    "取消会丢弃草稿并恢复为上次已应用配置；应用请求处理中会锁定输入和重复操作。",
                ))
                .child(
                    Button::new("cancel-config")
                        .label("取消")
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_config(window, cx);
                        })),
                )
                .child(
                    Button::new("apply-config")
                        .label("应用配置")
                        .disabled(busy || !dirty)
                        .loading(self.pending == Pending::Configure)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.apply_config(window, cx);
                        })),
                ),
        );

        v_flex().px_4().py_2().gap_2().text_sm()
            .when(!matches!(self.model.read(cx).channel, channels::Channel::Secondary(_)), |column| column.child(self.project_controls(cx)))
            .child(actions)
            .child(div().child(self.message.clone()))
            .child(config_section)
            .child("首行写 schema_version = 2；连接来源 channel / replay / xcp_udp / socketcand 只能选一个。断开后可应用配置。")
            .child(self.event_controls(cx))
            .child(h_flex().gap_2()
                .child("事件").child(Input::new(&self.event).w(px(86.)).disabled(busy))
                .child("预分频").child(Input::new(&self.divider).w(px(72.)).disabled(busy))
                .child(div().flex_1().child(Input::new(&self.signals).disabled(busy)))
                .child(
                    Button::new("replace-list")
                        .label("替换全部 DAQ 列表")
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| this.capture(window, cx))),
                ))
            .child(div().child(format!("工程 ID 示例   {sample}")))
    }
}

fn issue_location(issue: &ConfigIssue) -> String {
    let mut parts = Vec::new();
    if let Some(field) = &issue.field {
        parts.push(format!("字段 {field}"));
    }
    if let Some(line) = issue.line {
        let column = issue.column.unwrap_or_default();
        parts.push(format!("第 {} 行第 {} 列", line + 1, column + 1));
    }
    if parts.is_empty() {
        "未识别到字段或行号".to_owned()
    } else {
        parts.join(" · ")
    }
}

fn top_level_dependency_keys(config: &str) -> Vec<&'static str> {
    let mut keys = Vec::new();
    for line in config.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            break;
        }
        if trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        let Some((key, _)) = trimmed.split_once('=') else {
            continue;
        };
        let key = match key.trim() {
            "a2l" => "a2l",
            "dbc" => "dbc",
            "elf" => "elf",
            _ => continue,
        };
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

const CONFIG_FIELDS: [&str; 34] = [
    "reconnect_delay_ms",
    "reconnect_attempts",
    "socketcand_channel",
    "address_extension",
    "xcp_udp_headered",
    "schema_version",
    "daq_timestamp",
    "timeout_ms",
    "source_id",
    "socketcand",
    "daq_event",
    "frame_len",
    "extended",
    "mux_value",
    "start_bit",
    "dto_header",
    "xcp_udp",
    "channel",
    "replay",
    "adapter",
    "endian",
    "signed",
    "offset",
    "can_id",
    "scale",
    "width",
    "mux_id",
    "fields",
    "tx_id",
    "rx_id",
    "a2l",
    "dbc",
    "elf",
    "id",
];

fn locate_config_issue(config: &str, error: &str) -> ConfigIssue {
    let lines: Vec<&str> = config.lines().collect();
    let field = error_field(error);
    let mut line = error_line(error);
    let mut column = error_column(error);
    if line.is_none()
        && let Some(field) = field.as_deref()
    {
        line = find_field_line(&lines, field);
        if let Some(line) = line {
            column = lines.get(line).and_then(|text| field_column(text, field));
        }
    }
    if line.is_none() && error.contains("schema_version") {
        line = find_field_line(&lines, "schema_version").or(Some(0));
    }
    if let Some(found) = line {
        let found = found.min(lines.len().saturating_sub(1));
        line = Some(found);
        column = column.or_else(|| {
            lines
                .get(found)
                .map(|text| text.len() - text.trim_start().len())
        });
    }
    let field = field.or_else(|| {
        line.and_then(|line| lines.get(line))
            .and_then(|text| line_field(text))
            .map(str::to_owned)
    });
    ConfigIssue {
        field,
        line,
        column,
        detail: error.to_owned(),
    }
}

fn error_line(error: &str) -> Option<usize> {
    let mut rest = error;
    while let Some(start) = rest.find("第 ") {
        let after = &rest[start + "第 ".len()..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() && after[digits.len()..].starts_with(" 行") {
            return digits
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .map(|n| n - 1);
        }
        rest = after;
    }
    number_after(error, "line ")
        .or_else(|| number_after(error, "Line "))
        .and_then(|line| line.checked_sub(1))
}

fn error_column(error: &str) -> Option<usize> {
    number_after(error, "column ")
        .or_else(|| number_after(error, "Column "))
        .and_then(|column| column.checked_sub(1))
}

fn number_after(text: &str, marker: &str) -> Option<usize> {
    let start = text.find(marker)? + marker.len();
    let digits: String = text[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    text.split_once(marker).map(|(_, rest)| rest)
}

fn leading_field(text: &str) -> Option<String> {
    let field: String = text
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '[' | ']'))
        .collect();
    (!field.is_empty()).then_some(field)
}

fn error_field(error: &str) -> Option<String> {
    if error.contains("配置缺少 schema_version") || error.contains("配置版本") {
        return Some("schema_version".into());
    }
    if let Some(rest) = after(error, "配置项 ")
        && let Some(field) = leading_field(rest)
    {
        return Some(field);
    }
    if let Some(rest) = after(error, "不认识的键 ")
        && let Some(field) = leading_field(rest)
    {
        return Some(field);
    }
    if let Some(rest) = after(error, "配置同时指定了多个连接来源（")
        && let Some(fields) = rest.split('）').next()
        && let Some(field) = fields
            .split('/')
            .map(str::trim)
            .find(|item| CONFIG_FIELDS.iter().any(|field| field == item))
    {
        return Some(field.to_owned());
    }
    if let Some(rest) = after(error, "适配配置无效：")
        && let Some(field) = leading_field(rest)
        && field.contains('.')
    {
        return Some(field);
    }
    if let Some(rest) = after(error, "字段 ")
        && let Some(field) = leading_field(rest)
    {
        return Some(field);
    }
    if let Some(rest) = after(error, "工程配置 ")
        && let Some(field) = leading_field(rest)
        && matches!(field.as_str(), "a2l" | "dbc" | "elf")
    {
        return Some(field);
    }
    CONFIG_FIELDS
        .iter()
        .find(|field| contains_field(error, field))
        .map(|field| (*field).to_owned())
}

fn contains_field(text: &str, field: &str) -> bool {
    text.match_indices(field).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + field.len()..].chars().next();
        !before.is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.'))
            && !after.is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.'))
    })
}

fn find_field_line(lines: &[&str], field: &str) -> Option<usize> {
    if field.starts_with('[') {
        return lines
            .iter()
            .position(|line| line.trim_start().starts_with(field));
    }
    let leaf = field
        .rsplit('.')
        .next()
        .unwrap_or(field)
        .split('[')
        .next()
        .unwrap_or(field);
    lines.iter().position(|line| {
        line_field(line)
            .is_some_and(|key| key == leaf || key == field || key.ends_with(&format!(".{leaf}")))
    })
}

fn line_field(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') || trimmed.starts_with('[') {
        return None;
    }
    let (key, _) = trimmed.split_once('=')?;
    Some(key.trim())
}

fn field_column(line: &str, field: &str) -> Option<usize> {
    let leaf = field.rsplit('.').next().unwrap_or(field);
    line.find(leaf)
}
