//! 内嵌 Lua 5.4 后端（mlua 0.12.3，vendored 随包编译）。
//!
//! 选型依据见 [docs/decisions.md D-38](../../docs/decisions.md)：同负载实测下
//! 唯一同时满足"64 位整数全幅、按指令计数可抢占、包增量与常驻内存最小"的候选。
//!
//! 沙箱口径：
//!
//! - 只装 `STRING` / `MATH` / `TABLE` 三个标准库，`io`、`os`、`package`、
//!   `debug`、`coroutine` 一律不装；
//! - `load` / `loadfile` / `dofile` / `string.dump` 在实例建好后显式置空——
//!   脚本不能自造字节码再要求 VM 执行（那等于把外来字节码放进进程）；
//! - 单次 `load` / `step` 有指令预算（按 N 条指令一次的计数钩子强制），
//!   到顶即中断；堆内存有硬上限（Lua 分配器拒绝即报错）；
//! - 没有 FFI：本后端编译的 Lua 5.4 不带任何外部调用接口。
//!
//! 状态语义：`init(config)` 返回状态表，`step(state, batch)` 原地更新状态表并
//! 返回 `(outputs, intents)`。宿主每批把状态快照喂进 VM、跑完再取回，因此
//! "失败不提交候选状态"与"状态迁移"都不依赖引擎内部细节。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::cache::sha256_hex;
use mlua::{Function, HookTriggers, Lua, LuaOptions, StdLib, Table, Value, VmState};

use crate::abi::{
    ABI_VERSION, ArtifactMeta, BatchIn, BatchOut, Code, InitConfig, Limits, LoadOptions, Phase,
    SignalOut, SourceLocation, StateEntry, StateSnapshot, StateValue, TxIntent, limits,
};
use crate::engine::{Compiled, Engine};
use crate::error::{ScriptError, json_string};

/// 后端名。日志与缓存键里用它，不用来分支。
pub const ENGINE: &str = "lua54";
/// 前端与引擎版本串（进入缓存键）。
pub const VERSION: &str = "mlua 0.12.3 / lua 5.4.8 (lua-src 551.1.1)";

/// 钩子粒度下限与上限：太小则每拍都在调钩子，太大则抢不动长循环。
const MIN_HOOK_STEP: u64 = 1_000;
const MAX_HOOK_STEP: u64 = 1_000_000;

/// 内嵌 Lua 5.4 引擎。
pub struct LuaEngine {
    lua: Lua,
    /// 当前已实例化的制品摘要（避免每批重载）。
    instantiated: Option<String>,
    /// 钩子命中计数与"预算耗尽"标记。
    hook_calls: Arc<AtomicU64>,
    hook_tripped: Arc<AtomicBool>,
    /// 预算耗尽时脚本正跑在第几行（0 = 没拿到）。
    hook_line: Arc<AtomicU32>,
    /// `function init(` / `function step(` 的定义行（0 = 没找到）。
    ///
    /// 步内校验类错误（输出类型不对、非有限值、状态类型不对）是宿主在读返回值时
    /// 发现的，Lua 那边没有报错、也就没有真实位置；这时给的就是入口函数定义行，
    /// 列号记 0——**不编行号**。
    entry_lines: (u32, u32),
    /// 宿主登记的限额（init 时落地，step 沿用）。
    limits: Limits,
}

impl LuaEngine {
    /// 新建引擎实例。每次调用都是一个全新沙箱。
    ///
    /// 建沙箱只能失败在分配器耗尽上——那种情况下整进程已经无法继续，因此这里
    /// 显式 expect 并把理由写清楚，而不是悄悄退化成"没有沙箱"。
    #[allow(clippy::expect_used)]
    pub fn new() -> Self {
        let lua = Lua::new_with(
            StdLib::STRING | StdLib::MATH | StdLib::TABLE,
            LuaOptions::default(),
        )
        .expect("建立 Lua 沙箱失败");
        deny_escape_hatches(&lua);
        Self {
            lua,
            instantiated: None,
            hook_calls: Arc::new(AtomicU64::new(0)),
            hook_tripped: Arc::new(AtomicBool::new(false)),
            hook_line: Arc::new(AtomicU32::new(0)),
            entry_lines: (0, 0),
            limits: Limits::default(),
        }
    }

