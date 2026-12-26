//! 受限工作进程看护（M9-03.07）。
//!
//! 四件事：
//!
//! 1. **进程边界**：编译与执行各起一个子进程（角色见 [`crate::worker`]），
//!    daemon 只持有管道；脚本崩溃、挂死、吃满内存都只打掉子进程。
//! 2. **看门狗**：每条请求都有期限；到点没回音就杀掉整棵受控进程树，回收句柄
//!    并把这次调用报成 `timeout`。宿主进程继续服务。
//! 3. **状态可恢复**：状态快照由宿主逐批传进传出，子进程里没有"活着的状态"，
//!    所以重启子进程不会丢已提交的状态。
//! 4. **不继承编译权限**：执行角色拒绝 `Load`，编译角色用完即弃且不接受 `Step`。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::abi::{
    ABI_VERSION, ArtifactMeta, BatchIn, BatchOut, Code, InitConfig, Limits, LoadOptions, Phase,
    StateSnapshot, limits,
};
use crate::engine::{Compiled, Engine};
use crate::error::ScriptError;
use crate::protocol as ipc;
use crate::protocol::{Request, Response};
use crate::wire;
use crate::worker::Role;

/// 工作进程配置。
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// 工作进程可执行文件路径（随包分发，不取自现场）。
    pub program: PathBuf,
    /// 单条请求的看门狗期限。
    pub watchdog: Duration,
}

impl WorkerConfig {
    /// 新建配置。默认看门狗 2 秒：脚本单拍不该接近这个数。
    pub fn new(program: PathBuf) -> Self {
        Self {
            program,
            watchdog: Duration::from_secs(2),
        }
    }

    /// 覆盖看门狗期限。
    #[must_use]
    pub fn with_watchdog(mut self, watchdog: Duration) -> Self {
        self.watchdog = watchdog;
        self
    }
}

/// 经受限工作进程执行的后端。对外与进程内引擎同接口。
pub struct WorkerEngine {
    config: WorkerConfig,
    compile: Option<Connection>,
    run: Option<Connection>,
    installed: Option<String>,
    initial: Option<(Compiled, InitConfig)>,
    restarts: u32,
    crashes: u32,
}

impl WorkerEngine {
    /// 新建。子进程按需拉起（首次 `load` / `init`）。
    pub fn new(config: WorkerConfig) -> Self {
        Self {
            config,
            compile: None,
            run: None,
            installed: None,
            initial: None,
            restarts: 0,
            crashes: 0,
        }
    }

    /// 已经被看门狗杀掉或崩掉的子进程次数。
    pub fn crashes(&self) -> u32 {
        self.crashes
    }

    /// 重启子进程的次数。
    pub fn restarts(&self) -> u32 {
        self.restarts
    }

    /// 主动停掉所有子进程（含进程树）。
    pub fn shutdown(&mut self) {
        if let Some(mut connection) = self.compile.take() {
            connection.terminate();
        }
        if let Some(mut connection) = self.run.take() {
            connection.terminate();
        }
        self.installed = None;
    }

    /// 杀掉当前执行子进程，模拟"脚本把进程搞崩"的现场。测试与自检用。
    pub fn kill_run_process(&mut self) {
        if let Some(connection) = self.run.as_mut() {
            connection.kill_tree();
            self.crashes += 1;
        }
    }

    /// 当前执行子进程的进程号（没有则 `None`）。
    pub fn run_process_id(&self) -> Option<u32> {
        self.run.as_ref().map(|connection| connection.pid())
    }

    fn ensure_run(&mut self) -> Result<(), ScriptError> {
        if self.run.as_ref().is_some_and(Connection::alive) {
            return Ok(());
        }
        if self.run.is_some() {
            self.restarts += 1;
        }
        let mut connection =
            Connection::spawn(&self.config.program, Role::Run, self.config.watchdog)?;
        let welcome = connection.request(
            Request::Hello {
                abi: ABI_VERSION,
                engine: String::new(),
            },
            self.config.watchdog,
        )?;
        match welcome {
            Response::Welcome { abi, .. } if abi == ABI_VERSION => {}
            Response::Welcome { abi, .. } => {
                return Err(ScriptError::new(
                    Phase::Load,
                    Code::AbiUnknown,
                    format!("工作进程 ABI {abi} 与宿主 {ABI_VERSION} 不符"),
                )
                .advice("宿主与工作进程必须同版本随包分发"));
            }
            Response::Error(error) => return Err(*error),
            other => return Err(unexpected(&other)),
        }
        self.run = Some(connection);
        self.installed = None;
        // 重启后自动重装上一次的制品，宿主不必知道子进程换过。
        if let Some((artifact, config)) = self.initial.clone() {
            let state = self.send_init(&artifact, &config)?;
            let _ = state;
        }
        Ok(())
    }

