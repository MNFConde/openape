//! 真 UDP 与 gRPC 的提交和拒绝回执，工作台在屏障放行前都不能提前结案。
//! 测试路由可在服务端预检前触发模拟从站自主变值。任何重发都继续计数。
use super::*;
use axum::{
    extract::Request,
    middleware::{self, Next},
    response::IntoResponse,
};
use openape_sim_ecu::{SimEcu, SimEcuConfig};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{net::UdpSocket, sync::Notify};

const KP: u32 = 0x2090;
const RPM: u32 = 0x4040;

#[derive(Default)]
struct Gate {
    batches: AtomicUsize,
    legacy: AtomicUsize,
    downloads: AtomicUsize,
    drift: bool,
    change: Notify,
    changed: Notify,
    committed: Notify,
    release: Notify,
    change_raw: std::sync::atomic::AtomicBool,
    ambiguous_audit: std::sync::atomic::AtomicBool,
}

impl Gate {
    fn once(&self) {
        assert_eq!(
            self.legacy.load(Ordering::SeqCst),
            0,
            "流程不得降级到旧批写"
        );
        assert_eq!(self.batches.load(Ordering::SeqCst), 1);
        assert_eq!(self.downloads.load(Ordering::SeqCst), 1);
    }
}

// 与 daemon/tests/transaction.rs 一样使用 headerless。DAQ 按独立时钟推进。
async fn serve(socket: UdpSocket, gate: Arc<Gate>, mut end: oneshot::Receiver<()>) {
    let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
    ecu.poke(KP, &1.5_f32.to_le_bytes());
    ecu.poke(RPM, &2500_f32.to_le_bytes());
    let mut buf = [0u8; 2048];
    let mut peer = None;
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = &mut end => break,
            _ = gate.change.notified() => {
                ecu.poke(KP,&1.75_f32.to_le_bytes());
                gate.changed.notify_one();
            },
            packet = socket.recv_from(&mut buf) => {
                let (n,src)=packet.unwrap();
                assert!(src.ip().is_loopback() && n>0);
                peer=Some(src);
                // XCP DOWNLOAD / SHORT_DOWNLOAD。此标量只占一个下载帧。
                let write=matches!(buf[0],0xf0 | 0xed);
                if write {gate.downloads.fetch_add(1,Ordering::SeqCst);}
                let Some(reply) = ecu.handle_scenario(&buf[..n]) else { continue };
                if write {assert_eq!(ecu.peek(KP,4),&2.5_f32.to_le_bytes());}
                socket.send_to(&reply.encode(),src).await.unwrap();
            }
            _ = tick.tick() => {
                if let Some(addr)=peer {
                    for frame in ecu.on_tick().frames {
                        socket.send_to(&frame.data,addr).await.unwrap();
                    }
                }
            }
        }
    }
    let expected = if gate.drift { 1.75_f32 } else { 2.5_f32 };
    assert_eq!(ecu.peek(KP, 4), &expected.to_le_bytes());
}

