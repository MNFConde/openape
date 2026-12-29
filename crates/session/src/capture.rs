//! DAQ 采集泵：从采集来源连续收 DTO，解码后推进样本流。
//!
//! 一次采集只有一个读者。XCP 的 CTO 响应与 DTO 数据走同一个接收端，两个任务
//! 同时 `recv` 会互相吃掉对方的帧——所以本阶段由 daemon 独占设备与总线：它既
//! 是唯一读者，也是唯一命令发起方（M2-14 的 `--via-daemon` 复用同一会话）。
//!
//! 来源形态由 [`crate::source`] 决定：帧来源走"响应标识符过滤 → DBC 旁路 →
//! 按档案剥头 → 相对编号还原"；原生协议来源交付的已经是绝对 ODT 编号与载荷，
//! 直接推进样本流，不再剥头。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use openape_cal_core::adapter::{EventData, FrameFormat, GapReason, RawCanFrame, XcpDto};
use openape_diag::{Domain, Fault, FaultCode, Metrics, Severity};
use openape_xcp::DaqLayout;
use openape_xcp_proto::dto_profile::{self, DtoProfile, PidKind};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::daq_stream::{DEFAULT_CAPACITY, DaqStats, DaqStream};
use crate::event::EventSink;
use crate::seq;
use crate::source::{CaptureSource, Captured, FrameChannel, Received};

/// 每次等待接收的时长。暂停握手的确认窗口也由它推出来。
const RECV_SLICE: Duration = Duration::from_millis(50);

/// 等泵自己收工的宽限期。
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

/// 命令通道容量。暂停、独占、恢复与收工交错时留几个位足够。
const CMD_QUEUE: usize = 8;

/// 采集泵的控制命令。
///
/// 为什么用命令通道而不是共享标志位：暂停要**可确认**。置一个 `AtomicBool`
/// 之后泵若正卡在 `bus.recv(50ms)` 里，它仍会吃掉命令事务正在等的响应帧——
/// 那是个真竞态，只是窗口小到平时看不见。
enum PumpCmd {
    /// 暂停并回执：泵收到后先回 ack，再在命令通道上等下一步。
    Pause(oneshot::Sender<()>),
    /// 事务独占；控制端丢弃即按旧配置恢复。
    Exclusive(oneshot::Sender<()>, mpsc::Receiver<PumpControl>),
    /// 恢复。不需要回执：晚一个 recv 周期恢复不影响正确性。
    Resume,
    /// 正常收工：泵在两次 recv 之间自己退出。
    Shutdown,
}

/// 独占期间交给泵的最终决定。
pub(crate) enum PumpControl {
    Frame(openape_bus::CanFrame),
    /// 用新布局继续同一条流。
    Replace {
        layout: DaqLayout,
        done: oneshot::Sender<()>,
    },
    /// 从站配置已经不可信时永久停泵。
    Stop {
        done: oneshot::Sender<()>,
    },
}

/// 独占事务对采集泵的最终控制权。
///
/// 丢弃它等于让泵按旧布局恢复；显式 [`Self::replace`] 才会切换新布局，
/// 因而事务中的失败路径天然保留原采集。
pub(crate) struct PumpLease {
    control: Option<mpsc::Sender<PumpControl>>,
}

impl PumpLease {
    pub(crate) fn relay(&self) -> Option<mpsc::WeakSender<PumpControl>> {
        self.control.as_ref().map(mpsc::Sender::downgrade)
    }
    pub(crate) async fn replace(
        &mut self,
        layout: DaqLayout,
    ) -> Result<(), crate::tx::Unavailable> {
        let control = self.control.as_ref().ok_or(crate::tx::Unavailable)?;
        let (done, ack) = oneshot::channel();
        control
            .send(PumpControl::Replace { layout, done })
            .await
            .map_err(|_| crate::tx::Unavailable)?;
        wait_for_pump(ack).await
    }

    pub(crate) async fn stop(&mut self) -> Result<(), crate::tx::Unavailable> {
        let Some(control) = self.control.take() else {
            return Ok(());
        };
        let (done, ack) = oneshot::channel();
        if control.send(PumpControl::Stop { done }).await.is_err() {
            return Ok(());
        }
        wait_for_pump(ack).await
    }
}

async fn wait_for_pump(done: oneshot::Receiver<()>) -> Result<(), crate::tx::Unavailable> {
    done.await.map_err(|_| crate::tx::Unavailable)
}

/// 一次运行中的采集。丢弃即停泵，样本流随之关闭。
#[derive(Debug)]
pub struct DaqCapture {
    can: std::sync::Weak<crate::CanSignalStream>,
    stream: Arc<DaqStream>,
    events: Option<Arc<crate::EventStream>>,
    cmd: mpsc::Sender<PumpCmd>,
    task: Option<JoinHandle<()>>,
    active: Arc<AtomicBool>,
}

impl DaqCapture {
    /// 只在配置了 DBC 且接收泵仍在运行时建立订阅。
    pub fn subscribe_can(&self) -> Option<crate::CanSignalReader> {
        self.can.upgrade().map(|stream| stream.subscribe())
    }

    /// 统一事件流。没给身份发放器时是 `None`——旧路径不凭空造一条流出来。
    pub fn events(&self) -> Option<&crate::EventStream> {
        self.events.as_deref()
    }

    pub(crate) async fn exclusive(&self) -> Result<PumpLease, crate::tx::Unavailable> {
        let (ack, ready) = oneshot::channel();
        let (control, controls) = mpsc::channel(1024);
        let deadline = tokio::time::Instant::now() + RECV_SLICE * 4;
        if !matches!(
            tokio::time::timeout_at(deadline, self.cmd.send(PumpCmd::Exclusive(ack, controls)))
                .await,
            Ok(Ok(()))
        ) {
            tracing::warn!(stage = "not_enqueued", "独占请求未入队，未下发设备命令");
            return Err(crate::tx::Unavailable);
        }
        if !matches!(tokio::time::timeout_at(deadline, ready).await, Ok(Ok(()))) {
            tracing::warn!(
                stage = "queued_unconfirmed",
                "独占请求已入队但未取得租约，未下发设备命令"
            );
            return Err(crate::tx::Unavailable);
        }
        Ok(PumpLease {
            control: Some(control),
        })
    }

    /// 样本流。多个消费者各自 `subscribe`。
    pub fn stream(&self) -> &DaqStream {
        &self.stream
    }

    /// 采集侧的统计。
    pub fn stats(&self) -> DaqStats {
        self.stream.stats()
    }

    /// 采集泵当前是否配置了非空 DAQ 且仍可交付样本。
    ///
    /// 普通独占写事务期间配置仍属有效，这里保持 `true`；重配切换到空
    /// 布局、总线永久断开或旧配置无法恢复时会变为 `false`。
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire) || self.can.strong_count() > 0
    }

    /// 暂停采集并等泵确认。
    ///
    /// 回执之后泵才真的不再 `recv`，命令事务这时拿得到自己的响应帧。暂停期间
    /// 的 DTO 仍会留在总线接收队列里，恢复后按序处理——不是丢弃。
    ///
    /// 超时只 warn 不报错：泵可能已经因为总线没了而退出，这不该让写路径失败，
    /// 但必须留痕——否则"暂停没生效"会以偶发错帧的形式出现在很久以后。
    pub async fn pause(&self) {
        let (ack_tx, ack_rx) = oneshot::channel();
        let window = RECV_SLICE * 2;
        let deadline = tokio::time::Instant::now() + window;
        if !matches!(
            tokio::time::timeout_at(deadline, self.cmd.send(PumpCmd::Pause(ack_tx))).await,
            Ok(Ok(()))
        ) {
            tracing::warn!(stage = "not_enqueued", "暂停命令未入队");
            return;
        }
        match tokio::time::timeout_at(deadline, ack_rx).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => tracing::warn!("采集泵在确认前退出，暂停只到了半路"),
            Err(_) => tracing::warn!(
                window_ms = window.as_millis(),
                "采集泵没有在窗口内确认暂停：命令响应帧可能仍被泵吃掉"
            ),
        }
    }

    /// 恢复采集。不需要确认，队列满或泵已退出都只留痕。
    pub fn resume(&self) {
        if self.cmd.try_send(PumpCmd::Resume).is_err() {
            tracing::warn!("采集泵已退出或命令队列已满，恢复命令没有送达");
        }
    }

    /// 让泵自己收工。
    ///
    /// 为什么不是 `CancellationToken`：泵不持锁、不写文件，abort 不会破坏任何
    /// 不变量，所以 [`Drop`] 里的 abort 可以继续当兜底。但正常路径走命令通道，
    /// 泵在两次 recv 之间自己退出，样本流的关闭与计数收尾都还能走到。
    pub async fn shutdown(mut self) {
        let deadline = tokio::time::Instant::now() + SHUTDOWN_GRACE;
        let _ = tokio::time::timeout_at(deadline, self.cmd.send(PumpCmd::Shutdown)).await;
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout_at(deadline, &mut task).await.is_err()
        {
            task.abort();
            let _ = task.await;
            self.stream.close();
        }
    }
}

