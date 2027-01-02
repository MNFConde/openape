//! 第二接缝（M5-30）：一台上层只经 `dyn` 使用、且一个 CAN 帧都不发的协议设备。
//!
//! 假设备把标定值放在内存里、DAQ 出样由测试直接喂已归一的 DTO。全程没有
//! `Bus`，因此这组用例同时守住"原生协议设备不必伪造 CAN 帧"这条分工。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use openape_cal_core::quirk::Quirks;
use openape_cal_core::{Address, ByteLen};
use openape_diag::{Domain, Fault, FaultCode, Severity};
use openape_format_dbc::load_str;
use openape_session::tx::Exclusive;
use openape_session::{
    CaptureConfig, CaptureSource, Captured, DbcBinding, NativeDto, Received, Session, seq,
};
use openape_xcp::connection::DaqEvent;
use openape_xcp::{ConnectInfo, DaqLayout, DaqListSpec, DaqSignal, SessionStatus, XcpConnection};
use tokio::sync::mpsc;

/// 假设备的一个调用名。断言调用序列用。
type Calls = Arc<Mutex<Vec<&'static str>>>;

#[path = "native_xcp/page_boundary.rs"]
mod page_boundary;

/// 只会说协议、不吐 CAN 帧的假设备。
struct FakeDevice {
    /// 标定区起点与内容。读写都落在这段内存上。
    base: u32,
    memory: Mutex<Vec<u8>>,
    calls: Calls,
    /// 建链状态。断链后必须清掉。
    connected: Arc<AtomicBool>,
    /// 每次 `configure_daq` 用掉一项：`Ok(首 ODT 编号)` 或 `Err(原因)`。
    configure: Mutex<VecDeque<Result<u8, String>>>,
    switches: Option<Arc<event_switch::Probe>>,
}

impl FakeDevice {
    fn required(&self) -> Result<(), Fault> {
        if self.connected.load(Ordering::Acquire) {
            return Ok(());
        }
        Err(Fault::new(
            FaultCode::from_const(Domain::Xcp, 5),
            Severity::Error,
            "会话未建立",
        ))
    }

    fn index(&self, address: Address, len: usize) -> Result<(usize, usize), Fault> {
        let start = address
            .get()
            .checked_sub(self.base)
            .and_then(|offset| usize::try_from(offset).ok())
            .ok_or_else(|| {
                Fault::new(
                    FaultCode::from_const(Domain::Xcp, 9),
                    Severity::Error,
                    format!("地址 {address} 不在标定区"),
                )
            })?;
        let end = start + len;
        if end > self.memory.lock().expect("锁未中毒").len() {
            return Err(Fault::new(
                FaultCode::from_const(Domain::Xcp, 9),
                Severity::Error,
                format!("地址 {address} 起 {len} 字节越界"),
            ));
        }
        Ok((start, end))
    }
}

#[async_trait]
impl XcpConnection for FakeDevice {
    fn set_quirks(&mut self, _quirks: Arc<dyn Quirks>) {
        // 原生协议设备没有字节布局怪癖，但注入点必须在建链前显式收下。
        self.calls.lock().expect("锁未中毒").push("set_quirks");
    }

    fn validate_daq(&self, lists: &[DaqListSpec]) -> Result<(), Fault> {
        self.calls.lock().expect("锁未中毒").push("validate_daq");
        for (index, spec) in lists.iter().enumerate() {
            if spec.prescaler == 0 {
                return Err(Fault::new(
                    FaultCode::from_const(Domain::Xcp, 8),
                    Severity::Error,
                    format!("DAQ list {index} 的 prescaler 为 0"),
                ));
            }
        }
        Ok(())
    }

    async fn connect(&mut self, _mode: u8) -> Result<ConnectInfo, Fault> {
        self.calls.lock().expect("锁未中毒").push("connect");
        self.connected.store(true, Ordering::Release);
        Ok(ConnectInfo {
            resource: 0x05,
            comm_mode_basic: 0,
            max_cto: 8,
            max_dto: 8,
            protocol_version: Some((1, 0)),
            transport_version: Some((1, 0)),
        })
    }

