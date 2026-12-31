//! 按域拆分的 gRPC 服务实现。
//!
//! 这里是唯一知道"daemon 有没有真的接管硬件"的地方：接管了就答自己知道的，
//! 没接管才去临时探测。探测会抢设备锁，所以不能无条件做。

mod calibration;
mod diagnostic;
mod intent;
mod query;
#[cfg(test)]
mod tests;
mod write;
#[cfg(test)]
use calibration::*;
pub use diagnostic::fault_event;
use diagnostic::*;
pub(crate) use diagnostic::{attach_diagnostic_metadata, to_status};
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
    pub(crate) history: Option<crate::history::History>,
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
            history: None,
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
            history: None,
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
        self.history = crate::history::History::open(dir)
            .map_err(|error| {
                tracing::error!(%error,"无法打开任务历史");
                self.record_fault(&Fault::new(
                    FaultCode::from_const(Domain::Internal, 1),
                    Severity::Error,
                    "任务历史不可用，请核对独立审计",
                ));
            })
            .ok();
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
