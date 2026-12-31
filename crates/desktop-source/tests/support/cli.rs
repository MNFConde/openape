use serde_json::Value;
use std::{ffi::OsString, sync::OnceLock};

pub(super) fn cli() -> OsString {
    static CLI: OnceLock<OsString> = OnceLock::new();
    CLI.get_or_init(|| {
        std::env::var_os("OPENAPE_TEST_CLI").unwrap_or_else(|| {
            // 候选验收只执行包内 CLI。单独运行此 crate 时 Cargo 不会自动构建其他包的二进制。
            let output = std::process::Command::new(env!("CARGO"))
                .args([
                    "build",
                    "--locked",
                    "-p",
                    "openape-cli",
                    "--bin",
                    "openape",
                    "--message-format=json-render-diagnostics",
                ])
                .output()
                .expect("构建 CLI");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find_map(|row| {
                    (row["target"]["name"] == "openape")
                        .then(|| row["executable"].as_str().map(OsString::from))
                        .flatten()
                })
                .expect("CLI 构建产物")
        })
    })
    .clone()
}