    async fn disconnect(&mut self) -> Result<(), Fault> {
        self.calls.lock().expect("锁未中毒").push("disconnect");
        self.required()?;
        self.connected.store(false, Ordering::Release);
        Ok(())
    }

    async fn status(&mut self) -> Result<SessionStatus, Fault> {
        Ok(SessionStatus {
            running: self.connected.load(Ordering::Acquire),
            protection: 0,
        })
    }

    async fn read(&mut self, address: Address, len: ByteLen) -> Result<Vec<u8>, Fault> {
        self.calls.lock().expect("锁未中毒").push("read");
        self.required()?;
        let (start, end) = self.index(address, usize::from(len.get()))?;
        Ok(self.memory.lock().expect("锁未中毒")[start..end].to_vec())
    }

    async fn write(&mut self, address: Address, data: &[u8]) -> Result<(), Fault> {
        self.calls.lock().expect("锁未中毒").push("write");
        self.required()?;
        let (start, end) = self.index(address, data.len())?;
        self.memory.lock().expect("锁未中毒")[start..end].copy_from_slice(data);
        Ok(())
    }

    async fn cal_page(&mut self) -> Result<u8, Fault> {
        self.calls.lock().expect("锁未中毒").push("cal_page");
        self.required()?;
        Ok(0)
    }

    async fn set_cal_page(&mut self, _page: u8) -> Result<(), Fault> {
        self.calls.lock().expect("锁未中毒").push("set_cal_page");
        self.required()
    }

    async fn unlock(&mut self) -> Result<(), Fault> {
        self.calls.lock().expect("锁未中毒").push("unlock");
        self.required()
    }

    async fn daq_events(&mut self) -> Result<Vec<DaqEvent>, Fault> {
        self.required()?;
        if self.switches.is_some() {
            self.calls.lock().expect("调用").push("directory");
            return Ok(event_switch::directory());
        }
        Ok(Vec::new())
    }

    fn supports_list_switch(&self) -> bool {
        self.switches.is_some()
    }

    async fn switch_list(
        &mut self,
        index: u16,
        spec: &DaqListSpec,
        first: u8,
    ) -> Result<(), Fault> {
        self.required()?;
        let probe = self.switches.as_ref().expect("不支持的驱动不可收到切换");
        probe.submit(index, spec, first).await;
        Ok(())
    }

    async fn configure_daq(&mut self, lists: &[DaqListSpec]) -> Result<DaqLayout, Fault> {
        self.calls.lock().expect("锁未中毒").push("configure_daq");
        self.required()?;
        let planned = self
            .configure
            .lock()
            .expect("锁未中毒")
            .pop_front()
            .unwrap_or(Ok(0));
        let first = planned.map_err(|reason| {
            Fault::new(
                FaultCode::from_const(Domain::Xcp, 8),
                Severity::Error,
                reason,
            )
        })?;
        let mut layout = DaqLayout::default();
        for (index, spec) in lists.iter().enumerate() {
            let pid = first + index as u8;
            layout.insert(pid, &spec.signals);
            layout.insert_list(index as u16, pid);
        }
        Ok(layout)
    }
}

/// 原生协议的采集来源：测试直接往通道里喂已归一的 DTO。
struct NativeSource {
    inbound: tokio::sync::Mutex<mpsc::UnboundedReceiver<Received>>,
}

#[async_trait]
impl CaptureSource for NativeSource {
    async fn recv(&self, timeout: Duration) -> Result<Received, Fault> {
        let mut inbound = self.inbound.lock().await;
        match tokio::time::timeout(timeout, inbound.recv()).await {
            Ok(Some(received)) => Ok(received),
            // 测试把发送端丢了就等于来源终止。
            Ok(None) => Ok(Received::Terminated),
            Err(_) => Ok(Received::Timeout),
        }
    }
}

/// 一对假设备与假来源：出样通道、调用序列和建链标志都可观察。
struct Fixture {
    connection: Mutex<Option<Box<dyn XcpConnection>>>,
    source: Arc<dyn CaptureSource>,
    outbound: mpsc::UnboundedSender<Received>,
    calls: Calls,
    connected: Arc<AtomicBool>,
}

fn fixture(configure: impl IntoIterator<Item = Result<u8, String>>) -> Fixture {
    fixture_with_switch(configure, None)
}

