//! M9-03.10/11 确定性三档基准：一轮一个进程，输出一行 JSON。
//!
//! 三档口径（与 todo M9-03.10 一致）：
//!
//! | 档 | 每拍信号 | 逻辑间隔 | 目标拍率 | 备注 |
//! |---|---|---|---|---|
//! | bench | 96 | 1 ms | 1000 拍/秒 | 只用于候选与后端的横向比较 |
//! | real | 650 | 10 ms | 100 拍/秒 | 另单列 25 个标定量批量写事务 |
//! | pressure | 650 | 1 ms | 1000 拍/秒 | 叠加两倍突发 |
//!
//! 每批都核全量输入、输出与末状态（错漏计数必须为 0），排空后对账。逻辑时间
//! 由批号推进，不等墙钟；延迟按升序第 ceil(p×N) 项取 p50/p99，样本里不删慢拍。

// 基准示例里的 expect 是参数或环境不对就退出的断言手段，不是生产路径。
#![allow(clippy::expect_used)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use openape_script::cache::{ArtifactCache, CacheKey, sha256_hex};
use openape_script::engine::lua::LuaEngine;
use openape_script::host::IntentGate;
use openape_script::rustref::{baseline_buffer, baseline_step};
use openape_script::supervisor::{WorkerConfig, WorkerEngine};
use openape_script::{
    BatchIn, Engine, HostConfig, Limits, LoadOptions, ScriptHost, SignalIn, StepOutcome, TxIntent,
};

/// 基准脚本：解析宿主给的逻辑信号，按复用条件求和，回一个输出与一个状态。
const BENCH_SCRIPT: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
  local sel = batch.seq % 4
  local signals = batch.signals
  local sum = 0.0
  local i = 1
  while i <= #signals do
    local raw = signals[i].raw
    if (raw & 0xff) == sel then
      sum = sum + raw * 0.5 + 3.0
    end
    i = i + 1
  end
  state.n = state.n + 1
  return { { key = "sum", physical = sum } }, {}
end
"#;

/// 批量写脚本：一拍里发 25 条声明过的事务意图（模拟标定量批量写事务）。
const BATCH_WRITE_SCRIPT: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  local intents = {}
  for i = 1, 25 do
    intents[i] = { id = i, address = 0x1000 + (i - 1) * 2, data = "\x01\x02" }
  end
  return { { key = "wrote", physical = state.n } }, intents
end
"#;

struct Args {
    tier: String,
    frame: bool,
    engine: String,
    ticks: usize,
    warmup_ms: u64,
    cache_dir: Option<PathBuf>,
    worker: PathBuf,
    batch_writes: usize,
}

fn parse_args() -> Args {
    let mut args = Args {
        tier: "bench".to_owned(),
        frame: false,
        engine: "inproc".to_owned(),
        ticks: 10_000,
        warmup_ms: 2_000,
        cache_dir: None,
        worker: PathBuf::from("openape-script-worker"),
        batch_writes: 0,
    };
    let argv: Vec<String> = std::env::args().collect();
    let mut index = 1;
    while index < argv.len() {
        match argv[index].as_str() {
            "--tier" => {
                args.tier = argv[index + 1].clone();
                index += 1;
            }
            "--frame" => args.frame = true,
            "--engine" => {
                args.engine = argv[index + 1].clone();
                index += 1;
            }
            "--ticks" => {
                args.ticks = argv[index + 1].parse().expect("ticks");
                index += 1;
            }
            "--warmup-ms" => {
                args.warmup_ms = argv[index + 1].parse().expect("warmup-ms");
                index += 1;
            }
            "--cache-dir" => {
                args.cache_dir = Some(PathBuf::from(&argv[index + 1]));
                index += 1;
            }
            "--worker" => {
                args.worker = PathBuf::from(&argv[index + 1]);
                index += 1;
            }
            "--batch-writes" => {
                args.batch_writes = argv[index + 1].parse().expect("batch-writes");
                index += 1;
            }
            other => panic!("未知参数 {other}"),
        }
        index += 1;
    }
    args
}

fn tier_of(name: &str) -> (usize, u64, f64) {
    match name {
        "bench" => (96, 1_000, 1_000.0),
        "real" => (650, 10_000, 100.0),
        "pressure" => (650, 1_000, 1_000.0),
        other => panic!("未知档位 {other}"),
    }
}

