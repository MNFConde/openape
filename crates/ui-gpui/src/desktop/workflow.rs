//! 主通道流程。协作只能引用已预检的模板，调参确认仅在本机按钮中产生。
mod authorization;
mod recovery;
mod script_input;
use authorization::{Permit, Ready};
mod view;
use super::*;
use gpui::component::input::InputState;
use openape_desktop_source::workflow::{Peer, RunWatch};
use openape_desktop_source::{
    workflow::{Prepared, Session, Stop, Template, digest},
    workflow_request::Request,
};

pub(super) struct Panel {
    pub(super) open: bool,
    dir: PathBuf,
    input: script_input::Selection,
    fields: Vec<Entity<InputState>>,
    template: Template,
    ready: Option<Ready>,
    permit: Option<Permit>,
    pub(super) invitation: Option<u64>,
    remote_generation: Option<u64>,
    recovery: recovery::Recovery,
    checking: bool,
    applying: bool,
    generation: u64,
    running: bool,
    environment: String,
    session: Option<Session>,
    pub(super) message: String,
    peer: Option<Peer>,
}

#[derive(Debug)]
pub(super) enum WorkflowError {
    Blocked,
    Invalid,
    Busy,
    Stale,
    Missing,
    Disconnected,
}
impl WorkflowError {
    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::Blocked => "WORKFLOW_BLOCKED",
            Self::Invalid => "WORKFLOW_INVALID",
            Self::Busy => "WORKFLOW_BUSY",
            Self::Stale => "WORKFLOW_STALE",
            Self::Missing => "WORKFLOW_NOT_FOUND",
            Self::Disconnected => "WORKFLOW_DISCONNECTED",
        }
    }
}
impl std::fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "模板字段或运行请求无效",
            Self::Blocked => "协作急停或结果待核对，请先处理协作栏阻断",
            Self::Busy => "流程或编辑器忙",
            Self::Stale => "请核对主通道、配置和草稿，先在 F4 释放普通写权，再申请流程授权",
            Self::Missing => "当前运行号不匹配",
            Self::Disconnected => "未绑定持续协作连接，禁止发起",
        })
    }
}
impl std::error::Error for WorkflowError {}

impl Workspace {
    fn environment(&self, cx: &App) -> Option<String> {
        let m = self.model.read(cx);
        if !self.workflow.permits(&m.access)
            || m.taking
            || m.takeover.is_some()
            || m.playback.is_some()
            || m.data.status() != &Status::Live
        {
            return None;
        }
        let settings = self.settings.read(cx);
        if settings.busy() || settings.is_dirty(cx) || m.recording_uses_channel(cx) || m.saving {
            return None;
        }
        let form = self.form.read(cx);
        let grid = form
            .grid
            .as_ref()
            .map(|grid| (grid.assist_state(), grid.preview_changes(cx)));
        Some(digest(&format!(
            "{}|{}|{}|{}|{:?}|{:?}|{grid:?}",
            m.port,
            m.stream_serial,
            m.catalog_revision,
            digest(&settings.draft_text(cx)),
            form.selection_input(cx),
            form.draft.read(cx).value()
        )))
    }

    fn freeze(&self, cx: &App) -> Option<String> {
        if !self.assist.workflow_clear() {
            return None;
        }
        self.workflow.permit.as_ref()?;
        let ready = self.workflow.ready.as_ref()?;
        if !ready.prepared.matches(&ready.editor) || self.environment(cx)? != ready.environment {
            return None;
        }
        Some(digest(&format!(
            "{}|{}",
            ready.prepared.fingerprint(),
            ready.environment
        )))
    }

    // 启动只能绑定这一次冻结。查询、停止由协作入口单独绑定运行号。
    pub(super) fn workflow_fingerprint(&self, cx: &App) -> Option<String> {
        self.freeze(cx)
    }

    // 主控每次批准 start 后绑定该请求的独立连接。任意更新或丢弃发送端均失效。
    pub(super) fn workflow_peer(&mut self, peer: Option<Peer>) {
        self.workflow.peer = peer
    }

    pub(super) fn workflow_watch(&self) -> Option<RunWatch> {
        self.workflow.session.as_ref().map(Session::observer)
    }

    pub(super) fn workflow_request(
        &mut self,
        request: &Request,
        cx: &mut Context<Self>,
    ) -> Result<String, WorkflowError> {
        let peer = if matches!(request, Request::Start { .. }) {
            let peer = self
                .workflow
                .peer
                .take()
                .ok_or(WorkflowError::Disconnected)?;
            if !peer.connected() {
                return Err(WorkflowError::Disconnected);
            }
            Some(peer)
        } else {
            None
        };
        self.workflow_command(request, peer, cx)
    }

    fn workflow_command(
        &mut self,
        request: &Request,
        peer: Option<Peer>,
        cx: &mut Context<Self>,
    ) -> Result<String, WorkflowError> {
        request.validate().map_err(|_| WorkflowError::Invalid)?;
        match request {
            Request::Start {
                template_id,
                revision,
            } => {
                let t = &self.workflow.template;
                if self.workflow.running
                    || peer.is_some() != self.workflow.invitation.is_some()
                    || self
                        .workflow
                        .invitation
                        .is_some_and(|id| !self.assist.workflow_granted(id))
                    || template_id != &t.id
                    || *revision != t.revision
                    || self.freeze(cx).is_none()
                {
                    return Err(WorkflowError::Stale);
                }
                self.launch_workflow(peer, cx)?;
            }
            Request::Query { run_id } | Request::Stop { run_id } => {
                let session = self
                    .workflow
                    .session
                    .as_ref()
                    .filter(|s| &s.progress().run_id == run_id)
                    .ok_or(WorkflowError::Missing)?;
                if matches!(request, Request::Stop { .. }) && self.workflow.running {
                    session.stop(Stop::Denied)
                }
            }
        }
        cx.notify();
        Ok(self
            .workflow
            .session
            .as_ref()
            .ok_or(WorkflowError::Missing)?
            .json())
    }