    /// 安装按指令计数的钩子。每次 `load` / `step` 前重置计数。
    fn arm_budget(&mut self, budget: u64) {
        let nth = (budget / 8).clamp(MIN_HOOK_STEP, MAX_HOOK_STEP);
        let allowed = budget / nth + 2;
        let calls = self.hook_calls.clone();
        let _ = self.hook_tripped.swap(false, Ordering::SeqCst);
        calls.store(0, Ordering::SeqCst);
        let tripped = self.hook_tripped.clone();
        let line = self.hook_line.clone();
        let _ = line.swap(0, Ordering::SeqCst);
        let result = self.lua.set_hook(
            HookTriggers::new().every_nth_instruction(nth as u32),
            move |_, debug| {
                if calls.fetch_add(1, Ordering::Relaxed) + 1 > allowed {
                    tripped.store(true, Ordering::SeqCst);
                    // 这条是 Lua 调试接口报的真实当前行，不是猜的。
                    if let Some(current) = debug.current_line() {
                        line.store(current as u32, Ordering::SeqCst);
                    }
                    return Err(mlua::Error::runtime("指令预算耗尽"));
                }
                Ok(VmState::Continue)
            },
        );
        if result.is_err() {
            // 装不上钩子等于没有可终止性保证，宁可拒跑也不放过。
            self.hook_tripped.store(true, Ordering::SeqCst);
        }
    }

    /// 把 mlua 错误翻成带阶段、稳定码与位置的诊断。
    fn translate(&self, phase: Phase, error: mlua::Error) -> ScriptError {
        let text = error.to_string();
        let location = parse_lua_location(&text);
        if self.hook_tripped.load(Ordering::SeqCst) {
            // 预算耗尽时优先用钩子看到的那一行（真实当前行），拿不到才留空。
            let hook_line = self.hook_line.load(Ordering::SeqCst);
            let location = if hook_line > 0 {
                Some(SourceLocation::new(hook_line, 0, 0))
            } else {
                location
            };
            return ScriptError::new(
                Phase::Step,
                Code::LimitsExceeded,
                "脚本超出指令预算，已中断",
            )
            .at_opt(location);
        }
        let code = match phase {
            Phase::Load | Phase::Compile => {
                if text.contains("expected") || text.contains("near") || text.contains("unexpected")
                {
                    Code::SyntaxError
                } else {
                    Code::CompileFailed
                }
            }
            _ => {
                if text.contains("not enough memory") {
                    Code::LimitsExceeded
                } else {
                    Code::RuntimeError
                }
            }
        };
        ScriptError::new(phase, code, clean_message(&text)).at_opt(location)
    }

    /// 确保 VM 里装的就是这份制品。
    fn ensure(&mut self, artifact: &Compiled) -> Result<(), ScriptError> {
        if self.instantiated.as_deref() == Some(artifact.meta.artifact_digest.as_str()) {
            return Ok(());
        }
        // 换制品＝换沙箱：旧全局与旧函数一律不留。
        let lua = Lua::new_with(
            StdLib::STRING | StdLib::MATH | StdLib::TABLE,
            LuaOptions::default(),
        )
        .map_err(|e| self.translate(Phase::Load, e))?;
        deny_escape_hatches(&lua);
        // 换沙箱必须同时换上限：新 Lua 不套 `set_memory_limit` 就是"没有上限"，
        // 脚本一个 `string.rep` 循环能把整台机器吃空（WSL 上表现为服务直接挂掉，
        // 而不是脚本报错）。这条与 `load()` 里的设置是同一件事的两个入口。
        let limit = self.limits.memory_bytes;
        lua.set_memory_limit(limit)
            .map_err(|e| self.translate(Phase::Load, e))?;
        self.lua = lua;
        self.arm_budget(self.limits.load_instructions);
        let loaded = self
            .lua
            .load(artifact.bytecode.as_slice())
            .set_mode(mlua::chunk::ChunkMode::Binary)
            .set_name("openape-script")
            .into_function()
            .map_err(|e| self.translate(Phase::Load, e))?;
        loaded
            .call::<()>(())
            .map_err(|e| self.translate(Phase::Load, e))?;
        check_entry(&self.lua)?;
        self.instantiated = Some(artifact.meta.artifact_digest.clone());
        Ok(())
    }
}

