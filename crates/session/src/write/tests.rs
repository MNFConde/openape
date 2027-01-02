use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::engine::SessionConfig;
use async_trait::async_trait;
use openape_bus::{Bus, BusCapabilities, BusError, CanFrame, CanId};
use openape_cal_core::{ElemType, Range, Semantics, Symbol, VariableTree};
use openape_xcp_proto::Response;

fn symbol(name: &str) -> Symbol {
    Symbol::new(name).expect("测试符号合法")
}

fn tempdir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "openape-write-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir
}

mod dispatch;

struct ScriptedBus {
    advance: Option<(usize, Duration)>,
    inbound: Mutex<VecDeque<CanFrame>>,
    sent: Mutex<Vec<CanFrame>>,
}

impl ScriptedBus {
    fn new(responses: impl IntoIterator<Item = Response>) -> Self {
        let inbound = responses
            .into_iter()
            .map(|response| {
                CanFrame::new(CanId::standard_const(0x601), response.encode())
                    .expect("测试响应不超过帧上限")
            })
            .collect();
        Self {
            advance: None,
            inbound: Mutex::new(inbound),
            sent: Mutex::new(Vec::new()),
        }
    }

    fn sent_commands(&self) -> Vec<u8> {
        self.sent
            .lock()
            .expect("锁未中毒")
            .iter()
            .map(|frame| frame.data[0])
            .collect()
    }
}

#[async_trait]
impl Bus for ScriptedBus {
    fn backend(&self) -> &'static str {
        "scripted"
    }

    fn channel(&self) -> &str {
        "scripted0"
    }

    fn capabilities(&self) -> BusCapabilities {
        BusCapabilities::CLASSIC_SOFT_TIMESTAMP
    }

    async fn send(&self, frame: CanFrame) -> Result<(), BusError> {
        self.sent.lock().expect("锁未中毒").push(frame);
        Ok(())
    }

    async fn recv(&self, timeout: Duration) -> Result<CanFrame, BusError> {
        if let Some((frame, elapsed)) = self.advance
            && self.sent_commands().len() == frame
        {
            tokio::time::advance(elapsed).await;
        }
        self.inbound
            .lock()
            .expect("锁未中毒")
            .pop_front()
            .ok_or(BusError::Timeout {
                waited_ms: timeout.as_millis() as u64,
            })
    }
}

fn ok(payload: Vec<u8>) -> Response {
    Response::Ok { payload }
}

fn connect_ok() -> Response {
    ok(vec![0x05, 0x00, 8, 8, 0, 1, 1])
}

fn write_dialog(before: &[u8], after: &[u8]) -> Vec<Response> {
    vec![
        connect_ok(),
        ok(before.to_vec()),
        ok(Vec::new()),
        ok(Vec::new()),
        ok(after.to_vec()),
        ok(after.to_vec()),
    ]
}

#[tokio::test]
async fn write_one_reads_persists_writes_verifies_and_audits() {
    let dir = tempdir();
    let context = WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
    let bus = Arc::new(ScriptedBus::new(write_dialog(
        &[0x00, 0x00, 0x00, 0x00, 0x01],
        &[0x00, 0x00, 0x00, 0x00, 0x02],
    )));
    let mut session =
        Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话能打开");
    session.connect(0).await.expect("从站能应答");
    let target = Variable::new(symbol("kp"), Address::new(0x1000), ElemType::U8)
        .with_dims(vec![5])
        .expect("维度非零");

    let written = session
        .write_one(&target, &[0x00, 0x00, 0x00, 0x00, 0x02], &context)
        .await
        .expect("写入应完成");

    assert_eq!(written.before, vec![0x00, 0x00, 0x00, 0x00, 0x01]);
    assert_eq!(written.after, vec![0x00, 0x00, 0x00, 0x00, 0x02]);
    assert_eq!(written.range, RangeVerdict::Unchecked);
    let snapshot = read_snapshot(&written.snapshot).expect("快照可读回");
    assert_eq!(snapshot.mode(), SourceMode::WithA2l);
    assert_eq!(snapshot.entries().len(), 1);
    assert_eq!(snapshot.entries()[0].address(), Address::new(0x1000));
    assert_eq!(snapshot.entries()[0].raw(), &[0x00, 0x00, 0x00, 0x00, 0x01]);
    assert_eq!(
        context.audit().records().expect("审计可读回"),
        vec![written.audit.clone()]
    );
    assert_eq!(
        bus.sent_commands(),
        vec![0xFF, 0xF4, 0xF6, 0xF0, 0xF4, 0xF4],
        "建链后应依次写前读、SET_MTA、DOWNLOAD、内置校验和写后读"
    );
}

