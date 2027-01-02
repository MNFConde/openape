use super::*;

fn template() -> Template {
    Template {
        schema_version: 1,
        id: "rpm-check".into(),
        revision: 3,
        project_version: "demo-v1".into(),
        channel: "primary".into(),
        signal: "xcp:obs_rpm".into(),
        script: None,
        trigger: Range {
            low: 1.0,
            high: 3.0,
        },
        stable_us: 10,
        max_gap_us: 20,
        samples: 2,
        timeout_ms: 5000,
        approval_ms: 10000,
        symbol: "cal_kp".into(),
        expected: 1.5,
        target: 2.5,
        acceptance: Range {
            low: 10.0,
            high: 20.0,
        },
    }
}

#[test]
fn workflow_template_rejects_hidden_authority_invalid_ranges_and_oversize_inputs() {
    let original = template();
    let json = serde_json::to_vec(&original).unwrap();
    assert_eq!(Template::parse(&json).unwrap(), original);
    let mut value = serde_json::to_value(&original).unwrap();
    value["approved"] = true.into();
    assert!(Template::parse(&serde_json::to_vec(&value).unwrap()).is_err());
    assert!(Template::parse(&[b' '; 8193]).is_err());
    for invalid in [
        Template {
            schema_version: 2,
            ..original.clone()
        },
        Template {
            stable_us: 5_000_000,
            ..original.clone()
        },
        Template {
            max_gap_us: 0,
            ..original.clone()
        },
        Template {
            target: f64::NAN,
            ..original.clone()
        },
        Template {
            samples: 4097,
            ..original.clone()
        },
        Template {
            acceptance: Range { low: 2., high: 1. },
            ..original.clone()
        },
        Template {
            symbol: "cal_kp = 1\nother".into(),
            ..original.clone()
        },
    ] {
        assert!(invalid.validate().is_err())
    }
    let changed = Template {
        target: 3.,
        ..original.clone()
    };
    assert_ne!(
        changed.fingerprint().unwrap(),
        original.fingerprint().unwrap()
    );
}

use crate::test_server::TestServer;
use crate::{
    archive::{ExperimentArchive, ExperimentInfo},
    editor::Action,
};
use openape_daemon::boot::{self, Args};
use openape_workbench::{Point, Raw, identity::Generation};
use std::path::PathBuf;

fn binding(editor: &Editor) -> Binding {
    Binding::new(
        Generation {
            instance: 1,
            epoch: 2,
            revision: 3,
        },
        editor.lease_observation().unwrap().0,
    )
}

fn inputs_for(editor: &Editor) -> LiveInputs {
    LiveInputs {
        binding: binding(editor),
        project_version: "demo-v1".into(),
        script: None,
    }
}

fn safety() -> Mutex<Safety> {
    let mut safety = Safety::new();
    safety.connect(0);
    safety.resync(0, 1).unwrap();
    safety.authorize_ai(&Actor::human("operator"), 2).unwrap();
    Mutex::new(safety)
}

struct Demo {
    handle: Option<Arc<openape_daemon::script::ScriptHandle>>,
    server: TestServer,
    dir: PathBuf,
    port: u16,
}

impl Demo {
    async fn start() -> Self {
        Self::with_script(None).await
    }
    async fn with_script(worker: Option<PathBuf>) -> Self {
        Self::with_device(worker, None).await
    }