impl Default for LuaEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine for LuaEngine {
    fn name(&self) -> &'static str {
        ENGINE
    }

    fn version(&self) -> &'static str {
        VERSION
    }

    fn target(&self) -> &'static str {
        crate::engine::target_tag()
    }

    fn load(&mut self, source: &str, options: &LoadOptions) -> Result<Compiled, ScriptError> {
        if options.abi != ABI_VERSION {
            return Err(ScriptError::new(
                Phase::Load,
                Code::AbiUnknown,
                format!("不支持的 ABI 版本 {}", options.abi),
            )
            .expect(ABI_VERSION.to_string(), options.abi.to_string()));
        }
        if source.len() > limits::SOURCE_BYTES {
            return Err(ScriptError::new(
                Phase::Load,
                Code::SourceTooLarge,
                format!("源码 {} 字节超过上限", source.len()),
            )
            .expect(
                format!("≤ {} 字节", limits::SOURCE_BYTES),
                format!("{} 字节", source.len()),
            ));
        }
        let lua = Lua::new_with(
            StdLib::STRING | StdLib::MATH | StdLib::TABLE,
            LuaOptions::default(),
        )
        .map_err(|e| self.translate(Phase::Load, e))?;
        deny_escape_hatches(&lua);
        lua.set_memory_limit(options.limits.memory_bytes)
            .map_err(|e| self.translate(Phase::Compile, e))?;
        self.lua = lua;
        self.instantiated = None;
        // 装载选项就是这一实例的限额来源：之后 `init` / `step` 的换沙箱路径
        // 都按它设内存上限。
        self.limits = options.limits;
        self.entry_lines = crate::error::entry_lines(source);
        self.arm_budget(options.limits.load_instructions);
        let chunk = self
            .lua
            .load(source)
            .set_name(&options.entry)
            .into_function()
            .map_err(|e| self.translate(Phase::Compile, e))?;
        // 试跑一次装载块：入口缺失要在 load 阶段就报，不留到第一拍。
        chunk
            .call::<()>(())
            .map_err(|e| self.translate(Phase::Compile, e))?;
        check_entry(&self.lua)?;
        let bytecode = chunk.dump(false);
        if bytecode.len() > limits::WIRE_MESSAGE_BYTES {
            return Err(ScriptError::new(
                Phase::Compile,
                Code::LimitsExceeded,
                format!("字节码 {} 字节超过上限", bytecode.len()),
            ));
        }
        let meta = ArtifactMeta {
            engine: ENGINE.to_owned(),
            engine_version: VERSION.to_owned(),
            target: self.target().to_owned(),
            abi: ABI_VERSION,
            source_digest: sha256_hex(source.as_bytes()),
            options_digest: sha256_hex(&crate::wire::encode_options(options)?),
            artifact_digest: sha256_hex(&bytecode),
            artifact_bytes: bytecode.len(),
        };
        Ok(Compiled { meta, bytecode })
    }

    fn init(
        &mut self,
        artifact: &Compiled,
        config: &InitConfig,
    ) -> Result<StateSnapshot, ScriptError> {
        self.limits = config.limits;
        self.ensure(artifact)?;
        self.arm_budget(config.limits.load_instructions);
        let init: Function = self
            .lua
            .globals()
            .get("init")
            .map_err(|_| missing_entry("init"))?;
        let table = self
            .lua
            .create_table()
            .map_err(|e| self.translate(Phase::Init, e))?;
        table
            .set("config_digest", config.config_digest.as_str())
            .and(table.set("generation", config.generation))
            .and(table.set("fields", config.fields))
            .map_err(|e| self.translate(Phase::Init, e))?;
        let state: Value = init
            .call(table)
            .map_err(|e| self.translate(Phase::Init, e))?;
        let version = match self.lua.globals().get::<Value>("state_version") {
            Ok(Value::Integer(v)) => u32::try_from(v).unwrap_or(0),
            Ok(Value::Number(v)) if v.is_finite() && v >= 0.0 => v as u32,
            _ => 0,
        };
        let entries = match state {
            Value::Nil => Vec::new(),
            Value::Table(table) => self
                .table_to_state(&table)
                .map_err(|error| self.at_entry(error, Phase::Init))?,
            other => {
                return Err(self.at_entry(
                    ScriptError::new(
                        Phase::Init,
                        Code::TypeError,
                        format!("init 必须返回状态表，实测返回 {}", other.type_name()),
                    ),
                    Phase::Init,
                ));
            }
        };
        Ok(StateSnapshot { version, entries })
    }

    fn step(
        &mut self,
        artifact: &Compiled,
        state: &StateSnapshot,
        batch: &BatchIn,
    ) -> Result<BatchOut, ScriptError> {
        self.ensure(artifact)?;
        self.arm_budget(self.limits.step_instructions);
        let step: Function = self
            .lua
            .globals()
            .get("step")
            .map_err(|_| missing_entry("step"))?;
        let state_table = self
            .state_to_table(&state.entries)
            .map_err(|error| self.at_entry(error, Phase::Step))?;
        let batch_table = self
            .batch_to_table(batch)
            .map_err(|e| self.at_entry(e, Phase::Step).batch(batch.batch_no))?;
        let (outputs, intents): (Value, Value) = step
            .call((state_table.clone(), batch_table))
            .map_err(|e| self.translate(Phase::Step, e).batch(batch.batch_no))?;
        let outputs = self
            .read_outputs(outputs, batch.batch_no)
            .map_err(|error| self.at_entry(error, Phase::Step))?;
        let intents = self
            .read_intents(intents, batch.batch_no)
            .map_err(|error| self.at_entry(error, Phase::Step))?;
        let state = self
            .table_to_state(&state_table)
            .map_err(|error| self.at_entry(error, Phase::Step))?;
        Ok(BatchOut {
            outputs,
            state,
            intents,
        })
    }
}

