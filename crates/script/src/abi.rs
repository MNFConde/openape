//! 宿主接口 v1（M9-03.02 冻结）。
//!
//! 三段式只有三个入口：`load(源码, 选项, ABI) → 只读制品`、
//! `init(制品, 配置摘要) → 初始状态`、`step(输入批, 旧状态, 逻辑时间) → 输出批 +
//! 候选状态 + 事务意图`。所有输入都带长度、代次与批号；结构里**没有**指针、
//! 设备句柄、令牌或宿主时钟——这些是宿主的事，脚本只看得见逻辑量。
//!
//! 冻结的含义：v1 一旦上线，删字段、改语义、改范围都是破坏性变更；加能力走
//! [`ABI_VERSION`] 增量或新入口。实现与测试都按这一条写。

use std::fmt;

/// 宿主接口版本。请求里的版本与之不等即整批拒绝。
pub const ABI_VERSION: u16 = 1;

/// 逻辑量与线格式的各项硬上限。
///
/// 上限是拒收线：超限整批拒绝，绝不截断。数值同时写进线格式文档，跨进程两端
/// 各自按同一张表先验长度再分配。
pub mod limits {
    /// 脚本源码字节数上限。
    pub const SOURCE_BYTES: usize = 512 * 1024;
    /// 单批原始 CAN 帧条数上限。
    pub const BATCH_FRAMES: usize = 512;
    /// 单批 XCP DTO 条数上限。
    pub const BATCH_DTOS: usize = 256;
    /// 单批逻辑信号条数上限。
    pub const BATCH_SIGNALS: usize = 4096;
    /// 单帧字节数上限（CAN-FD 上限）。
    pub const FRAME_BYTES: usize = 64;
    /// 单条 DTO 载荷字节数上限。
    pub const DTO_BYTES: usize = 64;
    /// 键名（信号名、状态键）字节数上限。
    pub const KEY_BYTES: usize = 64;
    /// 单批输出信号条数上限。
    pub const OUTPUTS: usize = 4096;
    /// 单批事务意图条数上限。
    pub const INTENTS: usize = 256;
    /// 单条意图字节数上限。
    pub const INTENT_BYTES: usize = 64;
    /// 状态表条目上限。
    pub const STATE_ENTRIES: usize = 256;
    /// 状态表键值字节总量上限。
    pub const STATE_BYTES: usize = 64 * 1024;
    /// 文本值字节数上限。
    pub const TEXT_BYTES: usize = 256;
    /// 单条跨进程消息字节上限。超过即断开工作进程，不当成流继续读。
    pub const WIRE_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
}

/// 一次执行允许消耗的资源。由宿主给出，脚本不能自行放宽。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// 单次 `step` 允许的指令预算，到顶即中断（`limits_exceeded`）。
    pub step_instructions: u64,
    /// 单次 `load` 允许的指令预算。
    pub load_instructions: u64,
    /// 脚本堆内存上限（字节）。
    pub memory_bytes: usize,
    /// 状态快照字节上限。
    pub state_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            step_instructions: 50_000_000,
            load_instructions: 50_000_000,
            memory_bytes: 32 * 1024 * 1024,
            state_bytes: limits::STATE_BYTES,
        }
    }
}

/// 出错阶段。诊断与拒收都按它分流，不靠文案猜。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Phase {
    /// 制品装载（ABI 版本、长度、缓存校验）。
    Load,
    /// 源码编译（语法、入口、预算）。
    Compile,
    /// 实例初始化（配置摘要、初值）。
    Init,
    /// 单批执行。
    Step,
    /// 宿主侧（批号、代次、截止期、意图复核）。
    Host,
}

