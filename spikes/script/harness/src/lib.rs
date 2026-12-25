//! 候选脚本引擎探针的共用负载、计时与报告。
//!
//! 六个候选都跑同一逻辑负载：每拍取若干两字节小端信号，按 `raw * 0.5 + 3.0`
//! 换算，并按 `raw & 0xFF == tick & 3` 做复用选择，最后求和作为校验和。
//! 计时统计按 asc 第 ceil(p*N) 项取 p50/p99（M9-03.11 口径）。

use std::time::{Duration, Instant};

/// 一档负载的参数。
#[derive(Debug, Clone, Copy)]
pub struct Plan {
    /// 每拍信号数。
    pub signals: usize,
    /// 拍数。
    pub ticks: usize,
    /// 预热毫秒数。
    pub warmup_ms: u64,
    /// 逐帧模式（每信号一次调用）而非每拍批处理。
    pub frame: bool,
    /// 该档的目标拍率（拍/秒），余量按它算。
    pub target_tps: f64,
}

impl Plan {
    /// 从命令行解析 `--signals --ticks --warmup-ms --frame --target-tps`。
    pub fn parse() -> Plan {
        let mut plan = Plan {
            signals: 96,
            ticks: 10_000,
            warmup_ms: 2_000,
            frame: false,
            target_tps: 1_000.0,
        };
        let args: Vec<String> = std::env::args().collect();
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--signals" => {
                    plan.signals = args[i + 1].parse().expect("signals");
                    i += 1;
                }
                "--ticks" => {
                    plan.ticks = args[i + 1].parse().expect("ticks");
                    i += 1;
                }
                "--warmup-ms" => {
                    plan.warmup_ms = args[i + 1].parse().expect("warmup-ms");
                    i += 1;
                }
                "--target-tps" => {
                    plan.target_tps = args[i + 1].parse().expect("target-tps");
                    i += 1;
                }
                "--frame" => plan.frame = true,
                other => panic!("未知参数 {other}"),
            }
            i += 1;
        }
        plan
    }
}

/// 生成某一拍的输入缓冲（每信号两字节小端）。
pub fn raw_buffer(signals: usize, tick: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(signals * 2);
    for i in 0..signals {
        let raw = ((i as u64 * 37 + tick * 11) % 65_536) as u16;
        v.extend_from_slice(&raw.to_le_bytes());
    }
    v
}

/// 单块输入的期望校验和（独立参考实现，不走引擎）。
pub fn reference_checksum(buf: &[u8], tick: u64) -> f64 {
    let sel = (tick & 3) as u16;
    let mut sum = 0.0;
    for chunk in buf.chunks_exact(2) {
        let raw = u16::from_le_bytes([chunk[0], chunk[1]]);
        if raw & 0xFF == sel {
            sum += f64::from(raw) * 0.5 + 3.0;
        }
    }
    sum
}

/// 一拍的结果：引擎返回的校验和。
pub type StepResult = Result<f64, String>;

/// 一次探针运行的统计。
pub struct Report {
    /// 引擎名。
    pub engine: String,
    /// 引擎版本。
    pub version: String,
    /// 负载档。
    pub plan: Plan,
    /// 编译耗时（微秒）。
    pub compile_us: u64,
    /// 初始化耗时（微秒）。
    pub init_us: u64,
    /// 首次 step 耗时（微秒）。
    pub first_step_us: u64,
    /// 全部样本（微秒，升序）。
    pub samples: Vec<u64>,
    /// 测区内墙钟。
    pub wall: Duration,
    /// 校验和是否全部吻合。
    pub checksum_ok: bool,
    /// 峰值常驻内存（KB，取不到的为 0）。
    pub peak_rss_kb: u64,
    /// 额外备注（绑定方式等）。
    pub note: String,
}

impl Report {
    /// 分位数：升序第 ceil(p*N) 项。
    pub fn quantile(&self, p: f64) -> u64 {
        let n = self.samples.len();
        if n == 0 {
            return 0;
        }
        let idx = ((p * n as f64).ceil() as usize).max(1) - 1;
        self.samples[idx.min(n - 1)]
    }

    /// 稳态吞吐（拍/秒）：总拍数除以测区墙钟。
    pub fn ticks_per_s(&self) -> f64 {
        let secs = self.wall.as_secs_f64();
        if secs <= 0.0 {
            return 0.0;
        }
        self.plan.ticks as f64 / secs
    }

    /// 余量 = 实测吞吐 / 目标输入速率 − 1。
    pub fn margin(&self) -> f64 {
        self.ticks_per_s() / self.plan.target_tps - 1.0
    }

