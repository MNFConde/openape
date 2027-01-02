//! 通过实际 CLI 标准输入输出验证离线资源与流程提示。
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

fn run_mcp(
    requests: &[Value],
    assist_port: Option<u16>,
) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_openape"));
    command.arg("mcp").env_remove("OPENAPE_ASSIST_PORT");
    if let Some(port) = assist_port {
        command.env("OPENAPE_ASSIST_PORT", port.to_string());
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().ok_or("MCP stdin")?;
    for request in requests {
        writeln!(stdin, "{request}")?;
    }
    drop(stdin);
    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "MCP 失败: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?)
}

fn response(rows: &[Value], id: i64) -> &Value {
    rows.iter()
        .find(|row| row.get("id").and_then(Value::as_i64) == Some(id))
        .unwrap_or_else(|| panic!("缺少 id={id} 的响应: {rows:?}"))
}

#[test]
fn mcp_negotiates_protocol_and_advertises_offline_capabilities()
-> Result<(), Box<dyn std::error::Error>> {
    let rows = run_mcp(
        &[
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "regression", "version": "1"},
                },
            }),
            json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "prompts/list"}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "ping"}),
        ],
        None,
    )?;

    let initialize = response(&rows, 1);
    assert_eq!(initialize["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(initialize["result"]["serverInfo"]["name"], "openape");
    assert_eq!(
        initialize["result"]["capabilities"]["tools"]["listChanged"],
        false
    );
    assert_eq!(
        initialize["result"]["capabilities"]["resources"]["subscribe"],
        false
    );
    assert_eq!(
        initialize["result"]["capabilities"]["resources"]["listChanged"],
        false
    );
    assert_eq!(
        initialize["result"]["capabilities"]["prompts"]["listChanged"],
        false
    );
    assert!(
        initialize["result"]["instructions"]
            .as_str()
            .is_some_and(|text| text.contains("不会自动调用工具"))
    );

    let resources = response(&rows, 2)["result"]["resources"]
        .as_array()
        .expect("resources 数组");
    assert_eq!(resources.len(), 5);
    for uri in [
        "openape://docs/guide",
        "openape://docs/scripting",
        "openape://docs/calibration",
        "openape://definitions/tools",
        "openape://logs/session",
    ] {
        assert!(resources.iter().any(|resource| resource["uri"] == uri));
    }
    assert_eq!(resources[0]["uri"], "openape://docs/guide");
    assert_eq!(resources[1]["uri"], "openape://docs/scripting");
    assert_eq!(resources[2]["uri"], "openape://docs/calibration");

    let prompts = response(&rows, 3)["result"]["prompts"]
        .as_array()
        .expect("prompts 数组");
    let names: Vec<&str> = prompts
        .iter()
        .filter_map(|prompt| prompt["name"].as_str())
        .collect();
    assert_eq!(names.len(), 6);
    assert_eq!(names[0], "script_workflow");
    assert_eq!(names[1], "calibration_change");
    assert_eq!(names[2], "diagnose_failure");
    assert_eq!(names[3], "script_trial");
    assert_eq!(names[4], "script_deploy");
    assert_eq!(names[5], "script_rollback");
    assert_eq!(response(&rows, 4)["result"], json!({}));

    let fallback = run_mcp(
        &[json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "initialize",
            "params": {
                "protocolVersion": "2099-01-01",
                "capabilities": {},
                "clientInfo": {"name": "regression", "version": "1"},
            },
        })],
        None,
    )?;
    assert_eq!(
        response(&fallback, 9)["result"]["protocolVersion"],
        "2025-11-25"
    );

    let legacy = run_mcp(
        &[json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "regression", "version": "1"},
            },
        })],
        None,
    )?;
    assert_eq!(
        response(&legacy, 8)["result"]["protocolVersion"],
        "2024-11-05"
    );

    let invalid = run_mcp(
        &[json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "initialize",
            "params": {"protocolVersion": 42},
        })],
        None,
    )?;
    assert_eq!(response(&invalid, 10)["error"]["code"], -32602);
    Ok(())
}

