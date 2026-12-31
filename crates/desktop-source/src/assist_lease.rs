//! 一次性人工批准后的独占租约生命周期。
//!
//! 交互模式申请 daemon 的独占交互租约并心跳续约；写模式申请写租约。两种模式都只
//! 调用普通申请，不执行接管，也不向调用方返回令牌。任何失败路径都会尝试归还租约。

use openape_proto as p;
use std::{future::Future, time::Duration};
use tokio::sync::oneshot;
use tonic::{
    Request, Status,
    metadata::MetadataValue,
    transport::{Channel, Endpoint},
};

const ACTOR_KIND: &str = "ai";
const ACTOR_NAME: &str = "mcp";
const INTERACTION_HEADER: &str = "x-openape-interaction";
const LEASE_HEADER: &str = "x-openape-lease";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const MAINTAIN_INTERVAL: Duration = Duration::from_secs(5);

const ERR_PORT: &str = "MCP_ARGUMENT: 主通道端口无效";
const ERR_OFFLINE: &str = "MCP_OFFLINE: 无法连接本机 daemon，未申请独占租约";
const ERR_NOT_CONNECTED: &str = "MCP_OFFLINE: daemon 尚未连接 ECU，未申请独占写租约";
const ERR_DENIED: &str = "MCP_DENIED: 当前独占租约不可申请，未执行接管";
const ERR_ACQUIRE_UNKNOWN: &str =
    "MCP_UNKNOWN: 独占租约申请结果未确认，请人工核对 daemon，禁止自动重试";
const ERR_CONFIRM_UNKNOWN: &str =
    "MCP_UNKNOWN: 独占租约确认未完成，请人工核对 daemon，禁止自动重试";
const ERR_MAINTAIN_UNKNOWN: &str =
    "MCP_UNKNOWN: 独占租约续约或复核未确认，请人工核对 daemon，禁止自动重试";
const ERR_RELEASE_UNKNOWN: &str =
    "MCP_UNKNOWN: 独占租约释放未确认，请人工核对 daemon，禁止自动重试";

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeaseKind {
    Interaction,
    Write,
}

impl LeaseKind {
    const fn receipt(self) -> &'static str {
        match self {
            Self::Interaction => "已确认并释放本次独占交互租约",
            Self::Write => "已确认并释放本次独占写租约",
        }
    }
}

struct LeaseState {
    channel: Channel,
    kind: LeaseKind,
    token: String,
    holder: String,
}

impl LeaseState {
    async fn verify_live(&self) -> Result<(), ()> {
        let holder = match self.kind {
            LeaseKind::Interaction => {
                let request =
                    signed(p::Empty {}, INTERACTION_HEADER, &self.token).map_err(|_| ())?;
                p::interaction_client::InteractionClient::new(self.channel.clone())
                    .heartbeat(request)
                    .await
                    .map_err(|_| ())?
                    .into_inner()
            }
            LeaseKind::Write => {
                let request = signed(p::Empty {}, LEASE_HEADER, &self.token).map_err(|_| ())?;
                p::write_lease_client::WriteLeaseClient::new(self.channel.clone())
                    .get_holder(request)
                    .await
                    .map_err(|_| ())?
                    .into_inner()
            }
        };
        if !self.holder.is_empty() && holder.actor == self.holder && holder.remaining_ms > 0 {
            Ok(())
        } else {
            Err(())
        }
    }
}

struct LeaseGuard {
    inner: Option<LeaseState>,
}

impl LeaseGuard {
    fn new(channel: Channel, kind: LeaseKind, token: String, holder: String) -> Self {
        Self {
            inner: Some(LeaseState {
                channel,
                kind,
                token,
                holder,
            }),
        }
    }

    async fn verify_live(&self) -> Result<(), ()> {
        self.inner.as_ref().ok_or(())?.verify_live().await
    }

    async fn release(mut self) -> Result<(), String> {
        let state = self
            .inner
            .as_ref()
            .map(|state| (state.channel.clone(), state.kind, state.token.clone()));
        let result = match state {
            Some((channel, kind, token)) => release_on(channel, kind, &token).await,
            None => Ok(()),
        };
        self.inner = None;
        result
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        let Some(state) = self.inner.take() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            let _ = release_on(state.channel, state.kind, &state.token).await;
        });
    }
}

