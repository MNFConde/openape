//! 写权租约与驱动者归属。
//!
//! 自报的 [`Actor`] 只用于展示与审计，不能证明客户端持有写权。服务端在发放
//! 租约时生成随机 [`LeaseToken`] 与公开的 [`LeaseSessionId`]，后续写入只凭
//! 令牌验证；两个自称同一 actor 的客户端因此不会天然共享写权。
//!
//! 本模块不访问硬件或 RPC。调用方应以单调时钟的 `Instant` 驱动超时，并把
//! [`WriteLeaseBook`] 放进 daemon 的互斥状态中。实际写入仍需与
//! [`crate::tx::Exclusive`] 的写闸门串行执行。

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};

use openape_cal_core::hex;
use openape_diag::{Domain, Fault, FaultCode, Severity};
use serde::{Deserialize, Serialize};

use crate::seq;

/// 未显式配置时，写权租约的有效期。
pub const DEFAULT_LEASE_TTL: Duration = Duration::from_secs(30);

const LEASE_TOKEN_BYTES: usize = 32;
const LEASE_SESSION_BYTES: usize = 16;
const LEASE_MATERIAL_BYTES: usize = LEASE_TOKEN_BYTES + LEASE_SESSION_BYTES;
const RETIRED_LIMIT: usize = 256;

/// 驱动者类别。差别用于归属与权限判断，不是持权凭证。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    /// 人通过界面或人工脚本发起。
    Human,
    /// AI 或自动化代理发起。
    Ai,
    /// CLI 命令发起。
    Cli,
}

impl ActorKind {
    /// 稳定线值。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Ai => "ai",
            Self::Cli => "cli",
        }
    }

    /// 解析稳定线值。
    pub fn parse(value: &str) -> Result<Self, LeaseError> {
        match value.trim() {
            "human" => Ok(Self::Human),
            "ai" => Ok(Self::Ai),
            "cli" => Ok(Self::Cli),
            _ => Err(LeaseError::invalid_actor(
                "驱动者类别必须是 human、ai 或 cli",
            )),
        }
    }
}

/// 客户端自报的驱动者署名。
///
/// 名称不是凭证。客户端可自报任意非空名称，真正的写权仍由服务端签发的令牌
/// 和会话标识确定。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Actor {
    kind: ActorKind,
    name: String,
}

impl Actor {
    /// 创建并校验自报署名。
    pub fn new(kind: ActorKind, name: impl Into<String>) -> Result<Self, LeaseError> {
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.len() > 128
            || trimmed.chars().any(char::is_control)
            || trimmed.contains('@')
        {
            return Err(LeaseError::invalid_actor(
                "驱动者名称须为 1 至 128 字节且不能含控制字符或 @",
            ));
        }
        Ok(Self {
            kind,
            name: trimmed.to_owned(),
        })
    }

    /// 从线值创建自报署名。
    pub fn parse(kind: &str, name: impl Into<String>) -> Result<Self, LeaseError> {
        Self::new(ActorKind::parse(kind)?, name)
    }

    /// 创建默认 CLI 驱动者署名。
    pub fn cli(name: impl Into<String>) -> Result<Self, LeaseError> {
        Self::new(ActorKind::Cli, name)
    }

    /// 驱动者类别。
    pub const fn kind(&self) -> ActorKind {
        self.kind
    }

    /// 自报名称。
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// 服务端签发的写权令牌。
///
/// 令牌只随 [`LeaseGrant`] 返回，客户端不能自行指定。线格式是 64 位十六进制
/// 文本。调试输出会脱敏，调用方也不应把它写进日志或审计。
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct LeaseToken([u8; LEASE_TOKEN_BYTES]);

impl LeaseToken {
    /// 从 RPC 收到的线格式解析令牌。
    ///
    /// 解析成功只证明格式正确；是否为本服务签发仍须由
    /// [`WriteLeaseBook::authorize`] 判断。
    pub fn parse_wire(raw: &str) -> Result<Self, LeaseError> {
        let bytes = hex::decode(raw).ok_or_else(LeaseError::malformed_token)?;
        if bytes.len() != LEASE_TOKEN_BYTES {
            return Err(LeaseError::malformed_token());
        }
        let mut token = [0_u8; LEASE_TOKEN_BYTES];
        token.copy_from_slice(&bytes);
        Ok(Self(token))
    }

