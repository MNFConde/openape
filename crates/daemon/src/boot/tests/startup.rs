use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing_subscriber::{Layer, prelude::*};

struct Warnings(Arc<AtomicUsize>);
impl<S: tracing::Subscriber> Layer<S> for Warnings {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if *event.metadata().level() == tracing::Level::WARN {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[tokio::test]
async fn explicit_backend_accepts_idle_and_blocks_incompatible_config_before_open() {
    let args = Args::try_parse_from(["openaped", "--backend", "zlg"]).unwrap();
    let registry = Arc::new(SourceRegistry::new(openape_session::fresh_instance_id()));
    let metrics = Arc::new(Metrics::new());
    let idle = open_link(
        &args,
        None,
        &BootConfig::default(),
        metrics.clone(),
        registry.clone(),
        None,
    )
    .await
    .unwrap();
    assert!(idle.link().await.session().is_none());
    let config = BootConfig::from_toml("schema_version = 2\nreplay = \"missing.asc\"\n").unwrap();
    let Err(error) = open_link(&args, None, &config, metrics, registry, None).await else {
        panic!("不允许显式硬件后端接管回放")
    };
    assert!(error.message().contains("显式后端与非硬件连接冲突"));
}

#[tokio::test]
async fn partial_project_keeps_visible_variables_but_reports_conflict() {
    for invalid in [false, true] {
        let dir = tempdir(&format!("partial-{}", getrandom::u64().unwrap()));
        let mut args = Args::try_parse_from(["openaped"]).unwrap();
        args.state_dir = Some(dir.clone());
        args.elf = Some(demo::ELF_FIXTURE.into());
        args.a2l = invalid.then(|| dir.join("missing.a2l"));
        let state = build_state(&args, Arc::new(Metrics::new())).await.unwrap();
        let project = state.project.read().await;
        let loaded = project.as_ref().unwrap();
        assert!(!loaded.list.variables.is_empty());
        assert_eq!(loaded.valid, !invalid);
        assert_eq!(
            state
                .faults()
                .iter()
                .any(|e| e.message.contains("工程为空、解析失败或结构冲突")),
            invalid
        );
        drop(project);
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn guessed_profile_warns_without_marking_verified_profile_as_suspect() {
    let dir = tempdir(&format!("quirk-warning-{}", getrandom::u64().unwrap()));
    let file = dir.join("ecu.toml");
    let warnings = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(Warnings(warnings.clone()));
    tracing::subscriber::with_default(subscriber, || {
        for (status, expected) in [("verified", 0), ("guessed", 1)] {
            std::fs::write(
                &file,
                format!("status = \"{status}\"\nsource = \"bench-log-9\"\npage_echo = \"short\"\n"),
            )
            .unwrap();
            configured_quirks(Some(&file)).unwrap();
            assert_eq!(warnings.load(Ordering::Relaxed), expected);
        }
    });
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn one_out_of_bounds_frame_is_already_a_warning() {
    let warnings = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(Warnings(warnings.clone()));
    tracing::subscriber::with_default(subscriber, || {
        demo::report_dropped(0);
        assert_eq!(warnings.load(Ordering::Relaxed), 0);
        demo::report_dropped(1);
        assert_eq!(warnings.load(Ordering::Relaxed), 1);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boot_entry_links_for_missing_and_empty_state_dirs() {
    for existing in [false, true] {
        let root = tempdir(&format!("state-dir-{}", getrandom::u64().unwrap()));
        let state_dir = root.join("state");
        assert!(crate::interaction::InteractionState::pending(&state_dir).is_err());
        if existing {
            std::fs::create_dir(&state_dir).expect("创建空状态目录");
        }
        let args = Args::parse_from([
            "openaped",
            "--demo",
            "--state-dir",
            state_dir.to_str().expect("路径可转"),
        ]);
        let state = build_state(&args, Arc::new(Metrics::new()))
            .await
            .expect("无接管登记时应正常建链");
        assert!(
            state.link().await.session().is_some(),
            "状态目录 existing={existing} 且无接管登记时仍应建链"
        );
        assert!(state_dir.is_dir(), "启动后应创建状态目录");
        drop(state);
        std::fs::remove_dir_all(root).expect("清理");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dangling_pending_blocks_boot_before_device_link() {
    let root = tempdir(&format!("pending-link-{}", getrandom::u64().unwrap()));
    let state_dir = root.join("state");
    std::fs::create_dir(&state_dir).expect("创建状态目录");
    let pending = state_dir.join("takeover.pending");
    std::os::unix::fs::symlink("missing", &pending).expect("创建悬空接管登记");
    let args = Args::parse_from([
        "openaped",
        "--demo",
        "--state-dir",
        state_dir.to_str().expect("路径可转"),
    ]);
    let state = build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("隔离启动应成功");
    assert!(
        state.link().await.session().is_none(),
        "悬空 pending 也是未闭合登记，生产入口不得先建链"
    );
    assert_eq!(
        state.interaction.check().unwrap_err().code(),
        tonic::Code::FailedPrecondition,
        "隔离状态必须拒绝主动操作"
    );
    assert!(state.link().await.capture().is_none());
    assert!(
        pending
            .symlink_metadata()
            .expect("登记仍在")
            .file_type()
            .is_symlink()
    );
    drop(state);
    std::fs::remove_dir_all(root).expect("清理");
}
