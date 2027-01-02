//! 从标准输入到桌面本地传输的真实进程契约。
#![allow(clippy::expect_used)]
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::{Command, Stdio},
    time::Duration,
};

#[test]
fn assisted_tools_validate_before_sending_and_ignore_notifications() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听");
    let mut process = Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("端口").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("MCP");
    let mut stdin = process.stdin.take().expect("stdin");
    let args = json!({"symbol":"cal_kp","expected":1.5,"value":2.5});
    let too_many_channels = (0..65)
        .map(|index| format!("c{index}=d{index}"))
        .collect::<Vec<_>>()
        .join("\n");
    for request in [
        json!({"id":1,"method":"tools/list"}),
        json!({"method":"tools/call","params":{"name":"session_status"}}),
        json!({"id":2,"method":"tools/call","params":{"name":"calibration_write","arguments":{"symbol":"cal_kp","expected":1.5,"value":2.5,"approved":true}}}),
        json!({"id":3,"method":"tools/call","params":{"name":"session_status","arguments":{"extra":1}}}),
        json!({"id":4,"method":"tools/call","params":{"name":"calibration_write","arguments":{"symbol":"cal_kp","expected":1.5}}}),
        json!({"id":5,"method":"tools/call","params":{"name":"calibration_write","arguments":{"symbol":"cal_kp","expected":"1.5","value":2.5}}}),
        json!({"id":6,"method":"tools/call","params":{"name":"calibration_write","arguments":args}}),
        json!({"id":7,"method":"tools/call","params":{"name":"project_binding_preview","arguments":{"channels":""}}}),
        json!({"id":8,"method":"tools/call","params":{"name":"project_binding_preview","arguments":{"channels":too_many_channels,"objects":""}}}),
        json!({"id":9,"method":"tools/call","params":{"name":"project_binding_preview","arguments":{"channels":"A=B\nA=C","objects":""}}}),
        json!({"id":10,"method":"tools/call","params":{"name":"project_binding_preview","arguments":{"channels":"A=B\u{0}","objects":""}}}),
        json!({"id":11,"method":"tools/call","params":{"name":"project_binding_preview","arguments":{"channels":"","objects":"","path":"/private/file.openape"}}}),
    ] {
        writeln!(stdin, "{request}").expect("下发");
    }
    drop(stdin);
    listener.set_nonblocking(true).expect("非阻塞");
    let start = std::time::Instant::now();
    let mut socket = loop {
        if let Ok((socket, _)) = listener.accept() {
            break socket;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "未收到请求");
        std::thread::sleep(Duration::from_millis(10));
    };
    // Windows 会让接入的连接继承监听器的非阻塞状态。
    socket.set_nonblocking(false).expect("限时阻塞读写");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("限时");
    let mut line = String::new();
    BufReader::new(&socket).read_line(&mut line).expect("请求");
    assert_eq!(
        serde_json::from_str::<Value>(&line).expect("JSON"),
        json!({"name":"calibration_write","arguments":args})
    );
    let probe = "OPENAPE-CHECK 0123456789abcdef";
    writeln!(socket, "{probe}").expect("写前探测");
    line.clear();
    BufReader::new(&socket)
        .read_line(&mut line)
        .expect("写前回执");
    assert_eq!(line, format!("{probe}\n"));
    writeln!(socket, "{}", json!({"Err":"MCP_DENIED"})).expect("拒绝");
    drop(socket);
    drop(listener);
    let output = process.wait_with_output().expect("结束");
    assert!(output.status.success());
    let rows: Vec<Value> = output
        .stdout
        .lines()
        .map(|s| serde_json::from_str(&s.expect("输出")).expect("JSON"))
        .collect();
    assert_eq!(rows.len(), 11);
    let tools = rows[0]["result"]["tools"].as_array().expect("工具列表");
    for name in [
        "session_status",
        "calibration_write",
        "replay_analysis",
        "project_binding_preview",
    ] {
        assert_eq!(tools.iter().filter(|t| t["name"] == name).count(), 1);
    }
    let analysis = tools
        .iter()
        .find(|t| t["name"] == "replay_analysis")
        .expect("replay_analysis");
    assert_eq!(
        analysis["inputSchema"],
        json!({"type":"object","properties":{},"additionalProperties":false})
    );
    let session = tools
        .iter()
        .find(|t| t["name"] == "session_status")
        .expect("session_status");
    assert_eq!(
        session["inputSchema"],
        json!({"type":"object","properties":{},"additionalProperties":false})
    );
    let binding_preview = tools
        .iter()
        .find(|t| t["name"] == "project_binding_preview")
        .expect("project_binding_preview");
    assert_eq!(
        binding_preview["inputSchema"],
        json!({
            "type":"object",
            "properties":{
                "channels":{"type":"string","maxLength":16384},
                "objects":{"type":"string","maxLength":16384}
            },
            "required":["channels","objects"],
            "additionalProperties":false
        })
    );
    let write = tools
        .iter()
        .find(|t| t["name"] == "calibration_write")
        .expect("calibration_write");
    assert_eq!(
        write["inputSchema"],
        json!({
            "type":"object",
            "properties":{
                "symbol":{"type":"string"},
                "expected":{"type":"number"},
                "value":{"type":"number"}
            },
            "required":["symbol","expected","value"],
            "additionalProperties":false
        })
    );
    for row in &rows[1..5] {
        assert_eq!(row["result"]["isError"], true);
        let diagnostic = &row["result"]["structuredContent"];
        assert_eq!(diagnostic["mcp_code"], "MCP_ARGUMENT");
        assert_eq!(diagnostic["auto_retry_allowed"], false);
        assert_eq!(diagnostic["execution"], "rejected");
        assert!(
            row["result"]["content"][0]["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("MCP_ARGUMENT")),
            "{row}"
        );
    }
    assert_eq!(rows[5]["result"]["isError"], true);
    let denial = &rows[5]["result"]["structuredContent"];
    assert_eq!(denial["mcp_code"], "MCP_DENIED");
    assert_eq!(denial["auto_retry_allowed"], false);
    assert_eq!(denial["retry"]["kind"], "manual");
    assert_eq!(rows[5]["result"]["content"][0]["text"], "MCP_DENIED");
    for row in &rows[6..] {
        assert_eq!(row["result"]["isError"], true, "{row}");
        assert_eq!(
            row["result"]["structuredContent"]["mcp_code"],
            "MCP_ARGUMENT"
        );
        assert_eq!(
            row["result"]["structuredContent"]["auto_retry_allowed"],
            false
        );
        assert!(
            row["result"]["content"][0]["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("MCP_ARGUMENT")),
            "{row}"
        );
    }
}

#[test]
fn project_binding_preview_uses_check_and_preserves_read_only_json() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听");
    let mut process = Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("端口").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("MCP");
    let mut stdin = process.stdin.take().expect("stdin");
    let request = json!({
        "id":1,
        "method":"tools/call",
        "params":{
            "name":"project_binding_preview",
            "arguments":{"channels":"旧通道=本地采集","objects":""}
        }
    });
    writeln!(stdin, "{request}").expect("下发");
    drop(stdin);
    listener.set_nonblocking(true).expect("非阻塞");
    let start = std::time::Instant::now();
    let mut socket = loop {
        if let Ok((socket, _)) = listener.accept() {
            break socket;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "未收到请求");
        std::thread::sleep(Duration::from_millis(10));
    };
    socket.set_nonblocking(false).expect("限时阻塞读写");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("限时");
    let mut line = String::new();
    BufReader::new(&socket).read_line(&mut line).expect("请求");
    assert_eq!(
        serde_json::from_str::<Value>(&line).expect("JSON"),
        json!({
            "name":"project_binding_preview",
            "arguments":{"channels":"旧通道=本地采集","objects":""}
        })
    );
    let probe = "OPENAPE-CHECK 0123456789abcdef";
    writeln!(socket, "{probe}").expect("写前探测");
    line.clear();
    BufReader::new(&socket)
        .read_line(&mut line)
        .expect("写前回执");
    assert_eq!(line, format!("{probe}\n"));
    let payload = json!({
        "schema_version":1,
        "purpose":"signal-profile",
        "format_version":1,
        "package_sha256":"a".repeat(64),
        "complete":true,
        "summary":{"bound":0,"missing":0,"ambiguous":0,"incompatible":0},
        "entries":[]
    })
    .to_string();
    let response = serde_json::to_string(&Ok::<String, String>(payload.clone())).expect("回执");
    writeln!(socket, "{response}").expect("返回预览");
    drop(socket);
    drop(listener);
    let output = process.wait_with_output().expect("结束");
    assert!(output.status.success());
    let rows: Vec<Value> = output
        .stdout
        .lines()
        .map(|line| serde_json::from_str(&line.expect("输出")).expect("JSON"))
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["result"]["isError"], false);
    assert_eq!(rows[0]["result"]["content"][0]["text"], payload);
}

