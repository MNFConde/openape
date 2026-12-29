//! 脚本运行时（M9-03.12 / 03.04）：把脚本宿主挂到真实采样链路，并执行事务意图。
//!
//! 三块职责，全在 daemon 侧这一处：
//!
//! 1. **喂流**：订阅当前链路的统一事件流（`Link::events`），把原始帧、DTO 与已解析
//!    信号按拍窗口攒成一批交给脚本宿主；批次号单调递增，逐批核对输入/输出，并记
//!    事件序号缺口（流侧滞后）。
//! 2. **意图执行**：脚本只能发事务意图；执行走 [`OpenApeService::execute_script_intent`]
//!    ——代次、写权、工程、地址范围再次复核，设备侧复用既有的独占事务与写入口，
//!    审计与快照仍由那条路径写。未知结果按未确认处理，不重放。
//! 3. **报告**：状态目录外的报告文件周期性原子重写，供真实链路对账读取。
//! 4. **任务归属**：句柄持有喂流与报告任务的回收权；喂流只持弱状态与共享内核，
//!    取消在安全点生效，正在执行的写事务不被强停，显式收工时等待两个任务退出。
//!
//! 放 daemon 而不是 `openape-script`：订阅事件流、拿写权租约、用独占事务都是
//! daemon 的职责；脚本 crate 只认逻辑批次与意图，不认识 gRPC 与租约。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use openape_cal_core::adapter::{AdapterEvent, EventData};
use openape_script::abi::limits;
use openape_script::cache::sha256_hex;
use openape_script::host::{HostConfig, IntentGate, StepOutcome};
use openape_script::supervisor::{WorkerConfig, WorkerEngine};
use openape_script::{
    ArtifactCache, BatchIn, DtoIn, LoadOptions, RawFrameIn, ScriptHost, SignalIn, TxIntent,
};
use openape_session::EventReader;
use tokio::task::JoinHandle;

use crate::service::{AppState, OpenApeService};

/// 一批脚本输入的载荷单元上限（帧 + DTO + 信号）。到顶就冲批，不无限攒。
const MAX_UNITS_PER_BATCH: usize = 1200;
/// 报告最小重写间隔。
const REPORT_INTERVAL: Duration = Duration::from_millis(200);
/// 工作进程看门狗期限（单批）。脚本单拍不该接近这个数。
const WATCHDOG: Duration = Duration::from_secs(2);
/// 脚本制品缓存目录名（固定在 daemon 状态目录下）。
const SCRIPT_CACHE_DIR: &str = "script-cache";

/// 脚本运行参数（来自命令行）。
#[derive(Debug, Clone)]
pub struct ScriptOptions {
    /// 脚本源码文件。
    pub path: PathBuf,
    /// 报告落盘路径（`None` 表示只在日志里报数）。
    pub report: Option<PathBuf>,
    /// 工作进程可执行文件（默认取 daemon 同目录）。
    pub worker: Option<PathBuf>,
    /// 写权令牌。没有就只能看不能写：意图一律拒。
    pub lease: Option<String>,
    /// 审计主体名。
    pub actor: String,
    /// 每拍收集窗口（微秒）。
    pub tick_us: u64,
    /// 是否走有状态路径（缺批暂停）。
    pub stateful: bool,
}

/// 意图执行结果。分类决定"能不能重试"：只有拒收类可以（脚本下拍再发）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntentOutcome {
    /// 已执行：设备写入、读回与审计都完成。
    Executed {
        /// 目标符号。
        symbol: String,
        /// 目标地址。
        address: u64,
        /// 写入字节数。
        bytes: usize,
    },
    /// 拒收：没有碰设备（无写权、代次不符、地址越权、无工程等）。
    Rejected {
        /// 稳定原因码。
        code: &'static str,
        /// 人话说明。
        detail: String,
    },
    /// 未确认：设备侧可能已经执行，按未确认处理，**不重放**。
    Unconfirmed {
        /// 人话说明。
        detail: String,
    },
}

impl IntentOutcome {
    /// 稳定码标签。
    pub fn label(&self) -> &'static str {
        match self {
            Self::Executed { .. } => "executed",
            Self::Rejected { .. } => "rejected",
            Self::Unconfirmed { .. } => "unconfirmed",
        }
    }
}

