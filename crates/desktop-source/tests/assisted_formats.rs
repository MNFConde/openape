//! 工程格式协作入口的真实本机回环验收。
#![allow(clippy::expect_used)]

use openape_desktop_source::{
    assist::Intent,
    descriptor::{DescriptorFile, DescriptorProbeInput},
    portable::DependencyKind,
};
use openape_proto::AssistedAction;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

const DBC: &str = include_str!("../../../fixtures/dbc/typical.dbc");
const CDF: &str = include_str!("../../../fixtures/cdf/minimal.cdf");
const ELF: &[u8] = include_bytes!("../../../fixtures/elf/test.elf");

async fn submit_result(action: AssistedAction) -> Result<(Intent, TcpStream), String> {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("回环监听");
    let mut peer = TcpStream::connect(listener.local_addr().expect("监听地址"))
        .await
        .expect("连接回环监听");
    let mut request = serde_json::to_vec(&action).expect("编码协作请求");
    request.push(b'\n');
    peer.write_all(&request).await.expect("发送协作请求");
    let intent = Intent::accept(listener).await?;
    Ok((intent, peer))
}

async fn submit(action: AssistedAction) -> (Intent, TcpStream) {
    submit_result(action).await.expect("接收人工待审意图")
}

async fn acknowledge(peer: &mut TcpStream) {
    use tokio::io::AsyncReadExt as _;
    let mut probe = Vec::new();
    loop {
        let mut byte = [0; 1];
        peer.read_exact(&mut byte).await.expect("收到审批前确认");
        probe.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
        assert!(probe.len() <= 64, "确认探测长度有界");
    }
    assert!(probe.starts_with(b"OPENAPE-CHECK "), "确认探测格式");
    peer.write_all(&probe).await.expect("回送审批前确认");
}

async fn read_receipt(peer: TcpStream) -> Result<String, String> {
    let mut line = String::new();
    BufReader::new(peer)
        .read_line(&mut line)
        .await
        .expect("读取人工审批回执");
    serde_json::from_str(&line).expect("回执为 Result JSON")
}

fn envelope(receipt: &str, capability: &str) -> Value {
    let value: Value = serde_json::from_str(receipt).expect("格式结果为 JSON 信封");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["capability"], capability);
    assert_eq!(value["redacted"], false);
    value
}

#[tokio::test]
async fn a2l_export_returns_validated_envelope_after_real_approval() {
    let (tree, _) = openape_format_elf::load_bytes(ELF)
        .expect("ELF")
        .to_ir()
        .expect("IR");
    let (characteristics, measurements) = tree
        .iter()
        .map(|v| v.symbol().as_str().to_owned())
        .partition(|s| s.starts_with("cal_"));
    let (intent, mut peer) = submit(AssistedAction::ProjectA2lExport {
        measurements,
        characteristics,
    })
    .await;
    assert_eq!(intent.capability(), "project.a2l_export");
    let input = DescriptorProbeInput::new(vec![
        DescriptorFile::new(DependencyKind::Elf, ELF.to_vec()).expect("冻结 ELF 快照"),
    ])
    .expect("有效描述文件快照");
    let (_stop, stop) = oneshot::channel();
    let (result, ()) = tokio::join!(
        intent.share_descriptor_probe(std::sync::Arc::new(input), stop),
        acknowledge(&mut peer)
    );
    assert!(
        result
            .expect("A2L 导出已批准")
            .contains("project.a2l_export")
    );
    let receipt = read_receipt(peer).await.expect("成功回执");
    let value = envelope(&receipt, "project.a2l_export");
    assert!(
        value["data"]["text"]
            .as_str()
            .is_some_and(|text| text.contains("ASAP2_VERSION"))
    );
}

#[tokio::test]
async fn dbc_and_cdf_import_return_receipts_after_real_approval() {
    let actions = [
        (
            AssistedAction::ProjectDbcImport { text: DBC.into() },
            "project.dbc_import",
            "EngineData",
        ),
        (
            AssistedAction::ProjectCdfImport {
                text: CDF.into(),
                names: vec!["n_max".into(), "kf_curve".into()],
            },
            "project.cdf_import",
            "n_max",
        ),
    ];
    for (action, capability, expected) in actions {
        let (intent, mut peer) = submit(action).await;
        assert_eq!(intent.capability(), capability);
        let (_stop, stop) = oneshot::channel();
        let (result, ()) = tokio::join!(intent.approve(0, stop), acknowledge(&mut peer));
        result.expect("格式导入已批准");
        let receipt = read_receipt(peer).await.expect("成功回执");
        let value = envelope(&receipt, capability);
        assert!(value.to_string().contains(expected), "{value}");
    }
}

#[tokio::test]
async fn format_intents_return_denial_and_disconnect_receipts() {
    let (intent, peer) = submit(AssistedAction::ProjectDbcImport { text: DBC.into() }).await;
    let denied = intent.reject().await.expect_err("明确拒绝不能成功");
    assert!(denied.starts_with("MCP_DENIED"));
    assert_eq!(
        read_receipt(peer).await.expect_err("拒绝回执为错误"),
        denied
    );

    let (intent, peer) = submit(AssistedAction::ProjectCdfImport {
        text: CDF.into(),
        names: Vec::new(),
    })
    .await;
    drop(peer);
    let (_stop, stop) = oneshot::channel();
    let disconnected = intent.approve(0, stop).await.expect_err("断连必须拒绝执行");
    assert!(
        disconnected.starts_with("MCP_STOP") || disconnected.starts_with("MCP_DISCONNECTED"),
        "{disconnected}"
    );
}

#[tokio::test]
async fn malformed_and_oversized_format_inputs_are_rejected_at_the_boundary() {
    let rejected_at_accept = [
        AssistedAction::ProjectDbcImport {
            text: String::new(),
        },
        AssistedAction::ProjectCdfImport {
            text: "x".repeat(openape_desktop_source::assist_formats::MAX_INLINE_TEXT_BYTES + 1),
            names: Vec::new(),
        },
        AssistedAction::ProjectA2lExport {
            measurements: Vec::new(),
            characteristics: Vec::new(),
        },
    ];
    for action in rejected_at_accept {
        assert!(
            submit_result(action).await.is_err(),
            "超出协议边界的格式请求必须在 Intent::accept 拒绝"
        );
    }

    let (intent, mut peer) = submit(AssistedAction::ProjectDbcImport {
        text: "not a DBC document".into(),
    })
    .await;
    let (_stop, stop) = oneshot::channel();
    let (result, ()) = tokio::join!(intent.approve(0, stop), acknowledge(&mut peer));
    assert!(
        result
            .expect_err("无法解析的 DBC 应拒绝")
            .starts_with("MCP_ARGUMENT")
    );
    assert!(read_receipt(peer).await.is_err(), "解析错误应送达回环回执");

    let (intent, mut peer) = submit(AssistedAction::ProjectA2lExport {
        measurements: Vec::new(),
        characteristics: vec!["unknown_symbol".into()],
    })
    .await;
    let input = DescriptorProbeInput::new(vec![
        DescriptorFile::new(DependencyKind::Elf, ELF.to_vec()).expect("冻结 ELF 快照"),
    ])
    .expect("有效描述文件快照");
    let (_stop, stop) = oneshot::channel();
    let (result, ()) = tokio::join!(
        intent.share_descriptor_probe(std::sync::Arc::new(input), stop),
        acknowledge(&mut peer)
    );
    assert!(
        result
            .expect_err("未知符号应拒绝")
            .starts_with("MCP_ARGUMENT")
    );
    assert!(read_receipt(peer).await.is_err(), "A2L 边界错误应进入回执");
}
