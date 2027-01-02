//! M9-03.14 可控时钟压力夹具：慢批、两倍突发、队满与恢复，逐条验证
//! 无状态只留最新批、有状态缺批暂停与安全重连点、控制意图不丢旧换新、
//! 无无限积压、无旧状态写回。
//!
//! 「可控时钟」＝逻辑时间由夹具显式推进（批号与 `time_us` 由场景排布），
//! 服务时机也由场景决定：夹具想在什么时候把批交给宿主执行，就在什么时候
//! 调 `service()`。唯一的真实时限（`deadline_us`）用真实算力耗掉——慢批脚本
//! 自己烧够时间，不用 `sleep` 当屏障。
//!
//! 输出：每场景一行 JSON（含判据与实测数），末行一行汇总。

// 夹具里的 expect 是"环境不对就退"的断言手段，不是生产路径。
#![allow(clippy::expect_used)]

use std::time::Instant;

use openape_script::engine::lua::LuaEngine;
use openape_script::host::{IntentGate, StepOutcome};
use openape_script::{BatchIn, HostConfig, Limits, LoadOptions, ScriptHost, StateValue};

/// 计数脚本：每拍状态加一，输出当前计数。
const COUNTER: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "n", physical = state.n } }, {}
end
"#;

/// 慢批脚本：按 `batch.seq` 当循环次数烧真实算力（夹具先把 seq 标定成目标耗时）。
const SLOW: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
  local n = batch.seq
  local s = 0
  local i = 1
  while i <= n do
    s = s + i
    i = i + 1
  end
  state.n = state.n + 1
  return { { key = "n", physical = state.n }, { key = "spin", physical = s % 1000000 } }, {}
end
"#;

/// 意图脚本：每拍声明两条事务意图。
const INTENTS: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "n", physical = state.n } },
         { { id = state.n * 2 - 1, address = 0x1000, data = "\x01\x02" },
           { id = state.n * 2, address = 0x1002, data = "\x03\x04" } }
end
"#;

fn host(stateful: bool, deadline_us: Option<u64>, max_intents: usize, budget: u64) -> ScriptHost {
    ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig {
            limits: Limits {
                step_instructions: budget,
                ..Limits::default()
            },
            period_us: 1_000,
            deadline_us,
            stateful,
            max_pending: 1,
            max_intents,
        },
        IntentGate::new(vec![(0x1000, 2), (0x1002, 2)]),
    )
}

fn counter_value(state: &[openape_script::StateEntry]) -> i64 {
    state
        .iter()
        .find(|entry| entry.key == "n")
        .map(|entry| match &entry.value {
            StateValue::Int(value) => *value,
            _ => -1,
        })
        .unwrap_or(-1)
}

fn batch(batch_no: u64, seq: u64, time_us: u64) -> BatchIn {
    let mut out = BatchIn::empty(batch_no, 0, 1, time_us);
    out.seq = seq;
    out
}

/// 标定：让慢批脚本的一拍真实耗时约等于 `target_us`。
fn calibrate_spin(target_us: u64) -> u64 {
    let mut host = host(false, None, 64, u64::MAX / 4);
    host.load(SLOW, &LoadOptions::default())
        .expect("慢批脚本编译");
    host.init("stress", 0, 2).expect("初始化");
    let probe = 200_000u64;
    host.submit(batch(1, probe, 0)).expect("入队");
    let started = Instant::now();
    let outcomes = host.service();
    let elapsed_us = started.elapsed().as_micros().max(1) as u64;
    assert!(
        matches!(outcomes.first(), Some(StepOutcome::Committed { .. })),
        "标定批必须跑完"
    );
    let spin = probe.saturating_mul(target_us).saturating_div(elapsed_us);
    spin.max(probe)
}

fn scenario_slow_batch(spin: u64) -> String {
    // 慢批：一拍的真实耗时远超宿主给的提交截止期 → 迟到结果丢弃、状态不前进。
    let mut host = host(false, Some(1_500), 64, u64::MAX / 4);
    host.load(SLOW, &LoadOptions::default()).expect("编译");
    host.init("stress", 0, 2).expect("初始化");
    host.submit(batch(1, spin, 0)).expect("入队");
    let started = Instant::now();
    let outcomes = host.service();
    let elapsed_us = started.elapsed().as_micros() as u64;
    let dropped = matches!(outcomes.first(), Some(StepOutcome::Dropped { .. }));
    let counters = host.counters().clone();
    // 状态没前进：慢批没留下自己的候选状态。
    let state_advanced = counter_value(&host.state().entries) > 0;
    let intents = host.take_intents().len();
    let ok =
        dropped && !state_advanced && intents == 0 && counters.late == 1 && counters.balanced();
    format!(
        "{{\"scenario\":\"slow_batch\",\"ok\":{},\"spin\":{},\"step_us\":{},\"deadline_us\":1500,\
         \"outcome\":\"{}\",\"late\":{},\"state_advanced\":{},\"intents\":{},\"balanced\":{}}}",
        ok,
        spin,
        elapsed_us,
        name_of(outcomes.first()),
        counters.late,
        state_advanced,
        intents,
        counters.balanced()
    )
}