    /// 编码成 RPC 线格式。返回值是秘密，不得写入日志或审计。
    pub fn to_wire(&self) -> String {
        hex::encode(&self.0)
    }
}

impl fmt::Debug for LeaseToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LeaseToken(<redacted>)")
    }
}

/// 服务端生成的公开会话标识。
///
/// 它不用于鉴权，只用于区分同名客户端与组成审计归属。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LeaseSessionId([u8; LEASE_SESSION_BYTES]);

impl LeaseSessionId {
    /// 编码成稳定十六进制文本。
    pub fn to_wire(&self) -> String {
        hex::encode(&self.0)
    }
}

/// 写权当前归属。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseOwner {
    actor: Actor,
    session_id: LeaseSessionId,
}

impl LeaseOwner {
    /// 客户端自报的驱动者署名。
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    /// 服务端生成的公开会话标识。
    pub const fn session_id(&self) -> LeaseSessionId {
        self.session_id
    }

    /// 可直接写入 `AuditRecord.actor` 的归属文本。
    ///
    /// 格式为 `类别:名称@会话标识`。它保留自报名称，同时让两个同名客户端
    /// 在审计中可区分；令牌本身不进入文本。
    pub fn audit_label(&self) -> String {
        format!(
            "{}:{}@{}",
            self.actor.kind().as_str(),
            self.actor.name(),
            self.session_id.to_wire()
        )
    }
}

/// 当前持有写权的只读视图。它不包含秘密令牌。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseView {
    owner: LeaseOwner,
    expires_at: Instant,
}

impl LeaseView {
    /// 当前归属。
    pub fn owner(&self) -> &LeaseOwner {
        &self.owner
    }

    /// 到期时刻。时刻本身到期，即不再有效。
    pub const fn expires_at(&self) -> Instant {
        self.expires_at
    }

    /// 与审计记录同口径的归属文本。
    pub fn audit_label(&self) -> String {
        self.owner.audit_label()
    }
}

/// 新发放的写权租约。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseGrant {
    token: LeaseToken,
    view: LeaseView,
}

impl LeaseGrant {
    /// 服务端随机令牌。只应交给持权客户端并在 RPC 中传回。
    pub fn token(&self) -> &LeaseToken {
        &self.token
    }

    /// 不含令牌的持有者信息。
    pub fn view(&self) -> &LeaseView {
        &self.view
    }

    /// 当前归属。
    pub fn owner(&self) -> &LeaseOwner {
        self.view.owner()
    }

    /// 到期时刻。
    pub const fn expires_at(&self) -> Instant {
        self.view.expires_at()
    }
}

/// 写权的当前状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseState {
    /// 当前没有有效租约。
    Free,
    /// 当前由这个会话持有。
    Held(LeaseView),
}

/// 机器可判读的租约错误原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LeaseErrorCode {
    /// 已有其他有效租约。
    #[serde(rename = "lease_held")]
    Held,
    /// 令牌对应租约已经超时。
    #[serde(rename = "lease_expired")]
    Expired,
    /// 令牌格式合法但从未由本服务签发。
    #[serde(rename = "lease_invalid_token")]
    InvalidToken,
    /// 令牌不是约定的十六进制线格式。
    #[serde(rename = "lease_malformed_token")]
    MalformedToken,
    /// 令牌对应的租约已被接管。
    #[serde(rename = "lease_taken_over")]
    TakenOver,
    /// 令牌对应的租约已由持有者释放。
    #[serde(rename = "lease_released")]
    Released,
    /// 驱动者类别或名称不合法。
    #[serde(rename = "lease_invalid_actor")]
    InvalidActor,
    /// 租约时限为零或导致单调时钟溢出。
    #[serde(rename = "lease_invalid_ttl")]
    InvalidTtl,
    /// 服务端随机源不可用。
    #[serde(rename = "lease_entropy_unavailable")]
    EntropyUnavailable,
}

