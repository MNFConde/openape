//! 验收（M9-01）：原始 CAN 帧、XCP DTO 与已解析信号进同一个标准模型。
//!
//! 用一条假总线把三类数据一起喂进采集泵，核事件的身份、相对时间、载荷形状与
//! 顺序。命令响应（含种子与密钥）不在这条观测面上广播。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use openape_bus::{Bus, BusCapabilities, BusError, CanFrame, CanId};
use openape_cal_core::ByteLen;
use openape_cal_core::adapter::{EventData, FrameFormat, SourceId};
use openape_format_dbc::load_str;
use openape_session::{
    CaptureConfig, DaqCapture, EventRecord, EventSequencer, Session, SessionConfig,
    fresh_instance_id,
};
use openape_xcp::DaqLayout;

/// 按顺序吐出预先塞进去的帧，吐完就按契约等满超时。
struct ScriptedBus {
    frames: std::sync::Mutex<std::collections::VecDeque<CanFrame>>,
}

impl ScriptedBus {
    fn new(frames: Vec<CanFrame>) -> Arc<Self> {
        Arc::new(Self {
            frames: std::sync::Mutex::new(frames.into()),
        })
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
            None => {
                tokio::time::sleep(timeout).await;
                Err(BusError::Timeout {
                    waited_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                })
            }
        }
    }
}

fn frame(id: u16, data: &[u8]) -> CanFrame {
    CanFrame {
        id: CanId::standard(id).expect("合法标准帧"),
        data: data.to_vec(),
        timestamp: None,
    }
}

fn dto_frame(pid: u8, payload: &[u8]) -> CanFrame {
    let mut data = vec![pid];
    data.extend_from_slice(payload);
    frame(0x601, &data)
}

fn layout(pid: u8, len: u16) -> DaqLayout {
    let mut layout = DaqLayout::default();
    layout.insert_odt(pid, &[ByteLen::new(len).expect("非零")]);
    layout
}

fn binding() -> Arc<openape_session::DbcBinding> {
    let text = include_str!("../../../fixtures/dbc/typical.dbc");
    let database = load_str(text).expect("夹具必须能解析");
    Arc::new(
        openape_session::DbcBinding::select(
            &database,
            &[openape_session::SignalSelector::new(
                "EngineData",
                "EngineSpeed",
            )],
        )
        .expect("信号在"),
    )
}

/// 同 [`collect`]，另换 DTO 档案。
async fn collect_with_dto(
    frames: Vec<CanFrame>,
    layout: DaqLayout,
    dto: &'static openape_xcp_proto::dto_profile::DtoProfile,
) -> (Vec<EventRecord>, DaqCapture) {
    collect_config(frames, layout, CaptureConfig::default().with_dto(dto)).await
}

/// 跑一遍泵，把事件收到没有新事件为止。返回事件与泵句柄（泵活到测试结束）。
async fn collect(
    frames: Vec<CanFrame>,
    layout: DaqLayout,
    with_dbc: bool,
) -> (Vec<EventRecord>, DaqCapture) {
    let mut config = CaptureConfig::default();
    if with_dbc {
        config.dbc = Some(binding());
    }
    collect_config(frames, layout, config).await
}

async fn collect_config(
    frames: Vec<CanFrame>,
    layout: DaqLayout,
    config: CaptureConfig,
) -> (Vec<EventRecord>, DaqCapture) {
    let bus: Arc<dyn Bus> = ScriptedBus::new(frames);
    let session = Session::open_with_bus(SessionConfig::new("mock0"), bus).expect("打不开会话");
    let sequencer = EventSequencer::new(fresh_instance_id(), SourceId::legacy_default());
    sequencer.connect().expect("建链");
    let capture = session
        .start_capture_events(layout, config, sequencer)
        .expect("起泵");
    let stream = capture.events().expect("给了身份发放器就有事件流");
    assert_eq!(
        stream.metadata().source().as_str(),
        "default",
        "旧单源是固定投影"
    );
    let mut reader = stream.subscribe();
    let mut records = Vec::new();
    while let Ok(Some(record)) =
        tokio::time::timeout(Duration::from_millis(200), reader.recv()).await
    {
        records.push(record);
    }
    (records, capture)
}

