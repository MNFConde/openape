//! 运行时 DAQ 重配：同一条样本流、同一个泵，失败时恢复旧配置。

#![allow(clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use openape_bus::{Bus, BusCapabilities, BusError, CanFrame, CanId};
use openape_cal_core::{Address, ByteLen};
use openape_session::tx::Exclusive;
use openape_session::{CaptureConfig, DaqCapture, DaqStream, Session, SessionConfig};
use openape_xcp::{DaqLayout, DaqListSpec, DaqSignal};
use openape_xcp_proto::{ErrorCode, Response};
use tokio::sync::mpsc;

struct ScriptedBus {
    inbound: tokio::sync::Mutex<mpsc::UnboundedReceiver<CanFrame>>,
    sent: Mutex<Vec<CanFrame>>,
}

impl ScriptedBus {
    fn pair() -> (Arc<Self>, mpsc::UnboundedSender<CanFrame>) {
        let (inbound, receiver) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                inbound: tokio::sync::Mutex::new(receiver),
                sent: Mutex::new(Vec::new()),
            }),
            inbound,
        )
    }

    fn sent(&self) -> Vec<CanFrame> {
        self.sent.lock().expect("锁未中毒").clone()
    }
}

#[async_trait]
impl Bus for ScriptedBus {
    fn backend(&self) -> &'static str {
        "scripted"
    }

    fn channel(&self) -> &str {
        "scripted0"
    }

    fn capabilities(&self) -> BusCapabilities {
        BusCapabilities::CLASSIC_SOFT_TIMESTAMP
    }

    async fn send(&self, frame: CanFrame) -> Result<(), BusError> {
        self.sent.lock().expect("锁未中毒").push(frame);
        Ok(())
    }

    async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
        let mut inbound = self.inbound.lock().await;
        match tokio::time::timeout(timeout, inbound.recv()).await {
            Ok(Some(frame)) => Ok(frame),
            Ok(None) => Err(BusError::Closed),
            Err(_) => Err(BusError::Timeout {
                waited_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            }),
        }
    }
}

fn response(response: Response) -> CanFrame {
    CanFrame::new(response_id(), response.encode()).expect("XCP 响应不超过一帧")
}

fn response_id() -> CanId {
    CanId::standard_const(0x601)
}

fn ok(payload: Vec<u8>) -> Response {
    Response::Ok { payload }
}

fn connect_ok() -> Response {
    ok(vec![0x05, 0x00, 8, 8, 0, 1, 1])
}

fn queue_daq_ok(inbound: &mpsc::UnboundedSender<CanFrame>, first_pid: u8) {
    for _ in 0..7 {
        inbound
            .send(response(ok(Vec::new())))
            .expect("测试通道可用");
    }
    inbound
        .send(response(ok(vec![first_pid, 0])))
        .expect("测试通道可用");
}

fn daq_list(event: u16, prescaler: u8, address: u32, len: u16) -> DaqListSpec {
    DaqListSpec::new(
        event,
        prescaler,
        vec![DaqSignal {
            address: Address::new(address),
            len: ByteLen::new(len).expect("测试长度非零"),
        }],
    )
    .expect("测试 DAQ list 合法")
}

fn dto(pid: u8, payload: &[u8]) -> CanFrame {
    let mut data = vec![pid];
    data.extend_from_slice(payload);
    CanFrame::new(response_id(), data).expect("DTO 不超过一帧")
}

async fn connected_session() -> (Arc<ScriptedBus>, mpsc::UnboundedSender<CanFrame>, Session) {
    let (bus, inbound) = ScriptedBus::pair();
    inbound.send(response(connect_ok())).expect("测试通道可用");
    let mut session =
        Session::open_with_bus(SessionConfig::new("scripted0"), bus.clone()).expect("能开会话");
    session.connect(0).await.expect("建链成功");
    (bus, inbound, session)
}

async fn configure_initial(
    session: &mut Session,
    inbound: &mpsc::UnboundedSender<CanFrame>,
    list: &DaqListSpec,
) -> DaqLayout {
    queue_daq_ok(inbound, 0);
    session
        .configure_daq(std::slice::from_ref(list))
        .await
        .expect("初始 DAQ 配置成功")
}

