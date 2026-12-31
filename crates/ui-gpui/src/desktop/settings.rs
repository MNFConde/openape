mod location;
use super::*;
use gpui::component::{
    ActiveTheme as _, Disableable as _, WindowExt,
    button::{Button, ButtonVariants as _},
    input::{Input, InputState, Position, Textarea, TextareaState},
};
use location::locate_config_issue;
use openape_desktop_source::{
    descriptor::{DescriptorProbeInput, prepare_descriptor_probe_input},
    project::{
        BindingPreview, BindingReport, DEFAULT_LOGICAL_CHANNEL, DeviceRemap, ExportPreview,
        ExportPurpose, ImportedProject, Layout, LocalCatalog, LocalChannel, LocalObject,
        PreparedExport, import_project, import_project_remapped, prepare_export,
        preview_project_bindings,
    },
    settings::{Action, ControlRequest, EventDirectory, Snapshot as ProjectSnapshot, execute},
};
use openape_workbench::AccessScope;
use std::{path::PathBuf, sync::Arc};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    None,
    Request,
    Configure,
    Events,
    Preview,
    BindingPreview,
    DescriptorProbe,
    Export,
    Import,
}

fn action_scope(action: &Action) -> AccessScope {
    match action {
        Action::Inspect => AccessScope::Local,
        Action::Load
        | Action::Connect
        | Action::Disconnect
        | Action::Configure(_)
        | Action::Capture { .. } => AccessScope::Device,
    }
}

#[derive(Clone)]
struct ConfigIssue {
    field: Option<String>,
    line: Option<usize>,
    column: Option<usize>,
    detail: String,
}