/// 喂流与意图计数的汇总。
#[derive(Debug, Default, Clone)]
pub struct ScriptReport {
    /// 批次总数。
    pub batches: u64,
    /// 最后一批的批号。
    pub last_batch: u64,
    /// 进入批次的载荷单元总数（帧 + DTO + 信号）。
    pub units_in: u64,
    /// 已提交批次的载荷单元总数（少的那些就是脚本新增丢失）。
    pub units_committed: u64,
    /// 收到的事件数。
    pub events_seen: u64,
    /// 事件序号缺口（流侧滞后丢的事件数）。
    pub events_gap: u64,
    /// 首个/末个事件序号。
    pub seq_first: Option<u64>,
    /// 末个事件序号。
    pub seq_last: Option<u64>,
    /// 已执行的意图数。
    pub intents_executed: u64,
    /// 被拒的意图数。
    pub intents_rejected: u64,
    /// 未确认的意图数。
    pub intents_unconfirmed: u64,
    /// 因前面出现未确认而跳过的本批剩余意图数。
    pub intents_skipped: u64,
    /// 最近一条拒收/错误说明。
    pub last_detail: Option<String>,
}

/// 脚本运行时当前状态。
struct Inner {
    host: ScriptHost,
    options: ScriptOptions,
    generation: u64,
    epoch: Option<u64>,
    report: ScriptReport,
    started: Instant,
    last_report: Option<Instant>,
    reports: Option<tokio::sync::watch::Sender<String>>,
    tick_us: u64,
}

/// 脚本运行时的可共享句柄。
pub struct ScriptHandle {
    inner: Arc<tokio::sync::Mutex<Inner>>,
    cancel: tokio::sync::watch::Sender<bool>,
    tasks: tokio::sync::Mutex<ScriptTasks>,
}

/// 喂流与报告任务的回收权。任务只持弱状态和共享内核，不反向持有句柄。
struct ScriptTasks {
    feed: Option<JoinHandle<()>>,
    report: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ScriptHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScriptHandle")
    }
}

impl ScriptHandle {
    /// 当前报告快照。
    pub async fn report(&self) -> ScriptReport {
        self.inner.lock().await.report.clone()
    }

    /// 当前报告的一行 JSON（测试与诊断用）。
    pub async fn report_json(&self) -> String {
        let inner = self.inner.lock().await;
        inner.report_json()
    }

    /// 在安全点停止脚本运行时，并等待喂流与报告任务回收。
    ///
    /// 已经开始的脚本写事务会完整走完，不会被 abort；尚未开始的意图与批次不再
    /// 下发。重复调用是幂等的，后到的调用者也会等首次收工完成后再返回。
    pub async fn shutdown(&self) {
        self.cancel.send_replace(true);
        // 等待期间保留句柄。调用者被取消时，下一次收工仍可接着等待。
        let mut tasks = self.tasks.lock().await;
        if let Some(feed) = tasks.feed.as_mut() {
            if let Err(error) = feed.await {
                tracing::warn!(%error, "脚本喂流任务异常退出");
            }
            tasks.feed = None;
        }
        {
            let mut inner = self.inner.lock().await;
            inner.write_report(true);
            // 发送端关闭即报告任务的取消信号；任务会先排空最新快照再退出。
            inner.reports = None;
        }
        if let Some(report) = tasks.report.as_mut()
            && let Err(error) = report.await
        {
            tracing::warn!(%error, "脚本报告任务异常退出");
        }
        tasks.report = None;
    }
}