    async fn with_device(worker: Option<PathBuf>, udp: Option<String>) -> Self {
        let dir =
            std::env::temp_dir().join(format!("openape-flow-{:016x}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        let mut args = demo_args::build(&dir, worker, udp);
        let script = args.script.take();
        let state = boot::build_state(&args, Arc::new(openape_diag::Metrics::new()))
            .await
            .unwrap();
        args.script = script;
        let handle = openape_daemon::script::attach(&state, &args).unwrap();
        let app = openape_daemon::server::build_router(state, &args.static_dir);
        let listener = tokio::net::TcpListener::bind(&args.listen).await.unwrap();
        Self {
            handle,
            port: listener.local_addr().unwrap().port(),
            server: TestServer::start(listener, app),
            dir,
        }
    }

    async fn editor(&self) -> Editor {
        let mut editor = Editor::new(self.port);
        editor.acquire_workflow().await.unwrap();
        editor.run(Action::Read("cal_kp".into())).await.unwrap();
        editor
    }

    async fn audits(&self) -> usize {
        let mut client = openape_proto::write_client::WriteClient::connect(format!(
            "http://127.0.0.1:{}",
            self.port
        ))
        .await
        .unwrap();
        client
            .list_audit(openape_proto::Empty {})
            .await
            .unwrap()
            .into_inner()
            .entries
            .len()
    }

    async fn stop(self) {
        if let Some(handle) = self.handle {
            handle.shutdown().await;
        }
        self.server.stop().await;
        std::fs::remove_dir_all(self.dir).unwrap();
    }
}

fn run<'a>(editor: &'a mut Editor, store: &'a Store, safety: &'a Mutex<Safety>) -> Run<'a> {
    let current = inputs_for(editor);
    Run::start(
        template(),
        editor,
        store,
        safety,
        Actor::human("operator"),
        current.clone(),
    )
    .unwrap()
}

fn point(time_us: u64, value: f64) -> Event {
    Event::Value(
        "xcp:obs_rpm".into(),
        Point {
            time_us,
            value,
            raw: Raw::Daq(value),
        },
    )
}

fn measured(run: &mut Run<'_>) {
    for (time, value) in [(1, 1.), (8, 4.), (10, 1.), (40, 2.), (49, 3.)] {
        assert_eq!(
            run.observe(Some(&point(time, value))).unwrap(),
            Phase::Trigger
        );
    }
    assert_eq!(run.observe(Some(&point(50, 3.))).unwrap(), Phase::Measure);
    assert_eq!(run.observe(Some(&point(51, 5.))).unwrap(), Phase::Measure);
    assert_eq!(run.observe(Some(&point(52, 7.))).unwrap(), Phase::Approval);
    assert_eq!(run.means(), (Some(6.), None));
}

fn confirm(run: &mut Run<'_>) {
    let id = run.propose().unwrap().operation;
    let mut safety = run.safety.lock().unwrap();
    assert!(
        safety
            .confirm(&Actor::ai("mcp"), id, evidence::now_ms())
            .is_err()
    );
    safety
        .confirm(&Actor::human("operator"), id, evidence::now_ms())
        .unwrap();
}

