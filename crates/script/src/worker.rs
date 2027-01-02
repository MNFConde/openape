//! 受限工作进程的运行主体。
//!
//! 同一个二进制按角色分两种权限：
//!
//! | 角色 | 允许的请求 | 不许做 |
//! |---|---|---|
//! | `compile` | `Hello` / `Load` / `Shutdown` | 执行脚本、保留状态 |
//! | `run` | `Hello` / `Init` / `Step` / `Shutdown` | 编译新源码 |
//!
//! 编译与执行分两个进程，是为了让"运行脚本不可继承编译权限"这条能落到进程
//! 边界上：角色由父进程在拉起时用 `OPENAPE_SCRIPT_ROLE` 指定，子进程拒绝越界
//! 请求（不是靠调用方自觉）。

use std::io::{self, Read, Write};

use crate::abi::{ABI_VERSION, Code, InitConfig, Limits, Phase, limits};
use crate::engine::lua::LuaEngine;
use crate::engine::{Compiled, Engine};
use crate::error::ScriptError;
use crate::protocol::{self as ipc, Request, Response};
use crate::wire;

/// 工作进程角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// 只编译。
    Compile,
    /// 只执行。
    Run,
}

impl Role {
    /// 从环境变量 `OPENAPE_SCRIPT_ROLE` 读角色。缺省为 `run`（最小权限）。
    pub fn from_env() -> Self {
        match std::env::var("OPENAPE_SCRIPT_ROLE").as_deref() {
            Ok("compile") => Self::Compile,
            _ => Self::Run,
        }
    }

    /// IPC 生命周期命令对两种角色开放；ABI 业务请求必须逐项授权。
    /// 新请求没有默认权限，新增 Request 变体时这里必须一起审查。
    fn authorize(self, request: &Request) -> Result<(), ScriptError> {
        match (self, request) {
            (_, Request::Hello { .. } | Request::Shutdown)
            | (Self::Compile, Request::Load { .. })
            | (Self::Run, Request::Init { .. } | Request::Step { .. }) => Ok(()),
            (Self::Run, Request::Load { .. }) => {
                Err(
                    ScriptError::new(Phase::Load, Code::Busy, "运行角色不接受编译请求")
                        .advice("编译走独立的 compile 工作进程，执行进程只载入已编译制品"),
                )
            }
            (Self::Compile, Request::Init { .. }) => Err(ScriptError::new(
                Phase::Init,
                Code::Busy,
                "编译角色不接受初始化请求",
            )),
            // 编译进程不持有已初始化制品，维持旧版错误码。
            (Self::Compile, Request::Step { .. }) => Err(ScriptError::new(
                Phase::Step,
                Code::NotCompiled,
                "尚未初始化制品",
            )),
        }
    }
}

/// 工作进程里的服务体。测试可直接驱动它，不必起子进程。
pub struct WorkerService {
    role: Role,
    engine: Box<dyn Engine>,
    artifact: Option<Compiled>,
    limits: Limits,
}

impl WorkerService {
    /// 新建服务体。
    pub fn new(role: Role) -> Self {
        Self {
            role,
            engine: Box::new(LuaEngine::new()),
            artifact: None,
            limits: Limits::default(),
        }
    }

    /// 处理一条请求。任何错误都翻成 `Response::Error`，不让进程因脚本问题退出。
    pub fn handle(&mut self, request: Request) -> Response {
        match self.dispatch(request) {
            Ok(response) => response,
            Err(error) => Response::Error(Box::new(error)),
        }
    }

