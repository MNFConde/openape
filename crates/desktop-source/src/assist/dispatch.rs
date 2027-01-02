//! 桌面审批状态迁移与冻结数据的执行。窗口仅负责交互、提取快照和呈现回执。
use super::{
    Actor, CalibrationApproval, CalibrationSnapshot, Intent, OperationId, Parameter, oneshot,
    takeover,
};
use crate::{
    archive::PreparedExperimentArchive,
    assist_package::PreparedPortablePackageImport,
    descriptor::DescriptorProbeInput,
    layout_export::LayoutExportPreview,
    project::{BindingPreview, DeviceRemap, LocalCatalog, PreparedExport},
};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::watch;

fn operator() -> Actor {
    Actor::human("desktop")
}

/// 审批时的标定快照。选量仅属于本次操作，不能在后续连接上复用。
#[derive(Default)]
pub struct CalibrationContext {
    /// 编辑器中已读的值和定义。
    pub snapshot: Option<CalibrationSnapshot>,
    /// 本次允许访问的对象。
    pub selected: Vec<String>,
}

/// 进入步骤前的拒绝原因。
#[derive(Debug)]
pub enum Refusal {
    /// 请求已失效，或不是当前展示的一条意图。
    Stale,
    /// 安全状态机拒绝了本次确认或执行。
    Safety(takeover::SafetyError),
    /// 标定快照不再满足审批条件。
    Calibration(String),
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stale => f.write_str("MCP_STOP: 请求或连接代次已变化，需重新审批"),
            Self::Safety(error) => write!(f, "无法开始 · {error}"),
            Self::Calibration(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for Refusal {}

impl Intent {
    /// 将同一请求的差异、身份和参数交给接管状态机，保留审批号。
    pub fn propose(
        &self,
        safety: &mut takeover::Safety,
        id: u64,
        label: String,
        parameters: Vec<Parameter>,
        now: u64,
    ) -> Result<(), takeover::SafetyError> {
        let operation = OperationId::new(id);
        self.proposal
            .set(operation)
            .map_err(|_| takeover::SafetyError::OperationConflict(operation))?;
        safety.propose(self.operation_intent(id, label, parameters), now)
    }

    /// 人工选择只对当前展示的请求生效。取消、确认失败及快照失效都不得自动恢复。
    pub fn decide(
        &self,
        safety: &mut takeover::Safety,
        decision: Decision,
    ) -> Result<Option<Grant>, Refusal> {
        let operation = decision.operation;
        if self.proposal.get() != Some(&operation) {
            return Err(Refusal::Stale);
        }
        let now = decision.at_ms;
        let accept = decision.accept;
        let outcome = if accept {
            self.begin(safety, decision).map(Some)
        } else {
            Ok(None)
        };
        if (!accept || outcome.is_err()) && safety.reject(&operator(), operation, now).is_err() {
            let _ = safety.cancel(&operator(), operation, now);
        }
        outcome
    }

    fn begin(&self, safety: &mut takeover::Safety, decision: Decision) -> Result<Grant, Refusal> {
        let Decision {
            operation,
            at_ms,
            port,
            calibration,
            restart,
            ..
        } = decision;
        let watch = restart.ok_or(Refusal::Stale)?;
        if !matches!(watch.has_changed(), Ok(false))
            || !self.pending_peer_open()
            || self.received.elapsed() >= std::time::Duration::from_secs(30)
            || safety.current().is_none_or(|current| {
                current.id() != operation || current.intent().capability != self.capability()
            })
        {
            return Err(Refusal::Stale);
        }
        safety
            .confirm(&operator(), operation, at_ms)
            .map_err(Refusal::Safety)?;
        let approval = if self.is_calibration_tool() {
            Some(
                self.approve_calibration(
                    safety,
                    operation,
                    port,
                    calibration.snapshot,
                    calibration.selected,
                    watch.clone(),
                )
                .map_err(Refusal::Calibration)?,
            )
        } else {
            None
        };
        safety
            .begin_step(operation, at_ms)
            .map_err(Refusal::Safety)?;
        Ok(Grant {
            operation,
            port,
            request: Arc::clone(&self.proposal),
            restart: watch,
            calibration: approval,
        })
    }
}

/// 一次批准只能消费在同一个回环请求和连接代次上，不能构造、复制或序列化。
pub struct Grant {
    operation: OperationId,
    port: u16,
    request: Arc<std::sync::OnceLock<OperationId>>,
    restart: watch::Receiver<()>,
    calibration: Option<CalibrationApproval>,
}
impl Grant {
    /// 取出与当前操作和编辑器快照绑定的标定许可。
    pub fn take_calibration(&mut self) -> Option<CalibrationApproval> {
        self.calibration.take()
    }

    pub(super) fn matches(&self, intent: &Intent) -> bool {
        Arc::ptr_eq(&self.request, &intent.proposal)
            && self.request.get() == Some(&self.operation)
            && matches!(self.restart.has_changed(), Ok(false))
    }
}

/// 确认时采集的短期上下文。业务层复核连接代次及操作号。
pub struct Decision {
    /// 当前操作。
    pub operation: OperationId,
    /// 用户点击时的时标。
    pub at_ms: u64,
    /// 用户批准并且视图快照仍有效。
    pub accept: bool,
    /// 当前设备服务端口。
    pub port: u16,
    /// 标定当前选量。
    pub calibration: CalibrationContext,
    /// 邀请时冻结的重启监视器。
    pub restart: Option<watch::Receiver<()>>,
}

/// 绑定预览审批时冻结的本机输入，路径不会随工具回执传出。
#[derive(Clone, PartialEq, Eq)]
pub struct BindingApprovalSnapshot {
    /// 工程包位置。
    pub package: PathBuf,
    /// 人工同意的设备映射。
    pub remap: DeviceRemap,
    /// 当前本机目录。
    pub local: LocalCatalog,
    /// 已展示的预览。
    pub preview: BindingPreview,
}
impl BindingApprovalSnapshot {
    /// 原始请求、已展示快照和当前数据必须完全一致。
    pub fn matches(&self, current: Option<&Self>, requested: Option<&DeviceRemap>) -> bool {
        current == Some(self) && requested == Some(&self.remap)
    }
}

/// 本机执行所需快照。每次只允许一个目标，避免多种草稿同时存在时选错。
#[derive(Default)]
pub struct FrozenInputs {
    /// 临时副通道端口。
    pub secondary: Option<u16>,
    /// 便携包导入快照。
    pub package: Option<PreparedPortablePackageImport>,
    /// 配置事务及可选的替换草稿。
    pub transaction: Option<Option<String>>,
    /// 试验发布。
    pub experiment: Option<(PreparedExperimentArchive, PathBuf)>,
    /// 工程发布。
    pub publish: Option<(PreparedExport, PathBuf)>,
    /// 设备映射预览。
    pub binding: Option<BindingApprovalSnapshot>,
    /// 描述解析输入。
    pub descriptor: Option<Arc<DescriptorProbeInput>>,
    /// 工程布局预览。
    pub layout: Option<LayoutExportPreview>,
    /// 报告输入和输出目录。
    pub report: Option<(Vec<PathBuf>, PathBuf)>,
    /// 离线分析输入。
    pub analysis: Option<Vec<PathBuf>>,
}

impl FrozenInputs {
    fn ambiguous(&self) -> bool {
        [
            self.package.is_some(),
            self.transaction.is_some(),
            self.experiment.is_some(),
            self.publish.is_some(),
            self.binding.is_some(),
            self.descriptor.is_some(),
            self.layout.is_some(),
            self.report.is_some(),
            self.analysis.is_some(),
        ]
        .into_iter()
        .filter(|v| *v)
        .count()
            > 1
    }
}

/// 兼容已有协作接口的返回值，错误在交付边界转换为类型化终态。
#[derive(Debug)]
pub struct DispatchFailure(pub String);

impl Intent {
    /// 只派发已满足人工确认和快照要求的请求。所有 RPC 使用同一父操作。
    pub async fn dispatch(
        self,
        grant: Option<Grant>,
        inputs: FrozenInputs,
        stop: oneshot::Receiver<()>,
    ) -> Result<String, DispatchFailure> {
        let Some(grant) = grant.filter(|grant| grant.matches(&self)) else {
            return self.reject().await.map_err(DispatchFailure);
        };
        if self.is_calibration_tool() || self.tool_request().is_some() || inputs.ambiguous() {
            return self.reject().await.map_err(DispatchFailure);
        }
        let port = grant.port;
        crate::history::approved(grant.operation.get(), async move {
            if self.capability() == "session.dual_channel" {
                return match inputs.secondary {
                    Some(second) => self.query_dual(port, second, stop).await,
                    None => self.reject().await,
                };
            }
            if let Some(package) = inputs.package {
                return self.import_package(package, stop).await;
            }
            if let Some(draft) = inputs.transaction {
                return self.commit_config(port, draft, stop).await;
            }
            if let Some((prepared, path)) = inputs.experiment {
                return self.publish_experiment(prepared, path, stop).await;
            }
            if let Some((prepared, path)) = inputs.publish {
                return self.publish(prepared, path, stop).await;
            }
            if let Some(BindingApprovalSnapshot {
                package,
                remap,
                local,
                preview,
            }) = inputs.binding
            {
                return self
                    .share_binding_preview(package, local, remap, preview, stop)
                    .await;
            }
            if let Some(input) = inputs.descriptor {
                return self.share_descriptor_probe(input, stop).await;
            }
            if let Some(preview) = inputs.layout {
                return self.share_layout_export(preview, stop).await;
            }
            if let Some((paths, root)) = inputs.report {
                return self.export_report(paths, root, stop).await;
            }
            if let Some(paths) = inputs.analysis {
                return self.share_analysis(paths, stop).await;
            }
            self.approve(port, stop).await
        })
        .await
        .map_err(DispatchFailure)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::AsyncWriteExt,
        net::{TcpListener, TcpStream},
    };
    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    async fn request() -> TestResult<(Intent, TcpStream)> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let mut peer = TcpStream::connect(listener.local_addr()?).await?;
        peer.write_all(b"{\"name\":\"session_status\",\"arguments\":{}}\n")
            .await?;
        let intent = Intent::accept(listener).await?;
        Ok((intent, peer))
    }
    fn pending(intent: &Intent) -> TestResult<(takeover::Safety, Decision, watch::Sender<()>)> {
        let mut safety = takeover::Safety::new();
        safety.connect(1);
        safety.sync_local(2)?;
        safety.authorize_ai(&operator(), 3)?;
        intent.propose(&mut safety, 81, "会话状态".into(), vec![], 4)?;
        let (tx, restart) = watch::channel(());
        let decision = Decision {
            operation: OperationId::new(81),
            at_ms: 5,
            accept: true,
            port: 1,
            calibration: CalibrationContext::default(),
            restart: Some(restart),
        };
        Ok((safety, decision, tx))
    }

    #[tokio::test]
    async fn approval_is_single_use_and_cannot_cross_identical_requests_or_restart() -> TestResult {
        let (intent, _peer) = request().await?;
        let (other, _other_peer) = request().await?;
        let (mut safety, decision, restart) = pending(&intent)?;
        assert!(
            intent
                .propose(&mut safety, 82, "同名".into(), vec![], 4)
                .is_err()
        );
        let grant = intent.decide(&mut safety, decision)?.ok_or("缺少许可")?;
        assert!(grant.matches(&intent));
        assert!(!grant.matches(&other));
        restart.send(())?;
        assert!(!grant.matches(&intent));
        let (_sender, stop) = oneshot::channel();
        let reason = intent
            .dispatch(Some(grant), FrozenInputs::default(), stop)
            .await
            .expect_err("代次已变化");
        assert!(reason.0.starts_with("MCP_DENIED"));
        Ok(())
    }
    #[tokio::test]
    async fn pause_denial_takeover_and_restart_never_grant_or_resume() -> TestResult {
        for mode in 0..4 {
            let (intent, _peer) = request().await?;
            let (mut safety, mut decision, restart) = pending(&intent)?;
            match mode {
                0 => decision.accept = false,
                1 => safety.takeover(&operator(), 4)?,
                2 => restart.send(())?,
                _ => safety.pause(&operator(), 4)?,
            }
            assert!(!matches!(intent.decide(&mut safety, decision), Ok(Some(_))));
            if mode == 1 {
                assert!(!safety.ai_allowed());
            }
            if mode == 3 {
                assert!(safety.paused());
            }
            assert!(
                !safety
                    .audit()
                    .iter()
                    .any(|entry| entry.action == takeover::AuditAction::StepStarted)
            );
        }
        Ok(())
    }

    async fn read_finished_feed(peer: TcpStream) -> TestResult {
        use openape_proto::assist_feed::{SubscribeRequest, encode_json_line};
        use tokio::io::{AsyncBufReadExt, BufReader};

        let mut reader = BufReader::new(peer);
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        assert_eq!(line, "OPENAPE-FEED-1\n");
        let subscription = encode_json_line(&SubscribeRequest::new(None), 65536)
            .map_err(|_| "订阅请求编码失败")?;
        reader.get_mut().write_all(&subscription).await?;
        let mut frames = Vec::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 {
                break;
            }
            let frame: serde_json::Value = serde_json::from_str(&line)?;
            frames.push(frame["type"].as_str().ok_or("缺少帧类型")?.to_owned());
        }
        assert_eq!(frames.first().map(String::as_str), Some("snapshot"));
        assert!(frames.iter().any(|kind| kind == "event"));
        assert_eq!(frames.last().map(String::as_str), Some("finished"));
        Ok(())
    }

