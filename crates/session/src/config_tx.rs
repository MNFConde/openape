//! 配置事务：变更守卫、快照与只追加账本（M9-02）。
//!
//! 配置改一次要回答三个不同的问题，这里各给一个落点：
//!
//! - **能不能改**（[`CommitGate`]）：输入是操作、主体、实例标识、预期连接与配置
//!   代次，输出是提交许可或明确拒绝。它是配置提交路径的**唯一入口**，M9-04 的
//!   交互租约在同一入口扩展，不另建绕行路径。
//! - **改了什么**（[`ConfigSnapshot`]）：变更前后的完整规范化有效配置、来源、
//!   实例与代次、关联设备标识与 DAQ 布局引用，按操作标识存在受限状态目录里。
//!   引用跨重启可解析并校验摘要；**不存令牌与凭据**。
//! - **发生过什么**（[`ConfigLedger`]）：只追加账本，与标定写入审计分开记账。
//!   先落快照并同步，再追加意图，任一步失败都不下发。
//!
//! 三条口径写死在这里：
//!
//! 1. **同值不递增**。变没变由规范化摘要判定，不由调用方的口头声明判定。
//! 2. **设备侧单独报告**。软件侧发布成功不等于设备上确认了：未下发、已确认、
//!    已恢复、未知四态分开，未知就停流并要求重新建链。
//! 3. **不重放**。历史不明的配置事务只允许核查、停机与授权恢复，绝不自动套用
//!    旧快照或接受旧代次——重启仍按文件加命令行生成新实例。

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use openape_cal_core::adapter::{
    ConfigRevision, ConnectionEpoch, CounterOverflow, DaemonInstanceId, SourceId,
};
use openape_cal_core::{Timestamp, hex};
use openape_diag::{Domain, Fault, FaultCode, Severity};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// 快照文件的 schema 版本。
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;
/// 账本记录的 schema 版本。
pub const JOURNAL_SCHEMA_VERSION: u32 = 1;
/// 账本文件名。与标定写入审计（`write-audit.jsonl`）分开。
pub const CONFIG_TX_FILE: &str = "config-tx.jsonl";
/// 快照目录名。放在受限状态目录下。
pub const SNAPSHOT_DIR: &str = "config-snapshots";

/// 规范化文本的摘要（SHA-256，小写十六进制）。
///
/// 规范化由调用方保证：固定字段顺序与类型编码、不含注释、不含令牌、不含无关
/// 空白。这里只负责算，不负责猜哪一份文本才是规范化的那一份。
pub fn digest(canonical: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    hex::encode(&hasher.finalize())
}

/// 一次配置事务的操作标识。快照按它命名，账本按它对账。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OperationId(String);

impl OperationId {
    /// 标识长度上限。
    pub const MAX_LEN: usize = 64;

    /// 校验并构造。空串、空白、控制字符与超长一律拒绝——它会变成文件名。
    pub fn new(raw: &str) -> Result<Self, BadOperationId> {
        let name = raw.trim();
        if name.is_empty() {
            return Err(BadOperationId::new(raw, "操作标识不能为空"));
        }
        if name.len() > Self::MAX_LEN {
            return Err(BadOperationId::new(raw, "操作标识超过 64 字节"));
        }
        if name
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '/' || ch == '\\' || ch == '.')
        {
            return Err(BadOperationId::new(
                raw,
                "操作标识不能含空白、控制字符、路径分隔符或点",
            ));
        }
        Ok(Self(name.to_owned()))
    }

    /// 自动编号的操作标识：没给标识的旧入口与按序操作按它记账。
    ///
    /// 只含 `auto-` 前缀、进程号与序号，天然满足命名规则，不经过校验也不会
    /// 造出路径形状的值。
    pub fn auto(pid: u32, serial: u64) -> Self {
        Self(format!("auto-{pid}-{serial}"))
    }

    /// 文本形式。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for OperationId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// 操作标识不合法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadOperationId {
    raw: String,
    reason: &'static str,
}

impl BadOperationId {
    fn new(raw: &str, reason: &'static str) -> Self {
        Self {
            raw: raw.to_owned(),
            reason,
        }
    }

    /// 被拒绝的原文。
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// 拒绝原因。
    pub fn reason(&self) -> &'static str {
        self.reason
    }
}

impl std::fmt::Display for BadOperationId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "操作标识 {:?} 不合法：{}", self.raw, self.reason)
    }
}

impl std::error::Error for BadOperationId {}

/// 提交的是哪一类操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigOperation {
    /// 应用一份新配置。
    Apply,
    /// 回滚到最近一次成功切换前的有效快照。
    Rollback,
}

impl ConfigOperation {
    /// 稳定标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Rollback => "rollback",
        }
    }
}

impl std::fmt::Display for ConfigOperation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// 变更类别。**按最严格的一类报**：三类同时在改动时算"要求断开"。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeClass {
    /// 同值：不递增代次。
    Unchanged,
    /// 只换映射或采集装配：可按样本边界切换。
    Mapping,
    /// 来源、标识符、传输开关、接收头或连接参数变动：要求先断开。
    Reconnect,
}

impl ChangeClass {
    /// 稳定标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::Mapping => "mapping",
            Self::Reconnect => "reconnect",
        }
    }

    /// 两类里取更严的那个。
    pub const fn strictest(self, other: Self) -> Self {
        if self as u8 >= other as u8 {
            self
        } else {
            other
        }
    }
}

impl std::fmt::Display for ChangeClass {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// 设备侧结果。软件侧一次发布不等于设备上已经确认。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeviceState {
    /// 未下发：这次提交没有需要设备执行的动作。
    NotDispatched,
    /// 已确认：设备接受了新装配。
    Confirmed,
    /// 已恢复：新装配失败，设备已回到原装配。
    Restored,
    /// 未知：无法确认设备状态，须停流并重新建链。
    Unknown,
}

impl DeviceState {
    /// 稳定标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotDispatched => "not_dispatched",
            Self::Confirmed => "confirmed",
            Self::Restored => "restored",
            Self::Unknown => "unknown",
        }
    }

    /// 按标签解析。
    pub fn parse(label: &str) -> Option<Self> {
        match label.trim() {
            "not_dispatched" => Some(Self::NotDispatched),
            "confirmed" => Some(Self::Confirmed),
            "restored" => Some(Self::Restored),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    /// 这次提交的软件侧结果能不能发布给订阅者。
    ///
    /// 未知一律不发布，并要求重新建链：把旧快照当成设备已恢复的证明，会让人
    /// 以为曲线上的值来自新映射。
    pub const fn allows_publish(self) -> bool {
        matches!(self, Self::NotDispatched | Self::Confirmed)
    }
}

impl std::fmt::Display for DeviceState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// 沿用 `configuration` 已有权限与模式限制的那几条规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PolicyRule {
    /// 演示模式使用固定的进程内 ECU，不能运行时替换配置。
    DemoFixed,
    /// 显式指定了硬件后端时，非硬件连接与之冲突。
    ExplicitBackend,
    /// DBC 与 UDP 互斥：UDP 不提供 CAN 信号。
    DbcUdpConflict,
    /// 回放文件只能由本机启动参数指定。
    ReplayPathLocked,
}

