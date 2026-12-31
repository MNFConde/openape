//! P10 适配配置受控事务。调用方负责展示本机草稿并完成审批回环 guard；本模块
//! 只接受内联 TOML，不解析或打开远程路径。每次提交只发送一次 Apply/Rollback RPC。

use openape_proto as p;
use serde::Serialize;
use std::{future::Future, time::Duration};
use tonic::{Request, metadata::MetadataValue, transport::Endpoint};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RPC_MESSAGE_BYTES: usize = 2 << 20;
const INTERACTION_HEADER: &str = "x-openape-interaction";
/// 事务所依据的 daemon 身份与版本。应取自调用方显示给人工的有效配置快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigTransactionBinding {
    /// daemon 实例标识。
    pub instance_id: String,
    /// 有效配置代次。
    pub expected_revision: u64,
    /// 当前连接代次；必须与审批快照一致。
    pub expected_epoch: Option<u64>,
}

/// 稳定、脱敏的配置事务回执。
#[derive(Debug, Clone, Serialize)]
struct TransactionReceipt {
    schema_version: u32,
    capability: &'static str,
    operation_id: String,
    committed: bool,
    code: String,
    device_state: String,
    revision: u64,
    digest: String,
    verified: bool,
}

/// 人工批准后应用用户选定的本机配置草稿。
///
/// `draft_toml` 是界面传入的内容，不是路径。`guard` 在所有异步预检和租约申请
/// 完成后、Apply 发出前执行；返回 `false` 或失败时不会发送提交 RPC。预检结果
/// 与当前有效配置代次不一致时拒绝。RPC 一旦发出，无论超时或断连都不自动重试。
pub async fn apply_config<G, F>(
    port: u16,
    actor_kind: &str,
    actor_name: &str,
    operation_id: &str,
    binding: &ConfigTransactionBinding,
    draft_toml: &str,
    guard: G,
) -> Result<String, String>
where
    G: FnOnce() -> F,
    F: Future<Output = Result<bool, String>>,
{
    validate_inputs(port, actor_kind, actor_name, operation_id, binding)?;
    p::validate_config_check_input(draft_toml).map_err(|_| "MCP_ARGUMENT".to_owned())?;
    openape_assembly::config::BootConfig::from_toml(draft_toml)
        .map_err(|_| "MCP_ARGUMENT".to_owned())?;
    run_transaction(
        port,
        actor_kind,
        actor_name,
        operation_id,
        binding,
        Some(draft_toml),
        guard,
    )
    .await
}

/// 人工批准后回滚当前 daemon 进程内最近一次成功的配置切换。
///
/// 回滚仍使用调用方核对过的实例、有效配置代次和连接代次，并走相同交互租约、
/// 写前异步 guard 与提交后有效配置复核。RPC 发出后不自动重试。
pub async fn rollback_config<G, F>(
    port: u16,
    actor_kind: &str,
    actor_name: &str,
    operation_id: &str,
    binding: &ConfigTransactionBinding,
    guard: G,
) -> Result<String, String>
where
    G: FnOnce() -> F,
    F: Future<Output = Result<bool, String>>,
{
    validate_inputs(port, actor_kind, actor_name, operation_id, binding)?;
    run_transaction(
        port,
        actor_kind,
        actor_name,
        operation_id,
        binding,
        None,
        guard,
    )
    .await
}

fn validate_inputs(
    port: u16,
    actor_kind: &str,
    actor_name: &str,
    operation_id: &str,
    binding: &ConfigTransactionBinding,
) -> Result<(), String> {
    let valid_actor = |value: &str| {
        !value.is_empty()
            && value.len() <= 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
    };
    if port == 0
        || !valid_actor(actor_kind)
        || !valid_actor(actor_name)
        || operation_id.is_empty()
        || operation_id.len() > 64
        || !operation_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        || binding.instance_id.is_empty()
        || binding.instance_id.len() > 128
        || binding.instance_id.chars().any(char::is_control)
    {
        return Err("MCP_ARGUMENT".to_owned());
    }
    Ok(())
}

