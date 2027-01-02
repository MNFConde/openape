use super::*;
use openape_desktop_source::{
    assist::{CalibrationApproval, Intent},
    editor::{CalibrationSnapshot, EditorLease},
};
use openape_proto::write_lease_client::WriteLeaseClient;
use openape_workbench::{
    identity::Generation,
    takeover::{
        Actor, Binding, Intent as WorkflowIntent, OperationClass, OperationId, Safety, Step,
        StepKind, TaskId,
    },
};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

async fn receive(action: p::AssistedAction) -> (Intent, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("监听");
    let mut client = TcpStream::connect(listener.local_addr().expect("地址"))
        .await
        .expect("连接");
    let mut bytes = serde_json::to_vec(&action).expect("序列化");
    bytes.push(b'\n');
    client.write_all(&bytes).await.expect("请求");
    let intent = tokio::time::timeout(Duration::from_secs(5), Intent::accept(listener))
        .await
        .expect("限时接收")
        .expect("待确认");
    (intent, client)
}

async fn acknowledge(client: &mut TcpStream) {
    let mut bytes = [0u8; 31];
    tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut bytes))
        .await
        .expect("限时收到写前探测")
        .expect("收到写前探测");
    assert!(
        bytes.starts_with(b"OPENAPE-CHECK ") && bytes.ends_with(b"\n"),
        "探测格式"
    );
    tokio::time::timeout(Duration::from_secs(5), client.write_all(&bytes))
        .await
        .expect("限时回送写前确认")
        .expect("回送写前确认");
}

async fn reject_probe(client: &mut TcpStream) {
    let mut bytes = [0u8; 31];
    tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut bytes))
        .await
        .expect("限时收到写前探测")
        .expect("收到写前探测");
    assert!(bytes.starts_with(b"OPENAPE-CHECK "));
    bytes[14] ^= 1;
    tokio::time::timeout(Duration::from_secs(5), client.write_all(&bytes))
        .await
        .expect("限时回送错误确认")
        .expect("回送错误确认");
}

async fn read_reply(client: TcpStream) -> Result<String, String> {
    let mut reader = BufReader::new(client);
    let line = tokio::time::timeout(Duration::from_secs(5), async {
        let mut line = String::new();
        reader.read_line(&mut line).await.map(|_| line)
    })
    .await
    .expect("限时收到回执")
    .expect("读取回执");
    assert!(line.ends_with('\n'), "回执应以换行结束：{line:?}");
    serde_json::from_str(line.trim_end()).expect("回执应保持 Result JSON")
}

fn approve_read_only(
    intent: &Intent,
    port: u16,
    snapshot: Option<CalibrationSnapshot>,
    selected: Vec<String>,
) -> (tokio::sync::watch::Sender<()>, CalibrationApproval) {
    let human = Actor::human("desktop");
    let operation = OperationId::new(1);
    let mut safety = Safety::new();
    safety.connect(1);
    safety.sync_local(2).expect("同步安全状态");
    safety.authorize_ai(&human, 3).expect("授权 AI 请求");
    safety
        .propose(
            WorkflowIntent {
                task: TaskId::new(1),
                operation,
                capability: intent.capability().to_owned(),
                actor: Actor::ai("mcp"),
                class: OperationClass::Gated,
                channel: "主通道".into(),
                summary: intent.summary(),
                parameters: Vec::new(),
                targets: Vec::new(),
                binding: Binding::new(
                    Generation {
                        instance: 1,
                        epoch: 1,
                        revision: 1,
                    },
                    "",
                ),
                steps: vec![Step::new(
                    "标定工具",
                    if intent.capability() == "calibration.page_diff" {
                        StepKind::PageSwitch
                    } else {
                        StepKind::Read
                    },
                )],
            },
            4,
        )
        .expect("提出标定操作");
    safety.confirm(&human, operation, 5).expect("人工确认");
    let (tx, restart) = tokio::sync::watch::channel(());
    let approval = intent
        .approve_calibration(&safety, operation, port, snapshot, selected, restart)
        .expect("生成一次性批准");
    safety.begin_step(operation, 6).expect("开始标定步骤");
    (tx, approval)
}