impl LeaseErrorCode {
    /// 供 RPC 元数据与日志使用的稳定字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Held => "lease_held",
            Self::Expired => "lease_expired",
            Self::InvalidToken => "lease_invalid_token",
            Self::MalformedToken => "lease_malformed_token",
            Self::TakenOver => "lease_taken_over",
            Self::Released => "lease_released",
            Self::InvalidActor => "lease_invalid_actor",
            Self::InvalidTtl => "lease_invalid_ttl",
            Self::EntropyUnavailable => "lease_entropy_unavailable",
        }
    }
}

/// 客户端在失败后应采取的结构化下一步。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseNextAction {
    /// 等待当前租约到期或释放，或在权限允许时显式请求接管。
    WaitOrTakeOver,
    /// 重新申请写权租约。
    AcquireLease,
    /// 原请求可重试。
    Retry,
    /// 修正请求内容后重试。
    CorrectRequest,
}

impl LeaseNextAction {
    /// 供 RPC 元数据与自动化分发使用的稳定字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WaitOrTakeOver => "wait_or_takeover",
            Self::AcquireLease => "acquire_lease",
            Self::Retry => "retry",
            Self::CorrectRequest => "correct_request",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::WaitOrTakeOver => "等待当前租约到期，或在权限允许时显式请求接管",
            Self::AcquireLease => "重新申请写权租约；旧令牌不会自动恢复",
            Self::Retry => "稍后重试；随机源持续不可用时停止写入并检查系统环境",
            Self::CorrectRequest => "修正请求中的驱动者或租约时限后重试",
        }
    }
}

/// 写权租约操作失败。
///
/// `code` 给出稳定原因，`next_action` 给出机器可执行的下一步；被占用时另带
/// 当前持有者视图，便于界面显示“写权在谁手里”。任何字段都不包含秘密令牌。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseError {
    code: LeaseErrorCode,
    message: String,
    next_action: LeaseNextAction,
    holder: Option<LeaseView>,
}

impl LeaseError {
    fn new(code: LeaseErrorCode, message: impl Into<String>, next_action: LeaseNextAction) -> Self {
        Self {
            code,
            message: message.into(),
            next_action,
            holder: None,
        }
    }

    fn held(holder: LeaseView) -> Self {
        let label = holder.audit_label();
        Self {
            code: LeaseErrorCode::Held,
            message: format!("写权已被 {label} 持有，当前租约尚未到期"),
            next_action: LeaseNextAction::WaitOrTakeOver,
            holder: Some(holder),
        }
    }

    fn expired() -> Self {
        Self::new(
            LeaseErrorCode::Expired,
            "写权租约已超时，该令牌不能再用于写入",
            LeaseNextAction::AcquireLease,
        )
    }

    fn invalid_token() -> Self {
        Self::new(
            LeaseErrorCode::InvalidToken,
            "写权令牌无效：不是本服务签发过的有效令牌",
            LeaseNextAction::AcquireLease,
        )
    }

    fn malformed_token() -> Self {
        Self::new(
            LeaseErrorCode::MalformedToken,
            format!("写权令牌格式无效：必须是 {LEASE_TOKEN_BYTES} 字节十六进制文本"),
            LeaseNextAction::AcquireLease,
        )
    }

    fn invalid_actor(message: impl Into<String>) -> Self {
        Self::new(
            LeaseErrorCode::InvalidActor,
            message,
            LeaseNextAction::CorrectRequest,
        )
    }

    fn invalid_ttl() -> Self {
        Self::new(
            LeaseErrorCode::InvalidTtl,
            "写权租约时限必须大于 0，且不能使单调时钟溢出",
            LeaseNextAction::CorrectRequest,
        )
    }