impl Inner {
    fn report_json(&self) -> String {
        let counters = self.host.counters();
        let latency = self.host.latency();
        let report = &self.report;
        serde_json::json!({
            "script": self.options.path.display().to_string(),
            "tick_us": self.tick_us,
            "stateful": self.options.stateful,
            "generation": self.generation,
            "uptime_ms": self.started.elapsed().as_millis() as u64,
            "batches": report.batches,
            "last_batch": report.last_batch,
            "units_in": report.units_in,
            "units_committed": report.units_committed,
            "events_seen": report.events_seen,
            "events_gap": report.events_gap,
            "seq_first": report.seq_first,
            "seq_last": report.seq_last,
            "intents": {
                "executed": report.intents_executed,
                "rejected": report.intents_rejected,
                "unconfirmed": report.intents_unconfirmed,
                "skipped": report.intents_skipped,
                "pending": self.host.pending_intents(),
                "last_detail": report.last_detail,
            },
            "counters": {
                "received": counters.received,
                "rejected": counters.rejected,
                "entered": counters.entered,
                "completed": counters.completed,
                "dropped": counters.dropped,
                "late": counters.late,
                "gaps": counters.gaps,
                "failed": counters.failed,
                "intents": counters.intents,
            },
            "consistent": counters.balanced() && self.host.pending_intents() == 0,
            "latency": {
                "samples": latency.len(),
                "p50_us": latency.quantile(0.5),
                "p99_us": latency.quantile(0.99),
                "max_us": latency.max(),
            },
            "cross_tick_ratio": self.host.cross_tick_ratio(),
        })
        .to_string()
    }

    /// 报告落盘：临时文件写完再 rename，读到的永远是完整的一份。
    ///
    /// `force` 用于流关闭与收工时的收尾：最后一拍必须落下去，不能被节流吞掉。
    fn write_report(&mut self, force: bool) {
        let Some(reports) = &self.reports else {
            return;
        };
        if !force
            && let Some(last) = self.last_report
            && last.elapsed() < REPORT_INTERVAL
        {
            return;
        }
        self.last_report = Some(Instant::now());
        reports.send_replace(self.report_json());
    }
}

/// 起一个写任务顺序替换报告；返回发送端与任务句柄。
///
/// 慢盘只合并过时的诊断快照，不占用脚本批处理线程。发送端全部关闭即取消：
/// 任务先把最新快照落盘，再退出；回收等待由 [`ScriptHandle::shutdown`] 负责。
fn report_writer(path: PathBuf) -> (tokio::sync::watch::Sender<String>, JoinHandle<()>) {
    let (tx, mut rx) = tokio::sync::watch::channel(String::new());
    let task = tokio::spawn(async move {
        let tmp = path.with_extension("tmp");
        let mut written = String::new();
        while rx.changed().await.is_ok() {
            let json = rx.borrow_and_update().clone();
            if json == written {
                continue;
            }
            if write_report_file(&path, &tmp, &json).await {
                written = json;
            }
        }
        // 关闭前最后一份可能还没被 changed() 观察到，退出前再排空一次。
        let json = rx.borrow_and_update().clone();
        if !json.is_empty() && json != written {
            let _ = write_report_file(&path, &tmp, &json).await;
        }
    });
    (tx, task)
}

async fn write_report_file(path: &Path, tmp: &Path, json: &str) -> bool {
    if let Some(parent) = path.parent()
        && let Err(error) = tokio::fs::create_dir_all(parent).await
    {
        tracing::warn!(%error, "建脚本报告目录失败");
        return false;
    }
    let result = async {
        tokio::fs::write(tmp, json).await?;
        tokio::fs::rename(tmp, path).await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, path = %path.display(), "写脚本报告失败");
        return false;
    }
    true
}

/// 把脚本运行时挂到状态上并起喂流任务。
///
/// 失败即返回 `Fault`：脚本加载不过就不该让 daemon 假装在跑脚本。
pub fn attach(
    state: &Arc<AppState>,
    args: &crate::boot::Args,
) -> Result<Option<Arc<ScriptHandle>>, openape_diag::Fault> {
    let Some(path) = args.script.clone() else {
        return Ok(None);
    };
    let worker = resolve_worker(args.script_worker.as_ref())?;
    let options = ScriptOptions {
        path: path.clone(),
        report: args.script_report.clone(),
        worker: Some(worker.clone()),
        lease: args.script_lease.clone(),
        actor: args.script_actor.clone(),
        tick_us: args.script_tick_us.max(100),
        stateful: args.script_stateful,
    };
    let load_error = |error: String| {
        openape_diag::Fault::new(
            openape_diag::FaultCode::from_const(openape_diag::Domain::Session, 46),
            openape_diag::Severity::Fatal,
            format!("脚本 {} 装载失败：{error}", path.display()),
        )
        .with_hint("先跑 `openape script check <file>` 看诊断，再改脚本")
    };
    let duplicate = || load_error("本实例已经挂载脚本".into());
    if state.script.get().is_some() {
        return Err(duplicate());
    }
    let handle = build_handle(state, &options, args.state_dir.as_deref()).map_err(load_error)?;
    let mut tasks = handle
        .tasks
        .try_lock()
        .map_err(|_| load_error("脚本任务初始化冲突".into()))?;
    state.script.set(handle.clone()).map_err(|_| duplicate())?;
    let cancel = handle.cancel.subscribe();
    let feed = tokio::spawn(feed(
        Arc::downgrade(state),
        Arc::clone(&handle.inner),
        cancel,
    ));
    tasks.feed = Some(feed);
    drop(tasks);
    Ok(Some(handle))
}

