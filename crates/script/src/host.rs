//! 脚本宿主：批号与代次门、截止期、无状态/有状态策略与原子热替换。
//!
//! 这一层决定"什么时候能跑、跑完算什么、什么时候换版本"，判定全部在此一处，
//! 引擎与线格式都不重复实现。五条口径：
//!
//! - **批号守序**：跳号、回退、重放整批拒收（无状态也一样）。
//! - **代次门**：`generation` 与当前配置代次不符即拒收，不猜"大概还是同一份"。
//! - **无状态 vs 有状态**：无状态只保留最新待处理批（记录被替换区间）；有状态
//!   缺批即暂停，只能在显式安全重连点重建，禁止跳批沿用旧状态。
//! - **截止期**：入队、开工、提交三处都查剩余时间；过期不启动，迟到结果丢弃。
//! - **意图不丢旧换新**：意图队列满了返回忙，绝不为了放新意图把旧意图挤掉。

use std::collections::{BTreeSet, VecDeque};
use std::time::Instant;

use crate::abi::{
    ABI_VERSION, ArtifactMeta, BatchIn, BatchOut, Code, InitConfig, Limits, LoadOptions, Phase,
    StateSnapshot, TxIntent,
};
use crate::cache::{ArtifactCache, CacheKey, sha256_hex};
use crate::engine::{Compiled, Engine};
use crate::error::ScriptError;
use crate::metrics::{Latency, StageCounters};
use crate::{vectors, wire};

/// 宿主配置。
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// 资源限额。
    pub limits: Limits,
    /// 目标拍周期（微秒）。缺正式 D 时用它统计跨拍比例。
    pub period_us: u64,
    /// 正式截止期 D（微秒）。缺省时只统计跨拍比例，不作硬超时。
    pub deadline_us: Option<u64>,
    /// 是否走有状态路径（缺批即暂停）。默认无状态：只保留最新待处理批。
    pub stateful: bool,
    /// 待处理批上限（两类路径都默认 1）。
    pub max_pending: usize,
    /// 意图队列上限。
    pub max_intents: usize,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            period_us: 1_000,
            deadline_us: None,
            stateful: false,
            max_pending: 1,
            max_intents: 1024,
        }
    }
}

/// 一次提交的结果。
#[derive(Debug)]
pub enum StepOutcome {
    /// 已经提交：输出与候选状态生效，意图入队。
    Committed {
        /// 批号。
        batch_no: u64,
        /// 输出批。
        out: BatchOut,
        /// 宿主往返耗时（微秒，含编码、复制、执行与解码）。
        latency_us: u64,
        /// 是否超过目标周期。
        cross_tick: bool,
    },
    /// 整批拒收（批号、代次、越权意图、脚本报错）。
    Rejected {
        /// 批号。
        batch_no: u64,
        /// 诊断。
        error: ScriptError,
    },
    /// 到期丢弃（过期不启动，或迟到结果）。
    Dropped {
        /// 批号。
        batch_no: u64,
        /// 稳定码（`deadline_missed` 或 `timeout`）。
        code: Code,
    },
    /// 有状态路径因缺批暂停：本批未执行。
    Paused {
        /// 批号。
        batch_no: u64,
        /// 缺了多少批。
        gap: u64,
    },
    /// 队列满或停用待核查。
    Busy {
        /// 批号。
        batch_no: u64,
        /// 诊断。
        error: ScriptError,
    },
}

/// 热替换结果。
#[derive(Debug)]
pub enum SwapOutcome {
    /// 切换成功。
    Switched {
        /// 新代次。
        generation: u64,
        /// 是否携带了状态。
        carried_state: bool,
    },
    /// 拒绝切换，旧版本继续服务。
    Rejected {
        /// 拒绝原因。
        error: ScriptError,
    },
    /// 切换后又回退：旧版本已恢复服务。
    RolledBack {
        /// 说明。
        reason: ScriptError,
    },
    /// 回退失败：脚本已停用待核查。
    Disabled {
        /// 停用原因。
        error: ScriptError,
    },
}

/// 候选预热计划。
///
/// 样例只在候选 VM 上执行，用来验证脚本行为与性能门，不进入宿主输出、状态或
/// 意图队列。宿主会把每个样例的配置代次改为候选代次，批号改为从 1 递增的
/// 样例行号，建链代次 `epoch` 与输入内容保持不变。单次计划最多接受 16 个样例，
/// 每个样例还必须满足 ABI 输入上限。
#[derive(Debug, Clone, Default)]
pub struct WarmupPlan {
    /// 按顺序执行的样例批。空表示只做初始化和状态快照校验。
    pub samples: Vec<BatchIn>,
    /// 单个样例的宿主侧耗时上限（正整数微秒）。`None` 表示只验正确性；`Some` 至少要求
    /// 一个样例，不能在没有测量对象时声称通过性能门。
    pub max_step_us: Option<u64>,
}