impl LuaEngine {
    /// 给"宿主读返回值时才发现"的错误补上入口函数定义行（列号记 0）。
    ///
    /// 这类错误 Lua 侧没报错，没有真实列号；给的是 `function init(` /
    /// `function step(` 的定义行，明确到"哪个入口、从第几行开始"，不编造行号。
    fn at_entry(&self, error: ScriptError, phase: Phase) -> ScriptError {
        let line = match phase {
            Phase::Init => self.entry_lines.0,
            _ => self.entry_lines.1,
        };
        if line == 0 {
            error
        } else {
            error.at_opt(Some(SourceLocation::new(line, 0, 0)))
        }
    }

    fn batch_to_table(&self, batch: &BatchIn) -> Result<Table, ScriptError> {
        let table = self
            .lua
            .create_table()
            .map_err(|e| self.translate(Phase::Step, e))?;
        let set = |result: mlua::Result<()>| -> Result<(), ScriptError> {
            result.map_err(|e| self.translate(Phase::Step, e))
        };
        set(table.set("batch_no", batch.batch_no))?;
        set(table.set("generation", batch.generation))?;
        set(table.set("epoch", batch.epoch))?;
        set(table.set("time_us", batch.time_us))?;
        set(table.set("seq", batch.seq))?;

        let frames = self
            .lua
            .create_table()
            .map_err(|e| self.translate(Phase::Step, e))?;
        for (index, frame) in batch.frames.iter().enumerate() {
            let item = self
                .lua
                .create_table()
                .map_err(|e| self.translate(Phase::Step, e))?;
            set(item.set("id", frame.id))?;
            set(item.set("extended", frame.extended))?;
            let data = self
                .lua
                .create_string(frame.data.as_slice())
                .map_err(|e| self.translate(Phase::Step, e))?;
            set(item.set("data", data))?;
            set(frames.set(index + 1, item))?;
        }
        set(table.set("frames", frames))?;

        let dtos = self
            .lua
            .create_table()
            .map_err(|e| self.translate(Phase::Step, e))?;
        for (index, dto) in batch.dtos.iter().enumerate() {
            let item = self
                .lua
                .create_table()
                .map_err(|e| self.translate(Phase::Step, e))?;
            set(item.set("odt", dto.odt))?;
            let data = self
                .lua
                .create_string(dto.data.as_slice())
                .map_err(|e| self.translate(Phase::Step, e))?;
            set(item.set("data", data))?;
            set(dtos.set(index + 1, item))?;
        }
        set(table.set("dtos", dtos))?;

        let signals = self
            .lua
            .create_table()
            .map_err(|e| self.translate(Phase::Step, e))?;
        for (index, signal) in batch.signals.iter().enumerate() {
            let item = self
                .lua
                .create_table()
                .map_err(|e| self.translate(Phase::Step, e))?;
            set(item.set("key", signal.key.as_str()))?;
            set(item.set("raw", signal.raw))?;
            set(item.set("physical", signal.physical))?;
            set(signals.set(index + 1, item))?;
        }
        set(table.set("signals", signals))?;
        Ok(table)
    }

