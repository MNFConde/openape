//! 标定工具的桌面适配。审批令牌和回环连接的验证由 desktop-source 完成。
use super::*;
use openape_desktop_source::{
    assist::{DispatchFailure, Grant, PreparedTool, ToolFailure, ToolJob, ToolRequest, ToolReview},
    operating_point::Rejection,
    versions::command::Failure,
    workflow_request,
};
use tokio::task::JoinHandle;

impl Workspace {
    pub(super) fn tool_review(&mut self, intent: &Intent, cx: &App) -> Option<ToolReview> {
        let request = intent.tool_request()?;
        let review = intent.review_tool(self.tool_input(&request, cx))?;
        if request.starts_workflow() {
            if self.workflow.invitation.is_some() {
                return None;
            }
            self.workflow.invitation = Some(self.assist.generation);
        }
        Some(review)
    }

    fn tool_input(&self, request: &ToolRequest, cx: &App) -> Option<String> {
        match request {
            ToolRequest::Point(_) => self.operating_point_fingerprint(cx),
            ToolRequest::Versions(_) => self.version_fingerprint(cx),
            ToolRequest::Workflow(
                workflow_request::Request::Query { run_id }
                | workflow_request::Request::Stop { run_id },
            ) => Some(run_id.clone()),
            ToolRequest::Workflow(_) => self.workflow_fingerprint(cx),
        }
    }

    pub(super) fn approved_tool(
        id: u64,
        intent: Intent,
        grant: Option<Grant>,
        review: Option<ToolReview>,
        stop: oneshot::Receiver<()>,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Result<String, DispatchFailure>> + Send + 'static {
        let (send, ready) = oneshot::channel::<(PreparedTool, oneshot::Sender<JoinHandle<_>>)>();
        cx.spawn(async move |this, cx| {
            let Ok((tool, answer)) = ready.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                let live = view.assist.generation == id
                    && matches!(view.assist.stop, Some(Some(_)))
                    && !view.assist.safety.paused();
                let input = live.then(|| view.tool_input(tool.request(), cx)).flatten();
                let reply = tool.apply(input, |request, frozen, peer| {
                    view.run_tool(request, frozen, peer, cx)
                });
                let _ = answer.send(tokio::spawn(reply));
            });
        })
        .detach();
        async move {
            let prepared = intent.prepare_tool(grant, review, stop).await?;
            let (tx, rx) = oneshot::channel();
            send.send((prepared, tx))
                .map_err(|_| DispatchFailure(ToolFailure::Stopped.to_string()))?;
            rx.await
                .map_err(|_| DispatchFailure(ToolFailure::Unknown.to_string()))?
                .await
                .map_err(|_| DispatchFailure(ToolFailure::Unknown.to_string()))?
        }
    }

    fn run_tool(
        &mut self,
        request: &ToolRequest,
        frozen: &str,
        peer: Option<openape_desktop_source::workflow::Peer>,
        cx: &mut Context<Self>,
    ) -> ToolJob {
        let result = match request {
            ToolRequest::Point(request) => {
                self.operating_point_request(request, cx)
                    .map_err(|e| match e {
                        Rejection::Busy | Rejection::Audit | Rejection::Replay => {
                            ToolFailure::Stopped
                        }
                        Rejection::Unknown => ToolFailure::Unknown,
                        Rejection::Stale => ToolFailure::Conflict,
                        _ => ToolFailure::Argument,
                    })
            }
            ToolRequest::Versions(request) => self
                .version_request(
                    request,
                    crate::desktop::version::Origin::Approval(frozen.to_owned()),
                    cx,
                )
                .map_err(|e| match e {
                    Failure::Argument => ToolFailure::Argument,
                    Failure::Changed => ToolFailure::Conflict,
                    Failure::Unknown => ToolFailure::Unknown,
                    _ => ToolFailure::Stopped,
                }),
            ToolRequest::Workflow(action) => {
                self.workflow_peer(peer);
                match self.workflow_request(action, cx) {
                    Ok(_) if request.starts_workflow() => {
                        return self
                            .workflow_watch()
                            .map(ToolJob::Workflow)
                            .unwrap_or(ToolJob::Finished(Err(ToolFailure::Unknown)));
                    }
                    Ok(value) => Ok(value),
                    Err(_) => Err(ToolFailure::Stopped),
                }
            }
        };
        cx.notify();
        ToolJob::Finished(result)
    }
}

