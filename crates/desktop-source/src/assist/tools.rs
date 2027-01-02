//! 工作点、版本与试验的本机审批。只接受当前展示的请求和同一代连接。
use super::{AssistedAction, Grant, Intent, oneshot};
use crate::workflow::{self, Peer, Phase, Progress, RunWatch, Stop, WriteState};
use openape_proto::{point_request, version_request, workflow_request};
use std::time::Duration;
use tokio::sync::watch;

// CLI 单帧最多等待 90 秒。预留 10 秒交付在途事务的回执。
const WORKFLOW_DEADLINE: Duration = Duration::from_secs(80);

pub(super) enum PeerFailure {
    Closed,
    Expired,
    Taken,
    Probe,
}

impl std::fmt::Display for PeerFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Closed => "MCP_STOP: 已接管、连接中断或收到额外数据",
            Self::Expired => "MCP_EXPIRED: 已超时，需重新确认",
            Self::Taken => "MCP_STOP: 已接管，未执行",
            Self::Probe => "MCP_STOP: 执行前连接确认失败，未执行，请重新申请",
        })
    }
}

/// 只读的动作参数。路径、设备地址和审批凭据不能由请求指定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolRequest {
    /// 主标定窗口工作点与草稿。
    Point(point_request::Request),
    /// 当前人工选择的版本库。
    Versions(version_request::Request),
    /// 已预检的流程，或已有的运行。
    Workflow(workflow_request::Request),
}

pub(super) fn workflow_step(action: &workflow_request::Request) -> super::Step {
    use super::{Step, StepKind};
    match action {
        workflow_request::Request::Start { .. } => {
            Step::new("仅发起测量，写入须另经人工批准", StepKind::Control)
        }
        workflow_request::Request::Query { .. } => Step::new("查询流程进度", StepKind::Read),
        workflow_request::Request::Stop { .. } => {
            Step::new("请求停止后续步骤，保留在途对账", StepKind::Control)
        }
    }
}

impl ToolRequest {
    /// 启动流程需要持续监视审批连接。单独的调参批准只能来自本机。
    pub fn starts_workflow(&self) -> bool {
        matches!(
            self,
            Self::Workflow(workflow_request::Request::Start { .. })
        )
    }
}

/// 审批前冻结。不可从 JSON 或仅凭相同参数重建。
pub struct ToolReview {
    grant_key: std::sync::Arc<std::sync::OnceLock<super::OperationId>>,
    fingerprint: String,
}

/// 校验后的下一步操作。只能交付给同一个界面一次。
pub struct PreparedTool {
    intent: Intent,
    grant: Grant,
    request: ToolRequest,
    review: ToolReview,
    stop: oneshot::Receiver<()>,
}

/// 业务命令的即时结果或独立进度回执。启动流程后必须等到结果可核对。
pub enum ToolJob {
    /// 一次性本机计算或拒绝。
    Finished(Result<String, ToolFailure>),
    /// 持续验证通信，直到收到流程的最终结果。
    Workflow(RunWatch),
}

/// 只允许业务端构造可公开的错误，避免文件路径、凭据和原始参数外泄。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolFailure {
    /// 输入无效。
    Argument,
    /// 冻结条件发生变化。
    Conflict,
    /// 当前工作台不允许执行。
    Stopped,
    /// 已明确拒绝调参或试验。
    Denied,
    /// 已停止，设备与历史需要核对。
    Unknown,
    /// 已核实执行失败。
    Failed,
}
impl std::fmt::Display for ToolFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Argument => "MCP_ARGUMENT: 请求参数或当前选区无效",
            Self::Conflict => "MCP_CONFLICT: 审批输入已变化，请重新预览",
            Self::Stopped => "MCP_STOP: 当前操作已停止，请在工作台核对条件",
            Self::Denied => "MCP_DENIED: 人工未批准操作",
            Self::Unknown => "MCP_UNKNOWN: 结果待核查，禁止自动重试",
            Self::Failed => "MCP_FAILED: 操作失败，请在工作台核对诊断",
        })
    }
}
impl std::error::Error for ToolFailure {}

impl Intent {
    /// 将新工具投影为有界的本机命令，保留协议中拒绝未知字段的类型。
    pub fn tool_request(&self) -> Option<ToolRequest> {
        Some(match &self.action {
            AssistedAction::CalibrationOperatingPoint { request } => ToolRequest::Point(*request),
            AssistedAction::CalibrationVersions { request } => ToolRequest::Versions(*request),
            AssistedAction::CalibrationWorkflow { request } => {
                ToolRequest::Workflow(request.clone())
            }
            _ => return None,
        })
    }

    /// 在提议前绑定依赖摘要。没有审批输入时不得把空值当作一份有效快照。
    pub fn review_tool(&self, fingerprint: Option<String>) -> Option<ToolReview> {
        self.tool_request()?;
        Some(ToolReview {
            grant_key: self.proposal.clone(),
            fingerprint: fingerprint.filter(|s| !s.is_empty())?,
        })
    }

