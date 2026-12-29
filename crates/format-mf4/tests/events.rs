//! 标准 MDF4 EVBLOCK（`##EV`）写出、读回与第三方互操作验收。
//!
//! 默认测试只依赖本 crate 与 `mf4-rs`：逐字节核对标准块布局，验证写出
//! 后 `mf4-rs` 仍能读回样本，并检查本 crate 的 Reader 能按链顺序还原事件。
//! 真实第三方互操作测试用 asammdf 读本 crate 写出的事件，再由 asammdf
//! 写一份标准事件文件给 Reader 读回；它依赖本机 `uv`，在独立作业运行：
//!
//! `cargo test -p openape-format-mf4 --features asammdf-interop --test events asammdf_reads`

#![allow(clippy::expect_used)]

#[cfg(feature = "asammdf-interop")]
use openape_format_mf4::EVENT_TYPE_TRIGGER;
use std::path::{Path, PathBuf};
#[cfg(feature = "asammdf-interop")]
use std::process::Command;

use openape_format_mf4::{
    ChannelSpec, EVENT_CAUSE_ERROR, EVENT_CAUSE_SCRIPT, EVENT_CAUSE_TOOL, EVENT_CAUSE_USER,
    EVENT_TYPE_MARKER, Error, Event, Reader, Writer,
};

const TIMES: [f64; 3] = [0.0, 0.25, 0.5];
const SPEED: [f64; 3] = [10.0, 20.5, -3.25];
const THROTTLE: [f64; 3] = [0.0, 12.5, 45.0];

fn tmp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("openape-mf4-events-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("临时目录必须可建");
    dir
}

fn write_recording(path: &Path, events: &[Event]) {
    let mut writer = Writer::create_with_units(
        path,
        &[
            ChannelSpec::new("engine_speed"),
            ChannelSpec::new("throttle"),
        ],
        &["rpm", "%"],
    )
    .expect("文件必须可建");
    for index in 0..TIMES.len() {
        writer
            .write_row(TIMES[index], &[SPEED[index], THROTTLE[index]])
            .expect("样本行必须可写");
        if index == 0 {
            for event in events {
                writer.write_event(event.clone()).expect("事件必须可登记");
            }
        }
    }
    writer.finish().expect("收尾必须成功");
}

fn find_all(bytes: &[u8], needle: &[u8; 4]) -> Vec<usize> {
    bytes
        .windows(needle.len())
        .enumerate()
        .filter_map(|(index, window)| (window == needle).then_some(index))
        .collect()
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("8 字节"))
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 字节"))
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().expect("2 字节"))
}

fn f64_at(bytes: &[u8], offset: usize) -> f64 {
    f64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("8 字节"))
}

fn write_event_only(path: &Path, event: Event) -> usize {
    let mut writer = Writer::create(path, &[ChannelSpec::new("speed")]).expect("文件必须可建");
    writer.write_row(0.0, &[1.0]).expect("样本行必须可写");
    writer.write_event(event).expect("事件必须可登记");
    writer.finish().expect("收尾必须成功");
    let bytes = std::fs::read(path).expect("文件可读");
    let offset = find_all(&bytes, b"##EV")
        .into_iter()
        .next()
        .expect("应有一个事件块");
    assert_eq!(offset + 96, bytes.len(), "单事件块应位于文件末尾");
    offset
}

