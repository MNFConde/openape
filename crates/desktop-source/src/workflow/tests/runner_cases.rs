use super::*;
use tokio::sync::watch;

async fn ready(demo: &Demo, editor: &Editor) -> Prepared {
    let p = Prepared::capture(demo.port, demo.dir.clone(), Template::rpm(digest("demo")))
        .await
        .unwrap();
    assert!(p.matches(editor));
    p
}

async fn wait_approval(session: &Session) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let p = session.progress();
            assert!(p.error.is_none(), "{p:?}");
            if p.phase == Some(Phase::Approval) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn actual_session_checks_connection_and_requires_run_bound_human_decision() {
    for remote in [false, true] {
        let demo = Demo::start().await;
        let editor = demo.editor().await;
        let prepared = ready(&demo, &editor).await;
        let (tx, rx) = watch::channel(true);
        let (peer, _challenge) = Peer::bind(rx);
        let (mut session, job) = prepared.launch(editor, remote.then_some(peer));
        wait_approval(&session).await;
        assert_eq!(demo.audits().await, 0);
        assert!(session.approve_local("stale").is_err());
        let id = session.progress().run_id;
        if remote {
            drop(tx);
        } else {
            session.approve_local(&id).unwrap();
        }
        assert!(session.approve_local(&id).is_err());
        let editor = job.await.unwrap().into_editor().unwrap();
        let p = session.progress();
        assert_eq!(p.archived, Some(true), "{p:?}");
        assert_eq!(p.released, Some(true));
        assert_eq!(
            crate::settings::access(demo.port).await,
            openape_workbench::Access::Free
        );
        assert_eq!(demo.audits().await, usize::from(!remote));
        if remote {
            assert_eq!(p.phase, Some(Phase::Halted(Stop::Disconnected)));
            assert_eq!(p.write, WriteState::NotSent);
        } else {
            assert_eq!(p.phase, Some(Phase::Evaluated(true)));
            assert_eq!(p.write, WriteState::Committed);
            let replay = Replay::open(&demo.dir.join(format!("workflow-{id}"))).unwrap();
            assert!(replay.passed);
            assert_eq!(Some(replay.after), p.after);
            assert_eq!(replay.task, id);
        }
        assert!(!session.json().contains("desktop@"));
        assert!(
            ExperimentArchive::verify(&demo.dir.join(format!("workflow-{id}")))
                .unwrap()
                .integrity_ok()
        );
        assert!(editor.workflow_available());
        demo.stop().await;
    }
}

#[tokio::test]
async fn repeated_session_uses_new_approval_after_operator_restores_baseline() {
    let demo = Demo::start().await;
    let mut editor = demo.editor().await;
    let mut prior = String::new();
    for n in 0..2 {
        let prepared = ready(&demo, &editor).await;
        let (tx, rx) = watch::channel(true);
        let (peer, challenge) = Peer::bind(rx);
        let (mut session, job) = prepared.launch(editor, Some(peer));
        let mut observer = session.observer();
        assert!(!observer.terminal());
        assert!(observer.final_json().is_none());
        wait_approval(&session).await;
        let id = session.progress().run_id;
        assert_ne!(prior, id);
        assert!(session.approve_local(&prior).is_err());
        session.approve_local(&id).unwrap();
        let reply = challenge.await.unwrap();
        assert!(!observer.terminal());
        reply.send(true).unwrap();
        assert_eq!(observer.wait().await.write, WriteState::Committed);
        assert_eq!(observer.run_id(), id);
        assert!(observer.final_json().is_some());
        editor = job.await.unwrap().into_editor().unwrap();
        assert_eq!(
            session.progress().write,
            WriteState::Committed,
            "{}",
            session.json()
        );
        assert!(session.local_receipt().is_some());
        let json = session.json();
        assert!(!json.contains("local_receipt"));
        assert!(!json.contains("cal_kp"));
        drop(tx);
        assert_eq!(session.json(), json);
        assert_eq!(demo.audits().await, 1 + n * 2);
        prior = id;
        if n == 0 {
            editor.run(Action::Acquire).await.unwrap();
            editor.run(Action::Read("cal_kp".into())).await.unwrap();
            assert_eq!(editor.draft("cal_kp").unwrap().1, [2.5]);
            editor
                .run(Action::Commit("cal_kp = 1.5".into()))
                .await
                .unwrap();
            editor.run(Action::Release).await.unwrap();
            editor.acquire_workflow().await.unwrap();
            editor.run(Action::Read("cal_kp".into())).await.unwrap();
        }
    }
    assert!(editor.workflow_available());
    demo.stop().await;
}

