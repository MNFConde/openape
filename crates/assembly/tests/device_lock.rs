//! 验收（RH-07）：设备锁按（后端、通道）跨进程独占。
//!
//! 竞争、退出与强杀都通过独立子进程验证；测试本身只调用公开的
//! [`DeviceLock`] API，不依赖平台专属的进程探测或文件锁具体实现。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use openape_assembly::DeviceLock;
use openape_diag::{Domain, Fault};

const HELPER_ENV: &str = "OPENAPE_DEVICE_LOCK_HELPER";
const START_ENV: &str = "OPENAPE_DEVICE_LOCK_START";
const READY_ENV: &str = "OPENAPE_DEVICE_LOCK_READY";
const RELEASE_ENV: &str = "OPENAPE_DEVICE_LOCK_RELEASE";
const RESULT_ENV: &str = "OPENAPE_DEVICE_LOCK_RESULT";
const BACKEND_ENV: &str = "OPENAPE_DEVICE_LOCK_BACKEND";
const CHANNEL_ENV: &str = "OPENAPE_DEVICE_LOCK_CHANNEL";
const RETRY_ENV: &str = "OPENAPE_DEVICE_LOCK_RETRY_MS";

const HELPER_TEST: &str = "device_lock_process_helper";
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const BARRIER_TIMEOUT: Duration = Duration::from_secs(5);
const RESULT_TIMEOUT: Duration = Duration::from_secs(8);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);
const HOLD_TIMEOUT: Duration = Duration::from_secs(15);
const RETRY_TIMEOUT: Duration = Duration::from_secs(3);
const BACKEND: &str = "rh07";

static NEXT_CASE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy)]
enum AcquireMode {
    Once,
    Retry,
}

impl AcquireMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Retry => "retry",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "once" => Some(Self::Once),
            "retry" => Some(Self::Retry),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct Outcome {
    acquired: bool,
    path: Option<PathBuf>,
    domain: Option<Domain>,
    code: Option<u32>,
    message: String,
}

impl Outcome {
    fn acquired(path: &Path) -> Self {
        Self {
            acquired: true,
            path: Some(path.to_path_buf()),
            domain: None,
            code: None,
            message: String::new(),
        }
    }

    fn refused(fault: &Fault) -> Self {
        Self {
            acquired: false,
            path: None,
            domain: Some(fault.code().domain()),
            code: Some(fault.code().get()),
            message: fault.message().to_owned(),
        }
    }

    fn encode(&self) -> String {
        let path = self
            .path
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        let domain = self.domain.map(domain_name).unwrap_or_default().to_owned();
        let code = self.code.map(|code| code.to_string()).unwrap_or_default();
        let message: String = self
            .message
            .chars()
            .map(|ch| match ch {
                '\t' | '\r' | '\n' => ' ',
                other => other,
            })
            .collect();
        format!(
            "{}\t{path}\t{domain}\t{code}\t{message}\n",
            if self.acquired { "ok" } else { "err" }
        )
    }

    fn decode(text: &str) -> Option<Self> {
        let line = text.strip_suffix('\n').unwrap_or(text);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let mut fields = line.splitn(5, '\t');
        let acquired = match fields.next()? {
            "ok" => true,
            "err" => false,
            _ => return None,
        };
        let path = fields.next()?;
        let domain = fields.next()?;
        let code = fields.next()?;
        let message = fields.next().unwrap_or_default();
        Some(Self {
            acquired,
            path: (!path.is_empty()).then(|| PathBuf::from(path)),
            domain: if domain.is_empty() {
                None
            } else {
                Some(parse_domain(domain)?)
            },
            code: if code.is_empty() {
                None
            } else {
                Some(code.parse().ok()?)
            },
            message: message.to_owned(),
        })
    }
}

fn domain_name(domain: Domain) -> &'static str {
    match domain {
        Domain::Bus => "bus",
        Domain::Xcp => "xcp",
        Domain::Source => "source",
        Domain::Session => "session",
        Domain::Internal => "internal",
    }
}