    fn state_to_table(&self, entries: &[StateEntry]) -> Result<Table, ScriptError> {
        let table = self
            .lua
            .create_table()
            .map_err(|e| self.translate(Phase::Step, e))?;
        for entry in entries {
            match &entry.value {
                StateValue::Int(v) => table
                    .set(entry.key.as_str(), *v)
                    .map_err(|e| self.translate(Phase::Step, e))?,
                StateValue::Float(v) => table
                    .set(entry.key.as_str(), *v)
                    .map_err(|e| self.translate(Phase::Step, e))?,
                StateValue::Text(v) => table
                    .set(entry.key.as_str(), v.as_str())
                    .map_err(|e| self.translate(Phase::Step, e))?,
            }
        }
        Ok(table)
    }

    fn table_to_state(&self, table: &Table) -> Result<Vec<StateEntry>, ScriptError> {
        let mut entries = Vec::new();
        let mut total = 0usize;
        for pair in table.pairs::<Value, Value>() {
            let (key, value) = pair.map_err(|e| self.translate(Phase::Step, e))?;
            let key = match key {
                Value::String(text) => text.to_str().map_err(|_| {
                    ScriptError::new(Phase::Step, Code::TypeError, "状态键必须是 UTF-8 文本")
                })?,
                other => {
                    return Err(ScriptError::new(
                        Phase::Step,
                        Code::TypeError,
                        format!("状态键必须是文本，实测 {}", other.type_name()),
                    ));
                }
            };
            if key.len() > limits::KEY_BYTES {
                return Err(ScriptError::new(
                    Phase::Step,
                    Code::LimitsExceeded,
                    format!("状态键 {} 字节超过上限 {}", key.len(), limits::KEY_BYTES),
                ));
            }
            let value = match value {
                Value::Integer(v) => StateValue::Int(v),
                Value::Number(v) => {
                    if !v.is_finite() {
                        return Err(ScriptError::new(
                            Phase::Step,
                            Code::NonFinite,
                            format!("状态 {key} 是非有限浮点"),
                        ));
                    }
                    StateValue::Float(v)
                }
                Value::String(text) => {
                    let text = text.to_str().map_err(|_| {
                        ScriptError::new(
                            Phase::Step,
                            Code::TypeError,
                            format!("状态 {key} 不是 UTF-8 文本"),
                        )
                    })?;
                    if text.len() > limits::TEXT_BYTES {
                        return Err(ScriptError::new(
                            Phase::Step,
                            Code::LimitsExceeded,
                            format!("状态 {key} 文本超过上限"),
                        ));
                    }
                    StateValue::Text(text.to_string())
                }
                other => {
                    return Err(ScriptError::new(
                        Phase::Step,
                        Code::TypeError,
                        format!(
                            "状态 {key} 只接受整数、浮点或文本，实测 {}",
                            other.type_name()
                        ),
                    ));
                }
            };
            total += key.len()
                + match &value {
                    StateValue::Text(v) => v.len(),
                    _ => 8,
                };
            if total > limits::STATE_BYTES {
                return Err(ScriptError::new(
                    Phase::Step,
                    Code::StateTooLarge,
                    format!("状态字节总量 {total} 超过上限 {}", limits::STATE_BYTES),
                ));
            }
            entries.push(StateEntry {
                key: key.to_string(),
                value,
            });
            if entries.len() > limits::STATE_ENTRIES {
                return Err(ScriptError::new(
                    Phase::Step,
                    Code::LimitsExceeded,
                    format!("状态条目超过上限 {}", limits::STATE_ENTRIES),
                ));
            }
        }
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(entries)
    }

