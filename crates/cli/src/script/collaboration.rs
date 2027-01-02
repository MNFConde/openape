//! 本机 Lua 试运行、显式热替换与单步回退接入 API。
//!
//! 试运行在独立的受限 worker 中进行，返回值（包括脚本写意图）只是预览，永不
//! 进入正式宿主的意图队列。只有调用方显式调用 [`LocalScriptExecutor::replace`]
//! 才会切换正式宿主；本模块不连接 daemon/ECU、不申请写权、不审批，也不部署文件。

use std::path::PathBuf;
use std::time::Duration;

use openape_script::engine::Engine;
use openape_script::host::{HostConfig, IntentGate, SwapOutcome, WarmupPlan};
use openape_script::supervisor::{WorkerConfig, WorkerEngine};
use openape_script::{
    BatchIn, BatchOut, Code, Compiled, InitConfig, LoadOptions, Phase, ScriptError, ScriptHost,
    StepOutcome,
};

/// 沙箱中的试运行结果。`output.intents` 仅供人工/上层协作流程查看，不会被执行。
#[derive(Debug, Clone, PartialEq)]
pub struct TrialPreview {
    /// 试运行脚本返回的信号、候选状态与写意图预览。
    pub output: BatchOut,
    /// 说明本次试运行没有改变正式宿主或执行设备写入。
    pub effects: TrialEffects,
}

/// 试运行的副作用声明，固定为只读预览。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrialEffects {
    /// 正式宿主状态未改变。
    pub active_state_changed: bool,
    /// 设备写入未执行。
    pub device_write_executed: bool,
}

/// 本机协作执行器。它复用 `openape-script` 的 Lua 沙箱、双角色 worker 和宿主状态机。
///
/// 构造器要求调用方给出随包 `openape-script-worker` 的实际路径。路径不存在、worker
/// 无法启动或 IPC 失败时返回原始脚本诊断；不会退回进程内执行。
pub struct LocalScriptExecutor {
    worker: WorkerConfig,
    host: ScriptHost,
    rollback_point: Option<(Compiled, InitConfig)>,
}

impl LocalScriptExecutor {
    /// 创建尚未装载脚本的本机执行器。
    pub fn new(
        worker_program: PathBuf,
        watchdog: Duration,
        host_config: HostConfig,
        intent_gate: IntentGate,
    ) -> Self {
        let worker = WorkerConfig::new(worker_program).with_watchdog(watchdog);
        let host = ScriptHost::new(
            Box::new(WorkerEngine::new(worker.clone())),
            host_config,
            intent_gate,
        );
        Self {
            worker,
            host,
            rollback_point: None,
        }
    }

    /// 首次装载并初始化正式宿主。调用方必须提供已核对的配置摘要、代次和字段数。
    pub fn load_initial(
        &mut self,
        source: &str,
        options: &LoadOptions,
        config_digest: &str,
        generation: u64,
        fields: u32,
    ) -> Result<(), ScriptError> {
        self.host.load(source, options)?;
        self.host.init(config_digest, generation, fields)
    }

    /// 在独立真实 worker 中试运行一拍。`intents` 是预览数据，不会进入正式队列。
    pub fn trial(
        &self,
        source: &str,
        options: &LoadOptions,
        config: &InitConfig,
        batch: &BatchIn,
    ) -> Result<TrialPreview, ScriptError> {
        if batch.generation != config.generation {
            return Err(ScriptError::new(
                Phase::Host,
                Code::StaleGeneration,
                format!(
                    "试运行批次代次 {} 与初始化代次 {} 不一致",
                    batch.generation, config.generation
                ),
            )
            .advice("用同一份已核对配置和代次重建试运行输入"));
        }
        let mut worker = WorkerEngine::new(self.worker.clone());
        let artifact = worker.load(source, options)?;
        let state = worker.init(&artifact, config)?;
        let output = worker.step(&artifact, &state, batch)?;
        Ok(TrialPreview {
            output,
            effects: TrialEffects {
                active_state_changed: false,
                device_write_executed: false,
            },
        })
    }

    /// 显式热替换。候选先由受限 worker 编译，再由宿主执行代次、状态、意图与预热门。
    /// 成功后保存一份上一版用于 [`Self::rollback`]；失败时旧版继续服务或按宿主策略停用。
    pub fn replace(
        &mut self,
        source: &str,
        options: &LoadOptions,
        config_digest: &str,
        expected_generation: u64,
        stateful: bool,
        warmup: &WarmupPlan,
    ) -> Result<SwapOutcome, ScriptError> {
        if warmup.samples.is_empty() || warmup.max_step_us.is_none() {
            return Err(ScriptError::new(
                Phase::Host,
                Code::LimitsExceeded,
                "本机协作换版要求至少一条预热样例和明确的单拍性能上限",
            )
            .advice("先用隔离试运行确认样例，再为换版提供有界预热计划"));
        }
        let candidate = self.host.compile(source, options)?;
        let previous = self.host.rollback_point();
        let outcome = self.host.swap_with_warmup(
            candidate,
            config_digest,
            expected_generation,
            stateful,
            warmup,
        );
        if matches!(&outcome, SwapOutcome::Switched { .. }) {
            self.rollback_point = previous;
        }
        Ok(outcome)
    }

    /// 回退到最近一次成功替换前的版本。无回退点时返回 `None`，不改变宿主。
    pub fn rollback(&mut self) -> Option<SwapOutcome> {
        let (previous, config) = self.rollback_point.take()?;
        let outcome = self.host.rollback(previous.clone(), config.clone());
        if matches!(&outcome, SwapOutcome::Rejected { .. }) {
            // 例如仍有待处理批次：条件消除后允许人工再次发起同一回退。
            // Disabled 则不保留回退点，避免对未知状态自动反复尝试。
            self.rollback_point = Some((previous, config));
        }
        Some(outcome)
    }

    /// 取走正式宿主接纳的写意图。调用方仍须经过现有权限、代次、写权和审计入口。
    pub fn take_intents(&mut self) -> Vec<(u64, openape_script::TxIntent)> {
        self.host.take_intents()
    }

    /// 接纳一拍正式输入；只有显式调用后才会进入正式执行队列。
    pub fn submit(&mut self, batch: BatchIn) -> Result<(), ScriptError> {
        self.host.submit(batch)
    }

    /// 显式驱动已接纳批次，并返回宿主提交/拒绝结果。
    pub fn service(&mut self) -> Vec<StepOutcome> {
        self.host.service()
    }

    /// 标记广播输入缺口；有状态脚本将暂停，须由接入层在安全重连点恢复。
    pub fn input_gap(&mut self) {
        self.host.input_gap();
    }

    /// 读取正式宿主当前代次，用于显示与后续 compare-and-swap 请求。
    pub fn generation(&self) -> u64 {
        self.host.generation()
    }

    /// 只读访问正式宿主，以便接入层订阅状态和诊断。
    pub fn host(&self) -> &ScriptHost {
        &self.host
    }
}
