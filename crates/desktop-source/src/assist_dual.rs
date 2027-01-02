//! 人工批准后的双通道只读协作查询。
//!
//! 桌面完成人工批准并确认接管状态后调用 [`run`]。每次调用只对主、次回环端口各
//! 执行一次 `Session/Health` 查询，并行等待两个结果，不申请写权或交互租约，也
//! 不重试。输出沿用只读查询的版本化信封和固定错误码，不回显输入端口、gRPC 原始
//! 状态或服务端敏感文本。

use crate::assist_read::{
    self, ERR_ARGUMENT, ERR_FAILED, ERR_REJECTED, ERR_TIMEOUT, ERR_TOO_LARGE, ERR_UNAVAILABLE,
    ReadKind,
};
use serde::{Deserialize, Serialize};

const CAPABILITY: &str = "session.dual_channel";
const REDACTED: &str = "[redacted]";

/// 在人工批准后并行查询主、次两个独立回环 daemon。
///
/// 主端口、次端口均来自桌面，必须非零且互不相同。每个端口只调用一次
/// `Session/Health`，两个请求并行执行。有效端口下，即使单路或两路查询失败，也
/// 返回结构化 JSON，并在 `data.ok` 及对应 `a`/`b` 中明确失败；只有入参无效时才
/// 返回固定的 `MCP_READ_ARGUMENT`。输出不包含输入端口。
pub async fn run(primary: u16, secondary: u16) -> Result<String, String> {
    if primary == 0 || secondary == 0 || primary == secondary {
        return Err(ERR_ARGUMENT.to_owned());
    }
    let ports = [primary, secondary];
    let (primary_result, secondary_result) = tokio::join!(
        assist_read::read(primary, ReadKind::SessionHealth),
        assist_read::read(secondary, ReadKind::SessionHealth)
    );
    encode(
        check_channel(primary_result, ports),
        check_channel(secondary_result, ports),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadReply {
    schema_version: u32,
    capability: String,
    truncated: bool,
    redacted: bool,
    data: HealthReply,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HealthReply {
    ok: bool,
    version: String,
}

struct CheckedChannel {
    status: ChannelStatus,
    truncated: bool,
    redacted: bool,
}

#[derive(Serialize)]
struct ChannelStatus {
    ok: bool,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

#[derive(Serialize)]
struct DualChannelData {
    ok: bool,
    a: ChannelStatus,
    b: ChannelStatus,
}

#[derive(Serialize)]
struct Envelope<T> {
    schema_version: u32,
    capability: &'static str,
    truncated: bool,
    redacted: bool,
    data: T,
}

fn check_channel(result: Result<String, String>, ports: [u16; 2]) -> CheckedChannel {
    let raw = match result {
        Ok(raw) => raw,
        Err(error) => return failed(fixed_error(&error)),
    };
    let reply = match serde_json::from_str::<ReadReply>(&raw) {
        Ok(reply)
            if reply.schema_version == assist_read::SCHEMA_VERSION
                && reply.capability == ReadKind::SessionHealth.capability() =>
        {
            reply
        }
        _ => return failed(ERR_FAILED),
    };
    let (version, port_redacted) = without_ports(&reply.data.version, ports);
    let (ok, status) = if reply.data.ok {
        (true, "ok")
    } else {
        (false, "unhealthy")
    };
    CheckedChannel {
        status: ChannelStatus {
            ok,
            status,
            version: Some(version),
            error: None,
        },
        truncated: reply.truncated,
        redacted: reply.redacted || port_redacted,
    }
}

fn failed(error: &'static str) -> CheckedChannel {
    CheckedChannel {
        status: ChannelStatus {
            ok: false,
            status: "error",
            version: None,
            error: Some(error),
        },
        truncated: false,
        redacted: false,
    }
}

fn fixed_error(error: &str) -> &'static str {
    match error {
        ERR_ARGUMENT => ERR_ARGUMENT,
        ERR_TIMEOUT => ERR_TIMEOUT,
        ERR_UNAVAILABLE => ERR_UNAVAILABLE,
        ERR_REJECTED => ERR_REJECTED,
        ERR_TOO_LARGE => ERR_TOO_LARGE,
        _ => ERR_FAILED,
    }
}

fn without_ports(version: &str, ports: [u16; 2]) -> (String, bool) {
    if ports
        .into_iter()
        .any(|port| version.contains(&port.to_string()))
    {
        (REDACTED.to_owned(), true)
    } else {
        (version.to_owned(), false)
    }
}

fn encode(a: CheckedChannel, b: CheckedChannel) -> Result<String, String> {
    let data = DualChannelData {
        ok: a.status.ok && b.status.ok,
        a: a.status,
        b: b.status,
    };
    serde_json::to_string(&Envelope {
        schema_version: assist_read::SCHEMA_VERSION,
        capability: CAPABILITY,
        truncated: a.truncated || b.truncated,
        redacted: a.redacted || b.redacted,
        data,
    })
    .map_err(|_| ERR_FAILED.to_owned())
}
