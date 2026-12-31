//! 独占租约生命周期的真实 daemon 联测。
//!
//! 使用演示 daemon 提供的真实 Interactions 与 WriteLease 服务，核对普通申请、
//! 确认、失败释放、拒绝接管和人工接管后的旧令牌隔离。
#![allow(clippy::expect_used)]

use openape_daemon::boot::{self, Args};
use openape_desktop_source::assist_lease;
use openape_diag::Metrics;
use openape_proto::{self as p, interaction_client::InteractionClient};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};
use tonic::{Code, Request, Status};

static DIR_SERIAL: AtomicU64 = AtomicU64::new(0);

struct DemoHarness {
    port: u16,
    dir: PathBuf,
    server: Option<JoinHandle<()>>,
}

impl DemoHarness {
    async fn start(name: &str) -> Self {
        let serial = DIR_SERIAL.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "openape-assisted-lease-{}-{name}-{serial}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建临时状态目录");
        let args = demo_args(&dir);
        let prepared = boot::prepare(&args, Arc::new(Metrics::new()))
            .await
            .expect("启动真实演示 daemon");
        let port = prepared.address.port();
        let server = tokio::spawn(async move {
            axum::serve(prepared.listener, prepared.app)
                .await
                .expect("演示 daemon 应正常服务");
        });
        Self {
            port,
            dir,
            server: Some(server),
        }
    }

    async fn stop(mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for DemoHarness {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
    }
}

fn demo_args(dir: &Path) -> Args {
    Args {
        backend: None,
        config: None,
        listen: "127.0.0.1:0".to_owned(),
        demo: true,
        dbc: None,
        channel: None,
        replay: None,
        xcp_udp: None,
        xcp_udp_headered: false,
        dto_header: None,
        socketcand: None,
        socketcand_channel: None,
        tx_id: None,
        rx_id: None,
        static_dir: dir.join("static"),
        daq_event: None,
        address_extension: None,
        daq_timestamp: false,
        samples: Vec::new(),
        script: None,
        script_report: None,
        script_worker: None,
        script_tick_us: 1_000,
        script_stateful: false,
        script_lease: None,
        script_actor: "script:openaped".to_owned(),
        elf: None,
        a2l: None,
        state_dir: Some(dir.to_owned()),
        quirk_file: None,
        print_config: false,
    }
}

fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

fn actor(kind: &str, name: &str) -> p::ActorRequest {
    p::ActorRequest {
        kind: kind.to_owned(),
        name: name.to_owned(),
    }
}

fn interaction_request(token: &str) -> Request<p::Empty> {
    let mut request = Request::new(p::Empty {});
    request.metadata_mut().insert(
        "x-openape-interaction",
        token.parse().expect("交互令牌应可作元数据"),
    );
    request
}

fn write_request(token: &str) -> Request<p::Empty> {
    let mut request = Request::new(p::Empty {});
    request.metadata_mut().insert(
        "x-openape-lease",
        token.parse().expect("写权令牌应可作元数据"),
    );
    request
}

async fn current_holder(port: u16, write: bool) -> p::LeaseHolder {
    if write {
        p::write_lease_client::WriteLeaseClient::connect(url(port))
            .await
            .expect("连接写权服务")
            .get_holder(Request::new(p::Empty {}))
            .await
            .expect("查询写权持有者")
            .into_inner()
    } else {
        InteractionClient::connect(url(port))
            .await
            .expect("连接交互服务")
            .get_holder(Request::new(p::Empty {}))
            .await
            .expect("查询交互租约持有者")
            .into_inner()
    }
}

async fn try_acquire(
    port: u16,
    write: bool,
    kind: &str,
    name: &str,
) -> Result<p::LeaseGrant, Status> {
    let request = Request::new(actor(kind, name));
    if write {
        p::write_lease_client::WriteLeaseClient::connect(url(port))
            .await
            .expect("连接写权服务")
            .acquire(request)
            .await
            .map(|response| response.into_inner())
    } else {
        InteractionClient::connect(url(port))
            .await
            .expect("连接交互服务")
            .acquire(request)
            .await
            .map(|response| response.into_inner())
    }
}

async fn try_take_over(
    port: u16,
    write: bool,
    kind: &str,
    name: &str,
) -> Result<p::LeaseGrant, Status> {
    let request = Request::new(actor(kind, name));
    if write {
        p::write_lease_client::WriteLeaseClient::connect(url(port))
            .await
            .expect("连接写权服务")
            .take_over(request)
            .await
            .map(|response| response.into_inner())
    } else {
        InteractionClient::connect(url(port))
            .await
            .expect("连接交互服务")
            .take_over(request)
            .await
            .map(|response| response.into_inner())
    }
}