impl Phase {
    /// 稳定标签。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Compile => "compile",
            Self::Init => "init",
            Self::Step => "step",
            Self::Host => "host",
        }
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 稳定错误码。文案可以改，这些字符串不能改。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Code {
    /// ABI 版本未知或不匹配。
    AbiUnknown,
    /// 超出登记的资源上限（指令、内存、状态、条数、长度）。
    LimitsExceeded,
    /// 源码超过长度上限。
    SourceTooLarge,
    /// 源码语法错误。
    SyntaxError,
    /// 缺少约定的入口函数。
    MissingEntry,
    /// 编译失败（非语法类）。
    CompileFailed,
    /// 运行期脚本错误。
    RuntimeError,
    /// 类型错误（逻辑字段类型与声明不符）。
    TypeError,
    /// 批号不连续或与预期不符。
    BadBatchNo,
    /// 代次已过期（配置或建链代次换了）。
    StaleGeneration,
    /// 非有限浮点数（NaN / 无穷）。
    NonFinite,
    /// 状态快照超长或格式不符。
    StateTooLarge,
    /// 键重复。
    DuplicateKey,
    /// 数值越界（字段宽度、地址、长度、范围）。
    OutOfRange,
    /// 畸形包（帧长不符、DTO 载荷不符）。
    MalformedFrame,
    /// 越权事务意图。
    UnauthorizedIntent,
    /// 超时（看门狗期限到）。
    Timeout,
    /// 工作进程崩溃或被杀。
    WorkerCrash,
    /// 工作进程不可用（拉起失败、未运行）。
    WorkerUnavailable,
    /// 制品缓存损坏或与键不符。
    CacheCorrupt,
    /// 截止期已过（迟到批不启动、迟到结果丢弃）。
    DeadlineMissed,
    /// 制品尚未编译。
    NotCompiled,
    /// 有未决事务，当前不能切换状态。
    Busy,
}

impl Code {
    /// 稳定码字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AbiUnknown => "abi_unknown",
            Self::LimitsExceeded => "limits_exceeded",
            Self::SourceTooLarge => "source_too_large",
            Self::SyntaxError => "syntax_error",
            Self::MissingEntry => "missing_entry",
            Self::CompileFailed => "compile_failed",
            Self::RuntimeError => "runtime_error",
            Self::TypeError => "type_error",
            Self::BadBatchNo => "bad_batch_no",
            Self::StaleGeneration => "stale_generation",
            Self::NonFinite => "non_finite",
            Self::StateTooLarge => "state_too_large",
            Self::DuplicateKey => "duplicate_key",
            Self::OutOfRange => "out_of_range",
            Self::MalformedFrame => "malformed_frame",
            Self::UnauthorizedIntent => "unauthorized_intent",
            Self::Timeout => "timeout",
            Self::WorkerCrash => "worker_crash",
            Self::WorkerUnavailable => "worker_unavailable",
            Self::CacheCorrupt => "cache_corrupt",
            Self::DeadlineMissed => "deadline_missed",
            Self::NotCompiled => "not_compiled",
            Self::Busy => "busy",
        }
    }

    /// 没写修复建议时的默认下一步。诊断不允许只报错不给路。
    pub const fn default_next_step(self) -> &'static str {
        match self {
            // 修改脚本源码或入口。
            Self::AbiUnknown => "按 ABI 1 重写脚本头，或升级到支持该 ABI 的版本",
            Self::SourceTooLarge => "把脚本拆小，源码上限见 abi::limits::SOURCE_BYTES",
            Self::SyntaxError => "按 location 给出的行列修正语法",
            Self::MissingEntry => "补上 `init(config)` 与 `step(state, batch)` 两个入口",
            Self::CompileFailed => "查看 location 指向的语句并简化",
            Self::RuntimeError => "按 location 检查该行的取值与分支",
            // 校正输入数据与状态。
            Self::TypeError => "把逻辑字段按声明的整数或浮点类型传入",
            Self::NonFinite => "换算结果必须是有限数，检查除以零与非有限系数",
            Self::DuplicateKey => "同名键只保留一个",
            Self::OutOfRange => "按逻辑字段宽度与地址范围取值",
            Self::MalformedFrame => "按帧长与 DTO 载荷长度校验后再解析",
            Self::StateTooLarge => "状态表只放标量且控制在状态字节上限内",
            // 调整资源预算与执行时限。
            Self::LimitsExceeded => "减少每拍工作量或缩小循环，必要时调整宿主登记的限额",
            Self::Timeout => "缩短单拍工作量；宿主已终止超限实例并回退",
            Self::DeadlineMissed => "放宽截止期或降低负载；迟到结果已被丢弃",
            // 核对宿主投递顺序和事务权限。
            Self::BadBatchNo => "宿主按批号顺序投递，不要跳批或重放",
            Self::StaleGeneration => "按新代次重新 init，不要沿用旧代次状态",
            Self::UnauthorizedIntent => "只对声明过的可写地址发意图，或去掉该写入",
            Self::Busy => "等未决事务收尾后再切换",
            // 检查工作进程与编译制品。
            Self::WorkerCrash => "宿主已重启工作进程；检查脚本是否触发引擎缺陷",
            Self::WorkerUnavailable => "检查工作进程可执行文件是否随包存在",
            Self::CacheCorrupt => "宿主已弃用该制品并按源码重编",
            Self::NotCompiled => "先调用 load 编译源码",
        }
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 源码位置（1 起算的行列，长度为该 token 的字节数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceLocation {
    /// 行号，从 1 起。
    pub line: u32,
    /// 列号，从 1 起（按 UTF-8 字节计）；0 表示"只知道行"。
    pub column: u32,
    /// 位置所在 token 的字节数，取不到为 0。
    pub length: u32,
}

