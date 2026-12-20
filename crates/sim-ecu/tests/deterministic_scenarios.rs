//! M6-01 确定性模拟场景：固定样本、命令事件序列与故障触发点。
//!
//! 集成测试用内存环回总线直接驱动 `CanXcpMaster` 与 `SimEcu`，不依赖 vcan、
//! 真实时钟或随机数。同一份场景重复执行应得到完全相同的字节和事件序列。

#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use openape_bus::{Bus, BusCapabilities, BusError, CanFrame, CanId};
use openape_cal_core::{Address, ByteLen};
use openape_diag::{Domain, FaultCode};
use openape_sim_ecu::{
    FaultPoint, ScenarioEvent, ScenarioFault, ScenarioOutcome, SimEcu, SimEcuConfig, SimScenario,
};
use openape_xcp::connection::seq;
use openape_xcp::{CanXcpMaster, DaqListSpec, DaqSignal, XcpConfig, XcpConnection};
use openape_xcp_proto::{CommandCode, ErrorCode, ExampleSeedKey};

fn command_id() -> CanId {
    CanId::standard(0x600).expect("0x600 在 11 位内")
}

fn response_id() -> CanId {
    CanId::standard(0x601).expect("0x601 在 11 位内")
}

/// 主从直连的环回总线：主站发出的命令当场交给从站场景状态机，响应进入
/// 主站收件队列；没有响应时立即返回超时，因此超时次数也可确定复现。
#[derive(Debug)]
struct LoopbackBus {
    ecu: Arc<Mutex<SimEcu>>,
    inbound: Mutex<VecDeque<CanFrame>>,
    sends: AtomicUsize,
}

impl LoopbackBus {
    fn new(ecu: Arc<Mutex<SimEcu>>) -> Self {
        Self {
            ecu,
            inbound: Mutex::new(VecDeque::new()),
            sends: AtomicUsize::new(0),
        }
    }