    fn entropy_unavailable() -> Self {
        Self::new(
            LeaseErrorCode::EntropyUnavailable,
            "系统随机源不可用，服务端无法签发写权令牌",
            LeaseNextAction::Retry,
        )
    }

    /// 稳定错误原因。
    pub const fn code(&self) -> LeaseErrorCode {
        self.code
    }

    /// 人类可读说明。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 结构化下一步。
    pub const fn next_action(&self) -> LeaseNextAction {
        self.next_action
    }

    /// 被占用时的当前持有者，其他错误为 `None`。
    pub fn holder(&self) -> Option<&LeaseView> {
        self.holder.as_ref()
    }

    /// 转换为项目统一故障口径，便于 RPC 与 CLI 共用。
    ///
    /// 稳定细类仍在 [`Self::code`] 与 [`Self::next_action`] 中；`Fault` 只承担
    /// 现有编号、消息与提示的统一出口。
    pub fn to_fault(&self) -> Fault {
        let sequence = match self.code {
            LeaseErrorCode::Held => seq::LEASE_HELD,
            LeaseErrorCode::Expired => seq::LEASE_EXPIRED,
            LeaseErrorCode::InvalidToken => seq::LEASE_INVALID_TOKEN,
            LeaseErrorCode::MalformedToken => seq::LEASE_TOKEN_FORMAT,
            LeaseErrorCode::TakenOver => seq::LEASE_TAKEN_OVER,
            LeaseErrorCode::Released => seq::LEASE_RELEASED,
            LeaseErrorCode::InvalidActor => seq::LEASE_ACTOR,
            LeaseErrorCode::InvalidTtl => seq::LEASE_TTL,
            LeaseErrorCode::EntropyUnavailable => seq::LEASE_ENTROPY,
        };
        let mut fault = Fault::new(
            FaultCode::from_const(Domain::Session, sequence),
            Severity::Error,
            self.message.clone(),
        )
        .with_hint(self.next_action.hint());
        if let Some(holder) = &self.holder {
            fault = fault.with_context("holder", holder.audit_label());
        }
        fault
    }
}

impl fmt::Display for LeaseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({})", self.message, self.code.as_str())
    }
}

impl std::error::Error for LeaseError {}

/// 进程内的写权租约簿。
///
/// 调用方负责用互斥锁保护它。普通争用走 [`acquire`](Self::acquire)，会保留
/// 当前持有者并返回 [`LeaseErrorCode::Held`]；[`take_over`](Self::take_over)
/// 是显式特权动作，会立即作废旧令牌，权限判断必须由 RPC/网关层完成。
#[derive(Debug)]
pub struct WriteLeaseBook {
    ttl: Duration,
    current: Option<ActiveLease>,
    retired: HashMap<LeaseToken, RetirementReason>,
    retired_order: VecDeque<LeaseToken>,
}

impl Default for WriteLeaseBook {
    fn default() -> Self {
        Self {
            ttl: DEFAULT_LEASE_TTL,
            current: None,
            retired: HashMap::new(),
            retired_order: VecDeque::new(),
        }
    }
}

impl WriteLeaseBook {
    /// 用指定租约时限创建空租约簿。零时限会被拒绝。
    pub fn new(ttl: Duration) -> Result<Self, LeaseError> {
        if ttl.is_zero() {
            return Err(LeaseError::invalid_ttl());
        }
        Ok(Self {
            ttl,
            ..Self::default()
        })
    }

    /// 租约时限。
    pub const fn ttl(&self) -> Duration {
        self.ttl
    }

    /// 当前状态。到期时刻本身已算失效，但此查询不改写租约簿。
    pub fn status(&self, now: Instant) -> LeaseState {
        match &self.current {
            Some(active) if now < active.expires_at => LeaseState::Held(active.view()),
            _ => LeaseState::Free,
        }
    }

