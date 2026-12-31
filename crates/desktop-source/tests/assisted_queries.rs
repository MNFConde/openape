//! 桌面只读按钮的 read 与 CLI stdio → Intent 逐次审批共用演示 daemon。
//! 以生产 Safety 对真实请求与回执记账，并核对实际 RPC、写入审计和 CLI 会话日志。
#![allow(clippy::expect_used)]

use axum::{
    extract::{Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use openape_daemon::boot::{self, Args};
use openape_desktop_source::{
    assist::assist_intent,
    assist_read::{self, ReadKind, read},
};
use openape_diag::Metrics;
use openape_workbench::takeover::{
    Actor, AuditAction, OperationClass, OperationId, Phase, Safety, StepKind, StepOutcome,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    net::TcpListener,
    process::{ChildStdin, ChildStdout},
    sync::oneshot,
    time::timeout,
};

#[path = "support/cli.rs"]
mod cli_binary;

// RPC 白名单独立于被测路由。目录查询的第二个 RPC 仅在第一次调用成功后发生。
const QUERIES: [(ReadKind, &str); 18] = [
    (ReadKind::SessionChannelsList, "Session/ListChannels"),
    (ReadKind::SessionHealth, "Session/Health"),
    (ReadKind::SessionReport, "Session/GetSession"),
    (ReadKind::ProjectCatalog, "Catalog/ListMeasurements"),
    (ReadKind::CalibrationPageGet, "Write/GetCalPage"),
    (ReadKind::CalibrationAuditList, "Write/ListAudit"),
    (ReadKind::DaqEventsQuery, "DaqEvents/Query"),
    (ReadKind::ObservationStreamMixed, "Observation/StreamMixed"),
    (ReadKind::TelemetryStreamValues, "Telemetry/StreamValues"),
    (ReadKind::AdapterCapabilities, "Adapter/QueryCapabilities"),
    (
        ReadKind::AdapterVersionedSubscription,
        "Adapter/SubscribeVersioned",
    ),
    (ReadKind::AdapterConfigEffective, "AdapterConfig/Effective"),
    (ReadKind::AdapterConfigExport, "AdapterConfig/Export"),
    (
        ReadKind::AdapterConfigTransactions,
        "AdapterConfig/Transactions",
    ),
    (ReadKind::ConfigurationRead, "Configuration/GetConfig"),
    (ReadKind::RecordingSampleStream, "Recording/StreamSamples"),
    (ReadKind::DiagnosticsFaults, "Project/ListFaults"),
    (ReadKind::DiagnosticsMetrics, "Metrics/GetMetrics"),
];

#[derive(Default)]
struct Trace {
    deny: bool,
    calls: Vec<String>,
}

type Monitor = Arc<Mutex<Trace>>;

async fn observe(State(monitor): State<Monitor>, req: Request, next: Next) -> Response {
    let deny = {
        let mut trace = monitor.lock().expect("RPC 记录");
        for key in ["x-openape-lease", "x-openape-interaction"] {
            assert!(!req.headers().contains_key(key), "只读查询携带了 {key}");
        }
        trace.calls.push(req.uri().path().to_owned());
        trace.deny
    };
    if deny {
        // gRPC trailers-only 拒绝，原始诊断不得泄漏到两端回执或日志。
        return (
            [
                ("content-type", "application/grpc"),
                ("grpc-status", "7"),
                ("grpc-message", "private-query-fixture"),
            ],
            "",
        )
            .into_response();
    }
    next.run(req).await
}

fn check_calls(monitor: &Monitor, expected: &[String]) {
    let mut trace = monitor.lock().expect("RPC 记录");
    assert_eq!(trace.calls, expected);
    trace.calls.clear();
}

fn demo_args(dir: &Path) -> Args {
    Args {
        backend: None,
        config: None,
        listen: "127.0.0.1:0".to_owned(),
        demo: true,
        dbc: None,
        channel: None,
        replay: None,
        xcp_udp: None,
        xcp_udp_headered: false,
        dto_header: None,
        socketcand: None,
        socketcand_channel: None,
        tx_id: None,
        rx_id: None,
        static_dir: dir.join("static"),
        daq_event: None,
        address_extension: None,
        daq_timestamp: false,
        samples: Vec::new(),
        script: None,
        script_report: None,
        script_worker: None,
        script_tick_us: 1_000,
        script_stateful: false,
        script_lease: None,
        script_actor: "script:openaped".to_owned(),
        elf: None,
        a2l: None,
        state_dir: Some(dir.to_owned()),
        quirk_file: None,
        print_config: false,
    }
}

// 演示 UDP 没有 CAN 采集泵。仅混合观测和版本信号订阅使用独立的 DBC 回放，
// 取仓库夹具中的 EngineData 和 DTO，持续交给生产采集泵解码。
fn replay_args(dir: &Path) -> Args {
    use std::fmt::Write;
    std::fs::create_dir(dir).expect("隔离回放状态");
    let mut args = demo_args(dir);
    args.demo = false;
    let path = dir.join("mixed.asc");
    let mut log = String::from("Begin Triggerblock\n0.000000 1 Tx 111 1 00\n");
    // 一帧只解码一个 CAN 信号。否则 Windows 合并两次唤醒时，
    // 两个 EngineData 帧的八个信号就可能先占满整个短订阅。
    for i in 0..600 {
        let t = i * 50;
        writeln!(
            log,
            "{}.{:03}000 1 Rx 100 8 10 27 50 00 00 00 00 00",
            t / 1000,
            t % 1000
        )
        .expect("CAN");
        writeln!(
            log,
            "{}.{:03}000 1 Rx 601 3 00 34 12",
            t / 1000,
            t % 1000 + 25
        )
        .expect("DTO");
    }
    log.push_str("End TriggerBlock\n");
    std::fs::write(&path, log).expect("回放");
    args.replay = Some(path);
    let dbc = dir.join("engine.dbc");
    std::fs::write(
        &dbc,
        r#"VERSION "mixed"

NS_ :

BS_:

BU_: ECU TESTER

BO_ 256 EngineData: 8 ECU
 SG_ EngineSpeed : 0|16@1+ (0.25,0) [0|16383.75] "rpm" TESTER
"#,
    )
    .expect("单信号 DBC");
    args.dbc = Some(dbc);
    args.samples
        .push(boot::parse_signal("0x403c:2").expect("DAQ"));
    args
}

async fn serve(args: Args, monitor: &Monitor) -> (u16, tokio::task::JoinHandle<()>) {
    let daemon = boot::prepare(&args, Arc::new(Metrics::new()))
        .await
        .expect("模拟 daemon");
    let port = daemon.address.port();
    let router = daemon
        .app
        .layer(middleware::from_fn_with_state(monitor.clone(), observe));
    let task =
        tokio::spawn(async move { axum::serve(daemon.listener, router).await.expect("服务") });
    (port, task)
}

// 沿用工作台的本地同步、提议、审批和结束步骤。只读取 Safety 产生的审计，
// 不注入 ObservedEvent，也不把状态机集成回归当作 GPUI 实窗证据。
fn finish(safety: &mut Safety, op: OperationId, receipt: &Result<String, String>, assisted: bool) {
    use AuditAction::*;
    let outcome = match receipt {
        Ok(_) => StepOutcome::Succeeded,
        Err(detail) => StepOutcome::Failed {
            detail: detail.clone(),
        },
    };
    safety
        .finish_step(op, outcome, now_ms())
        .expect("记录实际回执");
    let operation = safety.operation(op).expect("操作");
    assert!(!operation.device_write_started());
    assert_eq!(
        operation.phase(),
        if receipt.is_ok() {
            Phase::Succeeded
        } else {
            Phase::Failed
        }
    );
    let mut actions = vec![IntentShown, Promoted];
    if assisted {
        actions.push(Confirmed);
    }
    actions.extend([StepStarted, StepFinished]);
    let entries = safety
        .audit()
        .iter()
        .filter(|e| e.operation == Some(op))
        .collect::<Vec<_>>();
    assert_eq!(
        entries.iter().map(|e| e.action).collect::<Vec<_>>(),
        actions
    );
    assert!(
        entries
            .iter()
            .all(|e| e.capability == operation.intent().capability
                && e.task == Some(operation.intent().task))
    );
    let last = entries.last().expect("结束审计");
    assert_eq!(last.actor, operation.intent().actor);
    assert_eq!(last.diagnostic.as_ref(), receipt.as_ref().err());
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("时钟")
        .as_millis() as u64
}

struct Mcp {
    safety: Safety,
    listener: TcpListener,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    id: u64,
}

impl Mcp {
    async fn manual(&mut self, port: u16, kind: ReadKind) -> Result<String, String> {
        let id = self.id * 2 + 1;
        let mut request = assist_intent(
            id,
            kind.capability(),
            false,
            kind.capability().into(),
            Vec::new(),
            None,
        );
        request.actor = Actor::human("desktop");
        request.class = OperationClass::Query;
        let op = request.operation;
        self.safety.propose(request, now_ms()).expect("人工查询");
        self.safety.begin_step(op, now_ms()).expect("直接读取");
        let result = read(port, kind).await;
        finish(&mut self.safety, op, &result, false);
        result
    }

    async fn send(&mut self, method: &str, params: Value) {
        self.id += 1;
        let request = json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params});
        self.input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .expect("MCP 请求");
    }

    async fn result(&mut self) -> Value {
        let line = self
            .output
            .next_line()
            .await
            .expect("读取回执")
            .expect("MCP 提前退出");
        assert!(!line.contains("private-query-fixture"));
        let mut response: Value = serde_json::from_str(&line).expect("JSON-RPC");
        assert_eq!(response["id"], self.id);
        assert!(response.get("error").is_none(), "{response}");
        response["result"].take()
    }

    async fn query(
        &mut self,
        port: u16,
        kind: ReadKind,
        tool: &str,
        approve: bool,
        monitor: &Monitor,
    ) -> Result<Value, String> {
        self.send("tools/call", json!({"name":tool,"arguments":{}}))
            .await;
        let intent = cli_binary::next_intent(&self.listener)
            .await
            .expect("接收 CLI 请求")
            .bind_config(port)
            .await
            .expect("复核邀请");
        assert_eq!(intent.capability(), kind.capability());
        let summary = intent.summary();
        assert!(!summary.is_empty());
        let request = intent.operation_intent(self.id * 2, summary.clone(), Vec::new());
        assert_eq!(request.class, OperationClass::Gated);
        assert_eq!(request.actor, Actor::ai("mcp"));
        assert_eq!(request.steps.len(), 1);
        assert_eq!(request.steps[0].kind, StepKind::Read);
        let op = request.operation;
        let human = Actor::human("desktop");
        self.safety
            .propose(request, now_ms())
            .expect("展示协作意图");
        assert!(
            self.safety.begin_step(op, now_ms()).is_err(),
            "未批准不得执行"
        );
        check_calls(monitor, &[]);
        let (_keep, stop) = oneshot::channel();
        let receipt = if approve {
            self.safety.confirm(&human, op, now_ms()).expect("人工确认");
            self.safety.begin_step(op, now_ms()).expect("批准后开始");
            let result = intent.approve(port, stop).await;
            finish(&mut self.safety, op, &result, true);
            result
        } else {
            self.safety.reject(&human, op, now_ms()).expect("人工拒绝");
            let entry = self.safety.audit().last().expect("拒绝审计");
            assert_eq!(entry.operation, Some(op));
            assert_eq!(entry.action, AuditAction::Denied);
            assert_eq!(entry.actor, human);
            assert_eq!(entry.capability, kind.capability());
            intent.reject().await
        };
        let result = self.result().await;
        assert_eq!(result["isError"], receipt.is_err(), "{tool}");
        let text = result["content"][0]["text"].as_str().expect("文本回执");
        match receipt {
            Ok(done) => {
                assert!(approve);
                assert_eq!(done, format!("已完成 · {summary}"));
                Ok(serde_json::from_str(text).expect("只读信封"))
            }
            Err(error) => {
                assert_eq!(text, error);
                let detail = &result["structuredContent"];
                assert_eq!(detail["auto_retry_allowed"], false);
                let code = detail["mcp_code"].as_str().expect("固定错误码");
                assert_eq!(error.split(':').next(), Some(code));
                Err(code.to_owned())
            }
        }
    }
}

