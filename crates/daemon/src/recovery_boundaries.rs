//! 只使用本进程演示 ECU 和独立目录。直接进入服务 trait，区分普通申请与强制接管。
use crate::{
    interaction::InteractionState,
    lease::PendingWrite,
    service::{AppState, OpenApeService},
    write_tx::{ItemIntent, WriteTxJournal},
};
use openape_cal_core::{Address, Dataset, Entry, SourceMode, Symbol, Timestamp};
use openape_diag::Metrics;
use openape_proto::{
    self as p, checked_calibration_server::CheckedCalibration, interaction_server::Interaction,
    write_lease_server::WriteLease, write_server::Write,
};
use openape_session::{AuditLog, SourceRegistry, fresh_instance_id};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Arc};
use tonic::{Code, Request};

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("openape-risk-{}", fresh_instance_id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn actor(kind: &str, name: &str) -> Request<p::ActorRequest> {
    Request::new(p::ActorRequest {
        kind: kind.into(),
        name: name.into(),
    })
}

fn with_token<T>(mut req: Request<T>, header: &'static str, token: &str) -> Request<T> {
    req.metadata_mut().insert(header, token.parse().unwrap());
    req
}

const SESSION: &str = "x-openape-interaction";
const WRITE: &str = "x-openape-lease";

async fn demo(dir: &Directory) -> OpenApeService {
    let registry = Arc::new(SourceRegistry::new(fresh_instance_id()));
    let mut state = crate::boot::demo::open(Arc::new(Metrics::new()), registry)
        .await
        .unwrap();
    state.interaction.bind(&dir.0);
    OpenApeService::new(Arc::new(state))
}

#[tokio::test]
async fn ordinary_acquire_cannot_steal_and_forced_takeover_rotates_both_credentials() {
    let dir = Directory::new();
    let svc = demo(&dir).await;
    let first = Interaction::acquire(&svc, actor("cli", "bench"))
        .await
        .unwrap()
        .into_inner();
    let same = || with_token(actor("cli", "bench"), SESSION, &first.token);
    let wrong = with_token(actor("cli", "other"), SESSION, &first.token);
    assert_eq!(
        WriteLease::acquire(&svc, wrong).await.unwrap_err().code(),
        Code::PermissionDenied
    );
    let write = WriteLease::acquire(&svc, same())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        Interaction::acquire(&svc, actor("human", "operator"))
            .await
            .unwrap_err()
            .code(),
        Code::FailedPrecondition
    );
    assert_eq!(
        Interaction::take_over(&svc, same())
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    let mut stale = actor("human", "operator");
    stale
        .metadata_mut()
        .insert("x-openape-expected-session", "stale".parse().unwrap());
    assert_eq!(
        Interaction::take_over(&svc, stale)
            .await
            .unwrap_err()
            .code(),
        Code::Aborted
    );
    let pending = dir.0.join("takeover.pending");
    assert!(!pending.exists());
    let heartbeat = || with_token(Request::new(p::Empty {}), SESSION, &first.token);
    Interaction::heartbeat(&svc, heartbeat()).await.unwrap();
    let current = Interaction::take_over(&svc, actor("human", "operator"))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(first.token, current.token);
    assert!(!pending.exists());
    assert_eq!(
        Interaction::heartbeat(&svc, heartbeat())
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert!(
        WriteLease::get_holder(&svc, Request::new(p::Empty {}))
            .await
            .unwrap()
            .into_inner()
            .actor
            .is_empty()
    );
    let audit: Value =
        serde_json::from_slice(&fs::read(dir.0.join("takeover.jsonl")).unwrap()).unwrap();
    assert_eq!(audit["requires_review"], false);
    assert_eq!(audit["human"], "operator");
    let new = with_token(actor("human", "operator"), SESSION, &current.token);
    let replacement = WriteLease::acquire(&svc, new).await.unwrap().into_inner();
    let expired = with_token(Request::new(p::Empty {}), WRITE, &write.token);
    assert_eq!(
        WriteLease::release(&svc, expired).await.unwrap_err().code(),
        Code::PermissionDenied
    );
    WriteLease::release(
        &svc,
        with_token(Request::new(p::Empty {}), WRITE, &replacement.token),
    )
    .await
    .unwrap();
    Interaction::release(
        &svc,
        with_token(Request::new(p::Empty {}), SESSION, &current.token),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn page_compare_and_swap_rejects_stale_baseline_without_poisoning_new_owner() {
    let dir = Directory::new();
    let svc = demo(&dir).await;
    let first = WriteLease::acquire(&svc, actor("cli", "bench"))
        .await
        .unwrap()
        .into_inner();
    let refused = WriteLease::take_over(&svc, actor("cli", "other"))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::PermissionDenied);
    assert_eq!(
        refused.metadata().get("x-openape-reason").unwrap(),
        "manual_takeover_only"
    );
    assert_eq!(
        WriteLease::acquire(&svc, actor("human", "new"))
            .await
            .unwrap_err()
            .code(),
        Code::AlreadyExists
    );
    let next = WriteLease::take_over(&svc, actor("human", "new"))
        .await
        .unwrap()
        .into_inner();
    let original = Write::get_cal_page(&svc, Request::new(p::Empty {}))
        .await
        .unwrap()
        .into_inner()
        .page;
    let target = original ^ 1;
    let set = |token: &str, expected: u32, page: u32| {
        let mut req = with_token(Request::new(p::SetCalPageRequest { page }), WRITE, token);
        req.metadata_mut().insert(
            "x-openape-expected-page",
            expected.to_string().parse().unwrap(),
        );
        req
    };
    let retired = Write::set_cal_page(&svc, set(&first.token, original, target))
        .await
        .unwrap_err();
    assert_eq!(retired.code(), Code::PermissionDenied);
    assert_eq!(
        retired.metadata().get("x-openape-reason").unwrap(),
        "lease_taken_over"
    );
    let payload = retired
        .metadata()
        .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
        .unwrap()
        .to_bytes()
        .unwrap();
    let diagnostic: openape_diag::Diagnostic = serde_json::from_slice(&payload).unwrap();
    assert_eq!(
        diagnostic.actual().map(ToString::to_string).as_deref(),
        Some("lease_taken_over")
    );
    assert!(diagnostic.expected().is_none(), "接管失效不可误报自然过期");
    assert!(!diagnostic.auto_retry_allowed());
    assert_eq!(
        Write::set_cal_page(&svc, set(&next.token, target, target))
            .await
            .unwrap_err()
            .code(),
        Code::Aborted
    );
    for (from, to) in [(original, target), (target, original)] {
        let result = Write::set_cal_page(&svc, set(&next.token, from, to))
            .await
            .unwrap();
        assert_eq!(result.get_ref().page, to);
        assert_eq!(
            Write::get_cal_page(&svc, Request::new(p::Empty {}))
                .await
                .unwrap()
                .get_ref()
                .page,
            to
        );
        assert!(!dir.0.join("takeover.pending").exists());
    }
    WriteLease::release(
        &svc,
        with_token(Request::new(p::Empty {}), WRITE, &next.token),
    )
    .await
    .unwrap();
}

#[test]
fn lost_completion_and_failed_rollback_have_different_live_read_policies() {
    for (reason, outcome, live_read) in [
        ("batch_interrupted", "unknown", false),
        ("batch_unrestored", "unrestored", true),
        ("single_write_unconfirmed", "unknown", true),
    ] {
        let dir = Directory::new();
        let mut gate = InteractionState::default();
        gate.bind(&dir.0);
        PendingWrite::page(&gate).verified();
        assert!(gate.check_write().is_ok());
        assert!(!dir.0.join("takeover.pending").exists());
        match reason {
            "batch_interrupted" => gate.quarantine_interrupted("write-9"),
            "batch_unrestored" => gate.quarantine_unrestored("write-9"),
            _ => drop(PendingWrite::page(&gate)),
        }
        assert_eq!(gate.check().is_ok(), live_read);
        assert_eq!(
            gate.check_write().unwrap_err().code(),
            Code::FailedPrecondition
        );
        let path = dir.0.join("takeover.pending");
        let bytes = fs::read(&path).unwrap();
        let record: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(record["reason"], reason);
        assert_eq!(record["outcome"], outcome);
        assert_eq!(record["requires_review"], true);
        gate.quarantine_interrupted("write-10");
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let mut reboot = InteractionState::default();
        reboot.bind(&dir.0);
        assert!(reboot.check().is_err());
        assert!(reboot.check_write().is_err());
    }
}

fn checked(count: usize, len: usize) -> p::CheckedBatch {
    let item = p::WriteRequest {
        symbol: "fuel".into(),
        address: "0x1000".into(),
        len: u32::try_from(len).unwrap(),
        data_hex: "01".repeat(len),
        ..Default::default()
    };
    p::CheckedBatch {
        writes: vec![item; count],
        originals: vec![vec![0; len]; count],
        ..Default::default()
    }
}

#[tokio::test]
async fn checked_batch_shape_is_rejected_before_lease_or_script_execution() {
    let idle = AppState::idle(Arc::new(Metrics::new()));
    let svc = OpenApeService::new(Arc::new(idle));
    // 仅验证形状准入。到达写权门后必须因无令牌失败，绝不能放行写入。
    for boundary in [checked(1, 1), checked(64, 32)] {
        let err = CheckedCalibration::write_batch(&svc, Request::new(boundary))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::PermissionDenied);
        assert_eq!(
            err.metadata().get("x-openape-reason").unwrap(),
            "lease_required"
        );
    }
    let mut missing = checked(2, 1);
    missing.originals.truncate(1);
    let mut extra = checked(1, 1);
    extra.originals.push(vec![0]);
    let mut different = checked(2, 1);
    different.originals[1].push(0);
    let zero = checked(1, 0);
    let mut ambiguous = checked(1, 1);
    ambiguous.writes[0].value = Some(1.0);
    let mut blank = checked(1, 1);
    blank.writes[0].symbol = " ".into();
    for invalid in [
        checked(0, 1),
        checked(65, 1),
        checked(1, 33),
        missing,
        extra,
        different,
        zero,
        blank,
        ambiguous,
    ] {
        let err = CheckedCalibration::write_batch(&svc, Request::new(invalid))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::InvalidArgument);
        assert_eq!(err.message(), "缺少标定目标或原始字节");
    }
    let mut wrong_operation = checked(1, 1);
    wrong_operation.trial = Some(p::ScriptChange {
        operation: "deploy".into(),
        ..Default::default()
    });
    let err = CheckedCalibration::write_batch(&svc, Request::new(wrong_operation))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::InvalidArgument);
    assert_eq!(err.message(), "仅允许隔离试运行");
}

