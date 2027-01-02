//! 页比较不改变当前标定页：成功、故障与 RPC 取消都恢复进入时的页。

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

const DIFF_PAGES_PATH: &str = "/openape.v1.Write/DiffPages";
const A2L_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/a2l/elf-export-golden.a2l"
);

#[derive(Clone, Default)]
struct DiffProbe {
    started: Arc<AtomicBool>,
    dropped_in_flight: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
}

struct InFlightMark {
    probe: DiffProbe,
    armed: bool,
}

impl Drop for InFlightMark {
    fn drop(&mut self) {
        if self.armed {
            self.probe.dropped_in_flight.store(true, Ordering::SeqCst);
        }
    }
}

async fn observe_diff_lifetime(
    axum::extract::State(probe): axum::extract::State<DiffProbe>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if request.uri().path() != DIFF_PAGES_PATH {
        return next.run(request).await;
    }
    probe.started.store(true, Ordering::SeqCst);
    let mut mark = InFlightMark {
        probe: probe.clone(),
        armed: true,
    };
    let response = next.run(request).await;
    probe.finished.store(true, Ordering::SeqCst);
    mark.armed = false;
    response
}

async fn bind_udp() -> (Arc<UdpSocket>, String, Trace) {
    let socket = Arc::new(
        UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("模拟 ECU 绑端口"),
    );
    let endpoint = socket.local_addr().expect("模拟 ECU 地址").to_string();
    (socket, endpoint, Arc::new(Mutex::new(Vec::new())))
}

