//! M5-23 演示环境：进程内 sim-ecu UDP 回环、示例工程与随时间变化的观测量。
//!
//! 这里只用于观察软件行为：从站走现有的 [`SimEcu`] 状态机，传输走无头
//! UDP 回环，master 仍经 [`Session`] 建链、配 DAQ、采集与写入。假标定页的
//! 地址与仓库里的 `elf/test.elf`、`a2l/elf-export-golden.a2l` 对齐，不承诺
//! 复现真 ECU 怪癖。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use openape_bus::{Bus, BusCapabilities, BusError, CanFrame};
use openape_cal_core::{Address, ByteLen};
use openape_diag::{Domain, Fault, FaultCode, Metrics, Severity};
use openape_session::{CaptureConfig, Session, SessionConfig, SourceRegistry};
use openape_sim_ecu::{SimEcu, SimEcuConfig};
use openape_xcp::eth::{HeaderMode, UdpXcpBus};
use openape_xcp::{DaqListSpec, DaqSignal};
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;

use crate::service::AppState;

/// 演示会话对外显示的通道名。
pub const CHANNEL: &str = "demo";

/// 与假标定页符号、地址对应的示例 ELF。
pub const ELF_FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/elf/test.elf");

/// 与示例 ELF 交叉校验一致的示例 A2L。
pub const A2L_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/a2l/elf-export-golden.a2l"
);

/// 打包版一对文件必须来自同一目录，不能把包内数据与开发树拼在一起。
pub(super) fn fixtures(dir: Option<&std::path::Path>) -> (std::path::PathBuf, std::path::PathBuf) {
    if let Some(dir) = dir.filter(|d| d.is_dir()) {
        (dir.join("test.elf"), dir.join("elf-export-golden.a2l"))
    } else {
        (ELF_FIXTURE.into(), A2L_FIXTURE.into())
    }
}

#[test]
fn packaged_demo_uses_one_location() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let (elf, a2l) = fixtures(Some(dir));
    assert_eq!(elf, dir.join("test.elf"));
    assert_eq!(a2l, dir.join("elf-export-golden.a2l"));
    assert_eq!(fixtures(None), (ELF_FIXTURE.into(), A2L_FIXTURE.into()));
}

/// ELF/A2L 共用的标定量地址。值与 `fixtures/elf/calib.c` 的初始内容一致。
const CAL_FOLDED: u32 = 0x2020;
const CAL_MODE: u32 = 0x2024;
const CAL_GAINS_KP: u32 = 0x2028;
const CAL_GAINS_KI: u32 = 0x202C;
const CAL_AXIS_Y: u32 = 0x2030;
const CAL_AXIS_X: u32 = 0x2040;
const CAL_MAP: u32 = 0x2060;
const CAL_KP: u32 = 0x2090;

/// 示例工程里的观测量地址。前两个进 DAQ：`obs_flags` 是 2 字节，刚好
/// 对齐现有 UI 的 u16 解码；`obs_rpm` 随其后进同一个 ODT。
const OBS_FLAGS: u32 = 0x403C;
const OBS_RPM: u32 = 0x4040;
const OBS_SPEED: u32 = 0x4044;

/// 起一台演示 ECU，并装配成与硬件模式同构的 [`AppState`]。
pub async fn open(metrics: Arc<Metrics>, registry: Arc<SourceRegistry>) -> Result<AppState, Fault> {
    open_with_lists(metrics, registry, None).await
}