/// 停止挂在状态上的脚本运行时，并等待喂流与报告任务回收。
///
/// 当前正在执行的脚本写事务会完整结束；尚未开始的批次与意图不再下发。
pub async fn shutdown(state: &AppState) {
    if let Some(handle) = state.script.get() {
        handle.shutdown().await;
    }
}

/// 解析工作进程路径：显式给出 → 环境变量 → daemon 同目录。
fn resolve_worker(explicit: Option<&PathBuf>) -> Result<PathBuf, openape_diag::Fault> {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    let mut candidates = Vec::new();
    if let Some(path) = explicit {
        candidates.push(path.clone());
    }
    if let Ok(path) = std::env::var("OPENAPE_SCRIPT_WORKER") {
        candidates.push(PathBuf::from(path));
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        candidates.push(dir.join(format!("openape-script-worker{suffix}")));
    }
    if let Some(found) = candidates.iter().find(|path| path.is_file()) {
        return Ok(found.clone());
    }
    Err(openape_diag::Fault::new(
        openape_diag::FaultCode::from_const(openape_diag::Domain::Session, 47),
        openape_diag::Severity::Fatal,
        "找不到脚本工作进程 openape-script-worker".to_owned(),
    )
    .with_hint("把它与 daemon 放在同一目录，或用 --script-worker / OPENAPE_SCRIPT_WORKER 指定"))
}

/// 建运行时：读源码、编译、初始化。意图门的地址范围取当前工程的可写量。
fn build_handle(
    state: &Arc<AppState>,
    options: &ScriptOptions,
    state_dir: Option<&Path>,
) -> Result<Arc<ScriptHandle>, String> {
    let source = std::fs::read_to_string(&options.path)
        .map_err(|error| format!("读不了 {}：{error}", options.path.display()))?;
    let program = options
        .worker
        .clone()
        .ok_or_else(|| "没有工作进程路径".to_owned())?;
    let engine = WorkerEngine::new(WorkerConfig::new(program).with_watchdog(WATCHDOG));
    let gate = IntentGate::new(writable_ranges(state));
    let host_config = HostConfig {
        period_us: options.tick_us,
        stateful: options.stateful,
        ..HostConfig::default()
    };
    let mut host = ScriptHost::new(Box::new(engine), host_config, gate);
    if let Some(dir) = state_dir {
        let cache_dir = dir.join(SCRIPT_CACHE_DIR);
        if dir.is_symlink() || cache_dir.is_symlink() {
            return Err("脚本状态或缓存目录不能是符号链接".into());
        }
        let cache = ArtifactCache::open(&cache_dir)
            .map_err(|error| format!("缓存目录 {} 不可用：{error}", cache_dir.display()))?;
        host.load_cached(
            &source,
            &LoadOptions::default(),
            &cache,
            &mapping_digest(state)?,
        )
    } else {
        host.load(&source, &LoadOptions::default())
    }
    .map_err(|error| error.to_string())?;
    let generation = current_generation(state);
    host.init("startup", generation, 0)
        .map_err(|error| error.to_string())?;
    let (reports, report) = match options.report.clone() {
        Some(path) => {
            let (sender, task) = report_writer(path);
            (Some(sender), Some(task))
        }
        None => (None, None),
    };
    let (cancel, _) = tokio::sync::watch::channel(false);
    Ok(Arc::new(ScriptHandle {
        inner: Arc::new(tokio::sync::Mutex::new(Inner {
            host,
            options: options.clone(),
            generation,
            epoch: None,
            report: ScriptReport::default(),
            started: Instant::now(),
            last_report: None,
            reports,
            tick_us: options.tick_us,
        })),
        cancel,
        tasks: tokio::sync::Mutex::new(ScriptTasks { feed: None, report }),
    }))
}

