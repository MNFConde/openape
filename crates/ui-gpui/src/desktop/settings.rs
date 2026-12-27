use super::*;
use gpui::component::{
    WindowExt,
    button::Button,
    input::{Input, InputState, Textarea, TextareaState},
};
use openape_desktop_source::settings::{Action, EventDirectory, execute};

pub(super) struct Settings {
    model: Entity<WorkspaceModel>,
    document: Entity<TextareaState>,
    package: Entity<InputState>,
    folder: Entity<InputState>,
    page_name: Entity<InputState>,
    directory: EventDirectory,
    list: usize,
    event: Entity<InputState>,
    divider: Entity<InputState>,
    signals: Entity<InputState>,
    message: String,
    busy: bool,
}

impl Settings {
    pub fn new(
        model: Entity<WorkspaceModel>,
        config: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self {
            model,
            document: cx.new(|cx| TextareaState::new(window, cx).default_value(config)),
            package: cx
                .new(|cx| InputState::new(window, cx).placeholder("便携包完整路径（.openape）")),
            folder: cx.new(|cx| InputState::new(window, cx).placeholder("工程目录，导入时须为空")),
            page_name: cx.new(|cx| InputState::new(window, cx).placeholder("当前工况的新名称")),
            directory: Default::default(),
            list: 0,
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

    pub fn show(panel: Entity<Self>, window: &mut Window, cx: &mut App) {
        if !window.has_active_dialog(cx) {
            window.open_dialog(cx, move |dialog, _, _| {
                dialog
                    .title("工程与连接")
                    .width(px(920.))
                    .overlay_closable(false)
                    .child(panel.clone())
            });
        }
    }

    fn transfer(&mut self, export: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let file = std::path::PathBuf::from(self.package.read(cx).value().trim());
        let dir = std::path::PathBuf::from(self.folder.read(cx).value().trim());
        if !file.is_absolute() || !dir.is_absolute() {
            self.message = "请输入便携包和工程目录的绝对路径".into();
            cx.notify();
            return;
        }
        let config = self.document.read(cx).value().to_string();
        let layout = openape_desktop_source::project::Layout::capture(&self.model.read(cx).data);
        self.busy = true;
        self.message = "正在校验工程与依赖…".into();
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
                Ok("已导入空目录，确认配置来源后可在新窗口打开".into())
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |panel, cx| {
                panel.busy = false;
                panel.message = result.unwrap_or_else(|e| format!("操作失败：{e}"));
                cx.notify();
            });
        })
        .detach();
    }

    fn project_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex().gap_2()
            .child("便携工程 · TOML 顶层 a2l、dbc、elf 相对工程目录解析。仅打开可信工程，打开时按配置连接。")
            .child(h_flex().gap_2()
                .child(div().flex_1().child(Input::new(&self.package)))
                .child(Button::new("pack").label("导出新包").on_click(cx.listener(|this,_,_,cx|this.transfer(true,cx))))
                .child(Button::new("unpack").label("导入空目录").on_click(cx.listener(|this,_,_,cx|this.transfer(false,cx)))))
            .child(h_flex().gap_2()
                .child(div().flex_1().child(Input::new(&self.folder)))
                .child(Button::new("open-dir").label("新窗口打开工程").on_click(cx.listener(|this,_,_,cx|{
                    if this.busy{return;}
                    let dir=std::path::PathBuf::from(this.folder.read(cx).value().trim());
                    if !dir.is_absolute() || !dir.join("project.toml").is_file(){
                        this.message="请选择含 project.toml 的工程目录".into();
                    }else{
                        this.message=match std::env::current_exe().and_then(|exe|std::process::Command::new(exe).arg("--workbench-project").arg(dir).spawn()){
                            Ok(_)=>"已请求新窗口打开工程，当前会话保持不变".into(),
                            Err(e)=>format!("无法打开工程：{e}")
                        };
                    }
                    cx.notify();
                }))))
            .child(h_flex().gap_2().child(div().flex_1().child(Input::new(&self.page_name)))
                .child(Button::new("rename").label("重命名当前工况").on_click(cx.listener(|this,_,_,cx|{
                    let name=this.page_name.read(cx).value().to_string();
                    let changed=this.model.update(cx,|model,cx|{let ok=model.data.rename_page(&name);cx.notify();ok});
                    this.message=if changed{"已更改工况名"}else{"请使用非空且不重复的名称"}.into();
                    cx.notify();
                })))
                .children([("向前移动",-1isize),("向后移动",1)].into_iter().map(|(label,offset)|Button::new(label).label(label).on_click(cx.listener(move|this,_,_,cx|{
                    this.model.update(cx,|model,cx|{if let Some(to)=model.data.active_page().checked_add_signed(offset){model.data.move_page(to);cx.notify();}});
                })))))
            .into_any_element()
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
        if !matches!(action, Action::Inspect) {
            self.directory = EventDirectory::default();
            self.list = 0;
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

    fn events(&mut self, target: Option<u32>, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if let Some(reason) = self.model.read(cx).access.restriction() {
            self.message = reason;
            cx.notify();
            return;
        }
        let change = target.map(|id| (self.directory.clone(), self.list, id));
        let port = self.model.read(cx).port;
        self.busy = true;
        self.message = "核对 ECU 事件…".into();
        cx.notify();
        let job = tokio::spawn(EventDirectory::fetch(port, change));
        cx.spawn(async move |this, cx| {
            let result = job.await.map_err(|e| e.to_string()).and_then(|v| v);
            let _ = this.update(cx, |panel, cx| {
                panel.busy = false;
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
        let mut row = h_flex().id("event-list").gap_2().overflow_x_scroll().child(
            Button::new("query-events")
                .label("查询 ECU 事件")
                .on_click(cx.listener(|this, _, _, cx| this.events(None, cx))),
        );
        let current = self.directory.lists.get(self.list).copied();
        let count = self.directory.lists.len();
        if count > 0 {
            row = row.child(
                Button::new("next-daq")
                    .label(format!("列表 {}/{} ▸", self.list + 1, count))
                    .on_click(cx.listener(|this, _, _, cx| {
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
                        .on_click(cx.listener(move |this, _, _, cx| this.events(Some(id), cx))),
                );
            } else {
                row = row.child(label);
            }
        }
        row.into_any_element()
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
            .child(self.project_controls(cx))
            .child(actions.child(div().flex_1().truncate().child(self.message.clone())))
            .child(h_flex().gap_2()
                .child("完整 TOML")
                .child(div().flex_1().child(Textarea::new(&self.document).aria_label("完整连接配置").h(px(74.))))
                .child(Button::new("replace-config").label("替换配置").on_click(cx.listener(|this,_,_,cx| {
                    let doc = this.document.read(cx).value().to_string();
                    this.send(Action::Configure(doc),cx);
                }))))
            .child("断开后可替换完整配置。首行 schema_version=1，按需填写 channel 或 xcp_udp、daq_event 和 address_extension。")
            .child(self.event_controls(cx))
            .child(h_flex().gap_2().child("事件").child(Input::new(&self.event).w(px(86.)))
                .child("预分频").child(Input::new(&self.divider).w(px(72.)))
                .child(div().flex_1().child(Input::new(&self.signals)))
                .child(Button::new("replace-list").label("替换全部 DAQ 列表").on_click(cx.listener(|this,_,_,cx| this.capture(cx)))))
            .child(div().truncate().child(format!("工程 ID 示例   {sample}")))
    }
}
