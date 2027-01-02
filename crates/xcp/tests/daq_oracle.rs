//! M9-06.02 独立 DAQ 协议边界判定（oracle）。
//!
//! 输入与期望均按协议手算，不从被测解码器反推；优先只走公开 API。
//! 覆盖空包、短一字节、上限/越界、错误头、未知 PID、多 ODT、私有头以及
//! 有符号与端序。协议允许的保留/对齐/尾部填充不要求生产端拒绝。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use openape_bus::{Bus, BusCapabilities, BusError, CanFrame, CanId, FrameKinds};
use openape_cal_core::{Address, ByteLen, ByteOrder, ElemType, value};
use openape_xcp::{CanXcpMaster, DaqLayout, DaqListSpec, DaqSignal, XcpConfig, XcpConnection};
use openape_xcp_proto::dto_profile::{
    self, DtoProfile, Field, PidKind, ProfileError, STANDARD, XCPLITE,
};
use openape_xcp_proto::{DaqFrame, OdtIds, PID_DAQ_MAX};

fn byte_len(raw: u16) -> ByteLen {
    ByteLen::new(raw).expect("测试长度非零")
}

fn signal(address: u32, len: u16) -> DaqSignal {
    DaqSignal {
        address: Address::new(address),
        len: byte_len(len),
    }
}

fn owned_slices(parts: Vec<&[u8]>) -> Vec<Vec<u8>> {
    parts.into_iter().map(|part| part.to_vec()).collect()
}

#[derive(Debug)]
struct SingleResponseBus {
    response: Mutex<Option<Vec<u8>>>,
    capabilities: BusCapabilities,
}

impl SingleResponseBus {
    fn connect_response(max_dto: u16, can_fd: bool) -> Self {
        let max_cto: u8 = if can_fd { 64 } else { 8 };
        let [max_dto_lo, max_dto_hi] = max_dto.to_le_bytes();
        let response = vec![
            0xFF, 0x04, 0x00, max_cto, max_dto_lo, max_dto_hi, 0x01, 0x01,
        ];
        let capabilities = if can_fd {
            BusCapabilities {
                backends: FrameKinds::BOTH,
                hardware_timestamp: false,
                cro_padding: true,
            }
        } else {
            BusCapabilities::CLASSIC_SOFT_TIMESTAMP
        };
        Self {
            response: Mutex::new(Some(response)),
            capabilities,
        }
    }
}

#[async_trait]
impl Bus for SingleResponseBus {
    fn backend(&self) -> &'static str {
        "oracle"
    }

    fn channel(&self) -> &str {
        "oracle0"
    }

    fn capabilities(&self) -> BusCapabilities {
        self.capabilities
    }

    async fn send(&self, _frame: CanFrame) -> Result<(), BusError> {
        Ok(())
    }

    async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
        let response = self.response.lock().expect("锁未中毒").take();
        match response {
            Some(data) => {
                Ok(CanFrame::new(CanId::Standard(0x601), data).expect("CONNECT 响应是一帧"))
            }
            None => Err(BusError::Timeout {
                waited_ms: timeout.as_millis() as u64,
            }),
        }
    }
}

async fn connected_master(max_dto: u16, can_fd: bool) -> CanXcpMaster {
    let bus = Arc::new(SingleResponseBus::connect_response(max_dto, can_fd));
    let mut config = XcpConfig::new(CanId::Standard(0x600), CanId::Standard(0x601));
    config.timeout = Duration::from_millis(5);
    config.retries = 0;
    let mut master = CanXcpMaster::new(bus, config);
    master.connect(0).await.expect("假从站应完成 CONNECT");
    master
}

#[test]
fn empty_packet_is_not_a_daq_frame_and_layout_never_zero_pads() {
    let empty_can =
        CanFrame::new(CanId::Standard(0x601), Vec::<u8>::new()).expect("零长度 CAN 帧合法");
    assert!(empty_can.is_empty());
    assert!(DaqFrame::parse(&empty_can.data).is_none(), "空帧没有 PID");
    assert!(DaqFrame::parse(&[]).is_none());

    assert_eq!(
        dto_profile::split(&STANDARD, &[]),
        Err(ProfileError::TooShort {
            name: "standard",
            need: 1,
            len: 0,
        })
    );
    assert_eq!(
        dto_profile::split(&XCPLITE, &[]),
        Err(ProfileError::TooShort {
            name: "xcplite",
            need: 8,
            len: 0,
        })
    );

    let mut layout = DaqLayout::default();
    layout.insert_odt(4, &[ByteLen::TWO]);
    assert!(layout.decode(4, &[]).is_none(), "空载荷不得补零");
}