/// 单次候选预热允许的样例批数上限。
pub const MAX_WARMUP_SAMPLES: usize = 16;

/// 意图门：只有声明过的可写范围能过。权限、代次、审计由宿主上层再复核。
#[derive(Debug, Clone, Default)]
pub struct IntentGate {
    ranges: Vec<(u64, usize)>,
}

impl IntentGate {
    /// 按（起始地址，字节数）范围表建门。
    pub fn new(ranges: Vec<(u64, usize)>) -> Self {
        Self { ranges }
    }

    /// 允许清单的人话版（给诊断的"期望"字段用，不必让用户去猜）。
    fn allowed_text(&self) -> String {
        if self.ranges.is_empty() {
            return "宿主没有声明任何可写地址".to_owned();
        }
        self.ranges
            .iter()
            .map(|(address, len)| format!("{address:#x}/{len} 字节"))
            .collect::<Vec<_>>()
            .join("、")
    }

    /// 允许清单（写地址与字节数），给上层与工具用。
    pub fn ranges(&self) -> &[(u64, usize)] {
        &self.ranges
    }

    /// 校验一条意图。
    pub fn check(&self, intent: &TxIntent) -> Result<(), ScriptError> {
        let allowed = self
            .ranges
            .iter()
            .any(|(address, len)| intent.address == *address && intent.data.len() == *len);
        if allowed {
            Ok(())
        } else {
            Err(ScriptError::new(
                Phase::Host,
                Code::UnauthorizedIntent,
                format!(
                    "意图地址 {:#x} 长度 {} 不在声明范围内",
                    intent.address,
                    intent.data.len()
                ),
            )
            .expect(
                self.allowed_text(),
                format!("{:#x}/{} 字节", intent.address, intent.data.len()),
            )
            .advice(
                "只对映射里声明为可写的地址发意图；允许清单见上面的期望值，\
                 `openape script samples` 里有带清单的样例",
            ))
        }
    }
}

/// 脚本宿主。
pub struct ScriptHost {
    engine: Box<dyn Engine>,
    artifact: Option<Compiled>,
    init_config: Option<InitConfig>,
    state: StateSnapshot,
    generation: u64,
    epoch: u64,
    last_batch: Option<u64>,
    config: HostConfig,
    gate: IntentGate,
    pending: Option<(BatchIn, Instant)>,
    replaced_from: Option<u64>,
    intents: VecDeque<(u64, TxIntent)>,
    counters: StageCounters,
    latency: Latency,
    warmup_step_us: Vec<u64>,
    cross_ticks: u64,
    paused: bool,
    /// `function step(` 的定义行（列号记 0 用）。宿主门拒收意图时给位置用，
    /// 不编造行号。
    step_line: Option<u32>,
    peak_pending: usize,
    disabled: Option<ScriptError>,
}

impl ScriptHost {
    /// 新建宿主。`engine` 可以是进程内引擎，也可以是经工作进程的代理。
    pub fn new(engine: Box<dyn Engine>, config: HostConfig, gate: IntentGate) -> Self {
        Self {
            engine,
            artifact: None,
            init_config: None,
            state: StateSnapshot::empty(),
            generation: 0,
            epoch: 0,
            last_batch: None,
            config,
            gate,
            pending: None,
            replaced_from: None,
            intents: VecDeque::new(),
            counters: StageCounters::default(),
            latency: Latency::with_capacity(1024),
            warmup_step_us: Vec::new(),
            cross_ticks: 0,
            paused: false,
            peak_pending: 0,
            disabled: None,
            step_line: None,
        }
    }

    /// 装载并编译源码。返回制品元信息。
    pub fn load(
        &mut self,
        source: &str,
        options: &LoadOptions,
    ) -> Result<ArtifactMeta, ScriptError> {
        let compiled = self.compile(source, options)?;
        Ok(self.adopt_load(compiled, source))
    }

    /// 只编译源码，不替换当前已装载制品（显式换版的候选阶段用）。
    pub fn compile(
        &mut self,
        source: &str,
        options: &LoadOptions,
    ) -> Result<Compiled, ScriptError> {
        let mut options = options.clone();
        options.limits = self.config.limits;
        self.engine.load(source, &options)
    }