#[test]
fn events_round_trip_with_rows_and_preserve_chain_order() {
    let dir = tmp_dir("roundtrip");
    let path = dir.join("events.mf4");
    let expected = vec![
        Event::marker(250_000, "manual-1")
            .with_comment("提交单项")
            .with_cause(EVENT_CAUSE_USER),
        Event::marker(500_000, "script-1")
            .with_comment("批量提交最后一项")
            .with_cause(EVENT_CAUSE_SCRIPT),
        Event::marker(750_000, "fault-1")
            .with_comment("回滚")
            .with_cause(EVENT_CAUSE_ERROR),
    ];
    write_recording(&path, &expected);

    let mdf = mf4_rs::Mdf::from_file(path.to_str().expect("路径是 UTF-8"))
        .expect("带事件的文件仍必须被 mf4-rs 打开");
    assert_eq!(
        mdf.find_channel("engine_speed", None)
            .expect("查询")
            .expect("通道存在")
            .values()
            .expect("取值"),
        SPEED
    );

    let reader = Reader::open(&path).expect("文件必须能读");
    assert_eq!(reader.channel_names(), ["engine_speed", "throttle"]);
    assert_eq!(reader.rows().expect("样本"), {
        TIMES
            .iter()
            .enumerate()
            .map(|(index, time)| openape_format_mf4::Row {
                timestamp_us: (time * 1e6).round() as u64,
                values: vec![SPEED[index], THROTTLE[index]],
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(reader.events().expect("事件"), expected);
    std::fs::remove_dir_all(&dir).expect("清理");
}

#[test]
fn standard_evblock_bytes_match_mdf4_layout() {
    let dir = tmp_dir("layout");
    let path = dir.join("layout.mf4");
    let events = [
        Event::marker(250_000, "manual-1")
            .with_comment("first")
            .with_cause(EVENT_CAUSE_USER),
        Event::marker(750_000, "script-1").with_cause(EVENT_CAUSE_SCRIPT),
    ];
    write_recording(&path, &events);
    let bytes = std::fs::read(&path).expect("文件可读");
    let ev_positions = find_all(&bytes, b"##EV");
    assert_eq!(ev_positions.len(), 2, "应写出两个标准 EVBLOCK");
    let [first, second] = ev_positions.as_slice() else {
        unreachable!("上一条断言保证两个事件块");
    };
    assert_eq!(
        u64_at(&bytes, 64 + 56),
        *first as u64,
        "HD 的 first_event_addr 必须指向首事件"
    );

    let first = *first;
    assert_eq!(&bytes[first..first + 4], b"##EV");
    assert_eq!(u32_at(&bytes, first + 4), 0, "reserved0");
    assert_eq!(u64_at(&bytes, first + 8), 96, "五链接事件块长度");
    assert_eq!(u64_at(&bytes, first + 16), 5, "links_nr");
    assert_eq!(u64_at(&bytes, first + 24), *second as u64, "next_ev_addr");
    assert_eq!(u64_at(&bytes, first + 32), 0, "parent_ev_addr");
    assert_eq!(u64_at(&bytes, first + 40), 0, "range_start_ev_addr");
    let name_addr = u64_at(&bytes, first + 48) as usize;
    let comment_addr = u64_at(&bytes, first + 56) as usize;
    assert_eq!(&bytes[name_addr..name_addr + 4], b"##TX");
    assert!(
        bytes[name_addr + 24..name_addr + 32].starts_with(b"manual-"),
        "名称 TX 块内容"
    );
    assert_eq!(&bytes[comment_addr..comment_addr + 4], b"##TX");
    assert_eq!(
        &bytes[comment_addr + 24..comment_addr + 30],
        b"first\0",
        "注释 TX 块内容"
    );

    let params = first + 24 + 5 * 8;
    assert_eq!(bytes[params], EVENT_TYPE_MARKER);
    assert_eq!(bytes[params + 1], 1, "ev_sync_type=秒");
    assert_eq!(bytes[params + 2], 0, "ev_range_type=点事件");
    assert_eq!(bytes[params + 3], EVENT_CAUSE_USER);
    assert_eq!(bytes[params + 4], 0, "ev_flags");
    assert_eq!(&bytes[params + 5..params + 8], &[0, 0, 0], "reserved1");
    assert_eq!(u32_at(&bytes, params + 8), 0, "scope_count");
    assert_eq!(u16_at(&bytes, params + 12), 0, "attachment_count");
    assert_eq!(u16_at(&bytes, params + 14), 0, "creator_index");
    assert_eq!(
        i64::from_le_bytes(bytes[params + 16..params + 24].try_into().expect("base")),
        250_000
    );
    assert!(
        (f64_at(&bytes, params + 24) - 1e-6).abs() < f64::EPSILON,
        "sync_factor 应为 1e-6"
    );

    let second = *second;
    assert_eq!(u64_at(&bytes, second + 24), 0, "末尾 next_ev_addr=0");
    let second_name = u64_at(&bytes, second + 48) as usize;
    assert_eq!(&bytes[second_name..second_name + 4], b"##TX");
    assert!(
        bytes[second_name + 24..second_name + 32].starts_with(b"script-"),
        "第二个事件的名称 TX 块"
    );
    assert_eq!(u64_at(&bytes, second + 56), 0, "空注释不写 TX 块");
    std::fs::remove_dir_all(&dir).expect("清理");
}

#[test]
fn files_without_events_return_an_empty_list() {
    let reader = Reader::open(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mf4/golden.minimal.mf4"),
    )
    .expect("golden 必须可读");
    assert!(reader.events().expect("无事件文件返回空列表").is_empty());
}

#[test]
fn invalid_event_input_and_corrupt_chain_are_reported() {
    let dir = tmp_dir("invalid");
    let path = dir.join("invalid.mf4");
    let mut writer = Writer::create(&path, &[ChannelSpec::new("speed")]).expect("文件必须可建");
    assert!(
        writer.write_event(Event::marker(0, "bad\0name")).is_err(),
        "名称中的 NUL 必须拒绝"
    );
    assert!(
        writer
            .write_event(Event::marker(u64::MAX, "too-large"))
            .is_err(),
        "超出 i64 时间基必须拒绝"
    );
    writer
        .write_event(Event::marker(100, "ok").with_cause(EVENT_CAUSE_TOOL))
        .expect("合法事件可写");
    writer.write_row(0.0, &[1.0]).expect("样本");
    writer.finish().expect("收尾");

    let mut bytes = std::fs::read(&path).expect("文件可读");
    let ev = find_all(&bytes, b"##EV")
        .into_iter()
        .next()
        .expect("应有一个事件块");
    bytes[ev..ev + 4].copy_from_slice(b"##XX");
    std::fs::write(&path, bytes).expect("改写坏块");

    let reader = Reader::open(&path).expect("坏事件块不影响 mf4-rs 样本打开");
    let err = reader.events().expect_err("坏事件链必须报错");
    assert!(
        matches!(
            err,
            Error::Mdf(mf4_rs::MdfError::BlockSerializationError(_))
        ),
        "应报事件块序列化错误：{err}"
    );
    assert!(err.to_string().contains("事件块"), "{err}");
    std::fs::remove_dir_all(&dir).expect("清理");
}

#[test]
fn standard_scope_attachment_and_creator_fields_are_parsed() {
    let dir = tmp_dir("scope-layout");
    let path = dir.join("scope.mf4");
    let ev = write_event_only(&path, Event::marker(100, ""));
    let mut bytes = std::fs::read(&path).expect("文件可读");
    let original = bytes[ev..].to_vec();
    assert_eq!(original.len(), 96);
    bytes.truncate(ev);

    let mut block = Vec::with_capacity(112);
    block.extend_from_slice(&original[..64]);
    block.extend_from_slice(&[0u8; 16]);
    block.push(EVENT_TYPE_MARKER);
    block.push(1);
    block.push(0);
    block.push(EVENT_CAUSE_USER);
    block.push(0);
    block.extend_from_slice(&[0u8; 3]);
    block.extend_from_slice(&1u32.to_le_bytes());
    block.extend_from_slice(&1u16.to_le_bytes());
    block.extend_from_slice(&7u16.to_le_bytes());
    block.extend_from_slice(&123_456i64.to_le_bytes());
    block.extend_from_slice(&1e-6f64.to_le_bytes());
    assert_eq!(block.len(), 112);
    block[8..16].copy_from_slice(&112u64.to_le_bytes());
    block[16..24].copy_from_slice(&7u64.to_le_bytes());
    bytes.extend_from_slice(&block);
    std::fs::write(&path, bytes).expect("写回改写事件块");

    let reader = Reader::open(&path).expect("改写后的文件仍可打开");
    assert_eq!(
        reader
            .events()
            .expect("应按标准作用域/附件计数与链接布局解析"),
        vec![Event::marker(123_456, "").with_cause(EVENT_CAUSE_USER)]
    );
    std::fs::remove_dir_all(&dir).expect("清理");
}

#[test]
fn invalid_event_fields_are_rejected() {
    let dir = tmp_dir("field-errors");
    let path = dir.join("fields.mf4");
    let ev = write_event_only(&path, Event::marker(100, "ok"));
    let original = std::fs::read(&path).expect("文件可读");
    let file_len = original.len() as u64;
    let params = ev + 24 + 5 * 8;

    let mut bytes = original.clone();
    bytes[params + 1] = 2;
    assert_event_error(&path, &bytes, "同步类型");

    let mut bytes = original.clone();
    bytes[params + 16..params + 24].copy_from_slice(&(-1i64).to_le_bytes());
    assert_event_error(&path, &bytes, "时间基为负");

    for factor in [0.0f64, -1e-6, f64::NAN] {
        let mut bytes = original.clone();
        bytes[params + 24..params + 32].copy_from_slice(&factor.to_le_bytes());
        assert_event_error(&path, &bytes, "时间因子");
    }

    let mut bytes = original.clone();
    bytes[ev + 16..ev + 24].copy_from_slice(&4u64.to_le_bytes());
    assert_event_error(&path, &bytes, "links_nr");

    let mut bytes = original.clone();
    bytes[ev + 8..ev + 16].copy_from_slice(&88u64.to_le_bytes());
    assert_event_error(&path, &bytes, "block_len");

    let mut bytes = original.clone();
    bytes[ev + 24..ev + 32].copy_from_slice(&(ev as u64).to_le_bytes());
    assert_event_error(&path, &bytes, "循环");

    let mut bytes = original.clone();
    bytes[ev + 48..ev + 56].copy_from_slice(&(ev as u64).to_le_bytes());
    assert_event_error(&path, &bytes, "未知块");

    let mut bytes = original.clone();
    bytes[ev + 24..ev + 32].copy_from_slice(&file_len.to_le_bytes());
    assert_event_error(&path, &bytes, "越过文件末尾");

    std::fs::remove_dir_all(&dir).expect("清理");
}

fn assert_event_error(path: &Path, bytes: &[u8], expected: &str) {
    std::fs::write(path, bytes).expect("写入坏文件");
    let err = Reader::open(path)
        .expect("打开不解析事件链")
        .events()
        .expect_err("损坏事件必须报错");
    assert!(
        matches!(
            err,
            Error::Mdf(mf4_rs::MdfError::BlockSerializationError(_))
        ),
        "{expected} 应报事件块错误：{err}"
    );
    let text = err.to_string();
    assert!(
        text.contains("事件块") && text.contains(expected),
        "{expected} 错误信息不完整：{text}"
    );
}

#[test]
#[cfg(feature = "asammdf-interop")]
fn asammdf_reads_our_events_and_writes_standard_events() {
    let dir = tmp_dir("asammdf-interop");
    let ours = dir.join("ours.mf4");
    let theirs = dir.join("theirs.mf4");
    write_recording(
        &ours,
        &[
            Event::marker(250_000, "manual-1")
                .with_comment("first")
                .with_cause(EVENT_CAUSE_USER),
            Event::marker(500_000, "fault-1").with_cause(EVENT_CAUSE_ERROR),
        ],
    );

    let script = r#"
import sys
from asammdf import MDF, Signal
from asammdf.blocks import v4_constants as v4c
from asammdf.blocks.v4_blocks import EventBlock
import numpy as np

source, target = sys.argv[1], sys.argv[2]
mdf = MDF(source)
assert list(mdf.get("time").timestamps) == [0.0, 0.25, 0.5]
assert list(mdf.get("engine_speed").samples) == [10.0, 20.5, -3.25]
assert mdf.get("engine_speed").unit == "rpm"
assert mdf.get("throttle").unit == "%"
assert list(mdf.get("throttle").timestamps) == [0.0, 0.25, 0.5]
assert list(mdf.get("throttle").samples) == [0.0, 12.5, 45.0]
assert len(mdf.events) == 2, len(mdf.events)
first, second = mdf.events
assert first.event_type == v4c.EVENT_TYPE_MARKER
assert first.sync_type == v4c.EVENT_SYNC_TYPE_S
assert first.range_type == v4c.EVENT_RANGE_TYPE_POINT
assert first.cause == v4c.EVENT_CAUSE_USER
assert first.name == "manual-1"
assert first.comment == "first"
assert abs(first.value - 0.25) < 1e-12, first.value
assert first.scopes == []
assert second.event_type == v4c.EVENT_TYPE_MARKER
assert second.sync_type == v4c.EVENT_SYNC_TYPE_S
assert second.range_type == v4c.EVENT_RANGE_TYPE_POINT
assert second.cause == v4c.EVENT_CAUSE_ERROR
assert second.name == "fault-1"
assert second.comment == ""
assert abs(second.value - 0.5) < 1e-12, second.value
mdf.close()

out = MDF(version="4.10")
out.append(
    [
        Signal(
            samples=np.array([1.0, 2.0]),
            timestamps=np.array([0.0, 0.5]),
            name="speed",
            unit="rpm",
        )
    ]
)
ev = EventBlock(
    event_type=v4c.EVENT_TYPE_MARKER,
    sync_type=v4c.EVENT_SYNC_TYPE_S,
    range_type=v4c.EVENT_RANGE_TYPE_POINT,
    cause=v4c.EVENT_CAUSE_SCRIPT,
    flags=0,
    sync_base=250000,
    sync_factor=1e-6,
)
ev.name = "script-1"
ev.comment = "from asammdf"
ev2 = EventBlock(
    event_type=v4c.EVENT_TYPE_TRIGGER,
    sync_type=v4c.EVENT_SYNC_TYPE_S,
    range_type=v4c.EVENT_RANGE_TYPE_POINT,
    cause=v4c.EVENT_CAUSE_TOOL,
    flags=0,
    sync_base=500000,
    sync_factor=1e-6,
)
ev2.name = "trigger-1"
out.events = [ev, ev2]
out.save(target, overwrite=True)
out.close()
"#;
    let cache = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tmp/uv-cache")
        .canonicalize()
        .unwrap_or_else(|_| {
            let fallback = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/uv-cache");
            std::fs::create_dir_all(&fallback).expect("uv 缓存目录可建");
            fallback
        });
    let output = Command::new("uv")
        .args([
            "run",
            "--no-project",
            "--with",
            "asammdf==8.8.32",
            "python",
            "-c",
            script,
        ])
        .arg(&ours)
        .arg(&theirs)
        .env("UV_CACHE_DIR", cache)
        .output()
        .expect("需要本机 uv 才能跑第三方互操作测试");
    assert!(
        output.status.success(),
        "asammdf 校验失败：\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let reader = Reader::open(&theirs).expect("asammdf 写出的文件必须可读");
    assert_eq!(reader.channel_names(), ["speed"]);
    assert_eq!(reader.unit("speed").expect("单位"), "rpm");
    assert_eq!(
        reader.rows().expect("行"),
        vec![
            openape_format_mf4::Row {
                timestamp_us: 0,
                values: vec![1.0],
            },
            openape_format_mf4::Row {
                timestamp_us: 500_000,
                values: vec![2.0],
            },
        ]
    );
    assert_eq!(
        reader.events().expect("第三方事件"),
        vec![
            Event::marker(250_000, "script-1")
                .with_comment("from asammdf")
                .with_cause(EVENT_CAUSE_SCRIPT),
            Event::marker(500_000, "trigger-1")
                .with_event_type(EVENT_TYPE_TRIGGER)
                .with_cause(EVENT_CAUSE_TOOL),
        ]
    );
    std::fs::remove_dir_all(&dir).expect("清理");
}