// 两次订阅处于不同采样窗口。保留帧类型、长度、PID、版本、代次及信号身份，
// 只剔除随采样变化的数值；版本订阅可能从同一 DTO 的不同信号开始。
fn stable(kind: ReadKind, mut reply: Value) -> Value {
    assert_eq!(reply["capability"], kind.capability());
    assert_eq!(reply["schema_version"], assist_read::SCHEMA_VERSION);
    let data = &mut reply["data"];
    match kind {
        ReadKind::DiagnosticsMetrics => {
            for key in [
                "daq_fps",
                "daq_frames_total",
                "dropped_frames_total",
                "latency_p50_us",
                "latency_p99_us",
                "latency_samples",
                "queue_depth",
                "rss_bytes",
            ] {
                assert!(data[key].is_number(), "{key}");
                data[key].take();
            }
        }
        ReadKind::RecordingSampleStream
        | ReadKind::ObservationStreamMixed
        | ReadKind::TelemetryStreamValues
        | ReadKind::AdapterVersionedSubscription => {
            assert_eq!(data["end"], "limit");
            let frames = data["frames"].as_array_mut().expect("短订阅");
            assert_eq!(frames.len(), 8);
            for item in frames.iter_mut() {
                if kind == ReadKind::AdapterVersionedSubscription {
                    assert_eq!(item["version"], 1);
                    for key in ["seq", "delivery_seq", "timestamp_us"] {
                        assert!(item[key].take().is_u64());
                    }
                    assert!(item["data"]["id"].is_string());
                    assert!(item["data"]["physical"].is_number());
                } else {
                    let frame = if kind == ReadKind::TelemetryStreamValues {
                        for value in item["values"].as_array_mut().expect("测量值") {
                            assert!(value["physical"].take().is_number());
                        }
                        &mut item["frame"]
                    } else {
                        item
                    };
                    if kind == ReadKind::ObservationStreamMixed && frame["kind"] == "can" {
                        assert_eq!(frame["id"], "can:00000100:EngineSpeed");
                        assert_eq!(frame["physical"], 2500.0);
                    } else {
                        assert_eq!(frame["kind"], "daq");
                    }
                    assert!(frame["timestamp_us"].take().is_u64());
                }
            }
            if kind == ReadKind::AdapterVersionedSubscription {
                frames.sort_by_key(|v| v["data"]["id"].to_string());
            } else if kind == ReadKind::ObservationStreamMixed {
                assert!(frames.iter().any(|v| v["kind"] == "daq"));
                assert!(frames.iter().any(|v| v["kind"] == "can"));
                frames.sort_by_key(Value::to_string);
                frames.dedup();
            }
        }
        _ => {}
    }
    reply
}