impl SourceLocation {
    /// 构造一个位置。
    pub const fn new(line: u32, column: u32, length: u32) -> Self {
        Self {
            line,
            column,
            length,
        }
    }
}

impl fmt::Display for SourceLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `column == 0` 表示"只知道行、列没拿到"（例如入口函数定义行、指令预算
        // 耗尽时的当前行）。不编一个列号出来，就只打行号。
        if self.column == 0 {
            write!(f, "{}", self.line)
        } else {
            write!(f, "{}:{}", self.line, self.column)
        }
    }
}

/// 编译选项。进缓存键，参与可复现构建。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadOptions {
    /// 请求的 ABI 版本。
    pub abi: u16,
    /// 入口模块名（默认 `main`，仅用于诊断与制品标签）。
    pub entry: String,
    /// 指令与内存限额。
    pub limits: Limits,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            abi: ABI_VERSION,
            entry: "main".to_owned(),
            limits: Limits::default(),
        }
    }
}

/// 只读制品的元信息。制品字节本身由引擎持有，宿主只拿它算缓存键与校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactMeta {
    /// 引擎名（后端无关的名字，用于日志与缓存键，不用来分支）。
    pub engine: String,
    /// 前端与引擎版本串。
    pub engine_version: String,
    /// 目标架构与特性串（交叉编译与错平台判定）。
    pub target: String,
    /// ABI 版本。
    pub abi: u16,
    /// 源码摘要（小写十六进制 SHA-256）。
    pub source_digest: String,
    /// 编译选项摘要。
    pub options_digest: String,
    /// 制品字节的摘要。
    pub artifact_digest: String,
    /// 制品字节数。
    pub artifact_bytes: usize,
}

/// 初始化输入：制品 + 配置摘要。配置摘要变了就必须重新 init。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitConfig {
    /// 映射与配置摘要（小写十六进制 SHA-256）。
    pub config_digest: String,
    /// 阶段代次（配置代次）。
    pub generation: u64,
    /// 逻辑字段声明数。
    pub fields: u32,
    /// 限额。
    pub limits: Limits,
}

/// 实例状态快照。`version` 是脚本自行声明的状态版本，迁移前先比它。
#[derive(Debug, Clone, PartialEq)]
pub struct StateSnapshot {
    /// 状态版本。
    pub version: u32,
    /// 状态表。
    pub entries: Vec<StateEntry>,
}

impl StateSnapshot {
    /// 空状态。
    pub fn empty() -> Self {
        Self {
            version: 0,
            entries: Vec::new(),
        }
    }
}

/// 状态值。状态表只放标量——放不下的东西说明该回宿主。
#[derive(Debug, Clone, PartialEq)]
pub enum StateValue {
    /// 整数。
    Int(i64),
    /// 有限浮点。
    Float(f64),
    /// 文本（长度前缀 UTF-8）。
    Text(String),
}

impl StateValue {
    /// 是否与另一份状态值相等（浮点按位比较，NaN 不可入状态）。
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a.to_bits() == b.to_bits(),
            (Self::Text(a), Self::Text(b)) => a == b,
            _ => false,
        }
    }
}

/// 状态表的一条。键唯一，重复整批拒绝。
#[derive(Debug, Clone, PartialEq)]
pub struct StateEntry {
    /// 键名。
    pub key: String,
    /// 值。
    pub value: StateValue,
}