    #[tokio::test]
    async fn clean_history_feed_delivers_receipt_before_next_invitation() -> TestResult {
        use crate::assist::HistorySnapshot;
        use openape_proto::assist_feed::encode_json_line;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let mut peer = TcpStream::connect(listener.local_addr()?).await?;
        let action = openape_proto::AssistedAction::OperationHistory {
            follow_seconds: Some(5),
        };
        let bytes = encode_json_line(&action, 65536).map_err(|_| "意图编码失败")?;
        peer.write_all(&bytes).await?;
        let intent = Intent::accept(listener).await?;
        let (mut safety, decision, _restart) = pending(&intent)?;
        let operation = decision.operation;
        let initial = HistorySnapshot::capture(&safety);
        let _grant = intent.decide(&mut safety, decision)?.ok_or("缺少许可")?;
        let (intent, receipt) = intent.track();
        let (_stop, rx) = oneshot::channel();
        let (tx, updates) = tokio::sync::mpsc::channel(1);
        tx.send(HistorySnapshot::capture(&safety))
            .await
            .map_err(|_| "更新失败")?;
        drop(tx);
        let server = tokio::spawn(intent.follow_history(initial, updates, rx));
        read_finished_feed(peer).await?;
        let result = server.await??;
        let _ = receipt.finish(&mut safety, operation, true, true, Ok(result), 6);
        assert_eq!(
            safety.operation(operation).ok_or("缺少操作")?.phase(),
            takeover::Phase::Succeeded
        );
        assert_eq!(safety.unresolved_current(), None);
        safety.authorize_ai(&operator(), 7)?;
        let (next, _peer) = request().await?;
        next.propose(&mut safety, 82, "会话状态".into(), vec![], 8)?;
        Ok(())
    }

    #[tokio::test]
    async fn missing_delivery_receipt_never_confirms_the_displayed_success() -> TestResult {
        let (intent, _peer) = request().await?;
        let (mut safety, decision, _restart) = pending(&intent)?;
        let operation = decision.operation;
        let _grant = intent.decide(&mut safety, decision)?.ok_or("缺少许可")?;
        let (intent, receipt) = intent.track();
        drop(intent);
        let _ = receipt.finish(&mut safety, operation, true, false, Ok("已完成".into()), 6);
        assert_eq!(
            safety.operation(operation).ok_or("缺少操作")?.phase(),
            takeover::Phase::ResultUnknown
        );
        Ok(())
    }
}