fn targets() -> Vec<ItemIntent> {
    (0..5)
        .map(|i| ItemIntent {
            symbol: format!("fuel{i}"),
            address: 0x1000 + i,
            len: 1,
        })
        .collect()
}

fn transaction_audit(tx: &str, actor: &str, index: u32) -> String {
    let (before, after) = if actor.ends_with("(回滚)") {
        ("01", "00")
    } else {
        ("00", "01")
    };
    json!({
        "transaction":tx, "at_unix_ms":20, "actor":actor, "symbol":format!("fuel{index}"),
        "address":format!("0x{:x}",0x1000+index),"before":before, "after":after,"mode":"elf_only"
    })
    .to_string()
}

fn snapshot(root: &std::path::Path, tx: &str, index: u32) -> PathBuf {
    let name = format!("fuel{index}");
    let entry = Entry::new(
        Symbol::new(&name).unwrap(),
        Address::new(0x1000 + index),
        vec![0],
    )
    .unwrap();
    let data = Dataset::new(
        SourceMode::ElfOnly,
        Timestamp::from_unix_ms(10),
        vec![entry],
    )
    .unwrap();
    let path = root.join(format!("10-{tx}_{name}.json"));
    fs::write(&path, data.to_json()).unwrap();
    path
}

#[test]
fn crash_scan_joins_last_audit_and_snapshot_by_transaction_and_address_without_replay() {
    let dir = Directory::new();
    let root = &dir.0;
    let journal = WriteTxJournal::open(root).unwrap();
    let audit = AuditLog::open(root).unwrap();
    let snapshots = root.join("snapshots");
    assert!(journal.scan_pending(&snapshots, &audit).unwrap().is_empty());
    let tx = journal
        .begin("bench", SourceMode::ElfOnly, targets(), None)
        .unwrap();
    let old = journal
        .begin("bench", SourceMode::ElfOnly, targets(), None)
        .unwrap();
    assert_ne!(tx, old);
    journal.finish(&old, true, "", &[]).unwrap();
    let lines = [
        transaction_audit(&tx, "bench", 0),
        transaction_audit(&tx, "bench", 1),
        transaction_audit(&tx, "bench (回滚)", 1),
        transaction_audit(&tx, "other (回滚)", 3),
        transaction_audit(&old, "bench (回滚)", 0),
    ]
    .join("\n");
    fs::write(audit.path(), &lines).unwrap();
    assert_eq!(audit.tagged_records().unwrap().len(), 5);
    let before = fs::read(root.join("write-tx.jsonl")).unwrap();
    let reboot = WriteTxJournal::open(root).unwrap();
    // 缺快照目录不能吞掉已落盘的设备写入审计。
    let without = reboot.scan_pending(&snapshots, &audit).unwrap();
    assert_eq!(without.len(), 1);
    assert_eq!(without[0].tx_id, tx);
    assert_eq!(
        without[0]
            .unrestored
            .iter()
            .map(|i| i.address)
            .collect::<Vec<_>>(),
        [0x1000, 0x1003]
    );
    assert!(!snapshots.exists());
    fs::create_dir(&snapshots).unwrap();
    let first = snapshot(&snapshots, &tx, 0);
    snapshot(&snapshots, &tx, 1);
    let unknown = snapshot(&snapshots, &tx, 2);
    snapshot(&snapshots, &old, 4);
    snapshot(&snapshots, &format!("{tx}0"), 4);
    for _ in 0..2 {
        let pending = reboot.scan_pending(&snapshots, &audit).unwrap();
        assert_eq!(pending.len(), 1);
        let items = &pending[0].unrestored;
        assert_eq!(
            items.iter().map(|i| i.address).collect::<Vec<_>>(),
            [0x1000, 0x1002, 0x1003]
        );
        assert_eq!(items[0].snapshot.as_ref(), Some(&first));
        assert!(items[0].reason.contains("已写入"));
        assert_eq!(items[1].snapshot.as_ref(), Some(&unknown));
        assert!(items[1].reason.contains("结果未知"));
        assert!(items[2].snapshot.is_none());
        assert!(items[2].reason.contains("other (回滚)"));
        assert_eq!(fs::read(root.join("write-tx.jsonl")).unwrap(), before);
        assert_eq!(fs::read_to_string(audit.path()).unwrap(), lines);
    }
}