    /// 人工批准后在原回环连接上往返确认。接管、拒绝、连接变化均不执行。
    pub async fn prepare_tool(
        self,
        grant: Option<Grant>,
        review: Option<ToolReview>,
        stop: oneshot::Receiver<()>,
    ) -> Result<PreparedTool, super::DispatchFailure> {
        let valid = grant.filter(|g| g.matches(&self));
        let bound = review.filter(|s| std::sync::Arc::ptr_eq(&s.grant_key, &self.proposal));
        let (Some(grant), Some(review), Some(request)) = (valid, bound, self.tool_request()) else {
            return Err(super::DispatchFailure(
                self.reject()
                    .await
                    .err()
                    .unwrap_or_else(|| ToolFailure::Denied.to_string()),
            ));
        };
        let (intent, stop) = self
            .prepare_view(stop)
            .await
            .map_err(super::DispatchFailure)?;
        Ok(PreparedTool {
            intent,
            grant,
            request,
            review,
            stop,
        })
    }
}

impl PreparedTool {
    #[cfg(test)]
    pub(crate) fn peer_open(&self) -> bool {
        self.intent.pending_peer_open()
    }

    /// 只读查看待执行请求，供界面重新提取相同的一组输入。
    pub fn request(&self) -> &ToolRequest {
        &self.request
    }

    /// 在当前界面执行回合内重验，不允许在比较快照和应用之间让出执行权。
    pub fn apply(
        mut self,
        fingerprint: Option<String>,
        execute: impl FnOnce(&ToolRequest, &str, Option<Peer>) -> ToolJob,
    ) -> impl Future<Output = Result<String, super::DispatchFailure>> + Send + 'static {
        let (tx, rx) = watch::channel(true);
        let (peer, challenge) = Peer::bind(rx);
        let job = if !self.grant.matches(&self.intent)
            || self.intent.connected(&mut self.stop).is_err()
        {
            ToolJob::Finished(Err(ToolFailure::Stopped))
        } else if fingerprint.as_deref() != Some(self.review.fingerprint.as_str()) {
            ToolJob::Finished(Err(ToolFailure::Conflict))
        } else {
            execute(
                &self.request,
                &self.review.fingerprint,
                self.request.starts_workflow().then_some(peer),
            )
        };
        async move {
            let result = match job {
                ToolJob::Finished(value) => value.map_err(|failure| failure.to_string()),
                ToolJob::Workflow(result) => {
                    self.follow(tx, challenge, result).await.map_err(|e| e.0)
                }
            };
            self.intent
                .reply(result)
                .await
                .map_err(super::DispatchFailure)
        }
    }

    async fn follow(
        &mut self,
        peer: watch::Sender<bool>,
        mut challenge: workflow::Challenge,
        mut run: RunWatch,
    ) -> Result<String, super::DispatchFailure> {
        if !self.request.starts_workflow() {
            run.interrupt(Stop::Denied);
            return Err(super::DispatchFailure(ToolFailure::Stopped.to_string()));
        }
        let mut check = tokio::time::interval(Duration::from_millis(10));
        check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut closed = false;
        let mut confirmed = false;
        loop {
            tokio::select! {
                biased;
                _ = check.tick(), if !closed => {
                    if !self.grant.matches(&self.intent)
                        || self.intent.connection_open(&mut self.stop).is_err()
                        || self.intent.received.elapsed() >= WORKFLOW_DEADLINE
                    {
                        closed = true;
                        run.interrupt(Stop::Disconnected);
                        let _ = peer.send(false);
                    }
                }
                request = &mut challenge, if !closed && !confirmed => {
                    confirmed = true;
                    if let Ok(ack) = request {
                        // 流程只在独立的人工调参审批后发出一次请求。
                        let ok = self.grant.matches(&self.intent)
                            && self.intent.confirm_before(&mut self.stop, WORKFLOW_DEADLINE).await.is_ok()
                            && self.grant.matches(&self.intent)
                            && !run.stopped();
                        let _ = ack.send(ok);
                        if !ok {
                            closed = true;
                            run.interrupt(Stop::Disconnected);
                            let _ = peer.send(false);
                        }
                    }
                }
                // 停止、接管、失联都要等待在途命令、审计和归档的最终状态。
                progress = run.wait() => return outcome(&progress),
            }
        }
    }
}

fn outcome(progress: &Progress) -> Result<String, super::DispatchFailure> {
    if progress.released != Some(true) {
        return Err(super::DispatchFailure(format!(
            "{} · 运行号 {} · 租约归还未核清，请核对写入与持有人",
            ToolFailure::Unknown,
            progress.run_id
        )));
    }
    let result = match (progress.phase, progress.write) {
        (_, WriteState::Unknown | WriteState::InFlight)
        | (Some(Phase::Halted(Stop::Unknown)), _)
        | (None, _) => ToolFailure::Unknown,
        (Some(Phase::Evaluated(_)), WriteState::Committed) if progress.archived == Some(true) => {
            return Ok(serde_json::json!({"status":progress}).to_string());
        }
        (_, WriteState::Committed) => ToolFailure::Unknown,
        (Some(Phase::Halted(Stop::Denied)), _) => ToolFailure::Denied,
        (Some(Phase::Halted(Stop::Failed)), _) => ToolFailure::Failed,
        (Some(Phase::Halted(_)), _) => ToolFailure::Stopped,
        _ => ToolFailure::Unknown,
    };
    Err(super::DispatchFailure(format!(
        "{result} · 运行号 {}",
        progress.run_id
    )))
}