#[test]
fn calibration_tool_group_rejects_paths_and_overflows_without_echo() {
    let mut process = Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .env_remove("OPENAPE_ASSIST_PORT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("MCP");
    let mut stdin = process.stdin.take().expect("stdin");
    let private = "/private/calibration-secret";
    let dataset = json!({
        "mode": "with_a2l",
        "entries": [{"symbol": "cal_kp", "address": "0x00001000", "raw_hex": "00"}]
    });
    for request in [
        json!({"id": 1, "method": "tools/list"}),
        json!({"id": 2, "method": "tools/call", "params": {"name": "calibration_read_values", "arguments": {"symbols": [private]}}}),
        json!({"id": 3, "method": "tools/call", "params": {"name": "calibration_prepare", "arguments": {"path": private}}}),
        json!({"id": 4, "method": "tools/call", "params": {"name": "calibration_stage_preview", "arguments": {"edits": [{"symbol": "cal_kp", "values": [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]}]}}}),
        json!({"id": 5, "method": "tools/call", "params": {"name": "calibration_page_diff", "arguments": {"reference": 256, "working": 1}}}),
        json!({"id": 6, "method": "tools/call", "params": {"name": "calibration_dataset_diff", "arguments": {"left": dataset.clone(), "right": dataset.clone(), "path": private}}}),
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
    assert_eq!(rows.len(), 6);
    let tools = rows[0]["result"]["tools"].as_array().expect("工具列表");
    for name in [
        "calibration_read_values",
        "calibration_prepare",
        "calibration_stage_preview",
        "calibration_page_diff",
        "calibration_dataset_diff",
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("缺少工具 {name}"));
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert!(tool["inputSchema"]["properties"].get("path").is_none());
    }
    for row in &rows[1..] {
        assert_eq!(row["result"]["isError"], true, "{row}");
        assert_eq!(
            row["result"]["structuredContent"]["mcp_code"], "MCP_ARGUMENT",
            "{row}"
        );
        let text = row["result"]["content"][0]["text"]
            .as_str()
            .expect("错误文本");
        assert!(text.starts_with("MCP_ARGUMENT"), "{row}");
        assert!(!text.contains(private), "错误不得回显输入：{row}");
    }
}

#[test]
fn adapter_config_check_validates_schema_and_uses_check_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听");
    let mut process = Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("端口").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("MCP");
    let mut stdin = process.stdin.take().expect("stdin");
    let secret = "/home/alice/config token=TOPSECRET";
    let valid_toml = "schema_version = 2\n# password = TOPSECRET\n";
    let too_large = "x".repeat(65_537);
    for request in [
        json!({"id":1,"method":"tools/list"}),
        json!({"id":2,"method":"tools/call","params":{"name":"adapter_config_check","arguments":{"toml":""}}}),
        json!({"id":3,"method":"tools/call","params":{"name":"adapter_config_check","arguments":{"toml":"schema_version = 2\n","path":secret}}}),
        json!({"id":4,"method":"tools/call","params":{"name":"adapter_config_check","arguments":{"toml":format!("schema_version = 2\n\u{1b}{secret}")}}}),
        json!({"id":5,"method":"tools/call","params":{"name":"adapter_config_check","arguments":{"toml":too_large}}}),
        json!({"id":6,"method":"tools/call","params":{"name":"adapter_config_check","arguments":{"toml":valid_toml}}}),
    ] {
        writeln!(stdin, "{request}").expect("下发");
    }
    drop(stdin);
    listener.set_nonblocking(true).expect("非阻塞");
    let start = std::time::Instant::now();
    let mut socket = loop {
        if let Ok((socket, _)) = listener.accept() {
            break socket;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "未收到请求");
        std::thread::sleep(Duration::from_millis(10));
    };
    socket.set_nonblocking(false).expect("阻塞");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("限时");
    let mut line = String::new();
    BufReader::new(&socket).read_line(&mut line).expect("请求");
    assert_eq!(
        serde_json::from_str::<Value>(&line).expect("JSON"),
        json!({"name":"adapter_config_check","arguments":{"toml":valid_toml}})
    );
    let probe = "OPENAPE-CHECK 0123456789abcdef";
    writeln!(socket, "{probe}").expect("探测");
    line.clear();
    BufReader::new(&socket).read_line(&mut line).expect("回执");
    assert_eq!(line, format!("{probe}\n"));
    let payload = json!({
        "schema_version": 1,
        "capability": "adapter.config_check",
        "truncated": false,
        "redacted": false,
        "data": {"valid": true}
    })
    .to_string();
    writeln!(socket, "{}", json!({"Ok": payload})).expect("返回");
    drop(socket);
    drop(listener);
    let output = process.wait_with_output().expect("结束");
    assert!(output.status.success());
    let rows: Vec<Value> = output
        .stdout
        .lines()
        .map(|line| serde_json::from_str(&line.expect("输出")).expect("JSON"))
        .collect();
    assert_eq!(rows.len(), 6);
    let tools = rows[0]["result"]["tools"].as_array().expect("工具列表");
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool["name"] == "adapter_config_check")
            .count(),
        1
    );
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "adapter_config_check")
        .expect("adapter_config_check");
    assert_eq!(
        tool["inputSchema"],
        json!({
            "type": "object",
            "properties": {
                "toml": {"type": "string", "minLength": 1, "maxLength": 65536}
            },
            "required": ["toml"],
            "additionalProperties": false
        })
    );
    for row in &rows[1..5] {
        assert_eq!(row["result"]["isError"], true, "{row}");
        assert_eq!(
            row["result"]["structuredContent"]["mcp_code"], "MCP_ARGUMENT",
            "{row}"
        );
        assert_eq!(
            row["result"]["structuredContent"]["auto_retry_allowed"],
            false
        );
        let text = row["result"]["content"][0]["text"]
            .as_str()
            .expect("错误文本");
        assert!(text.starts_with("MCP_ARGUMENT"), "{row}");
        assert!(!text.contains(secret), "错误不得回显输入：{row}");
        assert!(!text.contains("TOPSECRET"), "错误不得回显输入：{row}");
    }
    assert_eq!(rows[5]["result"]["isError"], false);
    assert_eq!(rows[5]["result"]["content"][0]["text"], payload);
}