    fn dispatch(&mut self, request: Request) -> Result<Response, ScriptError> {
        self.role.authorize(&request)?;
        match request {
            Request::Hello { abi, engine } => {
                if abi != ABI_VERSION {
                    return Err(ScriptError::new(
                        Phase::Load,
                        Code::AbiUnknown,
                        format!("工作进程实现 ABI {ABI_VERSION}，请求的是 {abi}"),
                    )
                    .expect(ABI_VERSION.to_string(), abi.to_string()));
                }
                if !engine.is_empty() && engine != self.engine.name() {
                    return Err(ScriptError::new(
                        Phase::Load,
                        Code::AbiUnknown,
                        format!("请求引擎 {engine}，本进程是 {}", self.engine.name()),
                    ));
                }
                Ok(Response::Welcome {
                    abi: ABI_VERSION,
                    engine: self.engine.name().to_owned(),
                    version: self.engine.version().to_owned(),
                    target: self.engine.target().to_owned(),
                })
            }
            Request::Load { options, source } => {
                let options = wire::decode_options(&options)?;
                if source.len() > limits::SOURCE_BYTES {
                    return Err(ScriptError::new(
                        Phase::Load,
                        Code::SourceTooLarge,
                        format!("源码 {} 字节超过上限", source.len()),
                    ));
                }
                let compiled = self.engine.load(&source, &options)?;
                Ok(Response::Loaded {
                    meta: wire::encode_meta(&compiled.meta)?,
                    bytecode: compiled.bytecode,
                })
            }
            Request::Init {
                meta,
                bytecode,
                config_digest,
                generation,
                fields,
                limits: cap,
            } => {
                let meta = wire::decode_meta(&meta)?;
                if meta.abi != ABI_VERSION {
                    return Err(ScriptError::new(
                        Phase::Load,
                        Code::AbiUnknown,
                        format!("制品 ABI {} 与本进程 ABI {ABI_VERSION} 不符", meta.abi),
                    ));
                }
                if meta.engine != self.engine.name() {
                    return Err(ScriptError::new(
                        Phase::Load,
                        Code::AbiUnknown,
                        format!(
                            "制品引擎 {} 与本进程 {} 不符",
                            meta.engine,
                            self.engine.name()
                        ),
                    ));
                }
                let compiled = Compiled { meta, bytecode };
                self.limits = cap;
                let config = InitConfig {
                    config_digest,
                    generation,
                    fields,
                    limits: cap,
                };
                let state = self.engine.init(&compiled, &config)?;
                self.artifact = Some(compiled);
                Ok(Response::Inited {
                    state: wire::encode_state(&state)?,
                })
            }
            Request::Step { state, batch } => {
                let Some(artifact) = self.artifact.clone() else {
                    return Err(ScriptError::new(
                        Phase::Step,
                        Code::NotCompiled,
                        "尚未初始化制品",
                    ));
                };
                let state = wire::decode_state(&state)?;
                let batch = wire::decode_batch(&batch)?;
                let out = self.engine.step(&artifact, &state, &batch)?;
                Ok(Response::Stepped {
                    out: wire::encode_out(&out)?,
                })
            }
            Request::Shutdown => Ok(Response::Bye),
        }
    }
}

/// 工作进程主循环。返回进程退出码。
pub fn run_worker() -> i32 {
    let role = Role::from_env();
    let mut service = WorkerService::new(role);
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    loop {
        let payload = match read_frame(&mut reader) {
            Ok(Some(payload)) => payload,
            Ok(None) => return 0,
            Err(error) => {
                // 管道坏了（父进程没了）：直接退，别赖着。
                if error.kind() == io::ErrorKind::UnexpectedEof {
                    return 0;
                }
                return 1;
            }
        };
        let response = match ipc::decode_request(&payload) {
            Ok(request) => {
                let shutdown = matches!(request, Request::Shutdown);
                let response = service.handle(request);
                if shutdown {
                    let encoded = ipc::encode_response(&response).unwrap_or_default();
                    let _ = write_frame(&mut writer, &encoded);
                    return 0;
                }
                response
            }
            Err(error) => Response::Error(Box::new(error.in_phase(Phase::Host).advice(
                "宿主与工作进程必须同版本随包分发；检查是否有旧版 openape-script-worker 残留",
            ))),
        };
        let encoded = match ipc::encode_response(&response) {
            Ok(encoded) => encoded,
            Err(_) => return 1,
        };
        if write_frame(&mut writer, &encoded).is_err() {
            return 0;
        }
    }
}

/// 读一帧：4 字节小端长度 + 载荷。超限即拒（不按声明长度分配）。
fn read_frame(reader: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let len = u32::from_le_bytes(header) as usize;
    if len > limits::WIRE_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "消息长度超过上限",
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    Ok(Some(payload))
}

/// 写一帧并立刻刷出。
fn write_frame(writer: &mut (impl Write + ?Sized), payload: &[u8]) -> io::Result<()> {
    let header = (payload.len() as u32).to_le_bytes();
    writer.write_all(&header)?;
    writer.write_all(payload)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_run_role_may_dispatch_step_even_before_payload_decoding() {
        let step = Request::Step {
            state: Vec::new(),
            batch: Vec::new(),
        };
        assert!(Role::Run.authorize(&step).is_ok());
        let err = Role::Compile
            .authorize(&step)
            .expect_err("编译进程不可执行脚本");
        assert_eq!((err.phase(), err.code()), (Phase::Step, Code::NotCompiled));
        for role in [Role::Run, Role::Compile] {
            assert!(role.authorize(&Request::Shutdown).is_ok());
            assert!(
                role.authorize(&Request::Hello {
                    abi: ABI_VERSION,
                    engine: "lua54".to_owned()
                })
                .is_ok()
            );
        }
    }
}