async fn audit(port: u16, monitor: &Monitor) {
    let raw = read(port, ReadKind::CalibrationAuditList)
        .await
        .expect("写入审计");
    let reply: Value = serde_json::from_str(&raw).expect("审计 JSON");
    assert_eq!(reply["data"], json!({"total":0,"entries":[]}));
    check_calls(monitor, &["/openape.v1.Write/ListAudit".to_owned()]);
}

async fn compare(
    mcp: &mut Mcp,
    port: u16,
    monitor: &Monitor,
    kind: ReadKind,
    rpc: &str,
    tool: &str,
) {
    let mut calls = vec![format!("/openape.v1.{rpc}")];
    let denied = mcp.query(port, kind, tool, false, monitor).await;
    assert_eq!(denied, Err("MCP_DENIED".to_owned()));
    check_calls(monitor, &[]);

    monitor.lock().expect("拒绝访问").deny = true;
    let error = mcp.manual(port, kind).await.expect_err("daemon 应拒绝");
    assert_eq!(error, assist_read::ERR_REJECTED);
    check_calls(monitor, &calls);
    assert_eq!(mcp.query(port, kind, tool, true, monitor).await, Err(error));
    check_calls(monitor, &calls);

    monitor.lock().expect("恢复访问").deny = false;
    if kind == ReadKind::ProjectCatalog {
        calls.push("/openape.v1.Catalog/ListCharacteristics".to_owned());
    }
    let raw = mcp
        .manual(port, kind)
        .await
        .unwrap_or_else(|e| panic!("{tool} 人工查询失败 {e}"));
    check_calls(monitor, &calls);
    let manual: Value = serde_json::from_str(&raw).expect("人工查询 JSON");
    let assisted = mcp
        .query(port, kind, tool, true, monitor)
        .await
        .expect("批准后读取");
    check_calls(monitor, &calls);
    if kind == ReadKind::DiagnosticsMetrics {
        for key in ["daq_frames_total", "dropped_frames_total"] {
            let before = manual["data"][key].as_u64().expect("人工计数");
            let after = assisted["data"][key].as_u64().expect("协作计数");
            assert!(after >= before, "{key} 计数倒退");
        }
    }
    assert_eq!(stable(kind, manual), stable(kind, assisted), "{tool}");
    audit(port, monitor).await;
}

