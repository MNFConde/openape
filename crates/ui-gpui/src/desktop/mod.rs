mod assist;
mod calibration_window;
mod channels;
mod curve;
mod editor;
mod experiment;
mod grid;
mod layout;
mod layout_store;
mod markers;
use markers::Marker;
mod pagination;
mod settings;
mod table;

use gpui::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, Theme, ThemeMode,
    WindowExt as _,
    button::ButtonVariants as _,
    dock::{
        BasePanel, DockArea, DockLayout, DockPlacement, DockSkin, Panel, PanelControl, PanelEvent,
        PanelStyle, panel_handle,
    },
    h_flex, v_flex,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use openape_desktop_source::{recording::live::Recorder, subscribe_segmented};
use openape_workbench::{Access, AccessScope, Status, Workbench};
use std::{cell::RefCell, num::NonZeroUsize, path::PathBuf, time::Duration};

const HISTORY_POINTS: usize = 1024;

fn recording_root() -> Result<std::path::PathBuf, String> {
    std::env::var_os("OPENAPE_RECORDINGS")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(|v| std::path::PathBuf::from(v).join("OpenAPE/recordings"))
        })
        .ok_or_else(|| "无法定位录制目录".into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GlobalShortcut {
    CaptureWindow,
    OpenEditor,
    PreviousPage,
    NextPage,
    OpenPages,
}

fn global_shortcut(keystroke: &Keystroke) -> Option<GlobalShortcut> {
    if keystroke.modifiers == Modifiers::default() {
        return match keystroke.key.as_str() {
            "f6" => Some(GlobalShortcut::CaptureWindow),
            "f4" => Some(GlobalShortcut::OpenEditor),
            _ => None,
        };
    }
    if keystroke.modifiers == Modifiers::control() {
        return match keystroke.key.as_str() {
            "pageup" => Some(GlobalShortcut::PreviousPage),
            "pagedown" => Some(GlobalShortcut::NextPage),
            _ => None,
        };
    }
    if keystroke.key == "m" && keystroke.modifiers == Modifiers::control_shift() {
        Some(GlobalShortcut::OpenPages)
    } else {
        None
    }
}

impl GlobalShortcut {
    fn scope(self, playback: bool) -> AccessScope {
        match self {
            Self::CaptureWindow if !playback => AccessScope::Device,
            Self::CaptureWindow
            | Self::OpenEditor
            | Self::PreviousPage
            | Self::NextPage
            | Self::OpenPages => AccessScope::Local,
        }
    }
}

struct WorkspaceModel {
    commits: tokio::sync::mpsc::UnboundedSender<(Option<u64>, String)>,
    mcp_commits: tokio::sync::mpsc::UnboundedSender<(Option<u64>, String)>,
    script_commits: tokio::sync::mpsc::UnboundedSender<(Option<u64>, String)>,
    non_success_events:
        tokio::sync::mpsc::UnboundedSender<openape_desktop_source::recording::TimelineEvent>,
    markers: Vec<Marker>,
    live_markers: Vec<Marker>,
    mark_number: u64,
    recent_time: [Option<u64>; 2],
    replay_generation: u64,
    channel: channels::Channel,
    links: [String; 2],
    secondary: Option<Entity<WorkspaceModel>>,
    access: Access,
    takeover: Option<String>,
    taking: bool,
    data: Workbench,
    signal_filter: String,
    filter_cache: RefCell<pagination::FilterCache>,
    playback: Option<Vec<openape_desktop_source::recording::Playback>>,
    recording: Option<Recorder>,
    saving: bool,
    reporting: bool,
    analyzing: bool,
    notice: String,
    port: u16,
    _stream: Option<Task<()>>,
    restart: tokio::sync::watch::Receiver<()>,
    catalog_ids: Vec<String>,
    snapshot: openape_desktop_source::settings::Snapshot,
    catalog_revision: u64,
}

impl WorkspaceModel {
    fn new(
        port: u16,
        restart: tokio::sync::watch::Receiver<()>,
        channel: channels::Channel,
        cx: &mut Context<Self>,
    ) -> Self {
        let commits = markers::subscribe(
            &channel,
            openape_desktop_source::recording::TimelineSource::Manual,
            cx,
        );
        let mcp_commits = markers::subscribe(
            &channel,
            openape_desktop_source::recording::TimelineSource::Mcp,
            cx,
        );
        let script_commits = markers::subscribe(
            &channel,
            openape_desktop_source::recording::TimelineSource::Script,
            cx,
        );
        let non_success_events = markers::subscribe_non_success(&channel, cx);
        let mut model = Self {
            commits,
            mcp_commits,
            script_commits,
            non_success_events,
            markers: Vec::new(),
            live_markers: Vec::new(),
            mark_number: 0,
            recent_time: [None; 2],
            replay_generation: 0,
            channel,
            links: Default::default(),
            secondary: None,
            access: Access::Unknown,
            takeover: None,
            taking: false,
            data: Workbench::new(NonZeroUsize::new(HISTORY_POINTS).unwrap_or(NonZeroUsize::MIN)),
            signal_filter: String::new(),
            filter_cache: RefCell::new(pagination::FilterCache::default()),
            port,
            playback: None,
            recording: None,
            saving: false,
            reporting: false,
            analyzing: false,
            notice: String::new(),
            restart,
            catalog_ids: Vec::new(),
            snapshot: Default::default(),
            catalog_revision: 0,
            _stream: None,
        };
        cx.spawn(async move |this,cx| {
            loop {
                let access=tokio::spawn(openape_desktop_source::settings::access(port)).await.unwrap_or_default();
                if this.update(cx,|model,cx| {
                    if !model.taking && access!=model.access {
                        if !matches!(&access,Access::Held(owner,_) if Some(owner)==model.takeover.as_ref()) {model.takeover=None;}
                        model.access=access;
                        cx.notify();
                    }
                }).is_err(){break;}
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
        }).detach();
        model.subscribe(cx);
        model
    }

    fn selected(&self) -> &[String] {
        self.data.selected()
    }
    fn is_selected(&self, id: &str) -> bool {
        self.selected().iter().any(|s| s == id)
    }
    fn toggle_selected(&mut self, id: &str) {
        self.data.toggle(id);
    }
    fn remove_selected(&mut self, id: &str) {
        self.data.remove(id);
    }
    fn clear_selected(&mut self) {
        self.data.clear();
    }
    fn signal_filter(&self) -> &str {
        &self.signal_filter
    }
    fn set_signal_filter(&mut self, query: &str) {
        self.signal_filter = query.trim().to_owned();
    }
    fn cycle_page(&mut self, offset: isize, cx: &mut Context<Self>) {
        let count = self.data.page_names().len() as isize;
        let active = self.data.active_page() as isize;
        let target = (active + offset).rem_euclid(count) as usize;
        self.data.show_page(target);
        cx.notify();
    }
    fn signal_cache_key(&self) -> ((u64, usize), u64) {
        (self.data.table_key(), self.catalog_revision)
    }

    fn reset_stream(&mut self, channel: &channels::Channel) {
        if let Some((source, index)) = channel.identity() {
            self.recent_time[index] = None;
            self.data.begin_stream(source);
            self.links[index] = "等待数据".into();
        } else {
            self.recent_time = [None; 2];
            self.data.begin_stream("");
        }
        self.filter_cache.get_mut().invalidate();
    }

    fn take_over(&mut self, cx: &mut Context<Self>) {
        if self.taking || !self.access.allows(AccessScope::Takeover) {
            return;
        }
        let Access::Held(owner, _) = &self.access else {
            return;
        };
        if self.takeover.as_ref() != Some(owner) {
            self.takeover = Some(owner.clone());
            cx.notify();
            return;
        }
        let owner = owner.clone();
        self.taking = true;
        self.takeover = None;
        self.access = Access::Unknown;
        cx.notify();
        let port = self.port;
        cx.spawn(async move |this, cx| {
            let result = tokio::spawn(openape_desktop_source::settings::return_to_manual(
                port, owner,
            ))
            .await;
            let _ = this.update(cx, |model, cx| {
                model.taking = false;
                model.notice = match result {
                    Ok(Ok(())) => "已切回人工操作，写入前请重新申请写权".to_owned(),
                    Ok(Err(message)) => format!("接管失败 · {message}"),
                    Err(_) => "接管结果未知，请先核查状态".to_owned(),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_recording(&mut self, cx: &mut Context<Self>) {
        self.finish_with_reply(None, cx);
    }
    fn finish_with_reply(&mut self, reply: Option<assist::RecordingReply>, cx: &mut Context<Self>) {
        let Some(rec) = self.recording.take() else {
            return;
        };
        self.saving = true;
        self.notice = "正在校验分段…".into();
        let task = tokio::task::spawn_blocking(move || rec.finish());
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |m, cx| {
                m.saving = false;
                let receipt = result
                    .as_ref()
                    .map(|done| {
                        format!(
                            "已结束录制 · 接收 {} 写入 {} 暂停 {} 丢弃 {}",
                            done.counts.received,
                            done.counts.written,
                            done.counts.paused,
                            done.counts.dropped
                        )
                    })
                    .map_err(|_| "MCP_RECORDING: 停止后校验失败，请核对已保存分段".to_owned());
                m.notice = match result {
                    Ok(done) => {
                        let c = done.counts;
                        if !done.last.is_empty() {
                            m.set_replay(done.last, cx);
                        }
                        format!(
                            "末段回放 · 接收 {} 写入 {} 暂停 {} 丢弃 {} · {}",
                            c.received,
                            c.written,
                            c.paused,
                            c.dropped,
                            done.dir.display()
                        )
                    }
                    Err(e) => format!("录制未完成 · {e}"),
                };
                if let Some(tx) = reply {
                    let _ = tx.send(receipt);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn recording_units(&self) -> std::collections::HashMap<String, String> {
        self.selected()
            .iter()
            .filter_map(|id| {
                self.snapshot
                    .signals
                    .get(id)
                    .map(|details| (id.clone(), details.unit.clone()))
            })
            .collect()
    }
    fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording.is_some() {
            self.finish_recording(cx);
            return;
        }
        if self.saving || self.playback.is_some() || self.recording_blocked(cx) {
            return;
        }
        match recording_root().and_then(|root| {
            Recorder::start_with_units(root, self.selected(), self.recording_units())
        }) {
            Ok(rec) => {
                self.recording = Some(rec);
                self.notice = format!("录制中 · {} 路", self.selected().len());
            }
            Err(e) => self.notice = e,
        }
        cx.notify();
    }
    fn export_replay_report(&mut self, cx: &mut Context<Self>) {
        if self.reporting {
            return;
        }
        let Some(tracks) = &self.playback else { return };
        let paths: Vec<_> = tracks.iter().map(|track| track.path.clone()).collect();
        self.reporting = true;
        self.notice = "正在归档当前回放并校验报告…".into();
        cx.notify();
        let task = tokio::task::spawn_blocking(move || {
            openape_desktop_source::report::export_replay(&paths, &recording_root()?)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |model, cx| {
                model.reporting = false;
                model.notice = match result {
                    Ok(path) => format!("报告已核验 · {}", path.display()),
                    Err(e) => format!("导出失败 · {e}"),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn preview_replay_analysis(&mut self, cx: &mut Context<Self>) {
        if self.analyzing {
            return;
        }
        let Some(tracks) = &self.playback else { return };
        let paths: Vec<_> = tracks.iter().map(|track| track.path.clone()).collect();
        self.analyzing = true;
        self.notice = "正在读取当前回放的离线分析摘要…".into();
        cx.notify();
        let task = tokio::task::spawn_blocking(move || {
            openape_desktop_source::report::replay_analysis(&paths)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |model, cx| {
                model.analyzing = false;
                model.notice = match result {
                    Ok(summary) => format!("离线分析摘要 · {summary}"),
                    Err(_) => "分析摘要不可用，请在桌面核对当前回放文件".into(),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn capture_window(&mut self, cx: &mut Context<Self>) {
        self.capture_with_reply(None, cx);
    }
    fn capture_with_reply(
        &mut self,
        reply: Option<assist::RecordingReply>,
        cx: &mut Context<Self>,
    ) {
        if self.playback.is_none() && self.recording_blocked(cx) {
            return;
        }
        if self.saving || self.recording.is_some() {
            return;
        }
        if self.playback.take().is_some() {
            self.replay_generation += 1;
            self.markers = std::mem::take(&mut self.live_markers);
            self.notice.clear();
            cx.notify();
            return;
        }
        let mut tracks = Vec::new();
        for id in self.selected() {
            let Some(history) = self.data.history(id).filter(|v| !v.is_empty()) else {
                self.notice = format!("{id} 暂无样本，请等待采集后再录制");
                cx.notify();
                return;
            };
            tracks.push((
                id.clone(),
                history
                    .iter()
                    .map(|v| (v.time_us, v.value))
                    .collect::<Vec<_>>(),
            ));
        }
        if tracks.is_empty() {
            self.notice = "请先选择要录制的信号".into();
            cx.notify();
            return;
        }
        self.saving = true;
        self.notice = "正在保存并重开 MF4…".into();
        cx.notify();
        let units = self.recording_units();
        let marks=self.markers.iter().filter(|mark|tracks.iter().any(|(_,points)|{
            matches!((points.first(),points.last()),(Some((lo,_)),Some((hi,_))) if (*lo..=*hi).contains(&mark.time_us))
        })).map(|mark| {
            openape_desktop_source::recording::Event::marker(mark.time_us, mark.label.clone())
                .with_cause(mark.cause)
                .with_comment(mark.detail.clone())
        }).collect::<Vec<_>>();
        let task = tokio::task::spawn_blocking(move || {
            let root = recording_root()?;
            if let [(id, points)] = tracks.as_slice() {
                openape_desktop_source::recording::save_window_with_events(
                    &root,
                    id,
                    points,
                    units.get(id).map_or("", String::as_str),
                    &marks,
                )
                .map(|track| vec![track])
            } else {
                openape_desktop_source::recording::save_tracks_with_units_and_events(
                    &root, &tracks, &units, &marks,
                )
            }
            .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |model, cx| {
                model.saving = false;
                let receipt = result
                    .as_ref()
                    .map(|tracks| format!("已保存并重开 {} 路", tracks.len()))
                    .map_err(|_| "MCP_RECORDING: 保存或重开失败，请核对本地文件".to_owned());
                match result {
                    Ok(playback) => {
                        model.notice = format!(
                            "已重开 {} 点 · {}",
                            playback
                                .iter()
                                .map(|track| track.points.len())
                                .sum::<usize>(),
                            playback[0].path.display()
                        );
                        model.set_replay(playback, cx);
                    }
                    Err(e) => model.notice = format!("录制重开失败 · {e}"),
                }
                if let Some(tx) = reply {
                    let _ = tx.send(receipt);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn status_text(&self) -> String {
        if let Some(reason) = self.access.restriction() {
            return reason;
        }
        if !self.notice.is_empty() {
            return self.notice.clone();
        }

        if self.secondary.is_some() {
            return format!("A {} · B {}", self.links[0], self.links[1]);
        }
        match self.data.status() {
            Status::Waiting => format!("等待数据 · 127.0.0.1:{}", self.port),
            Status::Live => "接收中".into(),
            Status::Ended => "订阅结束".into(),
            Status::Failed(reason) => format!("订阅失败 · {reason}"),
        }
    }
}

use openape_workbench::WorkspaceView;

struct CalibrationPage {
    model: Entity<WorkspaceModel>,
    form: Entity<editor::Form>,
    visibility: layout::Visibility,
    focus: FocusHandle,
}

impl CalibrationPage {
    fn new(
        model: Entity<WorkspaceModel>,
        form: Entity<editor::Form>,
        visibility: layout::Visibility,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            model,
            form,
            visibility,
            focus: cx.focus_handle(),
        }
    }
}

impl BasePanel for CalibrationPage {
    fn panel_name(&self) -> &'static str {
        "CalibrationFormPage"
    }

    fn visible(&self, _: &App) -> bool {
        !self.visibility.is_floating() && !self.visibility.is_native()
    }
}

impl Panel for CalibrationPage {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "标定"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl EventEmitter<PanelEvent> for CalibrationPage {}

impl Focusable for CalibrationPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CalibrationPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let port = self.model.read(cx).port;
        v_flex()
            .size_full()
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("标定编辑器"))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("端口 {port} · 共享采集、写权与草稿")),
                    ),
            )
            .child(
                div()
                    .id("calibration-page-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.form.clone()),
            )
    }
}

struct Workspace {
    assist: assist::Panel,
    model: Entity<WorkspaceModel>,
    area: Entity<DockArea>,
    settings: Entity<settings::Settings>,
    form: Entity<editor::Form>,
    selection: Entity<table::SelectionPanel>,
    curve: Entity<curve::CurvePanel>,
    calibration: Entity<CalibrationPage>,
    archive: Entity<experiment::ExperimentArchivePanel>,
    layout: layout::Controller,
    native_window: calibration_window::State,
    view: WorkspaceView,
    chart_focus: bool,
    state_dir: Option<PathBuf>,
    layout_ready: bool,
    main_placement: layout::NativePlacement,
    second_settings: Option<Entity<settings::Settings>>,
    second_form: Option<Entity<editor::Form>>,
    pages: Entity<pagination::Pages>,
    _shortcut: Subscription,
    _model_observer: Subscription,
    _native_close: Subscription,
    _main_close: Subscription,
    _window_bounds: Subscription,
    _on_quit: Subscription,
}

impl Workspace {
    fn new(
        host: crate::host::Host,
        state_dir: Option<PathBuf>,
        restored_layout: Option<layout_store::Snapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let extra = channels::secondary_port(host.port);
        let primary = if matches!(extra, Ok(Some(_))) {
            channels::Channel::Primary
        } else {
            channels::Channel::Single
        };
        let model = cx.new(|cx| WorkspaceModel::new(host.port, host.restart, primary, cx));
        let second_form = match extra {
            Ok(Some(port)) => {
                let (_, restart) = tokio::sync::watch::channel(());
                let second = cx.new(|cx| {
                    WorkspaceModel::new(
                        port,
                        restart,
                        channels::Channel::Secondary(model.downgrade()),
                        cx,
                    )
                });
                model.update(cx, |m, _| m.secondary = Some(second.clone()));
                Some(cx.new(|cx| editor::Form::new(second, window, cx)))
            }
            Ok(None) => None,
            Err(reason) => {
                model.update(cx, |m, _| m.notice = reason);
                None
            }
        };
        let config = host
            .project
            .map(|project| {
                model.update(cx, |model, _| {
                    if let Err(e) = project.layout.restore(&mut model.data) {
                        model.notice = e;
                    }
                });
                project.config
            })
            .unwrap_or_default();
        if let Some(snapshot) = restored_layout.as_ref() {
            model.update(cx, |model, _| {
                model.data.view = snapshot.view;
                model.data.set_chart_hidden(snapshot.chart_hidden);
            });
        }
        let settings = cx.new(|cx| settings::Settings::new(model.clone(), config, window, cx));
        let second_settings = model.read(cx).secondary.clone().map(|second| {
            cx.new(|cx| settings::Settings::new(second, Default::default(), window, cx))
        });
        let form = cx.new(|cx| editor::Form::new(model.clone(), window, cx));
        let pages = cx.new(|cx| pagination::Pages::new(model.clone(), window, cx));
        let recording = model.clone();
        let shortcut = cx.observe_keystrokes(move |workspace, event, window, cx| {
            let Some(shortcut) = global_shortcut(&event.keystroke) else {
                return;
            };
            let allowed = {
                let model = recording.read(cx);
                match shortcut.scope(model.playback.is_some()) {
                    // F6 与按钮走相同的选量通道检查，不能用 A 的持锁状态拦截仅 B 的录制。
                    AccessScope::Device => !model.recording_blocked(cx),
                    scope => model.access.allows(scope),
                }
            };
            if !allowed {
                return;
            }
            match shortcut {
                GlobalShortcut::CaptureWindow => {
                    recording.update(cx, |model, cx| model.capture_window(cx));
                }
                GlobalShortcut::OpenEditor => workspace.show_editor_dialog(window, cx),
                GlobalShortcut::PreviousPage | GlobalShortcut::NextPage => {
                    if !window.has_focused_input(cx) && !window.has_active_dialog(cx) {
                        let offset = if matches!(shortcut, GlobalShortcut::PreviousPage) {
                            -1
                        } else {
                            1
                        };
                        workspace
                            .model
                            .update(cx, |model, cx| model.cycle_page(offset, cx));
                    }
                }
                GlobalShortcut::OpenPages => {
                    if !window.has_focused_input(cx) {
                        pagination::Pages::show(workspace.pages.clone(), window, cx);
                    }
                }
            }
        });
        let selection_panel = cx.new(|cx| table::SelectionPanel::new(model.clone(), window, cx));
        let curve_panel = cx.new(|cx| curve::CurvePanel::new(model.clone(), cx));
        let workspace_layout = layout::Controller::new();
        let calibration_page = cx.new(|cx| {
            CalibrationPage::new(
                model.clone(),
                form.clone(),
                workspace_layout.visibility(),
                cx,
            )
        });
        let archive = cx.new(|cx| experiment::ExperimentArchivePanel::new(window, cx));

        let (area, skin) = DockSkin::dock_area("openape-observation", Some(1), window, cx);
        skin.set_panel_style(PanelStyle::TabBar, cx);

        let center = DockLayout::tabs().panel_view(panel_handle(curve_panel.clone()), cx);
        let left = DockLayout::tabs().panel_view(panel_handle(selection_panel.clone()), cx);
        area.update(cx, |area, cx| {
            area.set_center(center, window, cx);
            area.set_dock(DockPlacement::Left, left, window, cx);
            area.set_dock_size(DockPlacement::Left, px(520.), window, cx);
        });

        let model_observer = cx.observe(&model, |_, _, cx| cx.notify());
        let native_window = calibration_window::State::default();
        if let Some(snapshot) = restored_layout.as_ref() {
            native_window.restore_placement(snapshot.native.clone());
        }
        let native_close_state = native_window.clone();
        let main_window = window.window_handle();
        let owner = cx.weak_entity();
        let native_close = cx.on_window_closed(move |app, closed| {
            if !native_close_state.matches_window(closed) {
                return;
            }
            let _ = main_window.update(app, |_, window, app| {
                let _ = owner.update(app, |workspace, cx| {
                    workspace.on_native_window_closed(closed, window, cx);
                });
            });
        });
        let main_window_id = window.window_handle().window_id();
        let main_close_owner = cx.weak_entity();
        let main_close = cx.on_window_closed(move |app, closed| {
            if closed != main_window_id {
                return;
            }
            let _ = main_close_owner.update(app, |workspace, cx| {
                workspace.persist_layout(cx);
            });
        });
        let window_bounds = cx.observe_window_bounds(window, |workspace, window, cx| {
            workspace.record_main_placement(window, cx);
        });
        let on_quit = cx.on_app_quit(|workspace, cx| {
            workspace.persist_layout(cx);
            std::future::ready(())
        });
        let initial_view = restored_layout
            .as_ref()
            .map_or(model.read(cx).data.view, |snapshot| snapshot.view);
        let mut workspace = Self {
            assist: assist::Panel::default(),
            model,
            area,
            settings,
            form,
            selection: selection_panel,
            curve: curve_panel,
            calibration: calibration_page,
            archive,
            layout: workspace_layout,
            native_window,
            view: WorkspaceView::Observation,
            chart_focus: false,
            state_dir,
            layout_ready: false,
            main_placement: layout::NativePlacement::default(),
            second_settings,
            second_form,
            pages,
            _shortcut: shortcut,
            _model_observer: model_observer,
            _native_close: native_close,
            _main_close: main_close,
            _window_bounds: window_bounds,
            _on_quit: on_quit,
        };
        if let Some(snapshot) = restored_layout.as_ref() {
            workspace
                .layout
                .restore(&snapshot.layout, layout::extent(window.viewport_size()));
        }
        workspace.apply_view(initial_view, window, cx);
        if restored_layout
            .as_ref()
            .is_some_and(|snapshot| snapshot.layout.surface == layout::Surface::Native)
        {
            workspace.open_calibration_window(window, cx);
        }
        workspace.record_main_placement(window, cx);
        workspace.layout_ready = true;
        workspace
    }

    fn apply_view(&mut self, view: WorkspaceView, window: &mut Window, cx: &mut Context<Self>) {
        self.form.update(cx, |form, cx| {
            form.set_dedicated(view == WorkspaceView::Calibration, window, cx)
        });
        self.chart_focus = false;
        self.view = view;
        self.model.update(cx, |model, _| model.data.view = view);
        window.refresh();
        self.apply_view_layout(view, window, cx);
        cx.notify();
    }

    fn set_view(&mut self, view: WorkspaceView, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.is_native() && view == WorkspaceView::Calibration {
            self.native_window.activate(cx);
            return;
        }
        if self.view == view {
            self.chart_focus = false;
            cx.notify();
            return;
        }
        self.apply_view(view, window, cx);
        self.persist_layout(cx);
    }

    fn record_main_placement(&mut self, window: &Window, cx: &App) {
        let rect = layout::FloatRect::from_bounds(window.bounds());
        let displays = layout::display_areas(cx);
        let display = layout::display_for_rect(rect, &displays).map(|display| display.key.clone());
        self.main_placement = layout::NativePlacement {
            display,
            rect: Some(rect),
        };
    }

    fn persist_layout(&self, cx: &App) {
        if !self.layout_ready {
            return;
        }
        let Some(state_dir) = self.state_dir.as_deref() else {
            return;
        };
        let snapshot = layout_store::Snapshot {
            view: self.view,
            chart_hidden: self.model.read(cx).data.chart_hidden(),
            main: self.main_placement.clone(),
            layout: self.layout.snapshot(),
            native: self.native_window.placement(),
        };
        if let Err(error) = layout_store::save(state_dir, &snapshot) {
            eprintln!("布局保存失败：{error}");
        }
    }

    fn apply_view_layout(
        &mut self,
        view: WorkspaceView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let curve = self.curve.clone();
        let selection = self.selection.clone();
        let calibration = self.calibration.clone();
        let dock_side = self.layout.dock_side();
        self.area.update(cx, |area, cx| match view {
            WorkspaceView::Observation => {
                let center = DockLayout::tabs().panel_view(panel_handle(curve.clone()), cx);
                let left = DockLayout::tabs().panel_view(panel_handle(selection.clone()), cx);
                area.set_center(center, window, cx);
                area.set_dock(DockPlacement::Left, left, window, cx);
                area.set_dock_size(DockPlacement::Left, px(520.), window, cx);
                area.remove_dock(DockPlacement::Right, window, cx);
                area.remove_dock(DockPlacement::Bottom, window, cx);
            }
            WorkspaceView::Calibration => {
                let center = DockLayout::tabs().panel_view(panel_handle(calibration.clone()), cx);
                area.set_center(center, window, cx);
                area.remove_dock(DockPlacement::Left, window, cx);
                area.remove_dock(DockPlacement::Right, window, cx);
                area.remove_dock(DockPlacement::Bottom, window, cx);
            }
            WorkspaceView::Mixed => {
                let center = match dock_side {
                    layout::DockSide::Left => DockLayout::h_split()
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(calibration.clone()), cx),
                            Some(px(400.)),
                        )
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(selection.clone()), cx),
                            Some(px(360.)),
                        )
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(curve.clone()), cx),
                            None,
                        ),
                    layout::DockSide::Right => DockLayout::h_split()
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(selection.clone()), cx),
                            Some(px(520.)),
                        )
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(curve.clone()), cx),
                            None,
                        )
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(calibration.clone()), cx),
                            Some(px(400.)),
                        ),
                    layout::DockSide::Bottom => DockLayout::h_split()
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(selection.clone()), cx),
                            Some(px(360.)),
                        )
                        .child(
                            DockLayout::v_split()
                                .child(
                                    DockLayout::tabs().panel_view(panel_handle(curve.clone()), cx),
                                    None,
                                )
                                .child(
                                    DockLayout::tabs()
                                        .panel_view(panel_handle(calibration.clone()), cx),
                                    Some(px(280.)),
                                ),
                            None,
                        ),
                };
                area.set_center(center, window, cx);
                area.remove_dock(DockPlacement::Left, window, cx);
                area.remove_dock(DockPlacement::Right, window, cx);
                area.remove_dock(DockPlacement::Bottom, window, cx);
            }
        });
    }

    fn toggle_calibration_float(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.is_native() {
            self.native_window.activate(cx);
            return;
        }
        if self.layout.is_floating() {
            self.restore_calibration(window, cx);
            return;
        }
        self.layout.float(layout::extent(window.viewport_size()));
        self.persist_layout(cx);
        self.area.update(cx, |_, cx| cx.notify());
        window.refresh();
        cx.notify();
    }

    fn restore_calibration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.layout.is_floating() {
            return;
        }
        self.layout
            .dock(None, layout::extent(window.viewport_size()));
        if self.view == WorkspaceView::Observation {
            self.set_view(WorkspaceView::Mixed, window, cx);
        } else {
            self.area.update(cx, |_, cx| cx.notify());
        }
        window.refresh();
        cx.notify();
        self.persist_layout(cx);
    }

    fn finish_calibration_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(side) = self.layout.finish_drag() {
            self.dock_calibration(side, window, cx);
        } else {
            self.persist_layout(cx);
            window.refresh();
            cx.notify();
        }
    }

    fn dock_calibration(
        &mut self,
        side: layout::DockSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.layout
            .dock(Some(side), layout::extent(window.viewport_size()));
        if self.view == WorkspaceView::Mixed {
            self.apply_view_layout(WorkspaceView::Mixed, window, cx);
        } else {
            self.set_view(WorkspaceView::Mixed, window, cx);
        }
        window.refresh();
        cx.notify();
        self.persist_layout(cx);
    }

    fn open_calibration_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.native_window.activate(cx) {
            cx.notify();
            return;
        }
        if !self.native_window.begin_open() {
            return;
        }
        let placement = self.native_window.placement();
        let target = layout::recover_native(&placement, &layout::display_areas(cx));
        self.layout
            .enter_native(layout::extent(window.viewport_size()));
        self.persist_layout(cx);
        self.area.update(cx, |_, cx| cx.notify());
        window.refresh();
        cx.notify();

        let page = self.calibration.clone();
        let state = self.native_window.clone();
        let root_state = state.clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(target.rect.to_bounds())),
            display_id: target.display,
            titlebar: Some(TitlebarOptions {
                title: Some("OpenAPE · 标定".into()),
                ..Default::default()
            }),
            window_min_size: Some(size(
                px(layout::MIN_FLOAT_WIDTH),
                px(layout::MIN_FLOAT_HEIGHT),
            )),
            focus: true,
            ..Default::default()
        };
        let task = gpui::open_window(options, cx, move |window, cx| {
            cx.new(|cx| {
                calibration_window::NativeCalibrationWindow::new(page, root_state, window, cx)
            })
        });
        cx.spawn(async move |workspace, cx| {
            if let Err(error) = task.await {
                state.open_failed();
                let _ = workspace.update(cx, |workspace, cx| {
                    workspace.layout.leave_native();
                    workspace.persist_layout(cx);
                    workspace.area.update(cx, |_, cx| cx.notify());
                    workspace.model.update(cx, |model, cx| {
                        model.notice = format!("无法打开独立标定窗口：{error}");
                        cx.notify();
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn on_native_window_closed(
        &mut self,
        closed: WindowId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.native_window.mark_closed(closed) {
            return;
        }
        self.layout.leave_native();
        if self.view == WorkspaceView::Observation {
            self.set_view(WorkspaceView::Mixed, window, cx);
        } else {
            self.area.update(cx, |_, cx| cx.notify());
        }
        window.refresh();
        cx.notify();
        self.persist_layout(cx);
    }

    fn floating_calibration(&self, rect: layout::FloatRect, cx: &Context<Self>) -> AnyElement {
        use gpui::component::button::Button;
        let theme = cx.theme();
        v_flex()
            .id("calibration-floating")
            .absolute()
            .left(px(rect.x))
            .top(px(rect.y))
            .w(px(rect.width))
            .h(px(rect.height))
            .occlude()
            .overflow_hidden()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                h_flex()
                    .h(px(36.))
                    .flex_none()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .id("calibration-float-handle")
                            .role(gpui::accesskit::Role::Label)
                            .aria_value("标定 · 拖动")
                            .flex_1()
                            .h_full()
                            .items_center()
                            .child("标定 · 拖动")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &gpui::MouseDownEvent, _, _| {
                                    this.layout.begin_move(layout::pointer(event.position));
                                }),
                            )
                            .on_drag(layout::MoveHandle, |_, _, _, cx| cx.new(|_| Empty)),
                    )
                    .child(
                        Button::new("calibration-dock")
                            .xsmall()
                            .ghost()
                            .label("停靠")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.restore_calibration(window, cx);
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.calibration.clone()))
            .child(
                div()
                    .id("calibration-float-resize")
                    .absolute()
                    .right_0()
                    .bottom_0()
                    .size(px(18.))
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _, _| {
                            this.layout.begin_resize(layout::pointer(event.position));
                        }),
                    )
                    .on_drag(layout::ResizeHandle, |_, _, _, cx| cx.new(|_| Empty))
                    .child("↘"),
            )
            // The floating panel can remain under the pointer at mouse-up, so its own occluding
            // hitbox must also complete a drag that began on the handle or resize corner.
            .on_drop::<layout::MoveHandle>(cx.listener(
                |this, _: &layout::MoveHandle, window, cx| {
                    this.finish_calibration_drag(window, cx);
                },
            ))
            .on_drop::<layout::ResizeHandle>(cx.listener(
                |this, _: &layout::ResizeHandle, window, cx| {
                    this.finish_calibration_drag(window, cx);
                },
            ))
            .into_any_element()
    }

    fn show_editor_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.is_native() {
            self.native_window.activate(cx);
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        let previous = self.view;
        let workspace = cx.weak_entity();
        self.set_view(WorkspaceView::Observation, window, cx);
        editor::Form::show(self.form.clone(), window, cx, Some((workspace, previous)));
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui::component::button::Button;
        let data = &self.model.read(cx).data;
        let active = data.active_page();
        let count = data.page_names().len();
        let page_label = format!(
            "{}   {}/{}",
            data.page_names().nth(active).unwrap_or_default(),
            active + 1,
            count
        );
        let assist_port = std::env::var("OPENAPE_ASSIST_PORT")
            .ok()
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|p| *p > 0);
        let theme = cx.theme();
        let (rows, selected, daq, rejected, status) = {
            let model = self.model.read(cx);
            let (daq, rejected) = model.data.counts();
            (
                model.data.table().row_count(),
                model.selected().len(),
                daq,
                rejected,
                model.status_text(),
            )
        };
        let chart_hidden = self.model.read(cx).data.chart_hidden();
        let (access, playback, recording, taking, recording_blocked) = {
            let model = self.model.read(cx);
            (
                model.access.clone(),
                model.playback.is_some(),
                model.recording.is_some(),
                model.taking,
                model.recording_blocked(cx),
            )
        };
        let takeover_allowed = !taking && access.allows(AccessScope::Takeover);
        let capture_allowed = playback || !recording_blocked;
        let calibration_floating = self.layout.is_floating();
        let calibration_native = self.layout.is_native();
        let floating_rect = if self.view == WorkspaceView::Calibration || calibration_native {
            None
        } else {
            self.layout
                .floating_rect(layout::extent(window.viewport_size()))
        };
        let workspace_title = match self.view {
            WorkspaceView::Observation => "OpenAPE   /   观测工作台",
            WorkspaceView::Calibration => "OpenAPE   /   标定工作台",
            WorkspaceView::Mixed => "OpenAPE   /   混合工作台",
        };
        let content: AnyElement = if self.view == WorkspaceView::Calibration {
            if calibration_native {
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child("标定编辑器已在独立窗口打开")
                    .child(
                        Button::new("calibration-native-focus")
                            .label("定位独立标定窗口")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.native_window.activate(cx);
                            })),
                    )
                    .into_any_element()
            } else {
                self.calibration.clone().into_any_element()
            }
        } else if chart_hidden {
            let below = match self.view {
                WorkspaceView::Mixed if !calibration_floating && !calibration_native => h_flex()
                    .size_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.selection.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.calibration.clone()),
                    )
                    .into_any_element(),
                _ => self.selection.clone().into_any_element(),
            };
            v_flex()
                .size_full()
                .min_h_0()
                .child(
                    div()
                        .flex_none()
                        .w_full()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(self.curve.clone()),
                )
                .child(div().flex_1().min_h_0().child(below))
                .into_any_element()
        } else if self.chart_focus && self.view == WorkspaceView::Observation {
            self.curve.clone().into_any_element()
        } else {
            self.area.clone().into_any_element()
        };

        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .when(self.assist.diagnostics_open, |row| {
                row.child(self.diagnostics_bar(cx))
            })
            .when_some(assist_port, |row, port| {
                row.child(self.assist_bar(port, cx))
            })
            .child(
                h_flex()
                    .h(px(54.))
                    .w_full()
                    .px_4()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(workspace_title),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "观测信号 {}   ·   已选 {}   ·   DAQ 原始帧 {}   ·   拒收 {}",
                                rows, selected, daq, rejected
                            )),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("view-observation")
                                    .xsmall()
                                    .ghost()
                                    .selected(self.view == WorkspaceView::Observation)
                                    .label("观测")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_view(WorkspaceView::Observation, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("view-calibration")
                                    .xsmall()
                                    .ghost()
                                    .selected(self.view == WorkspaceView::Calibration)
                                    .label("标定页")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_view(WorkspaceView::Calibration, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("view-mixed")
                                    .xsmall()
                                    .ghost()
                                    .selected(self.view == WorkspaceView::Mixed)
                                    .label("混合页")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_view(WorkspaceView::Mixed, window, cx);
                                    })),
                            )
                            .when(
                                self.view != WorkspaceView::Calibration && !calibration_native,
                                |row| {
                                    row.child(
                                        Button::new("calibration-float")
                                            .xsmall()
                                            .ghost()
                                            .label(if calibration_floating {
                                                "停靠标定"
                                            } else {
                                                "浮动标定"
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.toggle_calibration_float(window, cx);
                                            })),
                                    )
                                },
                            )
                            .when(self.view != WorkspaceView::Calibration, |row| {
                                row.child(
                                    Button::new("calibration-native")
                                        .xsmall()
                                        .ghost()
                                        .label(if calibration_native {
                                            "定位标定窗"
                                        } else {
                                            "独立标定"
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_calibration_window(window, cx);
                                        })),
                                )
                            })
                            .when(
                                self.view == WorkspaceView::Observation && !chart_hidden,
                                |row| {
                                    row.child(
                                        Button::new("view-chart-focus")
                                            .xsmall()
                                            .ghost()
                                            .label(if self.chart_focus {
                                                "恢复列表"
                                            } else {
                                                "仅图表"
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.chart_focus = !this.chart_focus;
                                                cx.notify();
                                            })),
                                    )
                                },
                            )
                            .child(
                                Button::new("view-chart")
                                    .xsmall()
                                    .ghost()
                                    .label(if chart_hidden {
                                        "显示图表"
                                    } else {
                                        "隐藏图表"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.chart_focus = false;
                                        if this.view == WorkspaceView::Calibration {
                                            this.set_view(WorkspaceView::Mixed, window, cx);
                                        }
                                        this.model.update(cx, |model, cx| {
                                            model.data.set_chart_hidden(!model.data.chart_hidden());
                                            cx.notify();
                                        });
                                        this.persist_layout(cx);
                                    })),
                            ),
                    )
                    .child(
                        gpui::component::button::Button::new("editor")
                            .label(if self.second_form.is_some() {
                                "A 标定 F4"
                            } else {
                                "标定  F4"
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show_editor_dialog(window, cx);
                            })),
                    )
                    .child(
                        Button::new("archive")
                            .xsmall()
                            .label("实验归档")
                            .on_click(cx.listener(|this, _, window, cx| {
                                experiment::ExperimentArchivePanel::show(
                                    this.archive.clone(),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .when_some(self.second_settings.clone(), |row, panel| {
                        row.child(Button::new("settings-b").label("B 配置").on_click(
                            move |_, window, cx| {
                                settings::Settings::show(panel.clone(), window, cx)
                            },
                        ))
                    })
                    .when_some(self.second_form.clone(), |row, form| {
                        row.child(Button::new("editor-b").label("B 标定").on_click(
                            move |_, window, cx| editor::Form::show(form.clone(), window, cx, None),
                        ))
                    })
                    .child(
                        Button::new("diagnostics-toggle")
                            .xsmall()
                            .label(if self.assist.diagnostics_open {
                                "收起诊断"
                            } else {
                                "本机诊断"
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.assist.diagnostics_open = !view.assist.diagnostics_open;
                                cx.notify();
                            })),
                    )
                    .child(
                        gpui::component::button::Button::new("settings")
                            .label("连接与配置")
                            .on_click(cx.listener(|this, _, window, cx| {
                                settings::Settings::show(this.settings.clone(), window, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .px_4()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("prev-page")
                            .label("上一页")
                            .tooltip("上一页  Ctrl+PgUp")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.model.update(cx, |m, cx| m.cycle_page(-1, cx));
                            })),
                    )
                    .child(
                        Button::new("current-page")
                            .ghost()
                            .label(page_label)
                            .tooltip("管理工况 · F2 重命名")
                            .on_click(cx.listener(|this, _, window, cx| {
                                pagination::Pages::show(this.pages.clone(), window, cx)
                            })),
                    )
                    .child(
                        Button::new("next-page")
                            .label("下一页")
                            .tooltip("下一页  Ctrl+PgDn")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.model.update(cx, |m, cx| m.cycle_page(1, cx));
                            })),
                    )
                    .child(
                        Button::new("new-page")
                            .label("+ 新建工况")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.model.update(cx, |m, cx| {
                                    let mut n = m.data.page_names().len() + 1;
                                    while !m.data.add_page(&format!("工况 {n}")) {
                                        n += 1;
                                    }
                                    cx.notify();
                                });
                            })),
                    )
                    .child(
                        Button::new("manage-pages")
                            .label("工况管理")
                            .tooltip("工况管理  Ctrl+Shift+M")
                            .on_click(cx.listener(|this, _, window, cx| {
                                pagination::Pages::show(this.pages.clone(), window, cx);
                            })),
                    )
                    .when(count > 1 && selected > 0, |mut row| {
                        for (id, title, move_items) in [
                            ("copy-page", "复制到下一页", false),
                            ("move-page", "移到下一页", true),
                        ] {
                            row = row.child(Button::new(id).label(title).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.model.update(cx, |m, cx| {
                                        let target =
                                            (m.data.active_page() + 1) % m.data.page_names().len();
                                        let changed = if move_items {
                                            m.data.move_selected_to_page(target)
                                        } else {
                                            m.data.copy_selected_to_page(target)
                                        };
                                        if changed {
                                            m.data.show_page(target);
                                            cx.notify();
                                        }
                                    });
                                },
                            )));
                        }
                        row
                    })
                    .when(
                        count > 1 && self.model.read(cx).data.page_is_empty(),
                        |row| {
                            row.child(Button::new("close-page").label("删除空页").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.model.update(cx, |m, cx| {
                                        if m.data.page_is_empty() && m.data.close_page() {
                                            cx.notify();
                                        }
                                    });
                                }),
                            ))
                        },
                    )
                    .flex_wrap()
                    .child(
                        Button::new("preview-pause")
                            .label(if data.preview_paused() {
                                "恢复预览"
                            } else {
                                "暂停预览"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.model.update(cx, |m, cx| {
                                    m.data.set_preview_paused(!m.data.preview_paused());
                                    cx.notify();
                                });
                            })),
                    )
                    .when(!playback, |row| {
                        row.child(
                            Button::new("live-record")
                                .label(if recording {
                                    "停止录制"
                                } else {
                                    "开始录制"
                                })
                                .disabled(!recording && recording_blocked)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.model.update(cx, |m, cx| m.toggle_recording(cx));
                                })),
                        )
                    })
                    .when_some(
                        self.model.read(cx).recording.as_ref().map(Recorder::paused),
                        |row, paused| {
                            row.child(
                                Button::new("pause-record")
                                    .label(if paused {
                                        "继续录制"
                                    } else {
                                        "暂停录制"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.model.update(cx, |m, cx| {
                                            if let Some(rec) = m.recording.as_mut() {
                                                rec.toggle_pause();
                                                m.notice = if rec.paused() {
                                                    "录制已暂停，仍在接收"
                                                } else {
                                                    "录制中"
                                                }
                                                .into();
                                                cx.notify();
                                            }
                                        });
                                    })),
                            )
                        },
                    ),
            )
            .child(
                div()
                    .id("workspace-content")
                    .role(gpui::accesskit::Role::Group)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .on_drag_move::<layout::MoveHandle>(cx.listener(
                        |this, event: &DragMoveEvent<layout::MoveHandle>, _, cx| {
                            this.layout.drag_to(
                                layout::pointer(event.event.position),
                                layout::local_pointer(event.event.position, event.bounds),
                                layout::extent(event.bounds.size),
                            );
                            cx.notify();
                        },
                    ))
                    .on_drag_move::<layout::ResizeHandle>(cx.listener(
                        |this, event: &DragMoveEvent<layout::ResizeHandle>, _, cx| {
                            this.layout.drag_to(
                                layout::pointer(event.event.position),
                                layout::local_pointer(event.event.position, event.bounds),
                                layout::extent(event.bounds.size),
                            );
                            cx.notify();
                        },
                    ))
                    .on_drop::<layout::MoveHandle>(cx.listener(
                        |this, _: &layout::MoveHandle, window, cx| {
                            this.finish_calibration_drag(window, cx);
                        },
                    ))
                    .on_drop::<layout::ResizeHandle>(cx.listener(
                        |this, _: &layout::ResizeHandle, window, cx| {
                            this.finish_calibration_drag(window, cx);
                        },
                    ))
                    .child(content)
                    .when_some(floating_rect, |root, rect| {
                        root.child(self.floating_calibration(rect, cx))
                    }),
            )
            .child(
                h_flex()
                    .h(px(36.))
                    .w_full()
                    .px_4()
                    .items_center()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .justify_between()
                    .child(
                        div()
                            .id("workspace-status")
                            .role(gpui::accesskit::Role::Label)
                            .aria_value(status.clone())
                            .flex_1()
                            .truncate()
                            .child(status),
                    )
                    .when(self.model.read(cx).playback.is_some(), |row| {
                        row.child(
                            Button::new("analysis-replay")
                                .label(if self.model.read(cx).analyzing {
                                    "正在分析…"
                                } else {
                                    "查看分析摘要"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.model
                                        .update(cx, |model, cx| model.preview_replay_analysis(cx))
                                })),
                        )
                        .child(
                            Button::new("report-replay")
                                .label(if self.model.read(cx).reporting {
                                    "正在导出…"
                                } else {
                                    "导出 MF4 和图表"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.model
                                        .update(cx, |model, cx| model.export_replay_report(cx))
                                })),
                        )
                    })
                    .when(takeover_allowed, |row| {
                        row.child(
                            gpui::component::button::Button::new("take-over")
                                .label(if self.model.read(cx).takeover.is_some() {
                                    "确认终止独占并撤销写权"
                                } else {
                                    "人工接管"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.model.update(cx, |model, cx| model.take_over(cx))
                                })),
                        )
                    })
                    .child(
                        gpui::component::button::Button::new("capture-window")
                            .label(if playback {
                                "返回实时  F6"
                            } else {
                                "录制窗口  F6"
                            })
                            .disabled(!capture_allowed)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.model.update(cx, |model, cx| model.capture_window(cx))
                            })),
                    )
                    .child(
                        gpui::component::button::Button::new("swap-theme")
                            .label(if theme.is_dark() {
                                "浅色模式"
                            } else {
                                "深色模式"
                            })
                            .on_click(cx.listener(|_, _, window, cx| {
                                let mode = if cx.theme().is_dark() {
                                    ThemeMode::Light
                                } else {
                                    ThemeMode::Dark
                                };
                                Theme::change(mode, Some(window), cx);
                                cx.notify();
                            })),
                    ),
            )
    }
}