    /// 在空闲时申请写权；已有有效租约时返回当前持有者。
    pub fn acquire(&mut self, actor: Actor, now: Instant) -> Result<LeaseGrant, LeaseError> {
        self.expire_current(now);
        if let Some(active) = &self.current {
            return Err(LeaseError::held(active.view()));
        }
        let active = self.prepare(actor, now)?;
        let grant = active.grant();
        self.current = Some(active);
        Ok(grant)
    }

    /// 显式接管写权。旧持有者若尚未到期，会收到 `TakenOver`。
    ///
    /// 此方法不判断调用者是否有权接管；RPC 或网关层必须先完成权限判断。普通
    /// 写请求不应自动调用它，否则无法满足“人正在写时 AI 接管被拒或排队”。
    pub fn take_over(&mut self, actor: Actor, now: Instant) -> Result<LeaseGrant, LeaseError> {
        self.expire_current(now);
        let replacement = self.prepare(actor, now)?;
        if let Some(previous) = self.current.take() {
            self.retire(previous.token, RetirementReason::TakenOver);
        }
        let grant = replacement.grant();
        self.current = Some(replacement);
        Ok(grant)
    }

    /// 绑定已核验的交互归属，写令牌仍独立生成，交互心跳不续写权。
    pub fn bind_interaction(
        &mut self,
        grant: &mut LeaseGrant,
        session: &LeaseView,
    ) -> Result<(), LeaseError> {
        let active = self
            .current
            .as_mut()
            .filter(|a| a.token == grant.token && a.owner.actor == session.owner.actor)
            .ok_or_else(LeaseError::invalid_token)?;
        active.owner = session.owner.clone();
        grant.view.owner = active.owner.clone();
        self.cap_expiry(grant, session.expires_at);
        Ok(())
    }

    /// 将刚签发的写权限制在交互会话的当前有效期内。交互心跳不延长写权。
    pub fn cap_expiry(&mut self, grant: &mut LeaseGrant, deadline: Instant) {
        if let Some(active) = &mut self.current
            && active.token == grant.token
        {
            active.expires_at = active.expires_at.min(deadline);
            grant.view.expires_at = active.expires_at;
        }
    }

    /// 只延长当前有效令牌。调用方须使用独立的交互租约簿，不能顺带续写权。
    pub fn renew(&mut self, token: &LeaseToken, now: Instant) -> Result<LeaseView, LeaseError> {
        self.authorize(token, now)?;
        let active = self
            .current
            .as_mut()
            .ok_or_else(LeaseError::invalid_token)?;
        active.expires_at = now
            .checked_add(self.ttl)
            .ok_or_else(LeaseError::invalid_ttl)?;
        Ok(active.view())
    }

    /// 验证令牌并返回服务端认可的归属。
    ///
    /// 写操作必须使用返回的 [`LeaseView`] 归属记审计，而不是再次信任请求里
    /// 自报的 actor。超时、接管和释放后的旧令牌都会给出可区分的错误。
    pub fn authorize(&mut self, token: &LeaseToken, now: Instant) -> Result<LeaseView, LeaseError> {
        if let Some(active) = &self.current
            && active.token == *token
            && now < active.expires_at
        {
            return Ok(active.view());
        }
        if self
            .current
            .as_ref()
            .is_some_and(|active| active.token == *token && now >= active.expires_at)
        {
            self.expire_current(now);
            return Err(LeaseError::expired());
        }

        self.expire_current(now);
        if let Some(reason) = self.retired.get(token).copied() {
            return Err(LeaseError::retired(reason));
        }
        Err(LeaseError::invalid_token())
    }