impl Drop for DaqCapture {
    fn drop(&mut self) {
        // 兜底：正常路径已由 `shutdown` 收工，走到这里说明调用方直接丢了句柄。
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// 起泵。`layout` 来自 `configure_daq`，用它判断哪些 DTO 编号属于本次采集。
///
/// 带了 DBC 绑定而来源没有帧通道时明确拒绝：DBC 解码吃的是原始帧，原生协议
/// 来源不伪造 CAN 帧来凑。
///
/// `sequencer` 给了就同时建一条统一事件流：原始帧、DTO、已解析信号与缺口走
/// 同一个标准模型。身份发放器由装配侧给，泵不自己造实例标识。
pub(crate) fn spawn(
    source: Arc<dyn CaptureSource>,
    layout: DaqLayout,
    config: &CaptureConfig,
    sequencer: Option<crate::EventSequencer>,
) -> Result<DaqCapture, Fault> {
    let frames = source.frames();
    if config.dbc.is_some() && frames.is_none() {
        return Err(no_frames_fault("DBC 解码"));
    }
    let capacity = config.capacity;
    let metrics = config.metrics.clone();
    let mut stream = match metrics {
        Some(metrics) => DaqStream::with_metrics(capacity, metrics),
        None => DaqStream::new(capacity),
    };
    // 回放构造与采集启动之间可能发生调度停顿。CAN 与 DAQ 必须共享日志零点。
    let origin = frames
        .as_ref()
        .and_then(|frames| frames.bus.timestamp_origin());
    if let Some(origin) = origin {
        stream.epoch = origin;
    }
    let stream = Arc::new(stream);
    // 事件流与 DAQ、CAN 信号流共用同一原点：总线给了固定原点（回放，D-25）
    // 就标 `replay_origin`，否则按采集起点算。
    let (events, sink) = match sequencer {
        Some(sequencer) => {
            let (epoch, time_origin) = match origin {
                Some(origin) => (origin, openape_cal_core::adapter::TimeOrigin::ReplayOrigin),
                None => (
                    stream.epoch,
                    openape_cal_core::adapter::TimeOrigin::CaptureStart,
                ),
            };
            let events = Arc::new(crate::EventStream::new(
                capacity,
                sequencer.metadata(),
                epoch,
                time_origin,
            ));
            let sink = EventSink::new(Arc::clone(&events), sequencer);
            (Some(events), Some(sink))
        }
        None => (None, None),
    };
    let (cmd, cmd_rx) = mpsc::channel(CMD_QUEUE);
    let worker = Arc::clone(&stream);
    let dto = config.dto;
    let active = Arc::new(AtomicBool::new(!layout.is_empty()));
    let worker_active = Arc::clone(&active);
    let feed = config.dbc.clone().map(|binding| {
        (
            binding,
            Arc::new(crate::CanSignalStream::new(capacity, stream.epoch)),
        )
    });
    let can = feed
        .as_ref()
        .map(|(_, stream)| Arc::downgrade(stream))
        .unwrap_or_default();
    let task = tokio::spawn(async move {
        pump(
            source,
            frames,
            layout,
            dto,
            worker,
            worker_active,
            cmd_rx,
            feed,
            sink,
        )
        .await;
    });
    Ok(DaqCapture {
        can,
        stream,
        events,
        cmd,
        task: Some(task),
        active,
    })
}

/// 来源没有帧通道时的统一故障。原始发送与 DBC 解码共用这一条。
pub(crate) fn no_frames_fault(capability: &str) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Session, seq::NO_FRAMES),
        Severity::Error,
        format!("当前采集来源没有原始帧通道，做不了{capability}"),
    )
    .with_hint(
        "原始帧能力只属于帧中继来源（CAN、UDP、socketcand、回放）；原生协议设备请走 XCP 命令",
    )
}

