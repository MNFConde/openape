//! 现场脚本宿主：接口契约、内嵌执行后端、制品缓存与受限工作进程。
//!
//! 分四块，边界按"谁能改谁"划：
//!
//! | 模块 | 放什么 | 不放什么 |
//! |---|---|---|
//! | [`abi`] | 宿主接口 v1 的三段式类型、上限、阶段与稳定码 | 引擎细节、IO、文件系统 |
//! | [`wire`] | 跨进程字节流编解码（小端定宽、长度前缀、先验长度再分配） | 判定逻辑 |
//! | [`engine`] | 执行后端接缝与已选定的内嵌 Lua 5.4 后端 | 缓存、进程、宿主策略 |
//! | [`host`] | 批号与代次门、截止期、无状态/有状态策略、原子热替换 | 引擎 API、线格式 |
//!
//! 另外三块是支撑面：[`cache`] 制品缓存、[`supervisor`] 受限工作进程看护、
//! [`vectors`] 各后端共用的适配测试向量与 Rust 对照。
//!
//! 选型与实测依据见 `docs/17-script.md`（证据）与 `docs/decisions.md` D-38（决定）。

#![forbid(unsafe_code)]

pub mod abi;
pub mod cache;
pub mod engine;
pub mod error;
pub mod host;
pub mod metrics;
pub mod protocol;
pub mod rustref;
pub mod supervisor;
pub mod vectors;
pub mod wire;
pub mod worker;

pub use abi::{
    ABI_VERSION, ArtifactMeta, BatchIn, BatchOut, Code, DtoIn, InitConfig, Limits, LoadOptions,
    Phase, RawFrameIn, SignalIn, SignalOut, SourceLocation, StateEntry, StateSnapshot, StateValue,
    TxIntent,
};
pub use cache::{ArtifactCache, CacheKey};
pub use engine::{Capability, Compiled, Engine};
pub use error::ScriptError;
pub use host::{HostConfig, ScriptHost, StepOutcome, SwapOutcome};
pub use supervisor::{WorkerConfig, WorkerEngine};