    /// 经本机受控目录的制品缓存装载并编译源码。
    ///
    /// 缓存目录由宿主显式给定；键含源码摘要、有效编译选项、前端与引擎版本、
    /// ABI、目标架构/特性与映射摘要。命中只用清单与字节摘要都校验通过的制品，
    /// 未命中才编译并原子发布，损坏、错平台或版本变化的条目会重编覆盖。
    pub fn load_cached(
        &mut self,
        source: &str,
        options: &LoadOptions,
        cache: &ArtifactCache,
        mapping_digest: &str,
    ) -> Result<ArtifactMeta, ScriptError> {
        let compiled = self.compile_cached(source, options, cache, mapping_digest)?;
        Ok(self.adopt_load(compiled, source))
    }

    /// 经缓存编译候选制品，但不替换当前已装载制品。
    pub fn compile_cached(
        &mut self,
        source: &str,
        options: &LoadOptions,
        cache: &ArtifactCache,
        mapping_digest: &str,
    ) -> Result<Compiled, ScriptError> {
        let mut options = options.clone();
        options.limits = self.config.limits;
        let key = CacheKey {
            source_digest: sha256_hex(source.as_bytes()),
            options_digest: sha256_hex(&crate::wire::encode_options(&options)?),
            engine_version: self.engine.version().to_owned(),
            abi: ABI_VERSION,
            target: self.engine.target().to_owned(),
            mapping_digest: mapping_digest.to_owned(),
        };
        cache.compile(&key, source, &options, self.engine.as_mut())
    }

    fn adopt_load(&mut self, compiled: Compiled, source: &str) -> ArtifactMeta {
        let meta = compiled.meta.clone();
        self.warmup_step_us.clear();
        self.artifact = Some(compiled);
        self.init_config = None;
        // step 的定义行：宿主门拒收意图时用它做位置，不编行号。
        let step_line = crate::error::entry_lines(source).1;
        self.step_line = (step_line > 0).then_some(step_line);
        meta
    }

    /// 直接装入已编译制品（缓存命中或热替换时用）。
    pub fn install(&mut self, compiled: Compiled) {
        self.warmup_step_us.clear();
        self.artifact = Some(compiled);
    }

    /// 当前制品元信息。
    pub fn artifact(&self) -> Option<&ArtifactMeta> {
        self.artifact.as_ref().map(|compiled| &compiled.meta)
    }

    /// 当前已初始化制品与配置的副本；显式回退时交给 [`Self::rollback`]。
    pub fn rollback_point(&self) -> Option<(Compiled, InitConfig)> {
        Some((self.artifact.clone()?, self.init_config.clone()?))
    }

    /// 初始化：代次变了必须重新 init。
    pub fn init(
        &mut self,
        config_digest: &str,
        generation: u64,
        fields: u32,
    ) -> Result<(), ScriptError> {
        let artifact = self
            .artifact
            .clone()
            .ok_or_else(|| ScriptError::new(Phase::Init, Code::NotCompiled, "尚未编译制品"))?;
        let config = InitConfig {
            config_digest: config_digest.to_owned(),
            generation,
            fields,
            limits: self.config.limits,
        };
        let state = validate_state_snapshot(&self.engine.init(&artifact, &config)?)?;
        self.warmup_step_us.clear();
        self.state = state;
        self.init_config = Some(config);
        self.generation = generation;
        self.last_batch = None;
        self.paused = false;
        Ok(())
    }

    /// 收一批。只做校验与入队——真正的执行在 [`Self::service`]。
    ///
    /// 无状态路径：队列里已有待处理批时**替换**它（只保留最新批），记录被替换
    /// 区间。有状态路径：不替换，后来的批按缺批处理并置暂停，等安全重连点重建。
    pub fn submit(&mut self, batch: BatchIn) -> Result<(), ScriptError> {
        self.counters.received += 1;
        if let Some(error) = self.disabled.clone() {
            self.counters.rejected += 1;
            return Err(error.batch(batch.batch_no));
        }
        if self.artifact.is_none() || self.init_config.is_none() {
            self.counters.rejected += 1;
            return Err(
                ScriptError::new(Phase::Host, Code::NotCompiled, "宿主尚未初始化")
                    .batch(batch.batch_no),
            );
        }
        if batch.generation != self.generation {
            self.counters.rejected += 1;
            return Err(ScriptError::new(
                Phase::Host,
                Code::StaleGeneration,
                format!(
                    "批代次 {} 与当前代次 {} 不符",
                    batch.generation, self.generation
                ),
            )
            .batch(batch.batch_no));
        }
        if batch.epoch < self.epoch {
            self.counters.rejected += 1;
            return Err(ScriptError::new(
                Phase::Host,
                Code::StaleGeneration,
                format!("批建链代次 {} 早于当前 {}", batch.epoch, self.epoch),
            )
            .batch(batch.batch_no));
        }
        if let Some(last) = self.last_batch
            && batch.batch_no <= last
        {
            self.counters.rejected += 1;
            return Err(ScriptError::new(
                Phase::Host,
                Code::BadBatchNo,
                format!("批号 {} 不大于已提交的 {last}", batch.batch_no),
            )
            .batch(batch.batch_no));
        }
        if self.config.stateful {
            if self.pending.is_some() {
                // 有状态：前一批还没跑完就来了新批 → 记缺批并暂停，不替换。
                self.counters.gaps += 1;
                self.counters.dropped += 1;
                self.paused = true;
                return Ok(());
            }
            self.pending = Some((batch, Instant::now()));
            self.peak_pending = self.peak_pending.max(1);
            return Ok(());
        }
        if let Some((old, _)) = self.pending.as_ref() {
            let replaced = old.batch_no;
            self.replaced_from.get_or_insert(replaced);
            self.counters.dropped += 1;
        }
        self.pending = Some((batch, Instant::now()));
        self.peak_pending = self.peak_pending.max(1);
        Ok(())
    }