#[test]
fn short_by_one_is_refused_while_exact_payload_succeeds() {
    let mut layout = DaqLayout::default();
    layout.insert_odt(4, &[ByteLen::FOUR, byte_len(3)]);

    let short_frame = [0x04, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
    let parsed = DaqFrame::parse(&short_frame).expect("0x04 是 DTO PID");
    assert_eq!(parsed.odt, 4);
    assert_eq!(parsed.payload.len(), 6, "经典满帧 8 字节少一字节");
    assert!(
        layout.decode(parsed.odt, parsed.payload).is_none(),
        "4+3 字节布局收到 6 字节时必须整帧拒绝，不能部分切出"
    );

    let exact_frame = [0x04, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77];
    let parsed = DaqFrame::parse(&exact_frame).expect("8 字节满帧仍是 DTO");
    assert_eq!(parsed.payload.len(), 7);
    let parts = owned_slices(
        layout
            .decode(parsed.odt, parsed.payload)
            .expect("恰好 7 字节应全部切出"),
    );
    let expected: Vec<Vec<u8>> = vec![vec![0x11, 0x22, 0x33, 0x44], vec![0x55, 0x66, 0x77]];
    assert_eq!(parts, expected);

    let header_only_frame = [0x04];
    let header_only =
        dto_profile::split(&STANDARD, &header_only_frame).expect("标准 DTO 最小 1 字节");
    assert_eq!(header_only.pid, 4);
    assert!(
        header_only.payload.is_empty(),
        "只有 PID 时载荷为空，不补零"
    );
}

#[test]
fn malformed_profiles_are_rejected_with_independent_error_codes() {
    let missing_pid = DtoProfile {
        name: "missing-pid",
        pid: PidKind::Absolute,
        header: &[Field::DaqList, Field::Payload],
    };
    assert_eq!(
        dto_profile::split(&missing_pid, &[0, 0, 0x11]),
        Err(ProfileError::MissingPid {
            name: "missing-pid",
        })
    );

    let missing_payload = DtoProfile {
        name: "missing-payload",
        pid: PidKind::Absolute,
        header: &[Field::Pid],
    };
    assert_eq!(
        dto_profile::split(&missing_payload, &[0x01]),
        Err(ProfileError::MissingPayload {
            name: "missing-payload",
        })
    );

    let pid_after_payload = DtoProfile {
        name: "pid-after-payload",
        pid: PidKind::Absolute,
        header: &[Field::Payload, Field::Pid],
    };
    assert_eq!(
        dto_profile::split(&pid_after_payload, &[0x01, 0x02]),
        Err(ProfileError::MissingPid {
            name: "pid-after-payload",
        })
    );

    let zero_timestamp = DtoProfile {
        name: "zero-timestamp",
        pid: PidKind::Absolute,
        header: &[Field::Pid, Field::Timestamp(0), Field::Payload],
    };
    assert_eq!(
        dto_profile::split(&zero_timestamp, &[0x01]),
        Err(ProfileError::TimestampWidth {
            name: "zero-timestamp",
            width: 0,
        }),
        "时间戳宽度 0 不合法"
    );

    let wide_timestamp = DtoProfile {
        name: "wide-timestamp",
        pid: PidKind::Absolute,
        header: &[Field::Pid, Field::Timestamp(5), Field::Payload],
    };
    assert_eq!(
        dto_profile::split(&wide_timestamp, &[0; 6]),
        Err(ProfileError::TimestampWidth {
            name: "wide-timestamp",
            width: 5,
        }),
        "时间戳宽度超过 u32 不合法"
    );
}

#[test]
fn pid_ceiling_is_inclusive_and_control_pids_are_not_dto_headers() {
    assert_eq!(PID_DAQ_MAX, 0xFB);
    for pid in [0x00, 0x7F, 0xFA, 0xFB] {
        let frame = [pid, 0x5A];
        let parsed = DaqFrame::parse(&frame).expect("0x00..=0xFB 均为 DTO");
        assert_eq!(parsed.odt, pid);
        assert_eq!(parsed.payload, &[0x5A]);
    }
    let last_frame = [0xFB];
    let last = DaqFrame::parse(&last_frame).expect("仅 PID 的 0xFB 仍是 DTO");
    assert_eq!(last.odt, 0xFB);
    assert!(last.payload.is_empty());

    for pid in [0xFC, 0xFD, 0xFE, 0xFF] {
        assert!(
            DaqFrame::parse(&[pid, 0x5A]).is_none(),
            "{pid:#04x} 是命令/响应/事件区间，不是 DTO"
        );
    }
}

#[test]
fn unknown_pid_or_list_is_not_guessed() {
    let mut layout = DaqLayout::default();
    layout.insert_odt(3, &[ByteLen::TWO]);
    layout.insert_odt(4, &[ByteLen::ONE]);
    layout.insert_list(0, 4);
    layout.insert_list(1, 0xFA);

    assert!(layout.decode(2, &[0x11, 0x22]).is_none());
    assert!(layout.decode(0xFC, &[0x11, 0x22]).is_none());
    assert_eq!(layout.signal_count(2), None);
    assert_eq!(layout.address(2, 0), None);
    assert_eq!(layout.absolute_pid(9, 0), None, "未登记的 list 不猜");
    assert_eq!(layout.absolute_pid(0, 0), Some(4));
    assert_eq!(layout.absolute_pid(0, 0xF8), None, "4+0xF8=0xFC 越界");
    assert_eq!(layout.absolute_pid(1, 0), Some(0xFA));
    assert_eq!(layout.absolute_pid(1, 1), Some(0xFB));
    assert_eq!(layout.absolute_pid(1, 2), None, "0xFC 起保留给命令");
}

#[test]
fn xcp_lite_header_boundaries_keep_skip_and_trailing_bytes_permissive() {
    let short_header = [0x01, 0xAA, 0x00, 0x00, 0x03, 0x02, 0x01];
    assert_eq!(
        dto_profile::split(&XCPLITE, &short_header),
        Err(ProfileError::TooShort {
            name: "xcplite",
            need: 8,
            len: 7,
        })
    );

    let header_only = [0x05, 0x55, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00];
    let decoded = dto_profile::split(&XCPLITE, &header_only)
        .expect("8 字节头完整即可；Skip 字段只跳过保留/对齐字节");
    assert_eq!(decoded.pid, 0x05);
    assert_eq!(decoded.daq_list, Some(1));
    assert_eq!(decoded.timestamp, Some(0));
    assert!(decoded.payload.is_empty());

    let padded = [
        0x01, 0x55, 0x34, 0x12, 0x78, 0x56, 0x34, 0x12, 0xAB, 0xCD, 0x00,
    ];
    let decoded =
        dto_profile::split(&XCPLITE, &padded).expect("头之后的字节都是载荷，允许尾部填充");
    assert_eq!(decoded.pid, 0x01);
    assert_eq!(decoded.daq_list, Some(0x1234));
    assert_eq!(decoded.timestamp, Some(0x1234_5678));
    assert_eq!(decoded.payload, &[0xAB, 0xCD, 0x00]);
}

#[test]
fn multi_odt_layout_slices_each_pid_without_crossing() {
    let mut ids = OdtIds::new();
    assert_eq!(ids.allocate(2), Some(0));
    assert_eq!(ids.allocate(2), Some(2));
    assert_eq!(ids.next_pid(), 4);

    let mut layout = DaqLayout::default();
    let first = [signal(0x1000, 4), signal(0x1004, 3)];
    let second = [
        signal(0x2000, 2),
        signal(0x2002, 2),
        signal(0x2004, 2),
        signal(0x2006, 1),
    ];
    layout.insert(0, &first);
    layout.insert(1, &second);
    layout.insert_list(0, 0);
    layout.insert(2, &[signal(0x3000, 2)]);
    layout.insert(3, &[signal(0x3002, 2)]);
    layout.insert_list(1, 2);

    assert_eq!(layout.len(), 4);
    assert!(!layout.is_empty());
    assert_eq!(layout.signal_count(0), Some(2));
    assert_eq!(layout.signal_count(1), Some(4));
    assert_eq!(layout.address(0, 0), Some(Address::new(0x1000)));
    assert_eq!(layout.address(0, 1), Some(Address::new(0x1004)));
    assert_eq!(layout.address(0, 2), None);
    let summary: Vec<(u8, Vec<u16>)> = layout.odts().collect();
    let expected_summary: Vec<(u8, Vec<u16>)> = vec![
        (0, vec![4, 3]),
        (1, vec![2, 2, 2, 1]),
        (2, vec![2]),
        (3, vec![2]),
    ];
    assert_eq!(summary, expected_summary);

    let frame0 = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77];
    let dto0 = DaqFrame::parse(&frame0).expect("ODT 0 是合法 DTO");
    assert_eq!(dto0.odt, 0);
    let expected0: Vec<Vec<u8>> = vec![vec![0x11, 0x22, 0x33, 0x44], vec![0x55, 0x66, 0x77]];
    assert_eq!(
        owned_slices(layout.decode(dto0.odt, dto0.payload).expect("ODT 0 载荷足")),
        expected0
    );

    let frame1 = [0x01, 0xFE, 0xFF, 0xFF, 0xFE, 0x34, 0x12, 0x80];
    let dto1 = DaqFrame::parse(&frame1).expect("ODT 1 是合法 DTO");
    assert_eq!(dto1.odt, 1);
    let expected1: Vec<Vec<u8>> = vec![
        vec![0xFE, 0xFF],
        vec![0xFF, 0xFE],
        vec![0x34, 0x12],
        vec![0x80],
    ];
    assert_eq!(
        owned_slices(layout.decode(dto1.odt, dto1.payload).expect("ODT 1 载荷足")),
        expected1
    );

    let frame2 = [0x02, 0xAA, 0xBB, 0x00, 0x00, 0x00, 0x00, 0x00];
    let dto2 = DaqFrame::parse(&frame2).expect("ODT 2 是合法 DTO");
    assert_eq!(dto2.odt, 2);
    let expected2: Vec<Vec<u8>> = vec![vec![0xAA, 0xBB]];
    assert_eq!(
        owned_slices(layout.decode(dto2.odt, dto2.payload).expect("尾部补零合法")),
        expected2
    );

    let frame3 = [0x03, 0xCC, 0xDD];
    let dto3 = DaqFrame::parse(&frame3).expect("ODT 3 是合法 DTO");
    assert_eq!(dto3.odt, 3);
    let expected3: Vec<Vec<u8>> = vec![vec![0xCC, 0xDD]];
    assert_eq!(
        owned_slices(layout.decode(dto3.odt, dto3.payload).expect("ODT 3 载荷足")),
        expected3
    );

    assert_eq!(layout.absolute_pid(0, 0), Some(0));
    assert_eq!(layout.absolute_pid(0, 1), Some(1));
    assert_eq!(layout.absolute_pid(1, 0), Some(2));
    assert_eq!(layout.absolute_pid(1, 1), Some(3));
}

