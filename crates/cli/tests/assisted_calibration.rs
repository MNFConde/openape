//! 真实 stdio 与受控回环端点，验证参数拒绝、逐次人工审批的握手与断连边界。
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::{Child, Command},
    time::timeout,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const CHECK: &str = "OPENAPE-CHECK 0123456789abcdef\n";

fn cases() -> [(&'static str, Value, Value); 3] {
    [
        (
            "calibration_operating_point",
            json!({"op":"query","sheet":0}),
            json!({"op":"bind","sheet":0,"x":0,"x_axis":0}),
        ),
        (
            "calibration_versions",
            json!({"op":"history","offset":0}),
            json!({"op":"merge","base":0,"left":1,"right":1}),
        ),
        (
            "calibration_workflow",
            json!({"operation":"start","template_id":"rpm-check","revision":1}),
            json!({"operation":"start","template_id":"..","revision":1}),
        ),
    ]
}

async fn launch(listener: &TcpListener, line: &str) -> TestResult<Child> {
    let mut child = Command::new(
        std::env::var_os("OPENAPE_TEST_CLI")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_openape").into()),
    )
    .arg("mcp")
    .env(
        "OPENAPE_ASSIST_PORT",
        listener.local_addr()?.port().to_string(),
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true)
    .spawn()?;
    let mut input = child.stdin.take().ok_or("stdin")?;
    input.write_all(line.as_bytes()).await?;
    input.write_all(b"\n").await?;
    drop(input);
    Ok(child)
}

fn rpc(tool: &str, args: Value) -> String {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}})
        .to_string()
}