fn main() {
    let args = parse_args();
    let (signals, period_us, target_tps) = tier_of(&args.tier);
    let per_call = if args.frame { 1 } else { signals };

    // 引擎：进程内或经受限工作进程。
    let engine: Box<dyn Engine> = if args.engine == "worker" {
        Box::new(WorkerEngine::new(WorkerConfig::new(args.worker.clone())))
    } else {
        Box::new(LuaEngine::new())
    };
    let gate = IntentGate::new(vec![(0x2000, 2)]);
    let host_config = HostConfig {
        limits: Limits::default(),
        period_us,
        deadline_us: None,
        stateful: false,
        max_pending: 1,
        max_intents: 4096,
    };
    let mut host = ScriptHost::new(engine, host_config, gate);

    let options = LoadOptions::default();
    let cold_start = Instant::now();
    let cache_state = if let Some(dir) = &args.cache_dir {
        let cache = ArtifactCache::open(dir).expect("打开缓存");
        let key = CacheKey {
            source_digest: sha256_hex(BENCH_SCRIPT.as_bytes()),
            options_digest: sha256_hex(
                &openape_script::wire::encode_options(&options).expect("选项"),
            ),
            engine_version: openape_script::engine::lua::VERSION.to_owned(),
            abi: openape_script::ABI_VERSION,
            target: openape_script::engine::target_tag().to_owned(),
            mapping_digest: sha256_hex(format!("{}-{signals}", args.tier).as_bytes()),
        };
        let hit = cache.lookup(&key).is_some();
        match cache.compile(&key, BENCH_SCRIPT, &options, &mut LuaEngine::new()) {
            Ok(compiled) => {
                host.install(compiled);
                if hit { "hit" } else { "miss" }
            }
            Err(error) => panic!("缓存编译失败：{error}"),
        }
    } else {
        host.load(BENCH_SCRIPT, &options).expect("编译失败");
        "none"
    };
    host.init("bench", 0, signals as u32).expect("初始化失败");
    let cold_start_elapsed = cold_start.elapsed();
    let compile_us = cold_start_elapsed.as_micros() as u64;

    // 预热：按逻辑拍推进到预热时长。
    let warm_start = Instant::now();
    let mut warm_batch = 0u64;
    while warm_start.elapsed() < Duration::from_millis(args.warmup_ms) {
        warm_batch += 1;
        run_tick(&mut host, warm_batch, 0, signals, per_call, period_us);
    }

    // 测量区。压力档叠加两倍突发（M9-03.14）：每 200 拍里有 20 拍按 2000 拍/秒到达，
    // 即那一拍要吃掉两批；突发拍与常速拍共用同一份延迟样本，突发拍另存一份看尾部。
    let burst_enabled = args.tier == "pressure";
    let mut latencies: Vec<u64> = Vec::with_capacity(args.ticks + 256);
    let mut burst_latencies: Vec<u64> = Vec::new();
    let mut burst_ticks = 0u64;
    let mut ticks_run = 0u64;
    let mut mismatches = 0u64;
    let mut checked = 0u64;
    let mut outputs_total = 0u64;
    let cpu_before = cpu_seconds();
    let measured = Instant::now();
    let base_batch = warm_batch;
    let mut batch_cursor = base_batch;
    for tick in 0..args.ticks as u64 {
        let in_burst = burst_enabled && (tick % 200) < 20;
        let repeats = if in_burst { 2u64 } else { 1u64 };
        let mut tick_latency = 0u64;
        for _ in 0..repeats {
            batch_cursor += 1;
            let outcome = run_tick(&mut host, batch_cursor, 0, signals, per_call, period_us);
            tick_latency += outcome.0;
            if outcome.2 > 0 {
                mismatches += 1;
            }
            checked += outcome.3;
            outputs_total += outcome.1;
        }
        latencies.push(tick_latency);
        if in_burst {
            burst_latencies.push(tick_latency);
            burst_ticks += 1;
        }
        ticks_run += repeats;
    }
    // 排空：宿主队列里不应残留待处理批。
    let drained = host.service().is_empty() && host.counters().balanced();
    let wall = measured.elapsed();
    let cpu_used = cpu_seconds() - cpu_before;

    // 批量写事务单列（不进每拍吞吐）。
    let mut write_latencies: Vec<u64> = Vec::new();
    let mut write_failures = 0u64;
    if args.batch_writes > 0 {
        let mut writer = ScriptHost::new(
            Box::new(LuaEngine::new()),
            HostConfig {
                limits: Limits::default(),
                period_us,
                deadline_us: None,
                stateful: false,
                max_pending: 1,
                max_intents: 4096,
            },
            IntentGate::new(
                (1..=25)
                    .map(|i| (0x1000 + (i - 1) * 2, 2))
                    .collect::<Vec<_>>(),
            ),
        );
        writer
            .load(BATCH_WRITE_SCRIPT, &LoadOptions::default())
            .expect("批量写脚本编译失败");
        writer.init("bench-writes", 0, 0).expect("初始化失败");
        for round in 0..args.batch_writes as u64 {
            let started = Instant::now();
            writer
                .submit(BatchIn::empty(round + 1, 0, 1, (round + 1) * period_us))
                .expect("入队");
            let outcomes = writer.service();
            write_latencies.push(started.elapsed().as_micros() as u64);
            match &outcomes[0] {
                StepOutcome::Committed { out, .. } => {
                    if out.intents.len() != 25 {
                        write_failures += 1;
                    }
                }
                _ => write_failures += 1,
            }
            let _ = writer.take_intents();
        }
    }

    // Rust 对照：同一拍的输入直接算一遍，给出每拍耗时基线。
    let baseline_input = baseline_buffer(signals, 0);
    let baseline_start = Instant::now();
    let mut baseline_sum = 0.0;
    for tick in 0..args.ticks as u64 {
        baseline_sum += std::hint::black_box(baseline_step(&baseline_input, tick));
    }
    let baseline_us = baseline_start.elapsed().as_micros() as f64 / args.ticks as f64;
    let _ = baseline_sum;

    latencies.sort_unstable();
    burst_latencies.sort_unstable();
    write_latencies.sort_unstable();
    let p50 = quantile(&latencies, 0.5);
    let p99 = quantile(&latencies, 0.99);
    let max = latencies.last().copied().unwrap_or(0);
    let throughput = ticks_run as f64 / wall.as_secs_f64();
    // 突发档的目标拍率就是排出来的实际到达率（平均 1100 拍/秒），不然余量会虚高。
    let scheduled_tps = target_tps * ticks_run as f64 / args.ticks as f64;
    let margin = throughput / scheduled_tps - 1.0;
    let cross_ticks = latencies.iter().filter(|&&v| v > period_us).count();
    let burst_cross = burst_latencies.iter().filter(|&&v| v > period_us).count();
    let counters = host.counters().clone();

    println!(
        concat!(
            "{{\"tier\":\"{}\",\"mode\":\"{}\",\"engine\":\"{}\",\"signals\":{},\"per_call\":{},",
            "\"ticks\":{},\"period_us\":{},\"warmup_ms\":{},\"cache\":\"{}\",\"compile_us\":{},",
            "\"cold_start_ms\":{:.3},\"wall_ms\":{:.3},\"throughput_tps\":{:.3},",
            "\"target_tps\":{:.1},\"margin\":{:.4},\"p50_us\":{},\"p99_us\":{},\"max_us\":{},",
            "\"cross_tick_ratio\":{:.6},\"cross_ticks\":{},\"queue_peak\":{},\"cpu_percent\":{:.2},",
            "\"rss_peak_kb\":{},\"batches\":{},\"outputs\":{},\"checked\":{},\"mismatches\":{},",
            "\"drained\":{},\"counters\":{},\"scheduled_tps\":{:.1},\"ticks_run\":{},",
            "\"burst\":{{\"enabled\":{},\"ticks\":{},\"extra_batches\":{},\"p50_us\":{},",
            "\"p99_us\":{},\"max_us\":{},\"cross_ticks\":{}}},",
            "\"batch_write\":{{\"count\":{},\"p50_us\":{},",
            "\"p99_us\":{},\"max_us\":{},\"failures\":{},\"retries\":0}},",
            "\"rust_baseline_us_per_tick\":{:.3},\"worker_version\":\"{}\"}}"
        ),
        args.tier,
        if args.frame { "frame" } else { "batch" },
        args.engine,
        signals,
        per_call,
        args.ticks,
        period_us,
        args.warmup_ms,
        cache_state,
        compile_us,
        cold_start_elapsed.as_secs_f64() * 1000.0,
        wall.as_secs_f64() * 1000.0,
        throughput,
        target_tps,
        margin,
        p50,
        p99,
        max,
        cross_ticks as f64 / args.ticks as f64,
        cross_ticks,
        host.peak_pending(),
        cpu_used / wall.as_secs_f64() * 100.0,
        peak_rss_kb(),
        ticks_run,
        outputs_total,
        checked,
        mismatches,
        drained,
        counters.to_json(),
        scheduled_tps,
        ticks_run,
        burst_enabled,
        burst_ticks,
        ticks_run - args.ticks as u64,
        quantile(&burst_latencies, 0.5),
        quantile(&burst_latencies, 0.99),
        burst_latencies.last().copied().unwrap_or(0),
        burst_cross,
        write_latencies.len(),
        quantile(&write_latencies, 0.5),
        quantile(&write_latencies, 0.99),
        write_latencies.last().copied().unwrap_or(0),
        write_failures,
        baseline_us,
        openape_script::engine::lua::VERSION,
    );
}