impl PolicyRule {
    /// 稳定标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::DemoFixed => "demo_fixed",
            Self::ExplicitBackend => "explicit_backend",
            Self::DbcUdpConflict => "dbc_udp_conflict",
            Self::ReplayPathLocked => "replay_path_locked",
        }
    }
}

impl std::fmt::Display for PolicyRule {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DemoFixed => {
                formatter.write_str("演示模式使用固定的进程内 ECU，不能运行时替换配置")
            }
            Self::ExplicitBackend => formatter.write_str("显式后端与非硬件连接冲突"),
            Self::DbcUdpConflict => formatter.write_str("UDP 不提供 CAN 信号：DBC 与 UDP 互斥"),
            Self::ReplayPathLocked => formatter.write_str("回放文件只能由本机启动参数指定"),
        }
    }
}

/// 提交被拒的原因。每条都带稳定码、人话与下一步。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommitRefusal {
    /// 实例标识不符：daemon 重启过，旧请求作废。
    StaleInstance {
        /// 请求里的实例标识。
        expected: String,
        /// 当前实例标识。
        actual: String,
    },
    /// 有效配置代次不符：请求基于一份过期的配置。
    StaleRevision {
        /// 请求基于的代次。
        expected: u64,
        /// 当前代次。
        actual: u64,
    },
    /// 建链代次不符：请求来自一条已经断掉的连接。
    StaleEpoch {
        /// 请求里的代次。
        expected: u64,
        /// 当前代次。
        actual: u64,
    },
    /// 变更类别要求先断开连接。
    DisconnectRequired {
        /// 这次提交的最严变更类别。
        class: ChangeClass,
    },
    /// 违反了已有的权限或模式限制。
    Policy {
        /// 被违反的规则。
        rule: PolicyRule,
    },
    /// 来源被冻结：上一次事务的结果还没核查完。
    Frozen {
        /// 冻结原因。
        reason: String,
    },
    /// 上一次配置事务还没有闭合。
    OpenTransaction {
        /// 未闭合的操作标识。
        operation: String,
    },
    /// 调用方报的变更类别与摘要对不上（防"自称同值"跳过代次）。
    InconsistentClass {
        /// 调用方报的类别。
        reported: ChangeClass,
        /// 按摘要判定是否变了。
        changed: bool,
    },
    /// 有效配置代次到顶。
    RevisionOverflow,
    /// 许可对应的基线代次已经变了。
    StalePermit {
        /// 许可签发时的基线。
        baseline: u64,
        /// 当前代次。
        actual: u64,
    },
}

impl CommitRefusal {
    /// 稳定码，进诊断、审计与脚本判据。
    pub const fn code(&self) -> &'static str {
        match self {
            Self::StaleInstance { .. } => "stale_instance",
            Self::StaleRevision { .. } => "stale_revision",
            Self::StaleEpoch { .. } => "stale_epoch",
            Self::DisconnectRequired { .. } => "disconnect_required",
            Self::Policy { .. } => "policy",
            Self::Frozen { .. } => "frozen",
            Self::OpenTransaction { .. } => "open_transaction",
            Self::InconsistentClass { .. } => "inconsistent_class",
            Self::RevisionOverflow => "revision_overflow",
            Self::StalePermit { .. } => "stale_permit",
        }
    }

    /// 机器可读的下一步。
    pub const fn next_action(&self) -> &'static str {
        match self {
            Self::StaleInstance { .. } => "重新查询能力与有效配置后再提交",
            Self::StaleRevision { .. } => "按当前代次重新校验后提交",
            Self::StaleEpoch { .. } => "断开后重新建链再提交",
            Self::DisconnectRequired { .. } => "先断开连接再提交",
            Self::Policy { .. } => "按网关权限与本机启动参数选择可用的连接来源",
            Self::Frozen { .. } => "先核查未闭合的配置事务并补记结果",
            Self::OpenTransaction { .. } => "先核查上一次未闭合的事务",
            Self::InconsistentClass { .. } => "按真实差异判定变更类别",
            Self::RevisionOverflow => "重启会话",
            Self::StalePermit { .. } => "重新走一遍提交守卫",
        }
    }
}

impl std::fmt::Display for CommitRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleInstance { expected, actual } => write!(
                formatter,
                "请求来自另一个 daemon 实例（{expected}），当前是 {actual}"
            ),
            Self::StaleRevision { expected, actual } => write!(
                formatter,
                "请求基于过期的配置代次 {expected}，当前是 {actual}"
            ),
            Self::StaleEpoch { expected, actual } => {
                write!(
                    formatter,
                    "请求来自旧的建链代次 {expected}，当前是 {actual}"
                )
            }
            Self::DisconnectRequired { class } => write!(
                formatter,
                "变更类别 {class} 要求先断开连接：来源、标识符、传输开关、接收头或连接参数不能在线切换"
            ),
            Self::Policy { rule } => write!(formatter, "{rule}"),
            Self::Frozen { reason } => write!(formatter, "来源已冻结：{reason}"),
            Self::OpenTransaction { operation } => {
                write!(formatter, "上一次配置事务 {operation} 尚未闭合")
            }
            Self::InconsistentClass { reported, changed } => write!(
                formatter,
                "声称的变更类别 {reported} 与摘要矛盾（实际{}）",
                if *changed { "有变化" } else { "同值" }
            ),
            Self::RevisionOverflow => formatter.write_str("有效配置代次已到上限，拒绝回绕"),
            Self::StalePermit { baseline, actual } => {
                write!(formatter, "许可签发时基线是 {baseline}，当前已到 {actual}")
            }
        }
    }
}

impl std::error::Error for CommitRefusal {}

impl From<CounterOverflow> for CommitRefusal {
    fn from(_: CounterOverflow) -> Self {
        Self::RevisionOverflow
    }
}

/// 提交守卫的输入：操作、主体、实例标识、预期连接与配置代次。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitRequest {
    /// 操作标识。同一份快照与账本记录都按它关联。
    pub operation: OperationId,
    /// 操作类别。
    pub class: ConfigOperation,
    /// 主体（谁要改）。人、AI 与 CLI 都带署名。
    pub actor: String,
    /// 请求方认为的 daemon 实例标识。
    pub instance: DaemonInstanceId,
    /// 请求方认为的建链代次。给了就必须与当前一致。
    pub expected_epoch: Option<ConnectionEpoch>,
    /// 请求方基于的有效配置代次（基线）。
    pub expected_revision: ConfigRevision,
    /// 候选有效配置的规范化摘要。
    pub candidate_digest: String,
}

/// 守卫在配置锁内复核的会话事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewInput {
    /// 这次提交的最严变更类别（由外壳比对候选与当前值算出）。
    pub class: ChangeClass,
    /// 候选配置违反了哪些已有的权限或模式限制。
    pub violations: Vec<PolicyRule>,
}

/// 提交许可。拿到它不等于已经发布：设备侧确认之后才能 [`CommitGate::commit`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitPermit {
    operation: OperationId,
    class: ChangeClass,
    baseline: ConfigRevision,
    revision: ConfigRevision,
    changed: bool,
    digest: String,
}

impl CommitPermit {
    /// 操作标识。
    pub fn operation(&self) -> &OperationId {
        &self.operation
    }

    /// 变更类别。
    pub fn class(&self) -> ChangeClass {
        self.class
    }

