//! 长会话将交互令牌留在内存中。标准输出每行恰好一个应答。
use openape_cli::commands::{daemon_fault, daemon_status_fault};
use openape_diag::Fault;
use openape_proto::{
    self as p, adapter_client::AdapterClient, adapter_config_client::AdapterConfigClient,
    control_client::ControlClient, interaction_client::InteractionClient,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{BufRead, Write},
    time::Duration,
};
use tonic::{
    Code, Request, Status,
    metadata::{Ascii, MetadataValue},
    transport::{Channel, Endpoint},
};

const MUTATION_WINDOW: usize = 256;
const INVALID_ID_ACTION: &str = "使用递增的无符号整数 request_id，结果未知时先读回";
const STALE_RECEIPT_MESSAGE: &str = "编号已超出会话窗口，旧回执可能已淘汰，请查询审计并读回";
const STALE_RECEIPT_ACTION: &str =
    "读回设备当前状态并查询审计，确认结果后再用新编号继续，禁止重放旧请求";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Outcome {
    Eof,
    Exit(u64),
}

struct Session {
    channel: Channel,
    token: MetadataValue<Ascii>,
    actor: String,
}

fn interaction_token(raw: &str) -> Result<MetadataValue<Ascii>, Fault> {
    let mut token = MetadataValue::try_from(raw).map_err(daemon_fault)?;
    token.set_sensitive(true);
    Ok(token)
}

impl Session {
    fn signed<T>(&self, msg: T) -> Request<T> {
        let mut req = Request::new(msg);
        req.metadata_mut()
            .insert("x-openape-interaction", self.token.clone());
        req
    }
    async fn call(&self, input: &Value) -> Result<Value, Status> {
        let channel = self.channel.clone();
        let mut config = AdapterConfigClient::new(channel.clone());
        let mut control = ControlClient::new(channel.clone());
        let empty = p::Empty {};
        let id = input["request_id"]
            .as_u64()
            .ok_or_else(|| Status::invalid_argument("缺少请求编号"))?;
        let control_request = || {
            let mut req = self.signed(empty);
            req.metadata_mut().insert("x-openape-request-id", id.into());
            req
        };
        let doc = || {
            input["toml"]
                .as_str()
                .map(|s| p::ConfigDocument { toml: s.to_owned() })
                .ok_or_else(|| Status::invalid_argument("需要完整的 toml 字符串"))
        };
        let op = input["op"].as_str().unwrap_or_default();
        let result = match op {
            "capabilities" => json!(
                AdapterClient::new(channel)
                    .query_capabilities(empty)
                    .await?
                    .into_inner()
            ),
            "effective" => json!(config.effective(empty).await?.into_inner()),
            "transactions" => json!(config.transactions(empty).await?.into_inner()),
            "check" => json!(config.check(doc()?).await?.into_inner()),
            "probe" => json!(config.probe(self.signed(doc()?)).await?.into_inner()),
            "connect" => json!(control.connect_ecu(control_request()).await?.into_inner()),
            "disconnect" => json!(control.disconnect(control_request()).await?.into_inner()),
            "apply" | "rollback" => {
                let mut req = self.signed(p::ConfigCommitRequest {
                    toml: if op == "apply" {
                        doc()?.toml
                    } else {
                        String::new()
                    },
                    operation_id: input["operation_id"]
                        .as_str()
                        .ok_or_else(|| Status::invalid_argument("需要唯一 operation_id"))?
                        .to_owned(),
                    actor: self.actor.clone(),
                    expected_revision: input["revision"].as_u64().ok_or_else(|| {
                        Status::invalid_argument("先执行 effective 并提供 revision")
                    })?,
                    instance_id: input["instance_id"].as_str().unwrap_or_default().to_owned(),
                    expected_epoch: input["epoch"].as_u64(),
                });
                req.metadata_mut().insert("x-openape-request-id", id.into());
                let reply = if op == "apply" {
                    config.apply(req).await?
                } else {
                    config.rollback(req).await?
                };
                json!(reply.into_inner())
            }
            _ => {
                return Err(Status::invalid_argument(
                    "未知操作，请查看 openape session --guide",
                ));
            }
        };
        Ok(result)
    }
}

fn taken_over(status: &Status) -> bool {
    status
        .metadata()
        .get("x-openape-reason")
        .is_some_and(|v| v == "lease_taken_over")
}

fn next_action(status: &Status) -> String {
    if let Some(action) = daemon_status_fault(status.clone())
        .hint()
        .filter(|hint| !hint.is_empty())
    {
        return action.to_owned();
    }
    match status.code() {
        Code::OutOfRange => "旧回执已淘汰，请查询审计并读回设备当前状态，禁止重放旧请求".to_owned(),
        Code::AlreadyExists => {
            "同一请求编号已用于不同参数，请使用递增的新编号并核对原请求结果".to_owned()
        }
        Code::ResourceExhausted => {
            "等待在途操作结束后查询审计并读回，禁止重放结果未知的请求".to_owned()
        }
        _ => "核对会话和有效配置，结果不确定时查询 transactions".to_owned(),
    }
}

fn error_reply(id: u64, status: &Status) -> Value {
    if taken_over(status) {
        json!({
            "request_id": id,
            "status": "error",
            "code": "lease_taken_over",
            "message": "桌面已接管，当前会话无法继续操作",
            "next_action": "请退出当前会话，核对有效配置后重新申请交互权",
        })
    } else {
        json!({
            "request_id": id,
            "status": "error",
            "code": format!("{:?}", status.code()),
            "message": status.message(),
            "next_action": next_action(status),
        })
    }
}

fn write_reply(reply: &Value) -> Result<(), Fault> {
    writeln!(std::io::stdout(), "{reply}").map_err(daemon_fault)
}