#[tokio::test]
async fn batch_external_change_preserves_conflicting_item_and_restores_prior_write() {
    let dir = tempdir();
    let context = WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("上下文");
    let mut replies = write_dialog(&[1], &[2]);
    replies.extend([
        ok(vec![9]),
        ok(vec![2]),
        ok(vec![]),
        ok(vec![]),
        ok(vec![1]),
        ok(vec![1]),
    ]);
    let bus = Arc::new(ScriptedBus::new(replies));
    let mut session =
        Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话");
    session.connect(0).await.expect("建链");
    let writes = [
        (
            Variable::new(symbol("a"), Address::new(0x1000), ElemType::U8),
            vec![2],
        ),
        (
            Variable::new(symbol("b"), Address::new(0x1001), ElemType::U8),
            vec![4],
        ),
    ];
    let mut recovered = Vec::new();
    let err = session
        .write_batch_with_originals(
            &writes,
            &context,
            &mut recovered,
            Some(&[vec![1], vec![3]]),
            &mut None,
        )
        .await
        .expect_err("第二项已被外部修改");
    assert!(err.failure.contains("原值已变化"));
    assert!(err.unrestored.is_empty());
    assert_eq!(recovered, [(0, true)]);
    assert_eq!(
        bus.sent_commands().iter().filter(|&&op| op == 0xf0).count(),
        2
    );
    let records = context.audit().records().expect("审计");
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|record| record.symbol == symbol("a")));
    assert_eq!(records[1].after, [1]);
}

#[tokio::test]
async fn batch_preflight_rejects_invalid_size_and_length_without_io() {
    let dir = tempdir();
    let context = WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
    let bus = Arc::new(ScriptedBus::new(std::iter::empty()));
    let mut session =
        Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("打开");
    let target = Variable::new(symbol("kp"), Address::new(0x1000), ElemType::U16);
    for writes in [
        vec![],
        vec![(target.clone(), vec![1, 2]); 257],
        vec![(target, vec![1])],
    ] {
        let error = session
            .write_batch(&writes, &context)
            .await
            .expect_err("无效批次");
        assert!(error.unrestored.is_empty());
    }
    assert!(bus.sent_commands().is_empty());
}

#[tokio::test]
async fn changed_final_readback_cannot_be_audited_as_success() {
    let dir = tempdir();
    let context = WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
    let mut replies = write_dialog(&[0; 5], &[1; 5]);
    replies[5] = ok(vec![2; 5]);
    let bus = Arc::new(ScriptedBus::new(replies));
    let mut session = Session::open_with_bus(SessionConfig::new("fake0"), bus).expect("打开");
    session.connect(0).await.expect("连接");
    let target = Variable::new(symbol("kp"), Address::new(0x1000), ElemType::U8)
        .with_dims(vec![5])
        .expect("维度");
    let error = session
        .write_one(&target, &[1; 5], &context)
        .await
        .expect_err("最后读回不符");
    assert_eq!(
        error.code(),
        FaultCode::from_const(Domain::Xcp, openape_xcp::connection::seq::VERIFY)
    );
    assert!(error.to_string().contains("最终读回值不符"));
    assert!(context.audit().records().expect("审计").is_empty());
}

#[tokio::test]
async fn write_one_rejects_a_wrong_length_before_touching_the_bus() {
    let dir = tempdir();
    let context = WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
    let bus = Arc::new(ScriptedBus::new(std::iter::empty()));
    let mut session =
        Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话能打开");
    let target = Variable::new(symbol("kp"), Address::new(0x1000), ElemType::U16);

    let error = session
        .write_one(&target, &[0x01], &context)
        .await
        .expect_err("长度不符必须拒绝");

    assert_eq!(
        error.code(),
        FaultCode::from_const(Domain::Session, seq::WRITE_LEN)
    );
    assert!(bus.sent_commands().is_empty());
}