#[test]
fn mcp_resources_and_prompts_are_static_and_never_trigger_tools()
-> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").expect("监听桌面协作端口");
    let port = listener.local_addr().expect("端口").port();
    listener.set_nonblocking(true).expect("非阻塞");
    let connected = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let desktop_connected = Arc::clone(&connected);
    let desktop_stop = Arc::clone(&stop);
    let desktop = thread::spawn(move || {
        while !desktop_stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    desktop_connected.store(true, Ordering::Release);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut request = String::new();
                    let mut reader = BufReader::new(&stream);
                    let _ = reader.read_line(&mut request);
                    drop(reader);
                    let _ = writeln!(stream, "{}", json!({"Err": "MCP_DENIED"}));
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    let rejected_uri = "file:///private/host/run.log";
    let rows = run_mcp(
        &[
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "resources/read",
                "params": {"uri": "openape://docs/guide"},
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "resources/read",
                "params": {"uri": rejected_uri},
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "prompts/get",
                "params": {
                    "name": "script_workflow",
                    "arguments": {"goal": "整理 demo 脚本"},
                },
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "prompts/get",
                "params": {"name": "calibration_change", "arguments": {}},
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "prompts/get",
                "params": {
                    "name": "diagnose_failure",
                    "arguments": {"symptom": "写入超时", "context": "CLI"},
                },
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "prompts/get",
                "params": {
                    "name": "script_workflow",
                    "arguments": {"goal": 42},
                },
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "resources/read",
                "params": {"uri": "openape://definitions/tools"},
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/list",
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "tools/call",
                "params": {"name":"script_capabilities","arguments":{}},
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {"name": "definitely-not-a-tool", "arguments": {"token": "write-secret-token"}},
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "resources/read",
                "params": {"uri": "openape://logs/session"},
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "prompts/get",
                "params": {
                    "name": "script_trial",
                    "arguments": {"goal": "trial-goal-SECRET"},
                },
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "prompts/get",
                "params": {
                    "name": "script_deploy",
                    "arguments": {"goal": "deploy-goal-SECRET"},
                },
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "prompts/get",
                "params": {
                    "name": "script_rollback",
                    "arguments": {"goal": "rollback-goal-SECRET"},
                },
            }),
        ],
        Some(port),
    )?;

    stop.store(true, Ordering::Release);
    desktop.join().expect("等待协作陷阱线程");
    assert!(
        !connected.load(Ordering::Acquire),
        "资源或提示触发了桌面协作连接"
    );

    let guide = response(&rows, 1);
    assert_eq!(
        guide["result"]["contents"][0]["uri"],
        "openape://docs/guide"
    );
    let guide_text = guide["result"]["contents"][0]["text"]
        .as_str()
        .expect("指南正文");
    assert!(guide_text.contains("不读取宿主文件"));
    assert!(guide_text.contains("禁止自动重试"));
    assert!(guide_text.contains("每次调参须另行人工批准"));
    for name in [
        "calibration_operating_point",
        "calibration_versions",
        "calibration_workflow",
    ] {
        assert!(guide_text.contains(name));
    }

    let missing = response(&rows, 2);
    assert_eq!(missing["error"]["code"], -32002);
    assert!(!missing.to_string().contains(rejected_uri));

    let script_text = response(&rows, 3)["result"]["messages"][0]["content"]["text"]
        .as_str()
        .expect("脚本流程");
    assert!(script_text.contains("整理 demo 脚本"));
    assert!(script_text.contains("不自动部署"));
    assert!(script_text.contains("禁止自动重试"));

    assert_eq!(response(&rows, 4)["error"]["code"], -32602);
    assert_eq!(response(&rows, 6)["error"]["code"], -32602);

    let diagnose_text = response(&rows, 5)["result"]["messages"][0]["content"]["text"]
        .as_str()
        .expect("故障流程");
    assert!(diagnose_text.contains("写入超时"));
    assert!(diagnose_text.contains("CLI"));
    assert!(diagnose_text.contains("禁止自动重试"));

    let definitions = response(&rows, 7)["result"]["contents"][0]["text"]
        .as_str()
        .expect("当前工具 schema");
    let definitions: Value = serde_json::from_str(definitions)?;
    assert!(
        definitions["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty())
    );
    assert!(definitions.to_string().contains("inputSchema"));
    let listed_tools = response(&rows, 12)["result"]["tools"]
        .as_array()
        .expect("tools/list schema");
    for tool in definitions["tools"].as_array().expect("definitions tools") {
        let listed = listed_tools
            .iter()
            .find(|listed| listed["name"] == tool["name"])
            .expect("definitions 中的工具存在于 tools/list");
        assert_eq!(tool["inputSchema"], listed["inputSchema"]);
    }
    assert_eq!(
        definitions["tools"].as_array().expect("工具定义").len(),
        listed_tools.len()
    );
    assert!(!definitions.to_string().contains("trial-goal-SECRET"));

    let session_log = response(&rows, 8)["result"]["contents"][0]["text"]
        .as_str()
        .expect("当前会话日志");
    assert!(session_log.contains("prompts/get：ok"));
    assert!(session_log.contains("tools/call：error"));
    assert!(session_log.contains("tools/call：ok script_capabilities"));
    for secret in [
        "trial-goal-SECRET",
        "deploy-goal-SECRET",
        "rollback-goal-SECRET",
        "definitely-not-a-tool",
        "file:///private/host/run.log",
        "write-secret-token",
    ] {
        assert!(!session_log.contains(secret), "日志泄漏了输入：{secret}");
    }

    for (id, marker, expected) in [
        (9, "trial-goal-SECRET", "试运行"),
        (10, "deploy-goal-SECRET", "部署"),
        (11, "rollback-goal-SECRET", "回滚"),
    ] {
        let prompt = response(&rows, id)["result"]["messages"][0]["content"]["text"]
            .as_str()
            .expect("脚本生命周期提示");
        assert!(prompt.contains(expected));
        assert!(prompt.contains(marker));
        assert!(prompt.contains("回滚也需单独授权"));
        assert!(prompt.contains("禁止自动重试"));
    }

    let exposed = [guide_text, script_text, diagnose_text];
    if let Ok(current) = std::env::current_dir() {
        let current = current.to_string_lossy();
        if current.len() > 1 {
            let current: &str = &current;
            assert!(exposed.iter().all(|text| !text.contains(current)));
        }
    }
    for name in ["HOME", "USERPROFILE"] {
        if let Ok(path) = std::env::var(name)
            && path.len() > 1
        {
            assert!(exposed.iter().all(|text| !text.contains(path.as_str())));
        }
    }
    Ok(())
}

