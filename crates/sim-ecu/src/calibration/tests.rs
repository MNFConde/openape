mod numeric_boundaries;

use std::collections::BTreeSet;

use super::*;
use crate::{SimEcu, SimEcuConfig};

fn assert_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= 1e-9,
        "期望 {expected}，实际 {actual}"
    );
}

#[test]
fn fixture_set_has_24_mixed_entries_and_all_required_kinds() {
    assert_eq!(FIXTURES.len(), MIXED_COUNT);
    assert_eq!(fixtures().len(), MIXED_COUNT);
    assert_eq!(all_fixtures().count(), MIXED_COUNT + 1);

    let names: BTreeSet<_> = all_fixtures().map(|fixture| fixture.name).collect();
    assert_eq!(names.len(), MIXED_COUNT + 1, "符号名必须唯一");

    for kind in [
        CalibrationKind::Value,
        CalibrationKind::Curve,
        CalibrationKind::Map,
        CalibrationKind::ValBlk,
        CalibrationKind::Ascii,
        CalibrationKind::Axis,
        CalibrationKind::MultiDim,
    ] {
        assert!(
            FIXTURES.iter().any(|fixture| fixture.kind == kind),
            "缺少 {} 形态",
            kind.as_str()
        );
    }

    for elem in [
        ElemType::U8,
        ElemType::I8,
        ElemType::U16,
        ElemType::I16,
        ElemType::U32,
        ElemType::I32,
        ElemType::U64,
        ElemType::I64,
        ElemType::F32,
        ElemType::F64,
    ] {
        assert!(
            FIXTURES
                .iter()
                .any(|fixture| fixture.kind == CalibrationKind::Value && fixture.elem == elem),
            "缺少 VALUE {elem:?}"
        );
    }
}

#[test]
fn layout_stays_in_sim_ecu_capacity_and_is_aligned_without_overlap() {
    const {
        assert!(FIXTURE_END as usize <= MEM_SIZE);
        assert!(BIG_MAP_ADDRESS >= FIXTURE_BASE);
    }
    assert_eq!(
        BIG_MAP_ADDRESS as usize + BIG_MAP_BYTE_LEN,
        FIXTURE_END as usize
    );
    assert_eq!(fixtures().len(), 24);
    assert_eq!(all_fixtures().count(), 25);

    let mut spans: Vec<(u32, u32, &str)> = all_fixtures()
        .map(|fixture| {
            let end = fixture.end_address().expect("夹具地址不溢出");
            (fixture.address, end, fixture.name)
        })
        .collect();
    spans.sort_unstable_by_key(|(start, _, _)| *start);

    for fixture in all_fixtures() {
        let end = fixture.end_address().expect("夹具地址不溢出");
        assert!(
            fixture.address >= FIXTURE_BASE && end <= FIXTURE_END,
            "{} 越出夹具窗口",
            fixture.name
        );
        assert!(
            end as usize <= MEM_SIZE,
            "{} 越出 sim-ecu 容量",
            fixture.name
        );
        assert!(fixture.is_aligned(), "{} 地址未对齐", fixture.name);
        assert!(fixture.alignment.is_power_of_two());
        assert!(u32::from(fixture.alignment) >= fixture.elem.width().get().into());
        assert_eq!(
            fixture.byte_len(),
            fixture.initial_raw.len(),
            "{} 宽度与已知原始字节不一致",
            fixture.name
        );
        assert!(
            fixture.physical_range().is_some(),
            "{} 量程非法",
            fixture.name
        );
        assert!(fixture.scale_factor != 0.0 && fixture.scale_factor.is_finite());
        assert!(fixture.scale_offset.is_finite());
    }

    for pair in spans.windows(2) {
        assert!(
            pair[0].1 <= pair[1].0,
            "{} 与 {} 地址重叠",
            pair[0].2,
            pair[1].2
        );
    }
}

