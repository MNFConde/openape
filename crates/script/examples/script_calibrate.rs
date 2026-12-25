//! M9-03.09 资源标定夹具：一轮一个进程，输出一行 JSON。
//!
//! 模式（`--mode`）：
//!
//! | 模式 | 量什么 |
//! |---|---|
//! | `empty` | 空进程（只起工作进程、跑一拍最小脚本） |
//! | `cold` | 冷编译（空缓存 → 编译角色进程 + 运行角色进程） |
//! | `warm` | 缓存命中 + `init` + 预热 |
//! | `steady` | 稳态：预热后固定拍数的延迟与内存 |
//! | `coexist` | 新旧实例并存（两个运行进程同时在跑，再换版） |
//! | `limit` | 资源硬上限：预算超限拒绝、看门狗超时、进程回收后宿主继续服务 |
//!
//! 进程树峰值 RSS：Linux 扫 `/proc` 的父子关系累加 `VmHWM`；Windows 走 PowerShell
//! 的 `Win32_Process`（`PeakWorkingSetSize`）。两条路都真取，取不到就报 0 并在
//! JSON 里写明 `rss_source`，不把"没量到"写成"很小"。

// 夹具里的 expect 是"环境不对就退"的断言手段，不是生产路径。
#![allow(clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use openape_script::cache::{ArtifactCache, CacheKey, sha256_hex};
use openape_script::engine::lua::LuaEngine;
use openape_script::host::{IntentGate, StepOutcome};
use openape_script::rustref::baseline_buffer;
use openape_script::supervisor::{WorkerConfig, WorkerEngine};
use openape_script::{
    BatchIn, Code, Engine, HostConfig, Limits, LoadOptions, ScriptHost, SignalIn,
};

/// 标定脚本：解析逻辑信号，按复用条件求和（与三档基准同一形状）。
const CALIBRATE_SCRIPT: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
  local sel = batch.seq % 4
  local signals = batch.signals
  local sum = 0.0
  local i = 1
  while i <= #signals do
    local raw = signals[i].raw
    if (raw & 0xff) == sel then sum = sum + raw * 0.5 + 3.0 end
    i = i + 1
  end
  state.n = state.n + 1
  return { { key = "sum", physical = sum } }, {}
end
"#;

/// 换版用的第二份脚本（形状一样、内容不同 → 不同制品摘要）。
const CALIBRATE_SCRIPT_V2: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
  local sel = batch.seq % 4
  local signals = batch.signals
  local sum = 0.0
  local i = 1
  while i <= #signals do
    local raw = signals[i].raw
    if (raw & 0xff) == sel then sum = sum + raw * 0.5 + 4.0 end
    i = i + 1
  end
  state.n = state.n + 1
  return { { key = "sum", physical = sum } }, {}
end
"#;

/// 空转脚本：只为量"起进程"本身的成本。
const EMPTY_SCRIPT: &str = r#"
function init(config) return {} end
function step(state, batch) return { { key = "k", physical = 0 } }, {} end
"#;

/// 无限循环：练看门狗（这一步不分配内存，撞不到内存上限）。
const SPIN_SCRIPT: &str = r#"
function init() return {} end
function step(state, batch)
  local n = 0
  while true do n = n + 1 end
end
"#;

struct Args {
    mode: String,
    worker: PathBuf,
    ticks: usize,
    warmup_ms: u64,
    cache_dir: Option<PathBuf>,
    signals: usize,
}