async fn result(child: Child, listener: &TcpListener) -> TestResult<Value> {
    let output = timeout(Duration::from_secs(10), child.wait_with_output()).await??;
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("unsafe-private"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("unsafe-private"));
    assert!(
        timeout(Duration::from_millis(25), listener.accept())
            .await
            .is_err(),
        "意外连接或自动重发"
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(reply["id"], 1);
    Ok(reply["result"].clone())
}

#[tokio::test]
async fn ambiguous_tool_route_cannot_fall_through_to_legacy_approval() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    for (name, _, _) in cases() {
        let line = rpc(
            "calibration_write",
            json!({"symbol":"cal_kp","expected":1.5,"value":2.5}),
        );
        let duplicate = line.replacen(r#""name":"#, &format!(r#""name":"{name}","name":"#), 1);
        assert_ne!(line, duplicate);
        let reply = result(launch(&listener, &duplicate).await?, &listener).await?;
        assert_eq!(reply["structuredContent"]["mcp_code"], "MCP_ARGUMENT");
    }
    Ok(())
}

#[tokio::test]
async fn calibration_invalid_arguments_never_connect_to_approval() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    for (tool, valid, invalid) in cases() {
        let mut extra = valid.clone();
        extra["token"] = json!("unsafe-private");
        let correct = rpc(tool, json!({"request":valid}));
        for line in [
            rpc(tool, json!({"request":invalid})),
            rpc(tool, json!({"request":extra})),
            rpc(tool, json!({"request":valid,"approved":true})),
            rpc(tool, json!({"request":null})),
            rpc(tool, json!([valid])),
            correct.replacen("\"arguments\":", "\"approved\":true,\"arguments\":", 1),
            rpc(tool, valid.clone()),
            correct.replacen("\"request\":", "\"request\":{},\"request\":", 1),
        ] {
            let reply = result(launch(&listener, &line).await?, &listener).await?;
            assert_eq!(
                reply["structuredContent"]["mcp_code"], "MCP_ARGUMENT",
                "{tool} {reply}"
            );
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Decision {
    Reject,
    Disconnect,
    Unverified,
    LostReceipt,
    Accept,
}

async fn exchange(tool: &str, request: &Value, decision: Decision) -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let args = json!({"request":request});
    let child = launch(&listener, &rpc(tool, args.clone())).await?;
    let (socket, _) = listener.accept().await?;
    let mut socket = BufReader::new(socket);
    let mut line = String::new();
    socket.read_line(&mut line).await?;
    assert_eq!(
        serde_json::from_str::<Value>(&line)?,
        json!({"name":tool,"arguments":args})
    );
    match decision {
        Decision::Reject => socket.write_all(b"{\"Err\":\"MCP_DENIED\"}\n").await?,
        Decision::Disconnect => {}
        Decision::Unverified => socket.write_all(b"{\"Ok\":\"forged\"}\n").await?,
        Decision::LostReceipt | Decision::Accept => {
            socket.write_all(CHECK.as_bytes()).await?;
            line.clear();
            socket.read_line(&mut line).await?;
            assert_eq!(line, CHECK);
            if matches!(decision, Decision::Accept) {
                if tool == "calibration_workflow" {
                    socket.write_all(SECOND.as_bytes()).await?;
                    line.clear();
                    socket.read_line(&mut line).await?;
                    assert_eq!(line, SECOND);
                }
                socket.write_all(b"{\"Ok\":\"accepted\"}\n").await?;
            }
        }
    }
    if matches!(
        decision,
        Decision::Reject | Decision::Disconnect | Decision::Unverified
    ) {
        socket.shutdown().await?;
        line.clear();
        assert_eq!(
            socket.read_line(&mut line).await?,
            0,
            "未核准的请求不能再发确认或执行指令"
        );
    }
    drop(socket);
    let reply = result(child, &listener).await?;
    let code = &reply["structuredContent"]["mcp_code"];
    match decision {
        Decision::Reject => assert_eq!(code, "MCP_DENIED"),
        Decision::Accept => assert_eq!(reply["content"][0]["text"], "accepted"),
        _ => {
            assert_eq!(code, "MCP_UNKNOWN");
            assert_eq!(reply["structuredContent"]["auto_retry_allowed"], false);
        }
    }
    Ok(())
}

#[tokio::test]
async fn calibration_approval_checks_each_peer_and_never_retries() -> TestResult {
    for (tool, request, _) in cases() {
        for decision in [
            Decision::Reject,
            Decision::Disconnect,
            Decision::Unverified,
            Decision::LostReceipt,
            Decision::Accept,
        ] {
            timeout(Duration::from_secs(15), exchange(tool, &request, decision)).await??;
        }
    }
    Ok(())
}

const SECOND: &str = "OPENAPE-CHECK fedcba9876543210\n";

async fn probes(
    tool: &str,
    request: &Value,
    accepted: &[&str],
    last: &str,
    success: bool,
) -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let args = if tool == "calibration_write" {
        request.clone()
    } else {
        json!({"request":request})
    };
    let child = launch(&listener, &rpc(tool, args.clone())).await?;
    let (socket, _) = listener.accept().await?;
    let mut socket = BufReader::new(socket);
    let mut line = String::new();
    socket.read_line(&mut line).await?;
    let wire: Value = serde_json::from_str(&line)?;
    assert_eq!(wire["arguments"], args);
    for probe in accepted {
        socket.write_all(probe.as_bytes()).await?;
        line.clear();
        socket.read_line(&mut line).await?;
        assert_eq!(line, *probe);
    }
    socket.write_all(last.as_bytes()).await?;
    if last.is_empty() {
        socket.shutdown().await?;
    }
    line.clear();
    assert_eq!(
        socket.read_line(&mut line).await?,
        0,
        "不允许额外回显 {line}"
    );
    let reply = result(child, &listener).await?;
    if success {
        assert_eq!(reply["content"][0]["text"], "final");
    } else if last.contains("MCP_DENIED") {
        assert_eq!(reply["structuredContent"]["mcp_code"], "MCP_DENIED");
    } else {
        assert_eq!(reply["structuredContent"]["mcp_code"], "MCP_UNKNOWN");
        assert_eq!(reply["structuredContent"]["auto_retry_allowed"], false);
    }
    Ok(())
}

#[tokio::test]
async fn only_workflow_start_allows_a_second_distinct_check() -> TestResult {
    let (tool, start, _) = &cases()[2];
    let done = "{\"Ok\":\"final\"}\n";
    let run = "0123456789abcdef0123456789abcdef";
    timeout(Duration::from_secs(40), async {
        for n in 0..=2 {
            probes(tool, start, &[CHECK, SECOND][..n], done, n == 2).await?;
        }
        probes(
            tool,
            start,
            &[CHECK, SECOND],
            "OPENAPE-CHECK 0000000000000003\n",
            false,
        )
        .await?;
        // 启动获批后允许人工拒绝调参，不能等待第二次握手或自行重试。
        probes(tool, start, &[CHECK], "{\"Err\":\"MCP_DENIED\"}\n", false).await?;
        probes(tool, start, &[], "OPENAPE-CHECK malformed\n", false).await?;
        for bad in [
            CHECK,
            "OPENAPE-CHECK 0123456789ABCDEF\n",
            "OPENAPE-CHECK invalid\n",
            "OPENAPE-CHECK 0123456789abcdeg\n",
            "OPENAPE-CHECK +123456789abcdef\n",
            "",
        ] {
            probes(tool, start, &[CHECK], bad, false).await?;
        }
        probes(tool, start, &[CHECK, SECOND], "", false).await?;
        for op in ["query", "stop"] {
            probes(
                tool,
                &json!({"operation":op,"run_id":run}),
                &[CHECK],
                SECOND,
                false,
            )
            .await?;
        }
        for (tool, request, _) in &cases()[..2] {
            probes(tool, request, &[CHECK], SECOND, false).await?;
        }
        probes(
            "calibration_write",
            &json!({"symbol":"cal_kp","expected":1.5,"value":2.5}),
            &[CHECK],
            SECOND,
            false,
        )
        .await?;
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await??;
    Ok(())
}