pub(crate) async fn open_with_lists(
    metrics: Arc<Metrics>,
    registry: Arc<SourceRegistry>,
    reconnect: Option<&[DaqListSpec]>,
) -> Result<AppState, Fault> {
    let sequencer = registry.legacy_default();
    let bus: Arc<dyn Bus> = Arc::new(open_bus().await?);
    let mut session = Session::open_with_bus(SessionConfig::new(CHANNEL), bus)?;
    let info = session.connect(0).await?;
    tracing::info!(
        max_cto = info.max_cto,
        max_dto = info.max_dto,
        "演示 sim-ecu 建链成功"
    );
    let layout = if let Some(lists) = reconnect.filter(|lists| !lists.is_empty()) {
        session.configure_daq(lists).await?
    } else {
        let list = demo_daq_list().ok_or_else(|| demo_fault("演示 DAQ 配置为空"))?;
        session.configure_daq(&[list]).await?
    };
    sequencer
        .connect()
        .map_err(openape_session::identity_fault)?;
    let capture = session.start_capture_events(
        layout,
        CaptureConfig::default().with_metrics(metrics.clone()),
        sequencer,
    )?;
    let mut state =
        AppState::with_capture(metrics, CHANNEL.to_owned(), session, capture, Some(info));
    state.sources = registry;
    let source = openape_cal_core::adapter::SourceId::constant(
        openape_assembly::capabilities::sources::XCP_UDP,
    );
    state.active_source = source.clone();
    state.link.get_mut().source = source;
    Ok(state)
}

fn demo_daq_list() -> Option<DaqListSpec> {
    DaqListSpec::new(
        0,
        1,
        vec![
            DaqSignal {
                address: Address::new(OBS_FLAGS),
                len: ByteLen::TWO,
            },
            DaqSignal {
                address: Address::new(OBS_RPM),
                len: ByteLen::FOUR,
            },
        ],
    )
}

async fn open_bus() -> Result<DemoBus, Fault> {
    let socket = Arc::new(
        UdpSocket::bind(("127.0.0.1", 0))
            .await
            .map_err(|err| demo_fault(format!("演示 sim-ecu 绑定回环端口失败：{err}")))?,
    );
    let address = socket
        .local_addr()
        .map_err(|err| demo_fault(format!("读演示 sim-ecu 端口失败：{err}")))?;
    let task = tokio::spawn(serve(seeded_ecu(), Arc::clone(&socket)));
    let server = ServerGuard::new(task);

    let response_id = SimEcuConfig::default_ids().response_id;
    let inner = UdpXcpBus::open(address, response_id, HeaderMode::Headerless)
        .await
        .map_err(|err| demo_fault(format!("打开演示 UDP 回环失败：{err}")))?;
    tracing::info!(peer = %address, "演示 sim-ecu 已监听回环 UDP");
    Ok(DemoBus {
        inner,
        _server: server,
    })
}

/// 演示总线在最后一个持有者释放时同步取消后台从站任务。
struct DemoBus {
    inner: UdpXcpBus,
    _server: ServerGuard,
}

#[async_trait]
impl Bus for DemoBus {
    fn backend(&self) -> &'static str {
        "udp"
    }

    fn channel(&self) -> &str {
        CHANNEL
    }

    fn capabilities(&self) -> BusCapabilities {
        self.inner.capabilities()
    }

    async fn send(&self, frame: CanFrame) -> Result<(), BusError> {
        Bus::send(&self.inner, frame).await
    }

    async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
        Bus::recv(&self.inner, timeout).await
    }
}

/// 后台任务的取消句柄。总线最后一个 Arc 释放即取消从站；任务不持锁、
/// 不写文件，取消不会破坏不变量。
struct ServerGuard {
    task: JoinHandle<()>,
}