async fn serve(session: &Session) -> Result<Outcome, Fault> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let mut highest = None;
    let mut mutations = VecDeque::new();
    let mut evicted_through = None;
    while let Some(line) = rx.recv().await {
        let line = line.map_err(daemon_fault)?;
        let input: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let id = input["request_id"].as_u64();
        let op = input["op"].as_str();
        // 编号变更交给 daemon 对照参数与回执，避免重发时误判为新操作。
        let tracked = matches!(op, Some("apply" | "rollback" | "connect" | "disconnect"));
        let retry = tracked && id.is_some_and(|n| mutations.contains(&n));
        let Some(id) = id else {
            write_reply(&json!({
                "request_id": null,
                "status": "error",
                "code": "invalid_request_id",
                "next_action": INVALID_ID_ACTION,
            }))?;
            continue;
        };
        if highest.is_some_and(|last| id <= last) && !retry {
            let reply = if tracked && evicted_through.is_some_and(|oldest| id <= oldest) {
                json!({
                    "request_id": id,
                    "status": "error",
                    "code": "OutOfRange",
                    "message": STALE_RECEIPT_MESSAGE,
                    "next_action": STALE_RECEIPT_ACTION,
                })
            } else {
                json!({
                    "request_id": id,
                    "status": "error",
                    "code": "invalid_request_id",
                    "next_action": INVALID_ID_ACTION,
                })
            };
            write_reply(&reply)?;
            continue;
        }
        if op == Some("exit") {
            return Ok(Outcome::Exit(id));
        }
        if tracked && !retry {
            if mutations.len() == MUTATION_WINDOW {
                evicted_through = mutations.pop_front();
            }
            mutations.push_back(id);
        }
        highest = highest.max(Some(id));
        let reply = match session.call(&input).await {
            Ok(value) if value["valid"] == false || value["ok"] == false => {
                let code = if value["valid"] == false {
                    "invalid_config"
                } else {
                    "probe_unavailable"
                };
                json!({
                    "request_id": id,
                    "status": "error",
                    "code": code,
                    "message": value["message"],
                    "next_action": "校验配置并选择可探测的本地通道",
                    "result": value,
                })
            }
            Ok(value) if value["committed"] == false => json!({
                "request_id": id,
                "status": "error",
                "code": value["code"],
                "next_action": value["next_action"],
                "result": value,
            }),
            Ok(value) => json!({"request_id": id, "status": "ok", "result": value}),
            Err(err) => error_reply(id, &err),
        };
        write_reply(&reply)?;
    }
    Ok(Outcome::Eof)
}

fn session_fault(status: Status) -> Fault {
    if taken_over(&status) {
        daemon_fault("人工已接管，当前交互权已失效。请核对配置后重新申请会话。")
            .with_context("x-openape-reason", "lease_taken_over")
    } else {
        daemon_status_fault(status)
    }
}

pub(super) async fn run(url: &str, actor: &str) -> Result<String, Fault> {
    let channel = Endpoint::new(url.to_owned())
        .and_then(|e| e.user_agent("openape-cli"))
        .map_err(daemon_fault)?
        .connect()
        .await
        .map_err(daemon_fault)?;
    let mut client = InteractionClient::new(channel.clone());
    let grant = client
        .acquire(p::ActorRequest {
            kind: "cli".into(),
            name: actor.to_owned(),
        })
        .await
        .map_err(daemon_status_fault)?
        .into_inner();
    let token = interaction_token(&grant.token)?;
    let session = Session {
        channel,
        token,
        actor: grant
            .holder
            .ok_or_else(|| daemon_fault("缺少交互持有者"))?
            .actor,
    };
    eprintln!(
        "已获得独占交互权。每行输入一个 JSON 请求，退出请输入带 request_id 的 exit 或关闭输入。"
    );
    let mut heartbeats = client.clone();
    let renew = async {
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            heartbeats
                .heartbeat(session.signed(p::Empty {}))
                .await
                .map_err(session_fault)?;
        }
    };
    let outcome = tokio::select! {
        result = serve(&session) => result,
        result = renew => result,
    };
    let released = client.release(session.signed(p::Empty {})).await;
    match outcome {
        Ok(Outcome::Exit(id)) => match released {
            Ok(_) => {
                write_reply(&json!({
                    "request_id": id,
                    "status": "ok",
                    "result": "exit",
                }))?;
                Ok(String::new())
            }
            Err(status) => {
                let _ = write_reply(&error_reply(id, &status));
                Err(session_fault(status))
            }
        },
        Ok(Outcome::Eof) => {
            released.map_err(session_fault)?;
            Ok(String::new())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interaction_token_never_appears_in_request_debug_output() {
        let token = super::interaction_token("test-session-secret").unwrap();
        assert!(token.is_sensitive());
        let mut request = tonic::Request::new(());
        request
            .metadata_mut()
            .insert("x-openape-interaction", token);
        assert!(!format!("{request:?}").contains("test-session-secret"));
    }

    #[test]
    fn error_reply_preserves_server_action_and_audit_fallback() {
        let mut status = Status::failed_precondition("请先释放写权");
        status.metadata_mut().insert(
            "x-openape-action",
            MetadataValue::from_static("wait_or_take_over"),
        );
        let reply = error_reply(7, &status);
        assert_eq!(reply["code"], "FailedPrecondition");
        assert_eq!(reply["message"], "请先释放写权");
        assert_eq!(reply["next_action"], "wait_or_take_over");

        let stale = error_reply(8, &Status::out_of_range("旧回执已淘汰，请查询审计并读回"));
        assert_eq!(stale["code"], "OutOfRange");
        assert!(
            stale["next_action"]
                .as_str()
                .is_some_and(|action| action.contains("审计") && action.contains("读回"))
        );
    }
}