#[allow(clippy::too_many_arguments)]
async fn pump(
    source: Arc<dyn CaptureSource>,
    frames: Option<FrameChannel>,
    layout: DaqLayout,
    dto: &'static DtoProfile,
    stream: Arc<DaqStream>,
    active: Arc<AtomicBool>,
    mut cmd_rx: mpsc::Receiver<PumpCmd>,
    feed: Option<(Arc<crate::DbcBinding>, Arc<crate::CanSignalStream>)>,
    events: Option<EventSink>,
) {
    let mut layout = Arc::new(layout);
    let mut warned = false;
    let mut last_epoch = None;
    let dto_device_source = format!("dto-profile:{}", dto.name);
    // 有事件流时原始帧本身也是观测量：不因为没有 DAQ 配置就停摆。
    let observes_frames = events.is_some();
    let mut exclusive: Option<mpsc::Receiver<PumpControl>> = None;
    loop {
        let received = if let Some(control) = exclusive.as_mut() {
            match control.recv().await {
                Some(PumpControl::Frame(frame)) => Received::Data(Captured::Frame(frame)),
                Some(PumpControl::Replace { layout: next, done }) => {
                    layout = Arc::new(next);
                    active.store(!layout.is_empty(), Ordering::Release);
                    // 切换布局不交还接收权，直到独占守卫释放。
                    let _ = done.send(());
                    continue;
                }
                Some(PumpControl::Stop { done }) => {
                    active.store(false, Ordering::Release);
                    stream.close();
                    let _ = done.send(());
                    break;
                }
                None => {
                    exclusive = None;
                    continue;
                }
            }
        } else {
            let command = if layout.is_empty() && feed.is_none() && !observes_frames {
                match cmd_rx.recv().await {
                    Some(cmd) => Some(cmd),
                    None => break,
                }
            } else {
                match cmd_rx.try_recv() {
                    Ok(cmd) => Some(cmd),
                    Err(mpsc::error::TryRecvError::Empty) => None,
                    Err(mpsc::error::TryRecvError::Disconnected) => break,
                }
            };
            match command {
                Some(PumpCmd::Exclusive(ack, control)) => {
                    if ack.send(()).is_ok() {
                        exclusive = Some(control);
                    }
                    continue;
                }
                Some(PumpCmd::Pause(ack)) => {
                    if ack.send(()).is_ok()
                        && matches!(wait_while_paused(&mut cmd_rx).await, PumpAction::Stop)
                    {
                        break;
                    }
                    continue;
                }
                Some(PumpCmd::Resume) => continue,
                Some(PumpCmd::Shutdown) => break,
                None => match source.recv(RECV_SLICE).await {
                    Ok(received) => received,
                    Err(fault) => {
                        tracing::warn!(%fault,"采集来源报错，采集泵退出");
                        break;
                    }
                },
            }
        };
        match received {
            Received::Timeout => continue,
            // 来源终止：泵也就没有输入了。
            Received::Terminated => break,
            Received::Data(Captured::Dto(native)) => {
                // 原生协议已经给到绝对 ODT 编号与载荷，这里不再剥头、不再换算
                // 编号。不认识的编号同样不猜。
                let at = native.at.unwrap_or_else(Instant::now);
                if layout.decode(native.pid, &native.payload).is_none() {
                    stream.record_rejected();
                    if !emit(
                        &events,
                        &mut last_epoch,
                        at,
                        None,
                        gap_event(GapReason::RejectedInput, 1),
                        None,
                    ) {
                        break;
                    }
                    continue;
                }
                if !emit(
                    &events,
                    &mut last_epoch,
                    at,
                    None,
                    EventData::XcpDto(XcpDto::new(native.pid, native.payload.clone())),
                    Some(layout.clone()),
                ) {
                    break;
                }
                stream.push_packet(native.pid, at, native.payload, Some(layout.clone()));
            }
            Received::Data(Captured::Frame(frame)) => {
                // 帧路径只在有帧通道时成立；没有通道却收到帧说明实现自相矛盾。
                let Some(frames) = frames.as_ref() else {
                    stream.record_rejected();
                    continue;
                };
                let at = frame.timestamp.unwrap_or_else(Instant::now);
                // 命令响应与 DAQ 数据共用接收端：只认响应标识符上的帧，别把
                // CTO 当成 DTO。响应标识符上的字节要等剥头与布局确认之后才
                // 广播——剥不成的可能是命令响应（GET_SEED 的种子、UNLOCK 的
                // 密钥），观测面不许看到它的内容。
                let is_response = frame.id == frames.response_id;
                if !is_response
                    && !emit(
                        &events,
                        &mut last_epoch,
                        at,
                        None,
                        EventData::RawCan(raw_can(&frame)),
                        None,
                    )
                {
                    break;
                }
                if let Some((binding, output)) = &feed {
                    match binding.decode_frame(&frame) {
                        Ok(Some(values)) => {
                            for value in values {
                                if !emit(
                                    &events,
                                    &mut last_epoch,
                                    at,
                                    None,
                                    EventData::Signal(openape_cal_core::adapter::SignalValue::new(
                                        value.measurement_id().clone(),
                                        Some(value.raw()),
                                        value.physical(),
                                        value.signal().unit().to_owned(),
                                    )),
                                    None,
                                ) {
                                    break;
                                }
                                output.push_at(
                                    value.signal_arc(),
                                    value.raw(),
                                    value.physical(),
                                    at,
                                );
                            }
                        }
                        Err(_) => output.record_rejected(),
                        Ok(None) => {}
                    }
                }
                let Some(split) = is_response.then(|| dto_profile::split(dto, &frame.data)) else {
                    continue;
                };
                // 按对端档案剥头（D-27）。档案不符或帧被截断就当它不是 DTO
                // 跳过——头长猜错比丢一帧糟得多：头字节混进载荷会让曲线看着
                // 有数、实际全错。
                let Ok(decoded) = split else {
                    stream.record_rejected();
                    // 只喊一次：一万帧里每帧喊一声只会把日志刷满，而这通常
                    // 是「档案配错」这一个确定性错误，不是一个持续故障。
                    if !warned {
                        warned = true;
                        tracing::warn!(
                            profile = dto.name,
                            "有帧按 DTO 档案解不出来（已计入 rejected）：若整段采集一条样本都没有，多半是 --dto-header 与从站不符"
                        );
                    }
                    if !emit(
                        &events,
                        &mut last_epoch,
                        at,
                        None,
                        gap_event(GapReason::RejectedInput, 1),
                        None,
                    ) {
                        break;
                    }
                    continue;
                };
                // 编号语义由档案声明（D-27）：绝对号直接用；list 内相对号
                // 要用「该 list 的首个绝对编号」还原——拿相对号当绝对号用
                // 能解出数，但解的是别的信号，比报错难查得多。
                let pid = match dto.pid {
                    PidKind::Absolute => Some(decoded.pid),
                    PidKind::RelativeToDaqList => decoded
                        .daq_list
                        .and_then(|list| layout.absolute_pid(list, decoded.pid)),
                };
                let Some(pid) = pid else {
                    stream.record_rejected();
                    if !emit(
                        &events,
                        &mut last_epoch,
                        at,
                        None,
                        gap_event(GapReason::RejectedInput, 1),
                        None,
                    ) {
                        break;
                    }
                    continue;
                };
                // 不认识的 ODT 编号不猜：多半是上一轮采集的残留帧。
                if layout.decode(pid, decoded.payload).is_none() {
                    stream.record_rejected();
                    if !emit(
                        &events,
                        &mut last_epoch,
                        at,
                        None,
                        gap_event(GapReason::RejectedInput, 1),
                        None,
                    ) {
                        break;
                    }
                    continue;
                }
                // 确认是 DTO 之后才把响应标识符上的原始字节放上观测面。
                if !emit(
                    &events,
                    &mut last_epoch,
                    at,
                    None,
                    EventData::RawCan(raw_can(&frame)),
                    None,
                ) {
                    break;
                }
                if !emit(
                    &events,
                    &mut last_epoch,
                    at,
                    // 从站自己的时间戳只提取不解释（D-27）：附在事件上并标来源
                    // 与单位，不混进相对时间轴，也不假设它是微秒。
                    decoded.timestamp.map(|value| {
                        openape_cal_core::adapter::DeviceTimestamp::new(
                            dto_device_source.clone(),
                            "raw",
                            u64::from(value),
                        )
                    }),
                    EventData::XcpDto(XcpDto::new(pid, decoded.payload.to_vec())),
                    Some(layout.clone()),
                ) {
                    break;
                }
                stream.push_packet(pid, at, decoded.payload.to_vec(), Some(layout.clone()));
            }
        }
    }
    active.store(false, Ordering::Release);
    stream.close();
    if let Some(sink) = &events {
        sink.stream().close();
    }
}

/// 推一条事件。没有事件流时是空操作；身份计数到顶时返回 `false`，泵据此停机
/// 并留痕——计数不回绕，宁可少一段流。
fn emit(
    events: &Option<EventSink>,
    last_epoch: &mut Option<openape_cal_core::adapter::ConnectionEpoch>,
    at: Instant,
    device: Option<openape_cal_core::adapter::DeviceTimestamp>,
    data: EventData,
    layout: Option<Arc<DaqLayout>>,
) -> bool {
    match events {
        Some(sink) => {
            let ok = sink.emit(last_epoch, at, device, data, layout);
            if !ok {
                tracing::error!("事件身份计数到顶，采集泵停止出流：计数不落盘也不回绕");
            }
            ok
        }
        None => true,
    }
}

fn gap_event(reason: GapReason, skipped: u64) -> EventData {
    EventData::Gap(openape_cal_core::adapter::Gap::new(reason, skipped))
}

/// 一帧总线帧变原始帧事件。标识符类型照实记，字节照实带。
fn raw_can(frame: &openape_bus::CanFrame) -> RawCanFrame {
    let (id, extended) = match frame.id {
        openape_bus::CanId::Standard(raw) => (u32::from(raw), false),
        openape_bus::CanId::Extended(raw) => (raw, true),
    };
    RawCanFrame::new(
        id,
        extended,
        frame.data.clone(),
        frame_format(frame.data.len()),
    )
}

/// 帧格式凭证据定：经典 CAN 的上限是 8 字节，超了就是 FD；8 字节以内没有
/// 证据只能记未知。`bus::CanFrame` 没有独立的 FD 位，通道能力
/// （`BusCapabilities::can_fd`）说的是通道不是帧，不拿来猜。
fn frame_format(len: usize) -> FrameFormat {
    if len > 8 {
        FrameFormat::Fd
    } else {
        FrameFormat::Unknown
    }
}

