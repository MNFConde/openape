//! 原始字节协作写入在独立演示 daemon 上的真实回环验收。
#![allow(clippy::expect_used)]

use super::*;
use openape_desktop_source::assist::Intent;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

fn entry(symbol: &str, address: &str, raw_hex: &str) -> p::CalibrationDatasetEntry {
    p::CalibrationDatasetEntry {
        symbol: symbol.to_owned(),
        address: address.to_owned(),
        raw_hex: raw_hex.to_owned(),
    }
}

fn dataset(entries: Vec<p::CalibrationDatasetEntry>) -> p::CalibrationDatasetInput {
    p::CalibrationDatasetInput {
        mode: p::CalibrationDatasetMode::WithA2l,
        entries,
    }
}

async fn submit(port: u16, action: p::AssistedAction) -> (Intent, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("回环监听");
    let mut peer = TcpStream::connect(listener.local_addr().expect("监听地址"))
        .await
        .expect("连接回环监听");
    let mut request = serde_json::to_vec(&action).expect("编码协作请求");
    request.push(b'\n');
    peer.write_all(&request).await.expect("发送协作请求");
    let intent = Intent::accept(listener)
        .await
        .expect("接收待确认意图")
        .bind_config(port)
        .await
        .expect("绑定真实演示 daemon");
    (intent, peer)
}

async fn acknowledge(peer: &mut TcpStream) {
    let mut probe = Vec::new();
    loop {
        let mut byte = [0; 1];
        peer.read_exact(&mut byte)
            .await
            .expect("收到 OPENAPE-CHECK");
        probe.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
        assert!(probe.len() <= 64, "确认探测长度有界");
    }
    assert!(probe.starts_with(b"OPENAPE-CHECK "), "确认探测格式");
    peer.write_all(&probe).await.expect("回送审批确认");
}

async fn receipt(peer: &mut TcpStream) -> Result<String, String> {
    let mut wire = Vec::new();
    peer.read_to_end(&mut wire).await.expect("读取协作回执");
    serde_json::from_slice(&wire).expect("回执为 Result JSON")
}

async fn raw_write(
    port: u16,
    expected: p::CalibrationDatasetInput,
    target: p::CalibrationDatasetInput,
) -> (Intent, TcpStream) {
    submit(
        port,
        p::AssistedAction::CalibrationRawWrite { expected, target },
    )
    .await
}

