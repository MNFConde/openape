//! 按域拆分的 gRPC 服务实现。
//!
//! 这里是唯一知道"daemon 有没有真的接管硬件"的地方：接管了就答自己知道的，
//! 没接管才去临时探测。探测会抢设备锁，所以不能无条件做。

use std::sync::Arc;

use openape_assembly::backend::{Backend, default_backend};
use openape_cal_core::adapter::{
    ConfigRevision, ConnectionEpoch, DaemonInstanceId, SourceId, StreamMetadata, TimeOrigin,
};
use openape_cal_core::{Address, ByteLen, SourceMode, Symbol, Variable, VariableTree, hex};
use openape_diag::{
    DetailLevel, Diagnostic, DiagnosticValue, Domain, EncodedDiagnostic, ExecutionState, Fault,
    FaultCode, Metrics, RecoveryState, RetryCondition, Severity, Target, encode_diagnostic,
    encode_diagnostic_with_limit,
};
use openape_proto as proto;
use openape_session::{
    CaptureConfig, DaqCapture, DaqStream, EventStream, Session, SourceRegistry, WriteContext,
};
use openape_xcp::{ConnectInfo, DaqListSpec};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

/// 一条会话与其唯一采集泵。读锁覆盖整条设备命令，写锁用于连接切换。
#[derive(Debug)]
pub struct Link {
    /// 未接管硬件时的空流：客户端照常订阅，只是永远等不到样本。
    idle: Arc<DaqStream>,
    /// 未接管硬件时的事件流：同一条订阅路径，只是永远等不到事件。
    idle_events: EventStream,
    /// 采集与会话共享硬件句柄，最后一个引用释放设备锁。
    capture: Option<DaqCapture>,
    /// 代读命令串行使用会话。
    session: Option<tokio::sync::Mutex<Session>>,
    channel: Option<String>,
    info: Option<ConnectInfo>,
    /// 当前连接对应的来源标识；重连换源后随 Link 一起替换。
    pub(crate) source: SourceId,
    /// 断开前正在使用的 DAQ 列表，供下一次只读重连恢复。
    reconnect_daq: Option<(crate::config::BootConfig, Vec<DaqListSpec>)>,
}
impl Link {
    /// 已接管的通道名。
    pub fn channel(&self) -> Option<&str> {
        self.channel.as_deref()
    }

    /// 统一事件流。采集没开事件流时给空流，订阅路径不分岔。
    pub(crate) fn events(&self) -> &EventStream {
        match self.capture.as_ref().and_then(DaqCapture::events) {
            Some(events) => events,
            None => &self.idle_events,
        }
    }

    /// 建链时从站报告的能力，供 CLI 与 UI 显示。
    pub fn info(&self) -> Option<&ConnectInfo> {
        self.info.as_ref()
    }

    /// 已接管的会话。没有接管时说明 daemon 只是健康检查壳子。
    pub fn session(&self) -> Option<&tokio::sync::Mutex<Session>> {
        self.session.as_ref()
    }

    /// 采集泵。`None` 表示没有在采集。
    pub fn capture(&self) -> Option<&DaqCapture> {
        self.capture.as_ref()
    }

    /// 当前连接对应的来源标识。
    pub(crate) fn source(&self) -> &SourceId {
        &self.source
    }

    /// 上一次断开前保存的活动 DAQ 列表。
    pub(crate) fn reconnect_daq(
        &self,
        config: &crate::config::BootConfig,
    ) -> Option<&[DaqListSpec]> {
        let (saved, lists) = self.reconnect_daq.as_ref()?;
        (saved == config).then_some(lists.as_slice())
    }

    pub(crate) fn invalidate_reconnect(&mut self) {
        self.reconnect_daq = None;
    }

    /// 取会话；没接管硬件时给出可操作的拒绝。
    fn require_session(&self) -> Result<&tokio::sync::Mutex<Session>, Status> {
        self.session.as_ref().ok_or_else(|| {
            Status::failed_precondition(
                "daemon 没有接管通道，无法代做这条命令；直接连设备，或配置通道后调用 Connect",
            )
        })
    }

    pub(crate) async fn exclusive(&self) -> Result<openape_session::tx::Exclusive<'_>, Status> {
        openape_session::tx::Exclusive::acquire(self.require_session()?, self.capture())
            .await
            .map_err(|_| Status::unavailable("采集泵未确认暂停，命令未发送"))
    }

    fn stream(&self) -> &DaqStream {
        match self.capture.as_ref() {
            Some(capture) => capture.stream(),
            None => &self.idle,
        }
    }
    pub(crate) fn report(&self) -> proto::SessionReport {
        proto::SessionReport {
            channel: self.channel().unwrap_or_default().to_owned(),
            linked: self.info.is_some(),
            info: self.info().map(to_connect_info),
            capturing: self.capture().is_some_and(DaqCapture::is_active),
        }
    }
    pub(crate) async fn shutdown(
        &mut self,
        config: &crate::config::BootConfig,
    ) -> Result<(), Status> {
        if let Some(pump) = self.capture.take() {
            pump.shutdown().await;
        }
        if let Some(session) = self.session.as_ref() {
            self.reconnect_daq = session
                .lock()
                .await
                .active_lists()
                .filter(|lists| !lists.is_empty())
                .map(|lists| (config.clone(), lists.to_vec()));
        }
        self.channel = None;
        let linked = self.info.take().is_some();
        if let Some(session) = self.session.take()
            && linked
        {
            session.into_inner().disconnect().await.map_err(to_status)?;
        }
        Ok(())
    }
}

/// 配置事务的进程内状态（M9-02）。
///
/// 只在持有配置锁之后取它：锁序固定为"配置 → 事务"，提交路径全程持有配置写
/// 锁，因此不会有半发布的可见状态。
#[derive(Debug)]
pub struct ConfigTxState {
    /// 提交守卫。版本化配置提交的唯一入口。
    pub(crate) gate: openape_session::CommitGate,
    /// 快照库。状态目录不可用时为 `None`（此时禁止提交）。
    pub(crate) snapshots: Option<openape_session::SnapshotStore>,
    /// 只追加账本。
    pub(crate) ledger: Option<openape_session::ConfigLedger>,
    /// 最近一次成功切换前的有效配置。仅供**当次运行**的显式回滚。
    pub(crate) rollback: Option<crate::config::BootConfig>,
}

impl ConfigTxState {
    /// 新进程里的初始状态：代次 0，摘要是默认配置的摘要。
    pub(crate) fn new(instance: openape_cal_core::adapter::DaemonInstanceId) -> Self {
        use openape_cal_core::adapter::{ConfigRevision, ConnectionEpoch};
        let digest = crate::config::BootConfig::default().digest();
        Self {
            gate: openape_session::CommitGate::new(
                instance,
                ConfigRevision::INITIAL,
                ConnectionEpoch::UNLINKED,
                digest,
            ),
            snapshots: None,
            ledger: None,
            rollback: None,
        }
    }
}

/// daemon 的运行状态。
#[derive(Debug)]
pub struct AppState {
    // 只收管网络响应的搬运任务，不包含设备事务。最后一个状态所有者退出时取消剩余任务。
    streams: std::sync::Mutex<Option<tokio::task::JoinSet<()>>>,
    pub(crate) dbc: Option<Arc<openape_session::DbcBinding>>,
    pub(crate) interaction: crate::interaction::InteractionState,
    pub(crate) leases: tokio::sync::Mutex<openape_session::WriteLeaseBook>,
    pub(crate) cancel_connect: tokio::sync::watch::Sender<()>,
    pub(crate) link: tokio::sync::RwLock<Link>,
    pub(crate) startup: Option<crate::boot::Args>,
    pub(crate) config: tokio::sync::RwLock<crate::config::BootConfig>,
    /// 配置事务状态。锁序：先配置锁，后本锁。
    pub(crate) config_tx: tokio::sync::Mutex<ConfigTxState>,
    // 同步驱动可能在 RPC 取消后仍未返回。探测槽随驱动线程释放。
    pub(crate) probe_slot: std::sync::Arc<tokio::sync::Semaphore>,
    pub(crate) overrides: crate::config::CliOverrides,
    pub(crate) backend_explicit: bool,
    pub(crate) demo: bool,
    pub(crate) paths: (Option<std::path::PathBuf>, Option<std::path::PathBuf>),
    pub(crate) project: tokio::sync::RwLock<Option<openape_assembly::LoadedVariables>>,
    pub(crate) backend: Backend,
    /// 当前工程登记的来源。发放器带着本进程的实例标识；重连沿用同一条来源的
    /// 发放器，代次才会递增。
    pub(crate) sources: Arc<SourceRegistry>,
    /// 当前连接实际用的来源标识。能力查询与订阅都按它核能力；旧单源的事件流
    /// 就是这条来源的流。
    pub(crate) active_source: SourceId,
    metrics: Arc<Metrics>,
    /// 已加载的变量清单。未加载描述文件时为空，界面据此说明原因。
    variables: Option<Arc<proto::VariableList>>,
    /// 变量树。写入按符号查长度、量程与元素类型靠它；界面清单是它的投影。
    tree: Option<Arc<VariableTree>>,
    /// 输入档。两档数值不可混比，页对比要用同一个标记。
    pub(crate) mode: SourceMode,
    /// 写入上下文：审计日志与快照目录。
    write_context: Option<WriteContext>,
    /// 标定批量写事务账本（P3.03）。状态目录可用时才有。
    write_journal: Option<crate::write_tx::WriteTxJournal>,
    /// 最近的故障。只存 `openape_diag::Fault` 的映射结果，不另造类型。
    faults: Arc<std::sync::Mutex<Vec<proto::FaultEvent>>>,
    /// 脚本运行时句柄（M9-03）。没有 `--script` 就是空的。
    pub(crate) script: std::sync::OnceLock<Arc<crate::script::ScriptHandle>>,
}

impl AppState {
    pub(crate) fn spawn_stream(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self
            .streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(tasks) = tasks.as_mut() else { return };
        while let Some(result) = tasks.try_join_next() {
            if let Err(error) = result {
                tracing::warn!(%error, "订阅发送任务异常退出");
            }
        }
        tasks.spawn(task);
    }

    pub(crate) async fn stop_streams(&self) {
        let tasks = self
            .streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(mut tasks) = tasks {
            tasks.shutdown().await;
        }
    }

    /// 只提供健康与指标，不碰硬件。
    pub fn idle(metrics: Arc<Metrics>) -> Self {
        let instance = openape_session::fresh_instance_id();
        let sources = Arc::new(SourceRegistry::new(instance.clone()));
        let metadata = StreamMetadata::new(
            instance.clone(),
            openape_cal_core::adapter::SourceId::legacy_default(),
            ConnectionEpoch::UNLINKED,
            ConfigRevision::INITIAL,
        );
        let source = metadata.source().clone();
        Self {
            metrics,
            backend: default_backend(),
            cancel_connect: tokio::sync::watch::channel(()).0,
            streams: std::sync::Mutex::new(Some(tokio::task::JoinSet::new())),
            interaction: Default::default(),
            leases: Default::default(),
            startup: None,
            link: tokio::sync::RwLock::new(Link {
                idle: Arc::new(DaqStream::new(CaptureConfig::default().capacity)),
                idle_events: EventStream::new(
                    CaptureConfig::default().capacity,
                    metadata,
                    std::time::Instant::now(),
                    TimeOrigin::CaptureStart,
                ),
                capture: None,
                session: None,
                channel: None,
                info: None,
                source,
                reconnect_daq: None,
            }),
            paths: Default::default(),
            config: Default::default(),
            config_tx: tokio::sync::Mutex::new(ConfigTxState::new(instance.clone())),
            probe_slot: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            overrides: Default::default(),
            backend_explicit: false,
            dbc: None,
            demo: false,
            project: Default::default(),
            sources,
            active_source: SourceId::legacy_default(),
            variables: None,
            tree: None,
            mode: SourceMode::ElfOnly,
            write_context: None,
            write_journal: None,
            faults: Arc::new(std::sync::Mutex::new(Vec::new())),
            script: std::sync::OnceLock::new(),
        }
    }