#[path = "native_xcp/event_switch.rs"]
mod event_switch;

fn fixture_with_switch(
    configure: impl IntoIterator<Item = Result<u8, String>>,
    switches: Option<Arc<event_switch::Probe>>,
) -> Fixture {
    let (outbound, inbound) = mpsc::unbounded_channel();
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let connected = Arc::new(AtomicBool::new(false));
    let device = FakeDevice {
        base: 0x1000,
        memory: Mutex::new(vec![0; 8]),
        calls: Arc::clone(&calls),
        connected: Arc::clone(&connected),
        configure: Mutex::new(configure.into_iter().collect()),
        switches,
    };
    Fixture {
        connection: Mutex::new(Some(Box::new(device))),
        source: Arc::new(NativeSource {
            inbound: tokio::sync::Mutex::new(inbound),
        }),
        outbound,
        calls,
        connected,
    }
}

impl Fixture {
    /// 注入一对假对象。只能注入一次：会话拿走协议对象的所有权。
    fn session(&self) -> Session {
        let connection = self
            .connection
            .lock()
            .expect("锁未中毒")
            .take()
            .expect("协议对象只能注入一次");
        Session::inject(connection, Arc::clone(&self.source), "native:fake")
    }

    fn called(&self) -> Vec<&'static str> {
        self.calls.lock().expect("锁未中毒").clone()
    }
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

fn dto(pid: u8, payload: &[u8]) -> Received {
    Received::Data(Captured::Dto(NativeDto {
        pid,
        payload: payload.to_vec(),
        at: None,
    }))
}

#[tokio::test]
async fn a_native_device_runs_connect_read_write_daq_and_disconnect_without_a_bus() {
    let fixture = fixture([Ok(0u8)]);
    let mut session = fixture.session().with_quirks(Arc::new(
        openape_cal_core::quirk::QuirkConfig::default().quirks(),
    ));
    assert_eq!(session.channel(), "native:fake");
    assert_eq!(
        session.backend(),
        None,
        "没有帧总线就没有后端名，不编造 CAN 后端"
    );
    assert_eq!(session.capabilities(), None, "没有帧总线就没有通道能力");

    let info = session.connect(0).await.expect("建链成功");
    assert_eq!(info.max_dto, 8, "会话参数来自协议对象，不经 CAN");
    assert!(fixture.connected.load(Ordering::Acquire));

    let address = Address::new(0x1000);
    session
        .write_raw(address, &[0xDE, 0xAD])
        .await
        .expect("写入成功");
    let read_back = session.read(address, ByteLen::TWO).await.expect("读回成功");
    assert_eq!(read_back, vec![0xDE, 0xAD], "写后读回要对得上");

    let list = daq_list(0, 1, 0x1000, 2);
    let layout = session
        .configure_daq(std::slice::from_ref(&list))
        .await
        .expect("配置 DAQ 成功");
    assert_eq!(layout.len(), 1);
    assert_eq!(session.active_daq(), Some(&layout));

    let capture = session.start_capture(layout).expect("原生来源可以起泵");
    let mut reader = capture.stream().subscribe();
    fixture
        .outbound
        .send(dto(0, &[0x11, 0x22]))
        .expect("测试通道可用");
    let sample = tokio::time::timeout(Duration::from_secs(2), reader.recv())
        .await
        .expect("不该超时")
        .expect("应有一条样本");
    assert_eq!(sample.pid, 0, "原生路径直接用已归一的编号");
    assert_eq!(
        sample.payload,
        vec![0x11, 0x22],
        "原生载荷原样进样本：再剥一次头会把数据吃掉"
    );
    assert_eq!(capture.stats().produced, 1);

    capture.shutdown().await;
    session.disconnect().await.expect("断链成功");
    assert!(session.active_daq().is_none(), "断链必须清掉活动布局");
    assert!(!fixture.connected.load(Ordering::Acquire), "断链要断干净");
    assert_eq!(
        fixture.called(),
        vec![
            "set_quirks",
            "connect",
            "write",
            "read",
            "configure_daq",
            "disconnect"
        ],
        "调用序列：建链前注入档案，读写与配 DAQ 按序，最后断链"
    );
}

