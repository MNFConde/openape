//! 本机只读探测工具的 MCP 边界与脱敏回归。
#![allow(clippy::expect_used)]

use serde_json::{Value, json};
use std::{
    io::{BufRead, Write},
    process::{Command, Stdio},
};

#[test]
fn local_probe_tools_are_strict_and_read_only() {
    let samples: Value =
        serde_json::from_str(&openape_cli::script::samples()).expect("samples JSON");
    let source = samples["vector_script"]
        .as_str()
        .expect("vector_script")
        .to_owned();
    let mut process = Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("MCP");
    let mut stdin = process.stdin.take().expect("stdin");
    for request in [
        json!({"id":1,"method":"tools/list"}),
        json!({"id":2,"method":"tools/call","params":{"name":"script_probe","arguments":{"source":source}}}),
        json!({"id":3,"method":"tools/call","params":{"name":"script_probe","arguments":{"path":"/tmp/private-script.lua"}}}),
        json!({"id":4,"method":"tools/call","params":{"name":"diagnostics_doctor","arguments":{}}}),
        json!({"id":5,"method":"tools/call","params":{"name":"diagnostics_doctor","arguments":{"connect":true}}}),
    ] {
        writeln!(stdin, "{request}").expect("下发");
    }
    drop(stdin);
    let output = process.wait_with_output().expect("结束");
    assert!(output.status.success());
    let rows: Vec<Value> = output
        .stdout
        .lines()
        .map(|line| serde_json::from_str(&line.expect("输出")).expect("JSON"))
        .collect();
    assert_eq!(rows.len(), 5);

    let tools = rows[0]["result"]["tools"].as_array().expect("工具列表");
    for name in ["script_probe", "diagnostics_doctor"] {
        assert_eq!(tools.iter().filter(|tool| tool["name"] == name).count(), 1);
    }
    let script_probe = tools
        .iter()
        .find(|tool| tool["name"] == "script_probe")
        .expect("script_probe");
    assert_eq!(
        script_probe["inputSchema"],
        json!({
            "type":"object",
            "properties":{"source":{"type":"string","minLength":1,"maxLength":262144}},
            "required":["source"],
            "additionalProperties":false
        })
    );
    let doctor = tools
        .iter()
        .find(|tool| tool["name"] == "diagnostics_doctor")
        .expect("diagnostics_doctor");
    assert_eq!(
        doctor["inputSchema"],
        json!({"type":"object","properties":{},"additionalProperties":false})
    );

    let probed: Value = serde_json::from_str(
        rows[1]["result"]["content"][0]["text"]
            .as_str()
            .expect("probe text"),
    )
    .expect("probe JSON");
    assert_eq!(probed["ok"], true);
    assert!(probed["capabilities"].is_object());
    assert!(probed["limits"].is_object());
    assert!(
        probed["engine"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(!rows[1].to_string().contains("/tmp/"));

    assert_eq!(rows[2]["result"]["isError"], true);
    assert_eq!(
        rows[2]["result"]["structuredContent"]["mcp_code"],
        "MCP_ARGUMENT"
    );
    assert!(!rows[2].to_string().contains("private-script"));

    let doctor: Value = serde_json::from_str(
        rows[3]["result"]["content"][0]["text"]
            .as_str()
            .expect("doctor text"),
    )
    .expect("doctor JSON");
    assert_eq!(doctor["schema_version"], 1);
    assert_eq!(doctor["kind"], "diagnostics_doctor");
    assert_eq!(doctor["read_only"], true);
    let checks = doctor["checks"].as_array().expect("checks");
    assert_eq!(checks.len(), 5);
    for check in checks {
        let detail = check["detail"].as_str().expect("detail");
        assert!(!detail.contains('/'));
        assert!(!detail.contains('\\'));
        assert!(!detail.contains("://"));
    }

    assert_eq!(rows[4]["result"]["isError"], true);
    assert_eq!(
        rows[4]["result"]["structuredContent"]["mcp_code"],
        "MCP_ARGUMENT"
    );
}