#[tokio::test]
async fn runtime_reconfigure_keeps_the_stream_and_applies_event_and_prescaler() {
    let (bus, inbound, mut session) = connected_session().await;
    let old_list = daq_list(1, 2, 0x1000, 1);
    let old_layout = configure_initial(&mut session, &inbound, &old_list).await;
    let capture = session
        .start_capture_with(old_layout.clone(), CaptureConfig::default())
        .expect("帧来源可以起泵");
    let mut reader = capture.stream().subscribe();
    let stream_before = capture.stream() as *const DaqStream;

    inbound.send(dto(0, &[0x11])).expect("测试通道可用");
    let first = tokio::time::timeout(Duration::from_secs(2), reader.recv())
        .await
        .expect("初始样本不应超时")
        .expect("流仍打开");
    assert_eq!(first.payload, [0x11]);

    let session = tokio::sync::Mutex::new(session);
    let mut gate = Exclusive::acquire(&session, Some(&capture))
        .await
        .expect("泵应确认独占");
    let new_list = daq_list(7, 5, 0x2000, 2);
    queue_daq_ok(&inbound, 0);
    let new_layout = gate
        .reconfigure_daq(std::slice::from_ref(&new_list))
        .await
        .expect("运行时重配成功");
    assert_eq!(new_layout.len(), 1);
    assert_eq!(gate.active_daq(), Some(&new_layout));
    inbound.send(dto(0, &[0x33, 0x44])).expect("发送新布局 DTO");
    inbound.send(response(ok(vec![0x55]))).expect("命令响应");
    let result = gate
        .read(Address::new(0x2000), ByteLen::new(1).unwrap())
        .await
        .unwrap();
    assert_eq!(result, [0x55]);
    let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sample.payload, [0x33, 0x44]);
    drop(gate);

    let stream_after = capture.stream() as *const DaqStream;
    assert!(
        std::ptr::eq(stream_before, stream_after),
        "重配必须复用同一条 DaqStream"
    );
    assert!(capture.is_active(), "新布局应继续由原泵交付");

    inbound.send(dto(0, &[0xAA, 0xBB])).expect("测试通道可用");
    let second = tokio::time::timeout(Duration::from_secs(2), reader.recv())
        .await
        .expect("重配后的样本不应超时")
        .expect("流仍打开");
    assert_eq!(second.payload, [0xAA, 0xBB]);
    assert!(
        second.timestamp_us >= first.timestamp_us,
        "时间轴不能因重配归零"
    );
    assert_eq!(
        capture.stats().produced,
        3,
        "同一个流累计产出，不能换流后从零计"
    );

    let modes: Vec<_> = bus
        .sent()
        .into_iter()
        .filter(|frame| frame.data.first() == Some(&0xE0))
        .collect();
    assert_eq!(modes.len(), 2, "初始配置与重配各下发一次 SET_DAQ_LIST_MODE");
    let mode = &modes[1].data;
    assert_eq!(
        u16::from_le_bytes([mode[4], mode[5]]),
        7,
        "新事件通道必须下发"
    );
    assert_eq!(mode[6], 5, "新预分频必须下发");
}

#[tokio::test]
async fn a_parked_pump_accepts_the_first_runtime_configuration() {
    let (_bus, inbound, session) = connected_session().await;
    let capture = session
        .start_capture_with(DaqLayout::default(), CaptureConfig::default())
        .expect("帧来源可以起泵");
    let mut reader = capture.stream().subscribe();
    assert!(!capture.is_active(), "空布局不应报告正在采集");
    let session = tokio::sync::Mutex::new(session);

    let mut gate = Exclusive::acquire(&session, Some(&capture))
        .await
        .expect("停靠的泵也必须响应独占");
    queue_daq_ok(&inbound, 0);
    gate.reconfigure_daq(&[daq_list(2, 4, 0x2000, 2)])
        .await
        .expect("首次运行时配置应启用同一条泵");
    assert!(capture.is_active());
    drop(gate);

    inbound.send(dto(0, &[0xDE, 0xAD])).expect("测试通道可用");
    let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
        .await
        .expect("启用后不应超时")
        .expect("流仍打开");
    assert_eq!(sample.payload, [0xDE, 0xAD]);
}