    fn launch_workflow(
        &mut self,
        peer: Option<Peer>,
        cx: &mut Context<Self>,
    ) -> Result<(), WorkflowError> {
        let Ready {
            prepared,
            editor,
            environment,
        } = self.workflow.ready.take().ok_or(WorkflowError::Stale)?;
        let (session, job) = prepared.launch(editor, peer);
        self.workflow_peer(None);
        self.workflow.remote_generation = self.workflow.invitation.take();
        self.workflow.recovery.last_remote = self.workflow.remote_generation;
        self.workflow.running = true;
        self.workflow.open = true;
        self.workflow.environment = environment;
        self.workflow.message = "测量后请核对写前均值及目标值".into();
        self.workflow.session = Some(session);
        cx.spawn(async move |this, cx| {
            while !job.is_finished() {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if this
                    .update(cx, |view, cx| view.workflow_monitor(cx))
                    .is_err()
                {
                    return;
                }
            }
            let result = job.await;
            let _ = this.update(cx, |view, cx| {
                view.workflow.running = false;
                view.workflow.remote_generation = None;
                view.workflow.permit = None;
                let editor = result.ok().and_then(|lease| lease.into_editor());
                let progress = view.workflow.session.as_ref().map(Session::progress);
                let released = progress.as_ref().is_some_and(|p| p.released == Some(true));
                let receipt = view
                    .workflow
                    .session
                    .as_ref()
                    .and_then(Session::local_receipt)
                    .unwrap_or_default();
                view.return_editor(editor, &receipt, cx);
                view.workflow.message = if !released {
                    "租约归还未核清 · 请核对交互、写权与写入审计，禁止自动重发".into()
                } else if progress.is_some_and(|p| {
                    p.write == openape_desktop_source::workflow::WriteState::Unknown
                }) {
                    "双租约已归还 · 写入结果未知，请先独立对账".into()
                } else {
                    "双租约已归还 · 再次运行须重新授权并核对当前基线".into()
                };
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    pub(super) fn workflow_takeover(&mut self, cx: &mut Context<Self>) {
        self.workflow_interrupt(Stop::Takeover, cx);
    }

    fn workflow_interrupt(&mut self, reason: Stop, cx: &mut Context<Self>) {
        self.workflow.invitation = None;
        self.workflow.generation = self.workflow.generation.wrapping_add(1);
        self.workflow_peer(None);
        if self.workflow.applying {
            self.workflow.applying = false;
            self.workflow.message = "申请已撤销，等待预检结束并核对归还".into();
        } else if let Some(ready) = self.workflow.ready.take() {
            self.return_authorization(ready.editor, reason, cx);
        } else if self.workflow.running
            && let Some(session) = &self.workflow.session
        {
            session.stop(reason);
            self.workflow.message = authorization::stop_message(reason).into();
        }
    }

    pub(super) fn workflow_link(&mut self, cx: &mut Context<Self>) {
        if self.workflow.checking {
            let m = self.model.read(cx);
            if m.taking
                || m.takeover.is_some()
                || m.data.status() != &Status::Live
                || m.playback.is_some()
            {
                self.workflow_interrupt(Stop::Takeover, cx);
            }
        }
        self.workflow_monitor(cx);
        cx.notify();
    }

    pub(super) fn workflow_monitor(&mut self, cx: &mut Context<Self>) {
        if self.workflow.permit.is_none() {
            return;
        }
        if self.workflow.running
            && self.workflow.session.as_ref().is_some_and(|s| {
                matches!(
                    s.progress().phase,
                    Some(
                        openape_desktop_source::workflow::Phase::Evaluated(_)
                            | openape_desktop_source::workflow::Phase::Halted(_)
                    )
                )
            })
        {
            return;
        }
        let m = self.model.read(cx);
        let reason = if !self.assist.workflow_clear()
            || self
                .workflow
                .remote_generation
                .is_some_and(|id| !self.assist.workflow_granted(id))
        {
            Some(Stop::Takeover)
        } else if self
            .workflow
            .invitation
            .is_some_and(|id| !self.assist.workflow_pending(id))
        {
            Some(Stop::Denied)
        } else if m.taking || m.takeover.is_some() {
            Some(Stop::Takeover)
        } else if self.workflow.permit.as_ref().is_some_and(Permit::expired) {
            Some(Stop::Timeout)
        } else if !self.workflow.permits(&m.access) {
            Some(Stop::Disconnected)
        } else if self.workflow.running {
            (self.environment(cx).as_ref() != Some(&self.workflow.environment))
                .then_some(Stop::InvalidInput)
        } else {
            self.freeze(cx).is_none().then_some(Stop::InvalidInput)
        };
        if let Some(reason) = reason {
            self.workflow_interrupt(reason, cx);
        }
    }
}