#[test]
fn mcp_session_log_is_bounded() -> Result<(), Box<dyn std::error::Error>> {
    let mut requests = (0..70)
        .map(|id| json!({"jsonrpc": "2.0", "id": id + 1, "method": "ping"}))
        .collect::<Vec<_>>();
    requests.push(json!({
        "jsonrpc": "2.0",
        "id": 71,
        "method": "resources/read",
        "params": {"uri": "openape://logs/session"},
    }));
    let rows = run_mcp(&requests, None)?;
    let log = response(&rows, 71)["result"]["contents"][0]["text"]
        .as_str()
        .expect("会话日志");
    assert_eq!(log.matches("- ping：ok").count(), 64);
    assert!(log.len() < 4096);
    Ok(())
}

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

// 逐次读取会话摘要，避免大段 Lua 和响应同时堵住 Windows 匿名管道。
fn local_call(name: &str, args: Value, port: u16, error: bool) -> TestResult<Value> {
    let rows = run_mcp(
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":name,"arguments":args,"_meta":{"progressToken":"PRIVATE-TOKEN"}
            }}),
            json!({"jsonrpc":"2.0","id":2,"method":"resources/read",
               "params":{"uri":"openape://logs/session"}}),
        ],
        Some(port),
    )?;
    assert_eq!(rows.len(), 2);
    let result = &response(&rows, 1)["result"];
    assert_eq!(result["isError"], error, "{name}: {result}");
    let log = response(&rows, 2)["result"]["contents"][0]["text"]
        .as_str()
        .ok_or("log")?;
    let outcome = if error { "error" } else { "ok" };
    let (_, entries) = log.split_once("\n- ").ok_or("缺少会话摘要")?;
    assert_eq!(entries, format!("tools/call：{outcome} {name}"));
    assert!(!log.contains("PRIVATE"));
    Ok(result.clone())
}

fn local_cli(args: &[&str], port: u16, names: &[&str], error: bool) -> TestResult<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_openape"));
    if !error {
        command.arg("--json");
    }
    let run = command
        .arg("--verbose")
        .args(args)
        .env("OPENAPE_ASSIST_PORT", port.to_string())
        .output()?;
    let stderr = String::from_utf8(run.stderr)?;
    assert_eq!(run.status.success(), !error, "{args:?}: {stderr}");
    assert!(!stderr.contains("PRIVATE"), "CLI 日志泄漏输入");
    let outcome = if error { "error" } else { "ok" };
    let entries: Vec<_> = stderr
        .lines()
        .filter(|line| line.starts_with("- local："))
        .collect();
    let expected: Vec<_> = names
        .iter()
        .map(|name| format!("- local：{outcome} {name}"))
        .collect();
    assert_eq!(entries, expected);
    Ok(String::from_utf8(run.stdout)?.trim().to_owned())
}