/// 跑一拍：返回（耗时微秒，输出条数，错漏数，核对条数）。
fn run_tick(
    host: &mut ScriptHost,
    batch_no: u64,
    generation: u64,
    signals: usize,
    per_call: usize,
    period_us: u64,
) -> (u64, u64, u64, u64) {
    let buffer = baseline_buffer(signals, batch_no);
    let mut mismatches = 0u64;
    let mut checked = 0u64;
    let mut outputs = 0u64;
    let started = Instant::now();
    let chunks = signals.div_ceil(per_call);
    for chunk in 0..chunks {
        let from = chunk * per_call;
        let to = (from + per_call).min(signals);
        let expected = baseline_step(&buffer[from * 2..to * 2], batch_no);
        let mut inputs = Vec::with_capacity(to - from);
        for index in from..to {
            let raw = u16::from_le_bytes([buffer[index * 2], buffer[index * 2 + 1]]);
            inputs.push(SignalIn {
                key: format!("s{}", index % 64),
                raw: i64::from(raw),
                physical: f64::from(raw) * 0.5 + 3.0,
            });
        }
        let batch = BatchIn {
            batch_no: batch_no * 1000 + chunk as u64 + 1,
            generation,
            epoch: 1,
            time_us: batch_no * period_us,
            seq: batch_no,
            frames: Vec::new(),
            dtos: Vec::new(),
            signals: inputs,
        };
        host.submit(batch).expect("入队失败");
        let outcomes = host.service();
        match &outcomes[0] {
            StepOutcome::Committed { out, .. } => {
                outputs += out.outputs.len() as u64;
                checked += 1;
                // 每块都核对校验和：整拍模式核一拍，逐帧模式核每一帧。
                match out.outputs.first() {
                    Some(sum) if (sum.physical - expected).abs() <= 1e-6 => {}
                    _ => mismatches += 1,
                }
            }
            _ => mismatches += 1,
        }
    }
    (
        started.elapsed().as_micros() as u64,
        outputs,
        mismatches,
        checked,
    )
}