#[tokio::test]
async fn desktop_queries_match_approved_stdio_results_errors_permissions_and_audit() {
    let cli = cli_binary::cli();
    let dir = std::env::temp_dir().join(format!(
        "openape-query-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("时钟")
            .as_nanos()
    ));
    std::fs::create_dir(&dir).expect("隔离目录");
    let monitor = Monitor::default();
    let (demo, server) = serve(demo_args(&dir), &monitor).await;
    let (replay, playback) = serve(replay_args(&dir.join("replay")), &monitor).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("邀请端口");
    let mut child = tokio::process::Command::new(cli)
        .arg("mcp")
        .env(
            "OPENAPE_ASSIST_PORT",
            listener.local_addr().expect("邀请地址").port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("MCP CLI");
    let mut safety = Safety::new();
    safety.connect(now_ms());
    safety.sync_local(now_ms()).expect("同步");
    safety
        .authorize_ai(&Actor::human("desktop"), now_ms())
        .expect("启用协作");
    let mut mcp = Mcp {
        safety,
        listener,
        input: child.stdin.take().expect("stdin"),
        output: BufReader::new(child.stdout.take().expect("stdout")).lines(),
        id: 0,
    };
    audit(demo, &monitor).await;
    audit(replay, &monitor).await;
    let mut expected = Vec::new();
    for (kind, rpc) in QUERIES {
        let port = match kind {
            ReadKind::ObservationStreamMixed | ReadKind::AdapterVersionedSubscription => replay,
            _ => demo,
        };
        let tool = kind.capability().replace('.', "_");
        timeout(
            Duration::from_secs(25),
            compare(&mut mcp, port, &monitor, kind, rpc, &tool),
        )
        .await
        .unwrap_or_else(|_| panic!("{tool} 审批或对账超时"));
        for outcome in ["error", "error", "ok"] {
            expected.push(format!("- tools/call：{outcome} {tool}"));
        }
    }
    // 54 次调用在 64 条日志上限以内，逐条对账，拒绝漏记、重放及泄漏参数。
    mcp.send("resources/read", json!({"uri":"openape://logs/session"}))
        .await;
    let log = timeout(Duration::from_secs(5), mcp.result())
        .await
        .expect("日志超时");
    let text = log["contents"][0]["text"].as_str().expect("会话日志");
    assert_eq!(
        text.lines()
            .filter(|s| s.starts_with("- "))
            .collect::<Vec<_>>(),
        expected
    );
    drop(mcp);
    assert!(
        timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("退出超时")
            .expect("退出")
            .success()
    );
    playback.abort();
    let _ = playback.await;
    server.abort();
    let _ = server.await;
    std::fs::remove_dir_all(dir).expect("清理");
}