fn parse_args() -> Args {
    let mut args = Args {
        mode: "empty".to_owned(),
        worker: PathBuf::from("openape-script-worker"),
        ticks: 1_000,
        warmup_ms: 2_000,
        cache_dir: None,
        signals: 96,
    };
    let argv: Vec<String> = std::env::args().collect();
    let mut index = 1;
    while index < argv.len() {
        match argv[index].as_str() {
            "--mode" => {
                args.mode = argv[index + 1].clone();
                index += 1;
            }
            "--worker" => {
                args.worker = PathBuf::from(&argv[index + 1]);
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
            "--signals" => {
                args.signals = argv[index + 1].parse().expect("signals");
                index += 1;
            }
            "--cache-dir" => {
                args.cache_dir = Some(PathBuf::from(&argv[index + 1]));
                index += 1;
            }
            other => panic!("未知参数 {other}"),
        }
        index += 1;
    }
    args
}

fn host_of(worker: &Path, watchdog: Duration, limits: Limits) -> ScriptHost {
    ScriptHost::new(
        Box::new(WorkerEngine::new(
            WorkerConfig::new(worker.to_path_buf()).with_watchdog(watchdog),
        )),
        HostConfig {
            limits,
            period_us: 1_000,
            deadline_us: None,
            stateful: false,
            max_pending: 1,
            max_intents: 4096,
        },
        IntentGate::new(vec![(0x2000, 2)]),
    )
}

fn key_for(source: &str, signals: usize, tag: &str) -> CacheKey {
    let options = LoadOptions::default();
    CacheKey {
        source_digest: sha256_hex(source.as_bytes()),
        options_digest: sha256_hex(&openape_script::wire::encode_options(&options).expect("选项")),
        engine_version: openape_script::engine::lua::VERSION.to_owned(),
        abi: openape_script::ABI_VERSION,
        target: openape_script::engine::target_tag().to_owned(),
        mapping_digest: sha256_hex(format!("{tag}-{signals}").as_bytes()),
    }
}

/// 跑一拍：返回耗时微秒。
fn tick(host: &mut ScriptHost, batch_no: u64, generation: u64, signals: usize) -> u64 {
    let buffer = baseline_buffer(signals, batch_no);
    let mut inputs = Vec::with_capacity(signals);
    for index in 0..signals {
        let raw = u16::from_le_bytes([buffer[index * 2], buffer[index * 2 + 1]]);
        inputs.push(SignalIn {
            key: format!("s{}", index % 64),
            raw: i64::from(raw),
            physical: f64::from(raw) * 0.5 + 3.0,
        });
    }
    let batch = BatchIn {
        batch_no,
        generation,
        epoch: 1,
        time_us: batch_no * 1_000,
        seq: batch_no,
        frames: Vec::new(),
        dtos: Vec::new(),
        signals: inputs,
    };
    let started = Instant::now();
    host.submit(batch).expect("入队失败");
    let outcomes = host.service();
    let elapsed = started.elapsed().as_micros() as u64;
    assert!(
        matches!(outcomes.first(), Some(StepOutcome::Committed { .. })),
        "标定拍必须成功提交"
    );
    elapsed
}

/// 预热：按逻辑拍推进到给定墙钟时长，返回预热拍数。
fn warmup(
    host: &mut ScriptHost,
    signals: usize,
    warmup_ms: u64,
    generation: u64,
    cursor: &mut u64,
) -> u64 {
    let started = Instant::now();
    let mut batches = 0u64;
    while started.elapsed() < Duration::from_millis(warmup_ms) {
        *cursor += 1;
        batches += 1;
        tick(host, *cursor, generation, signals);
    }
    batches
}

fn quantile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let index = (p * sorted.len() as f64).ceil() as usize;
    sorted[index.clamp(1, sorted.len()) - 1]
}

fn main() {
    let args = parse_args();
    let started = Instant::now();
    match args.mode.as_str() {
        "empty" => mode_empty(&args, started),
        "limit" => mode_limit(&args, started),
        "coexist" => mode_coexist(&args, started),
        "cold" | "warm" | "steady" => mode_loaded(&args, started),
        other => panic!("未知模式 {other}"),
    }
}

