//! 宿主与受限工作进程之间的消息。
//!
//! 传输复用现有机制：一条管道一对消息，4 字节小端长度前缀 + 载荷（[`crate::wire`]
//! 的定宽小端约定）。编译与执行都在子进程里，daemon 只持有 IPC 连接——脚本
//! 崩溃、挂死、吃满内存都只会打掉子进程（M9-03.07）。
//!
//! 每条消息都带阶段标签；不认识标签整条拒收，不做"忽略未知字段"的宽容解析。

use crate::abi::{Code, Limits, Phase, SourceLocation, limits};
use crate::error::ScriptError;
use crate::wire::{Reader, WireResult, Writer};

// 净额之外还有版本与条目数，每项至多两个长度前缀和一个类型标签。
const MAX_STATE_WIRE_BYTES: usize = 8 + limits::STATE_BYTES + 9 * limits::STATE_ENTRIES;

/// 请求标签。
pub mod request {
    /// 握手：ABI 与引擎名。
    pub const HELLO: u8 = 1;
    /// 编译源码。
    pub const LOAD: u8 = 2;
    /// 初始化实例。
    pub const INIT: u8 = 3;
    /// 执行一批。
    pub const STEP: u8 = 4;
    /// 退出。
    pub const SHUTDOWN: u8 = 5;
}

/// 响应标签。
pub mod response {
    /// 握手应答。
    pub const WELCOME: u8 = 0x81;
    /// 编译结果。
    pub const LOADED: u8 = 0x82;
    /// 初始化结果。
    pub const INITED: u8 = 0x83;
    /// 执行结果。
    pub const STEPPED: u8 = 0x84;
    /// 错误。
    pub const ERROR: u8 = 0x8F;
    /// 告别。
    pub const BYE: u8 = 0x85;
}

/// 一条请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// 握手。
    Hello {
        /// ABI 版本。
        abi: u16,
        /// 期望的引擎名（空串表示不挑）。
        engine: String,
    },
    /// 编译源码。`options` 是 [`crate::wire::encode_options`] 的字节。
    Load {
        /// 编码后的编译选项。
        options: Vec<u8>,
        /// 源码。
        source: String,
    },
    /// 初始化。制品元信息与字节码一起给，子进程自己决定是否重载。
    Init {
        /// 编码后的 [`crate::abi::ArtifactMeta`]。
        meta: Vec<u8>,
        /// 制品字节。
        bytecode: Vec<u8>,
        /// 配置摘要。
        config_digest: String,
        /// 配置代次。
        generation: u64,
        /// 字段数。
        fields: u32,
        /// 限额（指令、内存、状态）。
        limits: Limits,
    },
    /// 执行一批。`state` 是 [`crate::wire::encode_state`] 的字节。
    Step {
        /// 编码后的状态快照。
        state: Vec<u8>,
        /// 编码后的输入批。
        batch: Vec<u8>,
    },
    /// 退出。
    Shutdown,
}

/// 一条响应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    /// 握手应答。
    Welcome {
        /// ABI 版本。
        abi: u16,
        /// 引擎名。
        engine: String,
        /// 版本串。
        version: String,
        /// 目标平台。
        target: String,
    },
    /// 编译完成。
    Loaded {
        /// 编码后的制品元信息。
        meta: Vec<u8>,
        /// 制品字节。
        bytecode: Vec<u8>,
    },
    /// 初始化完成。
    Inited {
        /// 编码后的状态快照。
        state: Vec<u8>,
    },
    /// 执行完成。
    Stepped {
        /// 编码后的输出批。
        out: Vec<u8>,
    },
    /// 失败。
    Error(Box<ScriptError>),
    /// 告别。
    Bye,
}

/// 编码请求。
pub fn encode_request(request: &Request) -> WireResult<Vec<u8>> {
    let mut w = Writer::new();
    match request {
        Request::Hello { abi, engine } => {
            w.u8(request::HELLO).u16(*abi);
            w.text(engine, limits::KEY_BYTES)?;
        }
        Request::Load { options, source } => {
            w.u8(request::LOAD);
            w.bytes(options, limits::WIRE_MESSAGE_BYTES)?;
            w.text(source, limits::SOURCE_BYTES)?;
        }
        Request::Init {
            meta,
            bytecode,
            config_digest,
            generation,
            fields,
            limits: cap,
        } => {
            w.u8(request::INIT);
            w.bytes(meta, 4096)?;
            w.bytes(bytecode, limits::WIRE_MESSAGE_BYTES)?;
            w.text(config_digest, limits::KEY_BYTES)?;
            w.u64(*generation)
                .u32(*fields)
                .u64(cap.step_instructions)
                .u64(cap.load_instructions)
                .u64(cap.memory_bytes as u64)
                .u64(cap.state_bytes as u64);
        }
        Request::Step { state, batch } => {
            w.u8(request::STEP);
            w.bytes(state, MAX_STATE_WIRE_BYTES)?;
            w.bytes(batch, limits::WIRE_MESSAGE_BYTES)?;
        }
        Request::Shutdown => {
            w.u8(request::SHUTDOWN);
        }
    }
    Ok(w.into_vec())
}