/// 配置限额与 ABI 硬上限中的较小值。
pub(crate) const fn effective_state_bytes(configured: usize) -> usize {
    if configured < limits::STATE_BYTES {
        configured
    } else {
        limits::STATE_BYTES
    }
}

/// 单条状态的净载荷字节数（键与值，不含线格式字段标签和长度前缀）。
pub(crate) fn state_entry_bytes(key: &str, value: &StateValue) -> usize {
    key.len().saturating_add(match value {
        StateValue::Int(_) | StateValue::Float(_) => 8,
        StateValue::Text(text) => text.len(),
    })
}

/// 状态表净载荷总量。
pub(crate) fn state_payload_bytes(entries: &[StateEntry]) -> usize {
    entries.iter().fold(0usize, |total, entry| {
        total.saturating_add(state_entry_bytes(&entry.key, &entry.value))
    })
}

/// 输入批里的原始 CAN 帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFrameIn {
    /// CAN 标识符（11 或 29 位）。
    pub id: u32,
    /// 是否扩展标识。
    pub extended: bool,
    /// 实到字节。
    pub data: Vec<u8>,
}

/// 输入批里的 XCP DTO。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DtoIn {
    /// 绝对 ODT 号（自定义/私有 DTO 一律按绝对号给，不按 PID 猜）。
    pub odt: u16,
    /// 剥头后的载荷。
    pub data: Vec<u8>,
}

/// 输入批里的已解析逻辑信号。
#[derive(Debug, Clone, PartialEq)]
pub struct SignalIn {
    /// 逻辑字段键。
    pub key: String,
    /// 原值（64 位无符号保留全幅，按位解释为 i64）。
    pub raw: i64,
    /// 物理值，必须有限。
    pub physical: f64,
}

/// 一批输入。所有字段由宿主填，脚本不能改。
#[derive(Debug, Clone, PartialEq)]
pub struct BatchIn {
    /// 批号，宿主单调递增；跳号或回退整批拒绝。
    pub batch_no: u64,
    /// 配置代次。
    pub generation: u64,
    /// 建链代次。
    pub epoch: u64,
    /// 逻辑时间（微秒），不是宿主墙钟。
    pub time_us: u64,
    /// 输入端序号。
    pub seq: u64,
    /// 原始帧。
    pub frames: Vec<RawFrameIn>,
    /// XCP DTO。
    pub dtos: Vec<DtoIn>,
    /// 逻辑信号。
    pub signals: Vec<SignalIn>,
}

impl BatchIn {
    /// 空批（只有批次身份）。
    pub fn empty(batch_no: u64, generation: u64, epoch: u64, time_us: u64) -> Self {
        Self {
            batch_no,
            generation,
            epoch,
            time_us,
            seq: batch_no,
            frames: Vec::new(),
            dtos: Vec::new(),
            signals: Vec::new(),
        }
    }
}

/// 输出批里的一个逻辑信号。
#[derive(Debug, Clone, PartialEq)]
pub struct SignalOut {
    /// 逻辑字段键。
    pub key: String,
    /// 物理值，必须有限。
    pub physical: f64,
}

/// 一条事务意图。宿主复核后才可能变成设备写入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxIntent {
    /// 意图标识（脚本内唯一，用于审计与去重）。
    pub id: u32,
    /// 设备地址。
    pub address: u64,
    /// 待写字节。
    pub data: Vec<u8>,
}

/// 一批输出：输出信号、候选状态与事务意图。
///
/// 三段分开，是因为它们的提交规则不同：输出与候选状态在整批校验通过后一次性
/// 生效，意图由宿主逐条复核；任何一段拒收，候选状态不提交、意图不执行。
#[derive(Debug, Clone, PartialEq)]
pub struct BatchOut {
    /// 输出信号。
    pub outputs: Vec<SignalOut>,
    /// 候选状态（整批有效才成为新状态）。
    pub state: Vec<StateEntry>,
    /// 事务意图。
    pub intents: Vec<TxIntent>,
}

impl BatchOut {
    /// 空输出（带状态）。
    pub fn with_state(state: Vec<StateEntry>) -> Self {
        Self {
            outputs: Vec::new(),
            state,
            intents: Vec::new(),
        }
    }
}