/// 空进程：起工作进程 + 一条最小脚本，量最低开销。
fn mode_empty(args: &Args, started: Instant) {
    let mut host = host_of(&args.worker, Duration::from_secs(5), Limits::default());
    let load_started = Instant::now();
    host.load(EMPTY_SCRIPT, &LoadOptions::default())
        .expect("空脚本编译");
    host.init("empty", 0, 0).expect("初始化");
    let _ = tick(&mut host, 1, 0, 1);
    let load_us = load_started.elapsed().as_micros() as u64;
    let (source, hwm, cur, procs) = tree_rss();
    println!(
        "{{\"mode\":\"empty\",\"ok\":true,\"total_ms\":{:.3},\"load_us\":{},\"rss_source\":\"{}\",\
         \"tree_peak_rss_kb\":{},\"tree_rss_kb\":{},\"tree_procs\":{}}}",
        started.elapsed().as_secs_f64() * 1000.0,
        load_us,
        source,
        hwm,
        cur,
        procs
    );
}

/// 冷编译 / 缓存命中 / 稳态：装载（或命中缓存）→ init → 预热 → 测量。
fn mode_loaded(args: &Args, started: Instant) {
    let mut host = host_of(&args.worker, Duration::from_secs(5), Limits::default());
    let options = LoadOptions::default();
    let cache_dir = args
        .cache_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("openape-calibrate-cache"));
    let cache = ArtifactCache::open(&cache_dir).expect("打开缓存目录");
    let key = key_for(CALIBRATE_SCRIPT, args.signals, "calibrate");
    let hit = cache.lookup(&key).is_some();
    let mut compile_engine = LuaEngine::new();
    let compiled = cache
        .compile(&key, CALIBRATE_SCRIPT, &options, &mut compile_engine)
        .expect("编译失败");
    host.install(compiled);
    host.init("calibrate", 0, args.signals as u32)
        .expect("初始化失败");
    let load_us = started.elapsed().as_micros() as u64;

    let warm_started = Instant::now();
    let mut cursor = 0u64;
    let warm_batches = warmup(&mut host, args.signals, args.warmup_ms, 0, &mut cursor);
    let warm_us = warm_started.elapsed().as_micros() as u64;

    let mut latencies = Vec::with_capacity(args.ticks);
    let measure_started = Instant::now();
    for _ in 0..args.ticks {
        cursor += 1;
        latencies.push(tick(&mut host, cursor, 0, args.signals));
    }
    let measure_us = measure_started.elapsed().as_micros() as u64;
    latencies.sort_unstable();
    let (source, hwm, cur, procs) = tree_rss();
    println!(
        "{{\"mode\":\"{}\",\"ok\":true,\"signals\":{},\"cache_hit\":{},\"ticks\":{},\
         \"load_us\":{},\"warm_batches\":{},\"warm_us\":{},\"measure_us\":{},\
         \"latency_p50_us\":{},\"latency_p99_us\":{},\"latency_max_us\":{},\
         \"rss_source\":\"{}\",\"tree_peak_rss_kb\":{},\"tree_rss_kb\":{},\"tree_procs\":{},\
         \"counters\":{}}}",
        args.mode,
        args.signals,
        hit,
        args.ticks,
        load_us,
        warm_batches,
        warm_us,
        measure_us,
        quantile(&latencies, 0.5),
        quantile(&latencies, 0.99),
        latencies.last().copied().unwrap_or(0),
        source,
        hwm,
        cur,
        procs,
        host.counters().to_json()
    );
}