/// 解码请求。
pub fn decode_request(bytes: &[u8]) -> WireResult<Request> {
    let mut r = Reader::new(bytes);
    let tag = r.u8()?;
    let request = match tag {
        request::HELLO => Request::Hello {
            abi: r.u16()?,
            engine: r.text(limits::KEY_BYTES)?,
        },
        request::LOAD => Request::Load {
            options: r.bytes(limits::WIRE_MESSAGE_BYTES)?,
            source: r.text(limits::SOURCE_BYTES)?,
        },
        request::INIT => Request::Init {
            meta: r.bytes(4096)?,
            bytecode: r.bytes(limits::WIRE_MESSAGE_BYTES)?,
            config_digest: r.text(limits::KEY_BYTES)?,
            generation: r.u64()?,
            fields: r.u32()?,
            limits: Limits {
                step_instructions: r.u64()?,
                load_instructions: r.u64()?,
                memory_bytes: r.u64()? as usize,
                state_bytes: r.u64()? as usize,
            },
        },
        request::STEP => Request::Step {
            state: r.bytes(MAX_STATE_WIRE_BYTES)?,
            batch: r.bytes(limits::WIRE_MESSAGE_BYTES)?,
        },
        request::SHUTDOWN => Request::Shutdown,
        other => {
            return Err(unknown_tag(other));
        }
    };
    r.finish()?;
    Ok(request)
}

/// 编码响应。
pub fn encode_response(response: &Response) -> WireResult<Vec<u8>> {
    let mut w = Writer::new();
    match response {
        Response::Welcome {
            abi,
            engine,
            version,
            target,
        } => {
            w.u8(response::WELCOME).u16(*abi);
            w.text(engine, limits::KEY_BYTES)?;
            w.text(version, limits::TEXT_BYTES)?;
            w.text(target, limits::KEY_BYTES)?;
        }
        Response::Loaded { meta, bytecode } => {
            w.u8(response::LOADED);
            w.bytes(meta, 4096)?;
            w.bytes(bytecode, limits::WIRE_MESSAGE_BYTES)?;
        }
        Response::Inited { state } => {
            w.u8(response::INITED);
            w.bytes(state, MAX_STATE_WIRE_BYTES)?;
        }
        Response::Stepped { out } => {
            w.u8(response::STEPPED);
            w.bytes(out, limits::WIRE_MESSAGE_BYTES)?;
        }
        Response::Error(error) => {
            w.u8(response::ERROR);
            let payload = encode_error(error)?;
            w.bytes(&payload, 8192)?;
        }
        Response::Bye => {
            w.u8(response::BYE);
        }
    }
    Ok(w.into_vec())
}

/// 解码响应。
pub fn decode_response(bytes: &[u8]) -> WireResult<Response> {
    let mut r = Reader::new(bytes);
    let tag = r.u8()?;
    let response = match tag {
        response::WELCOME => Response::Welcome {
            abi: r.u16()?,
            engine: r.text(limits::KEY_BYTES)?,
            version: r.text(limits::TEXT_BYTES)?,
            target: r.text(limits::KEY_BYTES)?,
        },
        response::LOADED => Response::Loaded {
            meta: r.bytes(4096)?,
            bytecode: r.bytes(limits::WIRE_MESSAGE_BYTES)?,
        },
        response::INITED => Response::Inited {
            state: r.bytes(MAX_STATE_WIRE_BYTES)?,
        },
        response::STEPPED => Response::Stepped {
            out: r.bytes(limits::WIRE_MESSAGE_BYTES)?,
        },
        response::ERROR => {
            let payload = r.bytes(8192)?;
            Response::Error(Box::new(decode_error(&payload)?))
        }
        response::BYE => Response::Bye,
        other => return Err(unknown_tag(other)),
    };
    r.finish()?;
    Ok(response)
}

/// 编码一条错误。字段固定，缺的项写 0 而不是省略。
pub fn encode_error(error: &ScriptError) -> WireResult<Vec<u8>> {
    let mut w = Writer::new();
    w.u8(phase_code(error.phase()));
    w.u8(code_code(error.code()));
    match error.location() {
        Some(location) => {
            w.u8(1)
                .u32(location.line)
                .u32(location.column)
                .u32(location.length);
        }
        None => {
            w.u8(0);
        }
    }
    match error.batch_no() {
        Some(batch) => {
            w.u8(1);
            w.u64(batch);
        }
        None => {
            w.u8(0);
        }
    }
    w.text(error.message(), limits::TEXT_BYTES)?;
    match error.expected() {
        Some(text) => {
            w.u8(1);
            w.text(text, limits::TEXT_BYTES)?;
        }
        None => {
            w.u8(0);
        }
    }
    match error.actual() {
        Some(text) => {
            w.u8(1);
            w.text(text, limits::TEXT_BYTES)?;
        }
        None => {
            w.u8(0);
        }
    }
    w.text(error.next_step(), limits::TEXT_BYTES)?;
    Ok(w.into_vec())
}