fn scenario_queue_full() -> String {
    // 队满（无状态）：只留最新批，积压恒为 1，被换下的批计入 dropped。
    let mut host = host(false, None, 64, u64::MAX / 4);
    host.load(COUNTER, &LoadOptions::default()).expect("编译");
    host.init("stress", 0, 0).expect("初始化");
    for no in 1..=5u64 {
        host.submit(batch(no, no, no * 1_000)).expect("入队");
    }
    let peak = host.peak_pending();
    let outcomes = host.service();
    let committed = matches!(
        outcomes.first(),
        Some(StepOutcome::Committed { batch_no: 5, .. })
    );
    let counters = host.counters().clone();
    let n = counter_value(&host.state().entries);
    let ok = committed
        && peak == 1
        && counters.dropped == 4
        && counters.completed == 1
        && counters.balanced()
        && n == 1;
    format!(
        "{{\"scenario\":\"queue_full\",\"ok\":{},\"submitted\":5,\"peak_pending\":{},\
         \"dropped\":{},\"committed\":{},\"latest_kept\":{},\"state_n\":{},\"balanced\":{}}}",
        ok,
        peak,
        counters.dropped,
        counters.completed,
        committed,
        n,
        counters.balanced()
    )
}

fn scenario_burst_2x() -> String {
    // 两倍突发：每 10 拍里有一拍到达两批（一拍只能吃一批 → 前一批被换下）。
    let mut host = host(false, None, 64, u64::MAX / 4);
    host.load(COUNTER, &LoadOptions::default()).expect("编译");
    host.init("stress", 0, 0).expect("初始化");
    let ticks = 200u64;
    let mut submitted = 0u64;
    let mut peak = 0usize;
    let mut committed = 0u64;
    let mut dropped_ticks = 0u64;
    for tick in 0..ticks {
        let repeats = if tick % 10 == 0 { 2 } else { 1 };
        for _ in 0..repeats {
            submitted += 1;
            host.submit(batch(submitted, submitted, tick * 1_000))
                .expect("入队");
            peak = peak.max(host.pending_len());
        }
        for outcome in host.service() {
            if matches!(outcome, StepOutcome::Committed { .. }) {
                committed += 1;
            } else {
                dropped_ticks += 1;
            }
        }
    }
    let counters = host.counters().clone();
    let n = counter_value(&host.state().entries);
    // 被换下的批在 `submit` 里就算掉了，`service` 不会为它再出结果，
    // 所以"被换下"看宿主计数器的 dropped，不看结果条数。
    let ok = committed == ticks
        && dropped_ticks == 0
        && counters.dropped == submitted - ticks
        && peak == 1
        && counters.balanced()
        && n == ticks as i64;
    format!(
        "{{\"scenario\":\"burst_2x\",\"ok\":{},\"ticks\":{},\"submitted\":{},\"committed\":{},\
         \"replaced\":{},\"peak_pending\":{},\"state_n\":{},\"balanced\":{}}}",
        ok,
        ticks,
        submitted,
        committed,
        counters.dropped,
        peak,
        n,
        counters.balanced()
    )
}

fn scenario_stateful_gap() -> String {
    // 有状态缺批：暂停，不拿旧状态硬跑；安全重连点重建后继续，且不回写旧状态。
    let mut host = host(true, None, 64, u64::MAX / 4);
    host.load(COUNTER, &LoadOptions::default()).expect("编译");
    host.init("stress", 0, 0).expect("初始化");
    host.submit(batch(1, 1, 1_000)).expect("入队");
    let first = host.service();
    host.submit(batch(2, 2, 2_000)).expect("入队");
    let second = host.service();
    let both = matches!(
        first.first(),
        Some(StepOutcome::Committed { batch_no: 1, .. })
    ) && matches!(
        second.first(),
        Some(StepOutcome::Committed { batch_no: 2, .. })
    );
    let before_gap = host.state().entries.clone();

    // 缺批 3：直接送第 4 批。
    host.submit(batch(4, 4, 4_000)).expect("入队");
    let gap_outcome = host.service();
    let gap = match gap_outcome.first() {
        Some(StepOutcome::Paused { gap, .. }) => *gap,
        _ => 0,
    };
    let paused = host.paused();
    let after_gap = host.state().entries.clone();
    let state_frozen = counter_value(&before_gap) == counter_value(&after_gap);

    // 暂停期间再来一批也不许跑。
    host.submit(batch(5, 5, 5_000)).expect("入队");
    let still_paused = matches!(host.service().first(), Some(StepOutcome::Paused { .. }));

    // 安全重连点：按新批号重新 init，然后继续。
    host.resume_at_safe_point(0, 6).expect("安全重连点");
    let resumed_flag = !host.paused();
    host.submit(batch(6, 6, 6_000)).expect("入队");
    let resumed = matches!(
        host.service().first(),
        Some(StepOutcome::Committed { batch_no: 6, .. })
    );
    let n_after = counter_value(&host.state().entries);
    // 重建后状态是 init 出来的新值（1），不是把暂停前的 2 原样写回。
    let fresh_state = n_after == 1;
    let counters = host.counters().clone();
    let ok = both
        && gap >= 1
        && paused
        && state_frozen
        && still_paused
        && resumed_flag
        && resumed
        && fresh_state
        && counters.balanced();
    format!(
        "{{\"scenario\":\"stateful_gap\",\"ok\":{},\"first_two_committed\":{},\"gap\":{},\
         \"paused\":{},\"state_frozen\":{},\"paused_stays\":{},\"resumed\":{},\
         \"state_n_after_resume\":{},\"gaps\":{},\"balanced\":{}}}",
        ok,
        both,
        gap,
        paused,
        state_frozen,
        still_paused,
        resumed,
        n_after,
        counters.gaps,
        counters.balanced()
    )
}