async fn approved_roundtrip(
    intent: Intent,
    port: u16,
    snapshot: Option<CalibrationSnapshot>,
    selected: Vec<String>,
    editor: Option<Editor>,
    mut client: TcpStream,
    expected_summary: &str,
) -> (Option<EditorLease>, Result<String, String>) {
    let (summary, parameters) = intent
        .calibration_approval(snapshot.as_ref(), &selected)
        .expect("审批时应能核对当前桌面快照");
    assert!(
        summary.contains(expected_summary),
        "审批摘要缺少 {expected_summary:?}：{summary}"
    );
    assert!(!parameters.is_empty(), "审批摘要不得缺少固定参数");
    let (_restart_owner, approval) = approve_read_only(&intent, port, snapshot, selected);
    let (_stop, stop) = oneshot::channel();
    let (outcome, ()) = tokio::join!(
        intent.apply_calibration(port, approval, editor, stop),
        acknowledge(&mut client)
    );
    let wire = read_reply(client).await;
    assert_eq!(wire, outcome.1, "网络回执应与执行结果一致");
    outcome
}

fn result_json(result: Result<String, String>) -> (String, Value) {
    let text = result.expect("工具应返回成功 JSON");
    let value = serde_json::from_str(&text).expect("工具结果应为 JSON");
    (text, value)
}

async fn demo_page(port: u16) -> u32 {
    WriteClient::new(channel(port).await)
        .get_cal_page(Request::new(p::Empty {}))
        .await
        .expect("读取演示 ECU 当前页")
        .into_inner()
        .page
}

async fn set_demo_page(port: u16, page: u8) {
    let channel = channel(port).await;
    let mut leases = WriteLeaseClient::new(channel.clone());
    let grant = leases
        .acquire(Request::new(p::ActorRequest {
            kind: "human".into(),
            name: "calibration-readonly-e2e".into(),
        }))
        .await
        .expect("申请切页写权")
        .into_inner();
    let token = grant.token;
    let mut set = Request::new(p::SetCalPageRequest {
        page: u32::from(page),
    });
    set.metadata_mut()
        .insert("x-openape-lease", token.parse().expect("租约凭据"));
    let actual = WriteClient::new(channel.clone())
        .set_cal_page(set)
        .await
        .expect("切换演示 ECU 标定页")
        .into_inner()
        .page;
    assert_eq!(actual, u32::from(page));
    let mut release = Request::new(p::Empty {});
    release
        .metadata_mut()
        .insert("x-openape-lease", token.parse().expect("租约凭据"));
    leases.release(release).await.expect("释放切页写权");
}