    /// 提交后应生效的代次。同值提交时与基线相同。
    pub fn revision(&self) -> ConfigRevision {
        self.revision
    }

    /// 是否真有变化。
    pub fn changed(&self) -> bool {
        self.changed
    }
}

/// 提交守卫。配置提交路径的唯一入口。
///
/// 它自己不拿锁：调用方在配置锁内依次完成"复核 → 设备侧 → 提交"，锁保证并发
/// 同基线的两次提交只有一次成立（第二次的基线已经变了）。
#[derive(Debug)]
pub struct CommitGate {
    instance: DaemonInstanceId,
    revision: ConfigRevision,
    epoch: ConnectionEpoch,
    digest: String,
    linked: bool,
    frozen: Option<String>,
    open: Option<String>,
}

impl CommitGate {
    /// 新建。代次从启动的 0 起，摘要取启动时的有效配置。
    pub fn new(
        instance: DaemonInstanceId,
        revision: ConfigRevision,
        epoch: ConnectionEpoch,
        digest: impl Into<String>,
    ) -> Self {
        Self {
            instance,
            revision,
            epoch,
            digest: digest.into(),
            linked: false,
            frozen: None,
            open: None,
        }
    }

    /// daemon 实例标识。
    pub fn instance(&self) -> &DaemonInstanceId {
        &self.instance
    }

    /// 当前有效配置代次。
    pub fn revision(&self) -> ConfigRevision {
        self.revision
    }

    /// 当前有效配置摘要。
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// 当前建链代次。
    pub fn epoch(&self) -> ConnectionEpoch {
        self.epoch
    }

    /// 最近一次成功建链的代次同步进来（重连不重置配置代次）。
    pub fn set_epoch(&mut self, epoch: ConnectionEpoch) {
        self.epoch = epoch;
    }

    /// 是否已建链。建链期间要求断开的变更不予提交。
    pub fn set_linked(&mut self, linked: bool) {
        self.linked = linked;
    }

    /// 冻结来源：结果追加失败或核查未完成时用。
    pub fn freeze(&mut self, reason: impl Into<String>) {
        self.frozen = Some(reason.into());
    }

    /// 解冻：核查补记之后才调用。
    pub fn thaw(&mut self) {
        self.frozen = None;
    }

    /// 是否被冻结。
    pub fn is_frozen(&self) -> bool {
        self.frozen.is_some()
    }

    /// 冻结原因。没冻结就是 `None`。
    pub fn frozen_reason(&self) -> Option<&str> {
        self.frozen.as_deref()
    }

    /// 记下已开始、尚未闭合的事务。
    pub fn open_transaction(&mut self, operation: OperationId) {
        self.open = Some(operation.to_string());
    }

    /// 清除未闭合标记。
    pub fn close_transaction(&mut self) {
        self.open = None;
    }

    /// 复核一次提交：通过给许可，不通过给明确拒绝。**不改任何状态。**
    pub fn review(
        &self,
        request: &CommitRequest,
        input: &ReviewInput,
    ) -> Result<CommitPermit, CommitRefusal> {
        if request.instance != self.instance {
            return Err(CommitRefusal::StaleInstance {
                expected: request.instance.to_string(),
                actual: self.instance.to_string(),
            });
        }
        if request.expected_revision != self.revision {
            return Err(CommitRefusal::StaleRevision {
                expected: request.expected_revision.get(),
                actual: self.revision.get(),
            });
        }
        if let Some(expected) = request.expected_epoch
            && expected != self.epoch
        {
            return Err(CommitRefusal::StaleEpoch {
                expected: expected.get(),
                actual: self.epoch.get(),
            });
        }
        if let Some(reason) = &self.frozen {
            return Err(CommitRefusal::Frozen {
                reason: reason.clone(),
            });
        }
        if let Some(operation) = &self.open {
            return Err(CommitRefusal::OpenTransaction {
                operation: operation.clone(),
            });
        }
        if let Some(rule) = input.violations.first() {
            return Err(CommitRefusal::Policy { rule: *rule });
        }
        let changed = request.candidate_digest != self.digest;
        if (input.class == ChangeClass::Unchanged) == changed {
            return Err(CommitRefusal::InconsistentClass {
                reported: input.class,
                changed,
            });
        }
        if input.class == ChangeClass::Reconnect && self.linked {
            return Err(CommitRefusal::DisconnectRequired { class: input.class });
        }
        let revision = if changed {
            self.revision.checked_next()?
        } else {
            self.revision
        };
        Ok(CommitPermit {
            operation: request.operation.clone(),
            class: input.class,
            baseline: self.revision,
            revision,
            changed,
            digest: request.candidate_digest.clone(),
        })
    }

    /// 兑现许可：发布新配置之后调用。
    ///
    /// 兑现前再复核一次实例与基线代次——许可签发到兑现之间可能换过代次
    /// （例如中途重连），这时宁可拒也不能落地。
    pub fn commit(&mut self, permit: CommitPermit) -> Result<ConfigRevision, CommitRefusal> {
        if permit.baseline != self.revision {
            return Err(CommitRefusal::StalePermit {
                baseline: permit.baseline.get(),
                actual: self.revision.get(),
            });
        }
        self.revision = permit.revision;
        self.digest = permit.digest;
        Ok(self.revision)
    }

    /// 只记下新代次（如回滚、或不经守卫的内部路径不得绕过本方法）。
    pub fn set_revision(&mut self, revision: ConfigRevision) {
        self.revision = revision;
    }
}

/// DAQ 布局的一条 ODT 引用。跨重启可解析：按编号与各段长度重建。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutOdt {
    /// 绝对 ODT 编号。
    pub pid: u8,
    /// 各段字节数，按信号顺序。
    pub signal_lens: Vec<u16>,
}

/// DAQ 布局引用：给核查与恢复用的可解析描述，附自己的摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutRef {
    /// 事件通道号。
    pub event: u16,
    /// 预分频。
    pub prescaler: u8,
    /// ODT 表。
    pub odts: Vec<LayoutOdt>,
    /// 上面描述的摘要。
    pub digest: String,
}

impl LayoutRef {
    /// 由事件号、预分频与 ODT 表构造，同时算好摘要。
    pub fn new(event: u16, prescaler: u8, odts: Vec<LayoutOdt>) -> Self {
        let mut reference = Self {
            event,
            prescaler,
            odts,
            digest: String::new(),
        };
        reference.digest = reference.expected_digest();
        reference
    }

    /// 按当前描述重算的摘要。
    pub fn expected_digest(&self) -> String {
        let mut text = String::new();
        text.push_str(&format!(
            "event={}\nprescaler={}\n",
            self.event, self.prescaler
        ));
        for odt in &self.odts {
            text.push_str(&format!("pid={}\n", odt.pid));
            for len in &odt.signal_lens {
                text.push_str(&format!("len={len}\n"));
            }
        }
        digest(&text)
    }

    /// 摘要是否与描述一致。
    pub fn is_intact(&self) -> bool {
        self.digest == self.expected_digest()
    }
}