fn quantile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let index = (p * sorted.len() as f64).ceil() as usize;
    let index = index.clamp(1, sorted.len()) - 1;
    sorted[index]
}

#[cfg(target_os = "linux")]
fn cpu_seconds() -> f64 {
    let text = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let after = text
        .rfind(')')
        .map(|index| &text[index + 2..])
        .unwrap_or("");
    let fields: Vec<&str> = after.split_whitespace().collect();
    let utime: f64 = fields.get(11).and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let stime: f64 = fields.get(12).and_then(|v| v.parse().ok()).unwrap_or(0.0);
    (utime + stime) / 100.0
}

/// Windows：取 `.NET` 的 `TotalProcessorTime`。之前这里恒返回 0，等于把"没测到"
/// 写成"CPU 占 0%"，所以改成真取——取不到才回 0，并在 docs/17 里按未测登记。
#[cfg(not(target_os = "linux"))]
fn cpu_seconds() -> f64 {
    let pid = std::process::id();
    let script = format!(
        "$t=(Get-Process -Id {pid}).TotalProcessorTime.TotalSeconds;\
         [Console]::Out.Write([string]::Format([System.Globalization.CultureInfo]::InvariantCulture,'{{0:F3}}',$t))"
    );
    std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .ok()
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<f64>()
                .ok()
        })
        .unwrap_or(0.0)
}

#[cfg(target_os = "linux")]
fn peak_rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("VmHWM:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(0)
}

#[cfg(not(target_os = "linux"))]
fn peak_rss_kb() -> u64 {
    let pid = std::process::id();
    let script = format!("(Get-Process -Id {pid}).PeakWorkingSet64");
    std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
        .map(|bytes| bytes / 1024)
        .unwrap_or(0)
}

#[allow(dead_code)]
fn unused(_: TxIntent) {}