    /// 由当前持有者释放写权。未知、过期或已失效令牌均返回结构化错误。
    pub fn release(&mut self, token: &LeaseToken, now: Instant) -> Result<LeaseOwner, LeaseError> {
        let owns_current = self
            .current
            .as_ref()
            .is_some_and(|active| active.token == *token);
        if owns_current
            && self
                .current
                .as_ref()
                .is_some_and(|active| now >= active.expires_at)
        {
            self.expire_current(now);
            return Err(LeaseError::expired());
        }
        if owns_current && let Some(active) = self.current.take() {
            let owner = active.owner.clone();
            self.retire(active.token, RetirementReason::Released);
            return Ok(owner);
        }

        self.expire_current(now);
        if let Some(reason) = self.retired.get(token).copied() {
            return Err(LeaseError::retired(reason));
        }
        Err(LeaseError::invalid_token())
    }

    fn prepare(&self, actor: Actor, now: Instant) -> Result<ActiveLease, LeaseError> {
        let expires_at = now
            .checked_add(self.ttl)
            .ok_or_else(LeaseError::invalid_ttl)?;
        let material = random_material()?;
        Ok(ActiveLease {
            token: LeaseToken(material.token),
            owner: LeaseOwner {
                actor,
                session_id: LeaseSessionId(material.session),
            },
            expires_at,
        })
    }

    fn expire_current(&mut self, now: Instant) {
        if self
            .current
            .as_ref()
            .is_some_and(|active| now >= active.expires_at)
            && let Some(active) = self.current.take()
        {
            self.retire(active.token, RetirementReason::Expired);
        }
    }

    fn retire(&mut self, token: LeaseToken, reason: RetirementReason) {
        if self.retired.contains_key(&token) {
            return;
        }
        while self.retired.len() >= RETIRED_LIMIT {
            let Some(oldest) = self.retired_order.pop_front() else {
                break;
            };
            self.retired.remove(&oldest);
        }
        self.retired.insert(token.clone(), reason);
        self.retired_order.push_back(token);
    }
}

impl LeaseError {
    fn retired(reason: RetirementReason) -> Self {
        match reason {
            RetirementReason::Expired => Self::expired(),
            RetirementReason::TakenOver => Self::new(
                LeaseErrorCode::TakenOver,
                "写权租约已被另一客户端接管，旧令牌已失效",
                LeaseNextAction::AcquireLease,
            ),
            RetirementReason::Released => Self::new(
                LeaseErrorCode::Released,
                "写权租约已释放，旧令牌已失效",
                LeaseNextAction::AcquireLease,
            ),
        }
    }
}

#[derive(Debug, Clone)]
struct ActiveLease {
    token: LeaseToken,
    owner: LeaseOwner,
    expires_at: Instant,
}

impl ActiveLease {
    fn view(&self) -> LeaseView {
        LeaseView {
            owner: self.owner.clone(),
            expires_at: self.expires_at,
        }
    }