/// 新旧实例并存：两个宿主各自一个运行进程同时在跑，然后第一台换到新版本。
fn mode_coexist(args: &Args, started: Instant) {
    let options = LoadOptions::default();
    let cache_dir = args
        .cache_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("openape-calibrate-cache"));
    let cache = ArtifactCache::open(&cache_dir).expect("打开缓存目录");
    let key_old = key_for(CALIBRATE_SCRIPT, args.signals, "calibrate");
    let key_new = key_for(CALIBRATE_SCRIPT_V2, args.signals, "calibrate");
    let mut engine = LuaEngine::new();
    let old = cache
        .compile(&key_old, CALIBRATE_SCRIPT, &options, &mut engine)
        .expect("旧版编译失败");
    let new = cache
        .compile(&key_new, CALIBRATE_SCRIPT_V2, &options, &mut engine)
        .expect("新版编译失败");

    let mut first = host_of(&args.worker, Duration::from_secs(5), Limits::default());
    let mut second = host_of(&args.worker, Duration::from_secs(5), Limits::default());
    first.install(old.clone());
    first
        .init("coexist", 0, args.signals as u32)
        .expect("旧版初始化");
    second.install(old);
    second
        .init("coexist", 0, args.signals as u32)
        .expect("旧版初始化");
    let mut first_cursor = 0u64;
    let mut second_cursor = 0u64;
    warmup(
        &mut first,
        args.signals,
        args.warmup_ms,
        0,
        &mut first_cursor,
    );
    warmup(
        &mut second,
        args.signals,
        args.warmup_ms,
        0,
        &mut second_cursor,
    );
    let coexist_ready = started.elapsed().as_micros() as u64;

    // 并存期：新旧两个进程交替跑，内存峰值就在这里。
    let mut latencies = Vec::with_capacity(args.ticks);
    let coexist_started = Instant::now();
    for index in 0..args.ticks {
        if index % 2 == 0 {
            first_cursor += 1;
            latencies.push(tick(&mut first, first_cursor, 0, args.signals));
        } else {
            second_cursor += 1;
            latencies.push(tick(&mut second, second_cursor, 0, args.signals));
        }
    }
    let coexist_us = coexist_started.elapsed().as_micros() as u64;
    let (source, peak_kb, cur_kb, procs) = tree_rss();
    latencies.sort_unstable();

    // 并存之后热替换第一台：换版成功且新实例可继续服务。
    let outcome = first.swap(new, "coexist", 0, false);
    let switched = matches!(outcome, openape_script::SwapOutcome::Switched { .. });
    let mut after_ok = false;
    if switched {
        first_cursor += 1;
        let _ = tick(&mut first, first_cursor, 1, args.signals);
        after_ok = true;
    }
    println!(
        "{{\"mode\":\"coexist\",\"ok\":{},\"signals\":{},\"ticks\":{},\"coexist_ready_us\":{},\
         \"coexist_us\":{},\"latency_p50_us\":{},\"latency_p99_us\":{},\"latency_max_us\":{},\
         \"switched\":{},\"after_swap_ok\":{},\"rss_source\":\"{}\",\"tree_peak_rss_kb\":{},\
         \"tree_rss_kb\":{},\"tree_procs\":{}}}",
        switched && after_ok,
        args.signals,
        args.ticks,
        coexist_ready,
        coexist_us,
        quantile(&latencies, 0.5),
        quantile(&latencies, 0.99),
        latencies.last().copied().unwrap_or(0),
        switched,
        after_ok,
        source,
        peak_kb,
        cur_kb,
        procs
    );
}

