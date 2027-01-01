//! 独立测试进程，避免同一进程中的其他用例占用全局订阅名额。
#![allow(clippy::expect_used)]

#[path = "support/test_server.rs"]
mod test_server;
use test_server::TestServer;

use clap::Parser;
use openape_daemon::{boot, server::build_router};
use openape_diag::Metrics;
use openape_proto::{VersionedSubscribeRequest, adapter_client::AdapterClient};
use std::{sync::Arc, time::Duration};
use tonic::Code;

#[tokio::test]
async fn cancellation_returns_exactly_one_grpc_subscription_slot() {
    let dir = std::env::temp_dir().join(format!("openape-budget-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("目录");
    let args = boot::Args::parse_from([
        "openaped",
        "--demo",
        "--state-dir",
        dir.to_str().expect("目录"),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("演示采集");
    let app = build_router(state, &dir.join("empty"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("监听");
    let url = format!("http://{}", listener.local_addr().expect("地址"));
    let server = TestServer::start(listener, app);
    let mut client = AdapterClient::connect(url).await.expect("连接");
    let request = || VersionedSubscribeRequest {
        versions: vec![1],
        capabilities: vec!["signal_values".into()],
        ..Default::default()
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut streams = Vec::new();
        for _ in 0..16 {
            streams.push(
                client
                    .subscribe_versioned(request())
                    .await
                    .expect("预算内订阅")
                    .into_inner(),
            );
        }
        for _ in 0..2 {
            let error = client
                .subscribe_versioned(request())
                .await
                .expect_err("第17条");
            assert_eq!(error.code(), Code::ResourceExhausted);
            drop(streams.pop().expect("取消一条"));
            loop {
                match client.subscribe_versioned(request()).await {
                    Ok(response) => {
                        streams.push(response.into_inner());
                        break;
                    }
                    Err(e) if e.code() == Code::ResourceExhausted => {
                        tokio::time::sleep(Duration::from_millis(10)).await
                    }
                    Err(e) => panic!("重订阅失败 {e}"),
                }
            }
        }
        assert_eq!(
            client
                .subscribe_versioned(request())
                .await
                .expect_err("无重复归还")
                .code(),
            Code::ResourceExhausted
        );
    })
    .await
    .expect("取消应及时释放预算");
    drop(client);
    server.stop().await;
    std::fs::remove_dir_all(dir).expect("清理");
}
