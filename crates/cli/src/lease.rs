//! CLI 经 daemon 写入时使用的短期写权租约。
//!
//! CLI 只申请，不接管。每个操作都先拿一个服务端令牌，再把令牌放进后续
//! RPC 的 `x-openape-lease` 元数据。无论操作成功还是失败，拿到令牌后都会
//! 尝试归还，避免把写权留到租约自然超时。

use std::future::Future;

use openape_diag::{Domain, Fault, FaultCode, Severity};
use openape_proto::write_lease_client::WriteLeaseClient;
use openape_proto::{ActorRequest, Empty};
use tonic::metadata::MetadataValue;
use tonic::transport::Channel;
use tonic::{Request, Status};

const LEASE_HEADER: &str = "x-openape-lease";
const REASON_HEADER: &str = "x-openape-reason";
const ACTION_HEADER: &str = "x-openape-action";

pub(crate) trait LeaseRpc {
    fn acquire_cli(&mut self, name: &str) -> impl Future<Output = Result<String, Fault>> + Send;

    fn release_lease(&mut self, token: &str) -> impl Future<Output = Result<(), Fault>> + Send;
}

impl LeaseRpc for WriteLeaseClient<Channel> {
    fn acquire_cli(&mut self, name: &str) -> impl Future<Output = Result<String, Fault>> + Send {
        let name = actor_name(name).to_owned();
        async move {
            let grant = self
                .acquire(ActorRequest {
                    kind: "cli".to_owned(),
                    name,
                })
                .await
                .map_err(status_fault)?
                .into_inner();
            if grant.token.is_empty() {
                return Err(daemon_fault("daemon 返回了空写权令牌"));
            }
            Ok(grant.token)
        }
    }

    fn release_lease(&mut self, token: &str) -> impl Future<Output = Result<(), Fault>> + Send {
        let request = with_lease_metadata(Empty {}, token);
        async move {
            let request = request?;
            self.release(request).await.map_err(status_fault)?;
            Ok(())
        }
    }
}

/// 在 `operation` 外层自动申请、携带并释放 CLI 写权。
pub(crate) async fn with_cli_lease<R, T, F, Fut>(
    rpc: &mut R,
    actor: &str,
    operation: F,
) -> Result<T, Fault>
where
    R: LeaseRpc,
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<T, Fault>>,
{
    let token = rpc.acquire_cli(actor).await?;
    let operation_result = operation(token.clone()).await;
    let release_result = rpc.release_lease(&token).await;

    match (operation_result, release_result) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(release)) => Err(release.with_context("operation", "completed")),
        (Err(operation), Ok(())) => Err(operation),
        (Err(operation), Err(release)) => Err(operation.with_cause(release)),
    }
}

/// 为写类 RPC 构造带服务端令牌的请求。
pub(crate) fn with_lease_metadata<T>(message: T, token: &str) -> Result<Request<T>, Fault> {
    let mut value = MetadataValue::try_from(token)
        .map_err(|_| daemon_fault("daemon 返回的写权令牌不是合法的 gRPC 元数据"))?;
    value.set_sensitive(true);
    let mut request = Request::new(message);
    request.metadata_mut().insert(LEASE_HEADER, value);
    Ok(request)
}

/// 将 daemon 的结构化错误元数据保留到 CLI 的 [`Fault`]。
pub(crate) fn status_fault(status: Status) -> Fault {
    let reason = metadata_text(&status, REASON_HEADER);
    let action = metadata_text(&status, ACTION_HEADER);
    let mut message = status.to_string();
    if reason.is_some() || action.is_some() {
        let mut fields = Vec::new();
        if let Some(reason) = reason.as_deref() {
            fields.push(format!("{REASON_HEADER}={reason}"));
        }
        if let Some(action) = action.as_deref() {
            fields.push(format!("{ACTION_HEADER}={action}"));
        }
        message.push_str(&format!("（{}）", fields.join("，")));
    }

    let mut fault = daemon_fault(message);
    if let Some(reason) = reason {
        fault = fault.with_context(REASON_HEADER, reason);
    }
    if let Some(action) = action {
        fault = fault
            .with_context(ACTION_HEADER, action.clone())
            .with_hint(action);
    }
    fault
}