    fn grant(&self) -> LeaseGrant {
        LeaseGrant {
            token: self.token.clone(),
            view: self.view(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum RetirementReason {
    Expired,
    TakenOver,
    Released,
}

struct LeaseMaterial {
    token: [u8; LEASE_TOKEN_BYTES],
    session: [u8; LEASE_SESSION_BYTES],
}

fn random_material() -> Result<LeaseMaterial, LeaseError> {
    let mut material = [0_u8; LEASE_MATERIAL_BYTES];
    getrandom::fill(&mut material).map_err(|_| LeaseError::entropy_unavailable())?;

    let mut token = [0_u8; LEASE_TOKEN_BYTES];
    token.copy_from_slice(&material[..LEASE_TOKEN_BYTES]);
    let mut session = [0_u8; LEASE_SESSION_BYTES];
    session.copy_from_slice(&material[LEASE_TOKEN_BYTES..]);
    Ok(LeaseMaterial { token, session })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holder(session_byte: u8) -> LeaseView {
        LeaseView {
            owner: LeaseOwner {
                actor: Actor::new(ActorKind::Human, "alice").expect("测试署名应合法"),
                session_id: LeaseSessionId([session_byte; LEASE_SESSION_BYTES]),
            },
            expires_at: Instant::now() + DEFAULT_LEASE_TTL,
        }
    }

    #[test]
    fn to_fault_maps_every_lease_error_and_only_held_has_context() {
        let cases = [
            (LeaseError::held(holder(0xAB)), seq::LEASE_HELD),
            (LeaseError::expired(), seq::LEASE_EXPIRED),
            (LeaseError::invalid_token(), seq::LEASE_INVALID_TOKEN),
            (LeaseError::malformed_token(), seq::LEASE_TOKEN_FORMAT),
            (
                LeaseError::retired(RetirementReason::TakenOver),
                seq::LEASE_TAKEN_OVER,
            ),
            (
                LeaseError::retired(RetirementReason::Released),
                seq::LEASE_RELEASED,
            ),
            (LeaseError::invalid_actor("署名无效"), seq::LEASE_ACTOR),
            (LeaseError::invalid_ttl(), seq::LEASE_TTL),
            (LeaseError::entropy_unavailable(), seq::LEASE_ENTROPY),
        ];

        for (error, sequence) in cases {
            let fault = error.to_fault();
            assert_eq!(
                fault.code(),
                FaultCode::from_const(Domain::Session, sequence)
            );
            assert_eq!(fault.severity(), Severity::Error);
            assert_eq!(fault.message(), error.message());
            assert_eq!(fault.hint(), Some(error.next_action().hint()));

            let json = serde_json::to_value(&fault).expect("故障应可序列化");
            if let Some(current) = error.holder() {
                assert_eq!(
                    json["context"]["holder"].as_str(),
                    Some(current.audit_label().as_str())
                );
            } else {
                assert!(
                    json.get("context").is_none(),
                    "非 Held 错误不应伪造 holder 上下文"
                );
            }
        }
    }

    #[test]
    fn held_to_fault_context_never_exposes_the_secret_token() {
        let now = Instant::now();
        let mut book = WriteLeaseBook::new(DEFAULT_LEASE_TTL).expect("测试租约簿应能创建");
        let grant = book
            .acquire(
                Actor::new(ActorKind::Human, "alice").expect("测试署名应合法"),
                now,
            )
            .expect("空闲时应取得写权");
        let denied = book
            .acquire(
                Actor::new(ActorKind::Ai, "optimizer").expect("测试署名应合法"),
                now,
            )
            .expect_err("已有租约时应拒绝");
        let secret = grant.token().to_wire();

        let fault = denied.to_fault();
        let json = serde_json::to_string(&fault).expect("故障应可序列化");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).expect("应能读回 JSON")
                ["context"]["holder"]
                .as_str(),
            Some(grant.owner().audit_label().as_str())
        );
        assert!(!json.contains(&secret), "序列化上下文不得包含秘密令牌");
        assert!(
            !format!("{fault:?}").contains(&secret),
            "调试输出不得包含秘密令牌"
        );
    }
}

#[test]
fn heartbeat_never_revives_a_lease_or_extends_its_write_cap() {
    let mut interaction = WriteLeaseBook::default();
    let mut writes = WriteLeaseBook::default();
    let start = Instant::now();
    let actor = Actor::cli("operator").expect("署名");
    let session = interaction.acquire(actor.clone(), start).expect("交互");
    let mut grant = writes
        .acquire(actor, start + Duration::from_secs(1))
        .expect("写权");
    writes
        .bind_interaction(&mut grant, session.view())
        .expect("绑定交互");
    assert_ne!(grant.token(), session.token());
    assert_eq!(grant.view().owner(), session.view().owner());
    let next = interaction
        .renew(
            session.token(),
            session.expires_at() - Duration::from_millis(1),
        )
        .expect("到期前续租");
    assert!(
        writes
            .authorize(grant.token(), session.expires_at())
            .is_err()
    );
    assert!(
        interaction
            .renew(session.token(), next.expires_at())
            .is_err()
    );
    assert!(
        interaction
            .renew(session.token(), next.expires_at() + Duration::from_secs(1))
            .is_err()
    );
}
