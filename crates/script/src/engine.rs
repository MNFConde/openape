//! 执行后端接缝：三段式接口与已选定的内嵌 Lua 5.4 后端。
//!
//! 只有本模块指名具体后端，上层（宿主、工作进程、缓存）一律经 [`Engine`]
//! 走——按后端名分支是架构违规（[`docs/11-architecture-layers.md`]）：
//! 换后端要改的是这一处注册，不是上层的一堆 `if`。
//!
//! [`docs/11-architecture-layers.md`]: ../../docs/11-architecture-layers.md

pub mod lua;

use crate::abi::{ArtifactMeta, BatchIn, BatchOut, InitConfig, LoadOptions, StateSnapshot};
use crate::abi::{Code, Phase, limits};
use crate::error::ScriptError;

pub(crate) fn check_artifact_size(size: usize) -> Result<(), ScriptError> {
    if size > limits::WIRE_MESSAGE_BYTES {
        return Err(ScriptError::new(
            Phase::Compile,
            Code::LimitsExceeded,
            format!("字节码 {size} 字节超过上限"),
        ));
    }
    Ok(())
}

/// 已编译的只读制品。字节由后端产生，宿主只拿元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    /// 制品元信息（缓存键与校验依据）。
    pub meta: ArtifactMeta,
    /// 制品字节（内嵌后端的字节码）。
    pub bytecode: Vec<u8>,
}

/// 执行后端。实现必须满足：
///
/// - `load` 幂等：同一源码与选项产出同一 `source_digest` / `artifact_digest`；
/// - `init` 不读外部状态：同一制品 + 同一配置摘要产出同一初始状态；
/// - `step` 纯函数式：给定同一 `BatchIn` 与同一状态，输出与状态确定不变；
/// - 任何失败路径都不留下半提交状态（候选状态由调用方决定是否采用）。
pub trait Engine: Send {
    /// 后端名（日志与缓存键用，不用来分支）。
    fn name(&self) -> &'static str;
    /// 前端与引擎版本串。
    fn version(&self) -> &'static str;
    /// 目标架构与特性串。
    fn target(&self) -> &'static str;

    /// 装载并编译源码。
    fn load(&mut self, source: &str, options: &LoadOptions) -> Result<Compiled, ScriptError>;

    /// 用配置摘要初始化实例状态。
    fn init(
        &mut self,
        artifact: &Compiled,
        config: &InitConfig,
    ) -> Result<StateSnapshot, ScriptError>;

    /// 执行一批，返回输出批（含候选状态与事务意图）。
    fn step(
        &mut self,
        artifact: &Compiled,
        state: &StateSnapshot,
        batch: &BatchIn,
    ) -> Result<BatchOut, ScriptError>;
}

/// 能力探测：后端名、版本、目标、ABI 与资源上限。
///
/// 供 `openape script capabilities` 与 MCP/skill 的 `capabilities` 工具回答"这个
/// 包能跑什么、限额多少"——用户不必猜。
pub struct Capability {
    /// 后端名。
    pub engine: String,
    /// 版本串。
    pub version: String,
    /// 目标平台。
    pub target: String,
    /// ABI 版本。
    pub abi: u16,
    /// 默认限额。
    pub limits: crate::abi::Limits,
    /// 未开启的能力（沙箱承诺：没有 FFI、文件、网络、子进程）。
    pub denied: Vec<&'static str>,
}

impl Capability {
    /// 探测当前构建。
    pub fn probe() -> Self {
        let engine = lua::LuaEngine::new();
        Self {
            engine: engine.name().to_owned(),
            version: engine.version().to_owned(),
            target: engine.target().to_owned(),
            abi: crate::abi::ABI_VERSION,
            limits: crate::abi::Limits::default(),
            denied: vec![
                "ffi", "io", "os", "package", "debug", "loadfile", "dofile", "load",
            ],
        }
    }

    /// 一行 JSON。
    pub fn to_json(&self) -> String {
        let denied: Vec<String> = self
            .denied
            .iter()
            .map(|label| crate::error::json_string(label))
            .collect();
        format!(
            concat!(
                "{{\"engine\":{},\"version\":{},\"target\":{},\"abi\":{},",
                "\"limits\":{{\"step_instructions\":{},\"load_instructions\":{},",
                "\"memory_bytes\":{},\"state_bytes\":{}}},\"denied\":[{}]}}"
            ),
            crate::error::json_string(&self.engine),
            crate::error::json_string(&self.version),
            crate::error::json_string(&self.target),
            self.abi,
            self.limits.step_instructions,
            self.limits.load_instructions,
            self.limits.memory_bytes,
            self.limits.state_bytes,
            denied.join(","),
        )
    }
}

/// 取当前构建的后端。返回值可直接当 `Box<dyn Engine>` 用。
pub fn default_engine() -> Box<dyn Engine> {
    Box::new(lua::LuaEngine::new())
}

/// 目标平台串：架构与操作系统（缓存键"目标架构/特性"一项）。
pub fn target_tag() -> &'static str {
    target_tag_static()
}

const fn target_tag_static() -> &'static str {
    if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        "x86_64-linux"
    } else if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        "x86_64-windows"
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux")) {
        "aarch64-linux"
    } else {
        "unknown"
    }
}