fn metadata_text(status: &Status, key: &'static str) -> Option<String> {
    status
        .metadata()
        .get(key)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn actor_name(name: &str) -> &str {
    let trimmed = name.trim();
    if trimmed.is_empty() { "cli" } else { trimmed }
}

fn daemon_fault(message: impl ToString) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Session, 4),
        Severity::Error,
        message.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tonic::Code;
    use tonic::metadata::{MetadataMap, MetadataValue};

    use super::*;

    #[derive(Default)]
    struct FakeLease {
        calls: Arc<Mutex<Vec<String>>>,
        acquire_error: bool,
    }

    impl LeaseRpc for FakeLease {
        fn acquire_cli(
            &mut self,
            name: &str,
        ) -> impl Future<Output = Result<String, Fault>> + Send {
            let calls = Arc::clone(&self.calls);
            let name = name.to_owned();
            let acquire_error = self.acquire_error;
            async move {
                calls.lock().unwrap().push(format!("acquire:{name}"));
                if acquire_error {
                    Err(daemon_fault("写权已被占用"))
                } else {
                    Ok("lease-token".to_owned())
                }
            }
        }

        fn release_lease(&mut self, token: &str) -> impl Future<Output = Result<(), Fault>> + Send {
            let calls = Arc::clone(&self.calls);
            let token = token.to_owned();
            async move {
                calls.lock().unwrap().push(format!("release:{token}"));
                Ok(())
            }
        }
    }

    #[tokio::test]
    async fn releases_the_lease_after_success() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut lease = FakeLease {
            calls: Arc::clone(&calls),
            acquire_error: false,
        };

        let value = with_cli_lease(&mut lease, "writer", |token| async move {
            assert_eq!(token, "lease-token");
            Ok::<_, Fault>(42)
        })
        .await
        .expect("成功操作");

        assert_eq!(value, 42);
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "acquire:writer".to_owned(),
                "release:lease-token".to_owned()
            ]
        );
    }

    #[tokio::test]
    async fn releases_the_lease_and_keeps_the_operation_error_after_failure() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut lease = FakeLease {
            calls: Arc::clone(&calls),
            acquire_error: false,
        };

        let fault = with_cli_lease(&mut lease, "writer", |_| async {
            Err::<(), _>(daemon_fault("写入失败"))
        })
        .await
        .expect_err("操作失败应原样返回");

        assert_eq!(fault.message(), "写入失败");
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "acquire:writer".to_owned(),
                "release:lease-token".to_owned()
            ]
        );
    }

    #[tokio::test]
    async fn acquisition_failure_never_calls_release() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut lease = FakeLease {
            calls: Arc::clone(&calls),
            acquire_error: true,
        };

        let fault = with_cli_lease(&mut lease, "writer", |_| async { Ok::<_, Fault>(()) })
            .await
            .expect_err("申请失败");

        assert!(fault.message().contains("占用"));
        assert_eq!(*calls.lock().unwrap(), vec!["acquire:writer".to_owned()]);
    }

    #[test]
    fn lease_request_carries_the_token_in_metadata() {
        let request = with_lease_metadata(Empty {}, "server-token").expect("合法令牌");
        assert_eq!(
            request
                .metadata()
                .get(LEASE_HEADER)
                .and_then(|value| value.to_str().ok()),
            Some("server-token")
        );
    }

    #[test]
    fn daemon_error_metadata_becomes_reason_and_action() {
        let mut metadata = MetadataMap::new();
        metadata.insert(REASON_HEADER, MetadataValue::from_static("lease_held"));
        metadata.insert(
            ACTION_HEADER,
            MetadataValue::from_static("wait_or_take_over"),
        );
        let status = Status::with_metadata(Code::FailedPrecondition, "写权忙", metadata);

        let fault = status_fault(status);

        assert!(fault.message().contains("x-openape-reason=lease_held"));
        assert!(
            fault
                .message()
                .contains("x-openape-action=wait_or_take_over")
        );
        assert_eq!(fault.hint(), Some("wait_or_take_over"));
    }
}
