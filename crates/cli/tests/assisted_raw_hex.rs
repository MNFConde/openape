//! 从登记的 MCP 示例逐侧变更一个字段。测试进程不启动桌面、daemon 或设备。
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command, time::timeout};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const TOOLS: [(&str, [&str; 2]); 4] = [
    ("calibration_dataset_diff", ["left", "right"]),
    ("calibration_raw_write", ["expected", "target"]),
    ("calibration_dataset_restore", ["expected", "target"]),
    ("script_intent_write", ["expected", "target"]),
];

fn example(registry: &Value, name: &str) -> TestResult<Value> {
    let entry = registry["capabilities"]
        .as_array()
        .ok_or("缺少清单")?
        .iter()
        .find(|item| item["mcp"]["tool"] == name)
        .ok_or("缺少工具")?;
    let prefix = format!("openape mcp → tools/call {name} ");
    let args = entry["examples"]
        .as_array()
        .ok_or("缺少示例")?
        .iter()
        .find_map(|line| line.as_str()?.strip_prefix(&prefix))
        .ok_or_else(|| format!("缺少 {name} MCP 示例"))?;
    Ok(serde_json::from_str(args)?)
}

fn check_raw_schema(tools: &[Value], name: &str, side: &str) -> TestResult {
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == name)
        .ok_or("缺少 MCP 工具")?;
    let raw = &tool["inputSchema"]["properties"][side]["properties"]["entries"]["items"]["properties"]
        ["raw_hex"];
    assert_eq!(
        raw["pattern"], "^(?:[0-9a-fA-F]{2}){1,32}$",
        "{name}.{side}"
    );
    assert_eq!(raw["type"], "string", "{name}.{side}");
    assert_eq!(raw["minLength"], 2, "{name}.{side}");
    assert_eq!(raw["maxLength"], 64, "{name}.{side}");
    Ok(())
}

struct Case {
    label: String,
    name: &'static str,
    args: Value,
}

async fn call_batch(cases: &[Case], listener: Option<&TcpListener>) -> TestResult<Vec<Value>> {
    let mut cmd = Command::new(
        std::env::var_os("OPENAPE_TEST_CLI")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_openape").into()),
    );
    cmd.arg("mcp").env_remove("OPENAPE_ASSIST_PORT");
    if let Some(socket) = listener {
        cmd.env(
            "OPENAPE_ASSIST_PORT",
            socket.local_addr()?.port().to_string(),
        );
    }
    let mut child = cmd
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("缺少 stdin")?;
    // 同时读写，避免 Windows 管道写满。仅正常组请求工具列表，避免干扰负例的脱敏检查。
    let send = async move {
        if listener.is_none() {
            stdin
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"tools/list\"}\n")
                .await?;
        }
        for (index, case) in cases.iter().enumerate() {
            let request = json!({"jsonrpc":"2.0","id":index+1,"method":"tools/call",
                "params":{"name":case.name,"arguments":case.args}});
            stdin.write_all(format!("{request}\n").as_bytes()).await?;
        }
        Ok::<_, std::io::Error>(())
    };
    let run = timeout(Duration::from_secs(15), async {
        tokio::try_join!(send, child.wait_with_output())
    });
    let (_, output) = if let Some(socket) = listener {
        // 即使错误路径尝试等待人工审批，也要立即失败并由 kill_on_drop 回收进程。
        tokio::select! {
            biased;
            connection = socket.accept() => {
                connection?;
                return Err("非法参数触达了桌面协作端".into());
            }
            result = run => result??,
        }
    } else {
        run.await??
    };
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    let stderr = String::from_utf8(output.stderr)?;
    // 工具列表是公开契约，只检查本批调用响应及进程诊断。
    let calls = if listener.is_none() {
        stdout.split_once('\n').ok_or("缺少调用响应")?.1
    } else {
        &stdout
    };
    for case in cases {
        check_redaction(case, calls, &stderr)?;
    }
    Ok(stdout
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?)
}