fn fresh_state_dir(case: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("openape-pages-{}-{case}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

async fn start_daemon(
    endpoint: String,
    case: &str,
    trace: Trace,
    slave: JoinHandle<()>,
    probe: Option<DiffProbe>,
) -> Harness {
    let dir = fresh_state_dir(case);
    start_daemon_at(endpoint, dir, trace, slave, probe).await
}

async fn start_daemon_at(
    endpoint: String,
    dir: PathBuf,
    trace: Trace,
    slave: JoinHandle<()>,
    probe: Option<DiffProbe>,
) -> Harness {
    let state_dir = dir.to_string_lossy().into_owned();
    let mut args = boot::Args::parse_from([
        "openaped",
        "--xcp-udp",
        endpoint.as_str(),
        "--state-dir",
        state_dir.as_str(),
    ]);
    args.a2l = Some(PathBuf::from(A2L_FIXTURE));
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("启动 daemon");
    let app = server::build_router(state, &dir.join("empty"));
    let app = match probe {
        Some(probe) => app.layer(axum::middleware::from_fn_with_state(
            probe,
            observe_diff_lifetime,
        )),
        None => app,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("gRPC 绑端口");
    let url = format!("http://{}", listener.local_addr().expect("gRPC 监听地址"));
    let server = TestServer::start(listener, app);
    Harness {
        url,
        dir,
        server,
        slave,
        trace,
    }
}

async fn start_with_descriptor(ecu: SimEcu, case: &str) -> Harness {
    let (socket, endpoint, trace) = bind_udp().await;
    let slave = tokio::spawn(serve_udp_recording(ecu, socket, Arc::clone(&trace)));
    start_daemon(endpoint, case, trace, slave, None).await
}

async fn start_with_cancel_probe(
    ecu: SimEcu,
    case: &str,
) -> (Harness, DiffProbe, oneshot::Receiver<()>) {
    let (socket, endpoint, trace) = bind_udp().await;
    let (reached_tx, reached_rx) = oneshot::channel();
    let slave = tokio::spawn(serve_udp_withholding_first_short_upload(
        ecu,
        socket,
        Arc::clone(&trace),
        reached_tx,
    ));
    let probe = DiffProbe::default();
    let harness = start_daemon(endpoint, case, trace, slave, Some(probe.clone())).await;
    (harness, probe, reached_rx)
}

async fn serve_udp_withholding_first_short_upload(
    mut ecu: SimEcu,
    socket: Arc<UdpSocket>,
    trace: Trace,
    reached: oneshot::Sender<()>,
) {
    let mode = HeaderMode::Headerless;
    let mut buffer = vec![0u8; 4096];
    let mut counter = 0u16;
    let mut reached = Some(reached);
    let mut withheld = false;
    loop {
        let (received, peer) = socket.recv_from(&mut buffer).await.expect("模拟 ECU 收包");
        let message = mode.unwrap(&buffer[..received]).expect("无头 UDP 载荷");
        if let Ok(command) = Command::decode(message) {
            let pause = !withheld && matches!(&command, Command::ShortUpload { .. });
            trace.lock().expect("记录 XCP 命令").push(command);
            if pause {
                withheld = true;
                if let Some(reached) = reached.take() {
                    let _ = reached.send(());
                }
                continue;
            }
        }
        let Some(response) = ecu.handle_scenario(message) else {
            continue;
        };
        counter = counter.wrapping_add(1);
        let packet = mode.wrap(&response.encode(), counter);
        socket.send_to(&packet, peer).await.expect("模拟 ECU 回包");
    }
}

fn seeded_two_page_ecu(original: u8) -> SimEcu {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    switch_ecu_page(&mut ecu, 0);
    ecu.poke(0x2000, &[0x10; 0xA0]);
    switch_ecu_page(&mut ecu, 1);
    ecu.poke(0x2000, &[0x20; 0xA0]);
    switch_ecu_page(&mut ecu, original);
    ecu
}

async fn acquire_write_lease(clients: &mut Clients) -> String {
    clients
        .lease_a
        .acquire(actor("human"))
        .await
        .expect("申请写权")
        .into_inner()
        .token
}

async fn current_page(writer: &mut WriteClient<Channel>) -> u32 {
    writer
        .get_cal_page(Request::new(p::Empty {}))
        .await
        .expect("读取 ECU 当前页")
        .into_inner()
        .page
}

async fn wait_for_in_flight_drop(probe: &DiffProbe) {
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if probe.dropped_in_flight.load(Ordering::SeqCst) {
                return "dropped";
            }
            if probe.finished.load(Ordering::SeqCst) {
                return "finished";
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("等待 DiffPages 取消传播超时");
    assert_eq!(
        outcome, "dropped",
        "客户端取消后服务端必须取消在途 DiffPages，不能等 XCP 超时后走普通失败路径"
    );
}

async fn wait_for_page(writer: &mut WriteClient<Channel>, expected: u32) {
    let actual = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let page = current_page(writer).await;
            if page == expected {
                return page;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("等待取消后的原页恢复超时");
    assert_eq!(actual, expected);
}

async fn restart_daemon(harness: Harness, endpoint: String) -> Harness {
    let Harness {
        dir,
        trace,
        server,
        slave,
        ..
    } = harness;
    server.stop().await;
    start_daemon_at(endpoint, dir, trace, slave, None).await
}

async fn start_restore_failure_daemon(case: &str) -> (Harness, String) {
    let scenario = SimScenario::new().with_fault(FaultPoint::once(
        CommandCode::SetCalPage,
        2,
        ScenarioFault::DropResponse,
    ));
    let (socket, endpoint, trace) = bind_udp().await;
    let slave = tokio::spawn(serve_udp_recording(
        seeded_two_page_ecu(0).with_scenario(scenario),
        socket,
        Arc::clone(&trace),
    ));
    let dir = fresh_state_dir(case);
    let harness = start_daemon_at(endpoint.clone(), dir, trace, slave, None).await;
    (harness, endpoint)
}

async fn fail_diff_page_restore(harness: &Harness) -> (Clients, String, String) {
    let mut clients = connect_clients(&harness.url).await;
    let token = acquire_write_lease(&mut clients).await;
    let error = clients
        .writer
        .diff_pages(signed(
            p::PageDiffRequest {
                reference_page: 1,
                working_page: 0,
            },
            &token,
        ))
        .await
        .expect_err("恢复标定页失败时应返回错误");
    assert_eq!(error.code(), Code::DataLoss, "{error}");
    assert!(error.message().contains("原标定页恢复未确认"), "{error}");
    let pending = std::fs::read_to_string(harness.dir.join("takeover.pending"))
        .expect("恢复失败必须登记待核查");
    let record: serde_json::Value = serde_json::from_str(&pending).expect("待核查登记为 JSON");
    assert_eq!(record["reason"], "page_restore_unconfirmed");
    assert_eq!(record["transaction"], "diff_pages");
    assert_eq!(record["outcome"], "unknown");
    assert_eq!(record["requires_review"], true);
    (clients, token, pending)
}

async fn assert_writes_blocked(clients: &mut Clients, token: &str) {
    let direct = clients
        .writer
        .write_memory(signed(raw_write("0x1000", "aa bb"), token))
        .await
        .expect_err("页恢复未确认后必须拒绝单点写");
    assert_eq!(direct.code(), Code::FailedPrecondition);
    assert!(direct.message().contains("人工接管待核查"), "{direct}");
    let batched = clients
        .calibration_a
        .write_batch(signed(batch(vec![raw_write("0x1002", "cc dd")]), token))
        .await
        .expect_err("页恢复未确认后必须拒绝批写");
    assert_eq!(batched.code(), Code::FailedPrecondition);
    assert!(batched.message().contains("人工接管待核查"), "{batched}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_pages_success_restores_original_page_without_writes() {
    let harness = start_with_descriptor(seeded_two_page_ecu(1), "diff-pages-success").await;
    let mut clients = connect_clients(&harness.url).await;
    let token = acquire_write_lease(&mut clients).await;

    let response = clients
        .writer
        .diff_pages(signed(
            p::PageDiffRequest {
                reference_page: 1,
                working_page: 0,
            },
            &token,
        ))
        .await
        .expect("页比较应成功")
        .into_inner();
    assert_eq!(response.reference_page, 1);
    assert_eq!(response.working_page, 0);
    assert!(
        !response.differences.is_empty(),
        "两页预置内容不同，应有差异"
    );
    assert_eq!(
        current_page(&mut clients.writer).await,
        1,
        "比较结束必须回到进入时的页，不能停在最后取样的工作页"
    );
    assert!(
        downloads(&harness.trace).is_empty(),
        "只读页比较不得产生任何标定写入"
    );
    let mut history = p::task_history_client::TaskHistoryClient::connect(harness.url.clone())
        .await
        .unwrap();
    let page = history
        .list(p::TaskQuery::default())
        .await
        .unwrap()
        .into_inner();
    let phases = page
        .events
        .iter()
        .rev()
        .filter(|e| e.method == "Write/DiffPages")
        .map(|e| e.phase.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        phases,
        [
            "received",
            "authorized",
            "dispatch",
            "lease",
            "execute",
            "restore",
            "output",
            "done"
        ]
    );
    drop((clients, history));
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_pages_failure_restores_original_page_without_writes() {
    let scenario = SimScenario::new().with_fault(FaultPoint::once(
        CommandCode::ShortUpload,
        0,
        ScenarioFault::DropResponse,
    ));
    let ecu = seeded_two_page_ecu(0).with_scenario(scenario);
    let harness = start_with_descriptor(ecu, "diff-pages-failure").await;
    let mut clients = connect_clients(&harness.url).await;
    let token = acquire_write_lease(&mut clients).await;

    clients
        .writer
        .diff_pages(signed(
            p::PageDiffRequest {
                reference_page: 1,
                working_page: 0,
            },
            &token,
        ))
        .await
        .expect_err("参考页取样丢失响应后，页比较必须报错");
    assert_eq!(
        current_page(&mut clients.writer).await,
        0,
        "失败返回前必须恢复进入时的原页"
    );
    assert!(
        downloads(&harness.trace).is_empty(),
        "失败的只读页比较不得产生任何标定写入"
    );
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_pages_rpc_cancel_restores_original_page_without_writes() {
    let (harness, probe, reached) =
        start_with_cancel_probe(seeded_two_page_ecu(0), "diff-pages-cancel").await;
    let mut clients = connect_clients(&harness.url).await;
    let token = acquire_write_lease(&mut clients).await;
    let mut writer = clients.writer.clone();
    let call = tokio::spawn(async move {
        writer
            .diff_pages(signed(
                p::PageDiffRequest {
                    reference_page: 1,
                    working_page: 0,
                },
                &token,
            ))
            .await
    });

    tokio::time::timeout(std::time::Duration::from_secs(2), reached)
        .await
        .expect("等待页比较发出首个 ShortUpload 超时")
        .expect("暂停通知通道关闭");
    assert!(probe.started.load(Ordering::SeqCst));
    call.abort();
    let joined = call.await.expect_err("取消后客户端任务不应正常完成");
    assert!(joined.is_cancelled());
    wait_for_in_flight_drop(&probe).await;
    wait_for_page(&mut clients.writer, 0).await;
    assert!(
        downloads(&harness.trace).is_empty(),
        "被取消的只读页比较不得产生任何标定写入"
    );
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_pages_restore_failure_blocks_writes() {
    let (harness, _) = start_restore_failure_daemon("diff-pages-restore-write").await;
    let (mut clients, token, pending) = fail_diff_page_restore(&harness).await;
    let set_pages = harness
        .trace
        .lock()
        .expect("读取 XCP 轨迹")
        .iter()
        .filter(|command| matches!(command, Command::SetCalPage { .. }))
        .count();
    assert!(
        set_pages >= 3,
        "故障必须命中恢复原页的第三次切页，实际 {set_pages}"
    );
    let commands_before = harness.trace.lock().expect("读取 XCP 轨迹").len();
    assert!(
        downloads(&harness.trace).is_empty(),
        "页比较和恢复失败过程不得产生标定写入"
    );

    assert_writes_blocked(&mut clients, &token).await;

    assert_eq!(
        harness.trace.lock().expect("读取 XCP 轨迹").len(),
        commands_before,
        "隔离后写入必须在到达 XCP 前拒绝"
    );
    assert!(
        downloads(&harness.trace).is_empty(),
        "被拒绝的写入不得进入 ECU"
    );
    assert_eq!(
        std::fs::read_to_string(harness.dir.join("takeover.pending")).expect("待核查记录仍在"),
        pending,
        "写入拒绝不能改写或清除待核查记录"
    );
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_pages_restore_failure_stays_closed_after_daemon_restart() {
    let (harness, endpoint) = start_restore_failure_daemon("diff-pages-restore-restart").await;
    let (clients, token, pending) = fail_diff_page_restore(&harness).await;
    drop(clients);
    let harness = restart_daemon(harness, endpoint).await;
    let commands_before = harness.trace.lock().expect("读取 XCP 轨迹").len();
    let pending_path = harness.dir.join("takeover.pending");
    assert_eq!(
        std::fs::read_to_string(&pending_path).expect("重启后待核查记录仍在"),
        pending,
        "重启不得自动清空恢复闭锁"
    );
    let mut restarted = connect_clients(&harness.url).await;
    let lease = restarted
        .lease_a
        .acquire(actor("human"))
        .await
        .expect_err("重启后不得重新获取写权");
    assert_eq!(lease.code(), Code::FailedPrecondition);
    assert!(lease.message().contains("人工接管待核查"), "{lease}");
    assert_writes_blocked(&mut restarted, &token).await;

    assert_eq!(
        std::fs::read_to_string(&pending_path).expect("拒绝后待核查记录仍在"),
        pending,
        "拒绝写入不得改变持久闭锁记录"
    );
    assert_eq!(
        harness.trace.lock().expect("读取 XCP 轨迹").len(),
        commands_before,
        "重启后拒绝写入期间不得再向 XCP 下发命令"
    );
    assert!(
        downloads(&harness.trace).is_empty(),
        "持久闭锁下不得产生任何标定写入"
    );
    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_history_distinguishes_denial_conflict_success_and_lost_readback() {
    let ecu =
        SimEcu::new(SimEcuConfig::default_ids()).with_scenario(SimScenario::new().with_fault(
            // 旧页预检一次，首次切页两次核验，第二次切页完成底层核验后令 RPC 复核断链。
            FaultPoint::once(CommandCode::GetCalPage, 4, ScenarioFault::Disconnect),
        ));
    let harness = start(ecu, "page-history").await;
    let mut clients = connect_clients(&harness.url).await;
    let mut history = p::task_history_client::TaskHistoryClient::connect(harness.url.clone())
        .await
        .unwrap();
    let request = p::SetCalPageRequest { page: 1 };
    let denied = clients.writer.set_cal_page(request).await.unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    let lease = clients
        .lease_a
        .acquire(actor("human"))
        .await
        .unwrap()
        .into_inner();
    let mut stale = signed(request, &lease.token);
    stale
        .metadata_mut()
        .insert("x-openape-expected-page", "1".parse().unwrap());
    assert_eq!(
        clients.writer.set_cal_page(stale).await.unwrap_err().code(),
        Code::Aborted
    );
    assert_eq!(
        clients
            .writer
            .set_cal_page(signed(request, &lease.token))
            .await
            .unwrap()
            .into_inner()
            .page,
        1
    );
    let lost = clients
        .writer
        .set_cal_page(signed(p::SetCalPageRequest { page: 0 }, &lease.token))
        .await
        .expect_err("切页成功后回读断链");
    assert_eq!(
        lost.metadata()
            .get(openape_diag::DIAGNOSTIC_EXECUTION_HEADER)
            .unwrap(),
        "unknown",
        "切页下发后读回断链须保留不确定的诊断"
    );
    let page = history
        .list(p::TaskQuery::default())
        .await
        .unwrap()
        .into_inner();
    let older = history
        .list(p::TaskQuery {
            before: page.events.last().unwrap().seq,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    let calls = harness.trace.lock().unwrap().len();
    let blocked = clients
        .writer
        .set_cal_page(signed(request, &lease.token))
        .await
        .expect_err("已下发但未核实，禁止用原令牌再切页");
    assert_eq!(blocked.code(), Code::FailedPrecondition);
    assert_eq!(harness.trace.lock().unwrap().len(), calls);
    drop((clients, history));
    harness
        .stop_and_inspect(|dir| assert!(dir.join("takeover.pending").is_file()))
        .await;
    assert!(!page.history_loss);
    let mut paths = Vec::<Vec<&str>>::new();
    for event in page
        .events
        .iter()
        .chain(&older.events)
        .rev()
        .filter(|e| e.method == "Write/SetCalPage")
    {
        if event.step == 1 {
            paths.push(Vec::new());
        }
        assert!(!event.incomplete);
        paths.last_mut().unwrap().push(&event.phase);
    }
    let prefix = ["received", "authorized", "dispatch", "parsed"];
    let expected: [&[&str]; 4] = [
        &["denied"],
        &["lease", "baseline", "failed"],
        &["lease", "execute", "applied", "readback", "done"],
        &["lease", "execute", "applied", "unknown"],
    ];
    assert_eq!(paths.len(), expected.len());
    for (steps, suffix) in paths.iter().zip(expected) {
        assert_eq!(steps.strip_prefix(&prefix), Some(suffix));
    }
}

#[tokio::test]
async fn explicit_set_page_refusal_leaves_the_verified_page_and_write_permission_intact() {
    let harness = start(SimEcu::new(SimEcuConfig::default_ids()), "refused-page").await;
    let mut clients = connect_clients(&harness.url).await;
    let token = acquire_write_lease(&mut clients).await;
    let before = current_page(&mut clients.writer).await;
    clients
        .writer
        .set_cal_page(signed(p::SetCalPageRequest { page: 255 }, &token))
        .await
        .expect_err("从站不支持此页");
    assert_eq!(current_page(&mut clients.writer).await, before);
    let page = 1 - before;
    let changed = clients
        .writer
        .set_cal_page(signed(p::SetCalPageRequest { page }, &token))
        .await
        .expect("明确拒绝与已下发断链须分开处理")
        .into_inner();
    assert_eq!(changed.page, page);
    drop(clients);
    harness
        .stop_and_inspect(|dir| assert!(!dir.join("takeover.pending").exists()))
        .await;
}