    /// 接管一条通道并开始采集。`capture` 由调用方配好 DAQ 后起；回放
    /// （M5-10）不建链，`info` 为 `None`——界面如实显示未建链。
    ///
    /// 实例标识与来源取采集泵事件流里的那一份：装配侧先建发放器再起泵，
    /// 状态与事件因此不会对不上。
    pub fn with_capture(
        metrics: Arc<Metrics>,
        channel: String,
        session: Session,
        capture: DaqCapture,
        info: Option<ConnectInfo>,
    ) -> Self {
        let metadata = capture
            .events()
            .map(|events| events.metadata().clone())
            .unwrap_or_else(|| {
                StreamMetadata::new(
                    openape_session::fresh_instance_id(),
                    openape_cal_core::adapter::SourceId::legacy_default(),
                    ConnectionEpoch::UNLINKED,
                    ConfigRevision::INITIAL,
                )
            });
        let instance = metadata.instance().clone();
        let sources = Arc::new(SourceRegistry::new(instance.clone()));
        let origin = capture
            .events()
            .map_or(TimeOrigin::CaptureStart, EventStream::origin);
        let source = metadata.source().clone();
        Self {
            metrics,
            backend: default_backend(),
            cancel_connect: tokio::sync::watch::channel(()).0,
            streams: std::sync::Mutex::new(Some(tokio::task::JoinSet::new())),
            interaction: Default::default(),
            leases: Default::default(),
            startup: None,
            link: tokio::sync::RwLock::new(Link {
                idle: Arc::new(DaqStream::new(CaptureConfig::default().capacity)),
                idle_events: EventStream::new(
                    CaptureConfig::default().capacity,
                    metadata,
                    std::time::Instant::now(),
                    origin,
                ),
                capture: Some(capture),
                session: Some(tokio::sync::Mutex::new(session)),
                channel: Some(channel),
                info,
                source,
                reconnect_daq: None,
            }),
            paths: Default::default(),
            config: Default::default(),
            config_tx: tokio::sync::Mutex::new(ConfigTxState::new(instance.clone())),
            probe_slot: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            overrides: Default::default(),
            backend_explicit: false,
            dbc: None,
            demo: false,
            project: Default::default(),
            sources,
            active_source: SourceId::legacy_default(),
            variables: None,
            tree: None,
            mode: SourceMode::ElfOnly,
            write_context: None,
            write_journal: None,
            faults: Arc::new(std::sync::Mutex::new(Vec::new())),
            script: std::sync::OnceLock::new(),
        }
    }

    /// 读取当前连接。持有期间不会切换到另一个设备。
    pub async fn link(&self) -> tokio::sync::RwLockReadGuard<'_, Link> {
        self.link.read().await
    }

    /// 启动时把提交守卫对齐到最终有效配置与建链代次。
    ///
    /// 摘要是配置的身份：启动时不给守卫正确的摘要，第一次提交就会把"同值"误判
    /// 成"有变化"。
    pub fn bind_config(&mut self, config: &crate::config::BootConfig) {
        use openape_cal_core::adapter::{ConfigRevision, ConnectionEpoch};
        let metadata = self.link.get_mut().events().metadata().clone();
        let kept = self
            .config_tx
            .get_mut()
            .gate
            .frozen_reason()
            .map(str::to_owned);
        let mut gate = openape_session::CommitGate::new(
            metadata.instance().clone(),
            ConfigRevision::INITIAL,
            if metadata.epoch() == ConnectionEpoch::UNLINKED {
                ConnectionEpoch::UNLINKED
            } else {
                metadata.epoch()
            },
            config.digest(),
        );
        if let Some(reason) = kept {
            gate.freeze(reason);
        }
        gate.set_linked(self.link.get_mut().info().is_some());
        self.config_tx.get_mut().gate = gate;
    }

    /// 接上状态目录：打开快照库与账本，并跑一遍启动扫描。
    ///
    /// 扫描到未闭合的涉及设备意图时冻结来源——历史不明的配置事务只允许核查、
    /// 停机与授权恢复，不按启动配置推断旧结果。
    pub fn bind_state_dir(
        &mut self,
        dir: &std::path::Path,
    ) -> Result<Vec<openape_session::OpenIntent>, Fault> {
        let snapshots = openape_session::SnapshotStore::open(dir)?;
        self.interaction.bind(dir);
        let ledger = openape_session::ConfigLedger::open(dir)?;
        let pending = crate::adapter_config::scan_on_startup(&snapshots, &ledger)?;
        let journal = crate::write_tx::WriteTxJournal::open(dir)?;
        let audit = openape_session::AuditLog::open(dir)?;
        let pending_writes = journal.scan_pending(&dir.join("snapshots"), &audit)?;
        for pending_write in &pending_writes {
            tracing::warn!(
                tx_id = %pending_write.tx_id,
                actor = %pending_write.actor,
                unrestored = pending_write.unrestored.len(),
                "启动扫描到未闭合的标定写事务：只读上报，禁止自动重试整批"
            );
            for fault in pending_write.faults() {
                self.record_fault(&fault);
            }
        }
        let tx = self.config_tx.get_mut();
        tx.snapshots = Some(snapshots);
        tx.ledger = Some(ledger);
        self.write_journal = Some(journal);
        if let Some(intent) = pending.first() {
            tx.gate.freeze(format!(
                "上一次配置事务 {} 未闭合：须比对快照与独立读回后核查结案",
                intent.operation_id
            ));
        }
        Ok(pending)
    }

    /// 指标出口。
    pub fn metrics(&self) -> &Arc<Metrics> {
        &self.metrics
    }

    /// 本进程的实例标识。启动时新建，重启即换。
    pub fn instance(&self) -> &DaemonInstanceId {
        self.sources.instance()
    }

    /// 当前连接实际用的来源标识。
    pub fn active_source(&self) -> &SourceId {
        &self.active_source
    }

    /// 已加载的变量清单。
    pub fn variables(&self) -> Option<&Arc<proto::VariableList>> {
        self.variables.as_ref()
    }

    /// 最近的故障，按发生顺序。
    pub fn faults(&self) -> Vec<proto::FaultEvent> {
        self.faults
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// 记一条故障。只收 `openape_diag::Fault` 的映射结果——daemon 不自造
    /// 错误类型，否则界面上的故障与日志里的对不上。
    pub fn record_fault(&self, fault: &openape_diag::Fault) {
        const KEEP: usize = 64;
        if let Ok(mut guard) = self.faults.lock() {
            if guard.len() >= KEEP {
                guard.remove(0);
            }
            guard.push(fault_event(fault));
        }
    }

    /// 装上一份变量清单。
    pub fn with_variables(mut self, variables: proto::VariableList) -> Self {
        self.variables = Some(Arc::new(variables));
        self
    }

    /// 装上变量树与输入档。写入按符号查长度、量程与元素类型都靠它。
    pub fn with_tree(mut self, tree: VariableTree, mode: SourceMode) -> Self {
        self.tree = Some(Arc::new(tree));
        self.mode = mode;
        self
    }

    /// 装上写入上下文（审计日志与快照目录）。
    pub fn with_write_context(mut self, context: WriteContext) -> Self {
        self.write_context = Some(context);
        self
    }

    /// 变量树。
    pub fn tree(&self) -> Option<&Arc<VariableTree>> {
        self.tree.as_ref()
    }

    /// 写入上下文。
    pub fn write_context(&self) -> Option<&WriteContext> {
        self.write_context.as_ref()
    }

    /// 标定批量写事务账本。
    pub(crate) fn write_journal(&self) -> Option<&crate::write_tx::WriteTxJournal> {
        self.write_journal.as_ref()
    }

    /// 审计日志记录。
    fn audit_entries(&self, transaction: Option<&str>) -> Result<Vec<proto::AuditEntry>, Fault> {
        let Some(context) = self.write_context.as_ref() else {
            return Ok(Vec::new());
        };
        Ok(context
            .audit()
            .tagged_records()?
            .into_iter()
            .filter(|(id, _)| transaction.is_none() || id.as_deref() == transaction)
            .map(|(_, record)| proto::AuditEntry {
                at: record.at.to_string(),
                actor: record.actor,
                symbol: record.symbol.to_string(),
                address: record.address.to_string(),
                before_hex: spaced_hex(&record.before),
                after_hex: spaced_hex(&record.after),
                mode: mode_label(record.mode).to_owned(),
            })
            .collect())
    }
}

// 到首次切页才布防。提前返回、任务取消或发生 panic 时都不能默认为已恢复。
struct PageRestoreGuard<'a>(Option<&'a crate::interaction::InteractionState>);

impl Drop for PageRestoreGuard<'_> {
    fn drop(&mut self) {
        if let Some(gate) = self.0 {
            gate.quarantine_page();
        }
    }
}

/// 服务实现。
#[derive(Debug, Clone)]
pub struct OpenApeService {
    pub(crate) state: Arc<AppState>,
}

impl OpenApeService {
    /// 包一份状态。
    pub fn new(state: Arc<AppState>) -> Self {
        Self { state }
    }

    /// 执行脚本发来的事务意图（M9-03.04）。
    ///
    /// 这是脚本意图变成设备写入的**唯一**入口，四道复核按顺序落在这里：
    ///
    /// 1. **代次**：`generation` 必须等于配置事务守卫的当前代次，否则拒（旧代次的
    ///    意图不该落到新配置上）；
    /// 2. **写权**：复用既有 `WriteLeaseBook`——令牌无效、过期、被别人接管一律拒，
    ///    拒绝时**零设备调用**；
    /// 3. **工程与地址范围**：工程校验失败、没有变量树、地址上没有长度匹配的
    ///    可写目标，一律拒——明确标成观测量的只读量不能当写目标；
    /// 4. **设备侧执行**：走既有 `tx::Exclusive` 与 `Session::write_one`，快照、
    ///    读回与审计仍由那条路径写，脚本侧不另开一条写路径。
    ///
    /// 失败分类只有两种：能证明没碰设备的算拒收（`Rejected`），其余一律按未确认
    /// 处理（`Unconfirmed`）——脚本重启也不重放。M9-04 的交互租约复核加在本函数
    /// 的写权那一步，不另建绕行路径。
    pub(crate) async fn execute_script_intent(
        &self,
        token: Option<&openape_session::LeaseToken>,
        generation: u64,
        expected_epoch: u64,
        intent: &openape_script::TxIntent,
    ) -> crate::script::IntentOutcome {
        use crate::script::IntentOutcome;
        let reject = |code: &'static str, detail: String| IntentOutcome::Rejected { code, detail };

        // 1. 代次复核。
        let _interaction = match self.state.interaction.script_permit().await {
            Ok(value) => value,
            Err(err) => return reject("interaction_locked", err.message().to_owned()),
        };
        let _config = self.state.config.read().await;
        let revision = self.state.config_tx.lock().await.gate.revision().get();
        if revision != generation {
            return reject(
                "stale_generation",
                format!("意图基于代次 {generation}，当前代次是 {revision}"),
            );
        }
        // 2. 写权复核（复用既有租约簿）。
        let Some(token) = token else {
            return reject(
                "lease_required",
                "脚本没有写权令牌：意图只在持写权的会话下执行".to_owned(),
            );
        };
        let link = self.state.link().await;
        if link.events().metadata().epoch().get() != expected_epoch {
            return reject(
                "stale_epoch",
                "脚本意图来自已结束的连接，必须重新采集".to_owned(),
            );
        }
        // 3. 工程与地址范围。
        let active = self.state.project.read().await;
        if active.as_ref().is_some_and(|project| !project.valid) {
            return reject(
                "project_invalid",
                "工程校验失败，请先修正描述文件".to_owned(),
            );
        }
        let tree = active
            .as_ref()
            .and_then(|project| project.tree.as_ref())
            .or_else(|| self.state.tree().map(Arc::as_ref));
        let Some(tree) = tree else {
            return reject(
                "no_project",
                "没有变量清单，意图地址无从校验：启动 daemon 时给 --elf 或 --a2l".to_owned(),
            );
        };
        let wanted = intent.data.len();
        let target = tree.iter().find(|variable| {
            variable.address().get() as u64 == intent.address
                && variable.byte_len().map(|len| len.get() as usize) == Some(wanted)
                // 明确标成只读观测量的一律不当写目标；仅 ELF 档没有角色语义
                // （`role() == None`），沿用既有 `WriteMemory` 的按地址口径。
                && variable.role() != Some(openape_cal_core::Role::Measurement)
        });
        let Some(target) = target.cloned() else {
            return reject(
                "address_out_of_range",
                format!(
                    "地址 {:#x} 上没有长度 {wanted} 的可写特征量",
                    intent.address
                ),
            );
        };
        let Some(context) = self.state.write_context().cloned() else {
            return reject(
                "no_write_context",
                "daemon 没有写入上下文（未加载描述文件也没给 --state-dir）".to_owned(),
            );
        };
        // 4. 设备侧执行：独占事务 + 既有写入口（快照、读回、审计都在里面）。
        let mut guard = match link.exclusive().await {
            Ok(guard) => guard,
            Err(status) => return reject("busy", status.message().to_owned()),
        };
        let (_lease, actor) = match self.authorize(token.clone()).await {
            Ok(authorized) => authorized,
            Err(status) => return reject("permission_denied", status.message().to_owned()),
        };
        match guard
            .write_one(&target, &intent.data, &context.with_actor(actor))
            .await
        {
            Ok(written) => IntentOutcome::Executed {
                symbol: written.symbol.to_string(),
                address: written.address.get() as u64,
                bytes: written.after.len(),
            },
            Err(fault) => classify_intent_fault(fault),
        }
    }
}