/// 在一次性人工批准后完成独占交互租约或写租约的申请、确认、维持与释放。
///
/// `write` 为 `false` 时申请独占交互租约，并在 `guard` 等待期间每 5 秒心跳续约；
/// 为 `true` 时申请独占写租约并周期复核持有者。daemon 当前没有写租约续约 RPC，
/// 写租约不会越过服务端期限。`guard` 在租约有效期间只执行一次。
///
/// 函数始终使用普通申请，不请求接管，也不向调用方返回令牌。`guard` 返回错误时
/// 仍会归还租约；归还本身未确认时返回 `MCP_UNKNOWN`。成功结果只包含固定脱敏回执。
pub async fn run<G, F>(port: u16, write: bool, guard: G) -> Result<String, String>
where
    G: FnOnce() -> F,
    F: Future<Output = Result<(), String>>,
{
    if port == 0 {
        return Err(ERR_PORT.to_owned());
    }
    let kind = if write {
        LeaseKind::Write
    } else {
        LeaseKind::Interaction
    };
    let channel = connect(port).await?;
    let lease = acquire_owned(channel, kind).await?;

    let result = match lease.verify_live().await {
        Ok(()) => match guard_with_maintenance(&lease, guard).await {
            Ok(()) => lease
                .verify_live()
                .await
                .map_err(|_| ERR_CONFIRM_UNKNOWN.to_owned()),
            Err(error) => Err(error),
        },
        Err(()) => Err(ERR_CONFIRM_UNKNOWN.to_owned()),
    };
    let released = lease.release().await;
    match (result, released) {
        (Ok(()), Ok(())) => Ok(kind.receipt().to_owned()),
        (Err(error), Ok(())) => Err(error),
        (_, Err(_)) => Err(ERR_RELEASE_UNKNOWN.to_owned()),
    }
}

async fn connect(port: u16) -> Result<Channel, String> {
    Endpoint::from_shared(format!("http://127.0.0.1:{port}"))
        .map_err(|_| ERR_OFFLINE.to_owned())?
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(RPC_TIMEOUT)
        .connect()
        .await
        .map_err(|_| ERR_OFFLINE.to_owned())
}

async fn acquire_owned(channel: Channel, kind: LeaseKind) -> Result<LeaseGuard, String> {
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        if tx.is_closed() {
            return;
        }
        let result = acquire_on(channel, kind).await;
        let _ = tx.send(result);
    });
    rx.await.map_err(|_| ERR_ACQUIRE_UNKNOWN.to_owned())?
}

async fn acquire_on(channel: Channel, kind: LeaseKind) -> Result<LeaseGuard, String> {
    let actor = p::ActorRequest {
        kind: ACTOR_KIND.to_owned(),
        name: ACTOR_NAME.to_owned(),
    };
    let response = match kind {
        LeaseKind::Interaction => {
            p::interaction_client::InteractionClient::new(channel.clone())
                .acquire(Request::new(actor))
                .await
        }
        LeaseKind::Write => {
            p::write_lease_client::WriteLeaseClient::new(channel.clone())
                .acquire(Request::new(actor))
                .await
        }
    };
    let grant = response
        .map_err(|status| acquire_error(&status))?
        .into_inner();
    if grant.token.is_empty() {
        return Err(ERR_ACQUIRE_UNKNOWN.to_owned());
    }
    let holder = grant.holder.map(|holder| holder.actor).unwrap_or_default();
    Ok(LeaseGuard::new(channel, kind, grant.token, holder))
}