#[tokio::test]
async fn restore_rejects_a_snapshot_from_the_other_input_mode() {
    let dir = tempdir();
    let context = WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
    let snapshot = Dataset::new(
        SourceMode::ElfOnly,
        Timestamp::from_unix_ms(1),
        vec![Entry::new(symbol("kp"), Address::new(0x1000), vec![0, 1]).expect("非空")],
    )
    .expect("快照合法");
    let bus = Arc::new(ScriptedBus::new(std::iter::empty()));
    let mut session =
        Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话能打开");

    let error = session
        .restore_snapshot(&snapshot, &context)
        .await
        .expect_err("不同输入档不能混写");

    assert_eq!(
        error.code(),
        FaultCode::from_const(Domain::Session, seq::RESTORE)
    );
    assert!(bus.sent_commands().is_empty());
}

#[tokio::test]
async fn write_span_invalid_last_restore_entry_never_dispatches_the_first() {
    let dir = tempdir();
    let context = WriteContext::open(&dir, "test", SourceMode::WithA2l).expect("上下文");
    for (start, size) in [(0x2000, 65536), (u32::MAX, 2)] {
        let snapshot = Dataset::new(
            SourceMode::WithA2l,
            Timestamp::from_unix_ms(1),
            vec![
                Entry::new(symbol("first"), Address::new(0x1000), vec![2]).expect("首项"),
                Entry::new(symbol("last"), Address::new(start), vec![7; size]).expect("末项"),
            ],
        )
        .expect("快照");
        let bus = Arc::new(ScriptedBus::new(write_dialog(&[1], &[2])));
        let mut session =
            Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话");
        session.connect(0).await.expect("连接");
        let err = session
            .restore_snapshot(&snapshot, &context)
            .await
            .expect_err("整份拒绝");
        assert_eq!(bus.sent_commands(), [0xff]);
        assert_eq!(
            err.code(),
            FaultCode::from_const(Domain::Session, seq::RESTORE)
        );
        assert!(err.message().contains("last"));
        assert!(context.audit().records().expect("审计").is_empty());
    }
}

#[tokio::test]
async fn write_span_rejection_has_no_dispatch_callback_snapshot_or_audit() {
    let dir = tempdir();
    let context = WriteContext::open(&dir, "test", SourceMode::WithA2l).expect("上下文");
    let bus = Arc::new(ScriptedBus::new([connect_ok()]));
    let mut session =
        Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话");
    session.connect(0).await.expect("连接");
    for (address, size) in [(0x1000, 65536_u32), (u32::MAX, 2)] {
        let target = Variable::new(symbol("block"), Address::new(address), ElemType::U8)
            .with_dims(vec![size])
            .expect("非零维度");
        let data = vec![7; size as usize];
        let mut dispatched = false;
        let fault = session
            .write_one_observed(&target, &data, &context, || dispatched = true)
            .await
            .expect_err("拒绝");
        assert_eq!(
            fault.code(),
            FaultCode::from_const(Domain::Session, seq::WRITE_LEN)
        );
        assert!(!dispatched);
        let first = Variable::new(symbol("first"), Address::new(0), ElemType::U8);
        let failure = session
            .write_batch(&[(first, vec![1]), (target, data)], &context)
            .await
            .expect_err("整批拒绝");
        assert!(failure.unrestored.is_empty());
        assert_eq!(bus.sent_commands(), [0xff]);
        assert!(context.audit().records().expect("审计").is_empty());
        assert_eq!(
            std::fs::read_dir(context.snapshot_dir())
                .expect("快照")
                .count(),
            0
        );
    }
}

#[tokio::test]
async fn restore_snapshot_writes_each_entry_and_marks_the_rollback_actor() {
    let dir = tempdir();
    let context = WriteContext::open(&dir, "cli:alice", SourceMode::WithA2l).expect("写入上下文");
    let snapshot = Dataset::new(
        SourceMode::WithA2l,
        Timestamp::from_unix_ms(1),
        vec![Entry::new(symbol("kp"), Address::new(0x1000), vec![0, 0, 0, 0, 1]).expect("非空")],
    )
    .expect("快照合法");
    let bus = Arc::new(ScriptedBus::new(write_dialog(
        &[0x00, 0x00, 0x00, 0x00, 0x02],
        &[0x00, 0x00, 0x00, 0x00, 0x01],
    )));
    let mut session =
        Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话能打开");
    session.connect(0).await.expect("从站能应答");

    let written = session
        .restore_snapshot(&snapshot, &context)
        .await
        .expect("回滚应完成");

    assert_eq!(written.len(), 1);
    assert_eq!(written[0].before, vec![0x00, 0x00, 0x00, 0x00, 0x02]);
    assert_eq!(written[0].after, vec![0x00, 0x00, 0x00, 0x00, 0x01]);
    assert_eq!(written[0].audit.actor, "cli:alice (回滚)");
    assert_eq!(
        written[0].snapshot.as_path(),
        context.snapshot_dir(),
        "回滚不另造快照，返回上下文快照目录"
    );
    assert_eq!(
        bus.sent_commands(),
        vec![0xFF, 0xF4, 0xF6, 0xF0, 0xF4, 0xF4]
    );
}

