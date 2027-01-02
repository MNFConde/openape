use super::*;

/// 小端无符号、无缩放的最常见形态，省掉六项默认值。
fn spec(
    id: &str,
    can_id: u32,
    frame_len: u8,
    start_bit: u16,
    width: u8,
    endian: ByteOrder,
) -> FieldSpec {
    FieldSpec::new(FieldSpecInput {
        id: id.to_owned(),
        can_id,
        extended: false,
        frame_len,
        start_bit,
        width,
        endian,
        signed: false,
        scale: None,
        offset: None,
        mux_id: None,
        mux_value: None,
    })
    .expect("测试字段合法")
}

/// 带符号与缩放：手算向量要它。
fn scaled(
    can_id: u32,
    frame_len: u8,
    start_bit: u16,
    width: u8,
    endian: ByteOrder,
    scale: f64,
    offset: f64,
) -> FieldSpec {
    FieldSpec::new(FieldSpecInput {
        id: "f".to_owned(),
        can_id,
        extended: false,
        frame_len,
        start_bit,
        width,
        endian,
        signed: true,
        scale: Some(scale),
        offset: Some(offset),
        mux_id: None,
        mux_value: None,
    })
    .expect("测试字段合法")
}

/// 手算向量：`34 12` 小端起始位 0 得 4660。
#[test]
fn little_endian_vector_reads_0x1234() {
    let field = spec("f", 0x100, 2, 0, 16, ByteOrder::Little);
    let map = FieldMap::new(vec![field]).expect("合法");
    let values = map.decode(0x100, false, &[0x34, 0x12]).expect("够长");
    assert_eq!(values.len(), 1);
    assert_eq!(values[0].raw(), RawBits::Unsigned(4660));
    assert_eq!(values[0].physical(), 4660.0);
}

/// 手算向量：`12 34` 大端起始位 7 也得 4660。
#[test]
fn big_endian_vector_reads_the_same_0x1234() {
    let field = spec("f", 0x100, 2, 7, 16, ByteOrder::Big);
    let map = FieldMap::new(vec![field]).expect("合法");
    let values = map.decode(0x100, false, &[0x12, 0x34]).expect("够长");
    assert_eq!(values[0].raw(), RawBits::Unsigned(4660));
    assert_eq!(values[0].physical(), 4660.0);
}

/// 手算向量：`FE FF` 小端 16 位有符号得 -2；比例 0.5、偏置 3 得 2。
#[test]
fn signed_little_endian_extends_then_scales() {
    let field = scaled(0x100, 2, 0, 16, ByteOrder::Little, 0.5, 3.0);
    let map = FieldMap::new(vec![field]).expect("合法");
    let values = map.decode(0x100, false, &[0xFE, 0xFF]).expect("够长");
    assert_eq!(values[0].raw(), RawBits::Signed(-2));
    assert_eq!(values[0].physical(), 2.0);
    assert_eq!(values[0].raw_as_i64(), Some(-2));
}

/// 跨字节且非对齐：小端起始位 4、位宽 12 横跨两个字节。
#[test]
fn unaligned_field_spans_two_bytes() {
    // 0xAB 0xCD 小端，位 4..15：位 4..7 是 0xAB 的高四位 0xA，位 8..15 是 0xCD。
    // 拼起来是 0xCDA（低四位来自第一字节，高八位来自第二字节）。
    let field = spec("f", 0x100, 2, 4, 12, ByteOrder::Little);
    let map = FieldMap::new(vec![field]).expect("合法");
    let values = map.decode(0x100, false, &[0xAB, 0xCD]).expect("够长");
    assert_eq!(values[0].raw(), RawBits::Unsigned(0xCDA));
}

/// 大端非对齐：起始位 3（第一字节第 3 位）起 10 位，跨到第二字节并回到位 2。
#[test]
fn unaligned_big_endian_walks_the_sawtooth() {
    // 0x06 = 0000_0110 的位 3,2,1,0 是 0,1,1,0；接着下一字节从位 7 起
    // 0x40 = 0100_0000 的位 7..2 是 0,1,0,0,0,0。
    let field = spec("f", 0x100, 2, 3, 10, ByteOrder::Big);
    let map = FieldMap::new(vec![field]).expect("合法");
    let values = map.decode(0x100, false, &[0x06, 0x40]).expect("够长");
    assert_eq!(values[0].raw(), RawBits::Unsigned(0x190));
}

