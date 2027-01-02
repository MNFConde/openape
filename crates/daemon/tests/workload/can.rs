//! 压测里的独立 CAN 负载：内存生成含 100 个信号的真实 DBC，
//! 每拍更新经典 CAN 帧，经 `dbc_observer` 的实际绑定解码并逐值核验。

#![allow(clippy::expect_used)]

use std::fmt::Write as _;

use openape_bus::{CanFrame, CanId};
use openape_format_dbc::load_str;
use openape_session::DbcBinding;

/// 独立 CAN 信号总数。
pub const SIGNALS: usize = 100;

const SIGNALS_PER_MESSAGE: usize = 8;
const MESSAGE_COUNT: usize = SIGNALS.div_ceil(SIGNALS_PER_MESSAGE);
const FRAME_BYTES: usize = 8;
const FIRST_MESSAGE_ID: u16 = 0x200;
const FACTORS: [f64; 4] = [0.25, 0.5, 1.0, 2.0];

struct FrameLoad {
    frame: CanFrame,
    first_signal: usize,
    signal_count: usize,
}

/// 100 个 CAN 信号的独立解码负载。
pub struct CanLoad {
    binding: DbcBinding,
    frames: Vec<FrameLoad>,
    names: Vec<String>,
    pub values: [f64; SIGNALS],
}

impl CanLoad {
    /// 在内存中生成 DBC，并建立与 daemon 采集路径一致的真实 DBC 绑定。
    pub fn new() -> Self {
        let names = (0..SIGNALS).map(signal_name).collect::<Vec<_>>();
        let text = generate_dbc(&names);
        let database = load_str(&text).expect("内存 DBC 必须可解析");
        let binding = DbcBinding::all(&database).expect("内存 DBC 必须可绑定");
        assert_eq!(binding.len(), SIGNALS, "夹具必须绑定全部 100 个信号");

        for (index, bound) in binding.signals().enumerate() {
            assert_eq!(bound.id().get(), index, "绑定顺序必须与信号序号一致");
            assert_eq!(bound.signal_name(), names[index].as_str(), "信号名不能错位");
            let message_index = index / SIGNALS_PER_MESSAGE;
            let expected_id = FIRST_MESSAGE_ID + message_index as u16;
            assert_eq!(
                bound.can_id(),
                CanId::standard(expected_id).expect("测试报文 ID 必须在 11 位内"),
                "报文 ID 不能错位"
            );
        }

        let frames = (0..MESSAGE_COUNT)
            .map(|message_index| {
                let first_signal = message_index * SIGNALS_PER_MESSAGE;
                let signal_count = (SIGNALS - first_signal).min(SIGNALS_PER_MESSAGE);
                let id = FIRST_MESSAGE_ID + message_index as u16;
                let frame = CanFrame::new(
                    CanId::standard(id).expect("测试报文 ID 必须在 11 位内"),
                    vec![0; FRAME_BYTES],
                )
                .expect("8 字节帧合法");
                FrameLoad {
                    frame,
                    first_signal,
                    signal_count,
                }
            })
            .collect();

        Self {
            binding,
            frames,
            names,
            values: [0.; SIGNALS],
        }
    }

    /// 生成当前拍的 100 个信号值，经真实 DBC 解码核验后返回核验数量。
    pub fn tick(&mut self, tick: u64) -> usize {
        let Self {
            binding,
            frames,
            names,
            values,
        } = self;
        let mut verified = 0;

        for load in frames {
            for slot in 0..load.signal_count {
                let signal_index = load.first_signal + slot;
                load.frame.data[slot] = raw_for(tick, signal_index);
            }

            let mapped = binding
                .decode_frame(&load.frame)
                .expect("夹具帧长度应与 DBC 一致")
                .expect("夹具报文应已绑定");
            assert_eq!(
                mapped.len(),
                load.signal_count,
                "报文 {:#X} 必须解出全部信号",
                load.frame.id.raw()
            );

            for (slot, value) in mapped.iter().enumerate() {
                let signal_index = load.first_signal + slot;
                let raw = raw_for(tick, signal_index);
                let expected = f64::from(raw) * factor_for(signal_index) + offset_for(signal_index);
                assert_eq!(value.signal_id().get(), signal_index, "绑定编号不能错位");
                assert_eq!(
                    value.signal().signal_name(),
                    names[signal_index].as_str(),
                    "信号元数据不能错位"
                );
                assert_eq!(value.raw(), i64::from(raw), "原始位解码不一致");
                assert!(
                    (value.physical() - expected).abs() <= 1e-9,
                    "物理值不一致：期望 {expected}，实际 {}",
                    value.physical()
                );
                values[signal_index] = value.physical();
                verified += 1;
            }
        }

        assert_eq!(verified, SIGNALS, "必须核验全部 100 个 CAN 信号");
        verified
    }
}