/// 当前有效映射摘要：配置（含适配字段映射）、输入档与变量树。
fn mapping_digest(state: &AppState) -> Result<String, String> {
    let config = state
        .config_tx
        .try_lock()
        .map_err(|_| "配置事务锁正忙，无法固定脚本映射摘要".to_owned())?
        .gate
        .digest()
        .to_owned();
    let mode = match state.mode {
        openape_cal_core::SourceMode::ElfOnly => "elf_only",
        openape_cal_core::SourceMode::WithA2l => "with_a2l",
    };
    let tree = match state.tree() {
        Some(tree) => serde_json::to_string(tree.as_ref())
            .map_err(|error| format!("变量映射无法规范化：{error}"))?,
        None => "null".to_owned(),
    };
    let canonical = format!("mapping=v1\nconfig={config}\nmode={mode}\ntree={tree}\n");
    Ok(sha256_hex(canonical.as_bytes()))
}

/// 工程里可写的地址范围（非观测量）：意图门的第一道，宿主的复核是第二道。
fn writable_ranges(state: &AppState) -> Vec<(u64, usize)> {
    let Some(tree) = state.tree() else {
        return Vec::new();
    };
    tree.iter()
        .filter(|variable| variable.role() != Some(openape_cal_core::Role::Measurement))
        .filter_map(|variable| {
            let len = variable.byte_len()?;
            Some((variable.address().get() as u64, len.get() as usize))
        })
        .collect()
}

/// 当前配置代次。
fn current_generation(state: &AppState) -> u64 {
    match state.config_tx.try_lock() {
        Ok(tx) => tx.gate.revision().get(),
        // 锁被占着说明正在提交：沿用 0，下一批会被代次门拒收后重新对齐。
        Err(_) => 0,
    }
}

fn is_cancelled(cancel: &tokio::sync::watch::Receiver<bool>) -> bool {
    *cancel.borrow() || cancel.is_closed()
}

async fn wait_cancelled(cancel: &mut tokio::sync::watch::Receiver<bool>) {
    if is_cancelled(cancel) {
        return;
    }
    let _ = cancel.changed().await;
}

async fn wait_or_cancel(cancel: &mut tokio::sync::watch::Receiver<bool>, wait: Duration) -> bool {
    if is_cancelled(cancel) {
        return true;
    }
    let fired = tokio::select! {
        biased;
        _ = wait_cancelled(cancel) => true,
        _ = tokio::time::sleep(wait) => false,
    };
    fired || is_cancelled(cancel)
}

/// 喂流任务：等链路起来 → 订阅事件流 → 按拍冲批 → 意图执行 → 周期性写报告。
///
/// 只持弱状态与共享内核，不把 `AppState` 或 `ScriptHandle` 强引用留在任务里。
async fn feed(
    state: Weak<AppState>,
    inner: Arc<tokio::sync::Mutex<Inner>>,
    mut cancel: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        if is_cancelled(&cancel) {
            break;
        }
        let Some(application) = state.upgrade() else {
            break;
        };
        let reader = tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel) => return,
            link = application.link.read() => {
                if link.capture().is_some() {
                    Some(link.events().subscribe())
                } else {
                    None
                }
            }
        };
        drop(application);
        let Some(mut reader) = reader else {
            if wait_or_cancel(&mut cancel, Duration::from_millis(20)).await {
                break;
            }
            continue;
        };
        if consume(&state, &inner, &mut reader, &mut cancel).await {
            break;
        }
        // 流关闭（断链）后回到等待，重连起来再订阅。
        if wait_or_cancel(&mut cancel, Duration::from_millis(20)).await {
            break;
        }
    }
}