/// 意图执行失败的分类。
///
/// 只有能**证明**没碰设备的失败才当拒收：快照落盘失败、写入长度不符、量程越界
/// 都发生在下发之前。其余（设备无应答、读回不符、审计落盘失败、任何传输层错误）
/// 一律按未确认——设备可能已经改了，重放会把值改回去。
fn classify_intent_fault(fault: openape_diag::Fault) -> crate::script::IntentOutcome {
    use openape_diag::Domain;
    use openape_session::seq as session_seq;
    let code = fault.code();
    let before_device = code.domain() == Domain::Session
        && matches!(
            code.get().saturating_sub(Domain::Session.code_base()),
            session_seq::SNAPSHOT | session_seq::WRITE_LEN | session_seq::RANGE
        );
    let detail = fault.to_string();
    if before_device {
        crate::script::IntentOutcome::Rejected {
            code: "pre_device_failure",
            detail,
        }
    } else {
        crate::script::IntentOutcome::Unconfirmed { detail }
    }
}

#[tonic::async_trait]
impl proto::session_server::Session for OpenApeService {
    async fn list_channels(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::ListChannelsResponse>, Status> {
        self.state.interaction.check()?;
        let mut response = Response::new(proto::ListChannelsResponse {
            channels: self.state.backend.enumerate(),
        });
        let capability = if self.state.backend.supports_enumeration() {
            "supported"
        } else {
            "unsupported"
        };
        response.metadata_mut().insert(
            "openape-enumeration",
            tonic::metadata::MetadataValue::from_static(capability),
        );
        Ok(response)
    }

    async fn probe_channel(
        &self,
        request: Request<proto::ProbeChannelRequest>,
    ) -> Result<Response<proto::ChannelProbe>, Status> {
        let link = self.state.link().await;
        let channel = request.into_inner().channel;
        if link.channel() == Some(channel.as_str()) {
            // 已接管：答自己知道的，再去抢一次锁必然撞锁。
            if let Some(session) = link.session() {
                let guard = session.lock().await;
                // 原生协议来源没有帧总线，也就没有通道能力可报：明确拒绝，
                // 不编造一个 CAN 能力出来，也不退回去重新开一遍硬件。
                let (Some(backend), Some(capabilities)) = (guard.backend(), guard.capabilities())
                else {
                    return Err(Status::failed_precondition(format!(
                        "已接管的会话 {channel} 没有原始帧总线，报不出通道能力"
                    )));
                };
                return Ok(Response::new(proto::ChannelProbe {
                    channel,
                    backend: backend.to_owned(),
                    capabilities: Some(proto::BusCapabilities {
                        classic_can: capabilities.classic_can(),
                        can_fd: capabilities.can_fd(),
                        hardware_timestamp: capabilities.hardware_timestamp,
                    }),
                }));
            }
        }
        self.state.interaction.check()?;
        let probe = self.state.backend.probe(&channel).map_err(to_status)?;
        Ok(Response::new(proto::ChannelProbe {
            channel: probe.channel,
            backend: probe.backend.to_owned(),
            capabilities: Some(proto::BusCapabilities {
                classic_can: probe.capabilities.classic_can(),
                can_fd: probe.capabilities.can_fd(),
                hardware_timestamp: probe.capabilities.hardware_timestamp,
            }),
        }))
    }

    async fn read_memory(
        &self,
        request: Request<proto::ReadRequest>,
    ) -> Result<Response<proto::ReadResponse>, Status> {
        let link = self.state.link().await;
        let request = request.into_inner();
        if link.session().is_none() {
            return Err(Status::failed_precondition(
                "daemon 没有接管通道，无法代读；直接连设备或用 CLI 不带 --via-daemon",
            ));
        };
        let address = parse_address(&request.address)?;
        let len = u16::try_from(request.len)
            .ok()
            .and_then(ByteLen::new)
            .ok_or_else(|| Status::invalid_argument(format!("长度 {} 不合法", request.len)))?;

        let mut guard = link.exclusive().await?;
        self.state.interaction.check()?;
        let read = guard.read(address, len).await;
        drop(guard);
        let data = read.map_err(to_status)?;
        let channel = link.channel().unwrap_or_default().to_owned();
        Ok(Response::new(proto::ReadResponse {
            channel,
            address: address.to_string(),
            len: u32::from(len.get()),
            data_hex: data
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<Vec<_>>()
                .join(" "),
        }))
    }

    async fn get_session(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::SessionReport>, Status> {
        Ok(Response::new(self.state.link().await.report()))
    }

    async fn health(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::HealthStatus>, Status> {
        Ok(Response::new(proto::HealthStatus {
            ok: true,
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }))
    }
}

#[tonic::async_trait]
impl proto::project_server::Project for OpenApeService {
    async fn list_variables(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::VariableList>, Status> {
        if let Some(project) = self.state.project.read().await.as_ref() {
            return Ok(Response::new(project.list.clone()));
        }
        let list = match self.state.variables() {
            Some(list) => (**list).clone(),
            None => proto::VariableList {
                variables: Vec::new(),
                notes: Vec::new(),
                loaded: false,
            },
        };
        Ok(Response::new(list))
    }

    async fn list_faults(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::FaultList>, Status> {
        Ok(Response::new(proto::FaultList {
            faults: self.state.faults(),
        }))
    }
}

#[tonic::async_trait]
impl proto::metrics_server::Metrics for OpenApeService {
    async fn get_metrics(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::MetricsSnapshot>, Status> {
        let snapshot = self.state.metrics().snapshot();
        Ok(Response::new(proto::MetricsSnapshot {
            daq_fps: snapshot.daq_fps,
            daq_frames_total: snapshot.daq_frames_total,
            dropped_frames_total: snapshot.dropped_frames_total,
            latency_p50_us: snapshot.latency_p50_us,
            latency_p99_us: snapshot.latency_p99_us,
            latency_samples: snapshot.latency_samples,
            queue_depth: snapshot.queue_depth,
            rss_bytes: snapshot.rss_bytes,
        }))
    }
}

#[tonic::async_trait]
impl proto::recording_server::Recording for OpenApeService {
    type StreamSamplesStream = ReceiverStream<Result<proto::DaqSample, Status>>;

    /// 离线重开（M5-05）：把 daemon 主机侧的一份 MF4 按点推给客户端。
    ///
    /// 读文件与解列是阻塞 IO，进 `spawn_blocking`；可错部分全部在这个
    /// 任务里做完——错误以 `Status` 交回 async 侧，流建立前就失败，客户端
    /// 拿到的是明确的错误而不是空流。推流在 async 侧做，客户端断开即停。
    async fn open_recording(
        &self,
        request: Request<proto::RecordingRequest>,
    ) -> Result<Response<Self::OpenRecordingStream>, Status> {
        let request = request.into_inner();
        if request.path.trim().is_empty() {
            return Err(Status::invalid_argument(
                "给一个录制文件路径（MF4），离线重开才有数据可推",
            ));
        }
        let path = std::path::PathBuf::from(request.path.trim());
        let channel = request.channel;
        let prepared = tokio::task::spawn_blocking(
            move || -> Result<(Vec<openape_format_mf4::Row>, usize), Status> {
                let reader = openape_format_mf4::Reader::open(&path).map_err(|err| {
                    Status::not_found(format!(
                        "打不开 {}：{err}；确认路径存在且是 openape 录制的 MF4",
                        path.display()
                    ))
                })?;
                if let Err(err) = reader.column(&channel) {
                    // MissingChannel 的文本点名了可用通道，客户端能直接改。
                    return Err(Status::not_found(err.to_string()));
                }
                let rows = reader
                    .rows()
                    .map_err(|err| Status::invalid_argument(err.to_string()))?;
                let index = reader
                    .channel_names()
                    .iter()
                    .position(|name| name == &channel)
                    .ok_or_else(|| {
                        Status::internal(format!("通道 {channel} 在表头里找不到：上面刚验证过存在"))
                    })?;
                Ok((rows, index))
            },
        )
        .await
        .map_err(|err| Status::internal(format!("读录制文件的任务中断：{err}")))?;
        let (rows, index) = prepared?;

        let (tx, rx) = tokio::sync::mpsc::channel(64);
        self.state.spawn_stream(async move {
            for row in rows {
                let point = proto::RecordingPoint {
                    timestamp_us: row.timestamp_us,
                    value: row.values[index],
                };
                if tx.send(Ok(point)).await.is_err() {
                    break;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }

    type OpenRecordingStream = ReceiverStream<Result<proto::RecordingPoint, Status>>;

    async fn stream_samples(
        &self,
        _request: Request<proto::StreamRequest>,
    ) -> Result<Response<Self::StreamSamplesStream>, Status> {
        let link = self.state.link().await;
        let mut reader = link.stream().subscribe();
        let (tx, rx) = tokio::sync::mpsc::channel(32);
        self.state.spawn_stream(async move {
            loop {
                let sample = tokio::select! {
                    biased;
                    () = tx.closed() => break,
                    next = reader.recv() => match next { Some(sample) => sample, None => break },
                };
                let message = proto::DaqSample {
                    pid: u32::from(sample.pid),
                    timestamp_us: sample.timestamp_us,
                    payload: sample.payload,
                };
                // 客户端断开就没必要继续搬：send 失败即退出。
                if tx.send(Ok(message)).await.is_err() {
                    break;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

#[tonic::async_trait]
impl proto::write_server::Write for OpenApeService {
    async fn write_memory(
        &self,
        request: Request<proto::WriteRequest>,
    ) -> Result<Response<proto::WriteResponse>, Status> {
        self.state
            .interaction
            .once("write_memory", request, |request| async move {
                let token = crate::lease::token(&request);
                let link = self.state.link().await;
                let request = request.into_inner();
                let context = self.state.write_context().cloned().ok_or_else(|| {
            Status::failed_precondition(
                "daemon 没有写入上下文（未加载描述文件也没给 --state-dir），无法记录快照与审计",
            )
        })?;
                let address = parse_address(&request.address)?;
                let active = self.state.project.read().await;
                if active.as_ref().is_some_and(|p| !p.valid) {
                    return Err(Status::failed_precondition(
                        "工程校验失败，请先修正描述文件",
                    ));
                }
                let tree = active
                    .as_ref()
                    .and_then(|p| p.tree.as_ref())
                    .or_else(|| self.state.tree().map(Arc::as_ref));
                let (target, data) = resolve_target(tree, &request.symbol, address, &request)?;
                if target.address() != address {
                    return Err(Status::invalid_argument(format!(
                        "符号 {} 在 {address} 上不存在：它记录的首地址是 {}",
                        target.symbol(),
                        target.address()
                    )));
                }

                let mut guard = link.exclusive().await?;
                let (_lease, actor) = self.authorize(token?).await?;
                let written = guard
                    .write_one(&target, &data, &context.with_actor(actor))
                    .await
                    .map_err(to_status)?;
                drop(guard);

                Ok(Response::new(write_response(&link, written)))
            })
            .await
    }

    async fn get_cal_page(
        &self,
        _request: Request<proto::Empty>,
    ) -> Result<Response<proto::CalPageResponse>, Status> {
        let link = self.state.link().await;
        let mut guard = link.exclusive().await?;
        self.state.interaction.check()?;
        let page = guard.cal_page().await.map_err(to_status)?;
        drop(guard);
        let mut response = Response::new(proto::CalPageResponse {
            channel: link.channel().unwrap_or_default().to_owned(),
            page: u32::from(page),
        });
        response.metadata_mut().insert(
            "x-openape-page-guard",
            tonic::metadata::MetadataValue::from_static("expected-v1"),
        );
        response.metadata_mut().insert(
            "x-openape-page-restore",
            tonic::metadata::MetadataValue::from_static("verified-v1"),
        );
        Ok(response)
    }

    async fn set_cal_page(
        &self,
        request: Request<proto::SetCalPageRequest>,
    ) -> Result<Response<proto::CalPageResponse>, Status> {
        let token = crate::lease::token(&request);
        let link = self.state.link().await;
        let expected = request
            .metadata()
            .get("x-openape-expected-page")
            .map(|value| {
                value
                    .to_str()
                    .ok()
                    .and_then(|s| s.parse::<u8>().ok())
                    .ok_or_else(|| Status::invalid_argument("原页无效"))
            })
            .transpose()?;
        let page = u8::try_from(request.into_inner().page)
            .map_err(|_| Status::invalid_argument("页号超出 0..=255"))?;
        let mut guard = link.exclusive().await?;
        let (_lease, _actor) = self.authorize(token?).await?;
        if let Some(expected) = expected
            && guard.cal_page().await.map_err(to_status)? != expected
        {
            return Err(Status::aborted("标定页基线已变化，未切换"));
        }
        guard.set_cal_page(page).await.map_err(to_status)?;
        let actual = guard.cal_page().await.map_err(to_status)?;
        drop(guard);
        Ok(Response::new(proto::CalPageResponse {
            channel: link.channel().unwrap_or_default().to_owned(),
            page: u32::from(actual),
        }))
    }

    async fn diff_pages(
        &self,
        request: Request<proto::PageDiffRequest>,
    ) -> Result<Response<proto::PageDiffResponse>, Status> {
        let service = self.clone();
        let permit = request
            .extensions()
            .get::<Arc<crate::interaction::Permit>>()
            .cloned();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = async {
                let token = crate::lease::token(&request);
                let link = service.state.link().await;
                let request = request.into_inner();
                let active = service.state.project.read().await;
                if active.as_ref().is_some_and(|p| !p.valid) {
                    return Err(Status::failed_precondition(
                        "工程校验失败，请先修正描述文件",
                    ));
                }
                let tree = active
                    .as_ref()
                    .and_then(|p| p.tree.as_ref())
                    .or_else(|| service.state.tree().map(Arc::as_ref))
                    .ok_or_else(|| {
                        Status::failed_precondition(
                            "没有变量清单，页对比无从取样：启动 daemon 时给 --elf 或 --a2l",
                        )
                    })?;
                let reference = u8::try_from(request.reference_page)
                    .map_err(|_| Status::invalid_argument("参考页号超出 0..=255"))?;
                let working = u8::try_from(request.working_page)
                    .map_err(|_| Status::invalid_argument("工作页号超出 0..=255"))?;
                let mode = active.as_ref().map_or(service.state.mode, |p| p.mode);

                let mut guard = link.exclusive().await?;
                let (_lease, _actor) = service.authorize(token?).await?;
                let original = guard.cal_page().await.map_err(to_status)?;
                // 直到第一次切页前，客户端消失都应撤销请求。下发后由获准的任务独立收尾。
                if sender.is_closed() {
                    return Err(Status::cancelled("页比较已取消"));
                }
                if let Some(permit) = &permit {
                    permit.begin_batch(&service.state.interaction, None)?;
                } else {
                    service.state.interaction.check()?;
                }
                let mut pending = PageRestoreGuard(Some(&service.state.interaction));
                let differences = guard.diff_pages(tree, reference, working, mode).await;
                let restored = guard.set_cal_page(original).await.is_ok()
                    && matches!(guard.cal_page().await, Ok(page) if page == original);
                if let Some(permit) = &permit {
                    permit.finish_batch(differences.is_ok() && restored, !restored);
                }
                if !restored {
                    return Err(Status::data_loss("原标定页恢复未确认，已隔离，请人工核查"));
                }
                pending.0 = None;
                drop(guard);
                let differences = differences.map_err(to_status)?;

                Ok(Response::new(proto::PageDiffResponse {
                    reference_page: u32::from(reference),
                    working_page: u32::from(working),
                    differences: differences
                        .into_iter()
                        .map(|difference| proto::Difference {
                            symbol: difference.symbol().to_string(),
                            address: difference.address().to_string(),
                            reference_hex: difference.left().map_or_else(String::new, spaced_hex),
                            working_hex: difference.right().map_or_else(String::new, spaced_hex),
                            in_reference: difference.left().is_some(),
                            in_working: difference.right().is_some(),
                        })
                        .collect(),
                }))
            }
            .await;
            let _ = sender.send(result);
        });
        receiver
            .await
            .map_err(|_| Status::unknown("页比较中断，须核对当前标定页"))?
    }

    async fn list_audit(
        &self,
        request: Request<proto::Empty>,
    ) -> Result<Response<proto::AuditList>, Status> {
        let filter = request.metadata().get(proto::TRANSACTION_HEADER).cloned();
        let id = filter
            .as_ref()
            .map(|v| {
                v.to_str()
                    .ok()
                    .filter(|s| !s.is_empty() && s.len() <= 128)
                    .ok_or_else(|| Status::invalid_argument("批次编号无效"))
            })
            .transpose()?;
        let mut response = Response::new(proto::AuditList {
            entries: self.state.audit_entries(id).map_err(to_status)?,
        });
        if let Some(value) = filter {
            response
                .metadata_mut()
                .insert(proto::TRANSACTION_HEADER, value);
        }
        Ok(response)
    }

    async fn unlock(
        &self,
        request: Request<proto::Empty>,
    ) -> Result<Response<proto::UnlockResponse>, Status> {
        let token = crate::lease::token(&request);
        let link = self.state.link().await;
        let mut guard = link.exclusive().await?;
        let (_lease, _actor) = self.authorize(token?).await?;
        guard.unlock().await.map_err(to_status)?;
        drop(guard);
        Ok(Response::new(proto::UnlockResponse {
            channel: link.channel().unwrap_or_default().to_owned(),
        }))
    }
}

/// 会话层的建链信息转成契约类型。
fn to_connect_info(info: &ConnectInfo) -> proto::ConnectInfo {
    proto::ConnectInfo {
        resource: u32::from(info.resource),
        comm_mode_basic: u32::from(info.comm_mode_basic),
        max_cto: u32::from(info.max_cto),
        max_dto: u32::from(info.max_dto),
        protocol_version: info
            .protocol_version
            .map(|(major, minor)| proto::ProtocolVersion {
                major: u32::from(major),
                minor: u32::from(minor),
            }),
        transport_version: info
            .transport_version
            .map(|(major, minor)| proto::ProtocolVersion {
                major: u32::from(major),
                minor: u32::from(minor),
            }),
    }
}

/// 地址从字符串解析。十六进制带 `0x` 前缀，也接受纯十进制。
fn parse_address(raw: &str) -> Result<Address, Status> {
    let trimmed = raw.trim();
    let digits = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"));
    let parsed = match digits {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => trimmed.parse::<u32>(),
    };
    parsed
        .map(Address::new)
        .map_err(|_| Status::invalid_argument(format!("地址 {raw} 不是 32 位整数")))
}

/// 十六进制字节串。空格可有可无，`0x` 前缀不接受——那是地址的写法。
fn parse_hex_bytes(raw: &str) -> Result<Vec<u8>, Status> {
    let compact: String = raw.chars().filter(|ch| !ch.is_whitespace()).collect();
    let bytes = hex::decode(&compact)
        .ok_or_else(|| Status::invalid_argument(format!("数据 {raw:?} 不是十六进制字节串")))?;
    if bytes.is_empty() {
        return Err(Status::invalid_argument(
            "数据为空：写 0 字节不会改变任何东西",
        ));
    }
    Ok(bytes)
}

/// 字节串对外统一写作 `de ad be ef`：与既有 `ReadResponse` 一致。
pub(crate) fn spaced_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// 输入档的对外标记。
fn mode_label(mode: SourceMode) -> &'static str {
    match mode {
        SourceMode::ElfOnly => "elf_only",
        SourceMode::WithA2l => "with_a2l",
    }
}

/// 决定这次写的是哪个变量，并把它变成要发的字节。
///
/// 有清单就按符号查（长度、量程、元素类型都以清单为准）；没有符号时按地址
/// 与长度造一条 `u8` 数组形状的临时变量——那是 raw 写入，量程不校验，界面
/// 会标 `[raw]`。
///
/// 给了物理值时编码也在这里做：换算链只有 `cal_core::value` 一份，界面自己
/// 编字节迟早出现"界面显示 5.0、ECU 里是别的数"。
fn resolve_target(
    tree: Option<&VariableTree>,
    symbol: &str,
    address: Address,
    request: &proto::WriteRequest,
) -> Result<(Variable, Vec<u8>), Status> {
    let named = if symbol.trim().is_empty() {
        None
    } else {
        let symbol = Symbol::new(symbol.trim())
            .ok_or_else(|| Status::invalid_argument(format!("符号 {symbol:?} 不合法")))?;
        let tree = tree.ok_or_else(|| {
            Status::failed_precondition("按符号写需要变量清单：启动 daemon 时给 --elf 或 --a2l")
        })?;
        Some(
            tree.get(&symbol)
                .cloned()
                .ok_or_else(|| Status::invalid_argument(format!("变量清单里没有 {symbol}")))?,
        )
    };

    if let Some(value) = request.value {
        if !request.data_hex.trim().is_empty() {
            return Err(Status::invalid_argument(
                "value 与 data_hex 只能给一个：给两个无法判断以哪个为准",
            ));
        }
        let variable = named.ok_or_else(|| {
            Status::invalid_argument("给 value 需要 symbol：按地址猜元素类型等于猜")
        })?;
        let bytes = openape_cal_core::value::from_physical(
            value,
            variable.elem(),
            variable.byte_order(),
            variable.semantics(),
        )
        .ok_or_else(|| {
            Status::invalid_argument(format!(
                "{value} 编不成 {} 的字节：超出类型范围或换算不可逆",
                variable.symbol()
            ))
        })?;
        return Ok((variable, bytes));
    }

    let data = parse_hex_bytes(&request.data_hex)?;
    let target = match named {
        Some(variable) => variable,
        None => raw_variable(address, data.len())?,
    };
    Ok((target, data))
}

fn raw_variable(address: Address, len: usize) -> Result<Variable, Status> {
    let len_u16 = u16::try_from(len)
        .ok()
        .and_then(ByteLen::new)
        .ok_or_else(|| Status::invalid_argument(format!("长度 {len} 不合法")))?;
    let symbol =
        Symbol::new("raw").ok_or_else(|| Status::invalid_argument("符号不合法".to_owned()))?;
    let dims = u32::from(len_u16.get());
    Variable::new(symbol, address, openape_cal_core::ElemType::U8)
        .with_dims(vec![dims])
        .ok_or_else(|| Status::invalid_argument("长度不合法"))
}

const SESSION_RANGE_CODE: FaultCode =
    FaultCode::from_const(Domain::Session, openape_session::seq::RANGE);
const SESSION_RESTORE_CODE: FaultCode =
    FaultCode::from_const(Domain::Session, openape_session::seq::RESTORE);
const SESSION_WRITE_PREFLIGHT_CODE: FaultCode =
    FaultCode::from_const(Domain::Session, openape_session::seq::WRITE_PREFLIGHT);
const XCP_TIMEOUT_CODE: FaultCode =
    FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::TIMEOUT);
const PUBLIC_FAULT_CONTEXT_KEYS: &[&str] = &[
    "symbol", "field", "channel", "location", "expected", "actual", "physical", "command",
];

fn write_preflight_rejected(mut status: Status) -> Status {
    let diagnostic = Diagnostic::new(
        SESSION_WRITE_PREFLIGHT_CODE,
        Severity::Error,
        status.message().to_owned(),
    )
    .with_target(Target::session("write_batch"))
    .with_execution(ExecutionState::Rejected)
    .with_recovery(RecoveryState::NotRequired)
    .with_suggestion("修正批次请求后重新提交；本次未写入设备")
    .with_retry(RetryCondition::after_condition("修正批次请求后重新提交"));
    attach_diagnostic_metadata(&mut status, &diagnostic, true);
    status
}

/// 把域故障翻成 gRPC 状态。消息带上原始提示，客户端不必再查表。
pub(crate) fn to_status(fault: Fault) -> Status {
    let fault = public_fault(&fault);
    let diagnostic = wire_diagnostic(&fault);
    // Fault 的 Display 已包含提示。限制 UTF-8 字节数，给 gRPC 百分号编码留余量。
    let mut message = fault.to_string();
    if message.len() > 1024 {
        message.truncate(message.floor_char_boundary(1024));
        message.push('…');
    }
    let mut status = Status::failed_precondition(message);
    attach_diagnostic_metadata(&mut status, &diagnostic, true);
    status
}

fn public_context_key(key: &str) -> Option<&'static str> {
    match key {
        "symbol" => Some("symbol"),
        "field" => Some("field"),
        "channel" => Some("channel"),
        "location" => Some("location"),
        "expected" => Some("expected"),
        "actual" => Some("actual"),
        "physical" => Some("physical"),
        "command" => Some("command"),
        _ => None,
    }
}

fn contains_private_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    contains_unix_path(text)
        || [
            "token=",
            "password=",
            "secret=",
            "bearer ",
            "://",
            ":\\",
            "\\\\",
            "/home/",
            "/root/",
            "/tmp/",
            "/mnt/",
            "/users/",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn contains_unix_path(text: &str) -> bool {
    let chars = text.chars().collect::<Vec<_>>();
    chars.iter().enumerate().any(|(index, character)| {
        if *character != '/' {
            return false;
        }
        let boundary = index == 0
            || chars[index - 1].is_whitespace()
            || matches!(
                chars[index - 1],
                ':' | '=' | '(' | '[' | '{' | '"' | '\'' | '<' | '>' | '：' | '（' | '，'
            );
        boundary
            && chars
                .get(index + 1)
                .is_some_and(|value| value.is_alphanumeric() || matches!(*value, '.' | '~'))
    })
}

/// 只重建可公开的旧故障链。非白名单上下文不进入完整载荷，也不参与对象提升。
fn public_fault(fault: &Fault) -> Fault {
    let chain = fault.chain().collect::<Vec<_>>();
    let private: Vec<_> = chain
        .iter()
        .flat_map(|node| node.context_entries())
        .filter_map(|(key, value)| {
            (public_context_key(key).is_none() && !value.is_empty()).then_some(value)
        })
        .collect();
    let sensitive = |text: &str| {
        private.iter().any(|value| text.contains(value)) || contains_private_text(text)
    };
    let mut rebuilt = None;
    for (index, node) in chain.iter().enumerate().rev() {
        let private_context = node
            .context_entries()
            .any(|(key, _)| public_context_key(key).is_none());
        let message = if index == 0 && sensitive(node.message()) {
            "故障含非公开信息，详情已省略"
        } else if index > 0 && (private_context || sensitive(node.message())) {
            "底层原因包含非公开上下文，详情已省略"
        } else {
            node.message()
        };
        let mut safe = Fault::new(node.code(), node.severity(), message);
        for (key, value) in node.context_entries() {
            if let Some(key) = public_context_key(key)
                && !sensitive(value)
            {
                safe = safe.with_context(key, value);
            }
        }
        if let Some(hint) = node.hint().filter(|value| !sensitive(value)) {
            safe = safe.with_hint(hint);
        }
        if let Some(cause) = rebuilt {
            safe = safe.with_cause(cause);
        }
        rebuilt = Some(safe);
    }
    rebuilt.unwrap_or_else(|| Fault::new(fault.code(), fault.severity(), fault.message()))
}

fn wire_diagnostic(fault: &Fault) -> Diagnostic {
    let diagnostic = Diagnostic::from_fault(fault).wire_view(PUBLIC_FAULT_CONTEXT_KEYS);
    with_shared_fault_semantics(fault, diagnostic)
}

fn with_shared_fault_semantics(fault: &Fault, diagnostic: Diagnostic) -> Diagnostic {
    if fault.code() == SESSION_RANGE_CODE {
        let actual = diagnostic
            .actual()
            .cloned()
            .or_else(|| diagnostic.detail("physical").map(DiagnosticValue::text));
        if let (Some(target), Some(actual)) = (diagnostic.target().cloned(), actual) {
            let expected = diagnostic
                .expected()
                .cloned()
                .unwrap_or_else(|| DiagnosticValue::text("对象定义的有效范围"));
            let preset = Diagnostic::out_of_range(
                fault.code(),
                fault.severity(),
                fault.message(),
                target,
                expected,
                actual,
            );
            return preserve_preset_context(preset, &diagnostic);
        }
        return diagnostic
            .with_execution(ExecutionState::Rejected)
            .with_recovery(RecoveryState::NotRequired)
            .with_suggestion("按对象定义的有效范围修正值后重新提交")
            .with_retry(RetryCondition::after_condition(
                "将值调整到允许范围后重新提交",
            ));
    }

    if fault.code() == XCP_TIMEOUT_CODE {
        let target = diagnostic.target().cloned().or_else(|| {
            diagnostic
                .detail("command")
                .map(|command| Target::session("xcp").with_field(command))
        });
        let actual = diagnostic
            .actual()
            .cloned()
            .unwrap_or_else(|| DiagnosticValue::text("等待响应超时，未收到确定回执"));
        let preset = Diagnostic::timeout(
            fault.code(),
            fault.severity(),
            fault.message(),
            target,
            actual,
        );
        return preserve_preset_context(preset, &diagnostic);
    }

    diagnostic
}

fn preserve_preset_context(mut preset: Diagnostic, source: &Diagnostic) -> Diagnostic {
    for suggestion in source.suggestions() {
        preset = preset.with_suggestion(suggestion.clone());
    }
    for cause in source.causes() {
        preset = preset.with_cause(cause.clone());
    }
    for (key, value) in source.details() {
        preset = preset.with_detail(DetailLevel::Summary, key.clone(), || value.clone());
    }
    preset
}

pub(crate) fn attach_diagnostic_metadata(
    status: &mut Status,
    diagnostic: &Diagnostic,
    public_context: bool,
) {
    let encoded = if public_context {
        encode_diagnostic(diagnostic)
    } else {
        encode_diagnostic_with_limit(diagnostic, 0)
    };
    insert_encoded_diagnostic(status.metadata_mut(), &encoded);
}

fn insert_encoded_diagnostic(
    metadata: &mut tonic::metadata::MetadataMap,
    encoded: &EncodedDiagnostic,
) {
    for (key, value) in encoded.headers() {
        if let Ok(value) = tonic::metadata::MetadataValue::try_from(value.to_owned()) {
            metadata.insert(key, value);
        }
    }
    if let Some(payload) = encoded.payload() {
        metadata.insert_bin(
            openape_diag::DIAGNOSTIC_PAYLOAD_HEADER,
            tonic::metadata::MetadataValue::from_bytes(payload),
        );
    }
}

/// 把 `openape_diag::Fault` 映射成契约里的形状。
///
/// 映射而不是另造：界面上的故障要能和日志里的同一条对上，字段偏离一点
/// 就查不下去了。
pub fn fault_event(fault: &openape_diag::Fault) -> proto::FaultEvent {
    proto::FaultEvent {
        code: fault.code().to_string(),
        severity: format!("{:?}", fault.severity()),
        message: fault.message().to_owned(),
        hint: fault.hint().unwrap_or_default().to_owned(),
        occurred_at_us: now_us(),
    }
}

fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_micros() as u64)
        .unwrap_or(0)
}

fn write_response(link: &Link, written: openape_session::Written) -> proto::WriteResponse {
    let (range_checked, range) = match written.range {
        openape_session::RangeVerdict::Within { physical, min, max } => {
            (true, Some(proto::RangeCheck { min, max, physical }))
        }
        openape_session::RangeVerdict::Unchecked => (false, None),
    };
    proto::WriteResponse {
        channel: link.channel().unwrap_or_default().to_owned(),
        symbol: written.symbol.to_string(),
        address: written.address.to_string(),
        before_hex: spaced_hex(&written.before),
        after_hex: spaced_hex(&written.after),
        snapshot_path: written.snapshot.display().to_string(),
        range_checked,
        range,
        audited_at: written.audit.at.to_string(),
        len: u32::try_from(written.after.len()).unwrap_or(u32::MAX),
    }
}

// 编号请求缓存完整回执，重放时恢复相同的批次标识与恢复顺序。
#[derive(Clone, prost::Message)]
struct BatchReceipt {
    #[prost(message, required, tag = "1")]
    result: proto::BatchWriteResult,
    #[prost(string, tag = "2")]
    transaction: String,
    #[prost(bytes, tag = "3")]
    recovery: Vec<u8>,
    #[prost(uint64, optional, tag = "4")]
    readback_us: Option<u64>,
    #[prost(string, repeated, tag = "5")]
    public_unrestored: Vec<String>,
    // 仅缓存已脱敏的故障，重放使用首次处理时的语义。
    #[prost(bytes, tag = "6")]
    failure_diagnostic: Vec<u8>,
}

fn public_unrestored_items(entries: &[String], inputs: &[(Variable, Vec<u8>)]) -> Vec<String> {
    let prefixes = inputs
        .iter()
        .map(|(target, _)| format!("{} @ {}", target.symbol(), target.address()))
        .collect::<Vec<_>>();
    entries
        .iter()
        .map(|entry| {
            prefixes
                .iter()
                .find(|prefix| {
                    entry.as_str() == prefix.as_str()
                        || entry
                            .strip_prefix(prefix.as_str())
                            .is_some_and(|rest| rest.starts_with(": "))
                })
                .map_or_else(
                    || "未报告可公开的未恢复项".to_owned(),
                    |prefix| {
                        let mut public = prefix.clone();
                        if public.len() > 160 {
                            public.truncate(public.floor_char_boundary(160));
                            public.push('…');
                        }
                        public
                    },
                )
        })
        .collect()
}

fn batch_execution_diagnostic(fault: Option<&Fault>, restored: bool) -> Diagnostic {
    let diagnostic = fault.map_or_else(
        || {
            Diagnostic::new(
                SESSION_WRITE_PREFLIGHT_CODE,
                Severity::Error,
                "批次预检未通过",
            )
            .with_target(Target::session("write_batch"))
        },
        |fault| wire_diagnostic(&public_fault(fault)),
    );
    if !restored {
        return diagnostic
            .with_execution(ExecutionState::Rejected)
            .with_recovery(RecoveryState::NotRequired)
            .with_retry(RetryCondition::manual(
                "未下发设备写入，重新核对原值和输入后再审批",
            ));
    }
    let state = if diagnostic.code() == XCP_TIMEOUT_CODE {
        ExecutionState::Unknown
    } else {
        ExecutionState::Failed
    };
    diagnostic
        .with_execution(state)
        .with_recovery(RecoveryState::Completed)
        .with_suggestion("已核对原值，检查批次审计和设备当前状态")
        .with_retry(RetryCondition::manual("重新读取并人工核对，禁止自动重试"))
}

fn batch_failure_diagnostic(
    result: &proto::BatchWriteResult,
    transaction: &str,
    public_unrestored: &[String],
) -> Option<Diagnostic> {
    if result.committed || result.unrestored.is_empty() || public_unrestored.is_empty() {
        return None;
    }
    let transaction = if !transaction.is_empty()
        && transaction.len() <= 96
        && transaction
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        transaction
    } else {
        "write_batch"
    };
    let unrestored = public_unrestored.to_vec();
    let mut diagnostic = Diagnostic::rollback_failed(
        SESSION_RESTORE_CODE,
        Severity::Error,
        "批量写入失败，回滚未完成",
        Some(Target::session(transaction)),
        unrestored,
        std::iter::empty::<openape_diag::Cause>(),
    );
    if transaction != "write_batch" {
        diagnostic =
            diagnostic.with_detail(DetailLevel::Summary, "batch_no", || transaction.to_owned());
    }
    Some(diagnostic)
}

fn attach_batch_failure_diagnostic(
    response: &mut Response<proto::BatchWriteResult>,
    transaction: &str,
    public_unrestored: &[String],
) {
    if let Some(diagnostic) =
        batch_failure_diagnostic(response.get_ref(), transaction, public_unrestored)
    {
        insert_encoded_diagnostic(response.metadata_mut(), &encode_diagnostic(&diagnostic));
    }
}

#[tonic::async_trait]
impl proto::checked_calibration_server::CheckedCalibration for OpenApeService {
    async fn write_batch(
        &self,
        request: Request<proto::CheckedBatch>,
    ) -> Result<Response<proto::BatchWriteResult>, Status> {
        use proto::script_runtime_server::ScriptRuntime;
        let (metadata, extensions, mut check) = request.into_parts();
        if metadata.contains_key("x-openape-request-id") {
            return Err(Status::invalid_argument("核对式批写不接受重放编号"));
        }
        let writes = std::mem::take(&mut check.writes);
        if writes.is_empty()
            || writes.len() > 64
            || check.originals.len() != writes.len()
            || writes.iter().zip(&check.originals).any(|(w, b)| {
                w.symbol.trim().is_empty()
                    || w.value.is_some()
                    || !(1..=32).contains(&b.len())
                    || w.len as usize != b.len()
            })
        {
            return Err(Status::invalid_argument("缺少标定目标或原始字节"));
        }
        if let Some(trial) = check.trial.take() {
            let [w] = writes.as_slice() else {
                return Err(Status::invalid_argument("脚本意图必须是单项"));
            };
            if trial.operation != "trial" {
                return Err(Status::invalid_argument("仅允许隔离试运行"));
            }
            let address = u64::from(parse_address(&w.address)?.get());
            let data = parse_hex_bytes(&w.data_hex)?;
            let expected = openape_script::cache::sha256_hex(
                &[address.to_be_bytes().as_slice(), data.as_slice()].concat(),
            );
            let receipt = self
                .change(Request::from_parts(
                    metadata.clone(),
                    Default::default(),
                    trial,
                ))
                .await?
                .into_inner();
            if receipt.trial_intents != 1 || receipt.trial_intent_digest != expected {
                return Err(Status::aborted("脚本单拍输出与批准的唯一写意图不符"));
            }
        }
        let mut checked =
            Request::from_parts(metadata, extensions, proto::BatchWriteRequest { writes });
        checked.extensions_mut().insert(check);
        proto::calibration_server::Calibration::write_batch(self, checked).await
    }
}

#[tonic::async_trait]
impl proto::calibration_server::Calibration for OpenApeService {
    async fn write_batch(
        &self,
        request: Request<proto::BatchWriteRequest>,
    ) -> Result<Response<proto::BatchWriteResult>, Status> {
        let receipt = self
            .state
            .interaction
            .once("write_batch", request, |request| async move {
                let token = crate::lease::token(&request)?;
                let state = self.state.clone();
                let reference = request
                    .metadata()
                    .get(proto::CORRELATION_HEADER)
                    .map(|v| {
                        v.to_str()
                            .ok()
                            .filter(|s| {
                                !s.is_empty()
                                    && s.len() <= 48
                                    && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                            })
                            .map(str::to_owned)
                            .ok_or_else(|| Status::invalid_argument("批次核查码无效"))
                    })
                    .transpose()
                    .map_err(write_preflight_rejected)?;
                let permit = request
                    .extensions()
                    .get::<Arc<crate::interaction::Permit>>()
                    .cloned();
                let checked = request.extensions().get::<proto::CheckedBatch>().cloned();
                let reqs = request.into_inner().writes;
                if reqs.is_empty() || reqs.len() > 256 {
                    return Err(write_preflight_rejected(Status::invalid_argument(
                        "批次须包含 1 至 256 项",
                    )));
                }
                let service = self.clone();
                tokio::spawn(async move {
                    let _config = if checked.is_some() {
                        Some(state.config.read().await)
                    } else {
                        None
                    };
                    if let Some(check) = &checked
                        && (check.instance != state.sources.instance().to_string()
                            || check.revision != state.config_tx.lock().await.gate.revision().get())
                    {
                        return Err(Status::aborted("配置或实例已变化"));
                    }
                    let link = state.link().await;
                    let active = state.project.read().await;
                    if active.as_ref().is_some_and(|p| !p.valid) {
                        return Err(write_preflight_rejected(Status::failed_precondition(
                            "工程校验失败",
                        )));
                    }
                    let tree = active
                        .as_ref()
                        .and_then(|p| p.tree.as_ref())
                        .or_else(|| state.tree().map(Arc::as_ref));
                    let context = state.write_context().ok_or_else(|| {
                        write_preflight_rejected(Status::failed_precondition("没有审计上下文"))
                    })?;
                    let mut inputs = Vec::new();
                    for req in reqs {
                        let address =
                            parse_address(&req.address).map_err(write_preflight_rejected)?;
                        // 双来源时保留主工程的身份校验，再使用 A2L 的角色和量程复核整批。
                        let semantic = active.as_ref().and_then(|p| p.a2l_tree.as_ref());
                        let selected = if let Some(symbol) = Symbol::new(req.symbol.trim())
                            && let Some(var) = semantic.and_then(|t| t.get(&symbol))
                        {
                            let primary = tree.and_then(|t| t.get(&symbol)).ok_or_else(|| {
                                write_preflight_rejected(Status::invalid_argument("主工程缺少目标"))
                            })?;
                            if var.address() != primary.address()
                                || var.elem() != primary.elem()
                                || var.byte_len() != primary.byte_len()
                                || var.byte_order() != primary.byte_order()
                            {
                                return Err(write_preflight_rejected(Status::failed_precondition(
                                    "标定目标布局冲突",
                                )));
                            }
                            semantic
                        } else {
                            tree
                        };
                        let (target, data) = resolve_target(selected, &req.symbol, address, &req)
                            .map_err(write_preflight_rejected)?;
                        if address != target.address()
                            || (req.len != 0 && req.len as usize != data.len())
                        {
                            return Err(write_preflight_rejected(Status::invalid_argument(
                                "地址或长度与目标不一致",
                            )));
                        }
                        inputs.push((target, data));
                    }
                    let mut guard = link.exclusive().await?;
                    let (_lease, actor) = service.authorize(token).await?;
                    if let Some(check) = &checked {
                        if check.epoch != link.events().metadata().epoch().get()
                            || check.mode != mode_label(context.mode())
                        {
                            return Err(Status::aborted("连接代次或工程模式已变化"));
                        }
                        for ((variable, value), expected) in inputs.iter().zip(&check.originals) {
                            let len = variable
                                .byte_len()
                                .ok_or_else(|| Status::invalid_argument("原值长度无效"))?;
                            if variable.role() == Some(openape_cal_core::Role::Measurement)
                                || usize::from(len.get()) != expected.len()
                                || expected == value
                            {
                                return Err(Status::invalid_argument("只读、未变化或目标长度不符"));
                            }
                            if guard
                                .read(variable.address(), len)
                                .await
                                .map_err(to_status)?
                                != *expected
                            {
                                return Err(Status::aborted("标定原值已变化"));
                            }
                        }
                    }
                    let mut context = context.with_actor(actor);
                    let journal = state.write_journal().cloned();
                    let tx_id = if let Some(journal) = &journal {
                        let items = inputs
                            .iter()
                            .map(|(target, value)| crate::write_tx::ItemIntent {
                                symbol: target.symbol().to_string(),
                                address: target.address().get(),
                                len: value.len(),
                            })
                            .collect();
                        Some(
                            journal
                                .begin(context.actor(), context.mode(), items, reference.as_deref())
                                .map_err(to_status)?,
                        )
                    } else {
                        None
                    };
                    if let Some(id) = &tx_id {
                        context.tag_transaction(id).map_err(to_status)?;
                    }
                    if let Some(permit) = &permit
                        && let Err(status) =
                            permit.begin_batch(&state.interaction, tx_id.as_deref())
                    {
                        if let (Some(journal), Some(id)) = (&journal, tx_id.as_deref()) {
                            journal
                                .finish(id, false, "接管中，批次未下发", &[])
                                .map_err(to_status)?;
                        }
                        return Err(status);
                    }
                    let mut recovered = Vec::new();
                    let mut first_fault = None;
                    let result = guard
                        .write_batch_with_originals(
                            &inputs,
                            &context,
                            &mut recovered,
                            checked.as_ref().map(|check| check.originals.as_slice()),
                            &mut first_fault,
                        )
                        .await;
                    let public_unrestored = match &result {
                        Err(err) => public_unrestored_items(&err.unrestored, &inputs),
                        Ok(_) => Vec::new(),
                    };
                    if let (Some(journal), Some(tx_id)) = (&journal, tx_id.as_deref()) {
                        let (committed, failure, unrestored) = match &result {
                            Ok(_) => (true, String::new(), Vec::new()),
                            Err(err) => (false, err.failure.clone(), err.unrestored.clone()),
                        };
                        if let Err(err) = journal.finish(tx_id, committed, &failure, &unrestored) {
                            state.interaction.quarantine_batch(tx_id);
                            tracing::error!(
                                tx_id,
                                %err,
                                "标定写事务结果未落盘，重启后将按未闭合核查"
                            );
                            return Err(Status::data_loss(format!(
                                "批次 {tx_id} 结果未落盘，请核查设备与审计，禁止重试"
                            )));
                        }
                    }
                    if let Some(permit) = &permit {
                        permit.finish_batch(
                            result.is_ok(),
                            result.as_ref().is_err_and(|e| !e.unrestored.is_empty()),
                        );
                    }
                    let readback_us = result
                        .as_ref()
                        .ok()
                        .and_then(|(_, at)| link.capture.as_ref()?.stream().time_us_at(*at));
                    let response = match result {
                        Ok((items, _)) => proto::BatchWriteResult {
                            committed: true,
                            written: items
                                .into_iter()
                                .map(|item| write_response(&link, item))
                                .collect(),
                            ..Default::default()
                        },
                        Err(err) => proto::BatchWriteResult {
                            failure: if contains_private_text(&err.failure) {
                                "批量写入失败，非公开详情已省略，请核对审计".into()
                            } else {
                                err.failure
                            },
                            unrestored: public_unrestored.clone(),
                            ..Default::default()
                        },
                    };
                    let failure_diagnostic = if !response.committed && public_unrestored.is_empty()
                    {
                        serde_json::to_vec(&batch_execution_diagnostic(
                            first_fault.as_ref(),
                            !recovered.is_empty(),
                        ))
                        .map_err(|_| Status::internal("批次诊断编码失败，请核对审计"))?
                    } else {
                        Vec::new()
                    };
                    let mut recovery = Vec::with_capacity(recovered.len() * 2);
                    for (index, rewritten) in recovered {
                        recovery.push(
                            u8::try_from(index).map_err(|_| Status::internal("恢复下标越界"))?,
                        );
                        recovery.push(u8::from(rewritten));
                    }
                    Ok(Response::new(BatchReceipt {
                        result: response,
                        transaction: tx_id.unwrap_or_default(),
                        readback_us,
                        recovery,
                        public_unrestored,
                        failure_diagnostic,
                    }))
                })
                .await
                .map_err(|_| Status::internal("批次任务异常，请核对 ECU 与审计记录"))?
            })
            .await?
            .into_inner();
        let mut response = Response::new(receipt.result);
        if let Some(at) = receipt.readback_us {
            response
                .metadata_mut()
                .insert(proto::READBACK_US_HEADER, at.into());
        }
        if !receipt.transaction.is_empty() {
            response.metadata_mut().insert(
                proto::TRANSACTION_HEADER,
                receipt
                    .transaction
                    .parse()
                    .map_err(|_| Status::internal("批次标识无效，请核对审计"))?,
            );
        }
        if !receipt.recovery.is_empty() {
            response.metadata_mut().insert_bin(
                proto::RECOVERY_HEADER,
                tonic::metadata::MetadataValue::from_bytes(&receipt.recovery),
            );
        }
        if !receipt.failure_diagnostic.is_empty() {
            let mut diagnostic: Diagnostic = serde_json::from_slice(&receipt.failure_diagnostic)
                .map_err(|_| Status::internal("批次诊断解码失败，请核对审计"))?;
            if !receipt.transaction.is_empty() {
                diagnostic = diagnostic.with_detail(DetailLevel::Summary, "batch_no", || {
                    receipt.transaction.clone()
                });
            }
            insert_encoded_diagnostic(response.metadata_mut(), &encode_diagnostic(&diagnostic));
        }
        attach_batch_failure_diagnostic(
            &mut response,
            &receipt.transaction,
            &receipt.public_unrestored,
        );
        Ok(response)
    }
}

#[cfg(test)]
mod channel_discovery_tests {
    use super::*;
    use proto::session_server::Session as _;

    #[tokio::test]
    async fn zlg_reports_unavailable_discovery_without_opening_hardware() -> Result<(), Status> {
        let mut state = AppState::idle(Arc::new(Metrics::new()));
        state.backend = Backend::Zlg;
        let response = OpenApeService::new(Arc::new(state))
            .list_channels(Request::new(proto::Empty {}))
            .await?;
        assert_eq!(
            response
                .metadata()
                .get("openape-enumeration")
                .and_then(|v| v.to_str().ok()),
            Some("unsupported")
        );
        assert!(response.get_ref().channels.is_empty());
        Ok(())
    }
}

#[cfg(test)]
mod diagnostic_status_tests {
    use openape_diag::{Diagnostic, Domain, ExecutionState, FaultCode, RecoveryState, Severity};
    use proto::calibration_server::Calibration as _;

    use super::*;

    fn fault_with_diagnostics() -> Fault {
        let inner = Fault::new(
            FaultCode::from_const(Domain::Bus, 1),
            Severity::Error,
            "socket 已关闭",
        )
        .with_context("channel", "vcan0");
        Fault::new(
            FaultCode::from_const(Domain::Session, 15),
            Severity::Error,
            "写入值超出量程",
        )
        .with_context("symbol", "engine.speed_limit")
        .with_context("field", "map[2][3]")
        .with_context("expected", "0..=100")
        .with_context("actual", "150")
        .with_context("location", "12:4")
        .with_hint("按 A2L 的 min/max 调整写入值")
        .with_cause(inner)
    }

    fn variable(symbol: &str, address: u32) -> Variable {
        let symbol = Symbol::new(symbol).expect("合法符号");
        Variable::new(
            symbol,
            Address::new(address),
            openape_cal_core::ElemType::U8,
        )
        .with_dims(vec![1])
        .expect("合法维度")
    }

    fn write_request(symbol: &str, address: &str, len: u32, data_hex: &str) -> proto::WriteRequest {
        proto::WriteRequest {
            symbol: symbol.to_owned(),
            address: address.to_owned(),
            len,
            data_hex: data_hex.to_owned(),
            ..Default::default()
        }
    }

    fn batch_request(
        writes: Vec<proto::WriteRequest>,
        correlation: Option<&str>,
    ) -> Request<proto::BatchWriteRequest> {
        let mut request = Request::new(proto::BatchWriteRequest { writes });
        request.metadata_mut().insert(
            "x-openape-lease",
            "00".repeat(32).parse().expect("测试写权令牌格式合法"),
        );
        if let Some(correlation) = correlation {
            request.metadata_mut().insert(
                proto::CORRELATION_HEADER,
                correlation.parse().expect("测试核查码头合法"),
            );
        }
        request
    }

    fn loaded_variables(
        valid: bool,
        tree: Option<VariableTree>,
        a2l_tree: Option<VariableTree>,
    ) -> openape_assembly::LoadedVariables {
        openape_assembly::LoadedVariables {
            project: Default::default(),
            valid,
            list: Default::default(),
            tree,
            a2l_tree,
            mode: SourceMode::WithA2l,
        }
    }

    fn assert_preflight_rejected(status: Status, code: tonic::Code, message: &str) {
        assert_eq!(status.code(), code);
        assert_eq!(status.message(), message);
        assert_eq!(
            metadata_text(status.metadata(), openape_diag::DIAGNOSTIC_EXECUTION_HEADER),
            Some("rejected")
        );
        assert_eq!(
            metadata_text(status.metadata(), openape_diag::DIAGNOSTIC_RECOVERY_HEADER),
            Some("not_required")
        );
        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.code().get(), 4033);
        assert_eq!(decoded.execution(), ExecutionState::Rejected);
        assert_eq!(decoded.recovery(), RecoveryState::NotRequired);
        assert_eq!(decoded.retry().kind(), "after_condition");
        assert!(!decoded.auto_retry_allowed());
        assert_eq!(decoded.target().map(Target::id), Some("write_batch"));
        assert_eq!(decoded.message(), message);
    }

    #[tokio::test]
    async fn write_batch_request_rejections_before_spawn_are_structured() {
        let idle = || AppState::idle(Arc::new(Metrics::new()));
        let service = OpenApeService::new(Arc::new(idle()));
        let write = || write_request("", "0x1000", 1, "00");

        let invalid_reference = service
            .write_batch(batch_request(vec![write()], Some("badhex")))
            .await
            .expect_err("无效核查码必须在写前拒绝");
        assert_preflight_rejected(
            invalid_reference,
            tonic::Code::InvalidArgument,
            "批次核查码无效",
        );

        let empty = service
            .write_batch(batch_request(Vec::new(), None))
            .await
            .expect_err("空批次必须在写前拒绝");
        assert_preflight_rejected(
            empty,
            tonic::Code::InvalidArgument,
            "批次须包含 1 至 256 项",
        );

        let oversized = service
            .write_batch(batch_request(vec![write(); 257], None))
            .await
            .expect_err("超限批次必须在写前拒绝");
        assert_preflight_rejected(
            oversized,
            tonic::Code::InvalidArgument,
            "批次须包含 1 至 256 项",
        );

        let mut invalid_project = idle();
        invalid_project.project =
            tokio::sync::RwLock::new(Some(loaded_variables(false, None, None)));
        let invalid_project = OpenApeService::new(Arc::new(invalid_project))
            .write_batch(batch_request(vec![write()], None))
            .await
            .expect_err("无效工程必须在写前拒绝");
        assert_preflight_rejected(
            invalid_project,
            tonic::Code::FailedPrecondition,
            "工程校验失败",
        );

        let missing_context = service
            .write_batch(batch_request(vec![write()], None))
            .await
            .expect_err("缺少审计上下文必须在写前拒绝");
        assert_preflight_rejected(
            missing_context,
            tonic::Code::FailedPrecondition,
            "没有审计上下文",
        );
    }

    #[tokio::test]
    async fn write_batch_target_rejections_before_exclusive_link_are_structured() {
        static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "openape-write-preflight-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建写前校验测试目录");
        let context =
            WriteContext::open(&dir, "test", SourceMode::WithA2l).expect("创建写前校验上下文");

        let semantic =
            VariableTree::new(vec![variable("engine.speed_limit", 0x1000)]).expect("合法语义树");
        let primary =
            VariableTree::new(vec![variable("engine.limit", 0x2000)]).expect("合法主工程树");
        let mut missing_primary =
            AppState::idle(Arc::new(Metrics::new())).with_write_context(context.clone());
        missing_primary.project =
            tokio::sync::RwLock::new(Some(loaded_variables(true, Some(primary), Some(semantic))));
        let missing_primary = OpenApeService::new(Arc::new(missing_primary))
            .write_batch(batch_request(
                vec![write_request("engine.speed_limit", "0x1000", 1, "00")],
                None,
            ))
            .await
            .expect_err("主工程缺少目标必须在写前拒绝");
        assert_preflight_rejected(
            missing_primary,
            tonic::Code::InvalidArgument,
            "主工程缺少目标",
        );

        let primary =
            VariableTree::new(vec![variable("engine.speed_limit", 0x1000)]).expect("合法主工程树");
        let semantic =
            VariableTree::new(vec![variable("engine.speed_limit", 0x2000)]).expect("合法语义树");
        let mut conflict =
            AppState::idle(Arc::new(Metrics::new())).with_write_context(context.clone());
        conflict.project =
            tokio::sync::RwLock::new(Some(loaded_variables(true, Some(primary), Some(semantic))));
        let conflict = OpenApeService::new(Arc::new(conflict))
            .write_batch(batch_request(
                vec![write_request("engine.speed_limit", "0x1000", 1, "00")],
                None,
            ))
            .await
            .expect_err("目标布局冲突必须在写前拒绝");
        assert_preflight_rejected(
            conflict,
            tonic::Code::FailedPrecondition,
            "标定目标布局冲突",
        );

        let tree =
            VariableTree::new(vec![variable("engine.speed_limit", 0x1000)]).expect("合法变量树");
        let mismatch = OpenApeService::new(Arc::new(
            AppState::idle(Arc::new(Metrics::new()))
                .with_tree(tree, SourceMode::WithA2l)
                .with_write_context(context),
        ));
        for (address, len) in [("0x2000", 1), ("0x1000", 2)] {
            let status = mismatch
                .write_batch(batch_request(
                    vec![write_request("engine.speed_limit", address, len, "00")],
                    None,
                ))
                .await
                .expect_err("地址或长度不一致必须在写前拒绝");
            assert_preflight_rejected(
                status,
                tonic::Code::InvalidArgument,
                "地址或长度与目标不一致",
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn metadata_text<'a>(metadata: &'a tonic::metadata::MetadataMap, key: &str) -> Option<&'a str> {
        metadata.get(key).and_then(|value| value.to_str().ok())
    }

    fn status_diagnostic(status: &Status) -> Diagnostic {
        let metadata = status.metadata();
        let payload = metadata
            .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
            .and_then(|value| value.to_bytes().ok());
        openape_diag::decode_diagnostic(status.message(), payload.as_deref(), |key| {
            metadata.get(key)?.to_str().ok()
        })
        .expect("严格解码应得到完整诊断")
    }

    fn response_diagnostic(response: &Response<proto::BatchWriteResult>) -> Diagnostic {
        let metadata = response.metadata();
        let payload = metadata
            .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
            .and_then(|value| value.to_bytes().ok());
        openape_diag::decode_diagnostic("", payload.as_deref(), |key| {
            metadata.get(key)?.to_str().ok()
        })
        .expect("严格解码应得到完整诊断")
    }

    fn payload_bytes(metadata: &tonic::metadata::MetadataMap) -> Vec<u8> {
        metadata
            .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
            .expect("应附带结构化诊断元数据")
            .to_bytes()
            .expect("原始字节")
            .to_vec()
    }

    #[test]
    fn range_fault_encodes_shared_rejection_and_round_trips() {
        let fault = fault_with_diagnostics().with_context("physical", "150");
        let status = to_status(fault);

        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        assert!(status.message().contains("[4015] 写入值超出量程"));
        assert!(status.message().contains("按 A2L 的 min/max 调整写入值"));
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-code"),
            Some("4015")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-severity"),
            Some("error")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-execution"),
            Some("rejected")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-recovery"),
            Some("not_required")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-retry"),
            Some("after_condition")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-detail-level"),
            Some("summary")
        );

        let payload = payload_bytes(status.metadata());
        assert!(payload.len() <= openape_diag::MAX_DIAGNOSTIC_WIRE_BYTES);

        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.code().get(), 4015);
        assert_eq!(decoded.execution(), ExecutionState::Rejected);
        assert_eq!(decoded.recovery(), RecoveryState::NotRequired);
        assert_eq!(decoded.retry().kind(), "after_condition");
        assert!(!decoded.auto_retry_allowed());
        assert_eq!(
            decoded.target().map(|target| target.id()),
            Some("engine.speed_limit")
        );
        assert_eq!(
            decoded.target().and_then(|target| target.field()),
            Some("map[2][3]")
        );
        assert_eq!(
            decoded
                .target()
                .and_then(|target| target.source())
                .map(|source| (source.line, source.column)),
            Some((12, 4))
        );
        assert_eq!(
            decoded.expected().map(ToString::to_string).as_deref(),
            Some("0..=100")
        );
        assert_eq!(
            decoded.actual().map(ToString::to_string).as_deref(),
            Some("150")
        );
        assert_eq!(
            decoded.causes()[0].code(),
            Some(FaultCode::from_const(Domain::Bus, 1))
        );
        assert_eq!(decoded.detail("physical"), Some("150"));
        assert_eq!(decoded.detail("location"), Some("12:4"));
        assert!(
            decoded
                .suggestions()
                .iter()
                .any(|suggestion| suggestion.contains("min/max"))
        );
    }

    #[test]
    fn range_fault_uses_physical_as_actual_without_inventing_numeric_bounds() {
        let fault = Fault::new(
            FaultCode::from_const(Domain::Session, 15),
            Severity::Error,
            "engine.speed_limit 第 1 个值 150 越界",
        )
        .with_context("symbol", "engine.speed_limit")
        .with_context("field", "map[2][3]")
        .with_context("physical", "150")
        .with_context("token", "private-token");
        let status = to_status(fault);
        let payload = payload_bytes(status.metadata());
        assert!(!String::from_utf8_lossy(&payload).contains("private-token"));

        let decoded = status_diagnostic(&status);
        assert_eq!(
            decoded.target().map(|target| target.id()),
            Some("engine.speed_limit")
        );
        assert_eq!(
            decoded.target().and_then(|target| target.field()),
            Some("map[2][3]")
        );
        assert_eq!(
            decoded.expected().map(ToString::to_string).as_deref(),
            Some("对象定义的有效范围")
        );
        assert_eq!(
            decoded.actual().map(ToString::to_string).as_deref(),
            Some("150")
        );
        assert_eq!(decoded.detail("physical"), Some("150"));
        assert_eq!(decoded.detail("token"), None);
        assert_eq!(decoded.execution(), ExecutionState::Rejected);
        assert_eq!(decoded.recovery(), RecoveryState::NotRequired);
        assert_eq!(decoded.retry().kind(), "after_condition");
        assert!(!decoded.auto_retry_allowed());
    }

    #[test]
    fn timeout_fault_marks_unknown_result_and_closes_automatic_retry() {
        let fault = Fault::new(
            FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::TIMEOUT),
            Severity::Error,
            "等待从站响应超时（200 ms，结果未确认，未自动重发）",
        )
        .with_context("command", "0x04")
        .with_context("token", "private-token")
        .with_hint("先查状态或读回确认从站实际结果，禁止直接重放该命令");
        let status = to_status(fault);
        let payload = payload_bytes(status.metadata());
        assert!(!String::from_utf8_lossy(&payload).contains("private-token"));

        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.code().get(), 2001);
        assert_eq!(decoded.execution(), ExecutionState::Unknown);
        assert_eq!(decoded.recovery(), RecoveryState::Unknown);
        assert_eq!(decoded.retry().kind(), "after_verification");
        assert!(!decoded.auto_retry_allowed());
        assert_eq!(decoded.target().map(|target| target.id()), Some("xcp"));
        assert_eq!(
            decoded.target().and_then(|target| target.field()),
            Some("0x04")
        );
        assert_eq!(decoded.detail("command"), Some("0x04"));
        assert_eq!(decoded.detail("token"), None);
    }

    #[test]
    fn private_text_is_removed_from_status_and_payload() {
        let fault = Fault::new(SESSION_RANGE_CODE, Severity::Error, "拒绝 token=secret123")
            .with_hint("检查 C:\\private\\state")
            .with_context("token", "secret123")
            .with_context("actual", "secret123")
            .with_context("field", "values[0]")
            .with_context("symbol", "gain");
        let status = to_status(fault);
        let bytes = payload_bytes(status.metadata());
        for text in [status.message(), std::str::from_utf8(&bytes).unwrap()] {
            assert!(!text.contains("secret123") && !text.contains("private"));
        }
        assert_eq!(status_diagnostic(&status).target().unwrap().id(), "gain");
    }

    #[test]
    fn unlisted_unix_paths_are_removed_from_status_and_payload() {
        let fault = Fault::new(
            FaultCode::from_const(Domain::Internal, 1),
            Severity::Error,
            "读取 /var/private/state 失败",
        )
        .with_hint("检查 /etc/openape/private.conf");
        let status = to_status(fault);
        let bytes = payload_bytes(status.metadata());
        let payload = String::from_utf8_lossy(&bytes);
        assert_eq!(status.message(), "[9001] 故障含非公开信息，详情已省略");
        assert!(!status.message().contains("/var/private"));
        assert!(!status.message().contains("/etc/openape"));
        assert!(!payload.contains("/var/private"));
        assert!(!payload.contains("/etc/openape"));
        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.message(), "故障含非公开信息，详情已省略");
        assert!(decoded.suggestions().is_empty());
    }

    #[test]
    fn private_context_is_removed_without_dropping_safe_payload() {
        let sensitive = "private-token";
        let cause = Fault::new(
            FaultCode::from_const(Domain::Bus, 1),
            Severity::Error,
            format!("底层原因包含 {sensitive}"),
        )
        .with_context("channel", "vcan0")
        .with_context("token", sensitive);
        let fault = fault_with_diagnostics()
            .with_context("token", sensitive)
            .with_context("path", "/home/private/snapshot.json")
            .with_cause(cause);
        let status = to_status(fault);
        let payload = payload_bytes(status.metadata());
        let payload_text = String::from_utf8_lossy(&payload);
        assert!(payload.len() <= openape_diag::MAX_DIAGNOSTIC_WIRE_BYTES);
        assert!(!payload_text.contains(sensitive));
        assert!(!payload_text.contains("/home/private"));
        assert!(!status.message().contains(sensitive));

        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.detail("token"), None);
        assert_eq!(decoded.detail("path"), None);
        assert_eq!(decoded.detail("physical"), None);
        assert_eq!(
            decoded.target().map(|target| target.id()),
            Some("engine.speed_limit")
        );
        assert!(decoded.causes()[0].message().contains("已省略"));
        assert!(!decoded.causes()[0].message().contains(sensitive));
    }

    #[test]
    fn oversized_diagnostics_keep_summary_without_binary_payload() {
        for fault in [
            fault_with_diagnostics().with_context("actual", "大".repeat(4096)),
            fault_with_diagnostics().with_context("physical", "1".repeat(4096)),
            fault_with_diagnostics().with_hint("大".repeat(4096)),
        ] {
            let status = to_status(fault);
            assert_eq!(
                metadata_text(status.metadata(), "x-openape-code"),
                Some("4015")
            );
            assert_eq!(
                metadata_text(status.metadata(), "x-openape-retry"),
                Some("after_condition")
            );
            assert!(status.message().len() <= 1027);
            assert!(
                status
                    .metadata()
                    .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
                    .is_none()
            );
        }
    }

    #[test]
    fn to_status_minimal_fault_keeps_message_and_metadata() {
        let fault = Fault::new(
            FaultCode::from_const(Domain::Internal, 1),
            Severity::Error,
            "参数无效",
        );
        let status = to_status(fault);
        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        assert_eq!(status.message(), "[9001] 参数无效");
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-code"),
            Some("9001")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-retry"),
            Some("never")
        );
        let decoded = status_diagnostic(&status);
        assert_eq!(decoded.code().get(), 9001);
        assert_eq!(decoded.message(), "参数无效");
        assert!(!decoded.auto_retry_allowed());
    }

    #[test]
    fn unrestored_identifiers_are_matched_against_validated_inputs() {
        let inputs = vec![
            (variable("engine.speed_limit", 0x1000), vec![0]),
            (variable("engine.limit", 0x2000), vec![0]),
        ];
        let raw = vec![
            "engine.speed_limit @ 0x00001000: /home/private/snapshot denied".to_owned(),
            "engine.limit @ 0x00002000: token=private-token".to_owned(),
            "/home/private/arbitrary path".to_owned(),
        ];
        assert_eq!(
            public_unrestored_items(&raw, &inputs),
            vec![
                "engine.speed_limit @ 0x00001000".to_owned(),
                "engine.limit @ 0x00002000".to_owned(),
                "未报告可公开的未恢复项".to_owned(),
            ]
        );
    }

    #[test]
    fn rollback_failure_encodes_sanitized_shared_diagnostic_on_response() {
        let inputs = vec![
            (variable("engine.speed_limit", 0x1000), vec![0]),
            (variable("engine.limit", 0x2000), vec![0]),
        ];
        let raw_unrestored = vec![
            "engine.speed_limit @ 0x00001000: /home/private/snapshot denied".to_owned(),
            "engine.limit @ 0x00002000: token=private-token".to_owned(),
        ];
        let public_unrestored = public_unrestored_items(&raw_unrestored, &inputs);
        let result = proto::BatchWriteResult {
            committed: false,
            failure: "读取 /home/private/snapshot 失败".to_owned(),
            unrestored: raw_unrestored,
            ..Default::default()
        };
        let original_failure = result.failure.clone();
        let mut response = Response::new(result);
        attach_batch_failure_diagnostic(&mut response, "tx-7", &public_unrestored);

        assert_eq!(response.get_ref().failure, original_failure);
        assert_eq!(
            metadata_text(response.metadata(), "x-openape-code"),
            Some("4013")
        );
        assert_eq!(
            metadata_text(response.metadata(), "x-openape-execution"),
            Some("partial")
        );
        assert_eq!(
            metadata_text(response.metadata(), "x-openape-recovery"),
            Some("failed")
        );
        assert_eq!(
            metadata_text(response.metadata(), "x-openape-retry"),
            Some("manual")
        );
        let payload = payload_bytes(response.metadata());
        let payload_text = String::from_utf8_lossy(&payload);
        assert!(!payload_text.contains("/home/private"));
        assert!(!payload_text.contains("private-token"));

        let decoded = response_diagnostic(&response);
        assert_eq!(decoded.code().get(), 4013);
        assert_eq!(decoded.execution(), ExecutionState::Partial);
        assert_eq!(decoded.recovery(), RecoveryState::Failed);
        assert_eq!(decoded.retry().kind(), "manual");
        assert!(!decoded.auto_retry_allowed());
        assert_eq!(decoded.target().map(|target| target.id()), Some("tx-7"));
        assert_eq!(
            decoded.detail("unrestored"),
            Some("engine.speed_limit @ 0x00001000, engine.limit @ 0x00002000")
        );
        assert_eq!(decoded.detail("batch_no"), Some("tx-7"));
        assert_eq!(
            decoded.actual().map(ToString::to_string).as_deref(),
            Some("engine.speed_limit @ 0x00001000, engine.limit @ 0x00002000")
        );
    }

    #[test]
    fn batch_diagnostic_distinguishes_preflight_from_timeout_after_write() {
        let fault = Fault::new(XCP_TIMEOUT_CODE, Severity::Error, "等待超时");
        let preflight = batch_execution_diagnostic(Some(&fault), false);
        assert_eq!(preflight.execution(), ExecutionState::Rejected);
        assert_eq!(preflight.recovery(), RecoveryState::NotRequired);
        let restored = batch_execution_diagnostic(Some(&fault), true);
        assert_eq!(restored.execution(), ExecutionState::Unknown);
        assert_eq!(restored.recovery(), RecoveryState::Completed);
        let range = Fault::new(SESSION_RANGE_CODE, Severity::Error, "标定值越界")
            .with_context("symbol", "cal_kp")
            .with_context("field", "values[0]")
            .with_context("expected", "0..=10")
            .with_context("actual", "12");
        let rejected = batch_execution_diagnostic(Some(&range), false);
        assert_eq!(rejected.code(), SESSION_RANGE_CODE);
        assert_eq!(rejected.target().map(Target::id), Some("cal_kp"));
        assert!(rejected.actual().is_some() && rejected.expected().is_some());
    }

    #[test]
    fn failed_batch_without_unrestored_evidence_is_not_mislabeled_as_rollback_failure() {
        let mut response = Response::new(proto::BatchWriteResult {
            committed: false,
            failure: "批次预检失败".to_owned(),
            ..Default::default()
        });
        attach_batch_failure_diagnostic(&mut response, "tx-8", &[]);
        assert_eq!(metadata_text(response.metadata(), "x-openape-code"), None);
        assert!(
            response
                .metadata()
                .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
                .is_none()
        );
        assert_eq!(response.get_ref().failure, "批次预检失败");
    }

    #[test]
    fn oversized_rollback_diagnostic_keeps_headers_without_payload() {
        let result = proto::BatchWriteResult {
            committed: false,
            failure: "批量写入失败".to_owned(),
            unrestored: (0..256)
                .map(|index| format!("symbol_{index:03} @ 0x{:x}: restore failed", 0x1000 + index))
                .collect(),
            ..Default::default()
        };
        let public_unrestored = (0..256)
            .map(|index| format!("symbol_{index:03} @ 0x{:08x}", 0x1000 + index))
            .collect::<Vec<_>>();
        let diagnostic = batch_failure_diagnostic(&result, "tx-big", &public_unrestored)
            .expect("应构造回滚失败诊断");
        let mut status = Status::failed_precondition("批量写入失败");
        attach_diagnostic_metadata(&mut status, &diagnostic, true);
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-code"),
            Some("4013")
        );
        assert_eq!(
            metadata_text(status.metadata(), "x-openape-recovery"),
            Some("failed")
        );
        assert!(
            status
                .metadata()
                .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
                .is_none()
        );
    }
}

#[cfg(test)]
mod stream_ownership {
    use super::*;
    use proto::recording_server::Recording as _;

    #[tokio::test]
    async fn stopping_streams_closes_idle_and_late_subscriptions() {
        use tokio_stream::StreamExt;
        let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
        let service = OpenApeService::new(state.clone());
        for _ in 0..2 {
            let mut rx = service
                .stream_samples(Request::new(proto::StreamRequest::default()))
                .await
                .expect("订阅")
                .into_inner();
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                state.stop_streams().await;
                assert!(rx.next().await.is_none());
            })
            .await
            .expect("停服应关闭活跃和迟到的订阅");
        }
    }

    #[tokio::test]
    async fn cancelled_idle_readers_exit_without_waiting_for_a_sample() {
        let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
        let service = OpenApeService::new(state.clone());
        for _ in 0..32 {
            let response = service
                .stream_samples(Request::new(proto::StreamRequest::default()))
                .await
                .expect("订阅");
            drop(response);
        }
        let mut tasks = state
            .streams
            .lock()
            .expect("任务组")
            .take()
            .expect("未关停");
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(task) = tasks.join_next().await {
                task.expect("订阅正常退出");
            }
        })
        .await
        .expect("取消无需等空闲来源产生数据");
    }
}