/// 大端位编号的越界校验按锯齿序算，不按线性相加。
#[test]
fn big_endian_bounds_follow_the_sawtooth_not_a_linear_end() {
    // 起始位 7、位宽 16 落在 2 字节帧内：7→0 再接下一字节 7→0。
    let ok = spec("f", 0x100, 2, 7, 16, ByteOrder::Big);
    assert_eq!(ok.start_bit(), 7);
    // 同一组数按小端是线性相加，2 字节帧装不下。
    let err = FieldSpec::new(FieldSpecInput {
        id: "f".to_owned(),
        can_id: 0x100,
        extended: false,
        frame_len: 2,
        start_bit: 7,
        width: 16,
        endian: ByteOrder::Little,
        signed: false,
        scale: None,
        offset: None,
        mux_id: None,
        mux_value: None,
    })
    .expect_err("小端 7+16 越过 2 字节");
    assert!(err.to_string().contains("越过帧长"), "{err}");
}

/// 最高位：整 64 位无符号不截断，`i64` 侧如实说装不下。
#[test]
fn full_width_unsigned_keeps_every_bit() {
    let field = spec("f", 0x100, 8, 0, 64, ByteOrder::Little);
    let map = FieldMap::new(vec![field]).expect("合法");
    let data = [0xFFu8; 8];
    let values = map.decode(0x100, false, &data).expect("够长");
    assert_eq!(values[0].raw(), RawBits::Unsigned(u64::MAX));
    assert_eq!(values[0].raw_as_i64(), None, "装不下就是装不下，不截断");
    assert_eq!(values[0].physical(), (u64::MAX as f64));
}

/// 短帧报错，不补零冒充。
#[test]
fn short_frame_is_refused_instead_of_zero_padded() {
    let field = spec("f", 0x100, 2, 0, 16, ByteOrder::Little);
    let map = FieldMap::new(vec![field]).expect("合法");
    let err = map.decode(0x100, false, &[0x34]).expect_err("短帧必须拒");
    assert!(
        matches!(
            err,
            FieldError::ShortFrame {
                declared: 2,
                actual: 1,
                ..
            }
        ),
        "{err:?}"
    );
}

/// 复用未命中不出值；同帧的无条件字段照出。
#[test]
fn mux_miss_produces_no_output() {
    let selector = spec("sel", 0x100, 8, 0, 8, ByteOrder::Little);
    let muxed = FieldSpec::new(FieldSpecInput {
        id: "payload".to_owned(),
        can_id: 0x100,
        extended: false,
        frame_len: 8,
        start_bit: 8,
        width: 8,
        endian: ByteOrder::Little,
        signed: false,
        scale: None,
        offset: None,
        mux_id: Some("sel".to_owned()),
        mux_value: Some(1),
    })
    .expect("合法");
    let map = FieldMap::new(vec![selector, muxed]).expect("合法");
    let hit = map
        .decode(0x100, false, &[1, 0x22, 0, 0, 0, 0, 0, 0])
        .expect("够长");
    assert_eq!(hit.len(), 2);
    assert_eq!(hit[1].raw(), RawBits::Unsigned(0x22));
    let miss = map
        .decode(0x100, false, &[2, 0x22, 0, 0, 0, 0, 0, 0])
        .expect("够长");
    assert_eq!(miss.len(), 1, "复用未命中只留选择器自己");
    assert_eq!(miss[0].id().as_str(), "sel");
}

/// 复用按未缩放原值匹配：带比例偏置的选择器仍与配置值比。
#[test]
fn mux_matches_the_unscaled_selector_value() {
    let selector = FieldSpec::new(FieldSpecInput {
        id: "sel".to_owned(),
        can_id: 0x100,
        extended: false,
        frame_len: 8,
        start_bit: 0,
        width: 8,
        endian: ByteOrder::Little,
        signed: false,
        scale: Some(10.0),
        offset: Some(-5.0),
        mux_id: None,
        mux_value: None,
    })
    .expect("测试字段合法");
    let muxed = FieldSpec::new(FieldSpecInput {
        id: "payload".to_owned(),
        can_id: 0x100,
        extended: false,
        frame_len: 8,
        start_bit: 8,
        width: 8,
        endian: ByteOrder::Little,
        signed: false,
        scale: None,
        offset: None,
        mux_id: Some("sel".to_owned()),
        mux_value: Some(3),
    })
    .expect("合法");
    let map = FieldMap::new(vec![selector, muxed]).expect("合法");
    let hit = map
        .decode(0x100, false, &[3, 0x7F, 0, 0, 0, 0, 0, 0])
        .expect("够长");
    assert_eq!(hit.len(), 2, "原值 3 命中，与缩放后的 25 无关");
}