#[test]
fn snapshot_file_name_carries_time_and_symbol() {
    let dir = tempdir();
    let dataset = Dataset::new(
        SourceMode::WithA2l,
        Timestamp::from_unix_ms(1234),
        vec![Entry::new(symbol("cal_gains.kp"), Address::new(0x1000), vec![1, 2]).expect("非空")],
    )
    .expect("合法");
    let path = persist_snapshot(&dir, &dataset).expect("能落盘");
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("1234-cal_gains_kp.json"),
        "文件名要能一眼看出时刻与对象"
    );
    let second = persist_snapshot(&dir, &dataset).expect("同毫秒再写");
    assert_ne!(path, second);
    assert_eq!(read_snapshot(&second).expect("第二份"), dataset);
    assert_eq!(read_snapshot(&path).expect("能读回"), dataset);
}

#[test]
fn variable_byte_len_guards_the_write_length() {
    // 长度校验依赖 IR 算出的字节长度：2 个 i16 就是 4 字节。
    let variable = Variable::new(symbol("kp"), Address::new(0x1000), ElemType::I16)
        .with_dims(vec![2])
        .expect("维度合法");
    let tree = VariableTree::new(vec![variable.clone()]).expect("无重复");
    let target = tree.get(&symbol("kp")).expect("查得到");
    assert_eq!(target.byte_len().map(|len| len.get()), Some(4));
}

mod batch_safety;

fn ranged(name: &str, semantics: Semantics) -> Variable {
    Variable::new(symbol(name), Address::new(0x1000), ElemType::U16).with_semantics(semantics)
}

#[test]
fn ascii_rejects_controls_truncation_and_embedded_nuls_even_without_range() {
    let text = Variable::new(symbol("title"), Address::new(0x1000), ElemType::U8)
        .with_dims(vec![4])
        .expect("维度")
        .with_semantics(Semantics::none().with_ascii());
    for valid in [b"ABCD", b" A\0\0", b"\0\0\0\0"] {
        assert!(check_range(&text, valid).is_ok());
    }
    for invalid in [b"A\0BC".as_slice(), b"A\nBC", b"ABC", b"ABC\xff"] {
        assert!(check_range(&text, invalid).is_err());
    }
}

#[test]
fn complete_array_is_checked_including_last_element() {
    let semantics = Semantics::none().with_range(Range::new(0.0, 100.0).expect("合法量程"));
    let target = ranged("map", semantics)
        .with_dims(vec![2, 2])
        .expect("形状");
    let mut bytes = [0, 1, 0, 2, 0, 3, 0, 100];
    assert_eq!(
        check_range(&target, &bytes).expect("逐项"),
        RangeVerdict::Within {
            physical: 1.,
            min: 0.,
            max: 100.
        }
    );
    bytes[7] = 101;
    assert!(
        check_range(&target, &bytes)
            .expect_err("末值越界")
            .to_string()
            .contains("第 4 个")
    );
    assert!(check_range(&target, &bytes[..6]).is_err());
}

#[test]
fn value_inside_the_range_passes_and_reports_the_physical_value() {
    let semantics = Semantics::none().with_range(Range::new(0.0, 100.0).expect("合法量程"));
    let target = ranged("kp", semantics);
    let verdict = check_range(&target, &[0x00, 0x32]).expect("50 在量程内");
    assert_eq!(
        verdict,
        RangeVerdict::Within {
            physical: 50.0,
            min: 0.0,
            max: 100.0
        }
    );
    assert!(verdict.checked());
}

#[test]
fn value_outside_the_range_names_min_max_and_the_value() {
    let semantics = Semantics::none().with_range(Range::new(0.0, 100.0).expect("合法量程"));
    let target = ranged("kp", semantics);
    let err = check_range(&target, &[0x00, 0xC8]).expect_err("200 越界");
    assert_eq!(
        err.code(),
        FaultCode::from_const(Domain::Session, seq::RANGE)
    );
    assert_eq!(err.context("field"), Some("values[0]"));
    assert_eq!(err.context("expected"), Some("0..=100"));
    assert_eq!(err.context("actual"), Some("200"));
    let message = err.to_string();
    assert!(message.contains("200"), "{message}");
    assert!(message.contains("0..=100"), "{message}");
    assert!(err.hint().is_some());
}