fn tool_text(result: &Value) -> TestResult<&str> {
    result["content"][0]["text"]
        .as_str()
        .ok_or_else(|| "缺少工具正文".into())
}

// 耗时独立测量，只有微秒数可以不同，制品大小和三类输出计数都必须相同。
fn stable_detail(detail: &str) -> TestResult<String> {
    let (prefix, rest) = detail.split_once("一拍耗时 ").ok_or("缺少耗时")?;
    let (duration, suffix) = rest.split_once(" 微秒").ok_or("缺少单位")?;
    duration.parse::<u64>()?;
    Ok(format!("{prefix}{suffix}"))
}

struct LuaFixture(std::path::PathBuf);

impl Drop for LuaFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn lua_fixture(port: u16) -> TestResult<LuaFixture> {
    let tmp = std::env::current_dir()?
        .ancestors()
        .find(|dir| dir.join("crates/cli/Cargo.toml").is_file())
        .unwrap_or(std::path::Path::new("."))
        .join("tmp");
    std::fs::create_dir_all(&tmp)?;
    let path = tmp.join(format!(
        "PRIVATE-session-{}-{}.lua",
        std::process::id(),
        port
    ));
    std::fs::File::create_new(&path)?;
    Ok(LuaFixture(path))
}

#[test]
fn local_session_tools_match_cli_results_permissions_and_redacted_log() -> TestResult<()> {
    let trap = TcpListener::bind("127.0.0.1:0")?;
    trap.set_nonblocking(true)?;
    let port = trap.local_addr()?.port();
    let fixture = lua_fixture(port)?;
    let path = fixture.0.to_str().ok_or("脚本路径")?;

    let samples: Value = serde_json::from_str(&local_cli(
        &["script", "samples"],
        port,
        &["script_samples", "adapter_vector_cases"],
        false,
    )?)?;
    let source = format!(
        "-- PRIVATE-SOURCE\n{}",
        samples["vector_script"].as_str().ok_or("样例")?
    );
    std::fs::write(path, &source)?;
    let cases = samples["cases"].as_array().ok_or("向量用例")?;
    assert!(!cases.is_empty());
    for (name, args) in [
        ("script_samples", vec!["script", "samples"]),
        ("adapter_vector_cases", vec!["script", "samples"]),
        ("script_capabilities", vec!["script", "capabilities"]),
        ("diagnostics_doctor", vec!["doctor"]),
        ("script_check", vec!["script", "check", path]),
        ("script_verify", vec!["script", "verify", path]),
        ("script_probe", vec!["script", "probe", path]),
    ] {
        let input = if args.contains(&path) {
            json!({"source":source})
        } else {
            json!({})
        };
        let result = local_call(name, input.clone(), port, false)?;
        let text = tool_text(&result)?;
        let cli = match name {
            "script_samples" => samples.clone(),
            "adapter_vector_cases" => json!({"cases":cases}),
            "script_check" => {
                let detail = local_cli(&args, port, &[name], false)?;
                assert_eq!(stable_detail(&detail)?, stable_detail(text)?);
                Value::Null
            }
            _ => serde_json::from_str(&local_cli(&args, port, &[name], false)?)?,
        };
        if name != "script_check" {
            let mut actual: Value = serde_json::from_str(text)?;
            match name {
                "diagnostics_doctor" => {
                    assert_eq!(actual["read_only"], true);
                    let checks = cli.as_array().ok_or("CLI 自检")?;
                    assert_eq!(checks.len(), 5);
                    assert_eq!(
                        actual["checks"].as_array().ok_or("MCP 自检")?.len(),
                        checks.len()
                    );
                    for (i, check) in checks.iter().enumerate() {
                        let public = &actual["checks"][i];
                        assert_eq!(public["name"], check["name"]);
                        assert_eq!(public["outcome"], check["outcome"]);
                        if i > 0 {
                            assert_eq!(public["outcome"], "skip");
                        }
                        assert!(
                            !public["detail"]
                                .as_str()
                                .ok_or("脱敏说明")?
                                .contains(['/', '\\'])
                        );
                    }
                }
                "script_probe" => {
                    assert_eq!(cli["ok"], true);
                    assert_eq!(
                        stable_detail(cli["detail"].as_str().ok_or("CLI detail")?)?,
                        stable_detail(actual["detail"].as_str().ok_or("MCP detail")?)?
                    );
                    actual["detail"] = cli["detail"].clone();
                    assert_eq!(actual, cli);
                }
                _ => {
                    assert_eq!(actual, cli, "{name}");
                    if name == "script_verify" {
                        assert_eq!(actual["ok"], true);
                        assert_eq!(actual["cases"], cases.len());
                    }
                }
            }
        }

        let mut extra = input;
        extra["write_lease"] = json!("PRIVATE-LEASE");
        let denied = local_call(name, extra, port, true)?;
        assert_eq!(denied["structuredContent"]["mcp_code"], "MCP_ARGUMENT");
        assert_eq!(denied["structuredContent"]["auto_retry_allowed"], false);
        assert!(!denied.to_string().contains("PRIVATE"));
        let rejected = Command::new(env!("CARGO_BIN_EXE_openape"))
            .args(&args)
            .arg("--write-lease")
            .output()?;
        assert_eq!(rejected.status.code(), Some(2));
        assert!(rejected.stdout.is_empty());
    }
    assert_eq!(std::fs::read_to_string(path)?, source);
    assert!(matches!(trap.accept(), Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    Ok(())
}

#[test]
fn local_script_failures_match_cli_diagnostics_and_session_outcomes() -> TestResult<()> {
    let trap = TcpListener::bind("127.0.0.1:0")?;
    trap.set_nonblocking(true)?;
    let port = trap.local_addr()?.port();
    let fixture = lua_fixture(port)?;
    let path = fixture.0.to_str().ok_or("脚本路径")?;
    let invalid = "-- PRIVATE-SOURCE\nlocal = invalid";
    std::fs::write(path, invalid)?;

    // probe 完成了只读探测，脚本本身的失败记录在报告内。
    let probe: Value = serde_json::from_str(&local_cli(
        &["script", "probe", path],
        port,
        &["script_probe"],
        false,
    )?)?;
    let mcp = local_call("script_probe", json!({"source":invalid}), port, false)?;
    assert_eq!(probe, serde_json::from_str::<Value>(tool_text(&mcp)?)?);
    assert_eq!(probe["ok"], false);
    assert_eq!(probe["error"]["code"], "syntax_error");

    let samples: Value = serde_json::from_str(&local_cli(
        &["script", "samples"],
        port,
        &["script_samples", "adapter_vector_cases"],
        false,
    )?)?;
    let wrong = samples["vector_script"].as_str().ok_or("样例")?.replacen(
        "local MUTATION = \"none\"",
        "local MUTATION = \"endian\"",
        1,
    );
    for (name, action, source, code) in [
        ("script_check", "check", invalid, "syntax_error"),
        ("script_verify", "verify", invalid, "syntax_error"),
        ("script_verify", "verify", wrong.as_str(), "vector_mismatch"),
    ] {
        std::fs::write(path, source)?;
        let args = ["script", action, path];
        let stdout = local_cli(&args, port, &[name], true)?;
        let result = local_call(name, json!({"path":path}), port, true)?;
        let diagnostic = &result["structuredContent"];
        assert_eq!(diagnostic["mcp_code"], code);
        assert_eq!(diagnostic["execution"], "rejected");
        assert_eq!(diagnostic["auto_retry_allowed"], false);
        let report: Value = serde_json::from_str(tool_text(&result)?)?;
        if code == "syntax_error" {
            assert!(stdout.is_empty());
            assert_eq!(report, probe["error"]);
        } else {
            assert_eq!(serde_json::from_str::<Value>(&stdout)?, report);
            assert_eq!(report["ok"], false);
            assert!(
                report["divergences"]
                    .as_array()
                    .is_some_and(|d| !d.is_empty())
            );
        }
        // 同时启用 verbose 也不能破坏 stderr 的独立 JSON 故障。
        let output = Command::new(env!("CARGO_BIN_EXE_openape"))
            .args(["--json", "--verbose"])
            .args(args)
            .env("OPENAPE_ASSIST_PORT", port.to_string())
            .output()?;
        assert_eq!(output.status.code(), Some(40));
        let cli: Value = serde_json::from_slice(&output.stderr)?;
        for key in [
            "code",
            "message",
            "severity",
            "execution",
            "recovery",
            "retry",
            "details",
            "suggestions",
        ] {
            assert!(cli.get(key).is_some(), "{key}: {cli}");
            assert_eq!(cli[key], diagnostic[key], "{name} {key}");
        }
    }
    assert!(matches!(trap.accept(), Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    Ok(())
}