#[tokio::test]
async fn unreachable_trigger_and_local_stop_emit_no_writes() {
    let demo = Demo::start().await;
    let mut editor = demo.editor().await;
    let mut template = Template::rpm(digest("demo"));
    template.trigger = Range {
        low: -10.,
        high: -1.,
    };
    template.timeout_ms = 600;
    let prepared = Prepared::capture(demo.port, demo.dir.clone(), template)
        .await
        .unwrap();
    let (session, job) = prepared.launch(editor, None);
    editor = job.await.unwrap().into_editor().unwrap();
    assert_eq!(session.progress().phase, Some(Phase::Halted(Stop::Timeout)));
    assert!(editor.workflow_available());
    editor.acquire_workflow().await.unwrap();
    editor.run(Action::Read("cal_kp".into())).await.unwrap();
    let (mut session, job) = ready(&demo, &editor).await.launch(editor, None);
    wait_approval(&session).await;
    session.stop(Stop::Takeover);
    assert!(session.approve_local(&session.progress().run_id).is_err());
    editor = job.await.unwrap().into_editor().unwrap();
    assert_eq!(
        session.progress().phase,
        Some(Phase::Halted(Stop::Takeover))
    );
    assert_eq!(demo.audits().await, 0);
    assert!(editor.workflow_available());
    demo.stop().await;
}

fn worker() -> PathBuf {
    if let Some(worker) = std::env::var_os("OPENAPE_TEST_SCRIPT_WORKER") {
        return worker.into();
    }
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .find(|p| p.join(".cargo-lock").exists())
        .unwrap()
        .join(format!(
            "openape-script-worker{}",
            std::env::consts::EXE_SUFFIX
        ))
}

#[tokio::test]
async fn running_worker_output_bound_to_template_device_and_reopened_archive() {
    let demo = Demo::with_script(Some(worker())).await;
    let t = script_template(&demo).await;
    let pin = t.script.clone().unwrap();
    let editor = demo.editor().await;
    let mut stale = t.clone();
    stale.script.as_mut().unwrap().generation += 1;
    assert!(
        Prepared::capture(demo.port, demo.dir.clone(), stale)
            .await
            .is_err()
    );
    let prepared = Prepared::capture(demo.port, demo.dir.clone(), t.clone())
        .await
        .unwrap();
    let (mut session, job) = prepared.launch(editor, None);
    wait_approval(&session).await;
    assert!(t.trigger.contains(session.progress().before.unwrap()));
    let id = session.progress().run_id;
    session.approve_local(&id).unwrap();
    let editor = job.await.unwrap().into_editor().unwrap();
    assert_eq!(
        session.progress().phase,
        Some(Phase::Evaluated(true)),
        "{}",
        session.json()
    );
    assert_eq!(demo.audits().await, 1);
    let archive = demo.dir.join(format!("workflow-{id}"));
    let replay = Replay::open(&archive).unwrap();
    assert_eq!(replay.template, t);
    assert!(t.acceptance.contains(replay.after));
    let bundle = ExperimentArchive::open(&archive).unwrap();
    let report: serde_json::Value =
        serde_json::from_slice(&bundle.file("report/workflow.json").unwrap().bytes).unwrap();
    assert_eq!(report["script"], serde_json::to_value(pin).unwrap());
    assert!(editor.workflow_available());
    demo.stop().await;
}

async fn script_template(demo: &Demo) -> Template {
    let key = "link_count";
    let pin = tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            if let Ok(pin) = ScriptPin::inspect(demo.port, key).await {
                break pin;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        ScriptPin::inspect(demo.port, "no_such_output")
            .await
            .is_err()
    );

    let mut t = Template::rpm(digest("demo"));
    t.signal = key.into();
    t.script = Some(pin.clone());
    t.trigger = Range {
        low: 0.,
        high: 512.,
    };
    t.acceptance = t.trigger;
    t.samples = 3;

    t
}