async fn release(port: u16, write: bool, token: &str) {
    if write {
        p::write_lease_client::WriteLeaseClient::connect(url(port))
            .await
            .expect("连接写权服务")
            .release(write_request(token))
            .await
            .expect("释放写权");
    } else {
        InteractionClient::connect(url(port))
            .await
            .expect("连接交互服务")
            .release(interaction_request(token))
            .await
            .expect("释放交互租约");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approved_one_shot_leases_are_exclusive_confirmed_and_released() {
    for write in [false, true] {
        let name = if write {
            "write-success"
        } else {
            "interaction-success"
        };
        let harness = DemoHarness::start(name).await;
        let port = harness.port;

        let receipt = assist_lease::run(port, write, move || async move {
            let holder = current_holder(port, write).await;
            assert!(holder.actor.starts_with("ai:mcp@"));
            assert!(holder.remaining_ms > 0);

            let error = try_acquire(port, write, "human", "competitor")
                .await
                .expect_err("持租约期间普通申请必须被拒绝");
            assert!(
                matches!(error.code(), Code::AlreadyExists | Code::PermissionDenied),
                "拒绝原因应为租约占用：{error:?}"
            );
            Ok::<(), String>(())
        })
        .await
        .expect("批准后应确认并释放租约");
        assert!(if write {
            receipt.contains("写租约")
        } else {
            receipt.contains("交互租约")
        });
        assert!(!receipt.contains("token") && !receipt.contains("令牌"));
        assert!(
            current_holder(port, write).await.actor.is_empty(),
            "成功后不得遗留租约"
        );

        let grant = try_acquire(port, write, "human", "reviewer")
            .await
            .expect("释放后其他客户端应可普通申请");
        assert!(
            grant
                .holder
                .as_ref()
                .is_some_and(|holder| holder.actor.starts_with("human:reviewer@"))
        );
        release(port, write, &grant.token).await;
        harness.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn occupied_lease_is_never_taken_over_and_guard_is_not_run() {
    for write in [false, true] {
        let name = if write {
            "write-occupied"
        } else {
            "interaction-occupied"
        };
        let harness = DemoHarness::start(name).await;
        let port = harness.port;
        let existing = try_acquire(port, write, "human", "owner")
            .await
            .expect("预置人工租约");
        let expected_actor = existing.holder.as_ref().expect("申请人").actor.clone();
        let called = AtomicBool::new(false);

        let result = assist_lease::run(port, write, || {
            called.store(true, Ordering::SeqCst);
            async { Ok::<(), String>(()) }
        })
        .await;
        assert!(
            matches!(result, Err(ref error) if error.starts_with("MCP_DENIED")),
            "已有租约时必须普通拒绝：{result:?}"
        );
        assert!(!called.load(Ordering::SeqCst), "占用时不得执行 guard");
        assert_eq!(
            current_holder(port, write).await.actor,
            expected_actor,
            "普通申请不得接管现有租约"
        );

        release(port, write, &existing.token).await;
        harness.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_guard_still_releases_both_lease_kinds() {
    for write in [false, true] {
        let name = if write {
            "write-guard-error"
        } else {
            "interaction-guard-error"
        };
        let harness = DemoHarness::start(name).await;
        let result = assist_lease::run(harness.port, write, || async {
            Err::<(), String>("MCP_STOP: 人工拒绝".to_owned())
        })
        .await;
        assert_eq!(result, Err("MCP_STOP: 人工拒绝".to_owned()));
        assert!(
            current_holder(harness.port, write).await.actor.is_empty(),
            "guard 失败后必须归还租约"
        );
        harness.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn human_takeover_during_guard_returns_unknown_and_preserves_new_holder() {
    for write in [false, true] {
        let name = if write {
            "write-takeover"
        } else {
            "interaction-takeover"
        };
        let harness = DemoHarness::start(name).await;
        let port = harness.port;
        let (entered, entered_rx) = oneshot::channel();
        let (finish, finish_rx) = oneshot::channel();
        let running = tokio::spawn(async move {
            assist_lease::run(port, write, move || async move {
                entered.send(()).expect("通知已持有租约");
                finish_rx.await.expect("等待人工接管");
                Ok::<(), String>(())
            })
            .await
        });
        timeout(Duration::from_secs(5), entered_rx)
            .await
            .expect("五秒内应进入 guard")
            .expect("guard 信号未被取消");

        let takeover = try_take_over(port, write, "human", "reviewer")
            .await
            .expect("人工应能显式接管");
        let human_actor = takeover.holder.as_ref().expect("接管持有者").actor.clone();
        finish.send(()).expect("放行 guard");

        let result = timeout(Duration::from_secs(5), running)
            .await
            .expect("接管后应限时结束")
            .expect("联合任务应正常返回");
        assert!(
            matches!(result, Err(ref error) if error.starts_with("MCP_UNKNOWN")),
            "接管后旧租约结果必须未知：{result:?}"
        );
        assert_eq!(
            current_holder(port, write).await.actor,
            human_actor,
            "旧租约释放在接管后不得清掉新持有者"
        );

        release(port, write, &takeover.token).await;
        harness.stop().await;
    }
}

#[tokio::test]
async fn invalid_port_is_rejected_before_guard_or_daemon_contact() {
    let called = AtomicBool::new(false);
    let result = assist_lease::run(0, false, || {
        called.store(true, Ordering::SeqCst);
        async { Ok::<(), String>(()) }
    })
    .await;
    assert!(
        matches!(result, Err(ref error) if error.starts_with("MCP_ARGUMENT")),
        "{result:?}"
    );
    assert!(!called.load(Ordering::SeqCst));
}