#[test]
fn project_descriptor_probe_rejects_paths_and_uses_check_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听");
    let mut process = Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("端口").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("MCP");
    let mut stdin = process.stdin.take().expect("stdin");
    let secret = "/home/alice/private-ecu.a2l";
    for request in [
        json!({"id":1,"method":"tools/list"}),
        json!({"id":2,"method":"tools/call","params":{"name":"project_descriptor_probe","arguments":{"path":secret}}}),
        json!({"id":3,"method":"tools/call","params":{"name":"project_descriptor_probe","arguments":{"elf":secret}}}),
        json!({"id":4,"method":"tools/call","params":{"name":"project_descriptor_probe","arguments":[]}}),
        json!({"id":5,"method":"tools/call","params":{"name":"project_descriptor_probe","arguments":{}}}),
    ] {
        writeln!(stdin, "{request}").expect("下发");
    }
    drop(stdin);
    listener.set_nonblocking(true).expect("非阻塞");
    let start = std::time::Instant::now();
    let mut socket = loop {
        if let Ok((socket, _)) = listener.accept() {
            break socket;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "未收到请求");
        std::thread::sleep(Duration::from_millis(10));
    };
    socket.set_nonblocking(false).expect("阻塞");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("限时");
    let mut line = String::new();
    BufReader::new(&socket).read_line(&mut line).expect("请求");
    assert_eq!(
        serde_json::from_str::<Value>(&line).expect("JSON"),
        json!({"name":"project_descriptor_probe","arguments":{}})
    );
    let probe = "OPENAPE-CHECK 0123456789abcdef";
    writeln!(socket, "{probe}").expect("探测");
    line.clear();
    BufReader::new(&socket).read_line(&mut line).expect("回执");
    assert_eq!(line, format!("{probe}\n"));
    let payload = json!({
        "schema_version": 1,
        "capability": "project.descriptor_probe",
        "truncated": false,
        "redacted": false,
        "data": {"read_only": true}
    })
    .to_string();
    writeln!(socket, "{}", json!({"Ok": payload})).expect("返回");
    drop(socket);
    drop(listener);
    let output = process.wait_with_output().expect("结束");
    assert!(output.status.success());
    let rows: Vec<Value> = output
        .stdout
        .lines()
        .map(|line| serde_json::from_str(&line.expect("输出")).expect("JSON"))
        .collect();
    assert_eq!(rows.len(), 5);
    let tools = rows[0]["result"]["tools"].as_array().expect("工具列表");
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool["name"] == "project_descriptor_probe")
            .count(),
        1
    );
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "project_descriptor_probe")
        .expect("project_descriptor_probe");
    assert_eq!(
        tool["inputSchema"],
        json!({"type":"object","properties":{},"additionalProperties":false})
    );
    for row in &rows[1..4] {
        assert_eq!(row["result"]["isError"], true, "{row}");
        assert_eq!(
            row["result"]["structuredContent"]["mcp_code"], "MCP_ARGUMENT",
            "{row}"
        );
        let text = row["result"]["content"][0]["text"]
            .as_str()
            .expect("错误文本");
        assert!(text.starts_with("MCP_ARGUMENT"), "{row}");
        assert!(!text.contains(secret), "错误不得回显路径：{row}");
    }
    assert_eq!(rows[4]["result"]["isError"], false);
    assert_eq!(rows[4]["result"]["content"][0]["text"], payload);
}