fn scenario_intents() -> String {
    // 意图队列满：返回忙，旧意图一条不丢地被换下——不拿新意图覆盖旧意图。
    let mut host = host(false, None, 4, u64::MAX / 4);
    host.load(INTENTS, &LoadOptions::default()).expect("编译");
    host.init("stress", 0, 0).expect("初始化");
    host.submit(batch(1, 1, 1_000)).expect("入队");
    let first = host.service();
    host.submit(batch(2, 2, 2_000)).expect("入队");
    let second = host.service();
    let first_note = describe(first.first());
    let _ = second;
    let full = host.pending_intents();
    host.submit(batch(3, 3, 3_000)).expect("入队");
    let busy = matches!(host.service().first(), Some(StepOutcome::Busy { .. }));
    let still_full = host.pending_intents();
    let taken = host.take_intents();
    let ordered = taken
        .iter()
        .map(|(batch_no, intent)| (*batch_no, intent.id))
        .collect::<Vec<_>>();
    // 旧意图按批次顺序留着：1/2 批的四条。
    let kept_old = ordered == vec![(1, 1), (1, 2), (2, 3), (2, 4)];
    // 队列清空后新批正常接纳。
    host.submit(batch(4, 4, 4_000)).expect("入队");
    let accepted = matches!(host.service().first(), Some(StepOutcome::Committed { .. }));
    let next_pending = host.pending_intents();
    let counters = host.counters().clone();
    let ok = full == 4 && busy && still_full == 4 && kept_old && accepted && next_pending == 2;
    format!(
        "{{\"scenario\":\"intents\",\"ok\":{},\"max_intents\":4,\"pending_after_two\":{},\
         \"busy_on_third\":{},\"pending_while_busy\":{},\"kept_old_order\":{},\
         \"ids\":{:?},\"first_note\":\"{}\",\"accepted_after_drain\":{},\
         \"pending_after_drain\":{},\"balanced\":{}}}",
        ok,
        full,
        busy,
        still_full,
        kept_old,
        ordered,
        first_note,
        accepted,
        next_pending,
        counters.balanced()
    )
}

/// 结果摘要：拒收时带上稳定码与消息，方便定位。
fn describe(outcome: Option<&StepOutcome>) -> String {
    match outcome {
        Some(StepOutcome::Rejected { error, .. }) => {
            format!("rejected {} {}", error.code(), error.message())
        }
        Some(StepOutcome::Busy { error, .. }) => {
            format!("busy {} {}", error.code(), error.message())
        }
        Some(StepOutcome::Committed { out, .. }) => {
            format!("committed intents={}", out.intents.len())
        }
        other => name_of(other).to_owned(),
    }
}

fn name_of(outcome: Option<&StepOutcome>) -> &'static str {
    match outcome {
        Some(StepOutcome::Committed { .. }) => "committed",
        Some(StepOutcome::Rejected { .. }) => "rejected",
        Some(StepOutcome::Dropped { .. }) => "dropped",
        Some(StepOutcome::Paused { .. }) => "paused",
        Some(StepOutcome::Busy { .. }) => "busy",
        None => "none",
    }
}

fn main() {
    let spin = calibrate_spin(4_000);
    let lines = vec![
        scenario_slow_batch(spin),
        scenario_queue_full(),
        scenario_burst_2x(),
        scenario_stateful_gap(),
        scenario_intents(),
    ];
    let mut all_ok = true;
    for line in &lines {
        if line.contains("\"ok\":false") {
            all_ok = false;
        }
        println!("{line}");
    }
    println!(
        "{{\"scenario\":\"summary\",\"ok\":{},\"scenarios\":{},\"spin_calibrated\":{}}}",
        all_ok,
        lines.len(),
        spin
    );
    if !all_ok {
        std::process::exit(1);
    }
}