#[test]
fn axes_match_dimension_metadata() {
    for fixture in all_fixtures() {
        match fixture.kind {
            CalibrationKind::Curve | CalibrationKind::Map | CalibrationKind::MultiDim => {
                assert_eq!(
                    fixture.axes.len(),
                    fixture.dims.len(),
                    "{} 的轴数与维度数不一致",
                    fixture.name
                );
                for (dim, axis_name) in fixture.dims.iter().zip(fixture.axes) {
                    let axis = super::fixture(axis_name).expect("引用的轴必须存在");
                    assert_eq!(axis.kind, CalibrationKind::Axis);
                    assert_eq!(axis.dims, &[*dim], "{} 的轴长度不匹配", fixture.name);
                }
            }
            CalibrationKind::Value => {
                assert!(fixture.dims.is_empty());
                assert!(fixture.axes.is_empty());
            }
            CalibrationKind::Axis => {
                assert_eq!(fixture.dims.len(), 1);
                assert!(fixture.axes.is_empty());
            }
            CalibrationKind::ValBlk | CalibrationKind::Ascii => {
                assert!(!fixture.dims.is_empty());
                assert!(fixture.axes.is_empty());
            }
        }
    }
}

#[test]
fn known_raw_bytes_and_physical_values_are_stable() {
    let u8_mode = fixture("cal_value_u8_mode").expect("存在");
    assert_eq!(u8_mode.initial_raw, &[0x5A]);
    assert_eq!(u8_mode.initial_raw_values(), Some(vec![90.0]));
    assert_eq!(u8_mode.initial_physical_values(), Some(vec![90.0]));

    let u16_battery = fixture("cal_value_u16_battery").expect("存在");
    assert_eq!(u16_battery.initial_raw, &[0x39, 0x30]);
    assert_eq!(u16_battery.initial_raw_values(), Some(vec![12_345.0]));
    assert_close(
        u16_battery.initial_physical_values().expect("可解")[0],
        12.345,
    );

    let i32_offset = fixture("cal_value_i32_offset").expect("存在");
    assert_eq!(i32_offset.initial_raw, &[0xFF, 0xFF, 0xCF, 0xC7]);
    assert_eq!(i32_offset.initial_raw_values(), Some(vec![-12_345.0]));

    let f32_gain = fixture("cal_value_f32_gain").expect("存在");
    assert_eq!(f32_gain.initial_raw, &[0x00, 0x00, 0xA0, 0x3F]);
    assert_eq!(f32_gain.initial_raw_values(), Some(vec![1.25]));

    let f64_pressure = fixture("cal_value_f64_pressure").expect("存在");
    assert_eq!(f64_pressure.initial_raw_values(), Some(vec![101.25]));

    let curve = fixture("cal_curve_f32").expect("存在");
    assert_eq!(curve.initial_raw_values(), Some(vec![0.5, 1.0, 1.5, 2.0]));
    assert_eq!(
        curve.initial_physical_values(),
        Some(vec![1.0, 2.0, 3.0, 4.0])
    );

    let i16_curve = fixture("cal_curve_i16").expect("存在");
    assert_eq!(
        i16_curve.initial_raw,
        &[0x00, 0x0A, 0x00, 0x14, 0x00, 0x1E, 0x00, 0x28]
    );
    assert_eq!(
        i16_curve.initial_raw_values(),
        Some(vec![10.0, 20.0, 30.0, 40.0])
    );

    let ascii = fixture("cal_ascii_label").expect("存在");
    assert_eq!(ascii.initial_raw, b"OPENAPE-CAL-001\0");

    for item in all_fixtures() {
        let raw = item.initial_raw_values().expect("原始字节必须可解");
        assert_eq!(raw.len(), item.elem_count());
        assert_eq!(item.encode_raw(&raw), Some(item.initial_raw.to_vec()));
        let physical = item.initial_physical_values().expect("物理值必须可解");
        assert_eq!(
            item.encode_physical(&physical),
            Some(item.initial_raw.to_vec()),
            "{} 物理值往返不一致",
            item.name
        );
    }
}

