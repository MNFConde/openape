//! 不依赖设备的真实 CLI、daemon 与工程重载回归。
#![allow(clippy::expect_used)]
use clap::Parser;
use openape_daemon::{boot, server};
use openape_diag::Metrics;
use std::sync::Arc;

#[tokio::test]
async fn project_reload_is_atomic_and_lists_both_roles() {
    let root = std::env::temp_dir().join(format!("openape-project-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("测试目录");
    let path = root.join("test.a2l");
    let text = include_str!("../../../fixtures/a2l/elf-export-golden.a2l");
    std::fs::write(&path, text).expect("测试文件");
    let args = boot::Args::parse_from([
        "openaped",
        "--a2l",
        path.to_str().expect("路径"),
        "--state-dir",
        root.to_str().expect("目录"),
    ]);
    let state = boot::build_state(&args, Arc::new(Metrics::new()))
        .await
        .expect("启动");
    let app = server::build_router(state, &root.join("missing"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定");
    let url = format!("http://{}", listener.local_addr().expect("地址"));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("启动") });
    let run = |args: &[&str]| {
        let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_openape"));
        cmd.arg(format!("--via-daemon={url}"))
            .arg("project")
            .args(args);
        cmd
    };
    std::fs::write(&path, text.replace("cal_folded", "updated_sample")).expect("更新工程");
    let output = run(&["--reload", "--json"]).output().await.expect("CLI");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert!(
        value["measurements"]["items"]
            .as_array()
            .expect("观测量")
            .iter()
            .any(|v| v["id"] == "xcp:updated_sample")
    );
    assert!(
        value["characteristics"]["items"]
            .as_array()
            .expect("标定量")
            .iter()
            .any(|v| v["name"] == "cal_axis_x")
    );
    std::fs::write(&path, "bad").expect("损坏文件");
    assert!(
        !run(&["--reload"])
            .output()
            .await
            .expect("拒绝")
            .status
            .success()
    );
    let report = run(&[]).output().await.expect("读旧快照");
    assert!(String::from_utf8_lossy(&report.stdout).contains("updated_sample"));
    let mut clients = openape_cli::commands::connect_daemon(&url)
        .await
        .expect("客户端");
    let faults = clients
        .project
        .list_faults(openape_proto::Empty {})
        .await
        .expect("故障列表")
        .into_inner()
        .faults;
    assert_eq!(faults.len(), 1);
    let snapshot = clients
        .project
        .list_variables(openape_proto::Empty {})
        .await
        .expect("旧清单")
        .into_inner();
    assert!(
        snapshot
            .variables
            .iter()
            .any(|v| v.symbol == "updated_sample")
    );
    server.abort();
    let _ = server.await;
    std::fs::remove_dir_all(root).expect("清理");
}