async fn daemon(addr: String, gate: Arc<Gate>, lose: bool) -> Demo {
    let dir = std::env::temp_dir().join(format!(
        "openape-flow-udp-{:016x}",
        getrandom::u64().unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let args = Args {
        demo: false,
        xcp_udp: Some(addr),
        elf: Some(fixtures.join("elf/test.elf")),
        a2l: Some(fixtures.join("a2l/elf-export-golden.a2l")),
        samples: vec![boot::SampleSpec {
            address: RPM,
            len: 4,
        }],
        ..crate::workflow::tests::demo_args::build(&dir, None, None)
    };
    let prepared = boot::prepare(&args, Arc::new(openape_diag::Metrics::new()))
        .await
        .unwrap();
    let app = prepared
        .app
        .layer(middleware::from_fn(move |req: Request, next: Next| {
            let gate = gate.clone();
            async move {
                if req.uri().path() == "/openape.v1.CalibrationView/ReadValues"
                    && gate.change_raw.load(Ordering::SeqCst)
                {
                    let mut reply = next.run(req).await;
                    // 模拟非单射转换，物理值仍为 1.75，但原始字节与预览不一致。
                    reply
                        .headers_mut()
                        .insert("x-openape-raw-hex", "01 00 e0 3f".parse().unwrap());
                    return reply;
                }
                if req.uri().path() == "/openape.v1.Write/ListAudit"
                    && gate.ambiguous_audit.load(Ordering::SeqCst)
                {
                    let mut reply = next.run(req).await;
                    reply.headers_mut().append(
                        openape_proto::TRANSACTION_HEADER,
                        "foreign".parse().unwrap(),
                    );
                    return reply;
                }
                if req.uri().path() == "/openape.v1.Calibration/WriteBatch" {
                    gate.legacy.fetch_add(1, Ordering::SeqCst);
                    return axum::http::StatusCode::FORBIDDEN.into_response();
                }
                if req.uri().path() != "/openape.v1.CheckedCalibration/WriteBatch" {
                    return next.run(req).await;
                }
                let index = gate.batches.fetch_add(1, Ordering::SeqCst);
                if gate.drift && index == 0 {
                    gate.change.notify_one();
                    gate.changed.notified().await;
                }
                let reply = next.run(req).await;
                if index == 0 {
                    assert!(reply.status().is_success());
                    gate.committed.notify_one();
                    gate.release.notified().await;
                    if lose {
                        // 无结构化诊断的传输故障，绝不能伪造设备拒绝或成功。
                        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                }
                reply
            }
        }));
    Demo {
        handle: None,
        port: prepared.address.port(),
        server: TestServer::start(prepared.listener, app),
        dir,
    }
}

async fn verify_reopen(demo: &Demo, pending: Pending, lose: bool) {
    let id = &pending.task;
    let archive = ExperimentArchive::open(&demo.dir.join(format!("workflow-{id}"))).unwrap();
    let report: Value =
        serde_json::from_slice(&archive.file("report/workflow.json").unwrap().bytes).unwrap();
    assert_eq!(report["task"], id.as_str());
    assert_eq!(report["operation"], pending.operation.to_string());
    assert_eq!(report["template_sha256"], pending.fingerprint);
    assert_eq!(report["after"], json!([]));
    assert_eq!(report["write"], if lose { "unknown" } else { "committed" });
    assert_eq!(
        report["outcome"]["halted"],
        if lose { "unknown" } else { "denied" }
    );
    let store = Store::open(&demo.dir).unwrap();
    let page = store
        .history()
        .page(openape_proto::TaskQuery {
            task: id.clone(),
            before: 0,
        })
        .await
        .unwrap();
    assert!(!page.history_loss);
    let mut expected = vec![
        "received",
        "mcp_requested",
        "triggered",
        "measured",
        "intent_shown",
        "authorized",
        "execute",
    ];
    if lose {
        expected.push("unknown");
    } else {
        expected.extend(["readback", "denied"]);
    }
    assert_eq!(page.events.len(), expected.len());
    assert_eq!(report["steps"].as_array().unwrap().len(), expected.len());
    for (i, (event, phase)) in page.events.iter().rev().zip(expected).enumerate() {
        assert!(!event.incomplete);
        assert_eq!(event.task, *id);
        assert_eq!(event.request, pending.operation.to_string());
        assert_eq!(event.step, i as u64 + 1);
        assert_eq!(event.phase, phase);
        assert_eq!(report["steps"][i]["phase"], phase);
    }
    let marker = store.pending().unwrap();
    if lose {
        assert_eq!(marker.as_ref(), Some(&pending));
    } else {
        assert!(marker.is_none());
    }
    drop(store);
    // 新编辑器实际重读，不能让旧基线不符或租约缺失掩盖隔离判定。
    let mut fresh = demo.editor().await;
    assert_eq!(fresh.draft("cal_kp").unwrap().1, [2.5]);
    let mut next = Template::rpm(digest("demo"));
    next.expected = 2.5;
    next.target = 3.5;
    next.revision += 1;
    let capture = Prepared::capture(demo.port, demo.dir.clone(), next).await;
    if lose {
        assert!(matches!(capture, Err(Error::Quarantined)));
    } else {
        assert!(capture.unwrap().matches(&fresh));
    }
    fresh.release_workflow().await.unwrap();
    assert_eq!(Store::open(&demo.dir).unwrap().pending().unwrap(), marker);
}

async fn run(lose: bool) {
    let gate = Arc::new(Gate::default());
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap().to_string();
    let (end, done) = oneshot::channel();
    let sim = tokio::spawn(serve(socket, gate.clone(), done));
    let demo = daemon(addr, gate.clone(), lose).await;
    let editor = demo.editor().await;
    let template = Template::rpm(digest("demo"));
    let fingerprint = template.fingerprint().unwrap();
    let prepared = Prepared::capture(demo.port, demo.dir.clone(), template)
        .await
        .unwrap();
    assert!(prepared.matches(&editor));
    let Running {
        mut session,
        job,
        delivery,
        mut wire,
        stop: _stop,
        restart: _restart,
        nonce,
    } = launch(prepared, editor).await;
    assert_eq!(demo.audits().await, 0);
    assert_eq!(gate.downloads.load(Ordering::SeqCst), 0);
    let observer = session.observer();
    let id = observer.run_id();
    session.approve_local(&id).unwrap();
    assert_ne!(check(&mut wire).await, nonce);
    gate.committed.notified().await;
    gate.once();
    assert_eq!(demo.audits().await, 1);
    let pending = Store::open(&demo.dir).unwrap().pending().unwrap().unwrap();
    assert_eq!(pending.task, id);
    assert_eq!(pending.fingerprint, fingerprint);
    assert_eq!(
        pending.operation,
        u64::from_str_radix(&id[16..], 16).unwrap()
    );
    if !lose {
        session.stop(Stop::Denied);
    }
    let query: Value = serde_json::from_str(&session.json()).unwrap();
    assert_eq!(query["status"]["run_id"], id);
    assert_eq!(query["status"]["phase"], "in_flight");
    assert_eq!(query["status"]["write"], "in_flight");
    assert!(query["status"]["released"].is_null());
    assert_eq!(query["approval_submitted"], true);
    assert_eq!(
        query["stop_requested"],
        if lose { Value::Null } else { json!("denied") }
    );
    assert_eq!(observer.stopped(), !lose);
    assert!(!observer.terminal() && observer.final_json().is_none());
    assert!(session.approve_local(&id).is_err());
    assert!(!delivery.is_finished() && !job.is_finished());
    assert!(wire.buffer().is_empty());
    assert_eq!(
        wire.get_ref().try_read(&mut [0u8; 1]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(
        review::Review::inspect(demo.dir.clone(), demo.port, Some(&observer))
            .await
            .is_err()
    );
    gate.release.notify_one();
    let error = delivery.await.unwrap().unwrap_err().0;
    assert!(error.starts_with("MCP_UNKNOWN:") && error.contains(&id));
    let mut line = String::new();
    wire.read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({"Err":error})
    );
    assert!(!line.contains("desktop@"));
    let editor = job.await.unwrap().into_editor().unwrap();
    assert!(editor.workflow_available());
    drop(editor);
    let p = observer.progress();
    assert!(observer.terminal() && observer.stopped());
    assert_eq!(p.released, Some(true));
    assert_eq!(p.archived, Some(true));
    let (cause, write) = if lose {
        (Stop::Unknown, WriteState::Unknown)
    } else {
        (Stop::Denied, WriteState::Committed)
    };
    assert_eq!(p.phase, Some(Phase::Halted(cause)));
    assert_eq!(p.write, write);
    let result: Value = serde_json::from_str(&session.json()).unwrap();
    assert_eq!(result["status"]["write"], json!(write));
    assert_eq!(result["status"]["phase"], json!(Phase::Halted(cause)));
    assert_eq!(result["status"]["released"], true);
    assert_eq!(result["status"]["archived"], true);
    let terminal = observer.final_json().unwrap();
    session.stop(Stop::Denied);
    assert!(session.approve_local(&id).is_err());
    assert_eq!(observer.final_json().unwrap(), terminal);
    drop(session);
    verify_reopen(&demo, pending, lose).await;
    if lose {
        verify_recovery(&demo, &observer, &gate).await;
        assert_eq!(observer.final_json().unwrap(), terminal);
    }
    assert_eq!(demo.audits().await, 1);
    demo.stop().await;
    end.send(()).unwrap();
    sim.await.unwrap();
    gate.once();
}

#[tokio::test]
async fn udp_stop_after_commit_drains_receipt_without_resend() {
    timeout(Duration::from_secs(25), run(false)).await.unwrap();
}

#[tokio::test]
async fn udp_lost_receipt_stays_quarantined_after_reopen() {
    timeout(Duration::from_secs(25), run(true)).await.unwrap();
}

async fn verify_recovery(demo: &Demo, observer: &RunWatch, gate: &Gate) {
    use crate::workflow::review::{Emergency, Review, latched, pending};
    let dir = &demo.dir;
    Emergency::trip(dir, Some(observer)).unwrap();
    assert!(Emergency::preview(dir).is_err());
    let mut busy = demo.editor().await;
    assert!(Review::inspect(dir.clone(), demo.port, None).await.is_err());
    assert!(pending(dir));
    busy.release_workflow().await.unwrap();
    let inspect = || Review::inspect(dir.clone(), demo.port, None);
    let stale = inspect().await.unwrap();
    assert!(stale.summary().contains(&observer.run_id()));
    assert!(!stale.summary().contains("desktop@"));
    Emergency::trip(dir, None).unwrap();
    assert!(stale.recheck(demo.port, None).await.is_err());
    assert!(pending(dir));
    gate.ambiguous_audit.store(true, Ordering::SeqCst);
    assert!(inspect().await.is_err());
    assert!(pending(dir) && latched(dir));
    gate.ambiguous_audit.store(false, Ordering::SeqCst);
    let preview = inspect().await.unwrap();
    let verified = preview.recheck(demo.port, None).await.unwrap();
    assert!(pending(dir));
    verified.acknowledge().unwrap();
    assert!(!pending(dir) && latched(dir));
    assert!(inspect().await.is_err());
    Emergency::preview(dir).unwrap().confirm().unwrap();
    assert!(!latched(dir));
    let log = std::fs::read_to_string(dir.join("workflow.review.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 2);
    assert!(log.contains(&observer.run_id()) && !log.contains("desktop@"));
    let archive =
        ExperimentArchive::open(&dir.join(format!("workflow-{}", observer.run_id()))).unwrap();
    let report: Value =
        serde_json::from_slice(&archive.file("report/workflow.json").unwrap().bytes).unwrap();
    assert_eq!(report["write"], "unknown");
}

// 第二次握手后、服务端建账前从站自主变值。急停发生在明确拒绝回执尚不可见时。
#[tokio::test]
async fn emergency_during_checked_refusal_requires_review_after_reopen() {
    timeout(Duration::from_secs(25), refused()).await.unwrap();
}

async fn refused() {
    use crate::workflow::review::{Emergency, Review, latched, pending};
    let gate = Arc::new(Gate {
        drift: true,
        ..Default::default()
    });
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap().to_string();
    let (end, done) = oneshot::channel();
    let sim = tokio::spawn(serve(socket, gate.clone(), done));
    let demo = daemon(addr, gate.clone(), false).await;
    let editor = demo.editor().await;
    let dir = &demo.dir;
    let prepared = Prepared::capture(demo.port, dir.clone(), Template::rpm(digest("demo")))
        .await
        .unwrap();
    let Running {
        mut session,
        job,
        delivery,
        mut wire,
        stop: _stop,
        restart: _restart,
        nonce,
    } = launch(prepared, editor).await;
    let observer = session.observer();
    let id = observer.run_id();
    session.approve_local(&id).unwrap();
    assert_ne!(check(&mut wire).await, nonce);
    gate.committed.notified().await;
    session.stop(Stop::Takeover);
    Emergency::trip(dir, Some(&observer)).unwrap();
    assert!(pending(dir) && Emergency::preview(dir).is_err());
    assert!(
        Review::inspect(dir.clone(), demo.port, Some(&observer))
            .await
            .is_err()
    );
    gate.release.notify_one();
    assert!(delivery.await.unwrap().is_err());
    drop(job.await.unwrap().into_editor().unwrap());
    assert!(observer.terminal());
    assert_eq!(observer.progress().write, WriteState::Rejected);
    assert_eq!(observer.progress().released, Some(true));
    assert_eq!(observer.progress().archived, Some(true));
    assert!(!pending(dir) && Emergency::preview(dir).is_err());
    drop(session);
    let inspect = || Review::inspect(dir.clone(), demo.port, None);
    let live = Review::inspect(dir.clone(), demo.port, Some(&observer))
        .await
        .unwrap();
    let old = inspect().await.unwrap();
    assert_eq!(live.summary(), old.summary());
    assert!(old.summary().contains("4033"));
    gate.change_raw.store(true, Ordering::SeqCst);
    assert_eq!(inspect().await.unwrap().summary(), live.summary());
    assert!(live.recheck(demo.port, None).await.is_err());
    assert!(latched(dir) && Emergency::preview(dir).is_err());
    gate.change_raw.store(false, Ordering::SeqCst);
    Emergency::trip(dir, None).unwrap();
    assert!(old.recheck(demo.port, None).await.is_err());
    let ticket = inspect()
        .await
        .unwrap()
        .recheck(demo.port, None)
        .await
        .unwrap();
    Emergency::trip(dir, None).unwrap();
    assert!(ticket.acknowledge().is_err());
    assert!(Emergency::preview(dir).is_err());
    inspect()
        .await
        .unwrap()
        .recheck(demo.port, None)
        .await
        .unwrap()
        .acknowledge()
        .unwrap();
    assert!(latched(dir));
    Emergency::preview(dir).unwrap().confirm().unwrap();
    assert!(!latched(dir));
    assert_eq!(demo.audits().await, 0);
    assert_eq!(observer.progress().write, WriteState::Rejected);
    demo.stop().await;
    end.send(()).unwrap();
    sim.await.unwrap();
    assert_eq!(gate.legacy.load(Ordering::SeqCst), 0);
    assert_eq!(gate.batches.load(Ordering::SeqCst), 1);
    assert_eq!(gate.downloads.load(Ordering::SeqCst), 0);
}