fn parse_domain(value: &str) -> Option<Domain> {
    match value {
        "bus" => Some(Domain::Bus),
        "xcp" => Some(Domain::Xcp),
        "source" => Some(Domain::Source),
        "session" => Some(Domain::Session),
        "internal" => Some(Domain::Internal),
        _ => None,
    }
}

struct HelperConfig {
    mode: AcquireMode,
    start: PathBuf,
    ready: PathBuf,
    release: PathBuf,
    result: PathBuf,
    backend: String,
    channel: String,
    retry: Duration,
}

impl HelperConfig {
    fn from_env() -> Option<Self> {
        let mode = env::var(HELPER_ENV).ok()?;
        let retry_ms: u64 = env::var(RETRY_ENV)
            .expect("子进程缺少重试超时")
            .parse()
            .expect("子进程重试超时不是毫秒数");
        Some(Self {
            mode: AcquireMode::parse(&mode).expect("未知的子进程申请模式"),
            start: PathBuf::from(env::var(START_ENV).expect("子进程缺少开始屏障路径")),
            ready: PathBuf::from(env::var(READY_ENV).expect("子进程缺少就绪标记路径")),
            release: PathBuf::from(env::var(RELEASE_ENV).expect("子进程缺少释放标记路径")),
            result: PathBuf::from(env::var(RESULT_ENV).expect("子进程缺少结果路径")),
            backend: env::var(BACKEND_ENV).expect("子进程缺少后端名"),
            channel: env::var(CHANNEL_ENV).expect("子进程缺少通道名"),
            retry: Duration::from_millis(retry_ms),
        })
    }
}

#[test]
#[ignore = "供跨进程用例启动的子进程入口"]
fn device_lock_process_helper() {
    let Some(config) = HelperConfig::from_env() else {
        return;
    };
    run_helper(config);
}

fn run_helper(config: HelperConfig) {
    fs::write(&config.ready, b"ready").expect("子进程应能写入就绪标记");
    wait_for_file(&config.start, BARRIER_TIMEOUT, "开始屏障");

    let result = match config.mode {
        AcquireMode::Once => DeviceLock::acquire(&config.backend, &config.channel),
        AcquireMode::Retry => acquire_with_retry(&config.backend, &config.channel, config.retry),
    };

    match result {
        Ok(lock) => {
            publish_outcome(&config.result, &Outcome::acquired(lock.path()));
            let _ = wait_for_file_until(&config.release, Instant::now() + HOLD_TIMEOUT);
            drop(lock);
        }
        Err(fault) => {
            publish_outcome(&config.result, &Outcome::refused(&fault));
        }
    }
}

fn acquire_with_retry(
    backend: &str,
    channel: &str,
    timeout: Duration,
) -> Result<DeviceLock, Fault> {
    let deadline = Instant::now() + timeout;
    loop {
        match DeviceLock::acquire(backend, channel) {
            Ok(lock) => return Ok(lock),
            Err(fault) if Instant::now() >= deadline => return Err(fault),
            Err(_) => thread::sleep(POLL_INTERVAL),
        }
    }
}

fn wait_for_file(path: &Path, timeout: Duration, label: &str) {
    let deadline = Instant::now() + timeout;
    assert!(
        wait_for_file_until(path, deadline),
        "等待{label}超时（{timeout:?}）：{}",
        path.display()
    );
}

fn wait_for_file_until(path: &Path, deadline: Instant) -> bool {
    while !path.exists() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL_INTERVAL);
    }
    true
}

fn publish_outcome(path: &Path, outcome: &Outcome) {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, outcome.encode()).expect("子进程应能写入申请结果");
    fs::rename(&temporary, path).expect("子进程应能发布申请结果");
}

struct TestContext {
    root: PathBuf,
    start: PathBuf,
    release: PathBuf,
}