#[test]
fn big_map_is_64_by_64_u16_with_known_layout() {
    let map = big_map();
    assert_eq!(fixture(BIG_MAP_NAME), Some(map));
    assert_eq!(all_fixtures().last(), Some(map));
    assert!(
        fixtures()
            .iter()
            .all(|fixture| fixture.name != BIG_MAP_NAME)
    );
    assert_eq!(map.kind, CalibrationKind::Map);
    assert_eq!(map.elem, ElemType::U16);
    assert_eq!(map.byte_order, ByteOrder::Little);
    assert_eq!(map.dims, &[64, 64]);
    assert_eq!(map.axes, &["cal_axis_big_y64", "cal_axis_big_x64"]);
    assert_eq!(map.address, BIG_MAP_ADDRESS);
    assert_eq!(map.byte_len(), 8192);
    assert_eq!(map.byte_len(), BIG_MAP_BYTE_LEN);
    assert_eq!(map.initial_raw.len(), BIG_MAP_BYTE_LEN);
    assert_eq!(&map.initial_raw[..2], &[0xF4, 0x01]);
    assert_eq!(&map.initial_raw[BIG_MAP_BYTE_LEN - 2..], &[0x4D, 0x1B]);

    let raw = map.initial_raw_values().expect("大 Map 可解");
    assert_eq!(raw.len(), BIG_MAP_ELEMENTS);
    assert_eq!(raw[0], 500.0);
    assert_eq!(raw[1], 503.0);
    assert_eq!(raw[64], 600.0);
    assert_eq!(raw[63], 689.0);
    assert_eq!(raw[BIG_MAP_ELEMENTS - 1], 6989.0);

    let physical = map.initial_physical_values().expect("大 Map 物理可解");
    assert_close(physical[0], 5.0);
    assert_close(physical[BIG_MAP_ELEMENTS - 1], 69.89);
}

#[test]
fn install_writes_all_known_bytes_and_clears_the_window() {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(FIXTURE_BASE, &vec![0xA5; FIXTURE_SPAN]);
    install(&mut ecu);

    assert_eq!(ecu.peek(0x8006, 2), &[0, 0], "对齐间隙应被清理");
    assert_eq!(ecu.peek(0x80C6, 0x0A), vec![0; 0x0A], "中部间隙应被清理");
    assert_eq!(ecu.peek(0x80D8, 0x28), vec![0; 0x28], "尾部间隙应被清理");

    for item in all_fixtures() {
        assert_eq!(
            ecu.peek(item.address, item.byte_len()),
            item.initial_raw,
            "{} 未按已知原始字节安装",
            item.name
        );
        assert_eq!(item.read_raw(&ecu), Some(item.initial_raw));
        assert_eq!(item.read_physical(&ecu), item.initial_physical_values());
    }

    let first = fixture("cal_value_u16_battery").expect("存在");
    let last = big_map();
    assert_eq!(first.read_raw(&ecu), Some(&[0x39, 0x30][..]));
    assert_eq!(last.read_raw(&ecu), Some(&RAW_BIG_MAP[..]));

    assert!(first.write_physical(&mut ecu, &[5.0]));
    assert_ne!(first.read_raw(&ecu), Some(first.initial_raw));
    install(&mut ecu);
    assert_eq!(first.read_raw(&ecu), Some(first.initial_raw));
    assert_eq!(last.read_raw(&ecu), Some(&RAW_BIG_MAP[..]));
}

