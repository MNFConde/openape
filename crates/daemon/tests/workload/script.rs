//! 压测里的真实 openape-script Lua 处理夹具：每拍把 700 个信号的一行交给
//! 复用的 `ScriptHost`（同一份已装载、已初始化的 Lua 运行时）处理，并逐项
//! 核验实际输出与累计状态。

#![allow(clippy::expect_used)]

use openape_script::engine::lua::LuaEngine;
use openape_script::host::IntentGate;
use openape_script::{
    BatchIn, HostConfig, LoadOptions, ScriptHost, SignalIn, StateEntry, StateValue, StepOutcome,
};

/// 每行处理的信号数。
pub const SIGNALS: usize = 700;

/// 真实转接脚本：每拍把每个输入信号按 `physical * 0.5 + 3.0` 换算输出，
/// 并在状态里累计拍数、校验和与逻辑时间。
const SOURCE: &str = r#"
state_version = 1

function init(config)
  return { ticks = 0, checksum = 0.0, last_us = 0 }
end

function step(state, batch)
  local signals = batch.signals
  local outputs = {}
  local row_sum = 0.0
  for index = 1, #signals do
    local signal = signals[index]
    local physical = signal.physical * 0.5 + 3.0
    outputs[index] = { key = signal.key, physical = physical }
    row_sum = row_sum + physical
  end
  state.ticks = state.ticks + 1
  state.checksum = state.checksum + row_sum
  state.last_us = batch.time_us
  return outputs, {}
end
"#;

/// 700 信号一行的脚本处理夹具；构造时装载并初始化一次，之后每拍复用同一运行时。
pub struct ScriptLoad {
    host: ScriptHost,
    keys: Vec<String>,
    batch_no: u64,
    ticks: i64,
    expected_checksum: f64,
}

impl ScriptLoad {
    /// 构造夹具并装载脚本、初始化状态；运行时在后续 `tick` 间复用。
    pub fn new() -> Self {
        let mut host = ScriptHost::new(
            Box::new(LuaEngine::new()),
            HostConfig {
                period_us: 10_000,
                stateful: true,
                ..HostConfig::default()
            },
            IntentGate::default(),
        );
        host.load(SOURCE, &LoadOptions::default())
            .expect("压测脚本应能编译");
        host.init("stress-700", 0, SIGNALS as u32)
            .expect("压测脚本应能初始化");
        Self {
            host,
            keys: (0..SIGNALS)
                .map(|index| format!("sig_{index:03}"))
                .collect(),
            batch_no: 0,
            ticks: 0,
            expected_checksum: 0.0,
        }
    }

    /// 处理一行 700 个信号：入批、执行 Lua，并核验实际输出与累计状态，返回核验条数。
    pub fn tick(&mut self, time_us: u64, values: &[f64]) -> usize {
        assert_eq!(values.len(), SIGNALS, "每行必须是 700 个信号");
        let time_i64 = i64::try_from(time_us).expect("逻辑时间超出 i64");
        self.batch_no += 1;
        let mut batch = BatchIn::empty(self.batch_no, 0, 0, time_us);
        batch.signals = values
            .iter()
            .enumerate()
            .map(|(index, &value)| {
                assert!(value.is_finite(), "信号 {index} 非有限: {value}");
                SignalIn {
                    key: self.keys[index].clone(),
                    raw: (value * 1_000.0).round() as i64,
                    physical: value,
                }
            })
            .collect();
        self.host.submit(batch).expect("压测批应能入队");
        let mut outcomes = self.host.service();
        let outcome = outcomes.pop().expect("压测批应有结果");
        assert!(outcomes.is_empty(), "一批只应产生一个结果");
        let out = match outcome {
            StepOutcome::Committed { batch_no, out, .. } => {
                assert_eq!(batch_no, self.batch_no, "结果批号不符");
                out
            }
            other => panic!("压测批未提交: {other:?}"),
        };
        assert_eq!(out.outputs.len(), SIGNALS, "输出信号条数不符");
        assert!(out.intents.is_empty(), "压测脚本不应产生事务意图");

        let mut row_sum = 0.0;
        for (index, (out, &value)) in out.outputs.iter().zip(values).enumerate() {
            assert_eq!(out.key, self.keys[index], "第 {index} 个输出键不符");
            let expected = value * 0.5 + 3.0;
            let tolerance = expected.abs().max(1.0) * 1e-12;
            assert!(
                (out.physical - expected).abs() <= tolerance,
                "第 {index} 个输出物理值不符：期望 {expected}，实测 {}",
                out.physical
            );
            row_sum += expected;
        }
        self.ticks += 1;
        self.expected_checksum += row_sum;

        assert_eq!(
            state_int(&out.state, "ticks"),
            self.ticks,
            "状态 ticks 不符"
        );
        assert_eq!(
            state_int(&out.state, "last_us"),
            time_i64,
            "状态 last_us 不符"
        );
        let checksum = state_float(&out.state, "checksum");
        assert!(
            (checksum - self.expected_checksum).abs()
                <= self.expected_checksum.abs().max(1.0) * 1e-9,
            "状态 checksum 不符：期望 {}，实测 {checksum}",
            self.expected_checksum
        );
        let counters = self.host.counters();
        assert!(counters.balanced(), "阶段计数不平衡: {counters:?}");
        assert_eq!(counters.completed, self.batch_no, "提交批数不符");
        assert_eq!(self.host.pending_intents(), 0, "不应有未决意图");
        SIGNALS
    }
}

impl Default for ScriptLoad {
    fn default() -> Self {
        Self::new()
    }
}

fn state_int(entries: &[StateEntry], key: &str) -> i64 {
    match entries
        .iter()
        .find(|entry| entry.key == key)
        .map(|entry| &entry.value)
    {
        Some(StateValue::Int(value)) => *value,
        other => panic!("状态 {key} 不是整数: {other:?}"),
    }
}

fn state_float(entries: &[StateEntry], key: &str) -> f64 {
    match entries
        .iter()
        .find(|entry| entry.key == key)
        .map(|entry| &entry.value)
    {
        Some(StateValue::Float(value)) => *value,
        other => panic!("状态 {key} 不是浮点: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processes_700_signal_rows_and_reuses_runtime() {
        let mut load = ScriptLoad::new();
        let row: Vec<f64> = (0..SIGNALS)
            .map(|index| index as f64 * 0.25 - 10.0)
            .collect();
        assert_eq!(load.tick(1_000, &row), SIGNALS);
        assert_eq!(load.tick(2_000, &row), SIGNALS);
        let counters = load.host.counters();
        assert_eq!(counters.received, 2);
        assert_eq!(counters.completed, 2);
        assert!(counters.balanced());
        assert_eq!(state_int(&load.host.state().entries, "ticks"), 2);
        assert_eq!(state_int(&load.host.state().entries, "last_us"), 2_000);
        let expected: f64 = row.iter().map(|value| value * 0.5 + 3.0).sum::<f64>() * 2.0;
        assert!(
            (state_float(&load.host.state().entries, "checksum") - expected).abs() <= 1e-6,
            "状态 checksum 应累计两行"
        );
    }
}