/// 一份配置事务快照的线形态。字段名就是对外契约。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    schema_version: u32,
    operation_id: String,
    actor: String,
    instance: String,
    source_id: String,
    /// 关联的设备标识（通道、对端地址或来源能力名）。
    device: String,
    revision_before: u64,
    revision_after: Option<u64>,
    digest_before: String,
    digest_after: String,
    /// 变更前的完整规范化有效配置。
    before: String,
    /// 变更后的完整规范化有效配置。
    after: String,
    layouts_before: Vec<LayoutRef>,
    layouts_after: Vec<LayoutRef>,
    created_unix_ms: u64,
}

/// 快照不合要求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotError {
    /// 快照里出现了凭据类的键。快照不得保存令牌或凭据。
    Credential {
        /// 命中的键名。
        key: String,
    },
    /// 摘要与内容对不上。
    DigestMismatch {
        /// 快照里写的摘要。
        stored: String,
        /// 按内容重算的摘要。
        computed: String,
    },
    /// schema 版本不认识。
    SchemaVersion {
        /// 文件里的版本。
        found: u32,
        /// 本软件支持的版本。
        supported: u32,
    },
    /// 布局引用损坏。
    Layout {
        /// 出错的布局下标。
        index: usize,
    },
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Credential { key } => {
                write!(
                    formatter,
                    "快照里出现了凭据类字段 {key}：快照不得保存令牌或凭据"
                )
            }
            Self::DigestMismatch { stored, computed } => write!(
                formatter,
                "快照摘要对不上：文件写 {stored}，按内容重算 {computed}"
            ),
            Self::SchemaVersion { found, supported } => write!(
                formatter,
                "快照 schema 版本 {found} 高于本软件支持的 {supported}，请升级软件"
            ),
            Self::Layout { index } => write!(formatter, "第 {index} 条 DAQ 布局引用的摘要对不上"),
        }
    }
}

impl std::error::Error for SnapshotError {}

/// 凭据类键名。命中即拒绝——快照是核查材料，不是密钥仓库。
const CREDENTIAL_KEYS: [&str; 5] = ["token", "secret", "password", "passwd", "credential"];

fn reject_credentials(text: &str) -> Result<(), SnapshotError> {
    let lower = text.to_ascii_lowercase();
    for key in CREDENTIAL_KEYS {
        if lower.contains(key) {
            return Err(SnapshotError::Credential {
                key: key.to_owned(),
            });
        }
    }
    Ok(())
}

impl ConfigSnapshot {
    /// 新建。规范化文本按摘要关联：`digest_before`/`digest_after` 由调用方给出，
    /// 这里核对它们确实是各自文本的摘要，防止两份材料对不上。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        operation: &OperationId,
        actor: impl Into<String>,
        instance: &DaemonInstanceId,
        source: &SourceId,
        device: impl Into<String>,
        revision_before: ConfigRevision,
        revision_after: Option<ConfigRevision>,
        before: impl Into<String>,
        after: impl Into<String>,
        layouts_before: Vec<LayoutRef>,
        layouts_after: Vec<LayoutRef>,
        created: Timestamp,
    ) -> Result<Self, SnapshotError> {
        let before = before.into();
        let after = after.into();
        reject_credentials(&before)?;
        reject_credentials(&after)?;
        for (index, layout) in layouts_before.iter().chain(&layouts_after).enumerate() {
            if !layout.is_intact() {
                return Err(SnapshotError::Layout { index });
            }
        }
        Ok(Self {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            operation_id: operation.to_string(),
            actor: actor.into(),
            instance: instance.to_string(),
            source_id: source.to_string(),
            device: device.into(),
            revision_before: revision_before.get(),
            revision_after: revision_after.map(ConfigRevision::get),
            digest_before: digest(&before),
            digest_after: digest(&after),
            before,
            after,
            layouts_before,
            layouts_after,
            created_unix_ms: created.unix_ms(),
        })
    }

    /// 操作标识。
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    /// 主体。
    pub fn actor(&self) -> &str {
        &self.actor
    }

    /// daemon 实例。
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// 来源标识。
    pub fn source_id(&self) -> &str {
        &self.source_id
    }

    /// 关联设备标识。
    pub fn device(&self) -> &str {
        &self.device
    }

    /// 变更前代次。
    pub fn revision_before(&self) -> u64 {
        self.revision_before
    }

    /// 变更后代次。
    pub fn revision_after(&self) -> Option<u64> {
        self.revision_after
    }

    /// 变更前的规范化有效配置。
    pub fn before(&self) -> &str {
        &self.before
    }

    /// 变更后的规范化有效配置。
    pub fn after(&self) -> &str {
        &self.after
    }

    /// 变更前的布局引用。
    pub fn layouts_before(&self) -> &[LayoutRef] {
        &self.layouts_before
    }

    /// 变更后的布局引用。
    pub fn layouts_after(&self) -> &[LayoutRef] {
        &self.layouts_after
    }

    /// 校验这份快照：版本、摘要、布局引用。缺损或不一致一律报。
    pub fn verify(&self) -> Result<(), SnapshotError> {
        if self.schema_version > SNAPSHOT_SCHEMA_VERSION {
            return Err(SnapshotError::SchemaVersion {
                found: self.schema_version,
                supported: SNAPSHOT_SCHEMA_VERSION,
            });
        }
        for (text, stored) in [
            (&self.before, &self.digest_before),
            (&self.after, &self.digest_after),
        ] {
            let computed = digest(text);
            if &computed != stored {
                return Err(SnapshotError::DigestMismatch {
                    stored: stored.clone(),
                    computed,
                });
            }
        }
        for (index, layout) in self
            .layouts_before
            .iter()
            .chain(&self.layouts_after)
            .enumerate()
        {
            if !layout.is_intact() {
                return Err(SnapshotError::Layout { index });
            }
        }
        Ok(())
    }

    /// 存盘形态。一行 JSON，便于逐份核对。
    fn to_wire(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// 快照库：受限状态目录下按操作标识存放的只增不快照。
#[derive(Debug, Clone)]
pub struct SnapshotStore {
    dir: PathBuf,
}

impl SnapshotStore {
    /// 打开（或创建）状态目录下的快照目录。
    pub fn open(state_dir: &Path) -> Result<Self, Fault> {
        let dir = state_dir.join(SNAPSHOT_DIR);
        std::fs::create_dir_all(&dir).map_err(|err| io_fault(&dir, &err))?;
        restrict(&dir)?;
        Ok(Self { dir })
    }

    /// 快照目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 一份快照的落点。
    pub fn path_of(&self, operation: &OperationId) -> PathBuf {
        self.dir.join(format!("{operation}.json"))
    }

    /// 原子写入：先写临时件并同步，再改名，最后同步目录。
    ///
    /// 任一步失败都不会留下"看得到但内容不全"的快照：临时件不匹配操作标识，
    /// 读者只认正式文件名。
    pub fn write(&self, snapshot: &ConfigSnapshot) -> Result<PathBuf, Fault> {
        let operation = OperationId::new(snapshot.operation_id()).map_err(|err| {
            fault(format!("快照里的操作标识不合法：{err}"))
                .with_hint("检查操作标识是否含路径分隔符")
        })?;
        snapshot
            .verify()
            .map_err(|err| fault(format!("快照自校验失败：{err}")))?;
        let line = snapshot.to_wire().map_err(|err| {
            fault(format!("快照序列化失败：{err}")).with_hint("这是内部序列化错误，请报告")
        })?;
        let path = self.path_of(&operation);
        let temp = self.dir.join(format!(".{operation}.json.tmp"));
        {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&temp)
                .map_err(|err| io_fault(&temp, &err))?;
            writeln!(file, "{line}").map_err(|err| io_fault(&temp, &err))?;
            file.sync_all().map_err(|err| io_fault(&temp, &err))?;
        }
        restrict(&temp)?;
        std::fs::rename(&temp, &path).map_err(|err| io_fault(&path, &err))?;
        sync_dir(&self.dir)?;
        Ok(path)
    }

    /// 读一份快照并校验摘要。
    pub fn read(&self, operation: &OperationId) -> Result<ConfigSnapshot, Fault> {
        let path = self.path_of(operation);
        let text = std::fs::read_to_string(&path).map_err(|err| io_fault(&path, &err))?;
        let snapshot: ConfigSnapshot = serde_json::from_str(text.trim())
            .map_err(|err| fault(format!("快照 {operation} 读不懂：{err}")))?;
        snapshot
            .verify()
            .map_err(|err| fault(format!("快照 {operation} 校验失败：{err}")))?;
        Ok(snapshot)
    }

    /// 列出目录里所有快照的操作标识，顺序稳定。
    pub fn operations(&self) -> Result<Vec<OperationId>, Fault> {
        let mut names = Vec::new();
        let entries = std::fs::read_dir(&self.dir).map_err(|err| io_fault(&self.dir, &err))?;
        for entry in entries {
            let entry = entry.map_err(|err| io_fault(&self.dir, &err))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(stem) = name.strip_suffix(".json") else {
                continue;
            };
            if stem.starts_with('.') {
                continue;
            }
            if let Ok(id) = OperationId::new(stem) {
                names.push(id);
            }
        }
        names.sort();
        Ok(names)
    }
}

