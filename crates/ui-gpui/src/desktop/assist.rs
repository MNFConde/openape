//! 默认关闭。每次开放只接收一个请求，确认按钮绑定这一条请求的序号。
use super::settings::{BindingApprovalSnapshot, DescriptorApprovalSnapshot};
use super::*;
use openape_desktop_source::assist::{CalibrationApproval, HistorySnapshot, Intent};
use openape_desktop_source::assist_read::{self, ReadKind};
use openape_desktop_source::editor::{CalibrationSnapshot, EditorLease};
use openape_workbench::identity::{DataKey, Generation, Kind};
use openape_workbench::takeover::{
    self, Actor, Binding, Link, OperationClass, OperationId, Parameter, Phase, Reconcile, Safety,
    Step, StepKind, StepOutcome, Target, TaskId,
};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::oneshot;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or_default()
}

fn marker_context(
    model: &WorkspaceModel,
    number: u64,
    time_us: u64,
) -> Option<(Vec<PathBuf>, String)> {
    let mut candidates = model
        .markers
        .iter()
        .filter(|m| m.number == number && m.time_us == time_us);
    let detail = candidates.next()?.detail.clone();
    if candidates.next().is_some() {
        return None;
    }
    let paths = model
        .playback
        .iter()
        .flatten()
        .map(|track| track.path.clone())
        .collect();
    Some((paths, detail))
}

fn human() -> Actor {
    Actor::human("desktop")
}

fn phase_label(phase: Phase) -> &'static str {
    match phase {
        Phase::Queued => "排队",
        Phase::AwaitingConfirmation => "待确认",
        Phase::Running => "执行中",
        Phase::Stopping => "停止中",
        Phase::Stopped => "已停止",
        Phase::RollingBack => "回滚中",
        Phase::Recovered => "已恢复",
        Phase::NotRecovered => "未恢复",
        Phase::Succeeded => "成功",
        Phase::Failed => "失败",
        Phase::ResultUnknown => "结果未知",
        Phase::Cancelled => "已取消",
    }
}

fn assist_intent(
    id: u64,
    capability: &str,
    report: bool,
    summary: String,
    mut parameters: Vec<Parameter>,
    change: Option<(&str, f64, f64)>,
) -> takeover::Intent {
    let write = matches!(
        capability,
        "calibration.scalar_write"
            | "calibration.batch_write"
            | "calibration.raw_write"
            | "calibration.dataset_restore"
            | "script.intent_write"
    );
    let targets = if let Some((symbol, expected, value)) = change {
        parameters.push(Parameter::new("symbol", symbol));
        parameters.push(Parameter::new("expected", expected.to_string()));
        parameters.push(Parameter::new("value", value.to_string()));
        let key = DataKey {
            project: "desktop".into(),
            source: "mcp".into(),
            channel: "primary".into(),
            kind: Kind::Calibration,
            object: symbol.into(),
        };
        vec![Target::write(key, expected.to_string(), value.to_string())]
    } else {
        Vec::new()
    };
    let steps = if write {
        vec![Step::new("人工确认后执行标定写入", StepKind::Write)]
    } else if capability == "calibration.page_diff" {
        vec![Step::new(
            "切换标定页取样，恢复并回读原页",
            StepKind::PageSwitch,
        )]
    } else if capability == "calibration.selection" {
        vec![Step::new("审批后载入各页标定选量", StepKind::Local)]
    } else if capability == "workbench.marker_preview" {
        vec![Step::new("人工确认后定位当前图表标记", StepKind::Local)]
    } else if matches!(
        capability,
        "recording.live_continuous"
            | "recording.save_window"
            | "recording.multi_track"
            | "recording.playback_open"
    ) {
        vec![Step::new("按审批快照操作本机录制", StepKind::Local)]
    } else if matches!(
        capability,
        "session.connect"
            | "session.disconnect"
            | "project.load"
            | "capture.set"
            | "calibration.page_set"
            | "session.ecu_unlock"
            | "session.write_lease"
            | "session.interactive_lease"
            | "script.host_runtime"
            | "adapter.config_apply"
            | "adapter.config_rollback"
            | "configuration.replace"
            | "daq.events.switch"
    ) {
        vec![Step::new(
            "按审批内容变更主通道，未确认时禁止重试",
            StepKind::Control,
        )]
    } else if matches!(
        capability,
        "workbench.calibration_panels" | "workbench.portable_package"
    ) {
        vec![Step::new(
            "人工确认后操作本机网格或导入工程",
            StepKind::Local,
        )]
    } else if capability == "workbench.group" {
        vec![Step::new("人工确认后调整当前工况视图", StepKind::Local)]
    } else if capability == "project.binding_preview" {
        vec![Step::new("人工确认后共享只读绑定预览", StepKind::Local)]
    } else if capability == "project.a2l_export" {
        vec![Step::new("共享 ELF 符号及地址并导出 A2L", StepKind::Local)]
    } else if capability == "project.descriptor_probe" {
        vec![Step::new(
            "人工确认后探测已选描述文件内存快照",
            StepKind::Local,
        )]
    } else if capability == "workbench.layout_export" {
        vec![Step::new("人工确认后共享布局导出脱敏预览", StepKind::Local)]
    } else if capability == "session.operation_history" {
        vec![Step::new("人工确认后共享协作摘要", StepKind::Local)]
    } else if capability == "replay.analysis" {
        vec![Step::new("人工确认后读取离线分析摘要", StepKind::Local)]
    } else if matches!(
        capability,
        "calibration.stage_preview" | "calibration.dataset_diff"
    ) {
        vec![Step::new("人工确认后只读试算标定结果", StepKind::Local)]
    } else if report {
        vec![Step::new("人工确认后导出文件", StepKind::Local)]
    } else {
        vec![Step::new("人工确认后执行本机查询", StepKind::Read)]
    };
    takeover::Intent {
        task: TaskId::new(id),
        operation: OperationId::new(id),
        capability: capability.to_owned(),
        actor: Actor::ai("mcp"),
        class: if write {
            OperationClass::Write
        } else {
            OperationClass::Gated
        },
        channel: parameters
            .iter()
            .find(|p| p.name == "channel")
            .map_or_else(|| "主通道".into(), |p| p.value.clone()),
        summary,
        parameters,
        targets,
        binding: Binding::new(
            Generation {
                instance: 0,
                epoch: 0,
                revision: 0,
            },
            if write { "human:desktop" } else { "" },
        ),
        steps,
    }
}

fn binding_preview_is_approved(
    approved: &BindingApprovalSnapshot,
    current: Option<&BindingApprovalSnapshot>,
    requested: Option<&openape_desktop_source::project::DeviceRemap>,
) -> bool {
    current == Some(approved) && requested == Some(&approved.remap)
}

fn descriptor_probe_is_approved(
    approved: &DescriptorApprovalSnapshot,
    current: Option<&DescriptorApprovalSnapshot>,
) -> bool {
    current.is_some_and(|current| {
        approved.config == current.config
            && approved.base_dir == current.base_dir
            && std::sync::Arc::ptr_eq(&approved.input, &current.input)
    })
}

fn unknown_result(error: &str) -> bool {
    error.starts_with("MCP_UNKNOWN")
        || error.starts_with("MCP_DISCONNECTED")
        || error.contains("结果未知")
        || error.contains("释放写权失败")
}

struct CalibrationContext {
    snapshot: Option<CalibrationSnapshot>,
    selected: Vec<String>,
}

pub(super) type RecordingReply = oneshot::Sender<Result<String, String>>;
#[derive(PartialEq, Eq)]
struct RecordingApproval {
    instance: Option<std::thread::ThreadId>,
    signals: Vec<String>,
    segment: Option<PathBuf>,
    generation: u64,
}
impl RecordingApproval {
    fn capture(
        model: &WorkspaceModel,
        curve: &super::curve::CurvePanel,
        op: &str,
        cx: &App,
    ) -> Result<Self, String> {
        if model.saving || model.playback.is_some() {
            return Err("请先完成保存并退出回放".into());
        }
        let current = model.recording.as_ref();
        let allowed = match op {
            "pause" => current.is_some_and(|r| !r.paused() && !r.finished()),
            "resume" => current.is_some_and(|r| r.paused() && !r.finished()),
            "stop" => current.is_some(),
            "open" => current.is_none() && curve.approved_segment().is_some(),
            "start" | "single" | "multi" => {
                current.is_none()
                    && !model.recording_blocked(cx)
                    && match op {
                        "single" => model.selected().len() == 1,
                        "multi" => model.selected().len() > 1,
                        _ => !model.selected().is_empty(),
                    }
            }
            _ => false,
        };
        if !allowed {
            return Err("录制状态、选量或权限不符合请求，请核对后重新申请".into());
        }
        let (instance, signals) = match current {
            Some(rec) => {
                let (id, ids) = rec.identity();
                (Some(id), ids.to_vec())
            }
            None if op == "open" => (None, Vec::new()),
            None => (None, model.selected().to_vec()),
        };
        Ok(Self {
            instance,
            signals,
            segment: if op == "open" {
                curve.approved_segment()
            } else {
                None
            },
            generation: model.replay_generation,
        })
    }
}
#[derive(Default)]
pub(super) struct Panel {
    grid: Option<editor::AssistLocalSnapshot>,
    package: Option<openape_desktop_source::assist_package::PreparedPortablePackageImport>,
    control: Option<super::settings::ApprovedControl>,
    recording: Option<RecordingApproval>,
    pub(super) diagnostics_open: bool,
    reading: bool,
    diagnostics_result: String,
    completed_query: Option<&'static str>,
    view_snapshot: Option<openape_workbench::assisted_view::AssistedViewSnapshot>,
    history_snapshot: Option<HistorySnapshot>,
    history_open: bool,
    history_cursor: Option<u64>,
    marker_context: Option<(Vec<PathBuf>, String)>,
    generation: u64,
    waiting: Option<tokio::task::AbortHandle>,
    pending: Option<Intent>,
    stop: Option<Option<oneshot::Sender<()>>>,
    label: String,
    restart: Option<tokio::sync::watch::Receiver<()>>,
    restart_guard: Option<Task<()>>,
    safety: Safety,
    selection: Option<(Entity<editor::Form>, String)>,
    layout: Option<(openape_desktop_source::project::Layout, bool)>,
    experiment: Option<(u64, String, PathBuf)>,
    export: Option<(openape_desktop_source::project::ExportPreview, PathBuf)>,
    layout_export: Option<openape_desktop_source::project::ExportPreview>,
    binding_preview: Option<BindingApprovalSnapshot>,
    descriptor_probe: Option<DescriptorApprovalSnapshot>,
    report: Option<(Vec<PathBuf>, PathBuf)>,
    analysis: Option<Vec<PathBuf>>,
    calibration: Option<CalibrationContext>,
}