/// 消费一条事件流直到它关闭。
///
/// 批窗口按"从本批第一条事件起算"的固定期限切批，不是每次收到事件就重置——
/// 后者在有持续流量时永远等不到静默，批会退化成"读者追上生产者就切"，不再是
/// 一拍一批。
async fn consume(
    state: &Weak<AppState>,
    inner: &Arc<tokio::sync::Mutex<Inner>>,
    reader: &mut EventReader,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> bool {
    let tick_us = inner.lock().await.tick_us;
    let window = Duration::from_micros(tick_us);
    let mut pending = BatchBuilder::default();
    let mut deadline: Option<tokio::time::Instant> = None;
    loop {
        if is_cancelled(cancel) || state.strong_count() == 0 {
            return true;
        }
        let wait = match deadline {
            Some(at) => at.saturating_duration_since(tokio::time::Instant::now()),
            None => window,
        };
        let received = tokio::select! {
            biased;
            _ = wait_cancelled(cancel) => return true,
            result = tokio::time::timeout(wait, reader.recv()) => result,
        };
        match received {
            Ok(Some(record)) => {
                let event = record.event();
                let boundary = (
                    event.config_revision().get(),
                    event.identity().epoch().get(),
                );
                if pending
                    .boundary
                    .is_some_and(|previous| previous != boundary)
                {
                    if flush(state, inner, &mut pending, cancel).await {
                        return true;
                    }
                    deadline = None;
                }
                pending.boundary = Some(boundary);
                pending.gap = pending.gap.saturating_add(reader.take_skipped());
                pending.push(event);
                if deadline.is_none() {
                    deadline = Some(tokio::time::Instant::now() + window);
                }
                if pending.len() >= MAX_UNITS_PER_BATCH
                    || pending.frames.len() >= limits::BATCH_FRAMES
                    || pending.dtos.len() >= limits::BATCH_DTOS
                    || pending.signals.len() >= limits::BATCH_SIGNALS
                {
                    if flush(state, inner, &mut pending, cancel).await {
                        return true;
                    }
                    deadline = None;
                }
            }
            Ok(None) => {
                if flush(state, inner, &mut pending, cancel).await {
                    return true;
                }
                inner.lock().await.write_report(true);
                return false;
            }
            Err(_) => {
                // 窗口到期：有东西就冲一批，没有就空转等下一拍。
                if !pending.is_empty() && flush(state, inner, &mut pending, cancel).await {
                    return true;
                }
                deadline = None;
            }
        }
    }
}

/// 攒一批事件的缓冲区。
#[derive(Default)]
struct BatchBuilder {
    boundary: Option<(u64, u64)>,
    frames: Vec<RawFrameIn>,
    dtos: Vec<DtoIn>,
    signals: Vec<SignalIn>,
    time_us: u64,
    seq: u64,
    first_seq: Option<u64>,
    last_seq: Option<u64>,
    seen: u64,
    /// 本批内的事件序号缺口（流侧滞后丢的事件数）。
    gap: u64,
}

impl BatchBuilder {
    /// 本批载荷单元数。
    fn len(&self) -> usize {
        self.frames.len() + self.dtos.len() + self.signals.len()
    }

    fn is_empty(&self) -> bool {
        self.frames.is_empty() && self.dtos.is_empty() && self.signals.is_empty()
    }

    fn push(&mut self, event: &AdapterEvent) {
        let seq = event.identity().seq().get();
        self.first_seq.get_or_insert(seq);
        self.last_seq = Some(seq);
        self.seen += 1;
        self.time_us = event.timestamp_us();
        self.seq = seq;
        match event.data() {
            EventData::RawCan(frame) => self.frames.push(RawFrameIn {
                id: frame.id(),
                extended: frame.extended(),
                data: frame.data().to_vec(),
            }),
            EventData::XcpDto(dto) => self.dtos.push(DtoIn {
                odt: u16::from(dto.pid()),
                data: dto.payload().to_vec(),
            }),
            EventData::Signal(signal) => self.signals.push(SignalIn {
                key: signal.measurement().to_string(),
                raw: signal.raw().unwrap_or(0),
                physical: signal.physical(),
            }),
            // 缺口事件只进序号对账，不进脚本输入；未知载荷同样不进（宁可少喂不猜）。
            EventData::Gap(_) | _ => {}
        }
    }
}

/// 把攒好的批次交给脚本宿主，并执行它发出的事务意图。
async fn flush(
    state: &Weak<AppState>,
    inner: &Arc<tokio::sync::Mutex<Inner>>,
    pending: &mut BatchBuilder,
    cancel: &tokio::sync::watch::Receiver<bool>,
) -> bool {
    let batch = std::mem::take(pending);
    let Some((generation, epoch)) = batch.boundary else {
        return is_cancelled(cancel);
    };
    if is_cancelled(cancel) || state.strong_count() == 0 {
        return true;
    }
    let mut inner = inner.lock().await;
    if is_cancelled(cancel) {
        return true;
    }
    inner.report.batches += 1;
    let batch_no = inner.report.batches;
    inner.report.last_batch = batch_no;
    inner.report.events_seen += batch.seen;
    inner.report.events_gap += batch.gap;
    if let Some(first) = batch.first_seq
        && inner.report.seq_first.is_none()
    {
        inner.report.seq_first = Some(first);
    }
    if let Some(last) = batch.last_seq {
        inner.report.seq_last = Some(last);
    }
    if generation != inner.generation || inner.epoch != Some(epoch) {
        // 配置换过代：按新代次重新 init，旧状态不留（无状态路径）。
        let digest = format!("generation-{generation}");
        match inner.host.init(&digest, generation, 0) {
            Ok(()) => {
                inner.generation = generation;
                inner.epoch = Some(epoch);
            }
            Err(error) => {
                inner.report.last_detail = Some(error.to_string());
                let stopped = is_cancelled(cancel);
                inner.write_report(stopped);
                return stopped;
            }
        }
    }
    if batch.gap > 0 {
        inner.host.input_gap();
    }
    let units_in = (batch.frames.len() + batch.dtos.len() + batch.signals.len()) as u64;
    inner.report.units_in += units_in;
    let input = BatchIn {
        batch_no,
        generation: inner.generation,
        epoch,
        time_us: batch.time_us,
        seq: batch.seq,
        frames: batch.frames,
        dtos: batch.dtos,
        signals: batch.signals,
    };
    if let Err(error) = inner.host.submit(input) {
        inner.report.last_detail = Some(error.to_string());
        let stopped = is_cancelled(cancel);
        inner.write_report(stopped);
        return stopped;
    }
    let outcomes = inner.host.service();
    let mut state_gone = false;
    for outcome in outcomes {
        match outcome {
            StepOutcome::Committed { .. } => {
                inner.report.units_committed += units_in;
                // 意图从宿主队列里取走再执行：不排空的话队列会一直涨到上限，之后
                // 每批提交都返回 busy，"待确认意图"也永远不清零。
                let queued = inner.host.take_intents();
                if queued.is_empty() {
                    continue;
                }
                let token = parse_token(&inner.options.lease);
                // 意图逐条执行：出现未确认就停手，本批剩余的不再下发（不重放）。
                let mut stop = false;
                for (_, intent) in &queued {
                    if stop || state_gone || is_cancelled(cancel) {
                        inner.report.intents_skipped += 1;
                        continue;
                    }
                    let Some(application) = state.upgrade() else {
                        inner.report.intents_skipped += 1;
                        state_gone = true;
                        continue;
                    };
                    let outcome = OpenApeService::new(application)
                        .execute_script_intent(token.as_ref(), inner.generation, epoch, intent)
                        .await;
                    match &outcome {
                        IntentOutcome::Executed { .. } => inner.report.intents_executed += 1,
                        IntentOutcome::Rejected { detail, .. } => {
                            inner.report.intents_rejected += 1;
                            inner.report.last_detail = Some(detail.clone());
                        }
                        IntentOutcome::Unconfirmed { detail } => {
                            inner.report.intents_unconfirmed += 1;
                            inner.report.last_detail = Some(detail.clone());
                            stop = true;
                        }
                    }
                }
            }
            StepOutcome::Rejected { error, .. } => {
                inner.report.last_detail = Some(error.to_string());
            }
            other => {
                inner.report.last_detail = Some(format!("{other:?}"));
            }
        }
    }
    let stopped = state_gone || is_cancelled(cancel);
    inner.write_report(stopped);
    stopped
}

/// 解析写权令牌。格式不对就当作没有。
fn parse_token(raw: &Option<String>) -> Option<openape_session::LeaseToken> {
    raw.as_deref()
        .and_then(|text| openape_session::LeaseToken::parse_wire(text.trim()).ok())
}

/// 走既有事务入口执行一条意图。
///
/// 这是 daemon 侧唯一一处把脚本意图变成设备写入的地方：参数校验、写权、独占
/// 会话与审计都在 [`OpenApeService::execute_script_intent`] 里，不在脚本 crate 里
/// 再写一遍。M9-04 的交互租约复核加在同一处。
pub async fn execute_intent(
    state: &Arc<AppState>,
    token: Option<&openape_session::LeaseToken>,
    generation: u64,
    intent: &TxIntent,
) -> IntentOutcome {
    let service = OpenApeService::new(Arc::clone(state));
    let epoch = state.link().await.events().metadata().epoch().get();
    service
        .execute_script_intent(token, generation, epoch, intent)
        .await
}

/// 当前配置代次（脚本意图的复核基线）。
///
/// 只在测试与诊断里调：热路径上的代次由喂流任务在读配置锁时取。
pub async fn generation_of(state: &Arc<AppState>) -> u64 {
    state.config_tx.lock().await.gate.revision().get()
}

/// 从同一本写权簿里申请一个令牌。
///
/// 生产路径是 `WriteLease/Acquire` RPC（网关按方法授权）；这里给测试与本地
/// 编排用，走的是**同一本** `WriteLeaseBook`，不是另一套权限。
pub async fn grant_lease(
    state: &Arc<AppState>,
    kind: &str,
    name: &str,
) -> Result<openape_session::LeaseToken, String> {
    let actor =
        openape_session::Actor::parse(kind, name).map_err(|error| error.message().to_owned())?;
    let mut book = state.leases.lock().await;
    let grant = book
        .acquire(actor, Instant::now())
        .map_err(|error| error.message().to_owned())?;
    Ok(grant.token().clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_cal_core::{Address, ElemType, Role, SourceMode, Symbol, Variable, VariableTree};

    /// 意图门只放可写目标：明确标成观测量的地址不进白名单。
    #[test]
    fn writable_ranges_skip_measurements() {
        let writable = Variable::new(
            Symbol::new("cal_kp").expect("符号"),
            Address::new(0x1000),
            ElemType::U16,
        )
        .with_role(Role::Characteristic);
        let read_only = Variable::new(
            Symbol::new("obs_rpm").expect("符号"),
            Address::new(0x2000),
            ElemType::U16,
        )
        .with_role(Role::Measurement);
        let tree = VariableTree::new(vec![writable, read_only]).expect("树");
        let state = AppState::idle(Arc::new(openape_diag::Metrics::new()))
            .with_tree(tree, SourceMode::ElfOnly);
        let ranges = writable_ranges(&state);
        assert!(
            ranges.contains(&(0x1000, 2)),
            "可写量应进白名单：{ranges:?}"
        );
        assert!(
            !ranges.iter().any(|(address, _)| *address == 0x2000),
            "观测量不得进白名单：{ranges:?}"
        );
    }

    /// 映射摘要必须稳定，并把变量树与输入档纳入缓存键。
    #[test]
    fn mapping_digest_tracks_tree_and_mode() {
        let variable = Variable::new(
            Symbol::new("cal_kp").expect("符号"),
            Address::new(0x1000),
            ElemType::U16,
        )
        .with_role(Role::Characteristic);
        let tree = VariableTree::new(vec![variable]).expect("树");
        let empty = AppState::idle(Arc::new(openape_diag::Metrics::new()));
        let base = mapping_digest(&empty).expect("映射摘要");
        assert_eq!(
            base,
            mapping_digest(&empty).expect("映射摘要"),
            "同一映射必须得到同一摘要"
        );

        let elf = AppState::idle(Arc::new(openape_diag::Metrics::new()))
            .with_tree(tree.clone(), SourceMode::ElfOnly);
        let elf_digest = mapping_digest(&elf).expect("映射摘要");
        assert_ne!(base, elf_digest, "变量树变化必须换缓存键");

        let a2l = AppState::idle(Arc::new(openape_diag::Metrics::new()))
            .with_tree(tree, SourceMode::WithA2l);
        assert_ne!(
            elf_digest,
            mapping_digest(&a2l).expect("映射摘要"),
            "输入档变化必须换缓存键"
        );
    }
}