/// 资源硬上限：预算超限拒绝、看门狗超时、回收后宿主继续服务。
fn mode_limit(args: &Args, started: Instant) {
    // 1) 指令预算超限 → 拒绝，宿主不挂。
    let tight = Limits {
        step_instructions: 20_000,
        ..Limits::default()
    };
    let mut budget_host = host_of(&args.worker, Duration::from_secs(5), tight);
    budget_host
        .load(SPIN_SCRIPT, &LoadOptions::default())
        .expect("自旋脚本编译");
    budget_host.init("limit", 0, 0).expect("初始化");
    budget_host
        .submit(BatchIn::empty(1, 0, 1, 1_000))
        .expect("入队");
    let budget_started = Instant::now();
    let budget_outcomes = budget_host.service();
    let budget_us = budget_started.elapsed().as_micros() as u64;
    let budget_code = match budget_outcomes.first() {
        Some(StepOutcome::Rejected { error, .. }) => error.code(),
        other => panic!("预算超限必须拒绝，实际 {other:?}"),
    };

    // 2) 看门狗超时 → 杀进程树，报超时；被杀的 PID 必须真的消失。
    let loose = Limits {
        step_instructions: u64::MAX / 4,
        ..Limits::default()
    };
    let mut watchdog_host = host_of(&args.worker, Duration::from_millis(400), loose);
    watchdog_host
        .load(SPIN_SCRIPT, &LoadOptions::default())
        .expect("自旋脚本编译");
    watchdog_host.init("limit", 0, 0).expect("初始化");
    watchdog_host
        .submit(BatchIn::empty(1, 0, 1, 1_000))
        .expect("入队");
    let watchdog_started = Instant::now();
    let watchdog_outcomes = watchdog_host.service();
    let watchdog_us = watchdog_started.elapsed().as_micros() as u64;
    let watchdog_code = match watchdog_outcomes.first() {
        Some(StepOutcome::Rejected { error, .. }) => error.code(),
        other => panic!("看门狗必须掐掉死循环，实际 {other:?}"),
    };

    // 3) 回收核对走裸引擎：拿得到 PID，才验得了"死了没有"。
    let mut engine = WorkerEngine::new(
        WorkerConfig::new(args.worker.clone()).with_watchdog(Duration::from_millis(400)),
    );
    let spin = engine
        .load(SPIN_SCRIPT, &LoadOptions::default())
        .expect("自旋脚本编译");
    let spin_state = engine
        .init(
            &spin,
            &openape_script::InitConfig {
                config_digest: "limit".to_owned(),
                generation: 0,
                fields: 0,
                limits: loose,
            },
        )
        .expect("初始化");
    let pid = engine.run_process_id().expect("运行进程 PID");
    let alive_before = pid_alive(pid);
    let _ = engine.step(&spin, &spin_state, &BatchIn::empty(2, 0, 1, 2_000));
    let reclaimed = !pid_alive(pid);

    // 4) 回收之后同一引擎照常服务新脚本。
    let good = engine
        .load(CALIBRATE_SCRIPT, &LoadOptions::default())
        .expect("正常脚本编译");
    let good_state = engine
        .init(
            &good,
            &openape_script::InitConfig {
                config_digest: "limit-ok".to_owned(),
                generation: 0,
                fields: 0,
                limits: Limits::default(),
            },
        )
        .expect("初始化");
    let resumed = engine
        .step(&good, &good_state, &BatchIn::empty(3, 0, 1, 3_000))
        .is_ok();

    let (source, peak_kb, cur_kb, procs) = tree_rss();
    println!(
        "{{\"mode\":\"limit\",\"ok\":{},\"budget_code\":\"{}\",\"budget_us\":{},\
         \"watchdog_code\":\"{}\",\"watchdog_us\":{},\"worker_pid\":{},         \"pid_alive_before\":{},\"pid_reclaimed\":{},\"resumed_after_kill\":{},\
         \"total_ms\":{:.3},\"rss_source\":\"{}\",\"tree_peak_rss_kb\":{},\
         \"tree_rss_kb\":{},\"tree_procs\":{}}}",
        budget_code == Code::LimitsExceeded
            && watchdog_code == Code::Timeout
            && alive_before
            && reclaimed
            && resumed
            && watchdog_us < 5_000_000,
        budget_code,
        budget_us,
        watchdog_code,
        watchdog_us,
        pid,
        alive_before,
        reclaimed,
        resumed,
        started.elapsed().as_secs_f64() * 1000.0,
        source,
        peak_kb,
        cur_kb,
        procs
    );
}

/// 进程还在不在（回收核对）。
fn pid_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .ok()
            .map(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    }
}

fn tree_rss() -> (String, u64, u64, usize) {
    #[cfg(target_os = "linux")]
    {
        linux_tree_rss()
    }
    #[cfg(not(target_os = "linux"))]
    {
        windows_tree_rss()
    }
}