#[test]
fn raw_and_physical_writes_read_back_independently_for_every_item() {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    install(&mut ecu);
    let all: Vec<_> = all_fixtures().collect();
    let initial: Vec<Vec<u8>> = all
        .iter()
        .map(|fixture| fixture.read_raw(&ecu).expect("已安装").to_vec())
        .collect();

    for (index, item) in all.iter().enumerate() {
        let mut raw_values = item.initial_raw_values().expect("可解");
        raw_values[0] = if raw_values[0] == 0.0 { 1.0 } else { 0.0 };
        let raw = item.encode_raw(&raw_values).expect("范围内");
        assert!(item.write_raw(&mut ecu, &raw), "{}", item.name);
        assert_eq!(item.read_raw(&ecu), Some(raw.as_slice()), "{}", item.name);

        let physical = item.decode_physical(&raw).expect("可解");
        assert!(item.write_physical(&mut ecu, &physical), "{}", item.name);
        assert_eq!(
            item.read_raw(&ecu),
            Some(raw.as_slice()),
            "{} 物理值写入未读回",
            item.name
        );
        assert_eq!(
            item.read_physical(&ecu),
            Some(physical),
            "{} 物理值读回不一致",
            item.name
        );

        for (other_index, other) in all.iter().enumerate() {
            if other_index != index {
                assert_eq!(
                    other.read_raw(&ecu),
                    Some(initial[other_index].as_slice()),
                    "{} 写入影响了 {}",
                    item.name,
                    other.name
                );
            }
        }

        install(&mut ecu);
    }
}

#[test]
fn wrong_width_out_of_range_and_wrong_value_count_are_rejected_without_writes() {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    install(&mut ecu);

    for item in all_fixtures() {
        let before = item.read_raw(&ecu).expect("已安装").to_vec();
        let short = &item.initial_raw[..item.byte_len() - 1];
        assert!(!item.write_raw(&mut ecu, short), "{}", item.name);
        assert_eq!(
            item.read_raw(&ecu),
            Some(before.as_slice()),
            "{} 宽度错误不应写入",
            item.name
        );

        let out_of_range = vec![item.max + 1.0; item.elem_count()];
        assert!(
            item.encode_physical(&out_of_range).is_none(),
            "{}",
            item.name
        );
        assert!(
            !item.write_physical(&mut ecu, &out_of_range),
            "{}",
            item.name
        );
        assert_eq!(
            item.read_raw(&ecu),
            Some(before.as_slice()),
            "{} 越界写入不应落字节",
            item.name
        );

        let mut short_values = item.initial_physical_values().expect("可解");
        short_values.pop();
        assert!(
            !item.write_physical(&mut ecu, &short_values),
            "{}",
            item.name
        );
        assert_eq!(
            item.read_raw(&ecu),
            Some(before.as_slice()),
            "{} 数量错误不应写入",
            item.name
        );

        assert!(
            item.decode_raw(short).is_none(),
            "{} 长度错误必须拒绝解码",
            item.name
        );
    }

    let u8_mode = fixture("cal_value_u8_mode").expect("存在");
    assert!(u8_mode.encode_raw(&[256.0]).is_none());
    assert!(u8_mode.encode_raw(&[1.0, 2.0]).is_none());
}

#[test]
fn fixtures_convert_to_cal_core_variables() {
    for item in all_fixtures() {
        let variable = item.variable().expect("可转为变量");
        assert_eq!(variable.symbol().as_str(), item.name);
        assert_eq!(variable.address().get(), item.address);
        assert_eq!(variable.elem(), item.elem);
        assert_eq!(variable.byte_order(), item.byte_order);
        assert_eq!(variable.dims(), item.dims);
        assert_eq!(variable.role(), Some(Role::Characteristic));
        assert_eq!(
            variable.byte_len().map(|len| len.get() as usize),
            Some(item.byte_len())
        );
        assert_eq!(
            variable.semantics().unit().map(|unit| unit.as_str()),
            Some(item.unit)
        );
        assert_eq!(variable.semantics().range(), item.physical_range());
        let ascii = item.kind == CalibrationKind::Ascii;
        assert_eq!(variable.semantics().is_ascii(), ascii);
        assert_eq!(variable.semantics().scale().is_none(), ascii);
    }
}