#[test]
fn odt_id_allocator_stops_at_fb_without_wrapping() {
    let mut ids = OdtIds::new();
    assert_eq!(ids.allocate(251), Some(0));
    assert_eq!(ids.next_pid(), 251);
    assert_eq!(ids.allocate(1), Some(0xFB));
    assert_eq!(ids.next_pid(), 252);
    assert_eq!(ids.allocate(1), None);
    assert_eq!(ids.next_pid(), 252, "超界失败不得回绕或推进计数器");

    let mut too_many = OdtIds::new();
    assert_eq!(too_many.allocate(253), None, "252 个 ODT 已是协议上限");
    assert_eq!(too_many.next_pid(), 0, "一次性超限也不得留下半分配状态");
}

#[test]
fn relative_pid_boundary_resolves_through_private_header() {
    let mut layout = DaqLayout::default();
    layout.insert_odt(0xFA, &[ByteLen::TWO]);
    layout.insert_odt(0xFB, &[ByteLen::ONE]);
    layout.insert_list(0, 0xFA);
    layout.insert_list(1, 0xFB);

    assert_eq!(layout.absolute_pid(0, 0), Some(0xFA));
    assert_eq!(layout.absolute_pid(0, 1), Some(0xFB));
    assert_eq!(layout.absolute_pid(0, 2), None);
    assert_eq!(layout.absolute_pid(1, 0), Some(0xFB));
    assert_eq!(layout.absolute_pid(1, 1), None);

    let frame = [0x01, 0x55, 0x00, 0x00, 0x03, 0x02, 0x01, 0x00, 0x7E, 0x00];
    let decoded = dto_profile::split(&XCPLITE, &frame).expect("私有头完整");
    assert_eq!(decoded.pid, 0x01);
    assert_eq!(decoded.daq_list, Some(0));
    assert_eq!(decoded.timestamp, Some(0x0001_0203));
    assert_eq!(
        layout.absolute_pid(0, decoded.pid),
        Some(0xFB),
        "相对 1 + list 0 首号 0xFA = 0xFB"
    );
    let expected: Vec<Vec<u8>> = vec![vec![0x7E]];
    assert_eq!(
        owned_slices(
            layout
                .decode(0xFB, decoded.payload)
                .expect("0xFB 已登记 1 字节"),
        ),
        expected
    );
    assert!(
        layout.decode(0xFA, &[0x7E]).is_none(),
        "0xFA 登记的是 2 字节，不得把相邻 ODT 当成同一个"
    );
}