    /// 观察到的最大排队深度（单实例串行模型下恒为 1）。
    pub fn peak_pending(&self) -> usize {
        self.peak_pending
    }

    /// 当前待处理批数（0 或 1）。夹具用它逐拍核对"没有无限积压"。
    pub fn pending_len(&self) -> usize {
        usize::from(self.pending.is_some())
    }

    /// 处理待处理批。返回本次的结果序列。
    pub fn service(&mut self) -> Vec<StepOutcome> {
        let mut outcomes = Vec::new();
        let Some((batch, queued_at)) = self.pending.take() else {
            return outcomes;
        };
        let batch_no = batch.batch_no;
        if let Some(error) = self.disabled.clone() {
            self.counters.rejected += 1;
            outcomes.push(StepOutcome::Rejected {
                batch_no,
                error: error.batch(batch_no),
            });
            return outcomes;
        }
        // 有状态路径缺批暂停：本批不执行，等显式安全重连点。
        if self.paused {
            self.counters.dropped += 1;
            let gap = match self.last_batch {
                Some(last) => batch_no.saturating_sub(last + 1),
                None => 0,
            };
            outcomes.push(StepOutcome::Paused { batch_no, gap });
            return outcomes;
        }
        // 有状态路径的连续性：批号必须连续，否则暂停（禁止跳批沿用旧状态）。
        if self.config.stateful
            && let Some(last) = self.last_batch
            && batch_no != last + 1
        {
            let gap = batch_no.saturating_sub(last + 1);
            self.counters.gaps += 1;
            self.counters.dropped += 1;
            self.paused = true;
            outcomes.push(StepOutcome::Paused { batch_no, gap });
            return outcomes;
        }
        // 入队到期：过期不启动。
        if let Some(deadline) = self.config.deadline_us
            && queued_at.elapsed().as_micros() as u64 > deadline
        {
            self.counters.dropped += 1;
            outcomes.push(StepOutcome::Dropped {
                batch_no,
                code: Code::DeadlineMissed,
            });
            return outcomes;
        }
        let Some(artifact) = self.artifact.clone() else {
            self.counters.rejected += 1;
            outcomes.push(StepOutcome::Rejected {
                batch_no,
                error: ScriptError::new(Phase::Host, Code::NotCompiled, "宿主尚未装载制品")
                    .batch(batch_no),
            });
            return outcomes;
        };
        self.counters.entered += 1;
        let started = Instant::now();
        let result = self.engine.step(&artifact, &self.state, &batch);
        let latency_us = started.elapsed().as_micros() as u64;
        let out = match result {
            Ok(out) => out,
            Err(error) => {
                // 失败不提交候选状态、不执行意图：状态仍停在上一份。
                self.counters.rejected += 1;
                self.counters.failed += 1;
                outcomes.push(StepOutcome::Rejected {
                    batch_no,
                    error: error.batch(batch_no),
                });
                return outcomes;
            }
        };
        // 意图逐条复核：越权即整批不提交。
        for intent in &out.intents {
            if let Err(error) = self.gate.check(intent) {
                self.counters.rejected += 1;
                self.counters.failed += 1;
                // 越权意图是宿主复核时拒的，Lua 没报错：位置给 step 的定义行。
                let error = match self.step_line {
                    Some(line) => error.at_opt(Some(crate::abi::SourceLocation::new(line, 0, 0))),
                    None => error,
                };
                outcomes.push(StepOutcome::Rejected {
                    batch_no,
                    error: error.batch(batch_no),
                });
                return outcomes;
            }
        }
        // 提交阶段再查一次截止期：迟到结果丢弃，状态不前进。
        if let Some(deadline) = self.config.deadline_us
            && latency_us > deadline
        {
            self.counters.late += 1;
            outcomes.push(StepOutcome::Dropped {
                batch_no,
                code: Code::DeadlineMissed,
            });
            return outcomes;
        }
        // 意图不丢旧换新：队列满了返回忙，旧意图仍在队列里。
        if self.intents.len() + out.intents.len() > self.config.max_intents {
            self.counters.rejected += 1;
            self.counters.failed += 1;
            outcomes.push(StepOutcome::Busy {
                batch_no,
                error: ScriptError::new(Phase::Host, Code::Busy, "意图队列已满，本批不接纳")
                    .advice("等待宿主确认在途意图后再投递；旧意图不会被新意图替换"),
            });
            return outcomes;
        }
        for intent in &out.intents {
            self.intents.push_back((batch_no, intent.clone()));
            self.counters.intents += 1;
        }
        self.state = StateSnapshot {
            version: self.state.version,
            entries: out.state.clone(),
        };
        self.last_batch = Some(batch_no);
        self.latency.record(latency_us);
        let cross_tick = latency_us > self.config.period_us;
        if cross_tick {
            self.cross_ticks += 1;
        }
        self.counters.completed += 1;
        outcomes.push(StepOutcome::Committed {
            batch_no,
            out,
            latency_us,
            cross_tick,
        });
        outcomes
    }

