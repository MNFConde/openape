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
    for request in [
        json!({"id":1,"method":"tools/list"}),
        json!({"method":"tools/call","params":{"name":"session_status"}}),
        json!({"id":2,"method":"tools/call","params":{"name":"calibration_write","arguments":{"symbol":"cal_kp","expected":1.5,"value":2.5,"approved":true}}}),
        json!({"id":3,"method":"tools/call","params":{"name":"session_status","arguments":{"extra":1}}}),
        json!({"id":4,"method":"tools/call","params":{"name":"calibration_write","arguments":{"symbol":"cal_kp","expected":1.5}}}),
        json!({"id":5,"method":"tools/call","params":{"name":"calibration_write","arguments":{"symbol":"cal_kp","expected":"1.5","value":2.5}}}),
        json!({"id":6,"method":"tools/call","params":{"name":"calibration_write","arguments":args}}),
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
    assert_eq!(rows.len(), 6);
    let tools = rows[0]["result"]["tools"].as_array().expect("工具列表");
    for name in ["session_status", "calibration_write", "replay_analysis"] {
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
}