#[test]
fn range_is_judged_on_the_physical_value_not_the_raw_one() {
    // 原始值 100，factor 0.5 → 物理值 50；量程按物理值判。
    let semantics = Semantics::none()
        .with_scale(openape_cal_core::Scale::Linear {
            factor: 0.5,
            offset: 0.0,
        })
        .with_range(Range::new(0.0, 60.0).expect("合法量程"));
    let target = ranged("kp", semantics);
    assert!(check_range(&target, &[0x00, 0x64]).is_ok());
    let err = check_range(&target, &[0x00, 0xC8]).expect_err("物理值 100 越界");
    assert!(err.to_string().contains("100"), "{err}");
}

#[test]
fn without_a_range_the_check_is_reported_as_unchecked() {
    let target = ranged("kp", Semantics::none());
    let verdict = check_range(&target, &[0x00, 0xC8]).expect("没量程就不拦");
    assert_eq!(verdict, RangeVerdict::Unchecked, "仅 ELF 档标 [raw]");
    assert!(!verdict.checked());
}

#[test]
fn unparsable_bytes_are_a_range_fault_not_a_silent_pass() {
    let semantics = Semantics::none().with_range(Range::new(0.0, 100.0).expect("合法量程"));
    let target = ranged("kp", semantics);
    let err = check_range(&target, &[0x00]).expect_err("1 字节解不成 u16");
    assert_eq!(
        err.code(),
        FaultCode::from_const(Domain::Session, seq::RANGE)
    );
}

#[tokio::test]
async fn expired_and_unwritable_inputs_send_no_commands() {
    use crate::{Actor, ActorKind, WriteLeaseBook};
    let dir = tempdir();
    let local = WriteContext::open(&dir, "forged", SourceMode::WithA2l).expect("上下文");
    let mut book = WriteLeaseBook::new(Duration::from_secs(1)).expect("租约簿");
    let grant = book
        .acquire(
            Actor::new(ActorKind::Human, "bench").expect("主体"),
            Instant::now() - Duration::from_secs(2),
        )
        .expect("租约");
    let leased = local.with_lease(grant.view());
    assert_eq!(leased.actor(), grant.view().audit_label());
    assert_eq!(leased.with_actor("forged").actor(), leased.actor());
    let bus = Arc::new(ScriptedBus::new([]));
    let mut session =
        Session::open_with_bus(SessionConfig::new("fake0"), bus.clone()).expect("会话");
    let target = Variable::new(symbol("gain"), Address::new(0x1000), ElemType::U8);
    let fault = session
        .write_one(&target, &[1], &leased)
        .await
        .expect_err("过期");
    assert_eq!(
        fault.code(),
        FaultCode::from_const(Domain::Session, seq::LEASE_EXPIRED)
    );
    let invalid = [
        target
            .clone()
            .with_role(openape_cal_core::Role::Measurement),
        target
            .clone()
            .with_semantics(Semantics::none().with_range(Range::new(0., 1.).expect("范围"))),
        Variable::new(symbol("edge"), Address::new(u32::MAX), ElemType::U16),
    ];
    for item in invalid {
        let bytes = vec![2; usize::from(item.byte_len().expect("长度").get())];
        assert!(session.write_one(&item, &bytes, &local).await.is_err());
        assert!(
            session
                .write_batch(&[(target.clone(), vec![1]), (item, bytes)], &local)
                .await
                .is_err()
        );
    }
    assert!(
        session
            .write_batch(&[(target, vec![1])], &leased)
            .await
            .is_err()
    );
    assert!(bus.sent_commands().is_empty());
    assert!(local.audit().records().expect("审计").is_empty());
}

#[test]
fn deadline_is_exclusive_at_dispatch() {
    let now = Instant::now();
    let mut context = WriteContext::open(&tempdir(), "local", SourceMode::WithA2l).expect("上下文");
    context.expires_at = Some(now);
    assert!(
        context
            .check_dispatch(now - Duration::from_nanos(1))
            .is_ok()
    );
    assert!(context.check_dispatch(now).is_err());
    assert!(
        context
            .check_dispatch(now + Duration::from_nanos(1))
            .is_err()
    );
}

mod numeric_boundaries;