/// 意图落在哪一侧：纯软件变更还是涉及设备。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentKind {
    /// 纯软件：重启即失效，核查时注明。
    Software,
    /// 涉及设备：须比对快照与独立读回。
    Device,
}

impl IntentKind {
    /// 稳定标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Software => "software",
            Self::Device => "device",
        }
    }
}

/// 一次事务的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TxOutcome {
    /// 已生效。
    Applied,
    /// 已恢复（设备回到原装配）。
    Restored,
    /// 已失败且未发布。
    Failed,
    /// 结果无法确认：待核查。
    Unknown,
    /// 未执行（守卫拒绝或落盘失败）。
    Aborted,
    /// 纯软件变更因重启而失效。
    ExpiredOnRestart,
}

impl TxOutcome {
    /// 稳定标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Restored => "restored",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
            Self::Aborted => "aborted",
            Self::ExpiredOnRestart => "expired_on_restart",
        }
    }

    /// 按标签解析。
    pub fn parse(label: &str) -> Option<Self> {
        match label.trim() {
            "applied" => Some(Self::Applied),
            "restored" => Some(Self::Restored),
            "failed" => Some(Self::Failed),
            "unknown" => Some(Self::Unknown),
            "aborted" => Some(Self::Aborted),
            "expired_on_restart" => Some(Self::ExpiredOnRestart),
            _ => None,
        }
    }
}

/// 账本里的一条记录。一行一条，只追加。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum JournalRecord {
    /// 意图：操作标识、主体、快照引用与摘要。
    Intent {
        /// schema 版本。
        schema_version: u32,
        /// 操作标识。
        operation_id: String,
        /// 主体。
        actor: String,
        /// 落在哪一侧。
        kind: IntentKind,
        /// 快照引用（快照库里的操作标识）。
        snapshot: String,
        /// 候选有效配置的摘要。
        snapshot_digest: String,
        /// 是否要求断开连接。
        disconnect_required: bool,
        /// 时刻（UTC 毫秒）。
        at_unix_ms: u64,
    },
    /// 结果。
    Result {
        /// schema 版本。
        schema_version: u32,
        /// 操作标识。
        operation_id: String,
        /// 结果。
        outcome: TxOutcome,
        /// 设备侧结果。
        device: DeviceState,
        /// 生效后的代次。
        revision_after: Option<u64>,
        /// 说明。
        detail: String,
        /// 时刻（UTC 毫秒）。
        at_unix_ms: u64,
    },
    /// 核查结案。
    Review {
        /// schema 版本。
        schema_version: u32,
        /// 操作标识。
        operation_id: String,
        /// 核查人（主体署名）。
        reviewer: String,
        /// 核查结论。
        verdict: String,
        /// 实际结果。
        outcome: TxOutcome,
        /// 时刻（UTC 毫秒）。
        at_unix_ms: u64,
    },
}

/// 未闭合的意图：有意图、没有可结案的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenIntent {
    /// 操作标识。
    pub operation_id: String,
    /// 主体。
    pub actor: String,
    /// 落在哪一侧。
    pub kind: IntentKind,
    /// 快照引用。
    pub snapshot: String,
    /// 候选摘要。
    pub snapshot_digest: String,
    /// 是否要求断开。
    pub disconnect_required: bool,
    /// 已知的最后结果（有结果但没能结案时不是 `None`）。
    pub last_outcome: Option<TxOutcome>,
    /// 已知的设备侧状态。
    pub last_device: Option<DeviceState>,
    /// 是否已经核查过但没能结案。
    pub reviewed: bool,
}

/// 配置事务账本：只追加，一行一条。
#[derive(Debug, Clone)]
pub struct ConfigLedger {
    path: PathBuf,
}

impl ConfigLedger {
    /// 打开（或创建）状态目录下的账本文件。
    pub fn open(state_dir: &Path) -> Result<Self, Fault> {
        std::fs::create_dir_all(state_dir).map_err(|err| io_fault(state_dir, &err))?;
        Ok(Self::at(state_dir.join(CONFIG_TX_FILE)))
    }

    /// 直接指定账本文件路径。
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// 账本路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 追加一条意图。
    pub fn append_intent(
        &self,
        operation: &OperationId,
        actor: &str,
        kind: IntentKind,
        snapshot_digest: &str,
        disconnect_required: bool,
        at: Timestamp,
    ) -> Result<(), Fault> {
        self.append(&JournalRecord::Intent {
            schema_version: JOURNAL_SCHEMA_VERSION,
            operation_id: operation.to_string(),
            actor: actor.to_owned(),
            kind,
            snapshot: operation.to_string(),
            snapshot_digest: snapshot_digest.to_owned(),
            disconnect_required,
            at_unix_ms: at.unix_ms(),
        })
    }

    /// 追加一条结果。
    #[allow(clippy::too_many_arguments)]
    pub fn append_result(
        &self,
        operation: &OperationId,
        outcome: TxOutcome,
        device: DeviceState,
        revision_after: Option<ConfigRevision>,
        detail: &str,
        at: Timestamp,
    ) -> Result<(), Fault> {
        self.append(&JournalRecord::Result {
            schema_version: JOURNAL_SCHEMA_VERSION,
            operation_id: operation.to_string(),
            outcome,
            device,
            revision_after: revision_after.map(ConfigRevision::get),
            detail: detail.to_owned(),
            at_unix_ms: at.unix_ms(),
        })
    }