#[test]
fn memory_read_validates_bounds_and_uses_check_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听");
    let mut process = Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("端口").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("MCP");
    let mut stdin = process.stdin.take().expect("stdin");
    let private = "/private/memory-secret";
    for request in [
        json!({"id":1,"method":"tools/list"}),
        json!({"id":2,"method":"tools/call","params":{"name":"memory_read","arguments":{"address":private,"len":4}}}),
        json!({"id":3,"method":"tools/call","params":{"name":"memory_read","arguments":{"address":"0x100000000","len":4}}}),
        json!({"id":4,"method":"tools/call","params":{"name":"memory_read","arguments":{"address":"1000","len":4}}}),
        json!({"id":5,"method":"tools/call","params":{"name":"memory_read","arguments":{"address":"0x00001000","len":0}}}),
        json!({"id":6,"method":"tools/call","params":{"name":"memory_read","arguments":{"address":"0x00001000","len":257}}}),
        json!({"id":7,"method":"tools/call","params":{"name":"memory_read","arguments":{"address":"0x00001000","len":65536}}}),
        json!({"id":8,"method":"tools/call","params":{"name":"memory_read","arguments":{"address":"0xffffffff","len":2}}}),
        json!({"id":9,"method":"tools/call","params":{"name":"memory_read","arguments":{"address":"0x00001000","len":16,"path":private}}}),
        json!({"id":10,"method":"tools/call","params":{"name":"memory_read","arguments":{"address":"0X00001000","len":16}}}),
    ] {
        writeln!(stdin, "{request}").expect("下发");
    }
    drop(stdin);
    listener.set_nonblocking(true).expect("非阻塞");
    let start = std::time::Instant::now();
    let mut socket = loop {
        if let Ok((socket, _)) = listener.accept() {
            break socket;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "未收到请求");
        std::thread::sleep(Duration::from_millis(10));
    };
    socket.set_nonblocking(false).expect("限时阻塞读写");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("限时");
    let mut line = String::new();
    BufReader::new(&socket).read_line(&mut line).expect("请求");
    assert_eq!(
        serde_json::from_str::<Value>(&line).expect("JSON"),
        json!({"name":"memory_read","arguments":{"address":"0X00001000","len":16}})
    );
    let probe = "OPENAPE-CHECK 0123456789abcdef";
    writeln!(socket, "{probe}").expect("写前探测");
    line.clear();
    BufReader::new(&socket)
        .read_line(&mut line)
        .expect("写前回执");
    assert_eq!(line, format!("{probe}\n"));
    let payload = json!({
        "schema_version": 1,
        "capability": "memory.read",
        "truncated": false,
        "redacted": false,
        "data": {
            "channel": "vcan0",
            "address": "0x00001000",
            "len": 16,
            "data_hex": "00".repeat(16)
        }
    })
    .to_string();
    writeln!(socket, "{}", json!({"Ok": payload})).expect("返回内存");
    drop(socket);
    drop(listener);
    let output = process.wait_with_output().expect("结束");
    assert!(output.status.success());
    let rows: Vec<Value> = output
        .stdout
        .lines()
        .map(|line| serde_json::from_str(&line.expect("输出")).expect("JSON"))
        .collect();
    assert_eq!(rows.len(), 10);
    let tools = rows[0]["result"]["tools"].as_array().expect("工具列表");
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool["name"] == "memory_read")
            .count(),
        1
    );
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "memory_read")
        .expect("memory_read");
    assert_eq!(
        tool["inputSchema"],
        json!({
            "type": "object",
            "properties": {
                "address": {
                    "type": "string",
                    "minLength": 3,
                    "maxLength": 10,
                    "pattern": "^0[xX][0-9a-fA-F]{1,8}$"
                },
                "len": {"type": "integer", "minimum": 1, "maximum": 256}
            },
            "required": ["address", "len"],
            "additionalProperties": false
        })
    );
    for row in &rows[1..9] {
        assert_eq!(row["result"]["isError"], true, "{row}");
        let diagnostic = &row["result"]["structuredContent"];
        assert_eq!(diagnostic["mcp_code"], "MCP_ARGUMENT");
        assert_eq!(diagnostic["auto_retry_allowed"], false);
        let text = row["result"]["content"][0]["text"]
            .as_str()
            .expect("错误文本");
        assert!(text.starts_with("MCP_ARGUMENT"), "{row}");
        assert!(!text.contains(private), "错误不得回显输入：{row}");
        assert!(!text.contains("100000000"), "错误不得回显输入：{row}");
    }
    assert_eq!(rows[9]["result"]["isError"], false);
    assert_eq!(rows[9]["result"]["content"][0]["text"], payload);
}