impl ServerGuard {
    fn new(task: JoinHandle<()>) -> Self {
        Self { task }
    }
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn seeded_ecu() -> SimEcu {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    write_f32(&mut ecu, CAL_FOLDED, 3.25);
    write_u32(&mut ecu, CAL_MODE, 1);
    write_f32(&mut ecu, CAL_GAINS_KP, 0.8);
    write_f32(&mut ecu, CAL_GAINS_KI, 0.05);
    write_f32s(&mut ecu, CAL_AXIS_Y, &[0.0, 1.0, 2.0, 3.0]);
    write_f32s(&mut ecu, CAL_AXIS_X, &[0.0, 0.5, 1.0]);
    let map: Vec<f32> = (1..=12).map(|value| value as f32).collect();
    write_f32s(&mut ecu, CAL_MAP, &map);
    write_f32(&mut ecu, CAL_KP, 1.5);
    update_measurements(&mut ecu, 0);
    ecu
}

fn write_f32(ecu: &mut SimEcu, address: u32, value: f32) {
    ecu.poke(address, &value.to_le_bytes());
}

fn write_u32(ecu: &mut SimEcu, address: u32, value: u32) {
    ecu.poke(address, &value.to_le_bytes());
}

fn write_f32s(ecu: &mut SimEcu, address: u32, values: &[f32]) {
    let bytes: Vec<u8> = values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    ecu.poke(address, &bytes);
}

/// 每次事件 tick 都推进观测量。用 tick 而不是墙钟，测试可复现，同时曲线
/// 会随采集时间连续变化。
fn update_measurements(ecu: &mut SimEcu, tick: u64) {
    let phase = tick as f32 * 0.05;
    let wave = ((phase.sin() + 1.0) * 0.5).clamp(0.0, 1.0);
    let flags = (100.0 + wave * 900.0).round() as u16;
    // 转速与标志量错相，独立纵轴归一化后两条轨迹仍可辨认。
    let rpm = 3400.0 + phase.cos() * 2600.0;
    let speed = 20.0 + ((phase * 0.5).cos() + 1.0) * 40.0;
    ecu.poke(OBS_FLAGS, &flags.to_le_bytes());
    ecu.poke(OBS_RPM, &rpm.to_le_bytes());
    ecu.poke(OBS_SPEED, &speed.to_le_bytes());
}

async fn serve(mut ecu: SimEcu, socket: Arc<UdpSocket>) {
    let config = ecu.config().clone();
    let mut next_tick = tokio::time::Instant::now() + config.event_period;
    let mut peer: Option<SocketAddr> = None;
    let mut counter = 0u16;
    let mut tick = 0u64;
    let mut buffer = vec![0u8; 2048];

    loop {
        tokio::select! {
            biased;
            received = socket.recv_from(&mut buffer) => {
                let (count, source) = match received {
                    Ok(received) => received,
                    Err(err) => {
                        tracing::warn!(%err, "演示 sim-ecu 收包失败，退出");
                        return;
                    }
                };
                peer = Some(source);
                let messages = match HeaderMode::Headerless.unwrap_all(&buffer[..count]) {
                    Ok(messages) => messages,
                    Err(err) => {
                        tracing::warn!(%err, "演示 sim-ecu 收到无法拆分的 UDP 包");
                        continue;
                    }
                };
                for message in messages {
                    let response = ecu.handle(message);
                    counter = counter.wrapping_add(1);
                    let packet = HeaderMode::Headerless.wrap(&response.encode(), counter);
                    if let Err(err) = socket.send_to(&packet, source).await {
                        tracing::warn!(%err, %source, "演示 sim-ecu 发响应失败");
                    }
                }
            }
            _ = tokio::time::sleep_until(next_tick) => {
                tick = tick.wrapping_add(1);
                update_measurements(&mut ecu, tick);
                let output = ecu.on_tick();
                if output.dropped > 0 {
                    tracing::warn!(dropped = output.dropped, "演示 sim-ecu 丢弃越界 DAQ 帧");
                }
                if let Some(target) = peer {
                    for frame in output.frames {
                        counter = counter.wrapping_add(1);
                        let packet = HeaderMode::Headerless.wrap(&frame.data, counter);
                        if let Err(err) = socket.send_to(&packet, target).await {
                            tracing::warn!(%err, %target, "演示 sim-ecu DAQ 帧发送失败");
                            break;
                        }
                    }
                }
                next_tick = tokio::time::Instant::now() + config.event_period;
            }
        }
    }
}

fn demo_fault(message: impl Into<String>) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Internal, 1),
        Severity::Error,
        message.into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observations_change_between_ticks() {
        let mut ecu = seeded_ecu();
        let before = ecu.peek(OBS_FLAGS, 2).to_vec();
        update_measurements(&mut ecu, 1);
        let after = ecu.peek(OBS_FLAGS, 2).to_vec();
        assert_ne!(before, after, "相邻 tick 的曲线值必须变化");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_bus_aborts_the_loopback_server() {
        let bus = open_bus().await.expect("回环应能启动");
        let task = bus._server.task.abort_handle();
        assert!(!task.is_finished(), "任务在总线存活时应继续运行");
        drop(bus);
        tokio::time::timeout(Duration::from_secs(1), async {
            while !task.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("释放演示总线后后台任务必须被回收");
    }
}