/// Linux：扫 `/proc` 找本进程的整棵子树，累加 `VmHWM`（峰值）与 `VmRSS`（当前）。
#[cfg(target_os = "linux")]
fn linux_tree_rss() -> (String, u64, u64, usize) {
    let root = std::process::id();
    let mut parents: Vec<(u32, u32)> = Vec::new();
    let mut memory: Vec<(u32, u64, u64)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|text| text.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some(index) = stat.rfind(')') else {
                continue;
            };
            let fields: Vec<&str> = stat[index + 2..].split_whitespace().collect();
            let ppid = fields
                .get(1)
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(0);
            parents.push((pid, ppid));
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
            memory.push((
                pid,
                field_kb(&status, "VmHWM:"),
                field_kb(&status, "VmRSS:"),
            ));
        }
    }
    let mut tree = vec![root];
    let mut changed = true;
    while changed {
        changed = false;
        for (pid, ppid) in &parents {
            if tree.contains(ppid) && !tree.contains(pid) {
                tree.push(*pid);
                changed = true;
            }
        }
    }
    let mut hwm_sum = 0u64;
    let mut rss_sum = 0u64;
    let mut count = 0usize;
    for (pid, hwm, cur) in &memory {
        if tree.contains(pid) {
            hwm_sum += hwm;
            rss_sum += cur;
            count += 1;
        }
    }
    // `tree_peak_rss_kb` 取各进程 HWM 之和：每进程独立峰值之和，是整棵树的保守上界。
    ("linux-proc-vmhwm".to_owned(), hwm_sum, rss_sum, count)
}

#[cfg(target_os = "linux")]
fn field_kb(text: &str, key: &str) -> u64 {
    text.lines()
        .find(|line| line.starts_with(key))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

/// Windows：父子关系走 `Win32_Process`，内存数走 .NET 的 `PeakWorkingSet64`。
///
/// 两处实测过的坑：一是 `Win32_Process.PeakWorkingSetSize` 在本机（WSL interop 下的
/// PowerShell 5.1）报的既不是字节也不是可靠的 KB——同一个类里 `WorkingSetSize` 是字节、
/// `PeakWorkingSetSize` 却是另一套数，`Measure-Object -Sum` 还会给出荒唐值，所以
/// 峰值一律取 .NET `Process.PeakWorkingSet64`；二是为测量而起的
/// powershell/cmd/conhost 自己会进树（几十 MB），必须抠掉。
/// 取不到就写 0 并在 `rss_source` 里标 `windows-cim-unavailable`，不冒充"很小"。
#[cfg(not(target_os = "linux"))]
fn windows_tree_rss() -> (String, u64, u64, usize) {
    let root = std::process::id();
    let script = format!(
        "$rootPid={root};\n\
$all=Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,Name;\n\
$set=@($rootPid);$changed=$true;\n\
while($changed){{$changed=$false;foreach($p in $all){{if(($set -contains $p.ParentProcessId) -and ($set -notcontains $p.ProcessId)){{$set+=$p.ProcessId;$changed=$true}}}}}}\n\
$skip='^(powershell|pwsh|conhost|cmd|OpenConsole|WindowsTerminal)\\.exe$';\n\
$peak=0;$cur=0;$n=0;\n\
foreach($p in $all){{if(($set -contains $p.ProcessId) -and ($p.Name -notmatch $skip)){{\n\
$gp=Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue;\n\
if($gp){{$peak+=$gp.PeakWorkingSet64;$cur+=$gp.WorkingSet64;$n++}}}}}}\n\
Write-Output (\"PEAK_KB=\" + [math]::Round($peak/1024) + \" RSS_KB=\" + [math]::Round($cur/1024) + \" PROCS=\" + $n)"
    );
    match std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &script])
        .output()
    {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let pick = |key: &str| -> u64 {
                text.split_whitespace()
                    .find(|part| part.starts_with(key))
                    .and_then(|part| part.split('=').nth(1))
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0)
            };
            let procs = pick("PROCS");
            let peak = pick("PEAK_KB");
            let cur = pick("RSS_KB");
            if peak == 0 {
                ("windows-cim-unavailable".to_owned(), 0, cur, procs as usize)
            } else {
                (
                    "windows-dotnet-peakworkingset64".to_owned(),
                    peak,
                    cur,
                    procs as usize,
                )
            }
        }
        Err(_) => ("unavailable".to_owned(), 0, 0, 0),
    }
}