#[tokio::test]
async fn invalid_reconfigure_is_rejected_before_touching_the_capture() {
    let (bus, inbound, mut session) = connected_session().await;
    let old_list = daq_list(1, 2, 0x1000, 1);
    let old_layout = configure_initial(&mut session, &inbound, &old_list).await;
    let capture = session
        .start_capture_with(old_layout.clone(), CaptureConfig::default())
        .expect("帧来源可以起泵");
    let mut reader = capture.stream().subscribe();
    let session = tokio::sync::Mutex::new(session);
    let sent_before = bus.sent().len();

    let mut gate = Exclusive::acquire(&session, Some(&capture))
        .await
        .expect("泵应确认独占");
    let mut invalid = daq_list(3, 1, 0x2000, 1);
    invalid.prescaler = 0;
    let fault = gate
        .reconfigure_daq(&[invalid])
        .await
        .expect_err("零预分频必须被拒");

    assert!(fault.message().contains("prescaler"), "{fault}");
    assert_eq!(bus.sent().len(), sent_before, "校验失败不能动从站");
    assert_eq!(gate.active_daq(), Some(&old_layout), "旧配置必须保留");
    drop(gate);

    assert!(capture.is_active(), "拒绝切换后原采集仍继续");
    inbound.send(dto(0, &[0x42])).expect("测试通道可用");
    let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
        .await
        .expect("拒绝重配后原流继续")
        .expect("流仍打开");
    assert_eq!(sample.payload, [0x42]);
}

#[tokio::test]
async fn a_mid_reconfigure_failure_replays_the_old_config() {
    let (bus, inbound, mut session) = connected_session().await;
    let old_list = daq_list(1, 2, 0x1000, 1);
    let old_layout = configure_initial(&mut session, &inbound, &old_list).await;
    let capture = session
        .start_capture_with(old_layout.clone(), CaptureConfig::default())
        .expect("帧来源可以起泵");
    let mut reader = capture.stream().subscribe();
    let session = tokio::sync::Mutex::new(session);

    let mut gate = Exclusive::acquire(&session, Some(&capture))
        .await
        .expect("泵应确认独占");
    for _ in 0..4 {
        inbound
            .send(response(ok(Vec::new())))
            .expect("测试通道可用");
    }
    inbound
        .send(response(Response::Err {
            code: ErrorCode::AccessDenied as u8,
        }))
        .expect("测试通道可用");
    queue_daq_ok(&inbound, 0);

    let fault = gate
        .reconfigure_daq(&[daq_list(4, 3, 0x2000, 2)])
        .await
        .expect_err("中途被从站拒绝");
    assert!(
        fault
            .hint()
            .is_some_and(|hint| hint.contains("已恢复旧配置")),
        "{fault}"
    );
    assert_eq!(gate.active_daq(), Some(&old_layout));
    drop(gate);

    inbound.send(dto(0, &[0x55])).expect("测试通道可用");
    let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
        .await
        .expect("恢复后旧流继续")
        .expect("流仍打开");
    assert_eq!(sample.payload, [0x55]);
    assert_eq!(
        bus.sent()
            .iter()
            .filter(|frame| frame.data.first() == Some(&0xD6))
            .count(),
        3,
        "初始配置、失败的新配置、回滚各 FREE_DAQ 一次"
    );
}

#[tokio::test]
async fn a_rolled_back_reconfigure_still_relays_dtos_for_the_same_guard() {
    let (_bus, inbound, mut session) = connected_session().await;
    let old_list = daq_list(1, 2, 0x1000, 1);
    let old_layout = configure_initial(&mut session, &inbound, &old_list).await;
    let capture = session
        .start_capture_with(old_layout.clone(), CaptureConfig::default())
        .expect("帧来源可以起泵");
    let mut reader = capture.stream().subscribe();
    let session = tokio::sync::Mutex::new(session);

    let mut gate = Exclusive::acquire(&session, Some(&capture))
        .await
        .expect("泵应确认独占");
    for _ in 0..4 {
        inbound
            .send(response(ok(Vec::new())))
            .expect("测试通道可用");
    }
    inbound
        .send(response(Response::Err {
            code: ErrorCode::AccessDenied as u8,
        }))
        .expect("测试通道可用");
    queue_daq_ok(&inbound, 0);

    let fault = gate
        .reconfigure_daq(&[daq_list(4, 3, 0x2000, 2)])
        .await
        .expect_err("中途被从站拒绝");
    assert!(
        fault
            .hint()
            .is_some_and(|hint| hint.contains("已恢复旧配置")),
        "{fault}"
    );
    assert_eq!(gate.active_daq(), Some(&old_layout));

    inbound.send(dto(0, &[0x66])).expect("发送 DTO");
    inbound
        .send(response(ok(vec![0x11, 0x22])))
        .expect("命令响应");
    let result = gate
        .read(Address::new(0x1000), ByteLen::new(2).expect("长度"))
        .await
        .expect("回滚后同守卫仍可继续发命令");
    assert_eq!(result, [0x11, 0x22]);

    let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
        .await
        .expect("回滚后命令期间收到的 DTO 仍应转发给原采集泵")
        .expect("流仍打开");
    assert_eq!(sample.payload, [0x66]);
}

