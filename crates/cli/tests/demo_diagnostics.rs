//! 用真实演示服务验证 CLI 诊断和读回，避免依赖 vcan。
#![allow(clippy::expect_used)]
use clap::Parser;
use openape_cli::commands::*;
use openape_daemon::{boot, server};
use openape_diag::Metrics;
use std::{path::Path, sync::Arc};

#[tokio::test]
async fn doctor_reports_independent_failures_without_contacting_hardware() {
    let checks = doctor(DoctorOptions {
        channel: None,
        elf: Some(Path::new("nonexistent.elf")),
        a2l: None,
        daemon: Some("http://["),
        connect: true,
    })
    .await;
    let discovery = if openape_assembly::backend::default_backend().supports_enumeration() {
        "pass"
    } else {
        assert!(checks[0].detail.contains("--channel"));
        "skip"
    };
    assert_eq!(
        checks.iter().map(|c| c.outcome).collect::<Vec<_>>(),
        [discovery, "skip", "skip", "fail", "fail"]
    );
    let human = render_doctor(false, &checks).expect("文本");
    assert!(human.contains("[skip] xcp") && human.contains("[fail] daemon"));
    let json: serde_json::Value =
        serde_json::from_str(&render_doctor(true, &checks).expect("报告")).expect("JSON");
    assert_eq!(json[3]["name"], "source");
    assert_eq!(json[4]["outcome"], "fail");
}

#[tokio::test]
async fn demo_diagnostics_and_memory_read_agree_on_the_active_channel() {
    let dir = std::env::temp_dir().join(format!("openape-cli-diagnostics-{}", std::process::id()));
    let args = boot::Args::parse_from([
        "openaped",
        "--demo",
        "--state-dir",
        dir.to_str().expect("路径"),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("演示模式");
    let app = server::build_router(state, &dir);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("监听");
    let url = format!("http://{}", listener.local_addr().expect("地址"));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.expect("演示服务") });
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let checks = doctor(DoctorOptions {
        channel: None,
        elf: Some(&root.join("elf/test.elf")),
        a2l: Some(&root.join("a2l/elf-export-golden.a2l")),
        daemon: Some(&url),
        connect: false,
    })
    .await;
    assert_eq!(checks[3].outcome, "pass", "{}", checks[3].detail);
    assert!(checks[4].detail.contains("已接管通道"));
    let bus = probe_bus_via(&url, None, true).await.expect("枚举");
    assert!(bus.contains("channels"));
    assert!(probe_xcp_via(&url, "unknown", false).await.is_err());
    assert!(
        probe_xcp_via(&url, "demo", false)
            .await
            .expect("连接")
            .contains("demo")
    );
    assert!(read_via(&url, 0x2090, 0, true).await.is_err());
    let data: serde_json::Value =
        serde_json::from_str(&read_via(&url, 0x2090, 4, true).await.expect("读取")).expect("JSON");
    assert_eq!(data["data_hex"], "00 00 c0 3f");
    assert_eq!(data["channel"], "demo");
    task.abort();
    let _ = task.await;
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn session_guide_matches_packaged_file_without_contacting_daemon() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_openape"))
        .args(["--via-daemon=http://127.0.0.1:1", "session", "--guide"])
        .output()
        .expect("启动随包命令");
    assert!(output.status.success());
    assert_eq!(output.stdout, include_bytes!("../SKILL.md").as_slice());
}