#[tokio::test]
async fn a_native_source_refuses_raw_frames_and_dbc_instead_of_faking_can() {
    let fixture = fixture([]);
    let session = fixture.session();
    assert!(session.frames().is_none(), "原生来源没有帧通道");

    let frame = openape_bus::CanFrame::new(openape_bus::CanId::standard_const(0x600), [1u8, 2])
        .expect("合法帧");
    let fault = session
        .send_raw(frame)
        .await
        .expect_err("原生来源发不出裸 CAN 帧");
    assert_eq!(
        fault.code(),
        FaultCode::from_const(Domain::Session, seq::NO_FRAMES),
        "拒绝要有自己的故障序号，不能混进发送失败"
    );
    assert!(fault.hint().is_some(), "拒绝要给可操作建议");

    let dbc = DbcBinding::all(
        &load_str("BO_ 256 Engine: 8 ECU\n SG_ Speed : 0|8@1+ (1,0) [0|255] \"\" TESTER\n")
            .expect("内联 DBC 可解析"),
    )
    .expect("信号可绑定");
    let fault = session
        .start_capture_with(
            DaqLayout::default(),
            CaptureConfig {
                dbc: Some(Arc::new(dbc)),
                ..Default::default()
            },
        )
        .expect_err("没有帧通道就没有 DBC 旁路");
    assert_eq!(
        fault.code(),
        FaultCode::from_const(Domain::Session, seq::NO_FRAMES)
    );
    assert!(fault.message().contains("DBC"), "{fault}");
}

#[tokio::test]
async fn a_reconfigure_without_any_previous_layout_stops_the_capture() {
    // 无旧布局分支：新配置失败时没有可回滚的东西，只能停泵并清空状态。
    let fixture = fixture([Err("从站拒绝首次配置".to_owned())]);
    let mut session = fixture.session();
    session.connect(0).await.expect("建链成功");
    let capture = session
        .start_capture(DaqLayout::default())
        .expect("空布局也能起泵");
    let mut reader = capture.stream().subscribe();
    let session = tokio::sync::Mutex::new(session);

    let mut gate = Exclusive::acquire(&session, Some(&capture))
        .await
        .expect("泵应确认独占");
    let fault = gate
        .reconfigure_daq(&[daq_list(1, 1, 0x1000, 2)])
        .await
        .expect_err("首次配置就失败");
    assert!(
        fault
            .hint()
            .is_some_and(|hint| hint.contains("没有可恢复的旧配置")),
        "{fault}"
    );
    assert!(
        fault.message().contains("从站拒绝首次配置"),
        "主因必须保留：{fault}"
    );
    assert!(gate.active_daq().is_none(), "不可恢复时不能报告旧状态");
    assert!(!capture.is_active(), "采集泵必须实际停止");
    drop(gate);

    let ended = tokio::time::timeout(Duration::from_millis(500), reader.recv())
        .await
        .expect("停泵必须主动结束样本流");
    assert!(ended.is_none(), "状态为停止后订阅者应收到流结束");
}

#[tokio::test]
async fn a_restore_that_comes_back_with_another_layout_stops_the_capture() {
    // 恢复布局不一致：从站把旧配置配成了另一套编号，旧流已经对不上，宁可停泵。
    let fixture = fixture([Ok(0u8), Err("从站拒绝新配置".to_owned()), Ok(1u8)]);
    let mut session = fixture.session();
    session.connect(0).await.expect("建链成功");
    let old_list = daq_list(1, 2, 0x1000, 2);
    let old_layout = session
        .configure_daq(std::slice::from_ref(&old_list))
        .await
        .expect("初始配置成功");
    let capture = session.start_capture(old_layout.clone()).expect("起泵成功");
    let mut reader = capture.stream().subscribe();
    let session = tokio::sync::Mutex::new(session);

    let mut gate = Exclusive::acquire(&session, Some(&capture))
        .await
        .expect("泵应确认独占");
    let fault = gate
        .reconfigure_daq(&[daq_list(4, 3, 0x1000, 4)])
        .await
        .expect_err("恢复后的布局与旧布局不一致");
    assert!(
        fault
            .hint()
            .is_some_and(|hint| hint.contains("布局与之前不一致")),
        "{fault}"
    );
    assert!(
        fault.message().contains("从站拒绝新配置"),
        "主因必须保留：{fault}"
    );
    assert!(
        fault.hint().is_some_and(|hint| hint.contains("采集已停止")),
        "无法确认的分支要说明采集已停：{fault}"
    );
    assert!(gate.active_daq().is_none(), "布局对不上就不能续报旧状态");
    assert!(!capture.is_active(), "布局对不上就不能续旧流");
    drop(gate);

    let ended = tokio::time::timeout(Duration::from_millis(500), reader.recv())
        .await
        .expect("停泵必须主动结束样本流");
    assert!(ended.is_none());
}