    fn send_init(
        &mut self,
        artifact: &Compiled,
        config: &InitConfig,
    ) -> Result<StateSnapshot, ScriptError> {
        let connection = self.run.as_mut().ok_or_else(|| {
            ScriptError::new(Phase::Host, Code::WorkerUnavailable, "执行子进程未拉起")
        })?;
        let response = connection
            .request(
                Request::Init {
                    meta: wire::encode_meta(&artifact.meta)?,
                    bytecode: artifact.bytecode.clone(),
                    config_digest: config.config_digest.clone(),
                    generation: config.generation,
                    fields: config.fields,
                    limits: config.limits,
                },
                self.config.watchdog,
            )
            .map_err(|error| self.after_error(error))?;
        match response {
            Response::Inited { state } => {
                self.installed = Some(artifact.meta.artifact_digest.clone());
                wire::decode_state(&state)
            }
            Response::Error(error) => Err(*error),
            other => Err(unexpected(&other)),
        }
    }

    /// 把子进程侧的超时/崩溃记进计数，让宿主能给出"已隔离并回退"的结论。
    fn after_error(&mut self, error: ScriptError) -> ScriptError {
        match error.code() {
            Code::Timeout | Code::WorkerCrash | Code::WorkerUnavailable => {
                self.crashes += 1;
                self.run = None;
                self.installed = None;
            }
            _ => {}
        }
        error
    }
}

impl Drop for WorkerEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Engine for WorkerEngine {
    fn name(&self) -> &'static str {
        crate::engine::lua::ENGINE
    }

    fn version(&self) -> &'static str {
        crate::engine::lua::VERSION
    }

    fn target(&self) -> &'static str {
        crate::engine::target_tag()
    }

    fn load(&mut self, source: &str, options: &LoadOptions) -> Result<Compiled, ScriptError> {
        if source.len() > limits::SOURCE_BYTES {
            return Err(ScriptError::new(
                Phase::Load,
                Code::SourceTooLarge,
                format!("源码 {} 字节超过上限", source.len()),
            ));
        }
        // 编译角色用完即弃：一次编译一个进程，编译完立刻退出。
        let mut connection =
            Connection::spawn(&self.config.program, Role::Compile, self.config.watchdog)?;
        let outcome = (|| {
            match connection.request(
                Request::Hello {
                    abi: ABI_VERSION,
                    engine: String::new(),
                },
                self.config.watchdog,
            )? {
                Response::Welcome { abi, .. } if abi == ABI_VERSION => {}
                Response::Welcome { abi, .. } => {
                    return Err(ScriptError::new(
                        Phase::Load,
                        Code::AbiUnknown,
                        format!("工作进程 ABI {abi} 与宿主 {ABI_VERSION} 不符"),
                    ));
                }
                other => return Err(unexpected(&other)),
            }
            let response = connection.request(
                Request::Load {
                    options: wire::encode_options(options)?,
                    source: source.to_owned(),
                },
                self.config.watchdog,
            )?;
            match response {
                Response::Loaded { meta, bytecode } => {
                    let meta: ArtifactMeta = wire::decode_meta(&meta)?;
                    if meta.abi != ABI_VERSION {
                        return Err(ScriptError::new(
                            Phase::Load,
                            Code::AbiUnknown,
                            format!("制品 ABI {} 与宿主 {ABI_VERSION} 不符", meta.abi),
                        ));
                    }
                    Ok(Compiled { meta, bytecode })
                }
                Response::Error(error) => Err(*error),
                other => Err(unexpected(&other)),
            }
        })();
        // 编译进程请求完即收摊；出错也收，不留孤儿。
        let _ = connection.request(Request::Shutdown, Duration::from_millis(200));
        connection.terminate();
        outcome
    }

    fn init(
        &mut self,
        artifact: &Compiled,
        config: &InitConfig,
    ) -> Result<StateSnapshot, ScriptError> {
        self.initial = Some((artifact.clone(), config.clone()));
        self.ensure_run()?;
        if self.installed.as_deref() == Some(artifact.meta.artifact_digest.as_str())
            && self.run.as_ref().is_some_and(Connection::alive)
        {
            // 同一制品且子进程健康：不用重装，直接跑一次 init 取初始状态也不必要，
            // 但初始状态必须由引擎给出，所以这里仍走一次 Init。
        }
        let state = match self.send_init(artifact, config) {
            Ok(state) => state,
            Err(error) => return Err(self.after_error(error)),
        };
        Ok(state)
    }

    fn step(
        &mut self,
        artifact: &Compiled,
        state: &StateSnapshot,
        batch: &BatchIn,
    ) -> Result<BatchOut, ScriptError> {
        self.ensure_run()?;
        if self.installed.as_deref() != Some(artifact.meta.artifact_digest.as_str()) {
            let config = self
                .initial
                .as_ref()
                .map(|(_, config)| config.clone())
                .ok_or_else(|| {
                    ScriptError::new(Phase::Step, Code::NotCompiled, "尚未对这份制品调用 init")
                })?;
            self.send_init(artifact, &config)?;
        }
        let connection = self.run.as_mut().ok_or_else(|| {
            ScriptError::new(Phase::Host, Code::WorkerUnavailable, "执行子进程未拉起")
        })?;
        let response = connection.request(
            Request::Step {
                state: wire::encode_state(state)?,
                batch: wire::encode_batch(batch)?,
            },
            self.config.watchdog,
        );
        let response = match response {
            Ok(response) => response,
            Err(error) => return Err(self.after_error(error).in_batch(batch.batch_no)),
        };
        match response {
            Response::Stepped { out } => {
                let out = wire::decode_out(&out)?;
                Ok(out)
            }
            Response::Error(error) => Err(error.in_batch(batch.batch_no)),
            other => Err(unexpected(&other).batch(batch.batch_no)),
        }
    }
}