async fn run_transaction<G, F>(
    port: u16,
    actor_kind: &str,
    actor_name: &str,
    operation_id: &str,
    binding: &ConfigTransactionBinding,
    draft_toml: Option<&str>,
    guard: G,
) -> Result<String, String>
where
    G: FnOnce() -> F,
    F: Future<Output = Result<bool, String>>,
{
    let channel = connect(port).await?;
    let interaction_token = acquire_interaction(channel.clone(), actor_kind, actor_name).await?;
    let result = async {
        let rollback = draft_toml.is_none();
        verify_baseline(channel.clone(), binding).await?;
        if let Some(toml) = draft_toml {
            preflight(channel.clone(), toml).await?;
        }
        let approved = tokio::time::timeout(RPC_TIMEOUT, guard())
            .await
            .map_err(|_| "MCP_STOP: 写前确认超时，未提交，请重新申请".to_owned())?
            .map_err(|_| "MCP_STOP: 写前确认失败，未提交，请重新申请".to_owned())?;
        if !approved {
            return Err("MCP_STOP: 已取消或已接管，未提交".to_owned());
        }
        let request = p::ConfigCommitRequest {
            toml: draft_toml.unwrap_or_default().to_owned(),
            operation_id: operation_id.to_owned(),
            actor: format!("{actor_kind}:{actor_name}"),
            instance_id: binding.instance_id.clone(),
            expected_revision: binding.expected_revision,
            expected_epoch: binding.expected_epoch,
        };
        let reply = commit_once(channel.clone(), request, rollback, &interaction_token).await?;
        if reply.operation_id != operation_id || safe_device_state(&reply.device_state) == "unknown"
        {
            return Err("MCP_UNKNOWN: 配置操作号或设备状态未确认，禁止重试".into());
        }
        if !reply.committed {
            return Err(if reply.code.is_empty() {
                "MCP_CONFIG_REJECTED".to_owned()
            } else {
                safe_code(&reply.code)
            });
        }
        let effective = effective(channel.clone())
            .await
            .map_err(|_| "MCP_UNKNOWN")?;
        let config = reply
            .config
            .as_ref()
            .ok_or_else(|| "MCP_UNKNOWN: 提交回执缺少有效配置".to_owned())?;
        let verified = !reply.digest.is_empty()
            && effective.config_revision == reply.revision
            && effective.config_revision == config.config_revision
            && effective.digest == reply.digest
            && effective.digest == config.digest;
        if !verified {
            return Err("MCP_UNKNOWN: 提交后有效配置与回执不一致；禁止重发，请人工核查".to_owned());
        }
        let receipt = TransactionReceipt {
            schema_version: 1,
            capability: if rollback {
                "adapter.config_rollback"
            } else {
                "adapter.config_apply"
            },
            operation_id: reply.operation_id,
            committed: reply.committed,
            code: safe_code(&reply.code),
            device_state: safe_device_state(&reply.device_state).to_owned(),
            revision: reply.revision,
            digest: reply.digest,
            verified,
        };
        serde_json::to_string(&receipt).map_err(|_| "MCP_CONFIG_FAILED".to_owned())
    }
    .await;
    let release_interaction = release_interaction(channel, &interaction_token).await;
    match (result, release_interaction) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(error),
        (_, Err(_)) => Err("MCP_UNKNOWN: 交互租约释放未确认；请核对 daemon 状态".to_owned()),
    }
}

async fn connect(port: u16) -> Result<tonic::transport::Channel, String> {
    Endpoint::from_shared(format!("http://127.0.0.1:{port}"))
        .map_err(|_| "MCP_CONFIG_UNAVAILABLE".to_owned())?
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(RPC_TIMEOUT)
        .connect()
        .await
        .map_err(|_| "MCP_CONFIG_UNAVAILABLE".to_owned())
}

async fn acquire_interaction(
    channel: tonic::transport::Channel,
    kind: &str,
    name: &str,
) -> Result<String, String> {
    let mut client = p::interaction_client::InteractionClient::new(channel);
    let grant = client
        .acquire(p::ActorRequest {
            kind: kind.to_owned(),
            name: name.to_owned(),
        })
        .await
        .map_err(|status| match status.code() {
            tonic::Code::FailedPrecondition
            | tonic::Code::AlreadyExists
            | tonic::Code::PermissionDenied
            | tonic::Code::InvalidArgument => "MCP_CONFIG_LEASE_REJECTED".to_owned(),
            _ => "MCP_UNKNOWN: 交互租约申请未确认，请人工核查".to_owned(),
        })?
        .into_inner();
    if grant.token.is_empty() {
        return Err("MCP_CONFIG_LEASE_REJECTED".to_owned());
    }
    Ok(grant.token)
}