    fn send_count(&self) -> usize {
        self.sends.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl Bus for LoopbackBus {
    fn backend(&self) -> &'static str {
        "loopback"
    }

    fn channel(&self) -> &str {
        "loopback0"
    }

    fn capabilities(&self) -> BusCapabilities {
        BusCapabilities::CLASSIC_SOFT_TIMESTAMP
    }

    async fn send(&self, frame: CanFrame) -> Result<(), BusError> {
        self.sends.fetch_add(1, Ordering::Relaxed);
        if frame.id != command_id() {
            return Ok(());
        }
        let response = self
            .ecu
            .lock()
            .expect("从站锁未中毒")
            .handle_scenario(&frame.data);
        if let Some(response) = response {
            let outbound =
                CanFrame::new(response_id(), response.encode()).expect("从站响应不超过 8 字节");
            self.inbound
                .lock()
                .expect("收件队列锁未中毒")
                .push_back(outbound);
        }
        Ok(())
    }

    async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
        self.inbound
            .lock()
            .expect("收件队列锁未中毒")
            .pop_front()
            .ok_or(BusError::Timeout {
                waited_ms: timeout.as_millis() as u64,
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EcuState {
    running: bool,
    unlocked: bool,
    pending_seed: bool,
    daq_running: bool,
    daq_lists: usize,
}

const CLOSED: EcuState = EcuState {
    running: false,
    unlocked: false,
    pending_seed: false,
    daq_running: false,
    daq_lists: 0,
};

const OPEN_LOCKED: EcuState = EcuState {
    running: true,
    unlocked: false,
    pending_seed: false,
    daq_running: false,
    daq_lists: 0,
};

const OPEN_UNLOCKED: EcuState = EcuState {
    running: true,
    unlocked: true,
    pending_seed: false,
    daq_running: false,
    daq_lists: 0,
};

struct Harness {
    ecu: Arc<Mutex<SimEcu>>,
    bus: Arc<LoopbackBus>,
    master: CanXcpMaster,
}

impl Harness {
    fn new(ecu: SimEcu, retries: u8) -> Self {
        let ecu = Arc::new(Mutex::new(ecu));
        let bus = Arc::new(LoopbackBus::new(Arc::clone(&ecu)));
        let mut config = XcpConfig::new(command_id(), response_id());
        config.timeout = Duration::from_millis(5);
        config.retries = retries;
        let master = CanXcpMaster::new(bus.clone(), config);
        Self { ecu, bus, master }
    }

    fn events(&self) -> Vec<ScenarioEvent> {
        self.ecu
            .lock()
            .expect("从站锁未中毒")
            .scenario_events()
            .to_vec()
    }

    fn state(&self) -> EcuState {
        let ecu = self.ecu.lock().expect("从站锁未中毒");
        EcuState {
            running: ecu.is_running(),
            unlocked: ecu.is_unlocked(),
            pending_seed: ecu.has_pending_seed(),
            daq_running: ecu.daq_running(),
            daq_lists: ecu.daq_list_count(),
        }
    }

    fn memory(&self, address: u32, len: usize) -> Vec<u8> {
        self.ecu
            .lock()
            .expect("从站锁未中毒")
            .peek(address, len)
            .to_vec()
    }

    fn tick_frames(&self) -> Vec<CanFrame> {
        self.ecu.lock().expect("从站锁未中毒").on_tick().frames
    }
}

fn event(command: CommandCode, outcome: ScenarioOutcome) -> ScenarioEvent {
    ScenarioEvent { command, outcome }
}

fn byte_len(len: u16) -> ByteLen {
    ByteLen::new(len).expect("测试长度非零")
}

fn protected_with(scenario: SimScenario) -> SimEcu {
    SimEcu::new(SimEcuConfig::default_ids())
        .with_protection(Arc::new(ExampleSeedKey))
        .with_scenario(scenario)
}

async fn run_fixed_scenario() -> (Vec<u8>, Vec<ScenarioEvent>, EcuState) {
    let scenario = SimScenario::new().with_sample(0x1000, vec![0x10, 0x20, 0x30, 0x40]);
    let mut harness = Harness::new(
        SimEcu::new(SimEcuConfig::default_ids()).with_scenario(scenario),
        0,
    );
    harness.master.connect(0).await.expect("建链成功");
    let data = harness
        .master
        .read(Address::new(0x1000), byte_len(4))
        .await
        .expect("读到固定样本");
    harness.master.disconnect().await.expect("正常断链");
    (data, harness.events(), harness.state())
}

#[tokio::test]
async fn fixed_samples_and_event_sequence_repeat_exactly() {
    let first = run_fixed_scenario().await;
    let second = run_fixed_scenario().await;

    assert_eq!(first, second, "同一场景重复执行必须逐字节一致");
    assert_eq!(first.0, vec![0x10, 0x20, 0x30, 0x40], "固定样本原样读出");
    assert_eq!(
        first.1,
        vec![
            event(CommandCode::Connect, ScenarioOutcome::Ok),
            event(CommandCode::ShortUpload, ScenarioOutcome::Ok),
            event(CommandCode::Disconnect, ScenarioOutcome::Ok),
        ],
        "命令事件序列必须稳定"
    );
    assert_eq!(first.2, CLOSED, "正常断链后资源应释放");
}

#[tokio::test]
async fn timeout_counts_retries_and_reconnect_state_is_clean() {
    let sample = vec![0xA1, 0xB2, 0xC3, 0xD4];
    let scenario = SimScenario::new()
        .with_sample(0x1000, sample.clone())
        .with_fault(FaultPoint::times(
            CommandCode::ShortUpload,
            0,
            3,
            ScenarioFault::DropResponse,
        ));
    let mut harness = Harness::new(
        SimEcu::new(SimEcuConfig::default_ids()).with_scenario(scenario),
        2,
    );
    harness.master.connect(0).await.expect("建链成功");

    let fault = harness
        .master
        .read(Address::new(0x1000), byte_len(4))
        .await
        .expect_err("三次尝试都被丢弃");
    assert_eq!(
        fault.code(),
        FaultCode::new(Domain::Xcp, seq::TIMEOUT).expect("TIMEOUT 序号合法")
    );
    assert!(fault.message().contains("超时"), "实际: {fault}");
    assert!(fault.hint().is_some(), "超时要给可操作建议");
    assert_eq!(harness.bus.send_count(), 4, "CONNECT + 1 首发 + 2 次重发");
    assert_eq!(
        harness.events(),
        vec![
            event(CommandCode::Connect, ScenarioOutcome::Ok),
            event(CommandCode::ShortUpload, ScenarioOutcome::Dropped),
            event(CommandCode::ShortUpload, ScenarioOutcome::Dropped),
            event(CommandCode::ShortUpload, ScenarioOutcome::Dropped),
        ]
    );

    assert_eq!(
        harness
            .master
            .read(Address::new(0x1000), byte_len(4))
            .await
            .expect("触发次数耗尽后恢复正常"),
        sample
    );

    harness.master.disconnect().await.expect("正常断链");
    assert_eq!(harness.state(), CLOSED, "断链后从站资源释放");
    let sends_before = harness.bus.send_count();
    let not_connected = harness
        .master
        .read(Address::new(0x1000), byte_len(4))
        .await
        .expect_err("断链后本地会话已关闭");
    assert_eq!(
        not_connected.code(),
        FaultCode::new(Domain::Xcp, seq::NOT_CONNECTED).expect("NOT_CONNECTED 序号合法")
    );
    assert_eq!(
        harness.bus.send_count(),
        sends_before,
        "本地会话关闭后不该继续往总线发命令"
    );

    harness.master.connect(0).await.expect("可以重新建链");
    assert_eq!(harness.state(), OPEN_LOCKED);
    assert_eq!(
        harness
            .master
            .read(Address::new(0x1000), byte_len(4))
            .await
            .expect("重连后可读"),
        sample
    );
}

#[tokio::test]
async fn injected_disconnect_releases_resources_and_resets_reconnect_state() {
    let scenario = SimScenario::new()
        .with_sample(0x1000, vec![0xDE, 0xAD])
        .with_fault(FaultPoint::once(
            CommandCode::ShortUpload,
            0,
            ScenarioFault::Disconnect,
        ));
    let mut harness = Harness::new(protected_with(scenario), 2);
    harness.master.connect(0).await.expect("建链成功");
    harness.master.unlock().await.expect("解锁成功");
    let list = DaqListSpec::new(
        0,
        1,
        vec![DaqSignal {
            address: Address::new(0x1000),
            len: byte_len(2),
        }],
    )
    .expect("DAQ 配置合法");
    harness
        .master
        .configure_daq(&[list])
        .await
        .expect("DAQ 启动成功");
    assert_eq!(
        harness.state(),
        EcuState {
            running: true,
            unlocked: true,
            pending_seed: false,
            daq_running: true,
            daq_lists: 1,
        },
        "故障前会话资源都在"
    );
    let frames = harness.tick_frames();
    assert_eq!(frames.len(), 1, "固定样本按 DAQ 节拍输出一帧");
    assert_eq!(
        frames[0].data,
        vec![0x00, 0xDE, 0xAD],
        "DTO 是 ODT 编号加固定样本字节"
    );

    let fault = harness
        .master
        .read(Address::new(0x1000), byte_len(2))
        .await
        .expect_err("触发断链后读取失败");
    assert_eq!(
        fault.code(),
        FaultCode::new(Domain::Xcp, seq::TIMEOUT).expect("TIMEOUT 序号合法")
    );
    assert_eq!(harness.state(), CLOSED, "断链必须释放解锁、种子与 DAQ 资源");
    assert!(
        harness.tick_frames().is_empty(),
        "DAQ 资源释放后不再输出样本"
    );
    let events = harness.events();
    let tail = &events[events.len() - 3..];
    assert!(
        tail.iter().all(|entry| {
            entry.command == CommandCode::ShortUpload
                && entry.outcome == ScenarioOutcome::Disconnected
        }),
        "首发与重发都应落在断链状态：{tail:?}"
    );

    harness.master.connect(0).await.expect("断链后可重连");
    assert_eq!(harness.state(), OPEN_LOCKED, "重连得到干净会话");
    assert_eq!(
        harness
            .master
            .read(Address::new(0x1000), byte_len(2))
            .await
            .expect("重连后可读"),
        vec![0xDE, 0xAD],
        "会话资源释放不影响标定页内存"
    );

    let locked = harness
        .master
        .write(Address::new(0x1000), &[0x01, 0x02])
        .await
        .expect_err("重连不继承上一次解锁");
    assert_eq!(
        locked.code(),
        FaultCode::new(Domain::Xcp, seq::SLAVE_ERROR).expect("SLAVE_ERROR 序号合法")
    );
    assert!(locked.message().contains("0x25"), "实际: {locked}");

    harness.master.unlock().await.expect("重新解锁");
    harness
        .master
        .write(Address::new(0x1000), &[0x01, 0x02])
        .await
        .expect("解锁后可写");
    harness.master.disconnect().await.expect("正常断链");
    assert_eq!(harness.state(), CLOSED);
}

#[tokio::test]
async fn rejected_unlock_consumes_the_seed_and_retry_succeeds() {
    let scenario = SimScenario::new().with_fault(FaultPoint::once(
        CommandCode::Unlock,
        0,
        ScenarioFault::RejectUnlock(ErrorCode::AccessLocked),
    ));
    let mut harness = Harness::new(protected_with(scenario), 0);
    harness.master.connect(0).await.expect("建链成功");

    let fault = harness.master.unlock().await.expect_err("从站拒绝解锁");
    assert_eq!(
        fault.code(),
        FaultCode::new(Domain::Xcp, seq::SLAVE_ERROR).expect("SLAVE_ERROR 序号合法")
    );
    assert!(fault.message().contains("0x25"), "实际: {fault}");
    assert!(
        fault.hint().is_some_and(|hint| hint.contains("unlock")),
        "提示要指向解锁流程：{fault}"
    );
    assert_eq!(harness.state(), OPEN_LOCKED, "被拒后仍保持锁定");
    assert!(!harness.state().pending_seed, "失败解锁不能留下种子");

    harness.master.unlock().await.expect("重新取种子后可解锁");
    assert_eq!(harness.state(), OPEN_UNLOCKED);
    harness
        .master
        .write(Address::new(0x2000), &[0xAA, 0xBB])
        .await
        .expect("解锁后可写");
    assert_eq!(harness.memory(0x2000, 2), vec![0xAA, 0xBB]);
    assert_eq!(
        harness.events(),
        vec![
            event(CommandCode::Connect, ScenarioOutcome::Ok),
            event(CommandCode::GetSeed, ScenarioOutcome::Ok),
            event(
                CommandCode::Unlock,
                ScenarioOutcome::Error(ErrorCode::AccessLocked as u8)
            ),
            event(CommandCode::GetSeed, ScenarioOutcome::Ok),
            event(CommandCode::Unlock, ScenarioOutcome::Ok),
            event(CommandCode::SetMta, ScenarioOutcome::Ok),
            event(CommandCode::Download, ScenarioOutcome::Ok),
            event(CommandCode::ShortUpload, ScenarioOutcome::Ok),
        ]
    );
}

#[tokio::test]
async fn partial_write_reports_error_after_committing_the_prefix() {
    let scenario = SimScenario::new()
        .with_sample(0x2000, vec![0xEE; 14])
        .with_fault(FaultPoint::once(
            CommandCode::Download,
            1,
            ScenarioFault::PartialWrite {
                accepted: 3,
                error: ErrorCode::AccessDenied,
            },
        ));
    let mut harness = Harness::new(protected_with(scenario), 0);
    harness.master.connect(0).await.expect("建链成功");
    harness.master.unlock().await.expect("解锁成功");

    let data: Vec<u8> = (0x10..=0x1D).collect();
    let fault = harness
        .master
        .write(Address::new(0x2000), &data)
        .await
        .expect_err("第二块写失败");
    assert_eq!(
        fault.code(),
        FaultCode::new(Domain::Xcp, seq::SLAVE_ERROR).expect("SLAVE_ERROR 序号合法")
    );
    assert!(fault.message().contains("0x24"), "实际: {fault}");

    let mut expected = vec![0xEE; 14];
    expected[..9].copy_from_slice(&data[..9]);
    assert_eq!(
        harness.memory(0x2000, 14),
        expected,
        "第一块完整写入，第二块只落前缀，其余保持原值"
    );
    assert_eq!(
        harness.events(),
        vec![
            event(CommandCode::Connect, ScenarioOutcome::Ok),
            event(CommandCode::GetSeed, ScenarioOutcome::Ok),
            event(CommandCode::Unlock, ScenarioOutcome::Ok),
            event(CommandCode::SetMta, ScenarioOutcome::Ok),
            event(CommandCode::Download, ScenarioOutcome::Ok),
            event(
                CommandCode::Download,
                ScenarioOutcome::Error(ErrorCode::AccessDenied as u8)
            ),
        ],
        "失败后不应继续发写后读回"
    );
    assert!(!harness.state().pending_seed);

    harness.master.disconnect().await.expect("正常断链");
    assert_eq!(harness.state(), CLOSED, "断链释放解锁状态");
    assert_eq!(
        harness.memory(0x2000, 14),
        expected,
        "会话释放不抹掉已经写入的标定页字节"
    );
}

#[tokio::test]
async fn readback_mismatch_reports_verify_fault_without_changing_memory() {
    let scenario = SimScenario::new()
        .with_sample(0x2000, vec![0; 4])
        .with_fault(FaultPoint::once(
            CommandCode::ShortUpload,
            0,
            ScenarioFault::MismatchRead {
                offset: 1,
                xor: 0x80,
            },
        ));
    let mut harness = Harness::new(
        SimEcu::new(SimEcuConfig::default_ids()).with_scenario(scenario),
        0,
    );
    harness.master.connect(0).await.expect("建链成功");

    let data = [0x01, 0x02, 0x03, 0x04];
    let fault = harness
        .master
        .write(Address::new(0x2000), &data)
        .await
        .expect_err("模拟读回与写入值不符");
    assert_eq!(
        fault.code(),
        FaultCode::new(Domain::Xcp, seq::VERIFY).expect("VERIFY 序号合法")
    );
    assert!(fault.message().contains("第 1 字节"), "实际: {fault}");
    assert!(fault.message().contains("0x82"), "实际: {fault}");
    assert_eq!(
        harness.memory(0x2000, 4),
        data,
        "真正的内存写入成功，故障来自读回路径"
    );
    assert_eq!(
        harness
            .master
            .read(Address::new(0x2000), byte_len(4))
            .await
            .expect("一次性篡改耗尽后可读回真实值"),
        data
    );
    assert_eq!(
        harness.events(),
        vec![
            event(CommandCode::Connect, ScenarioOutcome::Ok),
            event(CommandCode::SetMta, ScenarioOutcome::Ok),
            event(CommandCode::Download, ScenarioOutcome::Ok),
            event(CommandCode::ShortUpload, ScenarioOutcome::Ok),
            event(CommandCode::ShortUpload, ScenarioOutcome::Ok),
        ]
    );
}