trait InBatch {
    fn in_batch(self, batch: u64) -> Self;
}

impl InBatch for ScriptError {
    fn in_batch(self, batch: u64) -> Self {
        if self.batch_no().is_some() {
            self
        } else {
            self.batch(batch)
        }
    }
}

fn unexpected(response: &Response) -> ScriptError {
    ScriptError::new(
        Phase::Host,
        Code::WorkerCrash,
        format!("工作进程回了非预期消息：{}", response_kind(response)),
    )
    .advice("宿主与工作进程版本不一致；停止脚本并要求重新加载")
}

fn response_kind(response: &Response) -> &'static str {
    match response {
        Response::Welcome { .. } => "welcome",
        Response::Loaded { .. } => "loaded",
        Response::Inited { .. } => "inited",
        Response::Stepped { .. } => "stepped",
        Response::Error(_) => "error",
        Response::Bye => "bye",
    }
}

/// 一条与子进程的管道连接。
struct Connection {
    child: Child,
    stdin: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    rx: Receiver<Vec<u8>>,
    reader: Option<JoinHandle<()>>,
    dead: bool,
    /// 子进程是否已经被 kill/wait 过（`kill_tree` 的幂等键）。
    ///
    /// 注意别拿 `dead` 当幂等键：`request()` 的超时/断开路径会**先**置 `dead = true`
    /// 再调 `kill_tree`，用 `dead` 当守卫会把真正的杀进程跳掉，留下一个还在自旋的
    /// 孤儿 worker，宿主则卡在 reader 线程上等不到 EOF。
    reaped: bool,
    /// 本进程私有的空工作目录（退出时删）。
    private_dir: Option<PathBuf>,
}