    fn read_outputs(&self, value: Value, batch_no: u64) -> Result<Vec<SignalOut>, ScriptError> {
        let Value::Table(table) = value else {
            if value.is_nil() {
                return Ok(Vec::new());
            }
            return Err(ScriptError::new(
                Phase::Step,
                Code::TypeError,
                format!("step 第一个返回值必须是输出表，实测 {}", value.type_name()),
            )
            .batch(batch_no));
        };
        let mut outputs = Vec::new();
        for item in table.sequence_values::<Value>() {
            let item = item.map_err(|e| self.translate(Phase::Step, e))?;
            let Value::Table(entry) = item else {
                return Err(
                    ScriptError::new(Phase::Step, Code::TypeError, "输出项必须是表")
                        .batch(batch_no),
                );
            };
            let key: String = entry.get("key").map_err(|_| {
                ScriptError::new(Phase::Step, Code::TypeError, "输出项缺 key").batch(batch_no)
            })?;
            if key.len() > limits::KEY_BYTES {
                return Err(ScriptError::new(
                    Phase::Step,
                    Code::LimitsExceeded,
                    format!("输出键 {} 超过长度上限", key.len()),
                )
                .batch(batch_no));
            }
            let physical: f64 = entry.get("physical").map_err(|_| {
                ScriptError::new(Phase::Step, Code::TypeError, "输出项缺 physical").batch(batch_no)
            })?;
            if !physical.is_finite() {
                return Err(ScriptError::new(
                    Phase::Step,
                    Code::NonFinite,
                    format!("输出 {key} 是非有限浮点"),
                )
                .batch(batch_no));
            }
            outputs.push(SignalOut { key, physical });
            if outputs.len() > limits::OUTPUTS {
                return Err(ScriptError::new(
                    Phase::Step,
                    Code::LimitsExceeded,
                    format!("输出条数超过上限 {}", limits::OUTPUTS),
                )
                .batch(batch_no));
            }
        }
        Ok(outputs)
    }