impl TestContext {
    fn new() -> Self {
        let serial = NEXT_CASE.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = env::temp_dir().join(format!("oa-rh07-{}-{serial}-{nanos}", std::process::id()));
        fs::create_dir_all(&root).expect("测试临时目录必须可建");
        let start = root.join("start");
        let release = root.join("release");
        Self {
            root,
            start,
            release,
        }
    }

    fn spawn(&self, label: &str, mode: AcquireMode, channel: &str) -> ProcessGuard {
        let result = self.root.join(format!("{label}.result"));
        let ready = self.root.join(format!("{label}.ready"));
        let stderr = self.root.join(format!("{label}.stderr"));
        let stderr_file = fs::File::create(&stderr).expect("子进程日志文件应可建");
        let executable = env::current_exe().expect("应能定位当前测试二进制");
        let child = Command::new(executable)
            .arg("--exact")
            .arg(HELPER_TEST)
            .arg("--ignored")
            .arg("--nocapture")
            .env(HELPER_ENV, mode.as_str())
            .env(START_ENV, &self.start)
            .env(READY_ENV, &ready)
            .env(RELEASE_ENV, &self.release)
            .env(RESULT_ENV, &result)
            .env(BACKEND_ENV, BACKEND)
            .env(CHANNEL_ENV, channel)
            .env(RETRY_ENV, RETRY_TIMEOUT.as_millis().to_string())
            .env("TMPDIR", &self.root)
            .env("TMP", &self.root)
            .env("TEMP", &self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file))
            .spawn()
            .unwrap_or_else(|err| panic!("启动子进程 {label} 失败：{err}"));
        ProcessGuard {
            label: label.to_owned(),
            ready,
            result,
            stderr,
            child: Some(child),
            exit_status: None,
        }
    }

    fn wait_ready(&self, guards: &[&ProcessGuard], timeout: Duration) {
        let deadline = Instant::now() + timeout;
        for guard in guards {
            while !guard.ready.exists() {
                if Instant::now() >= deadline {
                    panic!(
                        "等待子进程 {} 到达屏障超时（{timeout:?}）\n{}",
                        guard.label,
                        guard.diagnostics()
                    );
                }
                thread::sleep(POLL_INTERVAL);
            }
        }
    }

    fn open_barrier(&self) {
        fs::write(&self.start, b"go").expect("测试应能打开开始屏障");
    }

    fn release_holders(&self) {
        fs::write(&self.release, b"release").expect("测试应能释放持锁子进程");
    }
}