    /// 取走已接纳的意图（宿主上层复核权限、代次、审计后再落到设备）。
    pub fn take_intents(&mut self) -> Vec<(u64, TxIntent)> {
        self.intents.drain(..).collect()
    }

    /// 未确认的意图条数。
    pub fn pending_intents(&self) -> usize {
        self.intents.len()
    }

    /// 设置建链代次。重连后调它，随后必须重新 `init`。
    pub fn set_epoch(&mut self, epoch: u64) {
        self.epoch = epoch;
    }

    /// 当前建链代次。
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// 当前已提交的脚本代次。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 广播读者发生覆盖时，连续的本地批号也不能证明脚本状态连续。
    pub fn input_gap(&mut self) {
        if self.config.stateful && !self.paused {
            self.paused = true;
            self.counters.gaps += 1;
        }
    }

    /// 有状态路径是否暂停在缺批上。
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// 安全重连点重建：清掉暂停，按新批号重新 init，并标记空洞。
    pub fn resume_at_safe_point(
        &mut self,
        generation: u64,
        next_batch: u64,
    ) -> Result<(), ScriptError> {
        let digest = self
            .init_config
            .as_ref()
            .map(|config| config.config_digest.clone())
            .unwrap_or_default();
        let fields = self.init_config.as_ref().map(|c| c.fields).unwrap_or(0);
        self.init(&digest, generation, fields)?;
        self.last_batch = Some(next_batch.wrapping_sub(1));
        self.paused = false;
        Ok(())
    }

    /// 原子热替换（M9-03.18）：停接旧批 → 排空 → 复核代次 → 按状态兼容性切换。
    ///
    /// `expected_generation` 是调用方认为的当前代次；不符即拒（并发换版只有一个
    /// 能成）。返回后旧版本要么继续服务（`Rejected`），要么已被替换（`Switched`），
    /// 要么停用待核查（`Disabled`）。
    pub fn swap(
        &mut self,
        next: Compiled,
        config_digest: &str,
        expected_generation: u64,
        stateful: bool,
    ) -> SwapOutcome {
        self.swap_with_warmup(
            next,
            config_digest,
            expected_generation,
            stateful,
            &WarmupPlan::default(),
        )
    }