#[tokio::test]
async fn calibration_read_values_requires_selection_and_releases_temporary_lease() {
    let daemon = DemoHarness::start("calibration-readonly-read").await;
    let mut seed = acquired(&daemon).await;
    assert_eq!(
        call(&mut seed, Action::Read("cal_kp".into()))
            .await
            .expect("建立读取基线"),
        "cal_kp = 1.5"
    );
    let snapshot = seed.snapshot();
    call(&mut seed, Action::Release)
        .await
        .expect("释放桌面种子写权");

    let (intent, client) = receive(p::AssistedAction::CalibrationReadValues {
        symbols: vec!["cal_kp".into()],
    })
    .await;
    let denied = intent
        .calibration_approval(Some(&snapshot), &["cal_mode".into()])
        .expect_err("未选中的对象必须拒绝批准");
    assert!(denied.starts_with("MCP_STOP"), "{denied}");
    let (returned, result) = approved_roundtrip(
        intent,
        daemon.port,
        Some(snapshot),
        vec!["cal_kp".into()],
        Some(seed),
        client,
        "cal_kp",
    )
    .await;
    assert!(returned.is_some(), "临时只读租约结束后应归还桌面编辑器");
    let (text, value) = result_json(result);
    assert_eq!(value["kind"], "calibration_read_values");
    assert_eq!(value["read_only"], true);
    assert_eq!(value["device_access"], true);
    assert_eq!(value["data"]["requested"], 1);
    assert_eq!(value["data"]["items"][0]["values"][0].as_f64(), Some(1.5));
    assert!(!text.contains("0x00002090"), "结果不得泄露地址");
    assert!(audits(daemon.port).await.is_empty(), "读取不得产生写入审计");

    // 临时租约若未释放，这里会因写权占用失败。
    let mut after = acquired(&daemon).await;
    assert_eq!(
        call(&mut after, Action::Read("cal_kp".into()))
            .await
            .expect("读取后核对设备"),
        "cal_kp = 1.5"
    );
    call(&mut after, Action::Release)
        .await
        .expect("释放核对写权");
    assert!(audits(daemon.port).await.is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn calibration_prepare_and_stage_preview_share_snapshot_without_writing() {
    let daemon = DemoHarness::start("calibration-readonly-local").await;
    let mut editor = acquired(&daemon).await;
    assert_eq!(
        call(&mut editor, Action::Read("cal_kp cal_axis_x".into()))
            .await
            .expect("读取暂存基线"),
        "cal_kp = 1.5\ncal_axis_x = 0 0.5 1"
    );
    assert_eq!(
        editor
            .stage("cal_kp = 2.5\ncal_axis_x = 0.25 0.75 1.25")
            .expect("暂存修改"),
        2
    );
    let snapshot = editor.snapshot();

    let (intent, client) = receive(p::AssistedAction::CalibrationPrepare {}).await;
    let (returned, result) = approved_roundtrip(
        intent,
        daemon.port,
        Some(snapshot.clone()),
        Vec::new(),
        Some(editor),
        client,
        "cal_kp",
    )
    .await;
    let (_, value) = result_json(result);
    assert_eq!(value["kind"], "calibration_prepare");
    assert_eq!(value["read_only"], true);
    assert_eq!(value["device_access"], false);
    assert_eq!(value["data"]["staged_items"], 2);
    assert_eq!(value["data"]["staged_values"], 4);
    assert_eq!(value["data"]["writes_checked"], 2);
    assert_eq!(
        value["data"]["symbols"],
        serde_json::json!(["cal_kp", "cal_axis_x"])
    );
    let mut editor = returned
        .expect("预检应归还共享桌面写权")
        .into_editor()
        .expect("应能取回桌面编辑器");
    assert_eq!(editor.snapshot(), snapshot, "预检不得修改桌面快照");
    assert!(audits(daemon.port).await.is_empty(), "预检不得写入");

    let (intent, client) = receive(p::AssistedAction::CalibrationStagePreview {
        edits: vec![p::CalibrationEdit {
            symbol: "cal_kp".into(),
            values: vec![2.5],
        }],
    })
    .await;
    let (returned, result) = approved_roundtrip(
        intent,
        daemon.port,
        Some(snapshot.clone()),
        vec!["cal_kp".into()],
        None,
        client,
        "cal_kp",
    )
    .await;
    assert!(returned.is_none(), "纯内存预览不得接管桌面编辑器");
    let (_, value) = result_json(result);
    assert_eq!(value["kind"], "calibration_stage_preview");
    assert_eq!(value["read_only"], true);
    assert_eq!(value["device_access"], false);
    assert_eq!(value["data"]["projected_items"], 2);
    assert_eq!(value["data"]["total_changed_cells"], 1);
    assert_eq!(value["data"]["items"][0]["retains_change"], true);
    assert_eq!(
        value["data"]["items"][0]["changes"][0]["before"].as_f64(),
        Some(1.5)
    );
    assert_eq!(
        value["data"]["items"][0]["changes"][0]["after"].as_f64(),
        Some(2.5)
    );
    assert_eq!(editor.snapshot(), snapshot, "试算不得修改真实暂存");
    assert!(audits(daemon.port).await.is_empty());

    editor.clear_staged();
    assert_eq!(
        call(&mut editor, Action::Read("cal_kp cal_axis_x".into()))
            .await
            .expect("核对真实设备值"),
        "cal_kp = 1.5\ncal_axis_x = 0 0.5 1"
    );
    call(&mut editor, Action::Release)
        .await
        .expect("释放共享写权");
    assert!(audits(daemon.port).await.is_empty());
    daemon.stop().await;
}

fn dataset_diff_action() -> p::AssistedAction {
    let entry = |raw_hex: &str| p::CalibrationDatasetEntry {
        symbol: "cal_kp".into(),
        address: "0x00002090".into(),
        raw_hex: raw_hex.into(),
    };
    p::AssistedAction::CalibrationDatasetDiff {
        left: p::CalibrationDatasetInput {
            mode: p::CalibrationDatasetMode::WithA2l,
            entries: vec![entry("0000c03f")],
        },
        right: p::CalibrationDatasetInput {
            mode: p::CalibrationDatasetMode::WithA2l,
            entries: vec![entry("00002040")],
        },
    }
}

#[tokio::test]
async fn calibration_dataset_diff_rejects_bad_handshake_and_never_touches_demo() {
    let daemon = DemoHarness::start("calibration-readonly-dataset").await;

    let (intent, mut client) = receive(dataset_diff_action()).await;
    intent
        .calibration_approval(None, &[])
        .expect("内联数据集应能生成审批摘要");
    let (_restart_owner, approval) = approve_read_only(&intent, daemon.port, None, Vec::new());
    let (_stop, stop) = oneshot::channel();
    let ((_, denied), ()) = tokio::join!(
        intent.apply_calibration(daemon.port, approval, None, stop),
        reject_probe(&mut client)
    );
    let wire = read_reply(client).await;
    assert_eq!(wire, denied, "错误握手应返回同一拒绝回执");
    assert!(
        matches!(&denied, Err(error) if error.starts_with("MCP_STOP")),
        "错误握手必须阻止执行：{denied:?}"
    );
    assert!(audits(daemon.port).await.is_empty());

    let (intent, client) = receive(dataset_diff_action()).await;
    let (returned, result) = approved_roundtrip(
        intent,
        daemon.port,
        None,
        Vec::new(),
        None,
        client,
        "cal_kp",
    )
    .await;
    assert!(returned.is_none());
    let (text, value) = result_json(result);
    assert_eq!(value["kind"], "calibration_dataset_diff");
    assert_eq!(value["read_only"], true);
    assert_eq!(value["device_access"], false);
    assert_eq!(value["data"]["total_differences"], 1);
    assert_eq!(value["data"]["items"][0]["symbol"], "cal_kp");
    assert_eq!(value["data"]["items"][0]["changed"], true);
    assert!(!text.contains("0x00002090"), "结果不得输出地址");
    assert!(!text.contains("0000c03f"), "结果不得输出左原始字节");
    assert!(!text.contains("00002040"), "结果不得输出右原始字节");
    assert!(audits(daemon.port).await.is_empty(), "内联比较不得写入");
    assert_eq!(demo_page(daemon.port).await, 0, "内联比较不得切页");
    daemon.stop().await;
}

#[tokio::test]
async fn calibration_page_diff_restores_entering_demo_page_without_writing() {
    let daemon = DemoHarness::start("calibration-readonly-page").await;
    set_demo_page(daemon.port, 1).await;
    assert_eq!(demo_page(daemon.port).await, 1);

    let mut editor = acquired(&daemon).await;
    assert_eq!(
        call(&mut editor, Action::Read("cal_kp".into()))
            .await
            .expect("记录进入页基线"),
        "cal_kp = 0"
    );
    let snapshot = editor.snapshot();
    let (intent, client) = receive(p::AssistedAction::CalibrationPageDiff {
        reference: 1,
        working: 0,
    })
    .await;
    let (returned, result) = approved_roundtrip(
        intent,
        daemon.port,
        Some(snapshot),
        Vec::new(),
        Some(editor),
        client,
        "恢复原页",
    )
    .await;
    let (text, value) = result_json(result);
    assert_eq!(value["kind"], "calibration_page_diff");
    assert_eq!(value["read_only"], false);
    assert_eq!(value["device_access"], true);
    assert_eq!(value["data"]["reference_page"], 1);
    assert_eq!(value["data"]["working_page"], 0);
    let total = value["data"]["total_differences"]
        .as_u64()
        .expect("完整差异计数");
    assert!(total >= 5, "演示两页应包含标定量差异：{value}");
    assert_eq!(value["data"]["shown"].as_u64(), Some(total.min(32)));
    let items = value["data"]["items"].as_array().expect("差异摘要");
    assert!(
        items
            .iter()
            .any(|item| item["symbol"] == "cal_kp" && item["changed"] == true),
        "页差异应包含 cal_kp：{value}"
    );
    assert!(!text.contains("0x00002090"), "页差异不得输出地址");
    assert!(!text.contains("0000c03f"), "页差异不得输出参考页字节");
    assert!(!text.contains("00002040"), "页差异不得输出工作页字节");
    assert_eq!(
        demo_page(daemon.port).await,
        1,
        "比较结束于工作页 0，工具必须恢复进入页 1"
    );

    let mut editor = returned
        .expect("页比较应归还桌面写权")
        .into_editor()
        .expect("应能取回桌面编辑器");
    assert_eq!(
        call(&mut editor, Action::Read("cal_kp".into()))
            .await
            .expect("恢复页后仍可复用桌面写权"),
        "cal_kp = 0"
    );
    assert!(audits(daemon.port).await.is_empty(), "页比较不得写入标定值");
    call(&mut editor, Action::Release)
        .await
        .expect("释放桌面写权");

    set_demo_page(daemon.port, 0).await;
    let mut check = acquired(&daemon).await;
    assert_eq!(
        call(&mut check, Action::Read("cal_kp".into()))
            .await
            .expect("核对参考页设备值"),
        "cal_kp = 1.5"
    );
    call(&mut check, Action::Release)
        .await
        .expect("释放核对写权");
    assert!(audits(daemon.port).await.is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn calibration_intent_rejects_explicit_denial_and_expired_approval() {
    let daemon = DemoHarness::start("calibration-readonly-reject").await;
    set_demo_page(daemon.port, 1).await;

    let action = || p::AssistedAction::CalibrationPageDiff {
        reference: 1,
        working: 0,
    };
    let (intent, client) = receive(action()).await;
    intent
        .calibration_approval(None, &[])
        .expect("拒绝前应有完整审批摘要");
    let denied = intent.reject().await;
    assert!(
        matches!(&denied, Err(error) if error.starts_with("MCP_DENIED")),
        "{denied:?}"
    );
    assert_eq!(read_reply(client).await, denied);
    assert_eq!(demo_page(daemon.port).await, 1);
    assert!(audits(daemon.port).await.is_empty());

    let (intent, client) = receive(action()).await;
    intent
        .calibration_approval(None, &[])
        .expect("过期前应有完整审批摘要");
    let (_restart_owner, approval) = approve_read_only(&intent, daemon.port, None, Vec::new());
    // 审批有效期固定为 30 秒；真实等待超过门限后再明确执行。
    tokio::time::sleep(Duration::from_secs(31)).await;
    let (_stop, stop) = oneshot::channel();
    let (returned, expired) = intent
        .apply_calibration(daemon.port, approval, None, stop)
        .await;
    assert!(returned.is_none());
    assert!(
        matches!(&expired, Err(error) if error.starts_with("MCP_EXPIRED")),
        "过期审批必须拒绝：{expired:?}"
    );
    assert_eq!(read_reply(client).await, expired);
    assert_eq!(
        demo_page(daemon.port).await,
        1,
        "过期请求不得切换 ECU 标定页"
    );
    assert!(audits(daemon.port).await.is_empty(), "过期请求不得写入");
    daemon.stop().await;
}