impl Panel {
    // 人工无需开启 AI。不能借独立流程清除共享急停或未对账结果。
    pub(in super::super) fn workflow_clear(&self) -> bool {
        !self.safety.emergency_stopped() && self.safety.unresolved_current().is_none()
    }

    pub(in super::super) fn workflow_granted(&self, generation: u64) -> bool {
        self.generation == generation
            && matches!(self.stop, Some(Some(_)))
            && self.safety.ai_allowed()
            && self.safety.current().is_some_and(|op| {
                op.id() == OperationId::new(generation)
                    && op.intent().capability == "calibration.workflow"
                    && op.phase() == Phase::Running
                    && !op.stop_requested()
            })
    }

    // 邀请失效、拒绝或握手失败后，冻结的租约不得留给下一次请求。
    pub(in super::super) fn workflow_pending(&self, generation: u64) -> bool {
        self.generation == generation
            && (self.pending.is_some() || matches!(self.stop, Some(Some(_))))
    }

    pub(super) fn capture_view(
        &mut self,
        intent: &Intent,
        model: &WorkspaceModel,
        cursors: [Option<u64>; 2],
        failure: &mut Option<String>,
    ) {
        if !intent.is_view() {
            return;
        }
        if model.playback.is_some() {
            *failure = Some("请先退出回放，再申请实时工况操作".into());
        } else {
            self.view_snapshot = Some(
                openape_workbench::assisted_view::AssistedViewSnapshot::capture(
                    &model.data,
                    cursors,
                ),
            );
        }
    }
}

impl Workspace {
    pub(super) fn apply_workbench_view(
        id: u64,
        intent: Intent,
        snapshot: openape_workbench::assisted_view::AssistedViewSnapshot,
        restart: tokio::sync::watch::Receiver<()>,
        rx: oneshot::Receiver<()>,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Result<String, DispatchFailure>> + Send + 'static {
        let (tx, ready) = oneshot::channel::<(
            Intent,
            oneshot::Receiver<()>,
            oneshot::Sender<JoinHandle<Result<String, DispatchFailure>>>,
        )>();
        let mut restart = restart;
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
                    let _ = send.send(tokio::spawn(async move {
                        intent.reject().await.map_err(DispatchFailure)
                    }));
                    return;
                }
                let mut cursors = view.curve.read(cx).assisted_cursors();
                let reply = view.model.update(cx, |model, cx| {
                    let range = super::curve::marker_range(model);
                    let reply =
                        intent.apply_view(&mut model.data, &mut cursors, &snapshot, range, stop);
                    cx.notify();
                    reply
                });
                view.curve
                    .update(cx, |curve, cx| curve.set_assisted_cursors(cursors, cx));
                let _ = send.send(tokio::spawn(
                    async move { reply.await.map_err(DispatchFailure) },
                ));
            });
        })
        .detach();
        async move {
            let (intent, stop) = intent.prepare_view(rx).await.map_err(DispatchFailure)?;
            let (send, result) = oneshot::channel();
            tx.send((intent, stop, send))
                .map_err(|_| DispatchFailure(ToolFailure::Stopped.to_string()))?;
            result
                .await
                .map_err(|_| DispatchFailure(ToolFailure::Stopped.to_string()))?
                .await
                .map_err(|_| DispatchFailure(ToolFailure::Unknown.to_string()))?
        }
    }
}