    /// 带样例与性能门的热替换。
    ///
    /// 候选先完成初始化、状态快照校验和有状态兼容迁移，再按计划执行样例。样例的
    /// 状态从迁移后的待激活状态副本开始，其输出、状态与意图全部丢弃，随后恢复
    /// 旧 VM、重新初始化候选并再次迁移当前状态，确保样例不会污染即将生效的 VM
    /// 或真实状态。任一步失败都恢复旧版；旧版也恢复不了时停用待核查。
    pub fn swap_with_warmup(
        &mut self,
        next: Compiled,
        config_digest: &str,
        expected_generation: u64,
        stateful: bool,
        warmup: &WarmupPlan,
    ) -> SwapOutcome {
        if let Some(error) = self.disabled.clone() {
            return SwapOutcome::Disabled { error };
        }
        if warmup.samples.len() > MAX_WARMUP_SAMPLES {
            return SwapOutcome::Rejected {
                error: ScriptError::new(
                    Phase::Host,
                    Code::LimitsExceeded,
                    format!(
                        "候选预热计划有 {} 个样例，超过上限 {MAX_WARMUP_SAMPLES}",
                        warmup.samples.len()
                    ),
                )
                .advice("保留代表性样例；完整性能基准走独立固定任务集"),
            };
        }
        if warmup.max_step_us == Some(0) {
            return SwapOutcome::Rejected {
                error: ScriptError::new(
                    Phase::Host,
                    Code::LimitsExceeded,
                    "候选单批性能预算必须大于零",
                ),
            };
        }
        if warmup.samples.is_empty() && warmup.max_step_us.is_some() {
            return SwapOutcome::Rejected {
                error: ScriptError::new(
                    Phase::Host,
                    Code::LimitsExceeded,
                    "指定了候选性能门，但预热样例为空",
                )
                .advice("至少提供一个代表样例，或去掉性能门只做初始化与迁移校验"),
            };
        }
        // 1. 停接旧批并排空：待处理批先跑完（或按截止期丢弃），不留半批状态。
        let _ = self.service();
        // 2. 复核代次：别人已经换过就拒，不覆盖他人的切换。
        if expected_generation != self.generation {
            return SwapOutcome::Rejected {
                error: ScriptError::new(
                    Phase::Host,
                    Code::StaleGeneration,
                    format!(
                        "切换基线代次 {expected_generation} 与当前代次 {} 不符",
                        self.generation
                    ),
                )
                .advice("重新读取有效配置与代次后再发起切换"),
            };
        }
        // 3. 任一路径带未决事务时不许切：意图还没被确认，切成新状态等于把旧账
        //    抹掉。
        if !self.intents.is_empty() {
            return SwapOutcome::Rejected {
                error: ScriptError::new(
                    Phase::Host,
                    Code::Busy,
                    format!("还有 {} 条未确认的事务意图", self.intents.len()),
                )
                .advice("等在途意图收尾后再切换"),
            };
        }
        if self.paused {
            return SwapOutcome::Rejected {
                error: ScriptError::new(
                    Phase::Host,
                    Code::Busy,
                    "缺口暂停期间不能通过切换绕过安全恢复",
                ),
            };
        }
        // 4. 试初始化新制品：失败则旧版继续服务。
        let Some(generation) = self.generation.checked_add(1) else {
            return SwapOutcome::Rejected {
                error: ScriptError::new(Phase::Host, Code::StaleGeneration, "脚本代次已耗尽"),
            };
        };
        let config = InitConfig {
            config_digest: config_digest.to_owned(),
            generation,
            fields: self.init_config.as_ref().map(|c| c.fields).unwrap_or(0),
            limits: self.config.limits,
        };
        let (mut state, mut carried) = match self.prepare_candidate(&next, &config, stateful) {
            Ok(prepared) => prepared,
            Err(error) => return self.restore_after_failed_swap(error),
        };
        // 5. 候选样例与性能门。样例从迁移后的待激活状态副本开始，绝不提交到宿主。
        let mut timings = Vec::new();
        if !warmup.samples.is_empty() {
            timings = match self.warm_candidate_samples(&next, &state, generation, warmup) {
                Ok(times) => times,
                Err(error) => return self.restore_after_failed_swap(error),
            };
            // 样例可能改变 VM 内部全局量。先装回旧版，再重新初始化候选，确保即将
            // 生效的是干净 VM，而不是带着样例副作用的实例。
            if let Err(error) = self.restore_previous_engine() {
                let error = ScriptError::new(
                    Phase::Host,
                    error.code(),
                    format!("候选预热后无法恢复旧版本（{error}），已停用"),
                )
                .advice("先隔离当前脚本进程，核查旧制品为何不能重新初始化");
                self.disable(error.clone());
                return SwapOutcome::Disabled { error };
            }
            match self.prepare_candidate(&next, &config, stateful) {
                Ok((clean_state, clean_carried)) => {
                    state = clean_state;
                    carried = clean_carried;
                }
                Err(error) => return self.restore_after_failed_swap(error),
            }
        }
        self.warmup_step_us = timings;
        self.artifact = Some(next);
        self.init_config = Some(config);
        self.state = state;
        self.generation = generation;
        self.last_batch = None;
        self.paused = false;
        SwapOutcome::Switched {
            generation,
            carried_state: carried,
        }
    }