enum PumpAction {
    Continue,
    Stop,
}

async fn wait_while_paused(cmd_rx: &mut mpsc::Receiver<PumpCmd>) -> PumpAction {
    loop {
        match cmd_rx.recv().await {
            Some(PumpCmd::Resume) => return PumpAction::Continue,
            Some(PumpCmd::Pause(ack)) => {
                let _ = ack.send(());
            }
            // 外部显式暂停期间不接管独占事务；调用方会收到不可用。
            Some(PumpCmd::Exclusive(..)) => {}
            Some(PumpCmd::Shutdown) | None => return PumpAction::Stop,
        }
    }
}

/// 采集参数。
#[derive(Debug, Clone)]
pub struct CaptureConfig {
    /// 由同一个接收泵处理的 DBC 绑定。
    pub dbc: Option<Arc<crate::DbcBinding>>,
    /// 缓冲容量（样本数）。
    pub capacity: usize,
    /// 指标出口。给了它，`push` 才会更新 `daq_frames` 与 `queue_depth`——
    /// 不挂的话指标恒为零，看起来像"没在采集"。
    pub metrics: Option<Arc<Metrics>>,
    /// 对端的 DTO 头布局档案（D-27）。默认是标准 `[PID][数据]`；连私有头
    /// 的从站（如 XCPlite）必须换成对应档案，否则头字节会被当成载荷。
    pub dto: &'static DtoProfile,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            dbc: None,
            capacity: DEFAULT_CAPACITY,
            metrics: None,
            dto: &dto_profile::STANDARD,
        }
    }
}

impl CaptureConfig {
    /// 顺带更新指标出口。
    pub fn with_metrics(mut self, metrics: Arc<Metrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// 按对端档案切 DTO。档案来自 `openape_xcp_proto::dto_profile`。
    pub fn with_dto(mut self, dto: &'static DtoProfile) -> Self {
        self.dto = dto;
        self
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use openape_bus::{Bus, BusCapabilities, BusError, CanFrame, CanId};
    use openape_cal_core::ByteLen;
    use openape_xcp::DaqLayout;

    use super::*;
    use crate::source::{FrameSource, NativeDto};

    /// 按顺序吐出预先塞进去的帧，吐完就超时。
    struct ScriptedBus {
        frames: Mutex<VecDeque<CanFrame>>,
    }

    impl ScriptedBus {
        fn new(frames: Vec<CanFrame>) -> Self {
            Self {
                frames: Mutex::new(frames.into()),
            }
        }
    }

    #[async_trait]
    impl Bus for ScriptedBus {
        fn backend(&self) -> &'static str {
            "scripted"
        }

        fn channel(&self) -> &str {
            "mock0"
        }

        fn capabilities(&self) -> BusCapabilities {
            BusCapabilities::CLASSIC_SOFT_TIMESTAMP
        }

        async fn send(&self, _frame: CanFrame) -> Result<(), BusError> {
            Ok(())
        }

        async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
            let frame = self.frames.lock().expect("锁未中毒").pop_front();
            match frame {
                Some(frame) => Ok(frame),
                // 夹具必须遵守契约：期限内等待再报超时。立刻返回超时会让采集
                // 泵空转（真实总线不是这样），测试会挂死而不是失败。
                None => {
                    tokio::time::sleep(timeout).await;
                    Err(BusError::Timeout {
                        waited_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    })
                }
            }
        }
    }

    fn dto(pid: u8, values: &[u8]) -> CanFrame {
        let mut data = vec![pid];
        data.extend_from_slice(values);
        CanFrame {
            id: CanId::standard(0x601).expect("合法"),
            data,
            timestamp: None,
        }
    }

    /// 整帧原样送出（帧首不强行当 PID：私有头的从站首字节不一定是我们认的编号）。
    fn raw(data: &[u8]) -> CanFrame {
        CanFrame {
            id: CanId::standard(0x601).expect("合法"),
            data: data.to_vec(),
            timestamp: None,
        }
    }

    fn layout_with(pid: u8, len: u16) -> DaqLayout {
        let mut layout = DaqLayout::default();
        layout.insert_odt(pid, &[ByteLen::new(len).expect("测试长度非零")]);
        layout
    }

    fn frame_source(bus: Arc<dyn Bus>) -> Arc<dyn CaptureSource> {
        Arc::new(FrameSource::new(bus, response_id()))
    }

    #[tokio::test]
    async fn a_dto_frame_becomes_one_sample() {
        let bus = Arc::new(ScriptedBus::new(vec![dto(0, &[0x11, 0x22, 0x33])]));
        let capture = spawn(
            frame_source(bus),
            layout_with(0, 3),
            &CaptureConfig::default(),
            None,
        )
        .expect("帧来源可以起泵");
        let mut reader = capture.stream().subscribe();
        let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("不该超时")
            .expect("应有一条样本");
        assert_eq!(sample.pid, 0);
        assert_eq!(sample.payload, vec![0x11, 0x22, 0x33]);
    }

    #[tokio::test]
    async fn frames_on_other_ids_and_unknown_pids_are_ignored() {
        let mut wrong_id = dto(0, &[1]);
        wrong_id.id = CanId::standard(0x600).expect("合法");
        let bus = Arc::new(ScriptedBus::new(vec![
            wrong_id,
            dto(9, &[7]),
            dto(0, &[0xAA]),
        ]));
        let capture = spawn(
            frame_source(bus),
            layout_with(0, 1),
            &CaptureConfig::default(),
            None,
        )
        .expect("帧来源可以起泵");
        let mut reader = capture.stream().subscribe();
        let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("不该超时")
            .expect("应有一条样本");
        assert_eq!(sample.payload, vec![0xAA]);
        let stats = capture.stats();
        assert_eq!(stats.produced, 1, "只有合法 DTO 进入样本流");
        assert_eq!(
            stats.rejected, 1,
            "未知 PID 帧要计入 rejected，错误 ID 不计"
        );
    }

    #[tokio::test]
    async fn a_relative_pid_becomes_the_absolute_odt_number() {
        // 私有头带 list 号与 list 内相对号：绝对号 = 该 list 首号 + 相对号。
        // 采样流里的 pid 必须是绝对号，否则查 DaqLayout 一定错位。
        let frame = raw(&[0x01, 0xAA, 0x00, 0x00, 0x03, 0x02, 0x01, 0x00, 0x44, 0x55]);
        let bus = Arc::new(ScriptedBus::new(vec![frame]));
        let mut layout = DaqLayout::default();
        layout.insert_list(0, 4);
        layout.insert_odt(5, &[ByteLen::new(2).expect("非零")]);
        let config = CaptureConfig::default().with_dto(&openape_xcp_proto::dto_profile::XCPLITE);
        let capture = spawn(frame_source(bus), layout, &config, None).expect("帧来源可以起泵");
        let mut reader = capture.stream().subscribe();
        let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("不该超时")
            .expect("应有一条样本");
        assert_eq!(sample.pid, 5, "相对 1 + 首号 4");
        assert_eq!(sample.payload, vec![0x44, 0x55]);
    }

    #[tokio::test]
    async fn a_relative_pid_with_no_known_list_is_rejected_not_guessed() {
        // 档案说编号是相对的，帧里却没有可用 list 首号：跳过并计数，
        // 绝不把相对号当绝对号用——那样能解出数，但解的是别人的信号。
        let frame = raw(&[0x00, 0xAA, 0x07, 0x00, 0x03, 0x02, 0x01, 0x00, 0x11, 0x22]);
        let bus = Arc::new(ScriptedBus::new(vec![frame]));
        let config = CaptureConfig::default().with_dto(&openape_xcp_proto::dto_profile::XCPLITE);
        let capture =
            spawn(frame_source(bus), layout_with(0, 2), &config, None).expect("帧来源可以起泵");
        let mut reader = capture.stream().subscribe();
        assert!(
            tokio::time::timeout(Duration::from_millis(300), reader.recv())
                .await
                .is_err(),
            "没有 list 首号就不该出样本"
        );
        assert_eq!(capture.stats().produced, 0);
        assert_eq!(capture.stats().rejected, 1);
    }