    /// 追加一条核查结案。
    pub fn append_review(
        &self,
        operation: &OperationId,
        reviewer: &str,
        verdict: &str,
        outcome: TxOutcome,
        at: Timestamp,
    ) -> Result<(), Fault> {
        self.append(&JournalRecord::Review {
            schema_version: JOURNAL_SCHEMA_VERSION,
            operation_id: operation.to_string(),
            reviewer: reviewer.to_owned(),
            verdict: verdict.to_owned(),
            outcome,
            at_unix_ms: at.unix_ms(),
        })
    }

    fn append(&self, record: &JournalRecord) -> Result<(), Fault> {
        let line = serde_json::to_string(record).map_err(|err| {
            fault(format!("配置事务记录序列化失败：{err}")).with_hint("这是内部序列化错误")
        })?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|err| io_fault(&self.path, &err))?;
        writeln!(file, "{line}").map_err(|err| io_fault(&self.path, &err))?;
        file.sync_all().map_err(|err| io_fault(&self.path, &err))
    }

    /// 读回全部记录。坏行跳过并计次——一段坏数据不该挡住其余账目。
    pub fn records(&self) -> Result<Vec<JournalRecord>, Fault> {
        let file = match std::fs::File::open(&self.path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_fault(&self.path, &err)),
        };
        let mut records = Vec::new();
        for line in BufReader::new(file).lines() {
            let line = line.map_err(|err| io_fault(&self.path, &err))?;
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(record) = serde_json::from_str::<JournalRecord>(&line) {
                records.push(record);
            }
        }
        Ok(records)
    }

    /// 启动扫描：还没结案的意图。顺序按首次出现的先后。
    pub fn scan_open(&self) -> Result<Vec<OpenIntent>, Fault> {
        let mut open: Vec<OpenIntent> = Vec::new();
        for record in self.records()? {
            match record {
                JournalRecord::Intent {
                    operation_id,
                    actor,
                    kind,
                    snapshot,
                    snapshot_digest,
                    disconnect_required,
                    ..
                } => {
                    if open.iter().any(|item| item.operation_id == operation_id) {
                        continue;
                    }
                    open.push(OpenIntent {
                        operation_id,
                        actor,
                        kind,
                        snapshot,
                        snapshot_digest,
                        disconnect_required,
                        last_outcome: None,
                        last_device: None,
                        reviewed: false,
                    });
                }
                JournalRecord::Result {
                    operation_id,
                    outcome,
                    device,
                    ..
                } => {
                    if let Some(item) = open
                        .iter_mut()
                        .find(|item| item.operation_id == operation_id)
                    {
                        // 终态结果即结案：结案的不再挂在未闭合列表里。
                        if is_terminal(outcome) {
                            item.last_outcome = Some(outcome);
                        } else {
                            item.last_outcome = Some(outcome);
                            item.last_device = Some(device);
                        }
                    }
                }
                JournalRecord::Review {
                    operation_id,
                    outcome,
                    ..
                } => {
                    if let Some(item) = open
                        .iter_mut()
                        .find(|item| item.operation_id == operation_id)
                    {
                        item.reviewed = true;
                        item.last_outcome = Some(outcome);
                    }
                }
            }
        }
        open.retain(|item| !is_closed(item));
        Ok(open)
    }
}

/// 终态结果：拿到它这件事就不再有"待核查"。
fn is_terminal(outcome: TxOutcome) -> bool {
    matches!(
        outcome,
        TxOutcome::Applied
            | TxOutcome::Restored
            | TxOutcome::Failed
            | TxOutcome::Aborted
            | TxOutcome::ExpiredOnRestart
    )
}

/// 这条意图能不能从"未闭合"里去掉。
///
/// 只有**终态结果**能结案；`Unknown` 即使补记过也还得有人核查——未知不是结论。
fn is_closed(item: &OpenIntent) -> bool {
    if item.reviewed {
        return true;
    }
    matches!(item.last_outcome, Some(outcome) if is_terminal(outcome))
}

fn fault(message: impl Into<String>) -> Fault {
    #[expect(
        clippy::expect_used,
        reason = "本 crate 的 fault() 调用点只传 seq:: 常量表里的序号，运行期不参与"
    )]
    let code =
        FaultCode::new(Domain::Session, crate::seq::CONFIG_TX).expect("序号常量在 1..=999 内");
    Fault::new(code, Severity::Error, message)
}

fn io_fault(path: &Path, err: &std::io::Error) -> Fault {
    fault(format!("配置事务文件 {} 读写失败：{err}", path.display()))
        .with_hint("确认状态目录可写、磁盘未满")
}