#[test]
fn signed_and_endian_vectors_are_checked_against_hand_calculated_values() {
    let mut layout = DaqLayout::default();
    layout.insert_odt(
        0xFB,
        &[ByteLen::TWO, ByteLen::TWO, ByteLen::TWO, ByteLen::ONE],
    );

    let frame = [0xFB, 0xFE, 0xFF, 0xFF, 0xFE, 0x34, 0x12, 0x80];
    let payload = &frame[1..];
    let dto = DaqFrame::parse(&frame).expect("0xFB 是最后一个 DTO PID");
    assert_eq!(dto.payload, payload);
    assert_eq!(dto.payload.len(), 7);

    let parts = owned_slices(layout.decode(0xFB, payload).expect("2+2+2+1 字节"));
    let expected: Vec<Vec<u8>> = vec![
        vec![0xFE, 0xFF],
        vec![0xFF, 0xFE],
        vec![0x34, 0x12],
        vec![0x80],
    ];
    assert_eq!(parts, expected);

    assert_eq!(
        value::decode(&parts[0], ElemType::I16, ByteOrder::Little),
        Some(-2.0),
        "16 位有符号小端 FE FF = -2"
    );
    assert_eq!(
        value::decode(&parts[1], ElemType::I16, ByteOrder::Big),
        Some(-2.0),
        "16 位有符号大端 FF FE = -2"
    );
    assert_eq!(
        value::decode(&parts[2], ElemType::U16, ByteOrder::Little),
        Some(4660.0),
        "16 位无符号小端 34 12 = 0x1234"
    );
    assert_eq!(
        value::decode(&parts[2], ElemType::U16, ByteOrder::Big),
        Some(13_330.0),
        "同一对字节按大端是 0x3412 = 13330"
    );
    assert_eq!(
        value::decode(&parts[3], ElemType::I8, ByteOrder::Little),
        Some(-128.0),
        "0x80 按有符号 8 位是 -128"
    );
    assert_eq!(
        value::decode(&parts[3], ElemType::U8, ByteOrder::Little),
        Some(128.0),
        "0x80 按无符号 8 位是 128"
    );

    assert_ne!(
        value::decode(&parts[2], ElemType::U16, ByteOrder::Big),
        Some(4660.0),
        "端序改错必须被 {:02X?} 的向量识别",
        parts[2]
    );
    assert_ne!(
        value::decode(&parts[0], ElemType::U16, ByteOrder::Little),
        Some(-2.0),
        "漏掉符号扩展必须被 {:02X?} 的向量识别",
        parts[0]
    );
    assert_ne!(
        value::decode(&payload[1..3], ElemType::I16, ByteOrder::Little),
        Some(-2.0),
        "偏移错一字节会读到 {:02X?}（小端 -1）而不是首段的 -2",
        &payload[1..3]
    );
}