#[tokio::test]
async fn a_switch_dispatched_without_the_pump_confirming_stops_the_capture() {
    // 已下发但泵未确认：第一次重配连旧配置都恢复不了，泵已经停了；从站此时
    // 再收下一套新配置，但没人能确认切换。这种分支不能假装切换成功。
    let fixture = fixture([
        Ok(0u8),
        Err("新配置被拒".to_owned()),
        Err("旧配置也配不回去".to_owned()),
        Ok(0u8),
    ]);
    let mut session = fixture.session();
    session.connect(0).await.expect("建链成功");
    let old_list = daq_list(1, 2, 0x1000, 2);
    let old_layout = session
        .configure_daq(std::slice::from_ref(&old_list))
        .await
        .expect("初始配置成功");
    let capture = session.start_capture(old_layout).expect("起泵");
    let mut reader = capture.stream().subscribe();
    let session = tokio::sync::Mutex::new(session);

    let mut gate = Exclusive::acquire(&session, Some(&capture))
        .await
        .expect("泵应确认独占");
    let lost = gate
        .reconfigure_daq(&[daq_list(4, 3, 0x1000, 2)])
        .await
        .expect_err("新配置与旧配置都失败");
    assert!(
        lost.hint()
            .is_some_and(|hint| hint.contains("旧配置恢复失败") && hint.contains("采集已停止")),
        "{lost}"
    );
    assert!(
        lost.chain()
            .any(|cause| cause.message().contains("旧配置也配不回去")),
        "回滚失败要挂成原因，不能只留一句话：{lost}"
    );

    let unconfirmed = gate
        .reconfigure_daq(&[daq_list(5, 2, 0x1000, 4)])
        .await
        .expect_err("泵已经停了，没人确认切换");
    assert_eq!(
        unconfirmed.code(),
        FaultCode::from_const(Domain::Session, seq::DAQ_RECONFIGURE),
        "归属到重配失败，不混进协议错误"
    );
    assert!(
        unconfirmed.message().contains("采集泵未确认切换"),
        "{unconfirmed}"
    );
    assert!(
        unconfirmed
            .hint()
            .is_some_and(|hint| hint.contains("重新连接")),
        "{unconfirmed}"
    );
    assert!(
        gate.active_daq().is_none(),
        "新配置已下发但未确认，不能报告成活动布局"
    );
    assert!(!capture.is_active(), "采集已经停止");
    drop(gate);

    let ended = tokio::time::timeout(Duration::from_millis(500), reader.recv())
        .await
        .expect("停泵必须主动结束样本流");
    assert!(ended.is_none());
}

#[tokio::test]
async fn a_reconnect_rebuilds_the_link_and_read_only_subscriptions_only() {
    // 重连不重放写命令：把上次写过的值再写一遍会覆盖别人后来的改动。
    let dev = fixture([Ok(0u8), Ok(0u8)]);
    let mut session = dev.session();
    session.connect(0).await.expect("建链成功");
    session
        .write_raw(Address::new(0x1000), &[0xDE, 0xAD])
        .await
        .expect("写入成功");
    let list = daq_list(1, 1, 0x1000, 2);
    let layout = session
        .configure_daq(std::slice::from_ref(&list))
        .await
        .expect("配置 DAQ 成功");

    let (info, reconfigured) = session.reconnect(0).await.expect("重连成功");
    assert_eq!(info.max_cto, 8, "会话参数来自新的建链");
    assert_eq!(reconfigured.as_ref(), Some(&layout), "只读订阅按原列表重建");
    assert_eq!(
        dev.called(),
        vec![
            "connect",
            "write",
            "configure_daq",
            "disconnect",
            "connect",
            "configure_daq"
        ],
        "重连路径上没有第二个 write：只重建连接与只读订阅"
    );

    // 没有活动 DAQ 时只重建连接，不凭空配一份列表。
    let bare = fixture([]);
    let mut session = bare.session();
    session.connect(0).await.expect("建链成功");
    let (_, layout) = session.reconnect(0).await.expect("重连成功");
    assert!(layout.is_none());
    assert_eq!(
        bare.called(),
        vec!["connect", "disconnect", "connect"],
        "没有 DAQ 就不发 DAQ 命令"
    );
}