#[tokio::test]
async fn raw_write_checks_baseline_requires_human_approval_and_restores_batch() {
    let daemon = DemoHarness::start("raw-write").await;
    let kp_before = dataset(vec![entry("cal_kp", "0x00002090", "0000c03f")]);
    let kp_after = dataset(vec![entry("cal_kp", "0x00002090", "00002040")]);

    // 拒绝必须返回人工拒绝回执，且不能触及设备或审计。
    let (intent, mut peer) = raw_write(daemon.port, kp_before.clone(), kp_after.clone()).await;
    let denied = intent.reject().await.expect_err("人工拒绝不得成功");
    assert!(denied.starts_with("MCP_DENIED"), "{denied}");
    assert_eq!(receipt(&mut peer).await, Err(denied));
    assert!(audits(daemon.port).await.is_empty());

    // 错误基线须在写入前冲突，保持真实原值和空审计。
    let wrong_baseline = dataset(vec![entry("cal_kp", "0x00002090", "0000803f")]);
    let (intent, mut peer) = raw_write(daemon.port, wrong_baseline, kp_after.clone()).await;
    let (_stop, rx) = oneshot::channel();
    let (result, ()) = tokio::join!(intent.approve(daemon.port, rx), acknowledge(&mut peer));
    let conflict = result.expect_err("错误基线必须冲突");
    assert!(conflict.contains("MCP_CONFLICT"), "{conflict}");
    assert_eq!(receipt(&mut peer).await, Err(conflict));
    assert!(audits(daemon.port).await.is_empty());

    // 客户端断连必须阻止执行，不得产生审计。
    let (intent, peer) = raw_write(daemon.port, kp_before.clone(), kp_after.clone()).await;
    drop(peer);
    let (_stop, rx) = oneshot::channel();
    let disconnected = intent
        .approve(daemon.port, rx)
        .await
        .expect_err("断连后不得写入");
    assert!(
        disconnected.starts_with("MCP_STOP") || disconnected.starts_with("MCP_DISCONNECTED"),
        "{disconnected}"
    );
    assert!(audits(daemon.port).await.is_empty());

    // 真实回环确认后写入 cal_kp；唯一确认探测按原样往返。
    let (intent, mut peer) = raw_write(daemon.port, kp_before, kp_after).await;
    assert!(intent.summary().contains("cal_kp"), "{}", intent.summary());
    let (_stop, rx) = oneshot::channel();
    let (result, ()) = tokio::join!(intent.approve(daemon.port, rx), acknowledge(&mut peer));
    let written = result.expect("单项原始写入获批");
    assert!(written.contains("cal_kp"), "{written}");
    assert_eq!(receipt(&mut peer).await, Ok(written));

    // 以真实桌面写入形成第二个当前基线，随后用同一恢复意图恢复两项。
    let mut human = acquired(&daemon).await;
    call(&mut human, Action::Read("cal_mode".into()))
        .await
        .expect("先冻结人工原值");
    call(&mut human, Action::Commit("cal_mode = 2".into()))
        .await
        .expect("准备第二个真实恢复项");
    assert_eq!(
        call(&mut human, Action::Read("cal_kp cal_mode".into()))
            .await
            .expect("核对写后值"),
        "cal_kp = 2.5\ncal_mode = 2"
    );
    call(&mut human, Action::Release)
        .await
        .expect("释放桌面写权");

    let restore_expected = dataset(vec![
        entry("cal_kp", "0x00002090", "00002040"),
        entry("cal_mode", "0x00002024", "02000000"),
    ]);
    let restore_target = dataset(vec![
        entry("cal_kp", "0x00002090", "0000c03f"),
        entry("cal_mode", "0x00002024", "01000000"),
    ]);
    let (intent, mut peer) = submit(
        daemon.port,
        p::AssistedAction::CalibrationDatasetRestore {
            expected: restore_expected,
            target: restore_target,
        },
    )
    .await;
    assert!(intent.summary().contains("2"), "{}", intent.summary());
    let (_stop, rx) = oneshot::channel();
    let (result, ()) = tokio::join!(intent.approve(daemon.port, rx), acknowledge(&mut peer));
    let restored = result.expect("双项原始字节恢复获批");
    assert_eq!(receipt(&mut peer).await, Ok(restored));

    let mut human = acquired(&daemon).await;
    assert_eq!(
        call(&mut human, Action::Read("cal_kp cal_mode".into()))
            .await
            .expect("人工回读恢复结果"),
        "cal_kp = 1.5\ncal_mode = 1"
    );
    let records = audits(daemon.port).await;
    assert_eq!(
        records.len(),
        4,
        "原始单项写、桌面准备和恢复两项均应逐项审计"
    );
    let kp = records
        .iter()
        .find(|record| record.symbol == "cal_kp" && compact_hex(&record.after_hex) == "00002040")
        .expect("cal_kp 原始写审计");
    assert_eq!(compact_hex(&kp.before_hex), "0000c03f");
    let restored_kp = records
        .iter()
        .find(|record| record.symbol == "cal_kp" && compact_hex(&record.after_hex) == "0000c03f")
        .expect("cal_kp 恢复审计");
    assert_eq!(compact_hex(&restored_kp.before_hex), "00002040");
    let restored_mode = records
        .iter()
        .find(|record| record.symbol == "cal_mode" && compact_hex(&record.after_hex) == "01000000")
        .expect("cal_mode 恢复审计");
    assert_eq!(compact_hex(&restored_mode.before_hex), "02000000");
    assert!(kp.actor.contains("mcp"), "{:?}", kp.actor);
    assert!(restored_kp.actor.contains("mcp"), "{:?}", restored_kp.actor);
    assert!(
        restored_mode.actor.contains("mcp"),
        "{:?}",
        restored_mode.actor
    );
    daemon.stop().await;
}