#[test]
fn protocol_allowed_padding_and_one_extra_byte_are_not_rejected() {
    let mut layout = DaqLayout::default();
    layout.insert_odt(2, &[ByteLen::TWO]);

    let expected: Vec<Vec<u8>> = vec![vec![0x34, 0x12]];
    assert_eq!(
        owned_slices(layout.decode(2, &[0x34, 0x12]).expect("恰好 2 字节")),
        expected
    );
    assert_eq!(
        owned_slices(
            layout
                .decode(2, &[0x34, 0x12, 0xEE])
                .expect("多 1 字节按填充忽略"),
        ),
        expected
    );
    assert_eq!(
        owned_slices(
            layout
                .decode(2, &[0x34, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00])
                .expect("经典满帧补零合法"),
        ),
        expected
    );

    let frame = [0x02, 0x34, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00];
    let dto = DaqFrame::parse(&frame).expect("带填充的 DTO");
    assert_eq!(dto.payload, &[0x34, 0x12, 0, 0, 0, 0, 0]);
    let split = dto_profile::split(&STANDARD, &frame).expect("标准头完整，填充归载荷");
    assert_eq!(split.pid, 0x02);
    assert_eq!(split.payload, &[0x34, 0x12, 0, 0, 0, 0, 0]);
    assert_eq!(
        owned_slices(
            layout
                .decode(split.pid, split.payload)
                .expect("按布局只切 2 字节")
        ),
        expected
    );
}