/// 解码一条错误。
pub fn decode_error(bytes: &[u8]) -> WireResult<ScriptError> {
    let mut r = Reader::new(bytes);
    let phase = decode_phase(r.u8()?)?;
    let code = decode_code(r.u8()?)?;
    let location = if r.u8()? == 1 {
        Some(SourceLocation::new(r.u32()?, r.u32()?, r.u32()?))
    } else {
        None
    };
    let batch = if r.u8()? == 1 { Some(r.u64()?) } else { None };
    let message = r.text(limits::TEXT_BYTES)?;
    let expected = if r.u8()? == 1 {
        Some(r.text(limits::TEXT_BYTES)?)
    } else {
        None
    };
    let actual = if r.u8()? == 1 {
        Some(r.text(limits::TEXT_BYTES)?)
    } else {
        None
    };
    let next_step = r.text(limits::TEXT_BYTES)?;
    r.finish()?;
    let mut error = ScriptError::new(phase, code, message);
    if let Some(location) = location {
        error = error.at(location);
    }
    if let Some(batch) = batch {
        error = error.batch(batch);
    }
    if let (Some(expected), Some(actual)) = (expected, actual) {
        error = error.expect(expected, actual);
    }
    Ok(error.advice(next_step))
}

fn unknown_tag(tag: u8) -> ScriptError {
    ScriptError::new(
        Phase::Host,
        Code::OutOfRange,
        format!("消息标签 {tag:#04x} 未知"),
    )
    .advice("协议版本不匹配：宿主与工作进程必须同版本随包分发")
}

fn phase_code(phase: Phase) -> u8 {
    match phase {
        Phase::Load => 0,
        Phase::Compile => 1,
        Phase::Init => 2,
        Phase::Step => 3,
        Phase::Host => 4,
    }
}

fn decode_phase(code: u8) -> WireResult<Phase> {
    Ok(match code {
        0 => Phase::Load,
        1 => Phase::Compile,
        2 => Phase::Init,
        3 => Phase::Step,
        4 => Phase::Host,
        other => {
            return Err(ScriptError::new(
                Phase::Host,
                Code::OutOfRange,
                format!("阶段码 {other} 未知"),
            ));
        }
    })
}

/// 稳定码的线编号。新增码只准往后加。
fn code_code(code: Code) -> u8 {
    match code {
        Code::AbiUnknown => 1,
        Code::LimitsExceeded => 2,
        Code::SourceTooLarge => 3,
        Code::SyntaxError => 4,
        Code::MissingEntry => 5,
        Code::CompileFailed => 6,
        Code::RuntimeError => 7,
        Code::TypeError => 8,
        Code::BadBatchNo => 9,
        Code::StaleGeneration => 10,
        Code::NonFinite => 11,
        Code::StateTooLarge => 12,
        Code::DuplicateKey => 13,
        Code::OutOfRange => 14,
        Code::MalformedFrame => 15,
        Code::UnauthorizedIntent => 16,
        Code::Timeout => 17,
        Code::WorkerCrash => 18,
        Code::WorkerUnavailable => 19,
        Code::CacheCorrupt => 20,
        Code::DeadlineMissed => 21,
        Code::NotCompiled => 22,
        Code::Busy => 23,
    }
}

fn decode_code(code: u8) -> WireResult<Code> {
    Ok(match code {
        1 => Code::AbiUnknown,
        2 => Code::LimitsExceeded,
        3 => Code::SourceTooLarge,
        4 => Code::SyntaxError,
        5 => Code::MissingEntry,
        6 => Code::CompileFailed,
        7 => Code::RuntimeError,
        8 => Code::TypeError,
        9 => Code::BadBatchNo,
        10 => Code::StaleGeneration,
        11 => Code::NonFinite,
        12 => Code::StateTooLarge,
        13 => Code::DuplicateKey,
        14 => Code::OutOfRange,
        15 => Code::MalformedFrame,
        16 => Code::UnauthorizedIntent,
        17 => Code::Timeout,
        18 => Code::WorkerCrash,
        19 => Code::WorkerUnavailable,
        20 => Code::CacheCorrupt,
        21 => Code::DeadlineMissed,
        22 => Code::NotCompiled,
        23 => Code::Busy,
        other => {
            return Err(ScriptError::new(
                Phase::Host,
                Code::OutOfRange,
                format!("稳定码编号 {other} 未知"),
            ));
        }
    })
}