#[test]
fn workbench_layout_export_rejects_targets_and_uses_check_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听");
    let mut process = Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("端口").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("MCP");
    let mut stdin = process.stdin.take().expect("stdin");
    let secret = "/home/alice/private-layout.openape";
    for request in [
        json!({"id":1,"method":"tools/list"}),
        json!({"id":2,"method":"tools/call","params":{"name":"workbench_layout_export","arguments":{"path":secret}}}),
        json!({"id":3,"method":"tools/call","params":{"name":"workbench_layout_export","arguments":{"destination":secret}}}),
        json!({"id":4,"method":"tools/call","params":{"name":"workbench_layout_export","arguments":[]}}),
        json!({"id":5,"method":"tools/call","params":{"name":"workbench_layout_export","arguments":{}}}),
    ] {
        writeln!(stdin, "{request}").expect("下发");
    }
    drop(stdin);
    listener.set_nonblocking(true).expect("非阻塞");
    let start = std::time::Instant::now();
    let mut socket = loop {
        if let Ok((socket, _)) = listener.accept() {
            break socket;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "未收到请求");
        std::thread::sleep(Duration::from_millis(10));
    };
    socket.set_nonblocking(false).expect("阻塞");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("限时");
    let mut line = String::new();
    BufReader::new(&socket).read_line(&mut line).expect("请求");
    assert_eq!(
        serde_json::from_str::<Value>(&line).expect("JSON"),
        json!({"name":"workbench_layout_export","arguments":{}})
    );
    let probe = "OPENAPE-CHECK 0123456789abcdef";
    writeln!(socket, "{probe}").expect("探测");
    line.clear();
    BufReader::new(&socket).read_line(&mut line).expect("回执");
    assert_eq!(line, format!("{probe}\n"));
    let payload = json!({
        "schema_version": 1,
        "capability": "workbench.layout_export",
        "truncated": false,
        "redacted": false,
        "data": {
            "read_only": true,
            "export_performed": false,
            "purpose": "signal-profile",
            "pages": [{"index": 0, "selected_references": 2}],
            "files": {"total": 1, "config": 1}
        }
    })
    .to_string();
    writeln!(socket, "{}", json!({"Ok": payload})).expect("返回");
    drop(socket);
    drop(listener);
    let output = process.wait_with_output().expect("结束");
    assert!(output.status.success());
    let rows: Vec<Value> = output
        .stdout
        .lines()
        .map(|line| serde_json::from_str(&line.expect("输出")).expect("JSON"))
        .collect();
    assert_eq!(rows.len(), 5);
    let tools = rows[0]["result"]["tools"].as_array().expect("工具列表");
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool["name"] == "workbench_layout_export")
            .count(),
        1
    );
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "workbench_layout_export")
        .expect("workbench_layout_export");
    assert_eq!(
        tool["inputSchema"],
        json!({"type":"object","properties":{},"additionalProperties":false})
    );
    for row in &rows[1..4] {
        assert_eq!(row["result"]["isError"], true, "{row}");
        assert_eq!(
            row["result"]["structuredContent"]["mcp_code"], "MCP_ARGUMENT",
            "{row}"
        );
        let text = row["result"]["content"][0]["text"]
            .as_str()
            .expect("错误文本");
        assert_eq!(
            text,
            "MCP_ARGUMENT: workbench_layout_export 参数不符合固定结构"
        );
        assert!(!text.contains(secret), "错误不得回显目标或路径：{row}");
    }
    assert_eq!(rows[4]["result"]["isError"], false);
    assert_eq!(rows[4]["result"]["content"][0]["text"], payload);
}