#[test]
fn mux_rules_reject_self_reference_duplicates_and_unrepresentable_values() {
    let base = FieldSpecInput {
        id: "a".to_owned(),
        can_id: 0x100,
        extended: false,
        frame_len: 8,
        start_bit: 0,
        width: 8,
        endian: ByteOrder::Little,
        signed: false,
        scale: None,
        offset: None,
        mux_id: None,
        mux_value: None,
    };
    // 自引
    let mut self_ref = base.clone();
    self_ref.mux_id = Some("a".to_owned());
    self_ref.mux_value = Some(1);
    let field = FieldSpec::new(self_ref).expect("单项合法");
    assert!(FieldMap::new(vec![field]).is_err(), "自引必须拒");

    // 重复输出键
    let first = FieldSpec::new(base.clone()).expect("合法");
    let second = FieldSpec::new(base.clone()).expect("合法");
    let err = FieldMap::new(vec![first, second]).expect_err("重复键必须拒");
    assert!(err.to_string().contains("重复"), "{err}");

    // 选择值不可表示：8 位无符号装不下 256
    let selector = FieldSpec::new(base.clone()).expect("合法");
    let mut over = base.clone();
    over.id = "b".to_owned();
    over.mux_id = Some("a".to_owned());
    over.mux_value = Some(256);
    let muxed = FieldSpec::new(over).expect("单项合法");
    let err = FieldMap::new(vec![selector, muxed]).expect_err("不可表示必须拒");
    assert!(err.to_string().contains("不可表示"), "{err}");

    // 选择器自己也是复用字段
    let mut chained = base.clone();
    chained.id = "b".to_owned();
    chained.mux_id = Some("a".to_owned());
    chained.mux_value = Some(1);
    let selector = FieldSpec::new(base.clone()).expect("合法");
    let mid = FieldSpec::new(chained).expect("合法");
    let mut tail = base.clone();
    tail.id = "c".to_owned();
    tail.mux_id = Some("b".to_owned());
    tail.mux_value = Some(1);
    let tail = FieldSpec::new(tail).expect("合法");
    let err = FieldMap::new(vec![selector, mid, tail]).expect_err("链式复用必须拒");
    assert!(err.to_string().contains("无条件"), "{err}");
}

#[test]
fn pairs_of_mux_fields_must_be_given_together() {
    for (mux_id, mux_value) in [(Some("a"), None), (None, Some(1))] {
        let err = FieldSpec::new(FieldSpecInput {
            id: "b".to_owned(),
            can_id: 0x100,
            extended: false,
            frame_len: 8,
            start_bit: 0,
            width: 8,
            endian: ByteOrder::Little,
            signed: false,
            scale: None,
            offset: None,
            mux_id: mux_id.map(str::to_owned),
            mux_value,
        })
        .expect_err("成对出现");
        assert!(err.to_string().contains("必须同时"), "{err}");
    }
}

#[test]
fn ranges_are_checked_per_field() {
    let base = FieldSpecInput {
        id: "a".to_owned(),
        can_id: 0x100,
        extended: false,
        frame_len: 8,
        start_bit: 0,
        width: 8,
        endian: ByteOrder::Little,
        signed: false,
        scale: None,
        offset: None,
        mux_id: None,
        mux_value: None,
    };
    // 标准帧标识符越界
    let mut over_id = base.clone();
    over_id.can_id = 0x800;
    assert!(FieldSpec::new(over_id).is_err());
    // 扩展帧同值合法
    let mut extended = base.clone();
    extended.can_id = 0x1FFF_FFFF;
    extended.extended = true;
    assert!(FieldSpec::new(extended).is_ok());
    // 扩展帧越界
    let mut extended_over = base.clone();
    extended_over.can_id = 0x2000_0000;
    extended_over.extended = true;
    assert!(FieldSpec::new(extended_over).is_err());
    // 帧长超 64
    let mut long_frame = base.clone();
    long_frame.frame_len = 65;
    assert!(FieldSpec::new(long_frame).is_err());
    // 位宽 0 与 65
    for width in [0u8, 65] {
        let mut bad = base.clone();
        bad.width = width;
        assert!(FieldSpec::new(bad).is_err(), "位宽 {width} 必须拒");
    }
    // 越出帧长的位
    let mut out_of_frame = base.clone();
    out_of_frame.frame_len = 1;
    out_of_frame.start_bit = 4;
    out_of_frame.width = 8;
    let err = FieldSpec::new(out_of_frame).expect_err("越界必须拒");
    assert!(err.to_string().contains("越过帧长"), "{err}");
    // 非有限系数
    let mut nan = base.clone();
    nan.scale = Some(f64::NAN);
    assert!(FieldSpec::new(nan).is_err());
    let mut inf = base.clone();
    inf.offset = Some(f64::INFINITY);
    assert!(FieldSpec::new(inf).is_err());
}