impl Drop for TestContext {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct ProcessGuard {
    label: String,
    ready: PathBuf,
    result: PathBuf,
    stderr: PathBuf,
    child: Option<Child>,
    exit_status: Option<ExitStatus>,
}

impl ProcessGuard {
    fn wait_outcome(&mut self, timeout: Duration) -> Outcome {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(outcome) = self.try_read_outcome() {
                return outcome;
            }
            self.poll_exit();
            if self.exit_status.is_some() {
                if let Some(outcome) = self.try_read_outcome() {
                    return outcome;
                }
                panic!(
                    "子进程 {} 未写出申请结果就退出：{:?}\n{}",
                    self.label,
                    self.exit_status,
                    self.diagnostics()
                );
            }
            if Instant::now() >= deadline {
                panic!(
                    "等待子进程 {} 写出申请结果超时（{timeout:?}）\n{}",
                    self.label,
                    self.diagnostics()
                );
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn try_read_outcome(&self) -> Option<Outcome> {
        match fs::read_to_string(&self.result) {
            Ok(text) => {
                Some(Outcome::decode(&text).unwrap_or_else(|| {
                    panic!("子进程 {} 写出了无法解析的结果：{text:?}", self.label)
                }))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => panic!("读取子进程 {} 结果失败：{err}", self.label),
        }
    }

    fn terminate_without_reaping(&mut self) {
        assert!(
            self.exit_status.is_none(),
            "子进程 {} 已回收，无法再执行强杀",
            self.label
        );
        self.child
            .as_mut()
            .expect("子进程句柄应在")
            .kill()
            .unwrap_or_else(|err| panic!("强杀子进程 {} 失败：{err}", self.label));
    }

    fn wait_exit(&mut self, timeout: Duration) -> ExitStatus {
        if let Some(status) = self.exit_status {
            return status;
        }
        let deadline = Instant::now() + timeout;
        loop {
            self.poll_exit();
            if let Some(status) = self.exit_status {
                return status;
            }
            if Instant::now() >= deadline {
                let diagnostics = self.diagnostics();
                self.force_kill();
                panic!(
                    "等待子进程 {} 退出超时（{timeout:?}）\n{diagnostics}",
                    self.label
                );
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn poll_exit(&mut self) {
        if self.exit_status.is_some() {
            return;
        }
        let status = match self.child.as_mut() {
            Some(child) => child
                .try_wait()
                .unwrap_or_else(|err| panic!("查询子进程 {} 状态失败：{err}", self.label)),
            None => None,
        };
        if let Some(status) = status {
            self.child = None;
            self.exit_status = Some(status);
        }
    }

    fn force_kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            if let Ok(status) = child.wait() {
                self.exit_status = Some(status);
            }
        }
    }

    fn diagnostics(&self) -> String {
        match fs::read_to_string(&self.stderr) {
            Ok(text) if !text.trim().is_empty() => {
                format!("子进程 {} 的 stderr：\n{}", self.label, text.trim_end())
            }
            _ => format!("子进程 {} 没有 stderr 输出", self.label),
        }
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        self.force_kill();
    }
}

fn assert_refused(outcome: &Outcome, context: &str) {
    assert!(
        !outcome.acquired,
        "{context}：不应拿到设备锁，实际为 {outcome:?}"
    );
    assert_eq!(
        outcome.domain,
        Some(Domain::Session),
        "{context}：锁冲突应归属 Session 域，实际为 {outcome:?}"
    );
}

fn assert_success(status: ExitStatus, context: &str) {
    assert!(
        status.success(),
        "{context}：子进程应正常退出，实际为 {status:?}"
    );
}

#[test]
fn same_channel_contenders_allow_only_one_process() {
    let ctx = TestContext::new();
    let mut first = ctx.spawn("first", AcquireMode::Once, "race");
    let mut second = ctx.spawn("second", AcquireMode::Once, "race");

    ctx.wait_ready(&[&first, &second], BARRIER_TIMEOUT);
    ctx.open_barrier();

    let first_outcome = first.wait_outcome(RESULT_TIMEOUT);
    let second_outcome = second.wait_outcome(RESULT_TIMEOUT);
    let winners = usize::from(first_outcome.acquired) + usize::from(second_outcome.acquired);
    assert_eq!(
        winners, 1,
        "同通道并发申请必须恰好一个成功：first={first_outcome:?}, second={second_outcome:?}"
    );
    for outcome in [&first_outcome, &second_outcome] {
        if !outcome.acquired {
            assert_refused(outcome, "同通道落败者");
        }
    }

    ctx.release_holders();
    assert_success(first.wait_exit(EXIT_TIMEOUT), "同通道竞争者 one");
    assert_success(second.wait_exit(EXIT_TIMEOUT), "同通道竞争者 two");
}

#[test]
fn different_channels_do_not_block_across_processes() {
    let ctx = TestContext::new();
    let mut left = ctx.spawn("left", AcquireMode::Once, "left");
    let mut right = ctx.spawn("right", AcquireMode::Once, "right");

    ctx.wait_ready(&[&left, &right], BARRIER_TIMEOUT);
    ctx.open_barrier();

    let left_outcome = left.wait_outcome(RESULT_TIMEOUT);
    let right_outcome = right.wait_outcome(RESULT_TIMEOUT);
    assert!(
        left_outcome.acquired,
        "left 通道应能拿到锁：{left_outcome:?}"
    );
    assert!(
        right_outcome.acquired,
        "right 通道不应被 left 阻塞：{right_outcome:?}"
    );

    ctx.release_holders();
    assert_success(left.wait_exit(EXIT_TIMEOUT), "left 通道持有者");
    assert_success(right.wait_exit(EXIT_TIMEOUT), "right 通道持有者");
}

#[test]
fn normal_exit_allows_another_process_to_acquire() {
    let ctx = TestContext::new();
    let mut holder = ctx.spawn("holder", AcquireMode::Once, "normal");
    ctx.wait_ready(&[&holder], BARRIER_TIMEOUT);
    ctx.open_barrier();
    let held = holder.wait_outcome(RESULT_TIMEOUT);
    assert!(held.acquired, "首个进程应拿到锁：{held:?}");

    ctx.release_holders();
    assert_success(holder.wait_exit(EXIT_TIMEOUT), "正常退出持有者");

    let mut next = ctx.spawn("next", AcquireMode::Once, "normal");
    let next_outcome = next.wait_outcome(RESULT_TIMEOUT);
    assert!(
        next_outcome.acquired,
        "持有者正常退出后，另一进程应能重新拿到锁：{next_outcome:?}"
    );
    assert_success(next.wait_exit(EXIT_TIMEOUT), "重新获取者");
}

#[test]
fn force_termination_releases_lock_before_the_dead_child_is_reaped() {
    let ctx = TestContext::new();
    let mut holder = ctx.spawn("holder", AcquireMode::Once, "killed");
    ctx.wait_ready(&[&holder], BARRIER_TIMEOUT);
    ctx.open_barrier();
    let held = holder.wait_outcome(RESULT_TIMEOUT);
    assert!(held.acquired, "首个进程应拿到锁：{held:?}");

    holder.terminate_without_reaping();

    let mut probe = ctx.spawn("probe", AcquireMode::Retry, "killed");
    let probe_outcome = probe.wait_outcome(RESULT_TIMEOUT);
    assert!(
        probe_outcome.acquired,
        "进程被强杀后应立即释放锁，不能把尚未回收的僵尸 PID 当成活持有者：{probe_outcome:?}"
    );

    ctx.release_holders();
    assert_success(probe.wait_exit(EXIT_TIMEOUT), "强杀后的接管者");
    let killed = holder.wait_exit(EXIT_TIMEOUT);
    assert!(!killed.success(), "首个进程应被强制终止，实际为 {killed:?}");
}

#[test]
fn third_process_cannot_take_over_the_new_holders_lock() {
    let ctx = TestContext::new();
    let mut previous = ctx.spawn("previous", AcquireMode::Once, "handoff");
    ctx.wait_ready(&[&previous], BARRIER_TIMEOUT);
    ctx.open_barrier();
    let previous_outcome = previous.wait_outcome(RESULT_TIMEOUT);
    assert!(
        previous_outcome.acquired,
        "原持有者应拿到锁：{previous_outcome:?}"
    );

    previous.terminate_without_reaping();
    let killed = previous.wait_exit(EXIT_TIMEOUT);
    assert!(!killed.success(), "原持有者应被强制终止，实际为 {killed:?}");

    let mut successor = ctx.spawn("successor", AcquireMode::Once, "handoff");
    let successor_outcome = successor.wait_outcome(RESULT_TIMEOUT);
    assert!(
        successor_outcome.acquired,
        "原持有者死亡后，后继进程应能接管：{successor_outcome:?}"
    );

    let mut third = ctx.spawn("third", AcquireMode::Once, "handoff");
    let third_outcome = third.wait_outcome(RESULT_TIMEOUT);
    assert_refused(&third_outcome, "新持有者存在时的第三个进程");

    ctx.release_holders();
    assert_success(successor.wait_exit(EXIT_TIMEOUT), "后继持有者");
    assert_success(third.wait_exit(EXIT_TIMEOUT), "被拒绝的第三个进程");
}

#[test]
fn stale_metadata_with_live_pid_does_not_block_an_unlocked_channel() {
    let ctx = TestContext::new();
    let mut bootstrap = ctx.spawn("bootstrap", AcquireMode::Once, "diagnostic");
    ctx.wait_ready(&[&bootstrap], BARRIER_TIMEOUT);
    ctx.open_barrier();
    let bootstrap_outcome = bootstrap.wait_outcome(RESULT_TIMEOUT);
    assert!(
        bootstrap_outcome.acquired,
        "引导进程应拿到锁：{bootstrap_outcome:?}"
    );
    let lock_path = bootstrap_outcome
        .path
        .clone()
        .expect("成功结果必须带锁文件路径");

    ctx.release_holders();
    assert_success(bootstrap.wait_exit(EXIT_TIMEOUT), "正常释放的引导进程");

    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent).expect("锁目录必须可建");
    }
    fs::write(&lock_path, std::process::id().to_string())
        .expect("应能写入模拟 PID 复用的陈旧诊断信息");

    let mut contender = ctx.spawn("contender", AcquireMode::Once, "diagnostic");
    let contender_outcome = contender.wait_outcome(RESULT_TIMEOUT);
    assert!(
        contender_outcome.acquired,
        "PID 只供诊断；未持有系统锁的文件即使写着存活 PID 也应可抢占：{contender_outcome:?}"
    );
    assert_success(contender.wait_exit(EXIT_TIMEOUT), "诊断信息竞争者");
}

#[test]
fn lock_directory_obstruction_is_not_reported_as_busy() {
    let ctx = TestContext::new();
    let mut bootstrap = ctx.spawn("bootstrap", AcquireMode::Once, "obstructed");
    ctx.wait_ready(&[&bootstrap], BARRIER_TIMEOUT);
    ctx.open_barrier();
    let bootstrap_outcome = bootstrap.wait_outcome(RESULT_TIMEOUT);
    assert!(
        bootstrap_outcome.acquired,
        "引导进程应拿到锁：{bootstrap_outcome:?}"
    );
    let lock_path = bootstrap_outcome
        .path
        .clone()
        .expect("成功结果必须带锁文件路径");

    let mut busy = ctx.spawn("busy", AcquireMode::Once, "obstructed");
    let busy_outcome = busy.wait_outcome(RESULT_TIMEOUT);
    assert_refused(&busy_outcome, "正常占用时的竞争者");
    assert_success(busy.wait_exit(EXIT_TIMEOUT), "被正常占用拒绝的进程");

    ctx.release_holders();
    assert_success(bootstrap.wait_exit(EXIT_TIMEOUT), "正常释放的引导进程");

    let lock_dir = lock_path.parent().expect("锁文件必须有父目录");
    if lock_path.exists() {
        fs::remove_file(&lock_path).expect("应能移除测试锁文件");
    }
    if lock_dir.exists() {
        fs::remove_dir(lock_dir).expect("隔离目录中的锁目录应为空");
    }
    fs::write(lock_dir, b"not a directory").expect("应能制造锁目录路径阻塞");

    let mut contender = ctx.spawn("obstructed", AcquireMode::Once, "obstructed");
    ctx.wait_ready(&[&contender], BARRIER_TIMEOUT);
    ctx.open_barrier();
    let outcome = contender.wait_outcome(RESULT_TIMEOUT);

    assert!(!outcome.acquired, "锁目录不可建时不能拿到锁：{outcome:?}");
    assert_eq!(
        outcome.domain,
        Some(Domain::Session),
        "锁目录错误应归属 Session 域：{outcome:?}"
    );
    assert_ne!(
        outcome.code, busy_outcome.code,
        "锁目录 I/O 错误必须与设备被占用使用不同故障码：io={outcome:?}, busy={busy_outcome:?}"
    );
    assert_success(contender.wait_exit(EXIT_TIMEOUT), "锁目录受阻进程");
}