#[test]
fn script_lifecycle_uses_one_approval_per_action_and_never_retries_denial() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("桌面监听");
    listener.set_nonblocking(true).expect("限时接入");
    let mut child = Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("端口").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("MCP");
    let mut input = child.stdin.take().expect("stdin");
    let candidate = "-- private-candidate\nfunction step() return {},{} end";
    for (id, operation) in ["inspect", "trial", "deploy", "rollback", "deploy"]
        .into_iter()
        .enumerate()
    {
        let source = if matches!(operation, "deploy" | "trial") {
            candidate
        } else {
            ""
        };
        let args = json!({"operation":operation, "source":source});
        let params = json!({"name":"script_host_runtime", "arguments":args});
        writeln!(
            input,
            "{}",
            json!({"id":id,"method":"tools/call","params":params})
        )
        .expect("调用");
        let started = std::time::Instant::now();
        let mut socket = loop {
            if let Ok((stream, _)) = listener.accept() {
                break stream;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "缺少审批请求");
            std::thread::sleep(Duration::from_millis(10));
        };
        socket.set_nonblocking(false).expect("阻塞读取");
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("限时");
        let mut line = String::new();
        BufReader::new(&socket).read_line(&mut line).expect("申请");
        assert_eq!(serde_json::from_str::<Value>(&line).expect("参数"), params);
        let probe = "OPENAPE-CHECK 0123456789abcdef";
        writeln!(socket, "{probe}").expect("确认连接");
        line.clear();
        BufReader::new(&socket)
            .read_line(&mut line)
            .expect("确认回执");
        assert_eq!(line, format!("{probe}\n"));
        let response = if id == 4 {
            json!({"Err":"MCP_DENIED"})
        } else {
            json!({"Ok":operation})
        };
        writeln!(socket, "{response}").expect("桌面回执");
    }
    for (id, args) in [
        json!({"operation":"rollback","source":candidate}),
        json!({"operation":"deploy","source":""}),
        json!({"operation":"trial","source":candidate,"approved":true}),
    ]
    .into_iter()
    .enumerate()
    {
        writeln!(input,"{}",json!({"id":id+5,"method":"tools/call","params":{"name":"script_host_runtime","arguments":args}})).expect("无效调用");
    }
    drop(input);
    drop(listener);
    let output = child.wait_with_output().expect("退出");
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-candidate"));
    let rows: Vec<Value> = output
        .stdout
        .lines()
        .map(|line| serde_json::from_str(&line.expect("行")).expect("JSON"))
        .collect();
    assert_eq!(rows.len(), 8);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["id"], i);
        assert_eq!(row["result"]["isError"], i >= 4);
        if i >= 4 {
            assert_eq!(
                row["result"]["structuredContent"]["mcp_code"],
                if i == 4 { "MCP_DENIED" } else { "MCP_ARGUMENT" }
            );
        }
    }
}