#[test]
fn non_finite_result_is_refused_at_decode_time() {
    let field = FieldSpec::new(FieldSpecInput {
        id: "f".to_owned(),
        can_id: 0x100,
        extended: false,
        frame_len: 2,
        start_bit: 0,
        width: 16,
        endian: ByteOrder::Little,
        signed: false,
        scale: Some(f64::MAX),
        offset: Some(0.0),
        mux_id: None,
        mux_value: None,
    })
    .expect("测试字段合法");
    let map = FieldMap::new(vec![field]).expect("合法");
    // u16::MAX × f64::MAX 溢出为无穷
    let err = map.decode(0x100, false, &[0xFF, 0xFF]).expect_err("必须报");
    assert!(matches!(err, FieldError::NonFinite { .. }), "{err:?}");
}

#[test]
fn reconnect_policy_requires_a_positive_delay() {
    assert!(
        ReconnectPolicy::new(0, 0)
            .expect("默认")
            .budget_ms()
            .is_some()
    );
    assert!(ReconnectPolicy::new(3, 0).is_err(), "启用重连必须给正延时");
    assert!(ReconnectPolicy::new(3, 100).is_ok());
    assert!(
        ReconnectPolicy::new(255, u32::MAX)
            .expect("合法")
            .budget_ms()
            .is_none(),
        "溢出为 None"
    );
    assert!(
        ReconnectPolicy::new(u8::MAX, u32::MAX).is_ok(),
        "构造不因溢出拒绝，预算计算如实报 None"
    );
}

#[test]
fn timeout_must_be_positive_and_profile_defaults_to_legacy_source() {
    let profile = AdapterProfile::default();
    assert_eq!(profile.source_id(), &SourceId::legacy_default());
    assert_eq!(profile.timeout_ms(), None);
    assert!(!profile.reconnect().is_enabled());
    assert!(profile.fields().is_empty());
    assert!(
        AdapterProfile::new(
            SourceId::legacy_default(),
            Some(0),
            ReconnectPolicy::default(),
            FieldMap::empty(),
        )
        .is_err()
    );
    assert!(
        AdapterProfile::new(
            SourceId::legacy_default(),
            Some(50),
            ReconnectPolicy::new(2, 10).expect("合法"),
            FieldMap::empty(),
        )
        .is_ok()
    );
}

#[test]
fn can_id_limits_match_the_bus_constructor() {
    // 本 crate 不依赖 bus（L1 不得依赖 L2）。两处常量各写一份，测试对照。
    assert_eq!(limits::STANDARD_MAX, 0x7FF);
    assert_eq!(limits::EXTENDED_MAX, 0x1FFF_FFFF);
    assert_eq!(limits::MAX_FRAME_LEN, 64);
}

#[test]
fn maximum_standard_id_routes_only_its_own_can_fd_frame() {
    let tail = spec("tail", 0x7ff, 64, 504, 8, ByteOrder::Little);
    let map = FieldMap::new(vec![tail]).expect("标准帧标识和 FD 帧长均可取上限");
    let mut data = [0; 64];
    data[63] = 0xa5;
    let values = map.decode(0x7ff, false, &data).expect("完整帧");
    assert_eq!(values[0].raw(), RawBits::Unsigned(0xa5));

    // 无关帧不应触发本字段的短帧检查。
    for (id, extended) in [(0x7fe, false), (0x7ff, true)] {
        assert!(map.decode(id, extended, &[]).expect("无关帧").is_empty());
    }
}

fn mux_payload(can_id: u32, extended: bool, value: i64) -> FieldSpec {
    FieldSpec::new(FieldSpecInput {
        id: "payload".to_owned(),
        can_id,
        extended,
        frame_len: 2,
        start_bit: 8,
        width: 8,
        endian: ByteOrder::Little,
        signed: false,
        scale: None,
        offset: None,
        mux_id: Some("sel".to_owned()),
        mux_value: Some(value),
    })
    .expect("合法复用字段")
}

#[test]
fn mux_selector_requires_both_identifier_and_frame_format_to_match() {
    for (id, extended) in [(0x101, false), (0x100, true)] {
        let selector = spec("sel", 0x100, 2, 0, 8, ByteOrder::Little);
        let result = FieldMap::new(vec![selector, mux_payload(id, extended, 0)]);
        assert!(matches!(
            result,
            Err(FieldError::Invalid { field, .. }) if field == "adapter.fields[payload].mux_id"
        ));
    }
}