impl Panel {
    fn sync(&mut self, at_ms: u64) -> Result<(), String> {
        if self.safety.link() != Link::Connected {
            self.safety.connect(at_ms);
        }
        if self.safety.synced() {
            return Ok(());
        }
        self.safety.sync_local(at_ms).map_err(|e| e.to_string())
    }

    fn activity(&self) -> String {
        let Some(op) = self.safety.current().or_else(|| self.safety.last()) else {
            return format!("本机协作 #{}", self.generation);
        };
        let intent = op.intent();
        let progress = op.progress();
        format!(
            "{} · {} · #{} {} {}/{}",
            intent.actor.name,
            intent.channel,
            op.id().get(),
            phase_label(op.phase()),
            progress.completed,
            progress.total
        )
    }

    // 以审计序号锁定当前页，新事件不推走正在核查的记录。
    fn history_page(&self) -> &[takeover::AuditEntry] {
        let entries = self.safety.audit();
        let end = self.history_cursor.map_or(entries.len(), |seq| {
            entries.partition_point(|entry| entry.seq <= seq)
        });
        &entries[end.saturating_sub(8)..end]
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(task) = self.waiting.take() {
            task.abort();
        }
    }
}

impl Workspace {
    fn query_local(&mut self, kind: ReadKind, title: &'static str, cx: &mut Context<Self>) {
        let panel = &mut self.assist;
        if panel.reading
            || panel.pending.is_some()
            || panel.waiting.is_some()
            || panel.stop.is_some()
        {
            return;
        }
        panel.completed_query = None;
        let now = now_ms();
        panel.generation += 1;
        let id = panel.generation;
        let op = OperationId::new(id);
        let mut intent = assist_intent(id, kind.capability(), false, title.into(), vec![], None);
        intent.actor = human();
        intent.class = OperationClass::Query;
        let begin = panel
            .sync(now)
            .and_then(|()| panel.safety.propose(intent, now).map_err(|e| e.to_string()))
            .and_then(|()| panel.safety.begin_step(op, now).map_err(|e| e.to_string()));
        if let Err(error) = begin {
            let _ = panel.safety.cancel(&human(), op, now);
            panel.diagnostics_result = error;
            cx.notify();
            return;
        }
        panel.reading = true;
        panel.diagnostics_result = format!("正在查询 · {title}");
        let model = self.model.read(cx);
        let mut restart = model.restart.clone();
        restart.borrow_and_update();
        let port = model.port;
        let task = tokio::spawn(assist_read::read(port, kind));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .unwrap_or_else(|_| Err("查询任务异常退出".into()));
            let _ = this.update(cx, |view, cx| {
                let panel = &mut view.assist;
                panel.reading = false;
                let result = if matches!(restart.has_changed(), Ok(false)) {
                    result
                } else {
                    Err("连接变更，请重新查询".into())
                };
                let outcome = match &result {
                    Ok(_) => StepOutcome::Succeeded,
                    Err(error) => StepOutcome::Failed {
                        detail: error.clone(),
                    },
                };
                let _ = panel.safety.finish_step(op, outcome, now_ms());
                panel.diagnostics_result = match result {
                    Ok(value) => {
                        panel.completed_query = Some(title);
                        format!("{title} · {value}")
                    }
                    Err(error) => format!("{title} · 未完成 · {error}"),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn diagnostics_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        use gpui::component::button::Button;
        let panel = &self.assist;
        let mut row = h_flex().flex_wrap().gap_2().px_4().child("主通道 · 只读");
        if !panel.reading
            && panel.waiting.is_none()
            && panel.pending.is_none()
            && panel.stop.is_none()
        {
            for (kind, title) in [
                (ReadKind::AdapterConfigExport, "导出配置（含连接信息）"),
                (ReadKind::SessionHealth, "健康状态"),
                (ReadKind::DiagnosticsMetrics, "运行指标"),
                (ReadKind::DiagnosticsFaults, "最近故障"),
                (ReadKind::ProjectCatalog, "工程目录"),
                (ReadKind::DaqEventsQuery, "DAQ 事件"),
                (ReadKind::AdapterConfigTransactions, "配置事务"),
                (ReadKind::AdapterConfigEffective, "适配有效值"),
                (ReadKind::ConfigurationRead, "配置摘要"),
                (ReadKind::AdapterCapabilities, "适配能力"),
                (ReadKind::CalibrationPageGet, "当前标定页"),
                (ReadKind::CalibrationAuditList, "写入审计摘要"),
                (ReadKind::SessionReport, "会话参数"),
                (ReadKind::SessionChannelsList, "通道列表"),
                (ReadKind::RecordingSampleStream, "录制样本取样"),
                (ReadKind::AdapterVersionedSubscription, "版本订阅取样"),
                (ReadKind::TelemetryStreamValues, "桌面观测取样"),
                (ReadKind::ObservationStreamMixed, "混合观测取样"),
            ] {
                row = row.child(
                    Button::new(kind.capability())
                        .xsmall()
                        .label(title)
                        .on_click(
                            cx.listener(move |view, _, _, cx| view.query_local(kind, title, cx)),
                        ),
                );
            }
        }
        if let Some(title) = panel.completed_query {
            row = row.child(
                Button::new("clear-query")
                    .xsmall()
                    .label(format!("清除{title}结果"))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.assist.completed_query = None;
                        view.assist.diagnostics_result.clear();
                        cx.notify();
                    })),
            );
        }
        v_flex().w_full().child(row).child(
            div()
                .id("local-diagnostics")
                .px_4()
                .max_h(px(128.))
                .overflow_y_scroll()
                .text_sm()
                .child(panel.diagnostics_result.clone()),
        )
    }

