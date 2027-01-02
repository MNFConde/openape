use super::*;
use crate::assist::{CalibrationContext, Decision, Intent, PreparedTool, ToolJob};
use openape_workbench::takeover::{Actor, OperationClass, OperationId, Safety, StepKind};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{oneshot, watch},
    time::timeout,
};

struct Approval {
    tool: PreparedTool,
    wire: BufReader<TcpStream>,
    stop: oneshot::Sender<()>,
    restart: watch::Sender<()>,
    nonce: String,
}

async fn check(wire: &mut BufReader<TcpStream>) -> String {
    let mut nonce = String::new();
    timeout(Duration::from_secs(3), wire.read_line(&mut nonce))
        .await
        .unwrap()
        .unwrap();
    assert!(nonce.starts_with("OPENAPE-CHECK "));
    wire.write_all(nonce.as_bytes()).await.unwrap();
    nonce
}

async fn invite(name: &str, request: Value, frozen: &str) -> Approval {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let stream = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let mut wire = BufReader::new(stream);
    let frame = json!({"name":name,"arguments":{"request": request}});
    wire.write_all(format!("{frame}\n").as_bytes())
        .await
        .unwrap();
    let intent = Intent::accept(listener).await.unwrap();
    let review = intent.review_tool(Some(frozen.into())).unwrap();
    assert!(intent.review_tool(Some(String::new())).is_none());
    let mut safety = Safety::new();
    safety.connect(1);
    safety.sync_local(2).unwrap();
    safety.authorize_ai(&Actor::human("desktop"), 3).unwrap();
    let label = intent.summary();
    assert!(!label.contains("Request"));
    intent.propose(&mut safety, 5, label, vec![], 4).unwrap();
    let shown = safety.current().unwrap().intent();
    assert_eq!(shown.class, OperationClass::Gated);
    assert!(!shown.steps.iter().any(|s| s.kind == StepKind::Write));
    let (restart, state) = watch::channel(());
    let decision = Decision {
        operation: OperationId::new(5),
        at_ms: 5,
        accept: true,
        port: 1,
        calibration: CalibrationContext::default(),
        restart: Some(state),
    };
    let grant = intent.decide(&mut safety, decision).unwrap();
    let (stop, rx) = oneshot::channel();
    let (prepared, nonce) = tokio::join!(
        intent.prepare_tool(grant, Some(review), rx),
        check(&mut wire),
    );
    Approval {
        tool: prepared.unwrap(),
        wire,
        stop,
        restart,
        nonce,
    }
}