#[tokio::test]
async fn an_unrecoverable_reconfigure_stops_the_capture_and_clears_status() {
    let (_bus, inbound, mut session) = connected_session().await;
    let old_list = daq_list(1, 2, 0x1000, 1);
    let old_layout = configure_initial(&mut session, &inbound, &old_list).await;
    let capture: DaqCapture = session
        .start_capture_with(old_layout, CaptureConfig::default())
        .expect("帧来源可以起泵");
    let mut reader = capture.stream().subscribe();
    let session = tokio::sync::Mutex::new(session);

    let mut gate = Exclusive::acquire(&session, Some(&capture))
        .await
        .expect("泵应确认独占");
    for _ in 0..4 {
        inbound
            .send(response(ok(Vec::new())))
            .expect("测试通道可用");
    }
    inbound
        .send(response(Response::Err {
            code: ErrorCode::AccessDenied as u8,
        }))
        .expect("测试通道可用");
    inbound
        .send(response(Response::Err {
            code: ErrorCode::AccessDenied as u8,
        }))
        .expect("回滚第一步失败");

    let fault = gate
        .reconfigure_daq(&[daq_list(4, 3, 0x2000, 2)])
        .await
        .expect_err("新配置和旧配置都失败");
    assert!(
        fault.hint().is_some_and(|hint| hint.contains("采集已停止")),
        "{fault}"
    );
    assert!(gate.active_daq().is_none(), "不可恢复时不能继续报告旧状态");
    assert!(!capture.is_active(), "采集泵必须实际停止");
    drop(gate);

    inbound.send(dto(0, &[0x99])).expect("测试通道可用");
    let ended = tokio::time::timeout(Duration::from_millis(200), reader.recv())
        .await
        .expect("停泵必须主动结束样本流");
    assert!(ended.is_none(), "状态为停止后订阅者应收到流结束");
}

#[tokio::test]
async fn exclusive_command_relays_interleaved_dtos_before_releasing_the_bus() {
    let (_, inbound, mut session) = connected_session().await;
    let layout = configure_initial(&mut session, &inbound, &daq_list(0, 1, 0x2000, 2)).await;
    let capture = session.start_capture(layout).expect("采集");
    let mut reader = capture.stream().subscribe();
    let lock = tokio::sync::Mutex::new(session);
    let mut gate = Exclusive::acquire(&lock, Some(&capture))
        .await
        .expect("独占");
    for value in 1..=3 {
        inbound.send(dto(0, &[value, 0])).expect("发送 DTO");
    }
    inbound.send(response(ok(vec![11, 22]))).expect("命令响应");
    let result = gate
        .read(Address::new(0x1000), ByteLen::new(2).expect("长度"))
        .await
        .expect("读内存");
    assert_eq!(result, [11, 22]);
    for value in 1..=3 {
        let sample = tokio::time::timeout(Duration::from_secs(1), reader.recv())
            .await
            .expect("事务未结束时也应出样")
            .expect("未关闭");
        assert_eq!(sample.payload, [value, 0]);
    }
    drop(gate);
    inbound.send(dto(0, &[4, 0])).expect("恢复采集");
    let sample = tokio::time::timeout(Duration::from_secs(1), reader.recv())
        .await
        .expect("交还接收权")
        .expect("未关闭");
    assert_eq!(sample.payload, [4, 0]);
    assert_eq!(capture.stats().produced, 4);
}

#[tokio::test]
async fn cancelled_layout_change_never_decodes_unknown_frames_with_old_layout() {
    let (bus, inbound, mut session) = connected_session().await;
    let layout = configure_initial(&mut session, &inbound, &daq_list(1, 2, 0x1000, 1)).await;
    let capture = session
        .start_capture_with(layout, CaptureConfig::default())
        .expect("采集泵");
    let mut reader = capture.stream().subscribe();
    let session = tokio::sync::Mutex::new(session);
    let mut gate = Exclusive::acquire(&session, Some(&capture))
        .await
        .expect("独占");
    let before = bus.sent().len();
    let lists = [daq_list(4, 3, 0x2000, 2)];
    // 首条命令已经发出，设备没有回执。丢弃 future，但保留独占守卫。
    {
        let mut change = std::pin::pin!(gate.reconfigure_daq(&lists));
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(
                change.as_mut().poll(cx).is_pending()
            ))
            .await
        );
    }
    assert!(bus.sent().len() > before);
    assert!(gate.active_daq().is_none());
    assert!(
        tokio::time::timeout(Duration::from_secs(2), reader.recv())
            .await
            .expect("取消后应关闭样本流")
            .is_none()
    );
    assert!(!capture.is_active());
}