#[test]
fn can_fd_payload_ceiling_is_pid_plus_63_bytes() {
    let payload: Vec<u8> = (0u8..63).collect();
    let mut frame = vec![0xFB];
    frame.extend_from_slice(&payload);
    assert_eq!(frame.len(), 64);

    let dto = DaqFrame::parse(&frame).expect("64 字节满帧仍是 DTO");
    assert_eq!(dto.odt, 0xFB);
    assert_eq!(dto.payload.len(), 63);
    let split = dto_profile::split(&STANDARD, &frame).expect("标准 DTO 头完整");
    assert_eq!(split.pid, 0xFB);
    assert_eq!(split.payload, payload.as_slice());

    let mut layout = DaqLayout::default();
    layout.insert_odt(0xFB, &[byte_len(63)]);
    let expected: Vec<Vec<u8>> = vec![payload];
    assert_eq!(
        owned_slices(
            layout
                .decode(0xFB, dto.payload)
                .expect("63 字节恰好是载荷上限")
        ),
        expected
    );
}

#[tokio::test]
async fn configured_payload_limits_accept_exact_and_refuse_one_over() {
    let classic = connected_master(8, false).await;
    classic
        .validate_daq(&[DaqListSpec::new(1, 1, vec![signal(0x1000, 7)]).expect("合法 list")])
        .expect("经典 DTO 载荷 7 字节是上限");
    let fault = classic
        .validate_daq(&[DaqListSpec::new(1, 1, vec![signal(0x1000, 8)]).expect("合法 list")])
        .expect_err("8 字节超过经典 DTO 载荷上限");
    assert!(fault.message().contains("超过单个 ODT"), "{fault}");

    let fd = connected_master(64, true).await;
    fd.validate_daq(&[DaqListSpec::new(1, 1, vec![signal(0x1000, 63)]).expect("合法 list")])
        .expect("CAN-FD DTO 载荷 63 字节是上限");
    let fault = fd
        .validate_daq(&[DaqListSpec::new(1, 1, vec![signal(0x1000, 64)]).expect("合法 list")])
        .expect_err("64 字节超过 CAN-FD DTO 载荷上限");
    assert!(fault.message().contains("超过单个 ODT"), "{fault}");

    let empty_capacity = connected_master(1, false).await;
    let fault = empty_capacity
        .validate_daq(&[DaqListSpec::new(1, 1, vec![signal(0x1000, 1)]).expect("合法 list")])
        .expect_err("maxDto=1 时没有 DTO 载荷空间");
    assert!(fault.message().contains("maxDto"), "{fault}");
}