fn format_number(value: f64) -> String {
    if !value.is_finite() {
        return "非有限值".into();
    }
    if value == 0.0 {
        return "0".into();
    }

    let magnitude = value.abs();
    if !(0.0001..1_000_000.0).contains(&magnitude) {
        return format!("{value:.3e}");
    }

    let rendered = format!("{value:.4}");
    rendered
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

pub(super) fn run(host: crate::host::Host) {
    let state_dir = layout_store::state_dir_from_args(std::env::args().skip(1)).or_else(|| {
        std::env::var_os("LOCALAPPDATA")
            .filter(|p| !p.is_empty())
            .map(|p| PathBuf::from(p).join("OpenAPE"))
    });
    let (state_dir, restored_layout) = match state_dir {
        Some(dir) => match layout_store::load(&dir) {
            Ok(saved) => (Some(dir), saved),
            Err(error) => {
                eprintln!("无法读取布局，保留原文件并使用默认布局：{error}");
                (None, None)
            }
        },
        None => (None, None),
    };
    gpui::application()
        .with_assets(gpui::assets::Assets)
        .run(move |cx| {
            gpui::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            let owner = host.clone();
            cx.on_app_quit(move |_| {
                owner.stop();
                std::future::ready(())
            })
            .detach();
            let main_target = restored_layout.as_ref().and_then(|saved| {
                let displays = layout::display_areas(cx);
                layout::recover_main(&saved.main, &displays)
            });
            let (bounds, display_id) = match main_target {
                Some(target) => (target.rect.to_bounds(), target.display),
                None => (
                    Bounds::centered(
                        None,
                        size(
                            px(layout::DEFAULT_MAIN_WIDTH),
                            px(layout::DEFAULT_MAIN_HEIGHT),
                        ),
                        cx,
                    ),
                    None,
                ),
            };
            gpui::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    display_id,
                    titlebar: Some(TitlebarOptions {
                        title: Some("OpenAPE · 观测工作台".into()),
                        ..Default::default()
                    }),
                    window_min_size: Some(size(
                        px(layout::MIN_MAIN_WIDTH),
                        px(layout::MIN_MAIN_HEIGHT),
                    )),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| Workspace::new(host, state_dir, restored_layout, window, cx))
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

#[cfg(test)]
mod tests {
    use super::{GlobalShortcut, global_shortcut};
    use gpui::Keystroke;
    use openape_workbench::{Access, AccessScope};

    fn key(source: &'static str) -> Keystroke {
        Keystroke::parse(source).expect("测试键位")
    }

    #[test]
    fn global_shortcut_scopes_keep_local_view_and_pages_available() {
        assert_eq!(
            global_shortcut(&key("f6")),
            Some(GlobalShortcut::CaptureWindow)
        );
        assert_eq!(
            global_shortcut(&key("f4")),
            Some(GlobalShortcut::OpenEditor)
        );
        assert_eq!(
            global_shortcut(&key("ctrl-pageup")),
            Some(GlobalShortcut::PreviousPage)
        );
        assert_eq!(
            global_shortcut(&key("ctrl-pagedown")),
            Some(GlobalShortcut::NextPage)
        );
        assert_eq!(
            global_shortcut(&key("ctrl-shift-m")),
            Some(GlobalShortcut::OpenPages)
        );
        assert!(global_shortcut(&key("shift-f6")).is_none());
        assert_eq!(
            GlobalShortcut::CaptureWindow.scope(false),
            AccessScope::Device
        );
        assert_eq!(
            GlobalShortcut::CaptureWindow.scope(true),
            AccessScope::Local
        );

        for access in [
            Access::Unknown,
            Access::Held("cli:alice@instance-1".into(), 17),
        ] {
            assert!(!access.allows(GlobalShortcut::CaptureWindow.scope(false)));
            assert!(access.allows(GlobalShortcut::CaptureWindow.scope(true)));
            for shortcut in [
                GlobalShortcut::OpenEditor,
                GlobalShortcut::PreviousPage,
                GlobalShortcut::NextPage,
                GlobalShortcut::OpenPages,
            ] {
                assert_eq!(shortcut.scope(false), AccessScope::Local);
                assert!(access.allows(shortcut.scope(false)));
            }
        }
        assert!(Access::Free.allows(GlobalShortcut::CaptureWindow.scope(false)));
    }
}