#[tokio::test]
async fn an_invalid_daq_list_is_rejected_before_anything_is_sent() {
    // 非法列表：本地校验先挡，协议对象一个配置调用都不进。
    let fixture = fixture([Ok(0u8)]);
    let mut session = fixture.session();
    session.connect(0).await.expect("建链成功");
    let old_list = daq_list(1, 2, 0x1000, 2);
    let old_layout = session
        .configure_daq(std::slice::from_ref(&old_list))
        .await
        .expect("初始配置成功");
    let capture = session.start_capture(old_layout.clone()).expect("起泵");
    let session = tokio::sync::Mutex::new(session);

    let mut gate = Exclusive::acquire(&session, Some(&capture))
        .await
        .expect("泵应确认独占");
    let mut invalid = daq_list(3, 1, 0x1000, 2);
    invalid.prescaler = 0;
    let fault = gate
        .reconfigure_daq(&[invalid])
        .await
        .expect_err("零预分频必须被拒");
    assert!(fault.message().contains("prescaler"), "{fault}");
    assert_eq!(
        gate.active_daq(),
        Some(&old_layout),
        "校验失败不能动旧配置或旧流"
    );
    assert_eq!(
        fixture.called(),
        vec!["connect", "configure_daq", "validate_daq"],
        "校验失败只走本地校验，不再下发一次配置"
    );
}

#[tokio::test]
async fn write_span_raw_rejects_before_calling_an_injected_device() {
    let f = fixture([Ok(0)]);
    let mut s = f.session();
    s.connect(0).await.expect("连接");
    let before = f.called();
    for (address, size) in [(0x1000, 0), (0x1000, 65536), (u32::MAX, 2)] {
        let result = s.write_raw(Address::new(address), &vec![7; size]).await;
        assert_eq!(f.called(), before);
        assert_eq!(
            result.expect_err("写入范围").code(),
            FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::WRITE)
        );
    }
    s.write_raw(Address::new(0x1000), &[0x5a])
        .await
        .expect("有效写");
    assert_eq!(
        s.read(Address::new(0x1000), ByteLen::ONE)
            .await
            .expect("回读"),
        [0x5a]
    );
}

#[tokio::test]
async fn dispatch_native_driver_stays_lazy_until_observed_and_verifies_once() {
    use openape_cal_core::{ElemType, SourceMode, Symbol, Variable};
    use openape_session::WriteContext;
    let f = fixture([Ok(0)]);
    let mut s = f.session();
    s.connect(0).await.expect("连接");
    let dir = std::env::temp_dir().join(format!(
        "openape-native-dispatch-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir(&dir).expect("独立目录");
    let context = WriteContext::open(&dir, "native", SourceMode::WithA2l).expect("上下文");
    let target = Variable::new(
        Symbol::new("gain").expect("标量"),
        Address::new(0x1000),
        ElemType::U8,
    );
    let start = f.called().len();
    let mut observed = false;
    let written = s
        .write_one_observed(&target, &[9], &context, || {
            assert_eq!(&f.called()[start..], ["read"]);
            observed = true;
        })
        .await
        .expect("注入式设备");
    assert!(observed);
    assert_eq!(&f.called()[start..], ["read", "write", "read"]);
    assert_eq!(written.before, [0]);
    assert_eq!(written.after, [9]);
    assert_eq!(context.audit().records().expect("审计").len(), 1);
    drop(context);
    std::fs::remove_dir_all(dir).expect("清理");
}