async fn guard_with_maintenance<G, F>(lease: &LeaseGuard, guard: G) -> Result<(), String>
where
    G: FnOnce() -> F,
    F: Future<Output = Result<(), String>>,
{
    let guard = guard();
    tokio::pin!(guard);
    let maintain = async {
        let mut interval = tokio::time::interval(MAINTAIN_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        loop {
            interval.tick().await;
            if lease.verify_live().await.is_err() {
                return Err(ERR_MAINTAIN_UNKNOWN.to_owned());
            }
        }
    };
    tokio::pin!(maintain);
    tokio::select! {
        biased;
        result = &mut guard => result,
        result = &mut maintain => result,
    }
}

async fn release_on(channel: Channel, kind: LeaseKind, token: &str) -> Result<(), String> {
    let response = match kind {
        LeaseKind::Interaction => {
            let request = signed(p::Empty {}, INTERACTION_HEADER, token)?;
            p::interaction_client::InteractionClient::new(channel)
                .release(request)
                .await
        }
        LeaseKind::Write => {
            let request = signed(p::Empty {}, LEASE_HEADER, token)?;
            p::write_lease_client::WriteLeaseClient::new(channel)
                .release(request)
                .await
        }
    };
    response
        .map(|_| ())
        .map_err(|_| ERR_RELEASE_UNKNOWN.to_owned())
}

fn signed<T>(message: T, header: &'static str, token: &str) -> Result<Request<T>, String> {
    let mut value = MetadataValue::try_from(token).map_err(|_| ERR_CONFIRM_UNKNOWN.to_owned())?;
    value.set_sensitive(true);
    let mut request = Request::new(message);
    request.metadata_mut().insert(header, value);
    Ok(request)
}

fn acquire_error(status: &Status) -> String {
    let reason = status
        .metadata()
        .get("x-openape-reason")
        .and_then(|value| value.to_str().ok());
    if reason == Some("not_connected") {
        return ERR_NOT_CONNECTED.to_owned();
    }
    match status.code() {
        tonic::Code::AlreadyExists
        | tonic::Code::PermissionDenied
        | tonic::Code::FailedPrecondition
        | tonic::Code::Unauthenticated
        | tonic::Code::Aborted => ERR_DENIED.to_owned(),
        tonic::Code::InvalidArgument => "MCP_ARGUMENT: 独占租约申请参数无效".to_owned(),
        _ => ERR_ACQUIRE_UNKNOWN.to_owned(),
    }
}

/// 临时写权只服务本次操作，切页在 daemon 独占区内再次检查进入页。
pub(crate) async fn device(
    port: u16,
    action: &p::AssistedAction,
    guard: impl Future<Output = Result<(), String>>,
) -> Result<String, String> {
    let channel = connect(port).await?;
    let lease = acquire_owned(channel.clone(), LeaseKind::Write).await?;
    let result = async {
        let mut client = p::write_client::WriteClient::new(channel);
        let token = &lease.inner.as_ref().ok_or(ERR_CONFIRM_UNKNOWN)?.token;
        match action {
            p::AssistedAction::CalibrationPageSet { expected, target } => {
                let before = client
                    .get_cal_page(p::Empty {})
                    .await
                    .map_err(|_| "MCP_DENIED: 未能读取当前页")?;
                if !before
                    .metadata()
                    .get("x-openape-page-guard")
                    .is_some_and(|v| v == "expected-v1")
                {
                    return Err("MCP_DENIED: 当前服务不支持独占区原页复核".into());
                }
                if before.get_ref().page != u32::from(*expected) {
                    return Err("MCP_CONFLICT: 当前页不符".into());
                }
                let mut req = signed(
                    p::SetCalPageRequest {
                        page: u32::from(*target),
                    },
                    LEASE_HEADER,
                    token,
                )?;
                req.metadata_mut()
                    .insert("x-openape-expected-page", u32::from(*expected).into());
                guard.await?;
                let reply = client.set_cal_page(req).await.map_err(|e| {
                    if e.code() == tonic::Code::Aborted {
                        "MCP_CONFLICT: 原页已变化"
                    } else {
                        "MCP_UNKNOWN: 切页结果未确认，禁止重试"
                    }
                })?;
                if reply.get_ref().page != u32::from(*target) {
                    return Err("MCP_UNKNOWN: 切页回读不符，禁止重试".into());
                }
                Ok(format!("已核对标定页 {expected} → {target}"))
            }
            p::AssistedAction::SessionEcuUnlock {} => {
                let request = signed(p::Empty {}, LEASE_HEADER, token)?;
                guard.await?;
                client
                    .unlock(request)
                    .await
                    .map_err(|_| "MCP_UNKNOWN: 解锁结果未确认，禁止重试")?;
                Ok("主通道授权服务已确认解锁".into())
            }
            _ => Err("MCP_ARGUMENT".into()),
        }
    }
    .await;
    lease.release().await?;
    result
}

pub(crate) async fn script_version(port: u16) -> Result<p::ScriptVersion, String> {
    p::script_runtime_client::ScriptRuntimeClient::new(connect(port).await?)
        .inspect(p::Empty {})
        .await
        .map(|r| r.into_inner())
        .map_err(|_| "MCP_DENIED: 需要已启动且未授写权的脚本宿主".into())
}

pub(crate) async fn script_operation(
    port: u16,
    version: &p::ScriptVersion,
    op: &str,
    source: &str,
    guard: impl Future<Output = Result<(), String>>,
) -> Result<String, String> {
    if op == "inspect" {
        guard.await?;
        let current = script_version(port).await?;
        if &current != version {
            return Err("MCP_CONFLICT: 脚本版本变化".into());
        }
        return Ok(serde_json::json!({"operation":op,"generation":current.generation,"source_digest":current.source_digest,"revision":current.revision,"epoch":current.epoch}).to_string());
    }
    let channel = connect(port).await?;
    let lease = acquire_owned(channel.clone(), LeaseKind::Write).await?;
    let result=async{
        let token=&lease.inner.as_ref().ok_or(ERR_CONFIRM_UNKNOWN)?.token;
        let req=signed(p::ScriptChange{expected:Some(version.clone()),operation:op.to_owned(),source:source.to_owned()},LEASE_HEADER,token)?;
        let mut client=p::script_runtime_client::ScriptRuntimeClient::new(channel);
        guard.await?;
        let receipt=client.change(req).await.map_err(|status|match status.code(){
            tonic::Code::Aborted=>"MCP_CONFLICT: 脚本审批已过期",
            tonic::Code::InvalidArgument=>"MCP_ARGUMENT: 脚本输入无效",
            _=>"MCP_UNKNOWN: 脚本操作未确认，请核对运行报告，禁止重发"
        })?.into_inner();
        let current=receipt.current.ok_or("MCP_UNKNOWN: 未返回脚本版本")?;
        if current.instance!=version.instance || current.generation!=version.generation.saturating_add(u64::from(op!="trial")) || (op=="trial" && &current!=version) || (op=="deploy" && current.source_digest!=crate::portable::sha256_hex(source.as_bytes())){
            return Err("MCP_UNKNOWN: 脚本回执与审批不一致".into())
        }
        Ok(serde_json::json!({"operation":op,"generation":current.generation,"source_digest":current.source_digest,"batches":receipt.batches,"rejected_intents":receipt.rejected_intents,"trial_outputs":receipt.trial_outputs,"trial_intents":receipt.trial_intents}).to_string())
    }.await;
    lease.release().await?;
    result
}

pub(crate) async fn write_raw(
    port: u16,
    binding: &crate::assist_transaction::ConfigTransactionBinding,
    expected: &p::CalibrationDatasetInput,
    target: &p::CalibrationDatasetInput,
    trial: Option<(&p::ScriptVersion, &str)>,
    guard: impl Future<Output = Result<(), String>>,
) -> Result<(String, Option<u64>), String> {
    use openape_cal_core::hex;
    let writes = crate::assist_raw::prepare(expected, target)?.writes;
    let originals = expected
        .entries
        .iter()
        .map(|e| hex::decode(&e.raw_hex).ok_or("MCP_ARGUMENT"))
        .collect::<Result<Vec<_>, _>>()?;
    let mode = match expected.mode {
        p::CalibrationDatasetMode::ElfOnly => "elf_only",
        p::CalibrationDatasetMode::WithA2l => "with_a2l",
    };
    let input = p::CheckedBatch {
        instance: binding.instance_id.clone(),
        revision: binding.expected_revision,
        epoch: binding.expected_epoch.ok_or("MCP_CONFLICT")?,
        mode: mode.to_owned(),
        originals,
        writes: writes.clone(),
        trial: trial.map(|(v, s)| p::ScriptChange {
            expected: Some(v.clone()),
            operation: "trial".into(),
            source: s.to_owned(),
        }),
    };
    let channel = connect(port).await?;
    let lease = acquire_owned(channel.clone(), LeaseKind::Write).await?;
    let result = async {
        let mut client = p::checked_calibration_client::CheckedCalibrationClient::new(channel);
        let request = signed(
            input,
            LEASE_HEADER,
            &lease.inner.as_ref().ok_or(ERR_CONFIRM_UNKNOWN)?.token,
        )?;
        guard.await?;
        let reply = client
            .write_batch(request)
            .await
            .map_err(|status| match status.code() {
                tonic::Code::Aborted => "MCP_CONFLICT: 预期字节、脚本意图或代次与设备不符",
                tonic::Code::Unimplemented => "MCP_DENIED: 服务不支持原值复核",
                _ => "MCP_UNKNOWN: 批写结果未确认，禁止重试",
            })?;
        let at = reply
            .metadata()
            .get(p::READBACK_US_HEADER)
            .and_then(|v| v.to_str().ok()?.parse().ok());
        let result = reply.into_inner();
        if !result.committed
            || !result.unrestored.is_empty()
            || result.written.len() != writes.len()
        {
            return Err(format!(
                "MCP_UNKNOWN: 批写未确认，未恢复 {} 项，核查审计，禁止重试",
                result.unrestored.len()
            ));
        }
        for ((entry, w), out) in expected.entries.iter().zip(&writes).zip(&result.written) {
            if out.symbol != w.symbol
                || !out
                    .before_hex
                    .replace(' ', "")
                    .eq_ignore_ascii_case(&entry.raw_hex)
                || !out
                    .after_hex
                    .replace(' ', "")
                    .eq_ignore_ascii_case(&w.data_hex)
            {
                return Err("MCP_UNKNOWN: 批写回执不符，请核查审计".into());
            }
        }
        Ok((
            format!(
                "{} · 已逐项回读 {}",
                if trial.is_some() {
                    "Lua 单拍意图"
                } else {
                    "MCP 原始标定"
                },
                writes
                    .iter()
                    .map(|w| w.symbol.as_str())
                    .collect::<Vec<_>>()
                    .join("、")
            ),
            at,
        ))
    }
    .await;
    lease.release().await?;
    result
}