fn check_redaction(case: &Case, calls: &str, stderr: &str) -> TestResult {
    for value in case.args.as_object().ok_or("示例参数应为对象")?.values() {
        let entry = &value["entries"][0];
        // 截取 Lua 开头，避免 JSON 中的引号和反斜线转义掩盖源码泄露。
        let source = value.as_str().map(|s| s.split(';').next().unwrap_or(s));
        for secret in [
            source,
            entry["symbol"].as_str(),
            entry["address"].as_str(),
            entry["raw_hex"].as_str(),
        ]
        .into_iter()
        .flatten()
        .filter(|s| s.len() >= 2)
        {
            assert!(
                !calls.contains(secret) && !stderr.contains(secret),
                "{} 回显了输入",
                case.label
            );
        }
    }
    Ok(())
}

fn check_replies(cases: &[Case], replies: &[Value], code: &str) -> TestResult {
    assert_eq!(cases.len(), replies.len());
    for (index, (case, reply)) in cases.iter().zip(replies).enumerate() {
        let result = &reply["result"];
        assert_eq!(reply["id"], index + 1, "{}", case.label);
        assert_eq!(result["isError"], true, "{}", case.label);
        assert_eq!(
            result["structuredContent"]["mcp_code"], code,
            "{}",
            case.label
        );
        let text = result["content"][0]["text"]
            .as_str()
            .ok_or("缺少错误文本")?;
        assert!(text.starts_with(code), "{}", case.label);
        if code == "MCP_ARGUMENT" {
            assert!(text.contains("raw_hex"), "{}", case.label);
        }
    }
    Ok(())
}

#[tokio::test]
async fn inline_dataset_examples_and_byte_limits_reach_offline_approval() -> TestResult {
    let registry: Value = serde_json::from_str(include_str!("../../../script/capabilities.json"))?;
    let mut cases = Vec::new();
    for (name, sides) in TOOLS {
        let mut args = example(&registry, name)?;
        cases.push(Case {
            label: name.into(),
            name,
            args: args.clone(),
        });
        for bytes in [1, 32] {
            for (side, pair) in sides.into_iter().zip(["aB", "F0"]) {
                args[side]["entries"][0]["raw_hex"] = json!(pair.repeat(bytes));
            }
            cases.push(Case {
                label: format!("{name} {bytes} 字节"),
                name,
                args: args.clone(),
            });
        }
    }
    let replies = call_batch(&cases, None).await?;
    let tools = replies[0]["result"]["tools"]
        .as_array()
        .ok_or("缺少工具列表")?;
    for (name, sides) in TOOLS {
        for side in sides {
            check_raw_schema(tools, name, side)?;
        }
    }
    check_replies(&cases, &replies[1..], "MCP_OFFLINE")?;
    Ok(())
}

#[tokio::test]
async fn invalid_raw_hex_on_either_side_never_connects_to_approval() -> TestResult {
    let registry: Value = serde_json::from_str(include_str!("../../../script/capabilities.json"))?;
    let mut cases = Vec::new();
    for (name, sides) in TOOLS {
        let valid = example(&registry, name)?;
        for side in sides {
            for (kind, raw) in [
                ("空", String::new()),
                ("过短", "B".into()),
                ("奇数", "dEaDbee".into()),
                ("63 位", format!("{}C", "bA".repeat(31))),
                ("非十六进制", "DeAdZ123".into()),
                ("超长", "Cd".repeat(33)),
            ] {
                let mut args = valid.clone();
                args[side]["entries"][0]["raw_hex"] = json!(raw);
                cases.push(Case {
                    label: format!("{name}.{side} {kind}"),
                    name,
                    args,
                });
            }
        }
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let replies = call_batch(&cases, Some(&listener)).await?;
    // 进程退出后再核对内核队列，覆盖与最后一条响应同时到达的连接。
    let socket = listener.into_std()?;
    assert!(
        matches!(socket.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "非法参数触达了桌面协作端"
    );
    check_replies(&cases, &replies, "MCP_ARGUMENT")?;
    Ok(())
}