    #[tokio::test]
    async fn a_private_header_dto_is_split_by_the_profile() {
        // XCPlite 的私有头（D-27）：相对 ODT、0xAA 标记、DAQ list、时间戳，
        // 之后才是载荷——头字节绝不能进载荷。
        let frame = raw(&[
            0x00, 0xAA, 0x00, 0x00, 0x03, 0x02, 0x01, 0x00, 0x11, 0x22, 0x33, 0x44,
        ]);
        let bus = Arc::new(ScriptedBus::new(vec![frame]));
        let config = CaptureConfig::default().with_dto(&openape_xcp_proto::dto_profile::XCPLITE);
        // list 0 的首号是 0：相对 0 就还原成绝对 0，与本例登记的 ODT 对上。
        let mut layout = layout_with(0, 4);
        layout.insert_list(0, 0);
        let capture = spawn(frame_source(bus), layout, &config, None).expect("帧来源可以起泵");
        let mut reader = capture.stream().subscribe();
        let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("不该超时")
            .expect("应有一条样本");
        assert_eq!(sample.pid, 0, "相对 0 + 首号 0 还原成绝对 0");
        assert_eq!(sample.payload, vec![0x11, 0x22, 0x33, 0x44]);
    }

    #[tokio::test]
    async fn a_frame_shorter_than_the_profile_header_is_skipped() {
        // 标准档案下这条私有头帧能"解出"11 字节载荷，属于档案配错的成本；
        // 但真正截断的帧（不够头长）必须跳过，不能靠补零凑出来。
        let bus = Arc::new(ScriptedBus::new(vec![
            raw(&[0x00, 0xAA]),
            raw(&[0x01, 0x11]),
        ]));
        let config = CaptureConfig::default().with_dto(&openape_xcp_proto::dto_profile::XCPLITE);
        let capture =
            spawn(frame_source(bus), layout_with(0, 1), &config, None).expect("帧来源可以起泵");
        let mut reader = capture.stream().subscribe();
        assert!(
            tokio::time::timeout(Duration::from_millis(300), reader.recv())
                .await
                .is_err(),
            "头长不足的帧不该变成样本"
        );
        assert_eq!(capture.stats().produced, 0);
        assert_eq!(
            capture.stats().rejected,
            2,
            "两帧都按档案不符计数——配错档案时这个数会一直涨"
        );
    }

    /// 可以中途喂帧的总线：推一帧才收一帧，空闲时按契约等满超时再报。
    ///
    /// 与 [`ScriptedBus`] 的区别是帧的到达时机可控——验证"暂停期间没有样本"
    /// 需要在泵停下来之后再放帧进去。
    struct ChannelBus {
        frames: tokio::sync::Mutex<tokio::sync::mpsc::Receiver<CanFrame>>,
        recv_calls: Arc<AtomicUsize>,
    }

    impl ChannelBus {
        fn pair() -> (Self, tokio::sync::mpsc::Sender<CanFrame>) {
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            (
                Self {
                    frames: tokio::sync::Mutex::new(rx),
                    recv_calls: Arc::new(AtomicUsize::new(0)),
                },
                tx,
            )
        }
    }

    #[async_trait]
    impl Bus for ChannelBus {
        fn backend(&self) -> &'static str {
            "channel"
        }

        fn channel(&self) -> &str {
            "mock1"
        }

        fn capabilities(&self) -> BusCapabilities {
            BusCapabilities::CLASSIC_SOFT_TIMESTAMP
        }

        async fn send(&self, _frame: CanFrame) -> Result<(), BusError> {
            Ok(())
        }

