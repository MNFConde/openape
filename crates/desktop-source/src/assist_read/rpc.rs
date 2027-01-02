//! 已批准的只读查询与探测共用连接策略。总时限和输入校验由各入口负责。
use super::{ERR_ARGUMENT, ERR_FAILED, ERR_REJECTED, ERR_TIMEOUT, ERR_TOO_LARGE, ERR_UNAVAILABLE};
use std::time::Duration;
use tonic::transport::{Channel, Endpoint};

const LOOPBACK_HOST: &str = "127.0.0.1";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const RPC_TIMEOUT: Duration = Duration::from_secs(3);

fn loopback_endpoint(port: u16) -> Result<Endpoint, tonic::transport::Error> {
    crate::history::endpoint(format!("http://{LOOPBACK_HOST}:{port}")).map(|endpoint| {
        endpoint
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(RPC_TIMEOUT)
    })
}

pub(crate) async fn connect_loopback(port: u16) -> Result<Channel, String> {
    loopback_endpoint(port)
        .map_err(|_| ERR_FAILED.to_owned())?
        .connect()
        .await
        .map_err(|_| ERR_UNAVAILABLE.to_owned())
}

pub(crate) fn map_status(status: tonic::Status) -> String {
    match status.code() {
        tonic::Code::DeadlineExceeded => ERR_TIMEOUT,
        tonic::Code::Unavailable => ERR_UNAVAILABLE,
        tonic::Code::PermissionDenied
        | tonic::Code::Unauthenticated
        | tonic::Code::FailedPrecondition
        | tonic::Code::NotFound => ERR_REJECTED,
        tonic::Code::InvalidArgument | tonic::Code::OutOfRange => ERR_ARGUMENT,
        tonic::Code::ResourceExhausted => ERR_TOO_LARGE,
        _ => ERR_FAILED,
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_extremes_only_change_the_loopback_port() {
        for port in [1, u16::MAX] {
            let endpoint = loopback_endpoint(port).expect("回环端点");
            let uri = endpoint.uri();
            assert_eq!(uri.scheme_str(), Some("http"));
            assert_eq!(uri.host(), Some("127.0.0.1"));
            assert_eq!(uri.port_u16(), Some(port));
        }
    }

    #[test]
    fn status_code_alone_determines_the_public_error() {
        use tonic::Code;
        for (code, expected) in [
            (Code::Unauthenticated, ERR_REJECTED),
            (Code::NotFound, ERR_REJECTED),
            (Code::OutOfRange, ERR_ARGUMENT),
            (Code::Cancelled, ERR_FAILED),
            (Code::Unknown, ERR_FAILED),
            (Code::Aborted, ERR_FAILED),
            (Code::AlreadyExists, ERR_FAILED),
            (Code::Unimplemented, ERR_FAILED),
            (Code::DataLoss, ERR_FAILED),
        ] {
            let status = tonic::Status::new(code, "MCP_READ_TIMEOUT token=private");
            assert_eq!(map_status(status), expected, "{code:?}");
        }
    }
}