// timeout_at 在期限已到但锁立即可用时仍可取到锁。冻结时钟保证相等边界可复现。
#[tokio::test(start_paused = true)]
async fn zero_budget_cannot_replace_holder_or_leave_a_takeover_marker() {
    let dir = Directory::new();
    let mut state = AppState::idle(Arc::new(Metrics::new()));
    state.interaction.bind(&dir.0);
    let svc = OpenApeService::new(Arc::new(state));
    let expired = || {
        let mut req = actor("human", "operator");
        req.metadata_mut()
            .insert("grpc-timeout", "0n".parse().unwrap());
        req
    };
    assert_eq!(
        Interaction::acquire(&svc, expired())
            .await
            .unwrap_err()
            .code(),
        Code::DeadlineExceeded
    );
    let grant = Interaction::acquire(&svc, actor("cli", "bench"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        Interaction::take_over(&svc, expired())
            .await
            .unwrap_err()
            .code(),
        Code::DeadlineExceeded
    );
    assert!(!dir.0.join("takeover.pending").exists());
    assert!(!dir.0.join("takeover.jsonl").exists());
    let old = with_token(Request::new(p::Empty {}), SESSION, &grant.token);
    Interaction::release(&svc, old).await.unwrap();
}

#[tokio::test]
async fn rejected_single_write_before_dispatch_keeps_the_lease_usable() {
    use openape_cal_core::{ElemType, Role, Variable};
    use openape_session::{LeaseToken, WriteContext};

    let dir = Directory::new();
    let svc = demo(&dir).await;
    let context = WriteContext::open(&dir.0, "test", SourceMode::WithA2l).unwrap();
    let grant = WriteLease::acquire(&svc, actor("cli", "bench"))
        .await
        .unwrap()
        .into_inner();
    let target = Variable::new(
        Symbol::new("cal_kp").unwrap(),
        Address::new(0x2000),
        ElemType::F32,
    )
    .with_role(Role::Characteristic);
    {
        let link = svc.state.link().await;
        let mut session = link.exclusive().await.unwrap();
        let token = LeaseToken::parse_wire(&grant.token).unwrap();
        let mut lease = svc.authorize(token).await.unwrap();
        // 四字节标量只给一字节，必须在准备阶段拒绝。
        lease
            .write_one(
                &svc.state.interaction,
                &mut session,
                &target,
                &[0],
                &context,
                "write_memory",
            )
            .await
            .expect_err("拒绝错误宽度");
        lease.recheck().unwrap();
    }
    svc.state.interaction.check().unwrap();
    assert!(!dir.0.join("takeover.pending").exists());
    assert!(context.audit().records().unwrap().is_empty());
    assert_eq!(fs::read_dir(context.snapshot_dir()).unwrap().count(), 0);
    WriteLease::release(
        &svc,
        with_token(Request::new(p::Empty {}), WRITE, &grant.token),
    )
    .await
    .unwrap();
}