    fn invite(&mut self, port: u16, cx: &mut Context<Self>) {
        if self.assist.reading {
            return;
        }
        let panel = &mut self.assist;
        if panel.waiting.is_some() || panel.pending.is_some() || panel.stop.is_some() {
            return;
        }
        panel.history_snapshot = None;
        panel.recording = None;
        panel.control = None;
        panel.view_snapshot = None;
        panel.marker_context = None;
        panel.report = None;
        panel.analysis = None;
        panel.export = None;
        panel.layout_export = None;
        panel.binding_preview = None;
        panel.selection = None;
        panel.layout = None;
        panel.calibration = None;
        let now = now_ms();
        if let Err(error) = panel.sync(now) {
            panel.label = format!("未开放 · {error}");
            cx.notify();
            return;
        }
        // 「允许一次请求」是人工明确授权入口。连接、重同步和重启监视本身绝不
        // 恢复 AI 授权；接管、急停和核对后的旧授权仍须由本次人工操作解除。
        if !panel.safety.ai_allowed()
            && let Err(error) = panel.safety.authorize_ai(&human(), now)
        {
            panel.label = format!("未授权 · {error}");
            cx.notify();
            return;
        }
        let mut restart = self.model.read(cx).restart.clone();
        restart.borrow_and_update();
        panel.restart = Some(restart.clone());
        panel.generation += 1;
        let id = panel.generation;
        // 一次邀请只绑定一个 daemon 实例。即便还没有点确认，重启也必须使旧邀请失效。
        panel.restart_guard = Some(cx.spawn(async move |this, cx| {
            let _ = restart.changed().await;
            let _ = this.update(cx, |view, cx| {
                let panel = &mut view.assist;
                if panel.generation != id {
                    return;
                }
                panel.safety.disconnect(now_ms());
                if let Some(task) = panel.waiting.take() {
                    task.abort();
                }
                if let Some(intent) = panel.pending.take() {
                    tokio::spawn(async move {
                        let _ = intent.reject().await;
                    });
                }
                panel.restart = None;
                panel.layout = None;
                panel.selection = None;
                panel.calibration = None;
                panel.export = None;
                panel.layout_export = None;
                panel.binding_preview = None;
                panel.descriptor_probe = None;
                panel.report = None;
                panel.analysis = None;
                if let Some(stop) = panel.stop.as_mut() {
                    if let Some(tx) = stop.take() {
                        let _ = tx.send(());
                    }
                    panel.label = "连接变更，等待在途结果，禁止重发".into();
                } else {
                    panel.generation += 1;
                    panel.label = "连接变更，旧授权失效，请重新核对".into();
                }
                cx.notify();
            });
        }));
        panel.label = format!("等待一条本机请求 · {port}");
        let daemon_port = self.model.read(cx).port;
        panel.grid = None;
        panel.package = None;
        let paths = self.settings.read(cx).assist_import_paths(cx);
        let task = tokio::spawn(async move {
            let intent = Intent::listen(port).await?.bind_config(daemon_port).await?;
            let package = if intent.capability() == "workbench.portable_package" {
                if let Some((source, target)) = paths {
                    tokio::task::spawn_blocking(move || {
                        openape_desktop_source::assist_package::prepare_portable_package_import(
                            &source, &target,
                        )
                    })
                    .await
                    .ok()
                    .and_then(Result::ok)
                } else {
                    None
                }
            } else {
                None
            };
            Ok::<_, String>((intent, package))
        });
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
                    Ok(Ok((intent,package))) => {
                        let summary = intent.summary();
                        let capability = intent.capability();
                        if capability == "session.operation_history" {
                            panel.history_snapshot = Some(HistorySnapshot::capture(&panel.safety));
                        }
                        let report = intent.is_report();
                        let analysis = intent.is_analysis();
                        let mut parameters = Vec::new();
                        let mut approval = None;
                        let mut analysis_approval = None;
                        let mut calibration = None;
                        let mut label = summary.clone();
                        let mut failure = None;
                        if capability=="workbench.portable_package"{
                            if let Some(frozen)=package{
                                let p=frozen.preview();
                                label=format!("导入 {:?} v{} · {} 文件 · {} → {} · SHA-256 {}",p.purpose,p.format_version,p.file_count,frozen.package_path().display(),frozen.target_path().display(),p.package_sha256);
                                parameters.push(Parameter::new("sha256",p.package_sha256.clone()));
                                panel.package=Some(frozen);
                            }else{failure=Some("请在邀请前选择有效便携包和独立空目标，清空重映射".into());}
                        }
                        if intent.grid_request().is_some(){
                            match view.form.read(cx).assist_local_snapshot(cx){
                                Ok(snapshot) if snapshot.grid_state.is_some()=>panel.grid=Some(snapshot),
                                _=>failure=Some("当前没有可操作的主通道网格".into())
                            }
                        }
                        if let Some(channel) = intent.selection_channel() {
                            let form = match channel {
                                "A" => Some(view.form.clone()),
                                "B" => view.second_form.clone(),
                                _ => None,
                            };
                            if let Some(form) = form {
                                let input = form.read(cx).selection_input(cx);
                                let data = &view.model.read(cx).data;
                                match data.all_page_calibrations(channel) {
                                    Ok(symbols) if !symbols.is_empty() => {
                                        let names = symbols.join(" ");
                                        label =
                                            format!("{summary} · {} 项 · {names}", symbols.len());
                                        parameters.push(Parameter::new("channel", channel));
                                        parameters.push(Parameter::new("symbols", names));
                                        panel.selection = Some((form, input));
                                    }
                                    Ok(_) => failure = Some("各页均无标定选量".into()),
                                    Err(error) => failure = Some(error),
                                }
                            } else {
                                failure = Some("指定标定通道不可用".into());
                            }
                        }
                        if let Some((number, time_us)) = intent.marker_preview() {
                            let model = view.model.read(cx);
                            panel.marker_context = marker_context(model, number, time_us);
                            if panel.marker_context.is_none()
                                || view.view == WorkspaceView::Calibration
                                || model.data.chart_hidden()
                                || !super::curve::marker_range(model)
                                    .is_some_and(|(start, end)| (start..=end).contains(&time_us))
                            {
                                failure = Some("当前图表不可见、标记不唯一或超出数据范围".into());
                            }
                        }
                        let snapshot=if let Some(apply)=intent.config_operation(){
                            Some(view.settings.read(cx).transaction_snapshot(apply,cx))
                        }else{
                            intent.settings_request().map(|request|view.settings.read(cx).control_snapshot(request,cx))
                        };
                        if let Some(result)=snapshot{
                            match result{
                                Ok(snapshot)=>{
                                    if let Some(text)=snapshot.draft(){
                                        label.push_str(&format!(" · 本机草稿 {} 字节，请核对配置窗口",text.len()));
                                        parameters.push(Parameter::new("draft_bytes",text.len().to_string()));
                                    }
                                    panel.control=Some(snapshot);
                                }
                                Err(e)=>failure=Some(e),
                            }
                        }
                        if let Some(op)=intent.recording_operation(){
                            match RecordingApproval::capture(view.model.read(cx),view.curve.read(cx),op,cx){
                                Err(e)=>failure=Some(e),
                                Ok(snapshot)=>{
                                    if let Some(path)=&snapshot.segment {label.push_str(&format!(" · {}",path.display()));}
                                    else{label.push_str(&format!(" · {} 路 {:?}",snapshot.signals.len(),snapshot.signals));}
                                    panel.recording=Some(snapshot);
                                }
                            }
                        }
                        if intent.is_view() {
                            let model = view.model.read(cx);
                            if model.playback.is_some() {
                                failure = Some("请先退出回放，再申请实时工况操作".into());
                            } else {
                                panel.view_snapshot = Some(
                                    openape_workbench::assisted_view::AssistedViewSnapshot::capture(
                                        &model.data,
                                        view.curve.read(cx).assisted_cursors(),
                                    ),
                                );
                            }
                        }
                        if capability == "workbench.group"
                            || intent.selection_channel().is_some()
                            || intent.marker_preview().is_some()
                        {
                            let data = &view.model.read(cx).data;
                            panel.layout = Some((
                                openape_desktop_source::project::Layout::capture(data),
                                data.chart_hidden(),
                            ));
                        }
                        if capability == "experiment.publish" {
                            panel.experiment = view.archive.read(cx).approval(cx);
                            if let Some((_, digest, path)) = &panel.experiment {
                                label = format!("发布试验归档 · {} · {}", path.display(), digest);
                                parameters.push(Parameter::new("sha256", digest.clone()));
                                parameters.push(Parameter::new(
                                    "destination",
                                    path.display().to_string(),
                                ));
                            } else {
                                failure = Some("请在试验归档中预览材料并填写输出目录".into());
                            }
                        }
                        if capability == "project.publish" {
                            if let Some((prepared, path)) =
                                view.settings.read(cx).prepared_snapshot(cx)
                            {
                                let preview = &prepared.preview;
                                label = format!(
                                    "{} · {} 个文件 · {}",
                                    preview.purpose.label(),
                                    preview.files.len(),
                                    path.display()
                                );
                                parameters.push(Parameter::new(
                                    "destination",
                                    path.display().to_string(),
                                ));
                                panel.export = Some((preview.clone(), path.to_owned()));
                            } else {
                                failure = Some("请先在工程配置中预览导出内容并指定新路径".into());
                            }
                        }
                        if capability == "project.binding_preview" {
                            match (
                                intent.binding_remap(),
                                view.settings.read(cx).binding_preview_snapshot(cx),
                            ) {
                                (Ok(Some(requested)), Some(snapshot))
                                    if requested == snapshot.remap =>
                                {
                                    let counts = snapshot.preview.report.summary();
                                    label = format!(
                                        "共享只读绑定预览 · {} v{} · 已绑定 {} · 缺失 {} · 歧义 {} · 不兼容 {}",
                                        snapshot.preview.purpose.label(),
                                        snapshot.preview.format_version,
                                        counts.bound,
                                        counts.missing,
                                        counts.ambiguous,
                                        counts.incompatible,
                                    );
                                    parameters.push(Parameter::new(
                                        "purpose",
                                        snapshot.preview.purpose.as_str().to_owned(),
                                    ));
                                    parameters.push(Parameter::new(
                                        "format_version",
                                        snapshot.preview.format_version.to_string(),
                                    ));
                                    parameters.push(Parameter::new(
                                        "bound",
                                        counts.bound.to_string(),
                                    ));
                                    parameters.push(Parameter::new(
                                        "missing",
                                        counts.missing.to_string(),
                                    ));
                                    parameters.push(Parameter::new(
                                        "ambiguous",
                                        counts.ambiguous.to_string(),
                                    ));
                                    parameters.push(Parameter::new(
                                        "incompatible",
                                        counts.incompatible.to_string(),
                                    ));
                                    panel.binding_preview = Some(snapshot);
                                }
                                (Err(error), _) => failure = Some(error),
                                _ => {
                                    failure = Some(
                                        "请先在工程配置中按请求映射生成当前绑定预览".into(),
                                    )
                                }
                            }
                        }
                        if capability == "workbench.layout_export" {
                            if let Some((prepared, _)) =
                                view.settings.read(cx).prepared_snapshot(cx)
                            {
                                let preview = &prepared.preview;
                                label = format!(
                                    "共享布局导出脱敏预览 · {} · {} 页 · {} 个文件（不写文件）",
                                    preview.purpose.label(),
                                    preview.pages.len(),
                                    preview.files.len(),
                                );
                                parameters.push(Parameter::new(
                                    "purpose",
                                    preview.purpose.as_str().to_owned(),
                                ));
                                parameters.push(Parameter::new(
                                    "pages",
                                    preview.pages.len().to_string(),
                                ));
                                parameters.push(Parameter::new(
                                    "files",
                                    preview.files.len().to_string(),
                                ));
                                panel.layout_export = Some(preview.clone());
                            } else {
                                failure = Some(
                                    "请先在工程配置中选择新导出目标并生成当前布局导出预览"
                                        .into(),
                                );
                            }
                        }
                        if intent.is_descriptor_probe() {
                            if let Some(snapshot) =
                                view.settings.read(cx).descriptor_probe_snapshot(cx)
                            {
                                let files = snapshot.input.files();
                                label = format!(
                                    "{summary} · {} 份 · 仅内存解析",
                                    files.len()
                                );
                                parameters
                                    .push(Parameter::new("sources", files.len().to_string()));
                                for (index, file) in files.iter().enumerate() {
                                    parameters.push(Parameter::new(
                                        format!("source_{}", index + 1),
                                        format!("{}:{}", file.kind().as_str(), file.sha256()),
                                    ));
                                }
                                panel.descriptor_probe = Some(snapshot);
                            } else {
                                failure = Some(
                                    "请先在工程配置中生成当前描述文件探测快照".into(),
                                );
                            }
                        }
                        if report {
                            match recording_root() {
                                Ok(root) => {
                                    let paths: Vec<PathBuf> = view
                                        .model
                                        .read(cx)
                                        .playback
                                        .as_deref()
                                        .unwrap_or_default()
                                        .iter()
                                        .map(|track| track.path.clone())
                                        .collect();
                                    label = format!("{summary} · 导出 {} 个文件", paths.len());
                                    parameters.push(Parameter::new(
                                        "file_count",
                                        paths.len().to_string(),
                                    ));
                                    parameters.push(Parameter::new(
                                        "files",
                                        paths
                                            .iter()
                                            .map(|path| path.display().to_string())
                                            .collect::<Vec<_>>()
                                            .join("\n"),
                                    ));
                                    parameters
                                        .push(Parameter::new("root", root.display().to_string()));
                                    approval = Some((paths, root));
                                }
                                Err(error) => failure = Some(format!("无法导出报告 · {error}")),
                            }
                        }
                        if analysis {
                            let paths: Vec<PathBuf> = view
                                .model
                                .read(cx)
                                .playback
                                .as_deref()
                                .unwrap_or_default()
                                .iter()
                                .map(|track| track.path.clone())
                                .collect();
                            if paths.is_empty() {
                                failure = Some("请先打开 MF4 回放再申请离线分析".into());
                            } else {
                                label = format!("{summary} · 分析 {} 段回放", paths.len());
                                parameters
                                    .push(Parameter::new("file_count", paths.len().to_string()));
                                analysis_approval = Some(paths);
                            }
                        }
                        if intent.is_calibration_tool() && failure.is_none() {
                            let form = view.form.read(cx);
                            let snapshot = if intent.needs_calibration_snapshot() {
                                match form.assist_calibration_snapshot() {
                                    Ok(snapshot) => Some(snapshot),
                                    Err(error) => {
                                        failure = Some(error);
                                        None
                                    }
                                }
                            } else {
                                None
                            };
                            let selected = if failure.is_none()
                                && intent.uses_calibration_selection()
                            {
                                match form.assist_calibration_selection(cx) {
                                    Ok(selected) => selected,
                                    Err(error) => {
                                        failure = Some(error);
                                        Vec::new()
                                    }
                                }
                            } else {
                                Vec::new()
                            };
                            if failure.is_none() {
                                match intent.calibration_approval(snapshot.as_ref(), &selected) {
                                    Ok((summary, entries)) => {
                                        label = summary;
                                        parameters.extend(entries.into_iter().map(|(name, value)| {
                                            Parameter::new(name, value)
                                        }));
                                        calibration = Some(CalibrationContext { snapshot, selected });
                                    }
                                    Err(error) => failure = Some(error),
                                }
                            }
                        }
                        if let Some(error) = failure {
                            panel.label = error;
                            tokio::spawn(async move {
                                if intent.marker_preview().is_some() {
                                    let _ = intent.marker_unavailable().await;
                                } else {
                                    let _ = intent.reject().await;
                                }
                            });
                        } else if let Err(error) = panel.safety.propose(
                            {
                                let mut request=assist_intent(
                                id,
                                capability,
                                report
                                    || matches!(
                                        capability,
                                        "project.publish" | "experiment.publish"
                                    ),
                                label.clone(),
                                parameters,
                                intent.scalar_change(),
                            );
                                if let Some((expected,target))=intent.raw_change(){
                                    for before in &expected.entries{
                                        if let Some(after)=target.entries.iter().find(|item|item.symbol==before.symbol){
                                            let key=DataKey{project:"desktop".into(),source:"mcp".into(),channel:"primary".into(),kind:Kind::Calibration,object:before.symbol.clone()};
                                            request.targets.push(Target::write(key,before.raw_hex.clone(),after.raw_hex.clone()));
                                        }
                                    }
                                }
                                for change in intent.batch_changes() {
                                    let key=DataKey { project:"desktop".into(),source:"mcp".into(),channel:"primary".into(),kind:Kind::Calibration,object:change.symbol.clone() };
                                    request.targets.push(Target::write(key,format!("{:?}",change.expected),format!("{:?}",change.values)));
                                    request.parameters.push(Parameter::new(format!("{}.shape",change.symbol),format!("{:?}",change.shape)));
                                }
                                request
                            },
                            now_ms(),
                        ) {
                            panel.label = format!("未接受 · {error}");
                            tokio::spawn(async move {
                                let _ = intent.reject().await;
                            });
                        } else {
                            panel.label = label;
                            panel.pending = Some(intent);
                            panel.report = approval;
                            panel.analysis = analysis_approval;
                            panel.calibration = calibration;
                        }
                    }
                    Ok(Err(e)) => panel.label = e,
                    Err(e) => panel.label = e.to_string(),
                }
                cx.notify();
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let waiting = this.update(cx, |view, cx| {
                    let panel = &mut view.assist;
                    if panel.generation != id {
                        return false;
                    }
                    let Some(intent) = &panel.pending else {
                        return false;
                    };
                    if !intent.pending_peer_open() {
                        panel.safety.disconnect(now_ms());
                        panel.pending = None;
                        panel.restart = None;
                        panel.restart_guard = None;
                        panel.selection = None;
                        panel.layout = None;
                        panel.calibration = None;
                        panel.report = None;
                        panel.analysis = None;
                        panel.export = None;
                        panel.layout_export = None;
                        panel.binding_preview = None;
                        panel.descriptor_probe = None;
                        panel.marker_context = None;
                        panel.generation += 1;
                        panel.label = "审批连接中断或收到额外数据，未执行，请重新授权".into();
                        cx.notify();
                        return false;
                    }
                    if std::time::Instant::now() >= deadline {
                        view.decide(id, false, None, cx);
                        return false;
                    }
                    true
                });
                if !matches!(waiting, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn decide(
        &mut self,
        id: u64,
        accept: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let panel = &mut self.assist;
        if id != panel.generation {
            return;
        }
        if accept && panel.safety.paused() {
            return;
        }
        let Some(intent) = panel.pending.take() else {
            return;
        };
        let report = panel.report.take();
        let analysis = panel.analysis.take();
        let calibration = panel.calibration.take();
        let binding_preview = panel.binding_preview.take();
        let descriptor_probe = panel.descriptor_probe.take();
        let layout_export = panel.layout_export.take();
        let _ = panel.safety.resume(&human(), now_ms());
        let now = now_ms();
        let operation = OperationId::new(id);
        let mut restart = panel.restart.take();
        let mut accept = accept
            && restart
                .as_mut()
                .is_some_and(|watch| matches!(watch.has_changed(), Ok(false)));
        let mut failure = None;
        let package = panel.package.take();
        let grid = panel.grid.take();
        let grid_window = window.as_ref().map(|w| w.window_handle());
        if accept
            && intent.capability() == "workbench.portable_package"
            && !package
                .as_ref()
                .zip(self.settings.read(cx).assist_import_paths(cx))
                .is_some_and(|(p, (source, target))| {
                    p.package_path() == source && p.target_path() == target
                })
        {
            accept = false;
            failure = Some("工程包或目标路径已变化，请重新邀请".into());
        }
        let secondary = self
            .model
            .read(cx)
            .secondary
            .as_ref()
            .map(|m| m.read(cx).port);
        if accept && intent.capability() == "session.dual_channel" && secondary.is_none() {
            accept = false;
            failure = Some("工作台尚未启用独立 B 通道".into());
        }
        if accept
            && matches!(
                intent.capability(),
                "calibration.page_set"
                    | "session.ecu_unlock"
                    | "session.write_lease"
                    | "session.interactive_lease"
                    | "script.host_runtime"
                    | "calibration.raw_write"
                    | "calibration.dataset_restore"
                    | "script.intent_write"
            )
            && self
                .settings
                .read(cx)
                .transaction_snapshot(false, cx)
                .is_err()
        {
            accept = false;
            failure = Some("设备操作权限、设置或录制状态不允许该请求".into());
        }
        let mut transaction = None;
        if accept && let Some(apply) = intent.config_operation() {
            let current = self.settings.read(cx).transaction_snapshot(apply, cx);
            if let (Some(approved), Ok(current)) = (&panel.control, current)
                && approved == &current
            {
                transaction = Some(approved.draft().map(str::to_owned));
            } else {
                accept = false;
                failure = Some("设置、权限或配置草稿已变化，请重新审批".into());
            }
        }
        let mut report_execution = None;
        let mut analysis_execution = None;
        let mut publish = None;
        let mut experiment = None;
        let mut binding_preview_execution = None;
        let mut descriptor_probe_execution = None;
        let mut layout_export_execution = None;
        if accept && intent.capability() == "experiment.publish" {
            experiment = panel.experiment.take().and_then(|snapshot| {
                self.archive
                    .update(cx, |archive, cx| archive.take_approved(&snapshot, cx))
                    .map(|prepared| (prepared, snapshot.2))
            });
            if experiment.is_none() {
                accept = false;
                failure = Some("试验归档预览或路径已变化，请重新确认".into());
            }
        }
        let layout = panel.layout.take();
        let selection = panel.selection.take();
        if accept
            && intent.capability() == "workbench.group"
            && layout
                .as_ref()
                .is_none_or(|(_, hidden)| *hidden != self.model.read(cx).data.chart_hidden())
        {
            accept = false;
            failure = Some("图表状态已变化，请重新确认".into());
        }
        if accept && intent.capability() == "project.publish" {
            match (
                panel.export.take(),
                self.settings.read(cx).prepared_snapshot(cx),
            ) {
                (Some((preview, path)), Some((prepared, now)))
                    if path == now && preview == prepared.preview =>
                {
                    publish = Some((prepared.clone(), path))
                }
                _ => {
                    accept = false;
                    failure = Some("导出清单或目标已变化，请重新预览".into());
                }
            }
        }
        if accept && intent.capability() == "project.binding_preview" {
            let requested = intent.binding_remap().ok().flatten();
            let current = self.settings.read(cx).binding_preview_snapshot(cx);
            match binding_preview {
                Some(approved)
                    if binding_preview_is_approved(
                        &approved,
                        current.as_ref(),
                        requested.as_ref(),
                    ) =>
                {
                    binding_preview_execution = Some(approved);
                }
                _ => {
                    accept = false;
                    failure = Some("绑定预览、映射或本机定义已变化，请重新生成预览".into());
                }
            }
        }
        if accept && intent.is_descriptor_probe() {
            let current = self.settings.read(cx).descriptor_probe_snapshot(cx);
            match descriptor_probe {
                Some(approved) if descriptor_probe_is_approved(&approved, current.as_ref()) => {
                    descriptor_probe_execution = Some(approved.input);
                }
                _ => {
                    accept = false;
                    failure =
                        Some("描述文件快照、工程目录或配置草稿已变化，请重新生成并确认".into());
                }
            }
        }
        if accept && intent.capability() == "workbench.layout_export" {
            let current = self
                .settings
                .read(cx)
                .prepared_snapshot(cx)
                .map(|(prepared, _)| prepared.preview.clone());
            match layout_export {
                Some(approved) if current.as_ref() == Some(&approved) => {
                    layout_export_execution = Some(
                        openape_desktop_source::layout_export::LayoutExportPreview::from_export(
                            &approved,
                        ),
                    );
                }
                _ => {
                    accept = false;
                    failure = Some("布局导出预览或当前选择已变化，请重新生成并确认".into());
                }
            }
        }
        if accept && intent.is_report() {
            match report {
                Some((paths, root)) => {
                    let current: Vec<PathBuf> = self
                        .model
                        .read(cx)
                        .playback
                        .as_deref()
                        .unwrap_or_default()
                        .iter()
                        .map(|track| track.path.clone())
                        .collect();
                    let root_now = recording_root();
                    if current != paths || root_now.as_ref().ok() != Some(&root) {
                        failure = Some("报告文件列表已变化，请重新确认".into());
                        accept = false;
                    } else {
                        report_execution = Some((paths, root));
                    }
                }
                None => {
                    failure = Some("缺少报告审批文件列表".into());
                    accept = false;
                }
            }
        }
        if accept && intent.is_analysis() {
            match analysis {
                Some(paths) => {
                    let current: Vec<PathBuf> = self
                        .model
                        .read(cx)
                        .playback
                        .as_deref()
                        .unwrap_or_default()
                        .iter()
                        .map(|track| track.path.clone())
                        .collect();
                    if current != paths {
                        failure = Some("分析回放列表已变化，请重新确认".into());
                        accept = false;
                    } else {
                        analysis_execution = Some(paths);
                    }
                }
                None => {
                    failure = Some("缺少分析审批文件列表".into());
                    accept = false;
                }
            }
        }
        let mut calibration_snapshot = None;
        let mut calibration_selected = Vec::new();
        let mut calibration_editor = None;
        let mut calibration_approval: Option<CalibrationApproval> = None;
        if accept && intent.is_calibration_tool() {
            if let Some(context) = calibration.as_ref() {
                let form = self.form.read(cx);
                let snapshot = if intent.needs_calibration_snapshot() {
                    match form.assist_calibration_snapshot() {
                        Ok(snapshot) => Some(snapshot),
                        Err(error) => {
                            accept = false;
                            failure = Some(error);
                            None
                        }
                    }
                } else {
                    None
                };
                if accept && snapshot.as_ref() != context.snapshot.as_ref() {
                    accept = false;
                    failure = Some("标定草稿或暂存批次已变化，请重新确认".into());
                }
                let selected = if accept && intent.uses_calibration_selection() {
                    match form.assist_calibration_selection(cx) {
                        Ok(selected) => selected,
                        Err(error) => {
                            accept = false;
                            failure = Some(error);
                            Vec::new()
                        }
                    }
                } else {
                    Vec::new()
                };
                if accept && selected != context.selected {
                    accept = false;
                    failure = Some("当前标定选量已变化，请重新确认".into());
                }
                if accept {
                    match intent.calibration_approval(snapshot.as_ref(), &selected) {
                        Ok(_) => {
                            calibration_snapshot = snapshot;
                            calibration_selected = selected;
                        }
                        Err(error) => {
                            accept = false;
                            failure = Some(error);
                        }
                    }
                }
            } else {
                accept = false;
                failure = Some("缺少标定审批快照，请重新确认".into());
            }
        }
        if accept && intent.needs_calibration_editor() {
            calibration_editor = self.form.update(cx, |form, cx| {
                let editor = form.editor.take();
                cx.notify();
                editor
            });
            if calibration_editor.is_none() {
                accept = false;
                failure = Some("MCP_STOP: 标定编辑器忙，需等待当前操作".into());
            }
        }
        if accept && let Err(error) = panel.safety.confirm(&human(), operation, now) {
            failure = Some(format!("无法确认 · {error}"));
            accept = false;
        }
        if accept && intent.is_calibration_tool() {
            let port = self.model.read(cx).port;
            match restart.take() {
                Some(watch) => match intent.approve_calibration(
                    &panel.safety,
                    operation,
                    port,
                    calibration_snapshot.take(),
                    calibration_selected,
                    watch,
                ) {
                    Ok(approval) => calibration_approval = Some(approval),
                    Err(error) => {
                        accept = false;
                        failure = Some(error);
                    }
                },
                None => {
                    accept = false;
                    failure = Some("MCP_STOP: 连接代次已变化，需重新审批".into());
                }
            }
        }
        if accept && let Err(error) = panel.safety.begin_step(operation, now) {
            failure = Some(format!("无法开始 · {error}"));
            accept = false;
        }
        if !accept && let Some(editor) = calibration_editor.take() {
            self.form.update(cx, |form, cx| {
                form.editor = Some(editor);
                cx.notify();
            });
        }
        if !accept && panel.safety.reject(&human(), operation, now).is_err() {
            let _ = panel.safety.cancel(&human(), operation, now);
        }
        let (stop, rx) = oneshot::channel();
        panel.stop = Some(Some(stop));
        let model = self.model.read(cx);
        let commits = if intent.is_script_write() {
            model.script_commits.clone()
        } else {
            model.mcp_commits.clone()
        };
        let intent = intent.with_timed_commits(commits);
        let intent = intent.with_non_success_events(self.model.read(cx).non_success_events.clone());
        let port = self.model.read(cx).port;
        let summary = intent.summary();
        panel.label = failure.unwrap_or_else(|| {
            if accept {
                match &report_execution {
                    Some((paths, _)) => {
                        format!("执行中 · {summary} · 导出 {} 个文件", paths.len())
                    }
                    None if analysis_execution.is_some() => {
                        format!("执行中 · {summary} · 读取离线分析摘要")
                    }
                    None => format!("执行中 · {summary}"),
                }
            } else {
                "拒绝中".into()
            }
        });
        cx.notify();
        let context = panel.marker_context.take();
        let (calibration_editor_tx, calibration_editor_rx): (
            Option<oneshot::Sender<EditorLease>>,
            Option<oneshot::Receiver<EditorLease>>,
        ) = if calibration_editor.is_some() {
            let (tx, rx) = oneshot::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let control = panel.control.take();
        let job = if let Some(snapshot) = panel.history_snapshot.take().filter(|_| accept) {
            if let Some(duration) = intent.history_duration() {
                let (tx, updates) = tokio::sync::mpsc::channel(1);
                let until = std::time::Instant::now() + duration;
                cx.spawn(async move |this, cx| {
                    while !tx.is_closed() && std::time::Instant::now() < until {
                        let Ok(active) = this.update(cx, |view, _| {
                            let panel = &view.assist;
                            if !matches!(panel.stop, Some(Some(_))) {
                                return false;
                            }
                            if let Ok(slot) = tx.try_reserve() {
                                slot.send(HistorySnapshot::capture(&panel.safety));
                            }
                            true
                        }) else {
                            break;
                        };
                        if !active {
                            break;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(250))
                            .await;
                    }
                })
                .detach();
                tokio::spawn(intent.follow_history(snapshot, updates, rx))
            } else {
                tokio::spawn(intent.share_history(snapshot, rx))
            }
        } else if accept
            && (intent.recording_operation().is_some()
                || intent.settings_request().is_some()
                || intent.grid_request().is_some())
        {
            let approved = panel.recording.take();
            let (tx, ready) = oneshot::channel::<(
                Intent,
                oneshot::Receiver<()>,
                oneshot::Sender<tokio::task::JoinHandle<Result<String, String>>>,
            )>();
            cx.spawn(async move |this, cx| {
                let Ok((intent, stop, send)) = ready.await else {
                    return;
                };
                let _ = this.update(cx, |view, cx| {
                    let op = intent.recording_operation();
                    let request = intent.settings_request();
                    let cells = intent
                        .grid_request()
                        .map(|(sheet, cells)| (sheet.to_owned(), cells.to_vec()));
                    let reply = intent.dispatch_desktop(stop, |receipt| {
                        if view.assist.generation != id
                            || !matches!(view.assist.stop, Some(Some(_)))
                            || !restart
                                .as_ref()
                                .is_some_and(|r| matches!(r.has_changed(), Ok(false)))
                        {
                            return Err("MCP_STOP: 已接管或连接代次已更换".into());
                        }
                        if let Some((sheet, cells)) = cells {
                            let snapshot = grid.ok_or("MCP_STOP: 网格审批已失效")?;
                            let handle = grid_window.ok_or("MCP_STOP: 窗口关闭")?;
                            let result = handle
                                .update(cx, |_, window, cx| {
                                    view.form.update(cx, |form, cx| {
                                        if cells.is_empty() {
                                            form.assist_undo_grid(&snapshot, window, cx)
                                        } else {
                                            form.assist_select_grid_cells(
                                                &snapshot, &sheet, &cells, window, cx,
                                            )
                                        }
                                    })
                                })
                                .map_err(|_| "MCP_STOP: 窗口已关闭")?;
                            let _ = receipt.send(result);
                            return Ok(());
                        }
                        if let (Some(request), Some(snapshot)) = (request, control) {
                            return view.settings.update(cx, |settings, cx| {
                                settings.dispatch_control(request, snapshot, receipt, cx)
                            });
                        }
                        let (Some(op), Some(approved)) = (op, approved) else {
                            return Err("MCP_STOP: 缺少本机审批快照".into());
                        };
                        if RecordingApproval::capture(
                            view.model.read(cx),
                            view.curve.read(cx),
                            op,
                            cx,
                        )
                        .as_ref()
                        .ok()
                            != Some(&approved)
                        {
                            return Err("MCP_STOP: 录制目标、状态或连接已变化".into());
                        }
                        if let Some(path) = approved.segment {
                            view.curve.update(cx, |curve, cx| {
                                curve.open_approved_segment(path, receipt, cx)
                            });
                            return Ok(());
                        }
                        view.model.update(cx, |model, cx| {
                            match op {
                                "start" => {
                                    model.toggle_recording(cx);
                                    if model.recording.is_none() {
                                        return Err("MCP_RECORDING: 无法启动录制".into());
                                    }
                                    let _ = receipt.send(Ok("已启动连续录制".into()));
                                }
                                "pause" | "resume" => {
                                    let rec =
                                        model.recording.as_mut().ok_or("MCP_STOP: 录制已结束")?;
                                    rec.toggle_pause();
                                    model.notice = if rec.paused() {
                                        "录制已暂停，仍在接收"
                                    } else {
                                        "录制中"
                                    }
                                    .into();
                                    let _ = receipt.send(Ok(model.notice.clone()));
                                    cx.notify();
                                }
                                "stop" => model.finish_with_reply(Some(receipt), cx),
                                "single" | "multi" => {
                                    if model.selected().iter().any(|id| {
                                        model.data.history(id).is_none_or(|v| v.is_empty())
                                    }) {
                                        return Err(
                                            "MCP_RECORDING: 等待全部选量有样本后重试".into()
                                        );
                                    }
                                    model.capture_with_reply(Some(receipt), cx);
                                }
                                _ => return Err("MCP_ARGUMENT: 无效录制动作".into()),
                            }
                            Ok(())
                        })
                    });
                    let _ = send.send(tokio::spawn(reply));
                });
            })
            .detach();
            tokio::spawn(async move {
                let (intent, stop) = intent.prepare_view(rx).await?;
                let (send, result) = oneshot::channel();
                tx.send((intent, stop, send))
                    .map_err(|_| "MCP_STOP: 工作台已关闭")?;
                result
                    .await
                    .map_err(|_| "MCP_STOP: 工作台已关闭")?
                    .await
                    .map_err(|_| "MCP_UNKNOWN: 请核对录制状态")?
            })
        } else if let Some(snapshot) = panel
            .view_snapshot
            .take()
            .filter(|_| accept && intent.is_view())
        {
            let (tx, ready) = oneshot::channel::<(
                Intent,
                oneshot::Receiver<()>,
                oneshot::Sender<tokio::task::JoinHandle<Result<String, String>>>,
            )>();
            let mut restart = self.model.read(cx).restart.clone();
            restart.borrow_and_update();
            cx.spawn(async move |this, cx| {
                let Ok((intent, stop, send)) = ready.await else {
                    return;
                };
                let _ = this.update(cx, |view, cx| {
                    if view.assist.generation != id
                        || !matches!(view.assist.stop, Some(Some(_)))
                        || !matches!(restart.has_changed(), Ok(false))
                        || view.model.read(cx).playback.is_some()
                    {
                        let _ = send.send(tokio::spawn(intent.reject()));
                        return;
                    }
                    let mut cursors = view.curve.read(cx).assisted_cursors();
                    let reply = view.model.update(cx, |model, cx| {
                        let range = super::curve::marker_range(model);
                        let reply = intent.apply_view(
                            &mut model.data,
                            &mut cursors,
                            &snapshot,
                            range,
                            stop,
                        );
                        cx.notify();
                        reply
                    });
                    view.curve
                        .update(cx, |curve, cx| curve.set_assisted_cursors(cursors, cx));
                    let _ = send.send(tokio::spawn(reply));
                });
            })
            .detach();
            tokio::spawn(async move {
                let (intent, stop) = intent.prepare_view(rx).await?;
                let (send, result) = oneshot::channel();
                tx.send((intent, stop, send))
                    .map_err(|_| "MCP_STOP: 工作台已关闭")?;
                result
                    .await
                    .map_err(|_| "MCP_STOP: 工作台已关闭")?
                    .await
                    .map_err(|_| "MCP_UNKNOWN: 请检查工作台")?
            })
        } else if accept && intent.marker_preview().is_some() {
            let (tx, ready) = oneshot::channel::<(u64, u64, oneshot::Sender<Result<(), String>>)>();
            let mut restart = self.model.read(cx).restart.clone();
            restart.borrow_and_update();
            cx.spawn(async move |this, cx| {
                let Ok((number, time_us, reply)) = ready.await else {
                    return;
                };
                let result = this
                    .update(cx, |view, cx| {
                        let model = view.model.read(cx);
                        if view.assist.generation != id
                            || !matches!(view.assist.stop, Some(Some(_)))
                            || !matches!(restart.has_changed(), Ok(false))
                            || view.view == WorkspaceView::Calibration
                            || context.is_none()
                            || context != marker_context(model, number, time_us)
                            || layout.is_none_or(|(snapshot, _)| {
                                snapshot
                                    != openape_desktop_source::project::Layout::capture(&model.data)
                            })
                        {
                            return Err("MCP_STOP: 标记或视图已变更，请重新确认".into());
                        }
                        view.curve
                            .update(cx, |curve, cx| curve.preview_approved(number, time_us, cx))
                    })
                    .unwrap_or_else(|_| Err("MCP_STOP: 工作台已关闭".into()));
                let _ = reply.send(result);
            })
            .detach();
            tokio::spawn(intent.apply_marker(rx, move |number, time_us| async move {
                let (reply, result) = oneshot::channel();
                tx.send((number, time_us, reply))
                    .map_err(|_| "MCP_STOP: 工作台已关闭")?;
                result.await.map_err(|_| "MCP_STOP: 工作台已关闭")?
            }))
        } else if let Some((snapshot, _)) = layout.filter(|_| accept) {
            if intent.selection_channel().is_some() {
                self.model.update(cx, |model, cx| {
                    tokio::spawn(intent.apply_selection(
                        &model.data,
                        &snapshot,
                        rx,
                        |_, symbols| {
                            let (form, expected) = selection.ok_or("MCP_STOP: 审批已失效")?;
                            let window = window.ok_or("MCP_STOP: 窗口已关闭")?;
                            form.update(cx, |form, cx| {
                                form.load_selection(&expected, symbols, window, cx)
                            })
                        },
                    ))
                })
            } else {
                self.model.update(cx, |model, cx| {
                    let reply = intent.apply_group(&mut model.data, &snapshot, rx);
                    cx.notify();
                    tokio::spawn(reply)
                })
            }
        } else if let Some(approval) = calibration_approval.filter(|_| accept) {
            tokio::spawn(async move {
                let (editor, result) = intent
                    .apply_calibration(port, approval, calibration_editor, rx)
                    .await;
                if let Some(lease) = editor
                    && let Some(tx) = calibration_editor_tx
                {
                    // 发送失败或接收端已关闭时，未送出的 EditorLease 析构即尝试释放写权。
                    let _ = tx.send(lease);
                }
                result
            })
        } else {
            tokio::spawn(async move {
                if accept {
                    if intent.is_calibration_tool() {
                        return intent.reject().await;
                    }
                    if intent.capability() == "session.dual_channel"
                        && let Some(secondary) = secondary
                    {
                        return intent.query_dual(port, secondary, rx).await;
                    }
                    if let Some(package) = package {
                        return intent.import_package(package, rx).await;
                    }
                    if let Some(draft) = transaction {
                        return intent.commit_config(port, draft, rx).await;
                    }
                    if let Some((prepared, path)) = experiment {
                        return intent.publish_experiment(prepared, path, rx).await;
                    }
                    if let Some((prepared, path)) = publish {
                        return intent.publish(prepared, path, rx).await;
                    }
                    if let Some(approved) = binding_preview_execution {
                        let BindingApprovalSnapshot {
                            package,
                            remap,
                            local,
                            preview,
                        } = approved;
                        return intent
                            .share_binding_preview(package, local, remap, preview, rx)
                            .await;
                    }
                    if let Some(input) = descriptor_probe_execution {
                        return intent.share_descriptor_probe(input, rx).await;
                    }
                    if let Some(preview) = layout_export_execution {
                        return intent.share_layout_export(preview, rx).await;
                    }
                    if let Some((paths, root)) = report_execution {
                        intent.export_report(paths, root, rx).await
                    } else if let Some(paths) = analysis_execution {
                        intent.share_analysis(paths, rx).await
                    } else {
                        intent.approve(port, rx).await
                    }
                } else {
                    intent.reject().await
                }
            })
        };
        cx.spawn(async move |this, cx| {
            let outcome = job.await;
            let mut returned_editor = match calibration_editor_rx {
                Some(rx) => rx.await.ok(),
                None => None,
            };
            let peer_disconnected =
                matches!(&outcome, Ok(Err(error)) if error.starts_with("MCP_DISCONNECTED"));
            let _ = this.update(cx, |view, cx| {
                if let Some(lease) = returned_editor.take() {
                    view.form.update(cx, |form, cx| {
                        form.editor = lease.into_editor();
                        cx.notify();
                    });
                }
                let panel = &mut view.assist;
                panel.stop = None;
                if accept {
                    let now = now_ms();
                    let (result, label) = match outcome {
                        Ok(Ok(s)) => (StepOutcome::Succeeded, s),
                        Ok(Err(error)) if error.starts_with("MCP_STOP") => (
                            StepOutcome::Stopped {
                                detail: error.clone(),
                            },
                            format!("已停止 · {error}"),
                        ),
                        Ok(Err(error)) if unknown_result(&error) => (
                            StepOutcome::Unknown {
                                detail: error.clone(),
                            },
                            format!("结果未知，已闭锁 · {error}"),
                        ),
                        Ok(Err(error)) => (
                            StepOutcome::Failed {
                                detail: error.clone(),
                            },
                            format!("未完成 · {error}"),
                        ),
                        Err(_) => (
                            StepOutcome::Unknown {
                                detail: "任务异常终止，结果未知".into(),
                            },
                            "结果未知，已闭锁，请核对设备与审计".into(),
                        ),
                    };
                    let _ = panel.safety.finish_step(operation, result, now);
                    panel.label = label;
                } else {
                    panel.label = match outcome {
                        Ok(Ok(s)) => s,
                        Ok(Err(e)) => format!("未完成 · {e}"),
                        Err(_) => "结果未知，请核对设备与审计".into(),
                    };
                }
                if peer_disconnected {
                    panel.safety.disconnect(now_ms());
                }
                cx.notify();
            });
            // 窗口关闭或更新失败时，未归还的 EditorLease 在此析构并尝试释放写权。
            drop(returned_editor);
        })
        .detach();
    }

    fn reconcile(&mut self, cx: &mut Context<Self>) {
        let now = now_ms();
        let panel = &mut self.assist;
        let Some(operation) = panel.safety.unresolved_current() else {
            return;
        };
        let result = panel
            .safety
            .reconcile(&human(), operation, Reconcile::Recovered, now);
        panel.label = match result {
            Ok(()) => "已核对，可重新开放".into(),
            Err(error) => format!("核对未完成 · {error}"),
        };
        cx.notify();
    }

    pub(super) fn assist_bar(&self, port: u16, cx: &Context<Self>) -> impl IntoElement {
        use gpui::component::button::Button;
        let panel = &self.assist;
        let id = panel.generation;
        let mut row = h_flex().w_full().gap_2().px_4().child(panel.activity());
        if panel.pending.is_some() {
            row = row
                .child(
                    Button::new("deny-ai").label("拒绝").on_click(
                        cx.listener(move |view, _, _, cx| view.decide(id, false, None, cx)),
                    ),
                )
                .child(
                    Button::new("pause-ai")
                        .label(if panel.safety.paused() {
                            "恢复审批"
                        } else {
                            "暂停审批"
                        })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let panel = &mut view.assist;
                            if panel.generation != id || panel.pending.is_none() {
                                return;
                            }
                            let result = if panel.safety.paused() {
                                panel.safety.resume(&human(), now_ms())
                            } else {
                                panel.safety.pause(&human(), now_ms())
                            };
                            if let Err(e) = result {
                                panel.label = e.to_string();
                            }
                            cx.notify();
                        })),
                );
            if !panel.safety.paused() {
                row = row.child(Button::new("allow-ai").label("确认本次").on_click(
                    cx.listener(move |view, _, window, cx| view.decide(id, true, Some(window), cx)),
                ));
            }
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
                        let _ = panel.safety.takeover(&human(), now_ms());
                        cx.notify();
                    })),
            );
        } else if panel.safety.unresolved_current().is_some() {
            row = row.child(
                Button::new("reconcile-ai")
                    .label("已核对结果")
                    .on_click(cx.listener(|view, _, _, cx| view.reconcile(cx))),
            );
        } else if !panel.reading {
            row = row.child(
                Button::new("invite-ai")
                    .label("允许一次请求")
                    .on_click(cx.listener(move |view, _, _, cx| view.invite(port, cx))),
            );
        }
        if panel.pending.is_some() || panel.waiting.is_some() || panel.stop.is_some() {
            row = row.child(
                Button::new("emergency-ai")
                    .label("紧急停止")
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let panel = &mut view.assist;
                        if panel.generation != id {
                            return;
                        }
                        if let Err(e) = panel.safety.emergency_stop(&human(), now_ms()) {
                            panel.label = e.to_string();
                        } else {
                            if let Some(task) = panel.waiting.take() {
                                task.abort();
                                panel.generation += 1;
                            }
                            if let Some(intent) = panel.pending.take() {
                                tokio::spawn(async move {
                                    let _ = intent.reject().await;
                                });
                            }
                            panel.selection = None;
                            panel.layout = None;
                            panel.calibration = None;
                            panel.report = None;
                            panel.analysis = None;
                            panel.export = None;
                            panel.layout_export = None;
                            panel.binding_preview = None;
                            panel.descriptor_probe = None;
                            panel.restart = None;
                            panel.label = if let Some(stop) = panel.stop.as_mut() {
                                if let Some(tx) = stop.take() {
                                    let _ = tx.send(());
                                }
                                "紧急停止，等待在途操作结果"
                            } else {
                                "已紧急停止，需人工重新授权"
                            }
                            .into();
                        }
                        cx.notify();
                    })),
            );
        }
        let mut status = if let Some(intent) = &panel.pending {
            let mut text = panel.label.clone();
            if let Some(detail) = intent.review_detail() {
                text.push('\n');
                text.push_str(&detail);
            }
            text
        } else {
            panel.label.lines().next().unwrap_or_default().to_owned()
        };
        if let Some(block) = panel.safety.block() {
            let reason = block.to_string();
            if !status.contains(&reason) {
                status = format!("{reason} · {status}");
            }
        }
        let mut row = row.child(
            div()
                .id("assist-status")
                .flex_1()
                .min_w_0()
                .max_h(px(if panel.pending.is_some() { 168. } else { 72. }))
                .overflow_y_scroll()
                .child(status),
        );
        if !panel.safety.audit().is_empty() {
            row = row.child(
                Button::new("assist-history")
                    .label(if panel.history_open {
                        "收起记录"
                    } else {
                        "协作记录"
                    })
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.assist.history_open = !view.assist.history_open;
                        view.assist.history_cursor = None;
                        cx.notify();
                    })),
            );
        }
        let mut bar = v_flex().w_full().child(row);
        if !panel.history_open {
            return bar;
        }
        let page = panel.history_page();
        let mut controls = h_flex()
            .gap_2()
            .px_4()
            .child("本次会话 · 按序号倒序 · 时间为 Unix 毫秒");
        if let Some(first) = page.first()
            && panel
                .safety
                .audit()
                .first()
                .is_some_and(|entry| entry.seq < first.seq)
        {
            let older = first.seq.saturating_sub(1);
            controls = controls.child(
                Button::new("assist-older")
                    .xsmall()
                    .label("更早记录")
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.assist.history_cursor = Some(older);
                        cx.notify();
                    })),
            );
        }
        if panel.history_cursor.is_some() {
            controls = controls.child(
                Button::new("assist-latest")
                    .xsmall()
                    .label("回到最新")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.assist.history_cursor = None;
                        cx.notify();
                    })),
            );
        }
        let mut list = v_flex()
            .id("assist-log")
            .w_full()
            .max_h(px(168.))
            .px_4()
            .overflow_y_scroll();
        for entry in page.iter().rev() {
            let task = entry
                .task
                .map_or_else(|| "会话".into(), |task| format!("任务 #{}", task.get()));
            let line = [
                entry.actor.name.as_str(),
                &entry.channel,
                &entry.capability,
                &entry.summary,
                &entry.detail,
                entry.result.as_deref().unwrap_or_default(),
                entry.diagnostic.as_deref().unwrap_or_default(),
            ]
            .into_iter()
            .filter(|field| !field.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
            list = list.child(div().flex_none().child(format!(
                "#{} · {} · {task} · {line}",
                entry.seq, entry.at_ms
            )));
        }
        bar = bar.child(controls).child(list);
        bar
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Actor, BindingApprovalSnapshot, Link, OperationId, Panel, TaskId, assist_intent,
        binding_preview_is_approved, human,
    };
    use openape_desktop_source::portable::ExportPurpose;
    use openape_desktop_source::project::{BindingPreview, DeviceRemap, LocalCatalog};
    use openape_workbench::takeover::{
        Block, Delivery, ObservedEvent, ObservedKind, OperationClass, StepKind,
    };

    fn observed(seq: u64) -> ObservedEvent {
        ObservedEvent {
            seq,
            at_ms: 100 + seq,
            task: TaskId::new(1),
            operation: OperationId::new(1),
            actor: Actor::ai("mcp"),
            capability: "session.status".into(),
            channel: "主通道".into(),
            summary: "查询状态".into(),
            targets: Vec::new(),
            progress: None,
            kind: ObservedKind::Intent,
        }
    }

    #[test]
    fn approval_identity_and_values_are_independent_of_display_text() {
        let intent = assist_intent(
            7,
            "calibration.scalar_write",
            false,
            "任意展示文案".into(),
            Vec::new(),
            Some(("cal_kp", 1.5, 2.5)),
        );
        let target = &intent.targets[0];
        assert_eq!(target.key.object, "cal_kp");
        assert_eq!(target.before.as_deref(), Some("1.5"));
        assert_eq!(target.after.as_deref(), Some("2.5"));
    }

    fn binding_snapshot(remap: DeviceRemap, digest: &str) -> BindingApprovalSnapshot {
        BindingApprovalSnapshot {
            package: std::path::PathBuf::from("/private/binding-preview.openape"),
            remap,
            local: LocalCatalog::default(),
            preview: BindingPreview {
                purpose: ExportPurpose::SignalProfile,
                format_version: 1,
                package_digest: digest.to_owned(),
                report: Default::default(),
            },
        }
    }

    #[test]
    fn binding_preview_approval_checks_request_and_current_snapshot() {
        let requested = DeviceRemap::parse("旧通道=本地采集", "").expect("映射");
        let approved = binding_snapshot(requested.clone(), "a");
        assert!(binding_preview_is_approved(
            &approved,
            Some(&approved),
            Some(&requested)
        ));

        let changed_request = DeviceRemap::parse("旧通道=另一通道", "").expect("映射");
        assert!(!binding_preview_is_approved(
            &approved,
            Some(&approved),
            Some(&changed_request)
        ));

        let changed_snapshot = binding_snapshot(requested.clone(), "b");
        assert!(!binding_preview_is_approved(
            &approved,
            Some(&changed_snapshot),
            Some(&requested)
        ));
        assert!(!binding_preview_is_approved(
            &approved,
            None,
            Some(&requested)
        ));
    }

    #[test]
    fn binding_preview_intent_is_local_and_gated() {
        let intent = assist_intent(
            11,
            "project.binding_preview",
            false,
            "共享只读绑定预览".into(),
            Vec::new(),
            None,
        );
        assert_eq!(intent.class, OperationClass::Gated);
        assert!(intent.targets.is_empty());
        assert_eq!(intent.steps.len(), 1);
        assert_eq!(intent.steps[0].kind, StepKind::Local);
        assert!(intent.steps[0].label.contains("绑定预览"));
    }

    #[test]
    fn page_comparison_requires_approval_and_tracks_device_change() {
        let intent = assist_intent(
            1,
            "calibration.page_diff",
            false,
            "页比较".into(),
            vec![],
            None,
        );
        assert_eq!(intent.class, OperationClass::Gated);
        assert_eq!(intent.steps[0].kind, StepKind::PageSwitch);
    }

    #[test]
    fn analysis_intent_is_local_and_gated() {
        let intent = assist_intent(
            9,
            "replay.analysis",
            false,
            "读取当前回放的离线分析摘要".into(),
            Vec::new(),
            None,
        );
        assert_eq!(intent.class, OperationClass::Gated);
        assert!(intent.targets.is_empty());
        assert_eq!(intent.steps.len(), 1);
        assert_eq!(intent.steps[0].kind, StepKind::Local);
        assert!(intent.steps[0].label.contains("离线分析"));
    }

    #[test]
    fn history_page_stays_on_audit_sequence_during_new_observations() {
        let mut panel = Panel::default();
        panel.sync(10).expect("连接");
        for seq in 1..=12 {
            assert_eq!(panel.safety.observe(observed(seq)), Delivery::Accepted);
        }
        assert_eq!(panel.history_page().len(), 8);
        panel.history_cursor = Some(panel.history_page()[0].seq - 1);
        let snapshot = panel.history_page().to_vec();
        assert!(!snapshot.is_empty());
        assert_eq!(panel.safety.observe(observed(13)), Delivery::Accepted);
        assert_eq!(panel.history_page(), snapshot);
        panel.history_cursor = None;
        assert_eq!(panel.history_page().last(), panel.safety.audit().last());
        assert!(!panel.safety.ai_authorized());
    }

    #[test]
    fn sync_uses_local_snapshot_without_automatic_authorization() {
        let mut panel = Panel::default();
        panel.sync(10).expect("连接并同步");
        assert_eq!(panel.safety.link(), Link::Connected);
        assert!(panel.safety.synced());
        assert_eq!(panel.safety.last_seq(), None);
        assert_eq!(panel.safety.block(), Some(Block::NotAuthorized));
        assert!(!panel.safety.ai_authorized());

        panel.safety.takeover(&human(), 11).expect("人工接管");
        panel.safety.disconnect(12);
        panel.sync(13).expect("重连并重同步");
        assert_eq!(panel.safety.block(), Some(Block::TakenOver));
        assert!(!panel.safety.ai_authorized());

        panel.safety.authorize_ai(&human(), 14).expect("人工授权");
        assert!(panel.safety.ai_allowed());
        panel.sync(15).expect("已同步连接保持");
        assert!(panel.safety.ai_allowed());
    }

    #[test]
    fn sync_rejects_own_snapshot_after_observed_gap() {
        let mut panel = Panel::default();
        panel.sync(10).expect("连接并同步");
        assert!(matches!(
            panel.safety.observe(observed(2)),
            Delivery::Gap {
                expected: 1,
                got: 2
            }
        ));
        let error = panel.sync(11).expect_err("缺口不得由自身快照解除");
        assert!(error.contains("需要同步快照与历史"), "{error}");
        assert!(!panel.safety.synced());
        assert_eq!(panel.safety.block(), Some(Block::EventGap));
    }

    #[test]
    fn sync_rejects_own_snapshot_while_operation_is_unresolved() {
        let mut panel = Panel::default();
        panel.sync(10).expect("连接并同步");
        panel.safety.authorize_ai(&human(), 11).expect("人工授权");
        panel
            .safety
            .propose(
                assist_intent(
                    1,
                    "calibration.scalar_write",
                    false,
                    "cal_kp 1.5 → 2.5".into(),
                    Vec::new(),
                    Some(("cal_kp", 1.5, 2.5)),
                ),
                12,
            )
            .expect("提交操作");
        panel
            .safety
            .confirm(&human(), OperationId::new(1), 13)
            .expect("人工确认");
        panel
            .safety
            .begin_step(OperationId::new(1), 14)
            .expect("开始写入");
        panel.safety.disconnect(15);
        let error = panel.sync(16).expect_err("未核对状态不得由自身快照解除");
        assert!(error.contains("必须先核对"), "{error}");
        assert!(!panel.safety.synced());
        assert_eq!(panel.safety.unresolved_current(), Some(OperationId::new(1)));
    }

    fn descriptor_snapshot(bytes: &[u8]) -> super::DescriptorApprovalSnapshot {
        use openape_desktop_source::descriptor::{DescriptorFile, DescriptorProbeInput};
        use openape_desktop_source::portable::DependencyKind;
        let file = DescriptorFile::new(DependencyKind::A2l, bytes.to_vec()).expect("描述文件");
        let input = DescriptorProbeInput::new(vec![file]).expect("快照");
        super::DescriptorApprovalSnapshot {
            config: "schema_version = 2".into(),
            base_dir: std::path::PathBuf::from("/private/selected-project"),
            input: std::sync::Arc::new(input),
        }
    }

    #[test]
    fn descriptor_probe_approval_checks_current_snapshot() {
        let approved = descriptor_snapshot(b"ASAP2_VERSION 1 0\n");
        assert!(super::descriptor_probe_is_approved(
            &approved,
            Some(&approved)
        ));

        let recaptured = descriptor_snapshot(b"ASAP2_VERSION 1 0\n");
        assert!(!super::descriptor_probe_is_approved(
            &approved,
            Some(&recaptured)
        ));

        let changed = descriptor_snapshot(b"ASAP2_VERSION 1 1\n");
        assert!(!super::descriptor_probe_is_approved(
            &approved,
            Some(&changed)
        ));
        assert!(!super::descriptor_probe_is_approved(&approved, None));
    }

    #[test]
    fn project_descriptor_probe_intent_is_local_and_gated() {
        let intent = assist_intent(
            12,
            "project.descriptor_probe",
            false,
            "探测已选描述文件内存快照".into(),
            Vec::new(),
            None,
        );
        assert_eq!(intent.class, OperationClass::Gated);
        assert!(intent.targets.is_empty());
        assert_eq!(intent.steps.len(), 1);
        assert_eq!(intent.steps[0].kind, StepKind::Local);
        assert!(intent.steps[0].label.contains("描述文件"));
    }

    #[test]
    fn workbench_layout_export_intent_is_local_and_gated() {
        let intent = assist_intent(
            13,
            "workbench.layout_export",
            false,
            "共享布局导出脱敏预览".into(),
            Vec::new(),
            None,
        );
        assert_eq!(intent.class, OperationClass::Gated);
        assert!(intent.targets.is_empty());
        assert_eq!(intent.steps.len(), 1);
        assert_eq!(intent.steps[0].kind, StepKind::Local);
        assert!(intent.steps[0].label.contains("布局导出"));
    }
}