#[tokio::test]
async fn real_script_swap_and_shutdown_invalidate_pending_approval_without_writes() {
    let demo = Demo::with_script(Some(worker())).await;
    let mut editor = demo.editor().await;
    let handle = demo.handle.as_ref().unwrap();
    for swap in [true, false] {
        let template = script_template(&demo).await;
        let prepared = Prepared::capture(demo.port, demo.dir.clone(), template.clone())
            .await
            .unwrap();
        let (mut session, job) = prepared.launch(editor, None);
        wait_approval(&session).await;
        if swap {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/script-tasks/link-adapter.lua");
            // 普通换版不允许穿透独占。人工接管并归还后才能实际换版。
            let blocked = handle.swap(&path).await;
            assert_eq!(
                handle.inline_identity().await.unwrap().script_generation,
                template.script.as_ref().unwrap().generation,
                "{blocked:?}"
            );
            let (client, replacement) = lease_pair::takeover(&demo).await;
            lease_pair::release_replacement(client, replacement).await;
            let outcome = handle.swap(&path).await;
            let current = handle.inline_identity().await.unwrap();
            assert_ne!(
                current.script_generation,
                template.script.unwrap().generation,
                "{outcome:?}"
            );
        } else {
            handle.shutdown().await
        }
        let mut watch = session.observer();
        let p = tokio::time::timeout(Duration::from_secs(4), watch.wait())
            .await
            .unwrap();
        assert_eq!(p.phase, Some(Phase::Halted(Stop::InvalidInput)));
        assert_eq!(p.write, WriteState::NotSent);
        assert_eq!(p.released, Some(!swap));
        assert!(watch.stopped() && watch.terminal());
        assert!(session.approve_local(&p.run_id).is_err());
        editor = job.await.unwrap().into_editor().unwrap();
        assert!(editor.workflow_available());
        if swap {
            editor.acquire_workflow().await.unwrap();
            editor.run(Action::Read("cal_kp".into())).await.unwrap();
        }
    }
    assert_eq!(demo.audits().await, 0);
    assert!(editor.workflow_available());
    demo.stop().await;
}

#[tokio::test]
async fn missing_roundtrip_or_takeover_while_waiting_for_peer_cannot_send() {
    let demo = Demo::start().await;
    let mut editor = demo.editor().await;
    for takeover in [false, true] {
        let (tx, rx) = watch::channel(true);
        let (peer, challenge) = Peer::bind(rx);
        let (mut session, job) = ready(&demo, &editor).await.launch(editor, Some(peer));
        wait_approval(&session).await;
        let mut observer = session.observer();
        session.approve_local(&observer.run_id()).unwrap();
        let proof = challenge.await.unwrap();
        if takeover {
            observer.interrupt(Stop::Takeover);
            proof.send(true).unwrap();
        } else {
            drop(proof)
        }
        let final_state = observer.wait().await;
        assert!(observer.stopped() && observer.terminal());
        assert_eq!(final_state.write, WriteState::NotSent);
        assert_eq!(
            final_state.phase,
            Some(Phase::Halted(if takeover {
                Stop::Takeover
            } else {
                Stop::Disconnected
            }))
        );
        drop(tx);
        editor = job.await.unwrap().into_editor().unwrap();
        assert!(editor.workflow_available());
        if !takeover {
            editor.acquire_workflow().await.unwrap();
            editor.run(Action::Read("cal_kp".into())).await.unwrap();
        }
    }
    assert_eq!(demo.audits().await, 0);
    assert!(editor.workflow_available());
    demo.stop().await;
}

#[tokio::test]
async fn peer_roundtrip_cannot_conceal_worker_shutdown() {
    let demo = Demo::with_script(Some(worker())).await;
    let editor = demo.editor().await;
    let t = script_template(&demo).await;
    let prepared = Prepared::capture(demo.port, demo.dir.clone(), t)
        .await
        .unwrap();
    let (_live, rx) = watch::channel(true);
    let (peer, challenge) = Peer::bind(rx);
    let (mut session, job) = prepared.launch(editor, Some(peer));
    wait_approval(&session).await;
    let mut observer = session.observer();
    session.approve_local(&observer.run_id()).unwrap();
    let proof = challenge.await.unwrap();
    demo.handle.as_ref().unwrap().shutdown().await;
    proof.send(true).unwrap();
    let final_state = observer.wait().await;
    assert_eq!(final_state.write, WriteState::NotSent);
    assert!(observer.stopped());
    assert_eq!(demo.audits().await, 0);
    let editor = job.await.unwrap().into_editor().unwrap();
    assert!(editor.workflow_available());
    demo.stop().await;
}