async fn next_window(run: &mut Run<'_>, port: u16, until: Phase) {
    let mut feed = crate::subscribe_segmented(port, vec![]);
    tokio::time::timeout(Duration::from_secs(5), async {
        while run.phase() != until {
            let event = feed.recv().await.expect("实时观测提前结束");
            run.observe(event.as_ref()).unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn same_template_on_two_independent_demo_ecus_persists_results_and_one_write_each() {
    let mut t = template();
    t.trigger = Range {
        low: 700.,
        high: 6100.,
    };
    t.acceptance = t.trigger;
    t.max_gap_us = 1_000_000;
    let mut tasks = std::collections::BTreeSet::new();
    for _ in 0..2 {
        let demo = Demo::start().await;
        let store = Store::open(&demo.dir).unwrap();
        let mut editor = demo.editor().await;
        let current = inputs_for(&editor);
        let gate = safety();
        let mut trial = Run::start(
            t.clone(),
            &mut editor,
            &store,
            &gate,
            Actor::human("desktop"),
            current.clone(),
        )
        .unwrap();
        next_window(&mut trial, demo.port, Phase::Approval).await;
        confirm(&mut trial);
        trial
            .execute(async { Some(current.clone()) })
            .await
            .unwrap();
        assert_eq!(trial.phase(), Phase::Judge);
        assert_eq!(trial.write_state(), WriteState::Committed);
        next_window(&mut trial, demo.port, Phase::Evaluated(true)).await;
        assert!(
            trial
                .execute(async { Some(current.clone()) })
                .await
                .is_err()
        );
        assert!(store.pending().unwrap().is_none());
        let task = trial.task().to_owned();
        assert!(tasks.insert(task.clone()));
        let path = demo.dir.join("evidence");
        trial
            .archive(ExperimentInfo::new("demo", "rpm", "batch"), &path)
            .unwrap();
        assert!(ExperimentArchive::verify(&path).unwrap().integrity_ok());
        let reopened = ExperimentArchive::open(&path).unwrap();
        let report: serde_json::Value =
            serde_json::from_slice(&reopened.file("report/workflow.json").unwrap().bytes).unwrap();
        assert_eq!(report["template_sha256"], t.fingerprint().unwrap());
        assert_eq!(report["template"]["revision"], 3);
        assert_eq!(report["template"]["acceptance"]["high"], 6100.);
        assert_eq!(report["outcome"]["evaluated"], true);
        assert_eq!(report["task"], task);
        assert!(
            t.acceptance
                .contains(report["after_mean"].as_f64().unwrap())
        );
        assert!(reopened.file("report/comparison.svg").is_some());
        assert!(reopened.file("report/report.csv").is_some());
        assert_eq!(reopened.events.len(), trial.steps().len());
        let phases: Vec<_> = trial.steps().iter().map(|s| s.phase.clone()).collect();
        drop(trial);
        drop(store);
        let store = Store::open(&demo.dir).unwrap();
        let page = store
            .history()
            .page(openape_proto::TaskQuery { task, before: 0 })
            .await
            .unwrap();
        assert!(!page.history_loss);
        assert!(page.events.iter().all(|e| !e.incomplete));
        assert!(page.events.iter().rev().map(|e| &e.phase).eq(phases.iter()));
        assert_eq!(
            phases,
            [
                "received",
                "triggered",
                "measured",
                "intent_shown",
                "authorized",
                "execute",
                "readback",
                "measure_after",
                "done"
            ]
        );
        editor.run(Action::Read("cal_kp".into())).await.unwrap();
        assert_eq!(editor.draft("cal_kp").unwrap().1, [2.5]);
        editor.run(Action::Release).await.unwrap();
        assert_eq!(demo.audits().await, 1);
        drop(store);
        demo.stop().await;
    }
}

#[tokio::test]
async fn denied_expired_disconnected_or_taken_over_never_send_a_batch() {
    let demo = Demo::start().await;
    let store = Store::open(&demo.dir).unwrap();
    let mut editor = demo.editor().await;
    let current = inputs_for(&editor);
    for reason in [
        Stop::Timeout,
        Stop::Denied,
        Stop::Disconnected,
        Stop::Takeover,
        Stop::InvalidInput,
    ] {
        let gate = safety();
        let mut trial = run(&mut editor, &store, &gate);
        measured(&mut trial);
        if reason == Stop::Denied {
            let op = trial.propose().unwrap().operation;
            gate.lock()
                .unwrap()
                .reject(&Actor::human("operator"), op, evidence::now_ms())
                .unwrap();
        } else {
            confirm(&mut trial);
        }
        let control = trial.control();
        if reason == Stop::Timeout {
            trial.deadline = Instant::now()
        }
        let recheck = async {
            let mut b = current.clone();
            match reason {
                Stop::Takeover => control.stop(Stop::Takeover),
                Stop::Disconnected => return None,
                Stop::InvalidInput => b.binding.generation.epoch += 1,
                _ => {}
            }
            Some(b)
        };
        assert!(trial.execute(recheck).await.is_err());
        assert_eq!(trial.phase(), Phase::Halted(reason));
        assert_eq!(trial.write_state(), WriteState::NotSent);
        assert!(
            trial
                .execute(async { Some(current.clone()) })
                .await
                .is_err()
        );
        assert!(store.pending().unwrap().is_none());
    }
    let gate = safety();
    {
        let mut trial = run(&mut editor, &store, &gate);
        trial.deadline = Instant::now();
        assert!(trial.observe(Some(&point(1, 2.))).is_err());
        assert_eq!(trial.phase(), Phase::Halted(Stop::Timeout));
    }
    {
        let mut trial = run(&mut editor, &store, &gate);
        measured(&mut trial);
        assert!(
            trial
                .execute(async { Some(current.clone()) })
                .await
                .is_err()
        );
        assert_eq!(trial.phase(), Phase::Halted(Stop::Denied));
    }
    assert_eq!(demo.audits().await, 0);
    editor.run(Action::Release).await.unwrap();
    drop(store);
    demo.stop().await;
}

// 在真实编辑器发出请求后的第一个挂起点截获 future，避免用睡眠猜测发送时刻。
async fn dispatch_once<F: Future>(mut future: std::pin::Pin<&mut F>, store: &Store) {
    use std::task::Poll;
    std::future::poll_fn(|cx| {
        assert!(
            future.as_mut().poll(cx).is_pending(),
            "未进入可核查的发送点"
        );
        if store.pending().unwrap().is_some() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await
}

#[tokio::test]
async fn cancelled_after_dispatch_is_quarantined_even_after_reopen() {
    let demo = Demo::start().await;
    let store = Store::open(&demo.dir).unwrap();
    let mut editor = demo.editor().await;
    let current = inputs_for(&editor);
    let gate = safety();
    let mut trial = run(&mut editor, &store, &gate);
    measured(&mut trial);
    confirm(&mut trial);
    let mut send = Box::pin(trial.execute(async { Some(current.clone()) }));
    dispatch_once(send.as_mut(), &store).await;
    let pending = store.pending().unwrap().unwrap();
    drop(send);
    assert_eq!(trial.task(), pending.task);
    assert_eq!(trial.write_state(), WriteState::Unknown);
    assert_eq!(trial.phase(), Phase::Halted(Stop::Unknown));
    assert_eq!(trial.steps().last().unwrap().phase, "unknown");
    assert_eq!(
        gate.lock().unwrap().unresolved_current(),
        Some(OperationId::new(pending.operation))
    );
    assert!(
        trial
            .execute(async { Some(current.clone()) })
            .await
            .is_err()
    );
    drop(trial);
    drop(store);
    let store = Store::open(&demo.dir).unwrap();
    assert_eq!(store.pending().unwrap(), Some(pending));
    assert!(matches!(
        Run::start(
            template(),
            &mut editor,
            &store,
            &gate,
            Actor::human("operator"),
            current.clone()
        ),
        Err(Error::Quarantined)
    ));
    editor.run(Action::Release).await.unwrap();
    assert!(demo.audits().await <= 1);
    drop(store);
    demo.stop().await;
}

#[tokio::test]
async fn takeover_after_send_drains_receipt_and_stops_without_another_write() {
    let demo = Demo::start().await;
    let store = Store::open(&demo.dir).unwrap();
    let mut editor = demo.editor().await;
    let current = inputs_for(&editor);
    let gate = safety();
    let mut trial = run(&mut editor, &store, &gate);
    measured(&mut trial);
    confirm(&mut trial);
    let control = trial.control();
    let mut send = Box::pin(trial.execute(async { Some(current.clone()) }));
    dispatch_once(send.as_mut(), &store).await;
    control.stop(Stop::Takeover);
    gate.lock()
        .unwrap()
        .takeover(&Actor::human("operator"), evidence::now_ms())
        .unwrap();
    assert!(matches!(send.await, Err(Error::Stopped(Stop::Takeover))));
    assert_eq!(trial.write_state(), WriteState::Committed);
    assert_eq!(trial.phase(), Phase::Halted(Stop::Takeover));
    assert!(
        trial
            .execute(async { Some(current.clone()) })
            .await
            .is_err()
    );
    assert!(store.pending().unwrap().is_none());
    drop(trial);
    editor.run(Action::Release).await.unwrap();
    assert_eq!(demo.audits().await, 1);
    drop(store);
    demo.stop().await;
}

#[tokio::test]
async fn script_output_version_is_pinned_and_non_finite_or_segmented_samples_close_run() {
    let demo = Demo::start().await;
    let store = Store::open(&demo.dir).unwrap();
    let mut editor = demo.editor().await;
    let current = inputs_for(&editor);
    let gate = safety();
    let digest = crate::portable::sha256_hex(b"return {}");
    let version = ScriptVersion {
        source_digest: digest.clone(),
        generation: 1,
        instance: "demo".into(),
        epoch: Some(2),
        revision: 3,
        artifact_digest: digest.clone(),
        mapping_digest: digest.clone(),
    };
    let t = Template {
        script: Some(ScriptPin::from_version(&version, "xcp:obs_rpm", 0).unwrap()),
        ..template()
    };
    {
        let mut trial = Run::start(
            t.clone(),
            &mut editor,
            &store,
            &gate,
            Actor::human("operator"),
            LiveInputs {
                script: Some(version.clone()),
                ..current.clone()
            },
        )
        .unwrap();
        assert_eq!(trial.observe(Some(&point(1, 2.))).unwrap(), Phase::Trigger);
        for (time, value) in [(10, 2.), (20, 2.), (21, 4.), (22, 8.)] {
            trial
                .observe_script(&version, &t.signal, time, value)
                .unwrap();
        }
        assert_eq!(trial.means().0, Some(6.));
        let changed = ScriptVersion {
            generation: 2,
            ..version.clone()
        };
        assert!(trial.observe_script(&changed, &t.signal, 23, 1.).is_err());
        assert_eq!(trial.phase(), Phase::Halted(Stop::InvalidInput));
    }
    for event in [
        None,
        Some(Event::End),
        Some(Event::Failed("private".into())),
        Some(point(30, f64::NAN)),
        Some(point(1, 1.)),
    ] {
        let mut trial = run(&mut editor, &store, &gate);
        trial.observe(Some(&point(1, 2.))).unwrap();
        assert!(trial.observe(event.as_ref()).is_err());
        assert!(
            trial
                .execute(async { Some(current.clone()) })
                .await
                .is_err()
        );
        assert!(!trial.report().unwrap().to_string().contains("private"));
    }
    assert_eq!(demo.audits().await, 0);
    editor.run(Action::Release).await.unwrap();
    drop(store);
    demo.stop().await;
}

#[tokio::test]
async fn threshold_failure_is_distinct_from_transaction_failure_and_cannot_replay() {
    let demo = Demo::start().await;
    let store = Store::open(&demo.dir).unwrap();
    let gate = safety();
    let mut editor = Editor::for_mcp(demo.port);
    editor.acquire_workflow().await.unwrap();
    editor.run(Action::Read("cal_kp".into())).await.unwrap();
    let current = inputs_for(&editor);
    let mut trial = Run::start(
        template(),
        &mut editor,
        &store,
        &gate,
        Actor::ai("mcp"),
        current.clone(),
    )
    .unwrap();
    measured(&mut trial);
    confirm(&mut trial);
    assert_eq!(
        trial
            .execute(async { Some(current.clone()) })
            .await
            .unwrap(),
        WriteState::Committed
    );
    assert_eq!(trial.observe(Some(&point(60, 19.))).unwrap(), Phase::Judge);
    assert_eq!(
        trial.observe(Some(&point(70, 23.))).unwrap(),
        Phase::Evaluated(false)
    );
    assert_eq!(trial.means(), (Some(6.), Some(21.)));
    let report = trial.report().unwrap();
    assert_eq!(report["write"], "committed");
    assert_eq!(report["outcome"]["evaluated"], false);
    assert_eq!(trial.steps().last().unwrap().phase, "failed");
    assert!(!report.to_string().contains("00002040"));
    assert!(!trial.local_receipt().unwrap().is_empty());
    assert!(
        trial
            .execute(async { Some(current.clone()) })
            .await
            .is_err()
    );
    drop(trial);
    assert_eq!(demo.audits().await, 1);
    editor.run(Action::Release).await.unwrap();
    drop(store);
    demo.stop().await;
}

#[tokio::test]
async fn approval_cannot_follow_a_project_or_script_replacement() {
    let demo = Demo::start().await;
    let store = Store::open(&demo.dir).unwrap();
    let mut editor = demo.editor().await;
    let current = inputs_for(&editor);
    let gate = safety();
    let digest = crate::portable::sha256_hex(b"return {}");
    let script = ScriptVersion {
        source_digest: digest.clone(),
        generation: 1,
        instance: "demo".into(),
        epoch: Some(2),
        revision: 3,
        artifact_digest: digest.clone(),
        mapping_digest: digest.clone(),
    };
    let inputs = LiveInputs {
        script: Some(script.clone()),
        ..current.clone()
    };
    let t = Template {
        script: Some(ScriptPin::from_version(&script, "xcp:obs_rpm", 0).unwrap()),
        ..template()
    };
    for changed in [
        LiveInputs {
            project_version: "demo-v2".into(),
            ..inputs.clone()
        },
        LiveInputs {
            script: Some(ScriptVersion {
                revision: 2,
                ..script.clone()
            }),
            ..inputs.clone()
        },
        current.clone(),
    ] {
        let mut trial = Run::start(
            t.clone(),
            &mut editor,
            &store,
            &gate,
            Actor::human("operator"),
            inputs.clone(),
        )
        .unwrap();
        for (time, value) in [(10, 2.), (20, 2.), (21, 4.), (22, 8.)] {
            trial
                .observe_script(&script, &t.signal, time, value)
                .unwrap();
        }
        confirm(&mut trial);
        assert!(matches!(
            trial.execute(async { Some(changed) }).await,
            Err(Error::Stopped(Stop::InvalidInput))
        ));
        assert_eq!(trial.write_state(), WriteState::NotSent);
    }
    assert_eq!(demo.audits().await, 0);
    editor.run(Action::Release).await.unwrap();
    drop(store);
    demo.stop().await;
}

#[tokio::test]
async fn same_name_new_session_or_wrong_origin_cannot_reuse_old_approval_context() {
    let demo = Demo::start().await;
    let store = Store::open(&demo.dir).unwrap();
    let gate = safety();
    let mut editor = demo.editor().await;
    let previous = inputs_for(&editor);
    editor.run(Action::Release).await.unwrap();
    let mut editor = demo.editor().await;
    let current = inputs_for(&editor);
    assert_ne!(previous.binding.write_owner, current.binding.write_owner);
    for (actor, inputs) in [
        (Actor::human("desktop"), previous),
        (Actor::ai("mcp"), current),
    ] {
        assert!(matches!(
            Run::start(template(), &mut editor, &store, &gate, actor, inputs),
            Err(Error::Baseline)
        ));
    }
    {
        let mut trial = run(&mut editor, &store, &gate);
        trial.observe(Some(&point(1, 2.))).unwrap();
        assert!(matches!(
            trial.observe(Some(&point(5_000_001, 2.))),
            Err(Error::Stopped(Stop::Timeout))
        ));
    }
    {
        let mut trial = run(&mut editor, &store, &gate);
        measured(&mut trial);
        confirm(&mut trial);
        let current = inputs_for(trial.editor.as_deref().unwrap());
        let result = trial
            .execute(async {
                gate.lock()
                    .unwrap()
                    .takeover(&Actor::human("operator"), evidence::now_ms())
                    .unwrap();
                Some(current)
            })
            .await;
        assert!(result.is_err());
        assert_eq!(trial.write_state(), WriteState::NotSent);
        assert!(store.pending().unwrap().is_none());
    }
    editor.run(Action::Release).await.unwrap();
    assert_eq!(demo.audits().await, 0);
    drop(store);
    demo.stop().await;
}
mod approval;
mod demo_args;
mod lease_pair;
mod original_bytes;
mod runner_cases;