    /// 初始化候选并验证快照和状态迁移，返回待激活状态及是否移交状态。
    fn prepare_candidate(
        &mut self,
        candidate: &Compiled,
        config: &InitConfig,
        stateful: bool,
    ) -> Result<(StateSnapshot, bool), ScriptError> {
        let fresh = validate_state_snapshot(&self.engine.init(candidate, config)?)?;
        if stateful || self.config.stateful {
            Ok((migrate(&self.state, fresh)?, true))
        } else {
            Ok((fresh, false))
        }
    }

    /// 在迁移后的待激活状态副本上顺序执行样例。输出、状态和意图只做完整校验，
    /// 不提交给宿主。
    fn warm_candidate_samples(
        &mut self,
        candidate: &Compiled,
        pending_state: &StateSnapshot,
        generation: u64,
        plan: &WarmupPlan,
    ) -> Result<Vec<u64>, ScriptError> {
        let mut timings = Vec::with_capacity(plan.samples.len());
        let mut state = pending_state.clone();
        for (index, sample) in plan.samples.iter().enumerate() {
            let mut batch = sample.clone();
            batch.batch_no = (index as u64).saturating_add(1);
            batch.generation = generation;
            let encoded_batch = wire::encode_batch(&batch)?;
            let decoded_batch = wire::decode_batch(&encoded_batch)?;
            if decoded_batch != batch {
                return Err(ScriptError::new(
                    Phase::Host,
                    Code::RuntimeError,
                    format!("候选样例 {} 的输入往返不一致", index + 1),
                ));
            }
            let started = Instant::now();
            let out = self.engine.step(candidate, &state, &decoded_batch)?;
            // 跨进程后端会走一遍线格式；进程内后端也按同一契约核对，不能把超限、
            // 重复键或非有限值带进候选准入结论。
            let encoded = wire::encode_out(&out)?;
            let decoded = wire::decode_out(&encoded)?;
            if decoded != out {
                return Err(ScriptError::new(
                    Phase::Host,
                    Code::RuntimeError,
                    format!("候选样例 {} 的输出往返不一致", index + 1),
                ));
            }
            if out.intents.len() > self.config.max_intents {
                return Err(ScriptError::new(
                    Phase::Host,
                    Code::Busy,
                    format!(
                        "候选样例 {} 产生 {} 条意图，超过宿主上限 {}",
                        index + 1,
                        out.intents.len(),
                        self.config.max_intents
                    ),
                ));
            }
            for intent in &out.intents {
                self.gate.check(intent)?;
            }
            state = validate_state_snapshot(&StateSnapshot {
                version: state.version,
                entries: out.state,
            })?;
            // 向上取整，避免超限不足一微秒时被截断而误放行。
            let elapsed_us =
                u64::try_from(started.elapsed().as_nanos().div_ceil(1_000)).unwrap_or(u64::MAX);
            timings.push(elapsed_us);
            if let Some(limit) = plan.max_step_us
                && elapsed_us > limit
            {
                return Err(ScriptError::new(
                    Phase::Host,
                    Code::DeadlineMissed,
                    format!(
                        "候选样例 {} 耗时 {elapsed_us} 微秒，超过性能门 {limit} 微秒",
                        index + 1
                    ),
                )
                .expect(format!("≤ {limit} 微秒"), format!("{elapsed_us} 微秒"))
                .advice("缩小候选脚本每拍工作量；未过性能门时保持旧版本"));
            }
        }
        Ok(timings)
    }

    /// 当前版本激活时各隔离样例的耗时（微秒）。不并入采集延迟或跨拍统计。
    pub fn warmup_step_us(&self) -> &[u64] {
        &self.warmup_step_us
    }

    fn restore_previous_engine(&mut self) -> Result<(), ScriptError> {
        let (Some(previous), Some(config)) = (self.artifact.clone(), self.init_config.clone())
        else {
            return Err(ScriptError::new(
                Phase::Host,
                Code::NotCompiled,
                "没有已初始化旧版本可恢复",
            ));
        };
        self.engine.init(&previous, &config).map(|_| ())
    }

    // init 失败时工作进程可能已替换 VM。只有确实恢复了旧引擎才报告拒绝。
    fn restore_after_failed_swap(&mut self, cause: ScriptError) -> SwapOutcome {
        let error = match self.restore_previous_engine() {
            Ok(()) => return SwapOutcome::Rejected { error: cause },
            Err(error) => ScriptError::new(
                Phase::Host,
                error.code(),
                format!("切换失败（{cause}），旧版本恢复失败（{error}），已停用"),
            ),
        };
        self.disable(error.clone());
        SwapOutcome::Disabled { error }
    }