#[test]
fn history_gap_stops_mcp_and_requires_a_new_invitation() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听");
    let mut process = Command::new(env!("CARGO_BIN_EXE_openape"))
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("端口").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("MCP");
    let request = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"operation_history","arguments":{"follow_seconds":1},"_meta":{"progressToken":"界".repeat(85) + "x"}}});
    writeln!(process.stdin.take().expect("标准输入"), "{request}").expect("请求");
    let (mut socket, _) = listener.accept().expect("收到连接");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("超时");
    let mut lines = BufReader::new(socket.try_clone().expect("读取")).lines();
    lines.next().expect("订阅").expect("意图");
    writeln!(socket, "OPENAPE-FEED-1").expect("允许");
    lines.next().expect("订阅").expect("订阅帧");
    for frame in [
        json!({"type":"snapshot","schema_version":1,"watermark":0,"truncated":false,"events":[]}),
        json!({"type":"gap","schema_version":1,"from_seq":1,"to_seq":3,"watermark":3,"reason":"missed"}),
        json!({"type":"finished","schema_version":1,"watermark":3}),
    ] {
        writeln!(socket, "{frame}").expect("帧");
    }
    let output = process.wait_with_output().expect("退出");
    assert!(output.status.success());
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .expect("UTF-8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON"))
        .collect();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[1]["params"]["progressToken"], "界".repeat(85) + "x");
    let gap: Value = serde_json::from_str(rows[1]["params"]["message"].as_str().expect("缺口通知"))
        .expect("缺口帧");
    assert_eq!(gap["type"], "gap");
    assert_eq!(
        rows[2]["result"]["structuredContent"]["mcp_code"],
        "MCP_STOP"
    );
    assert!(
        rows[2]["result"]["content"][0]["text"]
            .as_str()
            .expect("错误说明")
            .contains("缺口至 #3")
    );
    listener.set_nonblocking(true).expect("非阻塞");
    assert_eq!(
        listener.accept().expect_err("不得重连").kind(),
        std::io::ErrorKind::WouldBlock
    );
}