fn events(records: &[EventRecord]) -> Vec<openape_cal_core::adapter::AdapterEvent> {
    records
        .iter()
        .map(|record| record.event().clone())
        .collect()
}

#[tokio::test]
async fn raw_frames_dtos_and_signals_land_in_one_model() {
    let raw = frame(0x100, &[0x10, 0x27, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    let dto = dto_frame(0, &[0xAA, 0xBB]);
    let (records, _capture) = collect(vec![raw, dto], layout(0, 2), true).await;
    let events = events(&records);

    let kinds: Vec<&str> = events.iter().map(|event| event.data().label()).collect();
    assert_eq!(
        kinds,
        vec!["raw_can", "signal", "raw_can", "xcp_dto"],
        "原始帧 ×2、已解析信号、DTO 都在同一条流上"
    );

    let seqs: Vec<u64> = events
        .iter()
        .map(|event| event.identity().seq().get())
        .collect();
    assert_eq!(seqs, vec![0, 1, 2, 3], "序号从 0 起，扇出前分配");

    let epochs: Vec<u64> = events
        .iter()
        .map(|event| event.identity().epoch().get())
        .collect();
    assert!(epochs.iter().all(|epoch| *epoch == 1), "同一次建链一个代次");
    assert!(
        events
            .iter()
            .all(|event| event.identity().instance() == events[0].identity().instance()),
        "同一实例标识"
    );
    assert!(
        events
            .windows(2)
            .all(|pair| pair[0].timestamp_us() <= pair[1].timestamp_us()),
        "相对时间单调不减"
    );

    match events[0].data() {
        EventData::RawCan(raw) => {
            assert_eq!(raw.id(), 0x100);
            assert!(!raw.extended(), "标准帧");
            assert_eq!(raw.data(), &[0x10, 0x27, 0, 0, 0, 0, 0, 0], "字节照实带");
            assert_eq!(
                raw.format(),
                FrameFormat::Unknown,
                "8 字节以内没有 FD 证据，不猜"
            );
        }
        other => panic!("第一条应是原始帧，实际 {}", other.label()),
    }
    match events[1].data() {
        EventData::Signal(value) => {
            assert_eq!(value.measurement().as_str(), "can:00000100:EngineSpeed");
            assert_eq!(value.raw(), Some(0x2710), "原值照样留着");
            assert!((value.physical() - 2500.0).abs() < 1e-9);
            assert_eq!(value.unit(), "rpm");
        }
        other => panic!("第二条应是信号，实际 {}", other.label()),
    }
    match events[3].data() {
        EventData::XcpDto(dto) => {
            assert_eq!(dto.pid(), 0);
            assert_eq!(dto.payload(), &[0xAA, 0xBB]);
        }
        other => panic!("第四条应是 DTO，实际 {}", other.label()),
    }
    assert!(
        records[3].layout().is_some(),
        "DTO 记录绑着采样那一刻的布局"
    );
    assert!(records[0].layout().is_none(), "原始帧没有 DAQ 布局");
}

#[tokio::test]
async fn an_over_long_frame_is_fd_and_a_short_one_stays_unknown() {
    let long = frame(0x301, &[0u8; 12]);
    let short = frame(0x302, &[0u8; 8]);
    let extended = CanFrame {
        id: CanId::extended(0x18DA_F110).expect("合法扩展帧"),
        data: vec![0xAA],
        timestamp: None,
    };
    let (records, _capture) = collect(vec![long, short, extended], layout(0, 1), false).await;
    let frames: Vec<(u32, bool, FrameFormat)> = records
        .iter()
        .filter_map(|record| match record.event().data() {
            EventData::RawCan(raw) => Some((raw.id(), raw.extended(), raw.format())),
            _ => None,
        })
        .collect();
    assert_eq!(
        frames,
        vec![
            (0x301, false, FrameFormat::Fd),
            (0x302, false, FrameFormat::Unknown),
            // 标识符类型照实记：扩展帧不能与同号标准帧混成一条。
            (0x18DA_F110, true, FrameFormat::Unknown),
        ],
        "只有字节数超过经典 CAN 上限才算有据可依的 FD；标准与扩展标识各自保留"
    );
}

#[tokio::test]
async fn a_response_frame_that_does_not_split_is_a_gap_not_broadcast_bytes() {
    // 响应标识符上剥不成 DTO 的帧可能是命令响应（含种子与密钥）：观测面只看
    // 得到一条缺口，看不到它的字节。
    let garbage = frame(0x601, &[]);
    let (records, _capture) = collect(vec![garbage], layout(0, 2), false).await;
    assert_eq!(records.len(), 1, "只许有一条缺口事件");
    assert!(records[0].layout().is_none());
    match records[0].event().data() {
        EventData::Gap(gap) => {
            assert_eq!(gap.reason().label(), "rejected_input");
            assert_eq!(gap.skipped(), 1);
        }
        other => panic!("只该有缺口，实际 {}", other.label()),
    }
}

#[tokio::test]
async fn a_slave_timestamp_is_attached_with_its_source_and_never_replaces_the_axis() {
    // XCPlite 私有头带从站时间戳（D-27）：只提取不解释，附来源与单位挂在事件
    // 上，主时间轴仍是采集起点相对的单调微秒。
    let frame = frame(
        0x601,
        &[
            0x00, 0xAA, 0x00, 0x00, 0x03, 0x02, 0x01, 0x00, 0x11, 0x22, 0x33, 0x44,
        ],
    );
    let mut layout = DaqLayout::default();
    layout.insert_odt(0, &[ByteLen::new(4).expect("非零")]);
    layout.insert_list(0, 0);
    let (records, _capture) = collect_with_dto(
        vec![frame],
        layout,
        &openape_xcp_proto::dto_profile::XCPLITE,
    )
    .await;
    let dto = records
        .iter()
        .find(|record| matches!(record.event().data(), EventData::XcpDto(_)))
        .expect("有一条 DTO 事件");
    let event = dto.event();
    match event.data() {
        EventData::XcpDto(payload) => {
            assert_eq!(payload.pid(), 0, "相对号还原成绝对号");
            assert_eq!(payload.payload(), &[0x11, 0x22, 0x33, 0x44]);
        }
        other => panic!("应是 DTO，实际 {}", other.label()),
    }
    let device = event.time().device().expect("从站时间戳要附上");
    assert_eq!(device.source(), "dto-profile:xcplite", "来源点名到档案");
    assert_eq!(device.unit(), "raw", "只提取不解释：不假设是微秒");
    assert_eq!(device.value(), 0x0001_0203);
    assert!(
        event.timestamp_us() < 5_000_000,
        "主时间轴仍是相对采集起点的微秒，不是从站计数：{}",
        event.timestamp_us()
    );
}

#[tokio::test]
async fn a_live_bus_labels_the_time_origin_as_the_capture_start() {
    let (records, _capture) = collect(vec![frame(0x300, &[0u8; 8])], layout(0, 1), false).await;
    let event = records[0].event();
    assert_eq!(
        event.time().origin().label(),
        "capture_start",
        "没有固定原点的实时总线按采集起点算"
    );
    assert!(
        event.time().device().is_none(),
        "没有设备原始时间时不编造一个"
    );
    assert!(
        event.timestamp_us() < 5_000_000,
        "相对采集起点的微秒，不是 Unix 墙钟：{}",
        event.timestamp_us()
    );
}