struct ExportPreviewState {
    prepared: PreparedExport,
    config: String,
    layout: Layout,
    base_dir: PathBuf,
    destination: PathBuf,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct BindingApprovalSnapshot {
    pub(super) package: PathBuf,
    pub(super) remap: DeviceRemap,
    pub(super) local: LocalCatalog,
    pub(super) preview: BindingPreview,
}

#[derive(Clone)]
pub(super) struct DescriptorApprovalSnapshot {
    pub(super) config: String,
    pub(super) base_dir: PathBuf,
    pub(super) input: Arc<DescriptorProbeInput>,
}

#[derive(PartialEq, Eq)]
pub(super) struct ApprovedControl {
    revision: u64,
    port: u16,
    action: ControlRequest,
    directory: EventDirectory,
    applied: Option<String>,
}
impl ApprovedControl {
    pub(super) fn draft(&self) -> Option<&str> {
        if let ControlRequest::Action(Action::Configure(text)) = &self.action {
            Some(text)
        } else {
            None
        }
    }
}

pub(super) struct Settings {
    revision: u64,
    model: Entity<WorkspaceModel>,
    document: Entity<TextareaState>,
    applied_config: Option<String>,
    config_issue: Option<ConfigIssue>,
    _draft_observer: Subscription,
    _package_observer: Subscription,
    _folder_observer: Subscription,
    _remap_channels_observer: Subscription,
    _remap_objects_observer: Subscription,
    package: Entity<InputState>,
    folder: Entity<InputState>,
    import_folder: Entity<InputState>,
    remap_channels: Entity<InputState>,
    remap_objects: Entity<InputState>,
    binding_preview: Option<BindingApprovalSnapshot>,
    descriptor_probe: Option<DescriptorApprovalSnapshot>,
    binding_report: Option<BindingReport>,
    page_name: Entity<InputState>,
    directory: EventDirectory,
    list: usize,
    event: Entity<InputState>,
    divider: Entity<InputState>,
    signals: Entity<InputState>,
    message: String,
    pending: Pending,
    export_purpose: ExportPurpose,
    export_preview: Option<ExportPreviewState>,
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
        let package =
            cx.new(|cx| InputState::new(window, cx).placeholder("便携包完整路径（.openape）"));
        let folder = cx
            .new(|cx| InputState::new(window, cx).placeholder("工程目录绝对路径（依赖解析基准）"));
        let package_observer = cx.observe(&package, |_, _, cx| cx.notify());
        let folder_observer = cx.observe(&folder, |_, _, cx| cx.notify());
        let remap_channels = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("通道映射，源=本地；多项用 ; 分隔，例如 A=local-a; B=local-b")
        });
        let remap_objects = cx.new(|cx| {
            InputState::new(window, cx).placeholder(
                "对象映射，源/对象=本地/对象；多项用 ; 分隔，例如 A/xcp:rpm=B/xcp:local_rpm",
            )
        });
        let remap_channels_observer = cx.observe(&remap_channels, |_, _, cx| cx.notify());
        let remap_objects_observer = cx.observe(&remap_objects, |_, _, cx| cx.notify());
        let applied_config = (!config.trim().is_empty()).then_some(config);
        let mut panel = Self {
            revision: 0,
            model,
            document,
            applied_config,
            config_issue: None,
            _draft_observer: draft_observer,
            _package_observer: package_observer,
            _folder_observer: folder_observer,
            _remap_channels_observer: remap_channels_observer,
            _remap_objects_observer: remap_objects_observer,
            package,
            folder,
            import_folder: cx.new(|cx| {
                InputState::new(window, cx).placeholder("不存在或为空的导入目标绝对路径")
            }),
            remap_channels,
            remap_objects,
            binding_preview: None,
            descriptor_probe: None,
            binding_report: None,
            page_name: cx.new(|cx| InputState::new(window, cx).placeholder("当前工况的新名称")),
            directory: Default::default(),
            list: 0,
            event: cx.new(|cx| InputState::new(window, cx).default_value("0")),
            divider: cx.new(|cx| InputState::new(window, cx).default_value("1")),
            signals: cx
                .new(|cx| InputState::new(window, cx).placeholder("工程观测量 ID，空格分隔")),
            message: String::new(),
            pending: Pending::None,
            export_purpose: ExportPurpose::SignalProfile,
            export_preview: None,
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
        self.export_preview = None;
        self.descriptor_probe = None;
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

    fn export_paths(&self, cx: &App) -> (PathBuf, PathBuf) {
        let destination = PathBuf::from(self.package.read(cx).value().trim());
        let base_dir = PathBuf::from(self.folder.read(cx).value().trim());
        (destination, base_dir)
    }

    fn export_targets(&self, cx: &App) -> Result<(PathBuf, PathBuf), String> {
        let (destination, base_dir) = self.export_paths(cx);
        if !destination.is_absolute() {
            return Err("导出需要便携包的绝对路径".into());
        }
        if self.export_purpose == ExportPurpose::FullMigration && !base_dir.is_absolute() {
            return Err("完整迁移需要工程目录的绝对路径，用于解析 a2l、dbc、elf 相对引用".into());
        }
        if destination.exists() {
            return Err("导出目标已存在，请指定新文件名".into());
        }
        Ok((destination, base_dir))
    }

    pub(super) fn prepared_snapshot(
        &self,
        cx: &App,
    ) -> Option<(&PreparedExport, &std::path::Path)> {
        if self.busy() || !self.export_preview_is_current(cx) {
            return None;
        }
        let state = self.export_preview.as_ref()?;
        (!state.destination.exists()).then_some((&state.prepared, &state.destination))
    }

    fn binding_preview_is_current(&self, cx: &App) -> bool {
        if self.busy() {
            return false;
        }
        let Some(state) = self.binding_preview.as_ref() else {
            return false;
        };
        let package = PathBuf::from(self.package.read(cx).value().trim());
        if package != state.package {
            return false;
        }
        let remap = match DeviceRemap::parse(
            &self.remap_channels.read(cx).value(),
            &self.remap_objects.read(cx).value(),
        ) {
            Ok(remap) => remap,
            Err(_) => return false,
        };
        remap == state.remap && self.local_catalog(cx) == state.local
    }

    pub(super) fn binding_preview_snapshot(&self, cx: &App) -> Option<BindingApprovalSnapshot> {
        self.binding_preview_is_current(cx)
            .then(|| self.binding_preview.clone())
            .flatten()
    }

    fn descriptor_probe_is_current(&self, cx: &App) -> bool {
        if self.busy() {
            return false;
        }
        let Some(state) = self.descriptor_probe.as_ref() else {
            return false;
        };
        let base_dir = PathBuf::from(self.folder.read(cx).value().trim());
        state.config == self.draft_text(cx) && state.base_dir == base_dir
    }

    pub(super) fn descriptor_probe_snapshot(&self, cx: &App) -> Option<DescriptorApprovalSnapshot> {
        self.descriptor_probe_is_current(cx)
            .then(|| self.descriptor_probe.clone())
            .flatten()
    }

    fn prepare_descriptor_probe(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let base_dir = PathBuf::from(self.folder.read(cx).value().trim());
        if !base_dir.is_absolute() {
            self.descriptor_probe = None;
            self.message = "描述文件探测快照需要已选的工程目录绝对路径".into();
            cx.notify();
            return;
        }
        let config = self.draft_text(cx);
        let input_config = config.clone();
        let input_base_dir = base_dir.clone();
        self.pending = Pending::DescriptorProbe;
        self.descriptor_probe = None;
        self.message = "正在读取当前工程配置引用的描述文件并冻结内存快照；不写磁盘…".into();
        cx.notify();
        let task = tokio::task::spawn_blocking(move || {
            prepare_descriptor_probe_input(&input_config, &input_base_dir)
        });
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = this.update(cx, |panel, cx| {
                panel.pending = Pending::None;
                match result {
                    Ok(input) => {
                        panel.message = format!(
                            "已冻结 {} 份已选描述文件的内存快照；仅供人工确认后只读探测，不暴露路径。",
                            input.files().len()
                        );
                        panel.descriptor_probe = Some(DescriptorApprovalSnapshot {
                            config,
                            base_dir,
                            input: Arc::new(input),
                        });
                    }
                    Err(error) => {
                        panel.descriptor_probe = None;
                        panel.message = format!("描述文件快照生成失败：{error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn preview_bindings(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let package = PathBuf::from(self.package.read(cx).value().trim());
        if !package.is_absolute() {
            self.binding_preview = None;
            self.message = "绑定预览需要便携包的绝对路径".into();
            cx.notify();
            return;
        }
        let remap = match DeviceRemap::parse(
            &self.remap_channels.read(cx).value(),
            &self.remap_objects.read(cx).value(),
        ) {
            Ok(remap) => remap,
            Err(error) => {
                self.binding_preview = None;
                self.message = format!("重映射输入无效，未生成绑定预览：{error}");
                cx.notify();
                return;
            }
        };
        let local = self.local_catalog(cx);
        let package_for_task = package.clone();
        let remap_for_task = remap.clone();
        let local_for_task = local.clone();
        self.pending = Pending::BindingPreview;
        self.binding_preview = None;
        self.message =
            "正在按当前包、显式映射和本机定义生成只读绑定预览；不导入、不写盘或设备…".into();
        cx.notify();
        let task = tokio::task::spawn_blocking(move || {
            preview_project_bindings(&package_for_task, &local_for_task, &remap_for_task)
        });
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = this.update(cx, |panel, cx| {
                panel.pending = Pending::None;
                match result {
                    Ok(preview) => {
                        let summary = preview.report.summary();
                        panel.message = format!(
                            "已生成只读绑定预览：已绑定 {} · 缺失 {} · 歧义 {} · 不兼容 {}；尚未导入或写设备，MCP 须经人工再次确认。",
                            summary.bound,
                            summary.missing,
                            summary.ambiguous,
                            summary.incompatible,
                        );
                        panel.binding_preview = Some(BindingApprovalSnapshot {
                            package,
                            remap,
                            local,
                            preview,
                        });
                    }
                    Err(error) => {
                        panel.binding_preview = None;
                        panel.message = format!("绑定预览失败，尚未导入、写盘或写设备：{error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export_preview_is_current(&self, cx: &App) -> bool {
        let Some(state) = self.export_preview.as_ref() else {
            return false;
        };
        let (destination, base_dir) = self.export_paths(cx);
        state.prepared.preview.purpose == self.export_purpose
            && state.destination == destination
            && state.base_dir == base_dir
            && state.config == self.draft_text(cx)
            && state.layout == Layout::capture(&self.model.read(cx).data)
    }

    fn select_export_purpose(&mut self, purpose: ExportPurpose, cx: &mut Context<Self>) {
        if self.busy() || self.export_purpose == purpose {
            return;
        }
        self.export_purpose = purpose;
        self.export_preview = None;
        self.message = format!(
            "导出用途已切换为“{}”；请重新生成导出前清单预览，尚未写入磁盘。",
            purpose.label()
        );
        cx.notify();
    }

    fn preview_export(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (destination, base_dir) = match self.export_targets(cx) {
            Ok(targets) => targets,
            Err(message) => {
                self.export_preview = None;
                self.message = message;
                cx.notify();
                return;
            }
        };
        let config = self.draft_text(cx);
        let layout = Layout::capture(&self.model.read(cx).data);
        let purpose = self.export_purpose;
        let preview_config = config.clone();
        let preview_layout = layout.clone();
        let preview_base_dir = base_dir.clone();
        let preview_destination = destination.clone();
        self.pending = Pending::Preview;
        self.message = format!(
            "正在校验并生成“{}”导出前清单预览；此阶段不写磁盘…",
            purpose.label()
        );
        cx.notify();
        let task = tokio::task::spawn_blocking(move || {
            prepare_export(&config, &layout, &base_dir, purpose)
        });
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = this.update(cx, |panel, cx| {
                panel.pending = Pending::None;
                match result {
                    Ok(prepared) => {
                        panel.message = format!(
                            "已生成“{}”导出预览：用途格式 v{}，容器 v{}，{} 个包内文件；尚未写磁盘。核对清单后再确认导出。",
                            purpose.label(),
                            prepared.preview.format_version,
                            prepared.preview.package_version,
                            prepared.preview.files.len(),
                        );
                        panel.export_preview = Some(ExportPreviewState {
                            prepared,
                            config: preview_config,
                            layout: preview_layout,
                            base_dir: preview_base_dir,
                            destination: preview_destination,
                        });
                    }
                    Err(error) => {
                        panel.export_preview = None;
                        panel.message = format!(
                            "导出预览失败，尚未写磁盘，当前工程与配置保持不变：{error}"
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_export(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        if self.export_preview.is_none() {
            self.message = "请先生成并核对导出前清单预览。".into();
            cx.notify();
            return;
        }
        if !self.export_preview_is_current(cx) {
            self.export_preview = None;
            self.message =
                "导出预览已过期：用途、路径、配置草稿或工况布局已变化，请重新生成预览后再导出。"
                    .into();
            cx.notify();
            return;
        }
        let (destination, prepared) = {
            let Some(state) = self.export_preview.as_ref() else {
                return;
            };
            (state.destination.clone(), state.prepared.clone())
        };
        if destination.exists() {
            self.message =
                "导出目标已存在，请更换便携包路径并重新生成预览；原文件未被改动。".into();
            cx.notify();
            return;
        }
        let purpose = prepared.preview.purpose;
        self.pending = Pending::Export;
        self.message = format!("正在按预览写入“{}”便携包…", purpose.label());
        cx.notify();
        let file = destination.clone();
        let task = tokio::task::spawn_blocking(move || -> Result<ExportPreview, String> {
            if file.exists() {
                return Err("导出目标已存在，请指定新文件名".into());
            }
            prepared.export(&file)?;
            Ok(prepared.preview)
        });
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = this.update(cx, |panel, cx| {
                panel.pending = Pending::None;
                match result {
                    Ok(preview) => {
                        panel.export_preview = None;
                        panel.message = format!(
                            "已按预览导出“{}” v{}：{} 个文件，目标 {}；当前工程与配置保持不变。",
                            preview.purpose.label(),
                            preview.format_version,
                            preview.files.len(),
                            destination.display(),
                        );
                    }
                    Err(error) => {
                        panel.message = format!(
                            "导出失败，未发布新包；当前工程、已应用配置与已有文件均保持不变：{error}"
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn assist_import_paths(&self, cx: &App) -> Option<(PathBuf, PathBuf)> {
        let file = PathBuf::from(self.package.read(cx).value().trim());
        let target = PathBuf::from(self.import_folder.read(cx).value().trim());
        let project = PathBuf::from(self.folder.read(cx).value().trim());
        (!self.busy()
            && file.is_absolute()
            && target.is_absolute()
            && target != project
            && self.remap_channels.read(cx).value().trim().is_empty()
            && self.remap_objects.read(cx).value().trim().is_empty())
        .then_some((file, target))
    }

    fn import_package(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let file = PathBuf::from(self.package.read(cx).value().trim());
        let project_dir = PathBuf::from(self.folder.read(cx).value().trim());
        let dir = PathBuf::from(self.import_folder.read(cx).value().trim());
        if !file.is_absolute() || !dir.is_absolute() {
            self.message = "导入需要便携包和导入目标的绝对路径".into();
            cx.notify();
            return;
        }
        if project_dir.is_absolute() && project_dir == dir {
            self.message = "导入目标不能与工程目录相同；请选择新的空目录".into();
            cx.notify();
            return;
        }
        let remap = match DeviceRemap::parse(
            &self.remap_channels.read(cx).value(),
            &self.remap_objects.read(cx).value(),
        ) {
            Ok(remap) => remap,
            Err(error) => {
                self.message = format!("重映射输入无效，尚未导入：{error}");
                cx.notify();
                return;
            }
        };
        let local = self.local_catalog(cx);
        self.pending = Pending::Import;
        self.binding_report = None;
        self.message = if remap.is_empty() {
            "正在完整校验便携包与空目录条件…".into()
        } else {
            "正在校验显式设备重映射、便携包与空目录条件；通过后才写入…".into()
        };
        cx.notify();
        let local_for_task = local.clone();
        let task = tokio::task::spawn_blocking(
            move || -> Result<(ImportedProject, Result<BindingReport, String>), String> {
                let imported = if remap.is_empty() {
                    import_project(&file, &dir)?
                } else {
                    import_project_remapped(&file, &dir, &local_for_task, &remap)?
                };
                let report = imported.binding_report(&local_for_task);
                Ok((imported, report))
            },
        );
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = this.update(cx, |panel, cx| {
                panel.pending = Pending::None;
                panel.message = match result {
                    Ok((imported, report)) => {
                        let detail = match imported.signal.as_ref() {
                            Some(signal) => format!(
                                "{} v{}（{} 页、{} 项白名单对象）",
                                imported.purpose.label(),
                                imported.format_version,
                                signal.pages.len(),
                                signal.items.len(),
                            ),
                            None => format!(
                                "{} v{}",
                                imported.purpose.label(),
                                imported.format_version
                            ),
                        };
                        let binding = match report {
                            Ok(report) => {
                                let summary = report.summary();
                                panel.binding_report = Some(report);
                                format!(
                                    "本地绑定：已绑定 {} · 缺失 {} · 歧义 {} · 不兼容 {}",
                                    summary.bound,
                                    summary.missing,
                                    summary.ambiguous,
                                    summary.incompatible
                                )
                            }
                            Err(error) => {
                                panel.binding_report = None;
                                format!("本地绑定报告生成失败：{error}")
                            }
                        };
                        format!(
                            "已导入{detail}到空目录；{binding}；当前会话、工程与配置草稿均未替换，确认来源后可在新窗口打开"
                        )
                    }
                    Err(error) => {
                        panel.binding_report = None;
                        format!("导入失败，目标工程与当前会话均未替换：{error}")
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn local_catalog(&self, cx: &App) -> LocalCatalog {
        let model = self.model.read(cx);
        match &model.channel {
            channels::Channel::Single => local_catalog_from_snapshots(&model.snapshot, None, true),
            channels::Channel::Primary => {
                let Some(secondary) = model.secondary.as_ref() else {
                    return local_catalog_from_snapshots(&model.snapshot, None, false);
                };
                let secondary = secondary.read(cx);
                local_catalog_from_snapshots(&model.snapshot, Some(&secondary.snapshot), false)
            }
            channels::Channel::Secondary(_) => LocalCatalog::default(),
        }
    }

    fn transfer(&mut self, export: bool, cx: &mut Context<Self>) {
        if export {
            self.preview_export(cx);
        } else {
            self.import_package(cx);
        }
    }

    fn export_purpose_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy();
        let muted = cx.theme().muted_foreground;
        let mut row = h_flex()
            .gap_2()
            .items_center()
            .child(div().w(px(96.)).child("导出用途"));
        for (purpose, id, label) in [
            (
                ExportPurpose::SignalProfile,
                "export-purpose-signal",
                "仅信号配置（默认）",
            ),
            (
                ExportPurpose::FullMigration,
                "export-purpose-migration",
                "完整迁移",
            ),
        ] {
            let mut button = Button::new(id).label(label).disabled(busy);
            button = if self.export_purpose == purpose {
                button.primary()
            } else {
                button.ghost()
            };
            row = row.child(button.on_click(cx.listener(move |this, _, _, cx| {
                this.select_export_purpose(purpose, cx);
            })));
        }
        let hint = match self.export_purpose {
            ExportPurpose::SignalProfile => {
                "共享给同事：仅白名单选量、CAN 信号、标定量引用、逻辑通道、事件及分页分组与顺序；排除个人布局、车辆连接参数、源文件、绝对路径、脚本、草稿和值。"
            }
            ExportPurpose::FullMigration => {
                "本人换机：保留车辆连接、XCP/CAN 配置、布局分页、标定量与内嵌 A2L/DBC/ELF 依赖；仍排除凭据、运行时租约、日志录制与在线工具链。"
            }
        };
        v_flex()
            .gap_1()
            .child(row)
            .child(div().text_xs().text_color(muted).child(hint))
            .into_any_element()
    }

    fn export_preview_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy();
        let muted = cx.theme().muted_foreground;
        let warning = cx.theme().warning;
        let border = cx.theme().border;
        let Some(state) = self.export_preview.as_ref() else {
            return div()
                .text_xs()
                .text_color(muted)
                .child("先点击“生成导出预览”，清单将展示包内文件、页与选量/共轴/标定、逻辑通道、事件、排除类别及实际移除字段；预览阶段不写磁盘，确认后才发布包。")
                .into_any_element();
        };
        let current = self.export_preview_is_current(cx);
        let target_taken = state.destination.exists();
        let status = if target_taken {
            div()
                .text_xs()
                .text_color(warning)
                .child("导出目标已存在；原文件不会被覆盖。请更换便携包路径并重新生成预览。")
                .into_any_element()
        } else if !current {
            div()
                .text_xs()
                .text_color(warning)
                .child(
                    "预览已过期：用途、路径、配置草稿或工况布局已变化。请重新生成导出前清单预览。",
                )
                .into_any_element()
        } else {
            div()
                .text_xs()
                .text_color(muted)
                .child("清单与当前用途、路径、配置草稿及工况布局一致；尚未写入磁盘。")
                .into_any_element()
        };
        let lines = export_preview_lines(&state.prepared.preview);
        v_flex()
            .gap_1()
            .border_1()
            .border_color(border)
            .rounded_md()
            .px_2()
            .py_2()
            .child(status)
            .child(
                v_flex()
                    .id("export-preview-manifest")
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .gap_1()
                    .children(lines.into_iter().map(|line| div().text_xs().child(line))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("将发布到：{}", state.destination.display())),
                    )
                    .child(
                        Button::new("confirm-export")
                            .label("确认导出")
                            .disabled(busy || !current || target_taken)
                            .loading(self.pending == Pending::Export)
                            .on_click(cx.listener(|this, _, _, cx| this.confirm_export(cx))),
                    ),
            )
            .into_any_element()
    }

    fn descriptor_probe_section(&self, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let warning = cx.theme().warning;
        let Some(state) = self.descriptor_probe.as_ref() else {
            return div()
                .text_xs()
                .text_color(muted)
                .child("先选择工程目录并在配置草稿中引用 ELF/A2L，再生成描述文件探测快照；快照只在内存中冻结字节，不写盘。MCP 不能提交路径，只能在人工确认后探测这份快照。")
                .into_any_element();
        };
        if !self.descriptor_probe_is_current(cx) {
            return div()
                .text_xs()
                .text_color(warning)
                .child("描述文件快照已过期：工程目录或配置草稿已变化。请重新生成后再授权共享。")
                .into_any_element();
        }
        let lines = state
            .input
            .files()
            .iter()
            .enumerate()
            .map(|(index, file)| {
                format!(
                    "源 {} · {} · {} 字节 · SHA-256 {}…",
                    index + 1,
                    file.kind().as_str(),
                    file.byte_len(),
                    file.sha256().chars().take(12).collect::<String>(),
                )
            })
            .collect::<Vec<_>>();
        v_flex()
            .gap_1()
            .border_1()
            .border_color(cx.theme().border)
            .rounded_md()
            .px_2()
            .py_2()
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("描述文件内存快照 · 不含来源路径；内容固定，MCP 审批后只读探测并返回计数与固定分类。"),
            )
            .child(
                v_flex()
                    .id("descriptor-probe-snapshot")
                    .gap_1()
                    .children(lines.into_iter().map(|line| div().text_xs().child(line))),
            )
            .into_any_element()
    }

    fn binding_preview_section(&self, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let warning = cx.theme().warning;
        let Some(state) = self.binding_preview.as_ref() else {
            return div()
                .text_xs()
                .text_color(muted)
                .child("先按当前便携包和显式重映射生成只读绑定预览；预览不导入、不写盘或设备。MCP 只能按同一映射申请共享，并须人工确认。")
                .into_any_element();
        };
        if !self.binding_preview_is_current(cx) {
            return div()
                .text_xs()
                .text_color(warning)
                .child(
                    "绑定预览已过期：便携包、重映射输入或本机定义已变化。请重新生成后再授权共享。",
                )
                .into_any_element();
        }
        let summary = state.preview.report.summary();
        let digest = state
            .preview
            .package_digest
            .chars()
            .take(12)
            .collect::<String>();
        let lines = state.preview.report.display_lines();
        v_flex()
            .gap_1()
            .border_1()
            .border_color(cx.theme().border)
            .rounded_md()
            .px_2()
            .py_2()
            .child(div().text_xs().text_color(muted).child(format!(
                "只读绑定预览 · {} v{} · 包摘要 {digest}… · 已绑定 {} · 缺失 {} · 歧义 {} · 不兼容 {}",
                state.preview.purpose.label(),
                state.preview.format_version,
                summary.bound,
                summary.missing,
                summary.ambiguous,
                summary.incompatible,
            )))
            .child(
                v_flex()
                    .id("project-binding-preview")
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .gap_1()
                    .children(lines.into_iter().map(|line| div().text_xs().child(line))),
            )
            .into_any_element()
    }

    fn binding_report_section(&self, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let Some(report) = self.binding_report.as_ref() else {
            return div()
                .text_xs()
                .text_color(muted)
                .child("导入后在此逐项展示本地通道、对象与事件绑定；缺失、歧义和不兼容不会按同名猜测，也不会自动写入设备。")
                .into_any_element();
        };
        let lines = report.display_lines();
        v_flex()
            .gap_1()
            .border_1()
            .border_color(cx.theme().border)
            .rounded_md()
            .px_2()
            .py_2()
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("本地绑定报告 · 仅校验与展示，不自动写入设备"),
            )
            .child(
                v_flex()
                    .id("project-binding-report")
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .gap_1()
                    .children(lines.into_iter().map(|line| div().text_xs().child(line))),
            )
            .into_any_element()
    }

    fn project_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy();
        let muted = cx.theme().muted_foreground;
        let preview_label = if self.export_preview.is_some() {
            "重新生成预览"
        } else {
            "生成导出预览"
        };
        v_flex()
            .gap_2()
            .child("工程导出 · 使用当前配置草稿；默认“仅信号配置”，导出前先展示清单预览，确认后才发布。仅打开可信工程。")
            .child(self.export_purpose_controls(cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(96.)).child("便携包"))
                    .child(div().flex_1().child(Input::new(&self.package).disabled(busy)))
                    .child(
                        Button::new("pack")
                            .label(preview_label)
                            .disabled(busy)
                            .loading(self.pending == Pending::Preview)
                            .on_click(cx.listener(|this, _, _, cx| this.transfer(true, cx))),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(96.)).child("工程目录"))
                    .child(div().flex_1().child(Input::new(&self.folder).disabled(busy)))
                    .child(
                        Button::new("open-dir")
                            .label("新窗口打开工程")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.busy() {
                                    return;
                                }
                                let dir = PathBuf::from(this.folder.read(cx).value().trim());
                                if !dir.is_absolute() {
                                    this.message = "字段“工程目录”无效：请输入绝对路径".into();
                                } else if !dir.join("project.toml").is_file() {
                                    this.message = format!(
                                        "字段“工程目录”无效：{} 中没有 project.toml",
                                        dir.display()
                                    );
                                } else {
                                    this.message = match std::env::current_exe().and_then(|exe| {
                                        std::process::Command::new(exe)
                                            .arg("--workbench-project")
                                            .arg(dir)
                                            .spawn()
                                    }) {
                                        Ok(_) => {
                                            "已请求新窗口打开工程；当前会话、工程与配置草稿保持不变"
                                                .into()
                                        }
                                        Err(error) => format!("无法打开工程：{error}"),
                                    };
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("完整迁移按“工程目录”解析相对 a2l、dbc、elf 引用并内嵌；仅信号配置不读取工程目录与源文件。预览阶段不写磁盘。"),
            )
            .child(self.export_preview_section(cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(96.)).child("描述文件"))
                    .child(
                        Button::new("prepare-descriptor-probe")
                            .label("生成描述文件快照")
                            .disabled(busy)
                            .loading(self.pending == Pending::DescriptorProbe)
                            .on_click(cx.listener(|this, _, _, cx| this.prepare_descriptor_probe(cx))),
                    ),
            )
            .child(self.descriptor_probe_section(cx))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("工程导入 · 首版仅允许导入到不存在或为空的目录；先校验完整包与 project.toml，再写入目录。任何失败都不替换当前工程、已应用配置或草稿。"),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(96.)).child("通道重映射"))
                    .child(div().flex_1().child(Input::new(&self.remap_channels).disabled(busy))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(96.)).child("对象重映射"))
                    .child(div().flex_1().child(Input::new(&self.remap_objects).disabled(busy))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("重映射仅用于导入布局与共享配置：按稳定 ID 显式映射，多项用 ; 分隔；未填写的引用保持原样并在下方报告，禁止按显示名猜绑。"),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(96.)).child("绑定预览"))
                    .child(
                        Button::new("preview-bindings")
                            .label("生成绑定预览")
                            .disabled(busy)
                            .loading(self.pending == Pending::BindingPreview)
                            .on_click(cx.listener(|this, _, _, cx| this.preview_bindings(cx))),
                    ),
            )
            .child(self.binding_preview_section(cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(96.)).child("导入目标"))
                    .child(div().flex_1().child(Input::new(&self.import_folder).disabled(busy)))
                    .child(
                        Button::new("unpack")
                            .label("校验并导入到空目录")
                            .disabled(busy)
                            .loading(self.pending == Pending::Import)
                            .on_click(cx.listener(|this, _, _, cx| this.transfer(false, cx))),
                    ),
            )
            .child(self.binding_report_section(cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(96.)).child("工况名称"))
                    .child(div().flex_1().child(Input::new(&self.page_name).disabled(busy)))
                    .child(
                        Button::new("rename")
                            .label("重命名当前工况")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.busy() {
                                    return;
                                }
                                let name = this.page_name.read(cx).value().to_string();
                                let changed = this.model.update(cx, |model, cx| {
                                    let ok = model.data.rename_page(&name);
                                    cx.notify();
                                    ok
                                });
                                this.message = if changed {
                                    "已更改工况名".into()
                                } else {
                                    "字段“工况名称”无效：请使用非空且不重复的名称".into()
                                };
                                cx.notify();
                            })),
                    )
                    .children(
                        [("向前移动", -1isize), ("向后移动", 1)].into_iter().map(
                            |(label, offset)| {
                                Button::new(label)
                                    .label(label)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.busy() {
                                            return;
                                        }
                                        this.model.update(cx, |model, cx| {
                                            if let Some(to) = model
                                                .data
                                                .active_page()
                                                .checked_add_signed(offset)
                                            {
                                                model.data.move_page(to);
                                                cx.notify();
                                            }
                                        });
                                    }))
                            },
                        ),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn transaction_snapshot(
        &self,
        apply: bool,
        cx: &App,
    ) -> Result<ApprovedControl, String> {
        self.control_snapshot(
            if apply {
                ControlRequest::ApplyDraft
            } else {
                ControlRequest::Action(Action::Inspect)
            },
            cx,
        )
    }

    pub(super) fn control_snapshot(
        &self,
        request: ControlRequest,
        cx: &App,
    ) -> Result<ApprovedControl, String> {
        let model = self.model.read(cx);
        if self.busy()
            || !model.access.allows(AccessScope::Device)
            || model.recording_uses_channel(cx)
            || model.saving
        {
            return Err("MCP_STOP: 设置忙、录制中或当前主通道不可操作".into());
        }
        let action = match request {
            ControlRequest::ApplyDraft => {
                let draft = self.draft_text(cx);
                if draft.trim().is_empty() || !self.is_dirty(cx) || draft.len() > 65536 {
                    return Err("MCP_STOP: 需要人工准备尚未应用的配置草稿（最多 64 KiB）".into());
                }
                ControlRequest::Action(Action::Configure(draft))
            }
            ControlRequest::Switch {
                list,
                expected,
                event,
            } => {
                if self.directory.lists.get(list) != Some(&expected)
                    || !self.directory.options.iter().any(|(id, _, _)| *id == event)
                {
                    return Err("MCP_CONFLICT: 请先查询并核对本机 DAQ 事件".into());
                }
                ControlRequest::Switch {
                    list,
                    expected,
                    event,
                }
            }
            ControlRequest::Action(Action::Capture { ref ids, .. })
                if ids
                    .iter()
                    .any(|id| !model.snapshot.signals.contains_key(id)) =>
            {
                return Err("MCP_CONFLICT: 观测量不在当前工程".into());
            }
            other => other,
        };
        Ok(ApprovedControl {
            port: model.port,
            revision: self.revision,
            action,
            directory: self.directory.clone(),
            applied: self.applied_config.clone(),
        })
    }

    pub(super) fn dispatch_control(
        &mut self,
        request: ControlRequest,
        approved: ApprovedControl,
        receipt: super::assist::RecordingReply,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.control_snapshot(request, cx)? != approved {
            return Err("MCP_STOP: 设置已变化，请重新审批".into());
        }
        self.revision = self.revision.wrapping_add(1);
        self.pending = Pending::Request;
        self.message = "人工已批准主通道操作，等待回执…".into();
        cx.notify();
        let port = approved.port;
        let restart = self.model.read(cx).restart.clone();
        let mut restart = restart;
        restart.borrow_and_update();
        let submitted = match &approved.action {
            ControlRequest::Action(Action::Configure(text)) => Some(text.clone()),
            _ => None,
        };
        let subscribe = matches!(
            approved.action,
            ControlRequest::Action(Action::Connect | Action::Capture { .. })
        );
        let task = tokio::spawn(async move {
            match approved.action {
                ControlRequest::Action(action) => {
                    execute(port, action).await.map(|v| (Some(v), None))
                }
                ControlRequest::Switch { list, event, .. } => {
                    EventDirectory::fetch(port, Some((approved.directory, list, event)))
                        .await
                        .and_then(|dir| {
                            if dir.lists.get(list) != Some(&event) {
                                return Err("目标事件回读不一致".into());
                            }
                            Ok((None, Some(dir)))
                        })
                }
                ControlRequest::ApplyDraft => Err("缺少审批文档".into()),
            }
        });
        cx.spawn(async move |this, cx| {
            let outcome = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |panel, cx| {
                panel.pending = Pending::None;
                let result = match outcome {
                    Ok((snapshot, directory)) if matches!(restart.has_changed(), Ok(false)) => {
                        panel.directory = directory.unwrap_or_default();
                        panel.list = 0;
                        if let Some(document) = submitted {
                            panel.applied_config = Some(document);
                            panel.config_issue = None;
                        }
                        if let Some(snapshot) = snapshot {
                            panel.message = snapshot.summary.clone();
                            panel.model.update(cx, |model, cx| {
                                model.install_snapshot(snapshot, cx);
                                if subscribe {
                                    model.subscribe(cx);
                                }
                                cx.notify();
                            });
                        } else {
                            panel.message = "DAQ 事件切换已回读".into();
                        }
                        Ok("主通道操作已收到成功回执".to_owned())
                    }
                    other => {
                        panel.directory = EventDirectory::default();
                        panel.message = other
                            .err()
                            .unwrap_or_else(|| "连接已更换，结果待核对".into());
                        Err("MCP_UNKNOWN: 主通道操作未确认，先刷新核对，不自动重试".to_owned())
                    }
                };
                let _ = receipt.send(result);
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    fn send(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let denied = self
            .model
            .read(cx)
            .access
            .restriction_for(action_scope(&action));
        if let Some(reason) = denied {
            self.message = reason;
            cx.notify();
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        let changes_connection = !matches!(action, Action::Inspect);
        if changes_connection && self.model.read(cx).recording_uses_channel(cx) {
            self.message = "请先停止包含本通道的录制，再修改连接与采集配置。".into();
            cx.notify();
            return;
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
                        if changes_connection {
                            panel.directory = EventDirectory::default();
                            panel.list = 0;
                        }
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
        let denied = self
            .model
            .read(cx)
            .access
            .restriction_for(AccessScope::Device);
        if let Some(reason) = denied {
            self.message = reason;
            cx.notify();
            return;
        }
        if target.is_some() && self.model.read(cx).recording_uses_channel(cx) {
            self.message = "请先停止包含本通道的录制，再切换 DAQ 事件。".into();
            cx.notify();
            return;
        }
        self.revision = self.revision.wrapping_add(1);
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
        let device_allowed = self.model.read(cx).access.allows(AccessScope::Device);
        let mut row = h_flex().id("event-list").gap_2().overflow_x_scroll().child(
            Button::new("query-events")
                .label("查询 ECU 事件")
                .disabled(busy || !device_allowed)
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
                        .disabled(busy || !device_allowed)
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
        let device_allowed = self.model.read(cx).access.allows(AccessScope::Device);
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
            let allowed = self.model.read(cx).access.allows(action_scope(&action));
            actions = actions.child(
                Button::new(label)
                    .label(label)
                    .disabled(busy || !allowed)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.send(action.clone(), window, cx);
                    })),
            );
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
                    .child(
                        Button::new("locate-config-error")
                            .label("定位错误行")
                            .disabled(busy || issue.line.is_none())
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(issue) = this.config_issue.clone() {
                                    this.focus_issue(&issue, window, cx);
                                }
                            })),
                    )
                    .child(
                        div()
                            .id("config-error-detail")
                            .flex_1()
                            .min_w_0()
                            .h(px(56.))
                            .overflow_y_scroll()
                            .child(format!(
                                "错误定位 · {} · {}",
                                issue_location(&issue),
                                issue.detail
                            )),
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
                        .disabled(busy || !dirty || !device_allowed)
                        .loading(self.pending == Pending::Configure)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.apply_config(window, cx);
                        })),
                ),
        );

        v_flex().px_4().py_2().gap_2().text_sm()
            .child(actions)
            .child(div().child(self.message.clone()))
            .child(config_section)
            .when(!matches!(self.model.read(cx).channel, channels::Channel::Secondary(_)), |column| column.child(self.project_controls(cx)))
            .child("首行写 schema_version = 2；连接来源 channel / replay / xcp_udp / socketcand 只能选一个。断开后可应用配置。")
            .child(self.event_controls(cx))
            .child(h_flex().gap_2()
                .child("事件").child(Input::new(&self.event).w(px(86.)).disabled(busy))
                .child("预分频").child(Input::new(&self.divider).w(px(72.)).disabled(busy))
                .child(div().flex_1().child(Input::new(&self.signals).disabled(busy)))
                .child(
                    Button::new("replace-list")
                        .label("替换全部 DAQ 列表")
                        .disabled(busy || !device_allowed)
                        .on_click(cx.listener(|this, _, window, cx| this.capture(window, cx))),
                ))
            .child(div().child(format!("工程 ID 示例   {sample}")))
    }
}

fn local_catalog_from_snapshots(
    primary: &ProjectSnapshot,
    secondary: Option<&ProjectSnapshot>,
    single: bool,
) -> LocalCatalog {
    if single {
        let measurements = snapshot_objects(primary, "", true, false);
        let characteristics = snapshot_objects(primary, "", false, true);
        let mut channel_a = measurements.clone();
        channel_a.extend(characteristics);
        channel_a.sort_by(|left, right| {
            left.id
                .cmp(&right.id)
                .then_with(|| left.kind.cmp(&right.kind))
        });
        let events = primary.event.into_iter().collect::<Vec<_>>();
        return LocalCatalog {
            channels: vec![
                LocalChannel {
                    id: "A".to_owned(),
                    label: "单通道 A".to_owned(),
                    objects: channel_a,
                    events: events.clone(),
                },
                LocalChannel {
                    id: DEFAULT_LOGICAL_CHANNEL.to_owned(),
                    label: "默认单通道".to_owned(),
                    objects: measurements,
                    events,
                },
            ],
        };
    }

    let mut channels = vec![LocalChannel {
        id: "A".to_owned(),
        label: "本机主通道".to_owned(),
        objects: snapshot_objects(primary, "A/", true, true),
        events: primary.event.into_iter().collect(),
    }];
    if let Some(secondary) = secondary {
        channels.push(LocalChannel {
            id: "B".to_owned(),
            label: "本机副通道".to_owned(),
            objects: snapshot_objects(secondary, "B/", true, true),
            events: secondary.event.into_iter().collect(),
        });
    }
    LocalCatalog { channels }
}

fn snapshot_objects(
    snapshot: &ProjectSnapshot,
    prefix: &str,
    measurements: bool,
    characteristics: bool,
) -> Vec<LocalObject> {
    let mut objects = Vec::new();
    if measurements {
        for (id, details) in &snapshot.signals {
            let Some(id) = id.strip_prefix(prefix).filter(|id| !id.is_empty()) else {
                continue;
            };
            objects.push(LocalObject {
                id: id.to_owned(),
                name: if details.alias.trim().is_empty() {
                    id.to_owned()
                } else {
                    details.alias.clone()
                },
                kind: if id.starts_with("can:") {
                    "can".to_owned()
                } else if id.starts_with("xcp:") {
                    "observation".to_owned()
                } else {
                    "signal".to_owned()
                },
                signature: String::new(),
            });
        }
    }
    if characteristics {
        for (id, details) in &snapshot.characteristics {
            let Some(id) = id.strip_prefix(prefix).filter(|id| !id.is_empty()) else {
                continue;
            };
            objects.push(LocalObject {
                id: id.to_owned(),
                name: if details.alias.trim().is_empty() {
                    id.to_owned()
                } else {
                    details.alias.clone()
                },
                kind: "calibration".to_owned(),
                signature: String::new(),
            });
        }
    }
    objects.sort_by(|left, right| {
        left.id
            .cmp(&right.id)
            .then_with(|| left.kind.cmp(&right.kind))
    });
    objects
}

fn join_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "无".to_owned()
    } else {
        items.join("、")
    }
}

fn export_preview_lines(preview: &ExportPreview) -> Vec<String> {
    let active = match preview.purpose {
        ExportPurpose::SignalProfile => "共享包不含个人当前页，接收方默认第 1 页".to_owned(),
        ExportPurpose::FullMigration => format!(
            "当前页 {}/{}",
            preview.active_page.saturating_add(1),
            preview.pages.len().max(1)
        ),
    };
    let events = if preview.events.is_empty() {
        "无".to_owned()
    } else {
        preview
            .events
            .iter()
            .map(|event| event.to_string())
            .collect::<Vec<_>>()
            .join("、")
    };
    let mut lines = vec![
        format!(
            "用途：{} · 用途格式 v{} · 容器 v{} · {}",
            preview.purpose.label(),
            preview.format_version,
            preview.package_version,
            active,
        ),
        format!(
            "逻辑通道（{}）：{}",
            preview.channels.len(),
            join_or_none(&preview.channels)
        ),
        format!("事件（{}）：{}", preview.events.len(), events),
        format!(
            "固定排除类别（{}）：{}",
            preview.excluded.len(),
            join_or_none(&preview.excluded)
        ),
        format!(
            "从输入实际移除字段（{}）：{}",
            preview.dropped_fields.len(),
            join_or_none(&preview.dropped_fields)
        ),
        format!("包内文件清单（{}）：", preview.files.len()),
    ];
    for file in &preview.files {
        lines.push(format!(
            "  {} · {} · {} 字节 · sha256 {}",
            file.path, file.role, file.size, file.sha256
        ));
    }
    lines.push(format!("页与选量（{}）：", preview.pages.len()));
    for (index, page) in preview.pages.iter().enumerate() {
        let current =
            if preview.purpose == ExportPurpose::FullMigration && index == preview.active_page {
                " · 当前页"
            } else {
                ""
            };
        lines.push(format!("  第 {} 页 {}{}", index + 1, page.name, current));
        lines.push(format!(
            "    选量（{}）：{}",
            page.signals.len(),
            join_or_none(&page.signals)
        ));
        lines.push(format!(
            "    共轴（{}）：{}",
            page.shared.len(),
            join_or_none(&page.shared)
        ));
        lines.push(format!(
            "    标定 A（{}）：{}",
            page.calibrations_a.len(),
            join_or_none(&page.calibrations_a)
        ));
        lines.push(format!(
            "    标定 B（{}）：{}",
            page.calibrations_b.len(),
            join_or_none(&page.calibrations_b)
        ));
    }
    lines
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

#[cfg(test)]
mod tests {
    use super::{AccessScope, action_scope, local_catalog_from_snapshots};
    use openape_desktop_source::settings::{Action, Details, Snapshot};
    use openape_workbench::Access;

    #[test]
    fn inspect_stays_local_while_device_actions_follow_central_access() {
        let locked = [
            Access::Unknown,
            Access::Held("cli:alice@instance-1".into(), 17),
        ];
        assert_eq!(action_scope(&Action::Inspect), AccessScope::Local);
        for access in &locked {
            assert!(access.allows(action_scope(&Action::Inspect)));
            for action in [
                Action::Load,
                Action::Connect,
                Action::Disconnect,
                Action::Configure("schema_version = 2".into()),
                Action::Capture {
                    event: 1,
                    divider: 1,
                    ids: vec!["rpm".into()],
                },
            ] {
                assert_eq!(action_scope(&action), AccessScope::Device);
                assert!(!access.allows(action_scope(&action)));
            }
        }
        assert!(Access::Free.allows(AccessScope::Device));
    }

    fn sample_details(alias: &str) -> Details {
        Details {
            alias: alias.to_owned(),
            ..Details::default()
        }
    }

    #[test]
    fn local_catalog_separates_dual_channels_and_keeps_calibrations() {
        let mut primary = Snapshot {
            event: Some(7),
            ..Default::default()
        };
        primary
            .signals
            .insert("A/xcp:obs_rpm".to_owned(), sample_details("RPM A"));
        primary
            .characteristics
            .insert("A/cal_kp".to_owned(), sample_details("Kp A"));
        let mut secondary = Snapshot {
            event: Some(8),
            ..Default::default()
        };
        secondary
            .signals
            .insert("B/xcp:obs_rpm".to_owned(), sample_details("RPM B"));
        secondary
            .characteristics
            .insert("B/cal_mode".to_owned(), sample_details("Mode B"));

        let catalog = local_catalog_from_snapshots(&primary, Some(&secondary), false);
        let ids = catalog
            .channels
            .iter()
            .map(|channel| channel.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["A", "B"]);
        let channel_a = catalog
            .channels
            .iter()
            .find(|channel| channel.id == "A")
            .expect("A 通道");
        assert_eq!(channel_a.events, [7]);
        assert!(
            channel_a
                .objects
                .iter()
                .any(|object| { object.id == "xcp:obs_rpm" && object.kind == "observation" })
        );
        assert!(
            channel_a
                .objects
                .iter()
                .any(|object| { object.id == "cal_kp" && object.kind == "calibration" })
        );
        let channel_b = catalog
            .channels
            .iter()
            .find(|channel| channel.id == "B")
            .expect("B 通道");
        assert_eq!(channel_b.events, [8]);
        assert!(
            channel_b
                .objects
                .iter()
                .any(|object| { object.id == "cal_mode" && object.kind == "calibration" })
        );
    }

    #[test]
    fn single_catalog_exposes_default_measurements_and_a_calibrations() {
        let mut snapshot = Snapshot {
            event: Some(3),
            ..Default::default()
        };
        snapshot
            .signals
            .insert("can:frame".to_owned(), sample_details("Frame"));
        snapshot
            .characteristics
            .insert("cal_kp".to_owned(), sample_details("Kp"));

        let catalog = local_catalog_from_snapshots(&snapshot, None, true);
        let ids = catalog
            .channels
            .iter()
            .map(|channel| channel.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["A", "default"]);
        let default = catalog
            .channels
            .iter()
            .find(|channel| channel.id == "default")
            .expect("默认通道");
        assert_eq!(default.events, [3]);
        assert!(
            default
                .objects
                .iter()
                .any(|object| { object.id == "can:frame" && object.kind == "can" })
        );
        assert!(!default.objects.iter().any(|object| object.id == "cal_kp"));
        let channel_a = catalog
            .channels
            .iter()
            .find(|channel| channel.id == "A")
            .expect("A 通道");
        assert!(
            channel_a
                .objects
                .iter()
                .any(|object| object.id == "cal_kp" && object.kind == "calibration")
        );
    }
}