impl Default for CanLoad {
    fn default() -> Self {
        Self::new()
    }
}

fn generate_dbc(names: &[String]) -> String {
    let mut text = String::with_capacity(4096);
    text.push_str("VERSION \"\"\nNS_ :\nBS_:\nBU_: ECU\n");
    for message_index in 0..MESSAGE_COUNT {
        let id = FIRST_MESSAGE_ID + message_index as u16;
        let first_signal = message_index * SIGNALS_PER_MESSAGE;
        let signal_count = (SIGNALS - first_signal).min(SIGNALS_PER_MESSAGE);
        writeln!(
            text,
            "BO_ {id} CanLoad{message_index:02}: {FRAME_BYTES} ECU"
        )
        .expect("写入内存字符串不会失败");
        for slot in 0..signal_count {
            let signal_index = first_signal + slot;
            let factor = factor_for(signal_index);
            let offset = offset_for(signal_index);
            let (start_bit, byte_order) = if signal_index.is_multiple_of(5) {
                (slot * 8 + 7, 0)
            } else {
                (slot * 8, 1)
            };
            writeln!(
                text,
                " SG_ {} : {start_bit}|8@{byte_order}+ ({factor},{offset}) [-1000|1000] \"u\" ECU",
                names[signal_index]
            )
            .expect("写入内存字符串不会失败");
        }
    }
    text
}

fn signal_name(index: usize) -> String {
    format!("CanLoadSignal{index:03}")
}

fn factor_for(index: usize) -> f64 {
    FACTORS[index % FACTORS.len()]
}

fn offset_for(index: usize) -> f64 {
    (index % 11) as f64 - 50.0
}

fn raw_for(tick: u64, signal_index: usize) -> u8 {
    let mixed = tick
        .wrapping_mul(131)
        .wrapping_add((signal_index as u64).wrapping_mul(29))
        ^ (tick >> 8);
    (mixed & 0xFF) as u8
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn new_binds_all_100_signals_in_13_frames() {
        let load = CanLoad::new();
        assert_eq!(load.binding.len(), SIGNALS);
        assert_eq!(load.frames.len(), MESSAGE_COUNT);
        assert_eq!(MESSAGE_COUNT, 13);
        assert_eq!(
            load.frames
                .iter()
                .map(|frame| frame.signal_count)
                .sum::<usize>(),
            SIGNALS
        );
        assert!(
            load.frames
                .iter()
                .all(|frame| frame.frame.data.len() == FRAME_BYTES)
        );

        let ids = load
            .binding
            .signals()
            .map(|signal| signal.measurement_id().as_str().to_owned())
            .collect::<BTreeSet<_>>();
        assert_eq!(ids.len(), SIGNALS, "100 个信号必须有独立观测 ID");
    }

    #[test]
    fn tick_verifies_every_value_and_returns_count() {
        let mut load = CanLoad::new();
        for tick in [0, 1, 2, 17, 255, 1_000_000, u64::MAX] {
            assert_eq!(load.tick(tick), SIGNALS);
        }
    }

    #[test]
    fn tick_changes_wire_values_between_calls() {
        let mut load = CanLoad::new();
        assert_eq!(load.tick(0), SIGNALS);
        let first = load.frames[0].frame.data.clone();
        assert_eq!(load.tick(1), SIGNALS);
        let second = load.frames[0].frame.data.clone();
        assert_ne!(first, second, "相邻拍必须产生不同的总线字节");
        assert!(first.iter().any(|byte| *byte != 0));
    }
}