#[test]
fn mux_routes_unsigned_zero_and_signed_minimum_only_on_exact_match() {
    for (signed, expected, byte) in [(false, 0, 0), (true, -128, 0x80)] {
        let selector = FieldSpec::new(FieldSpecInput {
            id: "sel".to_owned(),
            can_id: 0x100,
            extended: false,
            frame_len: 2,
            start_bit: 0,
            width: 8,
            endian: ByteOrder::Little,
            signed,
            scale: None,
            offset: None,
            mux_id: None,
            mux_value: None,
        })
        .expect("合法选择器");
        let map =
            FieldMap::new(vec![selector, mux_payload(0x100, false, expected)]).expect("下界可表示");
        let hit = map.decode(0x100, false, &[byte, 42]).expect("命中");
        assert_eq!(hit[1].raw(), RawBits::Unsigned(42));
        let miss = map.decode(0x100, false, &[1, 42]).expect("未命中");
        assert_eq!(miss.len(), 1);
        assert_eq!(miss[0].id().as_str(), "sel");
    }
}

#[test]
fn selector_constants_must_fit_the_declared_integer_range() {
    for width in [0, 65] {
        assert!(!RawBits::representable(0, width, false));
    }
    assert!(RawBits::representable(0, 1, false));
    assert!(RawBits::representable(-1, 1, true));
    assert!(!RawBits::representable(-129, 8, true));
    assert!(RawBits::representable(127, 8, true));
    assert!(!RawBits::representable(128, 8, true));
    assert!(RawBits::representable(i64::MIN, 64, true));
    assert!(RawBits::representable(i64::MAX, 64, false));
    assert!(!RawBits::representable(-1, 64, false));
}

#[test]
fn motorola_field_crossing_the_last_byte_is_rejected() {
    // 起始位 3 到 0 正好四位，第五位必须落到下一字节的位 7。
    let result = FieldSpec::new(FieldSpecInput {
        id: "tail".to_owned(),
        can_id: 0x100,
        extended: false,
        frame_len: 1,
        start_bit: 3,
        width: 5,
        endian: ByteOrder::Big,
        signed: false,
        scale: None,
        offset: None,
        mux_id: None,
        mux_value: None,
    });
    assert!(matches!(
        result,
        Err(FieldError::Invalid { field, .. }) if field == "adapter.fields[tail].start_bit"
    ));
}

#[test]
fn signed_decode_handles_one_bit_positive_and_full_width_values() {
    for (width, raw, expected) in [
        (1, 1_u64, -1),
        (8, 127, 127),
        (63, 1 << 62, -(1 << 62)),
        (63, (1 << 63) - 1, -1),
        (64, 1 << 63, i64::MIN),
    ] {
        let field = scaled(0x100, 8, 0, width, ByteOrder::Little, 1.0, 0.0);
        let value = field.decode(&raw.to_le_bytes()).expect("完整帧");
        assert_eq!(value.raw(), RawBits::Signed(expected));
    }
}

#[test]
fn one_retry_requires_a_delay_and_can_use_the_full_budget() {
    assert!(ReconnectPolicy::new(1, 0).is_err());
    let once = ReconnectPolicy::new(1, u32::MAX).expect("一次等待不会溢出");
    assert!(once.is_enabled());
    assert_eq!(once.budget_ms(), Some(u32::MAX));
    assert!(ReconnectPolicy::new(0, u32::MAX - 1).is_ok());
    let Err(FieldError::Invalid { field, reason }) = ReconnectPolicy::new(0, u32::MAX) else {
        panic!("未启用重连时保留值必须拒绝")
    };
    assert_eq!(field, "adapter.reconnect_delay_ms");
    assert!(reason.contains("0..=4294967294"));
}

#[test]
fn short_selector_is_rejected_in_either_declaration_order() {
    let selector = FieldSpec::new(FieldSpecInput {
        id: "sel".to_owned(),
        can_id: 0x100,
        extended: false,
        frame_len: 3,
        start_bit: 16,
        width: 8,
        endian: ByteOrder::Little,
        signed: false,
        scale: None,
        offset: None,
        mux_id: None,
        mux_value: None,
    })
    .expect("合法选择器");

    let payload = mux_payload(0x100, false, 1);
    for fields in [
        vec![payload.clone(), selector.clone()],
        vec![selector, payload],
    ] {
        let map = FieldMap::new(fields).expect("合法声明");
        assert!(matches!(
            map.decode(0x100, false, &[0, 1]),
            Err(FieldError::ShortFrame {
                declared: 3,
                actual: 2,
                ..
            })
        ));
    }
}