        async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
            self.recv_calls.fetch_add(1, Ordering::Relaxed);
            let mut frames = self.frames.lock().await;
            match tokio::time::timeout(timeout, frames.recv()).await {
                Ok(Some(frame)) => Ok(frame),
                Ok(None) => Err(BusError::Closed),
                Err(_) => Err(BusError::Timeout {
                    waited_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                }),
            }
        }
    }

    fn response_id() -> CanId {
        CanId::standard(0x601).expect("合法")
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_daq_layout_parks_without_polling_the_bus() {
        let (bus, _frames) = ChannelBus::pair();
        let recv_calls = Arc::clone(&bus.recv_calls);
        let capture = spawn(
            frame_source(Arc::new(bus)),
            DaqLayout::default(),
            &CaptureConfig::default(),
            None,
        )
        .expect("帧来源可以起泵");

        capture.pause().await;
        capture.resume();
        tokio::time::advance(Duration::from_secs(10)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            recv_calls.load(Ordering::Relaxed),
            0,
            "没有 DAQ 配置时泵只等命令，不该轮询总线"
        );
        capture.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_paused_pump_produces_no_samples() {
        let (bus, frames) = ChannelBus::pair();
        let capture = spawn(
            frame_source(Arc::new(bus)),
            layout_with(0, 1),
            &CaptureConfig::default(),
            None,
        )
        .expect("帧来源可以起泵");
        let mut reader = capture.stream().subscribe();

        frames.send(dto(0, &[0x11])).await.expect("喂帧");
        let first = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("不该超时")
            .expect("应有一条样本");
        assert_eq!(first.payload, vec![0x11]);

        capture.pause().await;
        frames.send(dto(0, &[0x22])).await.expect("喂帧");
        assert!(
            tokio::time::timeout(Duration::from_millis(500), reader.recv())
                .await
                .is_err(),
            "暂停期间不该出样本"
        );
        assert_eq!(capture.stats().produced, 1, "暂停期间的帧一帧都不该计");
    }

    #[tokio::test(start_paused = true)]
    async fn pause_hands_the_receiver_back_to_the_caller() {
        // 暂停的意义就在这里：回执之后泵真的不再 recv，命令事务才拿得到自己的
        // 响应帧。旧实现只置标志位，泵卡在 recv 里仍会吃掉它。
        let (bus, frames) = ChannelBus::pair();
        let bus: Arc<dyn Bus> = Arc::new(bus);
        let capture = spawn(
            frame_source(Arc::clone(&bus)),
            layout_with(0, 1),
            &CaptureConfig::default(),
            None,
        )
        .expect("帧来源可以起泵");

        capture.pause().await;
        frames.send(dto(0, &[0x99])).await.expect("喂帧");
        let frame = tokio::time::timeout(Duration::from_millis(500), bus.recv(RECV_SLICE))
            .await
            .expect("暂停后调用方要能直接收到帧")
            .expect("帧在队列里");
        assert_eq!(frame.data, vec![0, 0x99]);
    }

    #[tokio::test(start_paused = true)]
    async fn resuming_after_a_pause_keeps_the_stream_going() {
        let (bus, frames) = ChannelBus::pair();
        let capture = spawn(
            frame_source(Arc::new(bus)),
            layout_with(0, 1),
            &CaptureConfig::default(),
            None,
        )
        .expect("帧来源可以起泵");
        let mut reader = capture.stream().subscribe();

        capture.pause().await;
        // 暂停期间放进去的帧留在信道里，恢复后按序出来。
        frames.send(dto(0, &[0x22])).await.expect("喂帧");
        capture.resume();

        let next = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("恢复后不该超时")
            .expect("应有一条样本");
        assert_eq!(next.payload, vec![0x22], "暂停期间排着的帧要接着出");

        frames.send(dto(0, &[0x33])).await.expect("喂帧");
        let after = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("恢复后不该超时")
            .expect("应有一条样本");
        assert_eq!(after.payload, vec![0x33], "后续流要照常推进");
    }

    #[tokio::test(start_paused = true)]
    async fn full_command_queue_cannot_extend_shutdown_or_leave_a_late_pause() {
        let (bus, _frames) = ChannelBus::pair();
        let capture = spawn(
            frame_source(Arc::new(bus)),
            layout_with(0, 1),
            &CaptureConfig::default(),
            None,
        )
        .expect("起泵");
        let lease = capture.exclusive().await.expect("独占阻止命令出队");
        capture.pause().await;
        assert!(capture.exclusive().await.is_err());
        drop(lease);
        let lease = capture.exclusive().await.expect("过期暂停和独占不得接管");
        for _ in 0..CMD_QUEUE {
            assert!(capture.cmd.try_send(PumpCmd::Resume).is_ok());
        }
        assert_eq!(capture.cmd.capacity(), 0);
        assert!(capture.exclusive().await.is_err());
        let mut reader = capture.stream().subscribe();
        let started = tokio::time::Instant::now();
        capture.shutdown().await;
        assert!(started.elapsed() <= SHUTDOWN_GRACE);
        assert!(reader.recv().await.is_none());
        drop(lease);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_lets_the_pump_finish_on_its_own() {
        let (bus, _frames) = ChannelBus::pair();
        let capture = spawn(
            frame_source(Arc::new(bus)),
            layout_with(0, 1),
            &CaptureConfig::default(),
            None,
        )
        .expect("帧来源可以起泵");
        let mut reader = capture.stream().subscribe();
        capture.shutdown().await;
        // 泵退出即停泵，样本流随之关闭：订阅者拿到"流已结束"而不是一直悬着。
        assert!(
            tokio::time::timeout(Duration::from_millis(100), reader.recv())
                .await
                .is_ok(),
            "泵退出后流要关掉"
        );
        assert!(reader.recv().await.is_none(), "流结束应给出 None");
    }

    /// 原生协议来源：测试直接往通道里喂已归一的 DTO。
    struct NativeSource {
        inbound: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Received>>,
    }

    #[async_trait]
    impl CaptureSource for NativeSource {
        async fn recv(&self, timeout: Duration) -> Result<Received, Fault> {
            let mut inbound = self.inbound.lock().await;
            match tokio::time::timeout(timeout, inbound.recv()).await {
                Ok(Some(received)) => Ok(received),
                // 发送端没了就是来源终止。
                Ok(None) => Ok(Received::Terminated),
                Err(_) => Ok(Received::Timeout),
            }
        }
    }

    fn native_source() -> (
        Arc<dyn CaptureSource>,
        tokio::sync::mpsc::UnboundedSender<Received>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            Arc::new(NativeSource {
                inbound: tokio::sync::Mutex::new(rx),
            }),
            tx,
        )
    }

    #[tokio::test]
    async fn a_native_source_delivers_ready_dtos_and_ends_the_pump_on_termination() {
        // 原生路径：编号与载荷都已归一，泵直接推进样本流。首字节长得像 PID
        // 也不能再剥一次——那是帧路径的活。
        let (source, outbound) = native_source();
        let capture = spawn(source, layout_with(3, 2), &CaptureConfig::default(), None)
            .expect("原生来源可以起泵");
        let mut reader = capture.stream().subscribe();

        outbound
            .send(Received::Data(Captured::Dto(NativeDto {
                pid: 3,
                payload: vec![0xFF, 0xAA],
                at: None,
            })))
            .expect("喂 DTO");
        let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("不该超时")
            .expect("应有一条样本");
        assert_eq!(sample.pid, 3, "已归一的绝对编号原样使用");
        assert_eq!(
            sample.payload,
            vec![0xFF, 0xAA],
            "已剥好的载荷原样进样本，不二次剥头"
        );

        drop(outbound);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), reader.recv())
                .await
                .expect("来源终止要关流")
                .is_none(),
            "来源终止后泵收工，订阅者收到流结束"
        );
        assert_eq!(capture.stats().produced, 1);
    }

    #[tokio::test]
    async fn a_frame_from_a_source_without_a_frame_channel_is_counted_rejected() {
        // 自称没有帧通道却交出一帧：不猜它是谁的数据，按被拒计数。
        let (source, outbound) = native_source();
        let capture = spawn(source, layout_with(0, 1), &CaptureConfig::default(), None)
            .expect("原生来源可以起泵");
        let mut reader = capture.stream().subscribe();
        outbound
            .send(Received::Data(Captured::Frame(dto(0, &[0x11]))))
            .expect("喂帧");
        assert!(
            tokio::time::timeout(Duration::from_millis(300), reader.recv())
                .await
                .is_err(),
            "没有帧通道就不该出样本"
        );
        assert_eq!(capture.stats().produced, 0);
        assert_eq!(capture.stats().rejected, 1);
    }

    #[tokio::test]
    async fn a_native_dto_with_unknown_pid_is_counted_rejected() {
        let (source, outbound) = native_source();
        let capture = spawn(source, layout_with(3, 1), &CaptureConfig::default(), None)
            .expect("原生来源可以起泵");
        let mut reader = capture.stream().subscribe();
        outbound
            .send(Received::Data(Captured::Dto(NativeDto {
                pid: 9,
                payload: vec![0x11],
                at: None,
            })))
            .expect("喂未知 ODT");
        outbound
            .send(Received::Data(Captured::Dto(NativeDto {
                pid: 3,
                payload: vec![0xAA],
                at: None,
            })))
            .expect("喂合法 ODT");
        let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("不该超时")
            .expect("应有一条样本");
        assert_eq!(sample.pid, 3);
        assert_eq!(sample.payload, vec![0xAA]);
        let stats = capture.stats();
        assert_eq!(stats.produced, 1);
        assert_eq!(stats.rejected, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_exclusive_wait_holds_neither_the_session_nor_the_receiver() {
        // 泵没确认让权时拿不到独占——命令根本没有入口。失败的等待不留悬挂
        // 占用：泵恢复后独占与收帧都照常。
        let (bus, frames) = ChannelBus::pair();
        let bus: Arc<dyn Bus> = Arc::new(bus);
        let session = tokio::sync::Mutex::new(
            crate::Session::open_with_bus(crate::SessionConfig::new("test"), Arc::clone(&bus))
                .unwrap(),
        );
        let capture = spawn(
            frame_source(Arc::clone(&bus)),
            layout_with(0, 1),
            &CaptureConfig::default(),
            None,
        )
        .expect("帧来源可以起泵");
        let mut reader = capture.stream().subscribe();

        // 外部暂停期间泵不接管独占：等不到回执就没有会话可用。
        capture.pause().await;
        assert!(
            crate::tx::Exclusive::acquire(&session, Some(&capture))
                .await
                .is_err(),
            "泵未确认让权时不得交付会话，也就发不出命令"
        );
        capture.resume();

        let guard = crate::tx::Exclusive::acquire(&session, Some(&capture))
            .await
            .expect("被拒的等待不留悬挂占用");
        drop(guard);
        frames.send(dto(0, &[0xAA])).await.expect("喂帧");
        let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("恢复后不应超时")
            .expect("应有一条样本");
        assert_eq!(sample.payload, vec![0xAA], "取消等待后收帧照常");
    }

    #[tokio::test(start_paused = true)]
    async fn exclusive_blocks_frames_until_last_command_finishes() {
        let (bus, frames) = ChannelBus::pair();
        let bus = Arc::new(bus);
        let session = tokio::sync::Mutex::new(
            crate::Session::open_with_bus(crate::SessionConfig::new("test"), bus.clone()).unwrap(),
        );
        let capture = spawn(
            frame_source(bus),
            layout_with(0, 1),
            &CaptureConfig::default(),
            None,
        )
        .expect("帧来源可以起泵");
        let mut reader = capture.stream().subscribe();
        let guard = crate::tx::Exclusive::acquire(&session, Some(&capture))
            .await
            .unwrap();
        assert_eq!(guard.channel(), "test");
        frames.send(dto(0, &[7])).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(300), reader.recv())
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(
                Duration::from_millis(100),
                crate::tx::Exclusive::acquire(&session, Some(&capture))
            )
            .await
            .is_err()
        );
        drop(guard);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), reader.recv())
                .await
                .unwrap()
                .unwrap()
                .payload,
            [7]
        );
        capture.pause().await;
        assert!(
            crate::tx::Exclusive::acquire(&session, Some(&capture))
                .await
                .is_err()
        );
        capture.resume();
        let mut guard = crate::tx::Exclusive::acquire(&session, None).await.unwrap();
        let _: &mut crate::Session = &mut guard;
    }

    #[tokio::test(start_paused = true)]
    async fn fast_and_slow_readers_reconcile_through_pause_reconfigure_cancel_and_close() {
        fn sequence_bytes(n: u16) -> [u8; 2] {
            n.to_le_bytes()
        }

        fn sequence_of(payload: &[u8]) -> u16 {
            let bytes: [u8; 2] = payload[..2].try_into().expect("序号载荷至少两字节");
            u16::from_le_bytes(bytes)
        }

        for configured in [1, 2, 0] {
            let capacity = if configured == 0 {
                crate::daq_stream::DEFAULT_CAPACITY
            } else {
                configured
            };
            let (bus, frames) = ChannelBus::pair();
            let capture = spawn(
                frame_source(Arc::new(bus)),
                layout_with(0, 2),
                &CaptureConfig {
                    capacity: configured,
                    ..CaptureConfig::default()
                },
                None,
            )
            .expect("帧来源可以起泵");
            let stream = Arc::clone(&capture.stream);
            let mut fast = capture.stream().subscribe();
            let mut slow = capture.stream().subscribe();

            for seq in 0..2u16 {
                frames
                    .send(dto(0, &sequence_bytes(seq)))
                    .await
                    .expect("喂重配前样本");
                let sample = tokio::time::timeout(Duration::from_secs(1), fast.recv())
                    .await
                    .expect("快读者不该超时")
                    .expect("快读者应收到样本");
                assert_eq!(sequence_of(&sample.payload), seq);
                assert!(stream.stats().backlog <= capacity);
            }

            capture.pause().await;
            let produced_while_paused = stream.stats().produced;
            frames
                .send(dto(0, &sequence_bytes(2)))
                .await
                .expect("喂暂停帧");
            assert_eq!(
                stream.stats().produced,
                produced_while_paused,
                "暂停确认后泵不得再消费总线帧"
            );
            capture.resume();
            let paused = tokio::time::timeout(Duration::from_secs(1), fast.recv())
                .await
                .expect("恢复后快读者不该超时")
                .expect("恢复后应收到暂停期间排队的样本");
            assert_eq!(sequence_of(&paused.payload), 2);
            assert!(stream.stats().backlog <= capacity);

            let produced_before_reconfigure = stream.stats().produced;
            let mut lease = capture.exclusive().await.expect("取得独占");
            frames.send(dto(0, &[3, 0, 0xEE])).await.expect("喂重配帧");
            assert_eq!(
                stream.stats().produced,
                produced_before_reconfigure,
                "独占回执后、重配完成前泵不得收帧"
            );
            lease.replace(layout_with(0, 3)).await.expect("重配确认");
            drop(lease);
            let reconfigured = tokio::time::timeout(Duration::from_secs(1), fast.recv())
                .await
                .expect("重配后快读者不该超时")
                .expect("重配后应收到三字节样本");
            assert_eq!(reconfigured.payload, vec![3, 0, 0xEE]);
            assert_eq!(stream.stats().rejected, 0);
            assert!(stream.stats().backlog <= capacity);

            let cancel_barrier = Arc::new(tokio::sync::Barrier::new(2));
            let mut cancelled_reader = capture.stream().subscribe();
            let cancel_task = tokio::spawn({
                let barrier = Arc::clone(&cancel_barrier);
                async move {
                    barrier.wait().await;
                    cancelled_reader.recv().await
                }
            });
            cancel_barrier.wait().await;
            cancel_task.abort();
            let cancelled = cancel_task.await.expect_err("被取消的读者不得正常返回");
            assert!(cancelled.is_cancelled(), "慢读者任务必须可被取消");
            assert!(stream.stats().backlog <= capacity, "取消后不得增加占用");

            let fill_start = 100u16;
            let fill_count = capacity + 4;
            for offset in 0..fill_count {
                let seq = fill_start + offset as u16;
                frames
                    .send(dto(0, &[seq as u8, (seq >> 8) as u8, 0x5A]))
                    .await
                    .expect("喂满样本");
                let sample = tokio::time::timeout(Duration::from_secs(1), fast.recv())
                    .await
                    .expect("快读者压满时不该超时")
                    .expect("快读者压满时不得丢样");
                assert_eq!(sample.payload.len(), 3);
                assert_eq!(sequence_of(&sample.payload), seq);
                assert_eq!(sample.payload[2], 0x5A);
                assert!(
                    stream.stats().backlog <= capacity,
                    "队列不得越过配置容量: configured={configured}"
                );
            }
            let produced_before_close = stream.stats().produced;
            let full = stream.stats();
            assert_eq!(full.backlog, capacity, "慢读者未取数时恰好占满");
            assert_eq!(full.dropped_slow_consumer, 0, "未消费前不提前结算慢端丢弃");
            assert_eq!(full.rejected, 0);

            let started = tokio::time::Instant::now();
            capture.shutdown().await;
            assert!(
                started.elapsed() <= SHUTDOWN_GRACE,
                "停泵必须沿用 SHUTDOWN_GRACE"
            );
            let fast_end = tokio::time::timeout(Duration::from_secs(1), fast.recv())
                .await
                .expect("关闭应唤醒快读者");
            assert!(fast_end.is_none(), "关闭后快读者应结束");

            let tail_start = fill_start + (fill_count - capacity) as u16;
            let tail_end = fill_start + fill_count as u16;
            let mut slow_seen = Vec::with_capacity(capacity);
            for _ in 0..capacity {
                let sample = tokio::time::timeout(Duration::from_secs(1), slow.recv())
                    .await
                    .expect("关闭后尾帧仍应送达")
                    .expect("慢读者应收到尾帧");
                slow_seen.push(sequence_of(&sample.payload));
            }
            assert_eq!(
                slow_seen,
                (tail_start..tail_end).collect::<Vec<_>>(),
                "慢读者只保留最新一段: configured={configured}"
            );
            let slow_end = tokio::time::timeout(Duration::from_secs(1), slow.recv())
                .await
                .expect("尾帧排空后慢读者应被唤醒");
            assert!(slow_end.is_none(), "关闭后慢读者不得再返回样本");

            let settled = stream.stats();
            assert_eq!(settled.produced, produced_before_close);
            assert_eq!(settled.rejected, 0);
            assert_eq!(settled.delivered, produced_before_close + capacity as u64);
            assert_eq!(
                settled.dropped_slow_consumer,
                produced_before_close - capacity as u64
            );
            assert_eq!(
                settled.delivered + settled.dropped_slow_consumer,
                2 * produced_before_close
            );
            assert_eq!(settled.backlog, 0, "关闭排空后额度归零");

            let mut future = stream.subscribe();
            let ended = tokio::time::timeout(Duration::from_secs(1), future.recv())
                .await
                .expect("关闭后的新订阅应立即结束");
            assert!(ended.is_none(), "关闭后新订阅不得返回样本");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn blocked_network_script_and_recording_consumers_do_not_stall_the_pump() {
        use crate::recorder::{Recorder, RecorderChannel, RecorderConfig};
        use openape_cal_core::{ByteOrder, ElemType};

        const CAPACITY: usize = 4;
        const FRAMES: u16 = 12;

        fn sequence_of(payload: &[u8]) -> u16 {
            let bytes: [u8; 2] = payload[..2].try_into().expect("载荷至少两字节");
            u16::from_le_bytes(bytes)
        }

        let registry = crate::SourceRegistry::new(crate::fresh_instance_id());
        let sequencer = registry.legacy_default();
        sequencer.connect().expect("建链代次");
        let (bus, frames) = ChannelBus::pair();
        let layout = layout_with(0, 2);
        let capture = spawn(
            frame_source(Arc::new(bus)),
            layout.clone(),
            &CaptureConfig {
                capacity: CAPACITY,
                ..CaptureConfig::default()
            },
            Some(sequencer),
        )
        .expect("真实采集泵可以启动");
        let stream = Arc::clone(&capture.stream);
        let events = Arc::clone(capture.events.as_ref().expect("事件流必须存在"));
        let mut observer = stream.subscribe();
        let mut network = stream.subscribe();
        let mut script = events.subscribe();
        let mut recording = stream.subscribe();

        // 慢网络、脚本事件和录制喂入各自持有真实订阅端，但都停在闸门后；
        // 独立观察者只用于确认采集泵仍在推进。
        let (network_ready_tx, network_ready_rx) = tokio::sync::oneshot::channel();
        let (network_release_tx, network_release_rx) = tokio::sync::oneshot::channel();
        let network_task = tokio::spawn(async move {
            network_ready_tx.send(()).expect("网络消费者就绪");
            let _ = network_release_rx.await;
            let mut tail = Vec::new();
            while let Some(sample) = network.recv().await {
                tail.push(sequence_of(&sample.payload));
            }
            (tail, network.take_skipped())
        });
        network_ready_rx.await.expect("网络消费者已阻塞");

        let (script_ready_tx, script_ready_rx) = tokio::sync::oneshot::channel();
        let (script_release_tx, script_release_rx) = tokio::sync::oneshot::channel();
        let script_task = tokio::spawn(async move {
            script_ready_tx.send(()).expect("脚本消费者就绪");
            let _ = script_release_rx.await;
            let mut seen = 0usize;
            while script.recv().await.is_some() {
                seen += 1;
            }
            (seen, script.take_skipped())
        });
        script_ready_rx.await.expect("脚本消费者已阻塞");

        let dir =
            std::env::temp_dir().join(format!("openape-capture-consumers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("临时录制目录可建");
        let mf4 = dir.join("recording.mf4");
        let csv = dir.join("recording.csv");
        let _ = std::fs::remove_file(&mf4);
        let _ = std::fs::remove_file(&csv);
        let recorder = Recorder::start(
            RecorderConfig {
                channels: vec![RecorderChannel::new(
                    0,
                    0,
                    "value",
                    ElemType::U16,
                    ByteOrder::Little,
                )],
                mf4,
                csv,
                queue_capacity: 1,
                notes: Vec::new(),
            },
            &layout,
        )
        .expect("真实录制可以启动");
        let (record_ready_tx, record_ready_rx) = tokio::sync::oneshot::channel();
        let (record_release_tx, record_release_rx) = tokio::sync::oneshot::channel();
        let recording_task = tokio::spawn(async move {
            record_ready_tx.send(()).expect("录制消费者就绪");
            let _ = record_release_rx.await;
            let mut fed = 0u64;
            while let Some(sample) = recording.recv().await {
                recorder.feed_sample(&layout, &sample);
                fed += 1;
            }
            let skipped = recording.take_skipped();
            let stats = recorder.finish().expect("录制收尾必须成功");
            (fed, skipped, stats)
        });
        record_ready_rx.await.expect("录制消费者已阻塞");

        for seq in 0..FRAMES {
            frames
                .send(dto(0, &seq.to_le_bytes()))
                .await
                .expect("喂入 DTO");
            let sample = tokio::time::timeout(Duration::from_secs(1), observer.recv())
                .await
                .expect("泵不得被阻塞消费者拖停")
                .expect("流在收工前应保持打开");
            assert_eq!(sequence_of(&sample.payload), seq);
        }

        let fed = capture.stats();
        let scripted = events.stats();
        assert!(capture.is_active(), "泵在消费者阻塞期间保持活动");
        assert_eq!(fed.produced, u64::from(FRAMES));
        assert_eq!(fed.delivered, u64::from(FRAMES), "快观察者看到全部样本");
        assert_eq!(fed.dropped_slow_consumer, 0, "慢读者未取数前不提前结算");
        assert_eq!(fed.backlog, CAPACITY, "DAQ 环形队列封顶但不回压泵");
        assert_eq!(scripted.produced, u64::from(FRAMES) * 2);
        assert_eq!(scripted.delivered, 0, "脚本读者仍阻塞，尚未取走事件");
        assert_eq!(scripted.backlog, CAPACITY, "事件环形队列同样封顶");

        let lease = capture
            .exclusive()
            .await
            .expect("阻塞消费者旁仍应取得独占回执");
        drop(lease);

        let started = tokio::time::Instant::now();
        capture.shutdown().await;
        assert!(
            started.elapsed() < SHUTDOWN_GRACE,
            "收工不能被阻塞消费者拖入强制取消"
        );

        let _ = network_release_tx.send(());
        let _ = script_release_tx.send(());
        let _ = record_release_tx.send(());

        let (network_tail, network_skipped) =
            tokio::time::timeout(Duration::from_secs(1), network_task)
                .await
                .expect("网络消费者任务不得挂起")
                .expect("网络消费者任务不得崩溃");
        assert_eq!(
            network_tail,
            ((FRAMES - CAPACITY as u16)..FRAMES).collect::<Vec<_>>(),
            "慢网络读者只拿到最新一段"
        );
        assert_eq!(network_skipped, u64::from(FRAMES - CAPACITY as u16));

        let (script_seen, script_skipped) =
            tokio::time::timeout(Duration::from_secs(1), script_task)
                .await
                .expect("脚本消费者任务不得挂起")
                .expect("脚本消费者任务不得崩溃");
        let total_events = u64::from(FRAMES) * 2;
        assert_eq!(script_seen, CAPACITY, "脚本读者只拿到最新一段事件");
        assert_eq!(script_skipped, total_events - CAPACITY as u64);

        let (record_fed, record_skipped, recorder_stats) =
            tokio::time::timeout(Duration::from_secs(2), recording_task)
                .await
                .expect("录制消费者任务不得挂起")
                .expect("录制消费者任务不得崩溃");
        assert_eq!(record_fed, CAPACITY as u64);
        assert_eq!(record_skipped, u64::from(FRAMES - CAPACITY as u16));
        assert_eq!(recorder_stats.received, record_fed);
        assert_eq!(recorder_stats.decode_errors, 0);
        assert_eq!(
            recorder_stats.written + recorder_stats.dropped_backpressure,
            recorder_stats.received,
            "录制收尾保持写出 + 背压丢弃 = 接收恒等式"
        );

        let final_fed = stream.stats();
        assert_eq!(final_fed.produced, u64::from(FRAMES));
        assert_eq!(final_fed.backlog, 0, "三个读者排空后 DAQ 占位归零");
        assert_eq!(final_fed.delivered, u64::from(FRAMES) + 2 * CAPACITY as u64);
        assert_eq!(
            final_fed.dropped_slow_consumer,
            2 * u64::from(FRAMES - CAPACITY as u16)
        );
        assert_eq!(
            final_fed.delivered + final_fed.dropped_slow_consumer,
            3 * u64::from(FRAMES)
        );

        let final_events = events.stats();
        assert_eq!(final_events.produced, total_events);
        assert_eq!(final_events.backlog, 0, "脚本读者排空后事件占位归零");
        assert_eq!(final_events.delivered, CAPACITY as u64);
        assert_eq!(
            final_events.delivered + final_events.dropped_slow_consumer,
            total_events
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