impl Connection {
    fn spawn(program: &Path, role: Role, _watchdog: Duration) -> Result<Self, ScriptError> {
        if !program.exists() {
            return Err(ScriptError::new(
                Phase::Load,
                Code::WorkerUnavailable,
                format!("工作进程不存在：{}", program.display()),
            )
            .advice("确认 openape-script-worker 与宿主同目录随包分发"));
        }
        // 私有空目录当 cwd：工作进程不继承 daemon 的工作目录，跑脚本时即使有
        // 相对路径也落不到现场工程上。
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let private_dir = std::env::temp_dir().join(format!(
            "openape-script-worker-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&private_dir).map_err(|error| {
            ScriptError::new(
                Phase::Host,
                Code::WorkerUnavailable,
                format!("建不了工作进程私有目录 {}：{error}", private_dir.display()),
            )
        })?;
        // cwd 换成私有目录之后，相对路径的 worker 就不再指向原处了：先钉成绝对路径。
        let program = program
            .canonicalize()
            .unwrap_or_else(|_| program.to_path_buf());
        let mut command = Command::new(&program);
        command.current_dir(&private_dir);
        // 最小环境：只留角色标记与系统必需项。现场目录、令牌、代理设置一概不传。
        command.env_clear().env(
            "OPENAPE_SCRIPT_ROLE",
            match role {
                Role::Compile => "compile",
                Role::Run => "run",
            },
        );
        if cfg!(windows)
            && let Ok(root) = std::env::var("SystemRoot")
        {
            command.env("SystemRoot", root);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // 自己一个进程组：超时可以整组杀掉，不牵连 daemon。
            command.process_group(0);
        }
        let mut child = command.spawn().map_err(|error| {
            ScriptError::new(
                Phase::Load,
                Code::WorkerUnavailable,
                format!("拉不起工作进程 {}：{error}", program.display()),
            )
        })?;
        let pipe = child.stdin.take();
        let (stdin, requests) = std::sync::mpsc::sync_channel::<Vec<u8>>(1);
        let stdout = child.stdout.take().ok_or_else(|| {
            ScriptError::new(
                Phase::Host,
                Code::WorkerUnavailable,
                "工作进程没有标准输出管道",
            )
        })?;
        let (tx, rx) = channel();
        let reader = thread::spawn(move || {
            let mut stdout = stdout;
            let Some(mut pipe) = pipe else { return };
            // 管道写入也可能阻塞。读写共用一个线程，宿主独立计时并可终止子进程。
            for request in requests {
                if pipe
                    .write_all(&(request.len() as u32).to_le_bytes())
                    .and_then(|()| pipe.write_all(&request))
                    .and_then(|()| pipe.flush())
                    .is_err()
                {
                    return;
                }
                let mut header = [0u8; 4];
                if stdout.read_exact(&mut header).is_err() {
                    return;
                }
                let len = u32::from_le_bytes(header) as usize;
                if len > limits::WIRE_MESSAGE_BYTES {
                    return;
                }
                let mut payload = vec![0u8; len];
                if stdout.read_exact(&mut payload).is_err() {
                    return;
                }
                if tx.send(payload).is_err() {
                    return;
                }
            }
        });
        Ok(Self {
            child,
            stdin: Some(stdin),
            rx,
            reader: Some(reader),
            dead: false,
            reaped: false,
            private_dir: Some(private_dir),
        })
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn alive(&self) -> bool {
        !self.dead
    }

    fn request(&mut self, request: Request, timeout: Duration) -> Result<Response, ScriptError> {
        if self.dead {
            return Err(ScriptError::new(
                Phase::Host,
                Code::WorkerCrash,
                "工作进程已停止",
            ));
        }
        let payload = ipc::encode_request(&request)?;
        if self
            .stdin
            .as_ref()
            .is_none_or(|stdin| stdin.try_send(payload).is_err())
        {
            self.dead = true;
            self.kill_tree();
            return Err(ScriptError::new(
                Phase::Host,
                Code::WorkerCrash,
                "写不进工作进程管道：子进程已退出",
            ));
        }
        match self.rx.recv_timeout(timeout) {
            Ok(payload) => {
                let response = ipc::decode_response(&payload)?;
                Ok(response)
            }
            Err(RecvTimeoutError::Timeout) => {
                self.dead = true;
                self.kill_tree();
                Err(ScriptError::new(
                    Phase::Step,
                    Code::Timeout,
                    format!("工作进程超过看门狗期限 {} 毫秒未回", timeout.as_millis()),
                )
                .advice("宿主已终止该脚本进程；下一次调用会自动拉起新进程并沿用上次提交的状态"))
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.dead = true;
                self.kill_tree();
                Err(ScriptError::new(
                    Phase::Step,
                    Code::WorkerCrash,
                    "工作进程在执行中退出",
                ))
            }
        }
    }

    /// 杀掉子进程并回收句柄（幂等）。
    ///
    /// 只用 `child.kill()`：工作进程里没有启动子进程的 API（见 tests/sandbox.rs），
    /// 不需要按进程组杀。外部 `kill` 一律不用——本机 procps-ng 4.0.4 的
    /// `kill -KILL -<pgid>` 返回 0 却没有真的杀到进程组，既不可靠又多一次 fork，
    /// 而这条路径上（worker 刚死、pid 可能已被复用）外打的负号 kill 杀伤面不可控。
    fn kill_tree(&mut self) {
        self.dead = true;
        if self.reaped {
            return;
        }
        self.reaped = true;
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// 收摊：先请求退出，再兜底杀树。
    fn terminate(&mut self) {
        if !self.dead {
            let _ = self.request(Request::Shutdown, Duration::from_millis(200));
        }
        self.kill_tree();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.kill_tree();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if let Some(dir) = self.private_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// 在工作进程里直接跑一整套最小样例（自检用）：编译 → 初始化 → 一批。
pub fn probe_roundtrip(program: &std::path::Path) -> Result<BatchOut, ScriptError> {
    let mut engine = WorkerEngine::new(WorkerConfig::new(program.to_path_buf()));
    let source = r#"
function init(config) return { generation = config.generation } end
function step(state, batch) return { { key = "n", physical = batch.batch_no } }, {} end
"#;
    let compiled = engine.load(source, &LoadOptions::default())?;
    let config = InitConfig {
        config_digest: "probe".to_owned(),
        generation: 0,
        fields: 0,
        limits: Limits::default(),
    };
    let state = engine.init(&compiled, &config)?;
    engine.step(&compiled, &state, &BatchIn::empty(1, 0, 1, 1_000))
}