    /// 报告为 JSON（一行）。
    pub fn to_json(&self) -> String {
        let mode = if self.plan.frame { "frame" } else { "batch" };
        format!(
            concat!(
                "{{\"engine\":\"{}\",\"version\":\"{}\",\"mode\":\"{}\",\"signals\":{},",
                "\"ticks\":{},\"warmup_ms\":{},\"compile_us\":{},\"init_us\":{},",
                "\"first_step_us\":{},\"p50_us\":{},\"p99_us\":{},\"max_us\":{},",
                "\"wall_ms\":{:.3},\"ticks_per_s\":{:.3},\"target_tps\":{:.1},",
                "\"margin\":{:.4},\"checksum_ok\":{},\"peak_rss_kb\":{},\"note\":\"{}\"}}"
            ),
            self.engine, self.version, mode, self.plan.signals, self.plan.ticks, self.plan.warmup_ms,
            self.compile_us, self.init_us, self.first_step_us,
            self.quantile(0.5), self.quantile(0.99), self.samples.last().copied().unwrap_or(0),
            self.wall.as_secs_f64() * 1000.0, self.ticks_per_s(), self.plan.target_tps,
            self.margin(), self.checksum_ok, self.peak_rss_kb, self.note
        )
    }
}

/// 峰值常驻内存（KB）。Linux 读 VmHWM，Windows 问一次 powershell，取不到为 0。
pub fn peak_rss_kb() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/self/status")
            && let Some(line) = text.lines().find(|l| l.starts_with("VmHWM:"))
        {
            return line
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
        0
    }
    #[cfg(not(target_os = "linux"))]
    {
        let pid = std::process::id();
        let script = format!("(Get-Process -Id {pid}).PeakWorkingSet64");
        std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|bytes| bytes / 1024)
            .unwrap_or(0)
    }
}

/// 跑完整一轮：预热后逐拍调用 `f`，核对校验和并统计延迟。
pub fn measure<F>(plan: &Plan, engine: &str, version: &str, note: &str, mut f: F) -> Report
where
    F: FnMut(&[u8], u64) -> StepResult,
{
    let mut checksum_ok = true;
    let warmup = Duration::from_millis(plan.warmup_ms);
    let started = Instant::now();
    let mut tick = 0u64;
    while started.elapsed() < warmup {
        let buf = raw_buffer(plan.signals, tick);
        let got = call(plan, &buf, tick, &mut f);
        if (got - reference_checksum(&buf, tick)).abs() > 1e-6 {
            checksum_ok = false;
        }
        tick += 1;
    }
    let call_start = Instant::now();
    let first_buf = raw_buffer(plan.signals, 0);
    let first_step_us = {
        let t0 = Instant::now();
        let got = call(plan, &first_buf, 0, &mut f);
        let elapsed = t0.elapsed().as_micros() as u64;
        if (got - reference_checksum(&first_buf, 0)).abs() > 1e-6 {
            checksum_ok = false;
        }
        elapsed
    };
    let mut samples = Vec::with_capacity(plan.ticks as usize);
    samples.push(first_step_us);
    for t in 1..plan.ticks as u64 {
        let buf = raw_buffer(plan.signals, t);
        let t0 = Instant::now();
        let got = call(plan, &buf, t, &mut f);
        samples.push(t0.elapsed().as_micros() as u64);
        if (got - reference_checksum(&buf, t)).abs() > 1e-6 {
            checksum_ok = false;
        }
    }
    let wall = call_start.elapsed();
    samples.sort_unstable();
    Report {
        engine: engine.to_owned(),
        version: version.to_owned(),
        plan: *plan,
        compile_us: 0,
        init_us: 0,
        first_step_us,
        samples,
        wall,
        checksum_ok,
        peak_rss_kb: peak_rss_kb(),
        note: note.to_owned(),
    }
}

/// 按模式执行一次调用（逐帧把缓冲切成每信号一块）。
fn call<F>(plan: &Plan, buf: &[u8], tick: u64, f: &mut F) -> f64
where
    F: FnMut(&[u8], u64) -> StepResult,
{
    if plan.frame {
        let mut sum = 0.0;
        for chunk in buf.chunks_exact(2) {
            sum += f(chunk, tick).unwrap_or_else(|e| panic!("引擎失败：{e}"));
        }
        sum
    } else {
        f(buf, tick).unwrap_or_else(|e| panic!("引擎失败：{e}"))
    }
}