impl ConfigTransactionBinding {
    /// 在人工审批前冻结实例、配置和建链代次。
    pub async fn capture(port: u16) -> Result<Self, String> {
        Self::read(connect(port).await?).await
    }
    async fn read(channel: tonic::transport::Channel) -> Result<Self, String> {
        let caps = p::adapter_client::AdapterClient::new(channel.clone())
            .query_capabilities(p::Empty {})
            .await
            .map_err(|_| "MCP_CONFIG_READ_FAILED")?
            .into_inner();
        let current = effective(channel).await?;
        if caps.instance_id.is_empty() || u64::from(caps.config_revision) != current.config_revision
        {
            return Err("MCP_CONFIG_STALE".into());
        }
        Ok(Self {
            instance_id: caps.instance_id,
            expected_revision: current.config_revision,
            expected_epoch: Some(caps.connection_epoch),
        })
    }
}

async fn verify_baseline(
    channel: tonic::transport::Channel,
    binding: &ConfigTransactionBinding,
) -> Result<(), String> {
    if &ConfigTransactionBinding::read(channel).await? != binding {
        return Err("MCP_CONFIG_STALE: 有效配置代次变化，请重新核对".to_owned());
    }
    Ok(())
}

async fn effective(
    channel: tonic::transport::Channel,
) -> Result<p::EffectiveAdapterConfig, String> {
    let mut client = p::adapter_config_client::AdapterConfigClient::new(channel)
        .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
    client
        .effective(p::Empty {})
        .await
        .map(|reply| reply.into_inner())
        .map_err(|_| "MCP_CONFIG_READ_FAILED".to_owned())
}

async fn preflight(channel: tonic::transport::Channel, toml: &str) -> Result<(), String> {
    let mut client = p::adapter_config_client::AdapterConfigClient::new(channel)
        .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
    let checked = client
        .check(p::ConfigDocument {
            toml: toml.to_owned(),
        })
        .await
        .map_err(|_| "MCP_CONFIG_CHECK_FAILED".to_owned())?
        .into_inner();
    if !checked.valid {
        return Err("MCP_CONFIG_INVALID".to_owned());
    }
    Ok(())
}

async fn commit_once(
    channel: tonic::transport::Channel,
    value: p::ConfigCommitRequest,
    rollback: bool,
    interaction: &str,
) -> Result<p::ConfigCommitResult, String> {
    let mut request = Request::new(value);
    let mut token =
        MetadataValue::try_from(interaction).map_err(|_| "MCP_CONFIG_LEASE_REJECTED")?;
    token.set_sensitive(true);
    request.metadata_mut().insert(INTERACTION_HEADER, token);
    request
        .metadata_mut()
        .insert("x-openape-request-id", MetadataValue::from_static("1"));
    let mut client = p::adapter_config_client::AdapterConfigClient::new(channel)
        .max_decoding_message_size(MAX_RPC_MESSAGE_BYTES);
    let response = if rollback {
        client.rollback(request).await
    } else {
        client.apply(request).await
    };
    response
        .map(|reply| reply.into_inner())
        .map_err(|_| "MCP_UNKNOWN: RPC 已发送但未收到确定回执；禁止重发，请查询事务账本".to_owned())
}

async fn release_interaction(
    channel: tonic::transport::Channel,
    token: &str,
) -> Result<(), String> {
    let mut request = Request::new(p::Empty {});
    let mut token = MetadataValue::try_from(token).map_err(|_| "release")?;
    token.set_sensitive(true);
    request.metadata_mut().insert(INTERACTION_HEADER, token);
    p::interaction_client::InteractionClient::new(channel)
        .release(request)
        .await
        .map(|_| ())
        .map_err(|_| "release".to_owned())
}

fn safe_code(value: &str) -> String {
    if value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
    {
        value.to_owned()
    } else {
        String::new()
    }
}

fn safe_device_state(value: &str) -> &'static str {
    match value {
        "not_dispatched" => "not_dispatched",
        "confirmed" => "confirmed",
        "restored" => "restored",
        "unknown" => "unknown",
        _ => "unknown",
    }
}