#[tokio::test]
async fn approved_local_commands_recheck_input_peer_stop_and_restart() {
    for (name, request) in [
        (
            "calibration_operating_point",
            json!({"op":"apply","sheet":0}),
        ),
        (
            "calibration_versions",
            json!({"op":"merge","base":0,"left":1,"right":2}),
        ),
        (
            "calibration_workflow",
            json!({"operation":"stop","run_id":"0123456789abcdef0123456789abcdef"}),
        ),
    ] {
        for case in ["same", "changed", "takeover", "restart", "disconnect"] {
            let Approval {
                tool,
                mut wire,
                stop,
                restart,
                ..
            } = invite(name, request.clone(), "frozen").await;
            let mut snapshot = "frozen";
            match case {
                "changed" => snapshot = "other",
                "takeover" => stop.send(()).unwrap(),
                "restart" => restart.send(()).unwrap(),
                "disconnect" => {
                    wire.shutdown().await.unwrap();
                    timeout(Duration::from_secs(2), async {
                        while tool.peer_open() {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    })
                    .await
                    .expect("等待操作系统明确报告对端已半关闭");
                }
                _ => {}
            }
            let mut calls = 0;
            let future = tool.apply(Some(snapshot.into()), |_, frozen, peer| {
                assert_eq!(frozen, "frozen");
                assert!(peer.is_none());
                calls += 1;
                ToolJob::Finished(Ok("applied".into()))
            });
            let result = future.await;
            assert_eq!(calls, usize::from(case == "same"), "{name} {case}");
            assert_eq!(result.is_ok(), case == "same", "{name} {case}");
            let mut response = String::new();
            wire.read_line(&mut response).await.unwrap();
            let delivered: Value = serde_json::from_str(&response).unwrap();
            assert_eq!(delivered, json!(result.map_err(|e| e.0)));
        }
    }
}

struct Running {
    session: Session,
    job: tokio::task::JoinHandle<crate::editor::EditorLease>,
    delivery: tokio::task::JoinHandle<Result<String, crate::assist::DispatchFailure>>,
    wire: BufReader<TcpStream>,
    stop: oneshot::Sender<()>,
    restart: watch::Sender<()>,
    nonce: String,
}

async fn launch(prepared: Prepared, editor: Editor) -> Running {
    let frozen = prepared.fingerprint();
    let Approval {
        tool,
        wire,
        stop,
        restart,
        nonce,
    } = invite(
        "calibration_workflow",
        json!({
            "operation":"start","template_id":"rpm-check","revision":1
        }),
        &frozen,
    )
    .await;
    let (tx, rx) = oneshot::channel();
    let result = tool.apply(Some(frozen), move |request, _, peer| {
        assert!(request.starts_workflow());
        assert!(peer.is_some());
        let (session, job) = prepared.launch(editor, peer);
        let observer = session.observer();
        assert!(tx.send((session, job)).is_ok());
        ToolJob::Workflow(observer)
    });
    let delivery = tokio::spawn(result);
    let (session, job) = rx.await.unwrap();
    timeout(Duration::from_secs(8), async {
        while !session.awaiting_decision() {
            assert!(session.progress().error.is_none());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    Running {
        session,
        job,
        delivery,
        wire,
        stop,
        restart,
        nonce,
    }
}

async fn run_case(mode: &str) {
    let demo = Demo::start().await;
    let editor = demo.editor().await;
    let prepared = Prepared::capture(demo.port, demo.dir.clone(), Template::rpm(digest("demo")))
        .await
        .unwrap();
    let Running {
        mut session,
        job,
        delivery,
        mut wire,
        stop,
        restart: _restart,
        nonce,
    } = launch(prepared, editor).await;
    let id = session.progress().run_id;
    assert_eq!(demo.audits().await, 0);
    assert!(!delivery.is_finished());
    match mode {
        "deny" => session.stop(Stop::Denied),
        "takeover" => stop.send(()).unwrap(),
        "disconnect" => wire.shutdown().await.unwrap(),
        "allow" => {
            session.approve_local(&id).unwrap();
            assert_ne!(check(&mut wire).await, nonce);
        }
        _ => unreachable!(),
    }
    let reply = timeout(Duration::from_secs(15), delivery)
        .await
        .unwrap()
        .unwrap();
    let editor = job.await.unwrap().into_editor().unwrap();
    let p = session.progress();
    assert_eq!(p.archived, Some(true), "{mode} {p:?}");
    assert_eq!(demo.audits().await, usize::from(mode == "allow"));
    if mode == "allow" {
        let body = reply.unwrap();
        let result: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(result["status"]["run_id"], id);
        assert_eq!(result["status"]["archived"], true);
        assert!(!body.contains("desktop@"));
        assert_eq!(p.write, WriteState::Committed);
        assert!(
            Replay::open(&demo.dir.join(format!("workflow-{id}")))
                .unwrap()
                .passed
        );
    } else {
        assert!(reply.is_err());
        assert_eq!(p.write, WriteState::NotSent);
        assert!(session.approve_local(&id).is_err());
    }
    assert_eq!(p.released, Some(true));
    assert!(editor.workflow_available());
    demo.stop().await;
}

#[tokio::test]
async fn workflow_approval_keeps_one_peer_until_audited_terminal_state() {
    for case in ["deny", "takeover", "disconnect", "allow"] {
        run_case(case).await;
    }
}

mod udp;