/// 把目录收紧到仅属主可读写（Unix）。
fn restrict(path: &Path) -> Result<(), Fault> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if path.is_dir() { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .map_err(|err| io_fault(path, &err))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// 同步目录项：改名之后不 fsync 目录，掉电可能看不到新文件。
fn sync_dir(dir: &Path) -> Result<(), Fault> {
    #[cfg(unix)]
    {
        let file = std::fs::File::open(dir).map_err(|err| io_fault(dir, &err))?;
        file.sync_all().map_err(|err| io_fault(dir, &err))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance() -> DaemonInstanceId {
        DaemonInstanceId::new("inst-1").expect("合法")
    }

    fn operation(raw: &str) -> OperationId {
        OperationId::new(raw).expect("合法")
    }

    fn request(revision: u64, digest: &str) -> CommitRequest {
        CommitRequest {
            operation: operation("op-1"),
            class: ConfigOperation::Apply,
            actor: "human:alice".to_owned(),
            instance: instance(),
            expected_epoch: None,
            expected_revision: ConfigRevision::new(revision),
            candidate_digest: digest.to_owned(),
        }
    }

    fn gate() -> CommitGate {
        CommitGate::new(
            instance(),
            ConfigRevision::INITIAL,
            ConnectionEpoch::UNLINKED,
            digest("before"),
        )
    }

    fn mapping() -> ReviewInput {
        ReviewInput {
            class: ChangeClass::Mapping,
            violations: Vec::new(),
        }
    }

    #[test]
    fn equal_value_does_not_bump_the_revision() {
        let mut gate = gate();
        let request = request(0, &digest("before"));
        let permit = gate
            .review(
                &request,
                &ReviewInput {
                    class: ChangeClass::Unchanged,
                    violations: Vec::new(),
                },
            )
            .expect("同值允许");
        assert!(!permit.changed());
        assert_eq!(permit.revision(), ConfigRevision::INITIAL);
        assert_eq!(gate.commit(permit).expect("提交"), ConfigRevision::INITIAL);
    }

    #[test]
    fn a_different_value_bumps_the_revision_once() {
        let mut gate = gate();
        let request = request(0, &digest("after"));
        let permit = gate.review(&request, &mapping()).expect("允许");
        assert!(permit.changed());
        assert_eq!(permit.revision(), ConfigRevision::new(1));
        assert_eq!(gate.commit(permit).expect("提交"), ConfigRevision::new(1));
        assert_eq!(gate.digest(), digest("after"));
        // 同基线的第二次提交被拒：并发同基线不同值只成功一个。
        let err = gate
            .review(&request, &mapping())
            .expect_err("陈旧请求必须拒");
        assert_eq!(err.code(), "stale_revision");
        assert_eq!(gate.revision(), ConfigRevision::new(1));
    }

    #[test]
    fn the_reported_class_must_agree_with_the_digest() {
        let gate = gate();
        let same = request(0, &digest("before"));
        let err = gate
            .review(&same, &mapping())
            .expect_err("自称有变化但同值");
        assert_eq!(err.code(), "inconsistent_class");
        let other = request(0, &digest("after"));
        let err = gate
            .review(
                &other,
                &ReviewInput {
                    class: ChangeClass::Unchanged,
                    violations: Vec::new(),
                },
            )
            .expect_err("自称同值但有变化");
        assert_eq!(err.code(), "inconsistent_class");
    }

    #[test]
    fn stale_instance_epoch_and_revision_are_refused() {
        let mut gate = gate();
        gate.set_epoch(ConnectionEpoch::new(4));

        let mut other_instance = request(0, &digest("after"));
        other_instance.instance = DaemonInstanceId::new("inst-2").expect("合法");
        assert_eq!(
            gate.review(&other_instance, &mapping())
                .expect_err("实例不符")
                .code(),
            "stale_instance"
        );

        let mut old_epoch = request(0, &digest("after"));
        old_epoch.expected_epoch = Some(ConnectionEpoch::new(3));
        assert_eq!(
            gate.review(&old_epoch, &mapping())
                .expect_err("代次不符")
                .code(),
            "stale_epoch"
        );

        let mut current_epoch = request(0, &digest("after"));
        current_epoch.expected_epoch = Some(ConnectionEpoch::new(4));
        assert!(gate.review(&current_epoch, &mapping()).is_ok());
    }

    #[test]
    fn a_reconnect_class_change_needs_a_disconnected_link() {
        let mut gate = gate();
        let request = request(0, &digest("after"));
        let input = ReviewInput {
            class: ChangeClass::Reconnect,
            violations: Vec::new(),
        };
        assert!(gate.review(&request, &input).is_ok(), "未建链时可以换连接");
        gate.set_linked(true);
        let err = gate.review(&request, &input).expect_err("建链期间必须拒");
        assert_eq!(err.code(), "disconnect_required");
        assert!(err.to_string().contains("先断开"), "{err}");
        // 映射类不受断链限制：样本边界可以切换。
        assert!(gate.review(&request, &mapping()).is_ok());
    }

    #[test]
    fn policy_violations_are_reported_with_the_rule() {
        let gate = gate();
        let request = request(0, &digest("after"));
        for rule in [
            PolicyRule::DemoFixed,
            PolicyRule::ExplicitBackend,
            PolicyRule::DbcUdpConflict,
            PolicyRule::ReplayPathLocked,
        ] {
            let err = gate
                .review(
                    &request,
                    &ReviewInput {
                        class: ChangeClass::Reconnect,
                        violations: vec![rule],
                    },
                )
                .expect_err("规则必须拒");
            assert_eq!(err.code(), "policy");
            assert!(err.to_string().contains(&rule.to_string()), "{err}");
        }
    }

    #[test]
    fn frozen_and_open_sources_refuse_until_reviewed() {
        let mut gate = gate();
        let request = request(0, &digest("after"));
        gate.freeze("结果追加失败");
        assert_eq!(
            gate.review(&request, &mapping()).expect_err("冻结").code(),
            "frozen"
        );
        gate.thaw();
        assert!(gate.review(&request, &mapping()).is_ok());

        gate.open_transaction(operation("op-0"));
        assert_eq!(
            gate.review(&request, &mapping())
                .expect_err("未闭合")
                .code(),
            "open_transaction"
        );
        gate.close_transaction();
        assert!(gate.review(&request, &mapping()).is_ok());
    }

    #[test]
    fn a_permit_from_an_older_baseline_cannot_be_redeemed() {
        let mut gate = gate();
        let first = gate
            .review(&request(0, &digest("after")), &mapping())
            .expect("允许");
        let second = gate
            .review(&request(0, &digest("other")), &mapping())
            .expect("同样允许");
        gate.commit(first).expect("第一次成立");
        let err = gate.commit(second).expect_err("旧基线的许可不能兑现");
        assert_eq!(err.code(), "stale_permit");
        assert_eq!(gate.digest(), digest("after"));
    }

    #[test]
    fn change_classes_are_ordered_from_most_to_least_strict() {
        assert_eq!(
            ChangeClass::Mapping.strictest(ChangeClass::Reconnect),
            ChangeClass::Reconnect
        );
        assert_eq!(
            ChangeClass::Unchanged.strictest(ChangeClass::Mapping),
            ChangeClass::Mapping
        );
        assert_eq!(
            ChangeClass::Unchanged.strictest(ChangeClass::Unchanged),
            ChangeClass::Unchanged
        );
    }

    #[test]
    fn only_confirmed_or_undispatched_device_states_publish() {
        assert!(DeviceState::NotDispatched.allows_publish());
        assert!(DeviceState::Confirmed.allows_publish());
        assert!(!DeviceState::Restored.allows_publish());
        assert!(!DeviceState::Unknown.allows_publish());
        for state in [
            DeviceState::NotDispatched,
            DeviceState::Confirmed,
            DeviceState::Restored,
            DeviceState::Unknown,
        ] {
            assert_eq!(DeviceState::parse(state.label()), Some(state));
        }
    }

    #[test]
    fn operation_ids_reject_path_shaped_values() {
        // 首尾空白按既有约定裁掉（与 `SourceId` 一致），其余形状一律拒。
        assert_eq!(operation(" op-1 ").as_str(), "op-1");
        for bad in ["", " ", "a/b", "../x", "a.b", "a b"] {
            assert!(OperationId::new(bad).is_err(), "{bad:?} 必须拒");
        }
        assert_eq!(operation("op-1").as_str(), "op-1");
        assert_eq!(
            OperationId::new(&"x".repeat(65))
                .expect_err("超长")
                .reason(),
            "操作标识超过 64 字节"
        );
    }

    fn state_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openape-config-tx-{}-{:?}-{name}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    fn snapshot(op: &str, after: &str) -> ConfigSnapshot {
        ConfigSnapshot::new(
            &operation(op),
            "human:alice",
            &instance(),
            &SourceId::constant("socketcan"),
            "vcan0",
            ConfigRevision::INITIAL,
            Some(ConfigRevision::new(1)),
            "channel = \"vcan0\"\n",
            after,
            Vec::new(),
            vec![LayoutRef::new(
                1,
                1,
                vec![LayoutOdt {
                    pid: 0,
                    signal_lens: vec![2, 4],
                }],
            )],
            Timestamp::from_unix_ms(1_709_210_096_789),
        )
        .expect("快照合法")
    }

    #[test]
    fn a_snapshot_round_trips_and_verifies() {
        let dir = state_dir("round-trip");
        let store = SnapshotStore::open(&dir).expect("打开");
        let written = snapshot("op-1", "channel = \"can0\"\n");
        let path = store.write(&written).expect("落盘");
        assert!(path.ends_with("op-1.json"), "{path:?}");
        let read = store.read(&operation("op-1")).expect("读回");
        assert_eq!(read, written);
        assert_eq!(read.operation_id(), "op-1");
        assert_eq!(read.source_id(), "socketcan");
        assert_eq!(read.device(), "vcan0");
        assert_eq!(read.revision_before(), 0);
        assert_eq!(read.revision_after(), Some(1));
        assert_eq!(read.layouts_after().len(), 1);
        assert!(read.layouts_after()[0].is_intact());
        assert_eq!(store.operations().expect("列举"), vec![operation("op-1")]);
    }

    #[test]
    fn a_tampered_snapshot_is_refused_on_read() {
        let dir = state_dir("tamper");
        let store = SnapshotStore::open(&dir).expect("打开");
        let written = snapshot("op-1", "channel = \"can0\"\n");
        let path = store.write(&written).expect("落盘");
        let text = std::fs::read_to_string(&path).expect("读文件");
        std::fs::write(&path, text.replace("can0", "can9")).expect("改坏");
        let err = store.read(&operation("op-1")).expect_err("摘要必须拦住");
        assert!(err.to_string().contains("摘要对不上"), "{err}");
    }

    #[test]
    fn a_corrupt_snapshot_file_is_refused_and_does_not_block_the_rest() {
        let dir = state_dir("corrupt");
        let store = SnapshotStore::open(&dir).expect("打开");
        store
            .write(&snapshot("op-1", "channel = \"can0\"\n"))
            .expect("落盘");
        std::fs::write(store.path_of(&operation("op-2")), "{ not json").expect("写坏");
        assert!(store.read(&operation("op-2")).is_err());
        assert!(store.read(&operation("op-1")).is_ok(), "坏的不挡住好的");
    }

    #[test]
    fn snapshots_reject_credentials_and_broken_layout_references() {
        let err = ConfigSnapshot::new(
            &operation("op-1"),
            "human:alice",
            &instance(),
            &SourceId::legacy_default(),
            "vcan0",
            ConfigRevision::INITIAL,
            None,
            "lease_token = \"deadbeef\"\n",
            "",
            Vec::new(),
            Vec::new(),
            Timestamp::from_unix_ms(1),
        )
        .expect_err("凭据不许进快照");
        assert!(matches!(err, SnapshotError::Credential { .. }), "{err:?}");

        let mut broken = LayoutRef::new(1, 1, Vec::new());
        broken.digest = "0".repeat(64);
        let err = ConfigSnapshot::new(
            &operation("op-1"),
            "human:alice",
            &instance(),
            &SourceId::legacy_default(),
            "vcan0",
            ConfigRevision::INITIAL,
            None,
            "",
            "",
            Vec::new(),
            vec![broken],
            Timestamp::from_unix_ms(1),
        )
        .expect_err("坏引用必须报");
        assert!(matches!(err, SnapshotError::Layout { index: 0 }), "{err:?}");
    }

    #[test]
    fn layout_references_resolve_across_restarts() {
        // 引用只由事件号、预分频与 ODT 表构成，重启后同一份描述算出同一份摘要。
        let first = LayoutRef::new(
            1,
            2,
            vec![LayoutOdt {
                pid: 3,
                signal_lens: vec![4],
            }],
        );
        let second = LayoutRef::new(
            1,
            2,
            vec![LayoutOdt {
                pid: 3,
                signal_lens: vec![4],
            }],
        );
        assert_eq!(first.digest, second.digest);
        let changed = LayoutRef::new(
            1,
            2,
            vec![LayoutOdt {
                pid: 3,
                signal_lens: vec![2],
            }],
        );
        assert_ne!(first.digest, changed.digest);
    }

    #[test]
    fn the_ledger_is_append_only_and_scans_open_intents() {
        let dir = state_dir("ledger");
        let ledger = ConfigLedger::open(&dir).expect("打开");
        let at = Timestamp::from_unix_ms(1_709_210_096_789);
        ledger
            .append_intent(
                &operation("op-1"),
                "human:alice",
                IntentKind::Device,
                &digest("after"),
                true,
                at,
            )
            .expect("追加意图");
        ledger
            .append_intent(
                &operation("op-2"),
                "ai:bot",
                IntentKind::Software,
                &digest("sw"),
                false,
                at,
            )
            .expect("追加意图");
        ledger
            .append_result(
                &operation("op-2"),
                TxOutcome::Applied,
                DeviceState::NotDispatched,
                Some(ConfigRevision::new(2)),
                "已生效",
                at,
            )
            .expect("追加结果");

        let open = ledger.scan_open().expect("扫描");
        assert_eq!(open.len(), 1, "已结案的不挂在未闭合里：{open:?}");
        assert_eq!(open[0].operation_id, "op-1");
        assert_eq!(open[0].kind, IntentKind::Device);
        assert!(open[0].disconnect_required);
        assert_eq!(open[0].snapshot_digest, digest("after"));
        // 只追加：前面的记录没有被改写。
        assert_eq!(ledger.records().expect("读回").len(), 3);
    }

    #[test]
    fn an_unknown_result_keeps_the_intent_open_until_reviewed_once() {
        let dir = state_dir("review");
        let ledger = ConfigLedger::open(&dir).expect("打开");
        let at = Timestamp::from_unix_ms(1_709_210_096_789);
        let op = operation("op-1");
        ledger
            .append_intent(
                &op,
                "human:alice",
                IntentKind::Device,
                &digest("after"),
                false,
                at,
            )
            .expect("意图");
        ledger
            .append_result(
                &op,
                TxOutcome::Unknown,
                DeviceState::Unknown,
                None,
                "断流",
                at,
            )
            .expect("未知结果");
        let open = ledger.scan_open().expect("扫描");
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].last_outcome, Some(TxOutcome::Unknown));
        assert_eq!(open[0].last_device, Some(DeviceState::Unknown));

        ledger
            .append_review(
                &op,
                "human:bob",
                "独立读回与快照一致",
                TxOutcome::Applied,
                at,
            )
            .expect("核查");
        assert!(ledger.scan_open().expect("扫描").is_empty());
        // 重复核查不会多结一次案：账本只追加，扫描只认已结案。
        ledger
            .append_review(&op, "human:bob", "重复核查", TxOutcome::Applied, at)
            .expect("再核查");
        assert!(ledger.scan_open().expect("扫描").is_empty());
        let reviews = ledger
            .records()
            .expect("读回")
            .iter()
            .filter(|record| matches!(record, JournalRecord::Review { .. }))
            .count();
        assert_eq!(reviews, 2, "两条核查记录都在账上，结案只有一次");
    }

    #[test]
    fn a_missing_ledger_reads_as_empty_not_an_error() {
        let dir = state_dir("empty");
        let ledger = ConfigLedger::open(&dir).expect("打开");
        assert!(ledger.records().expect("读回").is_empty());
        assert!(ledger.scan_open().expect("扫描").is_empty());
    }

    #[test]
    fn a_bad_line_does_not_hide_the_rest_of_the_ledger() {
        let dir = state_dir("bad-line");
        let ledger = ConfigLedger::open(&dir).expect("打开");
        let at = Timestamp::from_unix_ms(1);
        ledger
            .append_intent(
                &operation("op-1"),
                "human:alice",
                IntentKind::Device,
                &digest("after"),
                false,
                at,
            )
            .expect("意图");
        {
            let mut file = OpenOptions::new()
                .append(true)
                .open(ledger.path())
                .expect("打开");
            writeln!(file, "{{ not json").expect("写坏行");
        }
        assert_eq!(ledger.scan_open().expect("扫描").len(), 1);
    }
}