    fn read_intents(&self, value: Value, batch_no: u64) -> Result<Vec<TxIntent>, ScriptError> {
        let Value::Table(table) = value else {
            if value.is_nil() {
                return Ok(Vec::new());
            }
            return Err(ScriptError::new(
                Phase::Step,
                Code::TypeError,
                format!("step 第二个返回值必须是意图表，实测 {}", value.type_name()),
            )
            .batch(batch_no));
        };
        let mut intents = Vec::new();
        for item in table.sequence_values::<Value>() {
            let item = item.map_err(|e| self.translate(Phase::Step, e))?;
            let Value::Table(entry) = item else {
                return Err(
                    ScriptError::new(Phase::Step, Code::TypeError, "意图项必须是表")
                        .batch(batch_no),
                );
            };
            let id: i64 = entry.get("id").map_err(|_| {
                ScriptError::new(Phase::Step, Code::TypeError, "意图项缺 id").batch(batch_no)
            })?;
            let id = u32::try_from(id).map_err(|_| {
                ScriptError::new(Phase::Step, Code::OutOfRange, format!("意图 id {id} 越界"))
                    .batch(batch_no)
            })?;
            let address: i64 = entry.get("address").map_err(|_| {
                ScriptError::new(Phase::Step, Code::TypeError, "意图项缺 address").batch(batch_no)
            })?;
            if address < 0 {
                return Err(ScriptError::new(
                    Phase::Step,
                    Code::OutOfRange,
                    format!("意图地址 {address} 为负"),
                )
                .batch(batch_no));
            }
            let data: mlua::LuaString = entry.get("data").map_err(|_| {
                ScriptError::new(Phase::Step, Code::TypeError, "意图项缺 data").batch(batch_no)
            })?;
            let data = data.as_bytes().to_vec();
            if data.len() > limits::INTENT_BYTES {
                return Err(ScriptError::new(
                    Phase::Step,
                    Code::OutOfRange,
                    format!(
                        "意图字节数 {} 超过上限 {}",
                        data.len(),
                        limits::INTENT_BYTES
                    ),
                )
                .batch(batch_no));
            }
            intents.push(TxIntent {
                id,
                address: address as u64,
                data,
            });
            if intents.len() > limits::INTENTS {
                return Err(ScriptError::new(
                    Phase::Step,
                    Code::LimitsExceeded,
                    format!("意图条数超过上限 {}", limits::INTENTS),
                )
                .batch(batch_no));
            }
        }
        Ok(intents)
    }
}

/// 把逃逸接口显式置空。`io`/`os`/`package`/`debug` 本来就没装，这里补掉 base
/// 库里的动态加载入口与 `string.dump`。
fn deny_escape_hatches(lua: &Lua) {
    let globals = lua.globals();
    for name in ["load", "loadstring", "loadfile", "dofile", "collectgarbage"] {
        let _ = globals.set(name, Value::Nil);
    }
    if let Ok(string) = globals.get::<Table>("string") {
        let _ = string.set("dump", Value::Nil);
    }
}

/// 入口检查：`init` 与 `step` 必须都是函数。
fn check_entry(lua: &Lua) -> Result<(), ScriptError> {
    for name in ["init", "step"] {
        let value: Value = lua.globals().get(name).map_err(|_| missing_entry(name))?;
        if !matches!(value, Value::Function(_)) {
            return Err(missing_entry(name));
        }
    }
    Ok(())
}

fn missing_entry(name: &str) -> ScriptError {
    ScriptError::new(
        Phase::Compile,
        Code::MissingEntry,
        format!("缺少入口函数 {name}"),
    )
    .expect(
        format!("全局函数 {name}(...)"),
        match name {
            "init" => "init(config)",
            _ => "step(state, batch)",
        },
    )
    .advice(format!(
        "脚本必须在顶层定义 `function {name}(...)`，且 step 返回 (outputs, intents)"
    ))
}

/// 从 mlua 错误文案里抠出行号。Lua 只给行，列固定 1。
pub fn parse_lua_location(message: &str) -> Option<SourceLocation> {
    let bytes = message.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b':' {
            let start = index + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start && end < bytes.len() && bytes[end] == b':' {
                let line: u32 = message[start..end].parse().ok()?;
                return Some(SourceLocation::new(line, 1, 0));
            }
        }
        index += 1;
    }
    None
}

/// 洗掉引擎前缀，只留人能读的一句。Lua 的消息形如
/// `runtime error: [string "main"]:4: attempt to index a nil value`。
fn clean_message(text: &str) -> String {
    let line = text.lines().next().unwrap_or(text).trim();
    let line = line
        .strip_prefix("runtime error: ")
        .or_else(|| line.strip_prefix("syntax error: "))
        .unwrap_or(line);
    match line.find('[') {
        Some(index) if line[index..].starts_with("[string") => {
            let rest = &line[index..];
            match rest.find("]:") {
                Some(end) => rest[end + 2..].trim_start().to_owned(),
                None => line.to_owned(),
            }
        }
        _ => line.to_owned(),
    }
}

/// 诊断 JSON 组装用（避免上层重复转义）。
pub fn quote(text: &str) -> String {
    json_string(text)
}