    /// 切换后回退。只有"当前状态可兼容恢复且无未知副作用"才回退，否则停用待核查。
    pub fn rollback(&mut self, previous: Compiled, previous_config: InitConfig) -> SwapOutcome {
        if let Some(error) = self.disabled.clone() {
            return SwapOutcome::Disabled { error };
        }
        if self.paused || self.pending.is_some() {
            return SwapOutcome::Rejected {
                error: ScriptError::new(Phase::Host, Code::Busy, "暂停或仍有待处理批，不能回退"),
            };
        }
        if !self.intents.is_empty() {
            let error = ScriptError::new(
                Phase::Host,
                Code::Busy,
                "回退时仍有未确认的意图，存在未知副作用",
            )
            .advice("先核对这些意图的设备侧结果，再决定是否回退");
            self.disabled = Some(error.clone());
            return SwapOutcome::Disabled { error };
        }
        let Some(generation) = self.generation.checked_add(1) else {
            let error = ScriptError::new(Phase::Host, Code::StaleGeneration, "回退代次已耗尽");
            self.disable(error.clone());
            return SwapOutcome::Disabled { error };
        };
        let previous_config = InitConfig {
            generation,
            ..previous_config
        };
        let result = self
            .engine
            .init(&previous, &previous_config)
            .and_then(|fresh| {
                if self.config.stateful {
                    migrate(&self.state, fresh)
                } else {
                    validate_state_snapshot(&fresh)
                }
            });
        match result {
            Ok(state) => {
                self.warmup_step_us.clear();
                self.artifact = Some(previous);
                self.generation = generation;
                self.state = state;
                self.init_config = Some(previous_config);
                self.last_batch = None;
                self.paused = false;
                SwapOutcome::RolledBack {
                    reason: ScriptError::new(Phase::Host, Code::Busy, "按显式请求回退到上一版"),
                }
            }
            Err(error) => {
                self.disabled = Some(error.clone());
                SwapOutcome::Disabled { error }
            }
        }
    }

    /// 停用（等待人工核查）。停用后 [`Self::submit`] 一律拒收。
    pub fn disable(&mut self, error: ScriptError) {
        self.disabled = Some(error);
    }

    /// 是否已停用。
    pub fn disabled(&self) -> Option<&ScriptError> {
        self.disabled.as_ref()
    }

    /// 阶段计数。
    pub fn counters(&self) -> &StageCounters {
        &self.counters
    }

    /// 延迟样本。
    pub fn latency(&self) -> &Latency {
        &self.latency
    }

    /// 跨拍批数（缺正式 D 时按目标周期统计）。
    pub fn cross_ticks(&self) -> u64 {
        self.cross_ticks
    }

    /// 跨拍比例。
    pub fn cross_tick_ratio(&self) -> f64 {
        if self.counters.completed == 0 {
            return 0.0;
        }
        self.cross_ticks as f64 / self.counters.completed as f64
    }

    /// 当前状态快照。
    pub fn state(&self) -> &StateSnapshot {
        &self.state
    }

    /// 上一次被替换掉的待处理批区间（无状态路径用）。
    pub fn replaced_from(&self) -> Option<u64> {
        self.replaced_from
    }
}

/// 有状态迁移：状态版本一致、快照能原样往返，才算兼容。
fn migrate(previous: &StateSnapshot, fresh: StateSnapshot) -> Result<StateSnapshot, ScriptError> {
    let fresh = validate_state_snapshot(&fresh)?;
    if previous.version != fresh.version {
        return Err(ScriptError::new(
            Phase::Host,
            Code::StateTooLarge,
            format!(
                "状态版本不兼容：旧 {}，新 {}",
                previous.version, fresh.version
            ),
        )
        .advice("升级脚本时保持 state_version 不变，或显式重新初始化并接受空洞"));
    }
    validate_state_snapshot(previous)
}

/// 状态快照准入：键唯一、预算内、有限浮点且线格式往返一致。
fn validate_state_snapshot(snapshot: &StateSnapshot) -> Result<StateSnapshot, ScriptError> {
    let mut keys = BTreeSet::new();
    for entry in &snapshot.entries {
        if !keys.insert(entry.key.as_str()) {
            return Err(ScriptError::new(
                Phase::Host,
                Code::DuplicateKey,
                format!("状态快照键重复：{}", entry.key),
            ));
        }
    }
    let encoded = wire::encode_state(snapshot)?;
    let decoded = wire::decode_state(&encoded)?;
    if decoded != *snapshot {
        return Err(ScriptError::new(
            Phase::Host,
            Code::StateTooLarge,
            "状态快照往返不一致",
        ));
    }
    Ok(decoded)
}

/// 便捷构造：向量脚本 + 允许的意图范围。
pub fn vector_gate() -> IntentGate {
    IntentGate::new(vectors::allowed_intents())
}
