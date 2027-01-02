//! 验收（M5-27）：服务端令牌、同名隔离、接管、超时、释放与结构化拒绝。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

use std::time::{Duration, Instant};

use openape_session::{
    Actor, ActorKind, LeaseErrorCode, LeaseNextAction, LeaseState, LeaseToken, WriteLeaseBook,
};

const TTL: Duration = Duration::from_secs(30);

fn book() -> WriteLeaseBook {
    WriteLeaseBook::new(TTL).expect("测试租约簿应能创建")
}

fn actor(kind: ActorKind, name: &str) -> Actor {
    Actor::new(kind, name).expect("测试署名为合法输入")
}

#[test]
fn cli_actor_gets_a_server_issued_token_and_session_identity() {
    let now = Instant::now();
    let mut leases = book();
    let cli = actor(ActorKind::Cli, "batch-writer");

    let grant = leases.acquire(cli.clone(), now).expect("空闲时应发租约");

    assert_eq!(grant.owner().actor(), &cli);
    assert_eq!(grant.token().to_wire().len(), 64);
    assert_eq!(grant.owner().session_id().to_wire().len(), 32);
    assert_eq!(grant.expires_at(), now + TTL);
}

#[test]
fn duplicate_name_cannot_borrow_an_active_lease() {
    let now = Instant::now();
    let mut leases = book();
    let alice = actor(ActorKind::Human, "alice");
    let first = leases
        .acquire(alice.clone(), now)
        .expect("第一位 Alice 应能取得写权");

    let denied = leases
        .acquire(alice, now + Duration::from_secs(1))
        .expect_err("同名客户端不能借用已有写权");

    assert_eq!(denied.code(), LeaseErrorCode::Held);
    assert_eq!(denied.next_action(), LeaseNextAction::WaitOrTakeOver);
    assert_eq!(
        denied
            .holder()
            .expect("被占用错误必须带当前持有者")
            .owner()
            .session_id(),
        first.owner().session_id()
    );
}

#[test]
fn same_name_sessions_get_distinct_tokens_and_audit_attribution() {
    let now = Instant::now();
    let mut leases = book();
    let alice = actor(ActorKind::Human, "alice");
    let first = leases.acquire(alice.clone(), now).expect("首次发放");
    leases
        .release(first.token(), now + Duration::from_secs(1))
        .expect("当前持有者应能释放");

    let second = leases
        .acquire(alice, now + Duration::from_secs(2))
        .expect("释放后同名会话重新申请");

    assert_ne!(first.token(), second.token(), "令牌必须逐次随机签发");
    assert_ne!(
        first.owner().session_id(),
        second.owner().session_id(),
        "公开会话标识必须隔离同名客户端"
    );
    assert_ne!(
        first.owner().audit_label(),
        second.owner().audit_label(),
        "审计必须能区分同名但不同会话"
    );
}

#[test]
fn takeover_invalidates_the_previous_holder_and_records_the_new_owner() {
    let now = Instant::now();
    let mut leases = book();
    let human = actor(ActorKind::Human, "operator");
    let ai = actor(ActorKind::Ai, "optimizer");
    let previous = leases.acquire(human, now).expect("人先取得写权");

    let replacement = leases
        .take_over(ai.clone(), now + Duration::from_secs(1))
        .expect("显式接管应发放新租约");
    let denial = leases
        .authorize(previous.token(), now + Duration::from_secs(1))
        .expect_err("接管后旧令牌必须失效");
    let authority = leases
        .authorize(replacement.token(), now + Duration::from_secs(1))
        .expect("新令牌继续有效");

    assert_eq!(denial.code(), LeaseErrorCode::TakenOver);
    assert_eq!(denial.next_action(), LeaseNextAction::AcquireLease);
    assert_eq!(authority.owner().actor(), &ai);
}

#[test]
fn expiry_boundary_is_rejected_and_allows_a_new_lease() {
    let now = Instant::now();
    let mut leases = book();
    let first = leases
        .acquire(actor(ActorKind::Human, "alice"), now)
        .expect("先取得写权");

    let denial = leases
        .authorize(first.token(), now + TTL)
        .expect_err("到期时刻本身已失效");
    assert_eq!(denial.code(), LeaseErrorCode::Expired);
    assert_eq!(leases.status(now + TTL), LeaseState::Free);

    let next = leases
        .acquire(actor(ActorKind::Ai, "optimizer"), now + TTL)
        .expect("超时后新会话可申请");
    let stale = leases
        .authorize(first.token(), now + TTL)
        .expect_err("被新租约替代后，旧超时令牌仍应报超时");

    assert_ne!(first.token(), next.token());
    assert_eq!(stale.code(), LeaseErrorCode::Expired);
}

#[test]
fn release_invalidates_the_token_and_frees_the_book() {
    let now = Instant::now();
    let mut leases = book();
    let grant = leases
        .acquire(actor(ActorKind::Cli, "batch"), now)
        .expect("取得写权");

    let owner = leases
        .release(grant.token(), now + Duration::from_secs(1))
        .expect("当前持有者应能释放");
    let denial = leases
        .authorize(grant.token(), now + Duration::from_secs(1))
        .expect_err("释放后旧令牌必须失效");

    assert_eq!(owner.actor(), grant.owner().actor());
    assert_eq!(denial.code(), LeaseErrorCode::Released);
    assert_eq!(
        leases.status(now + Duration::from_secs(1)),
        LeaseState::Free
    );
}

#[test]
fn a_wrong_token_does_not_release_the_current_holder() {
    let now = Instant::now();
    let mut leases = book();
    let grant = leases
        .acquire(actor(ActorKind::Human, "alice"), now)
        .expect("取得写权");
    let forged = LeaseToken::parse_wire(&"00".repeat(32)).expect("合法长度的伪造令牌");

    let denial = leases
        .release(&forged, now + Duration::from_secs(1))
        .expect_err("非持有者不能释放租约");

    assert_eq!(denial.code(), LeaseErrorCode::InvalidToken);
    assert!(
        leases
            .authorize(grant.token(), now + Duration::from_secs(1))
            .is_ok()
    );
}

#[test]
fn malformed_token_and_invalid_actor_are_machine_readable() {
    let malformed = LeaseToken::parse_wire("not-hex").expect_err("非法线格式应拒绝");
    let invalid_actor = Actor::new(ActorKind::Ai, "   ").expect_err("空名称应拒绝");
    let invalid_ttl = WriteLeaseBook::new(Duration::ZERO).expect_err("零时限应拒绝");

    assert_eq!(malformed.code(), LeaseErrorCode::MalformedToken);
    assert_eq!(malformed.next_action(), LeaseNextAction::AcquireLease);
    assert_eq!(invalid_actor.code(), LeaseErrorCode::InvalidActor);
    assert_eq!(invalid_actor.next_action(), LeaseNextAction::CorrectRequest);
    assert_eq!(invalid_ttl.code(), LeaseErrorCode::InvalidTtl);
}

#[test]
fn token_debug_output_is_redacted() {
    let mut leases = book();
    let grant = leases
        .acquire(actor(ActorKind::Cli, "batch"), Instant::now())
        .expect("取得写权");
    let secret = grant.token().to_wire();

    let debug = format!("{:?}", grant.token());

    assert!(!debug.contains(&secret));
    assert!(debug.contains("redacted"));
}

#[test]
fn actor_cannot_spoof_a_session_suffix_or_insert_a_log_line() {
    for name in ["other@123", "alice\nbob", &"a".repeat(129)] {
        assert_eq!(
            Actor::cli(name).expect_err("拒绝歧义署名").code(),
            LeaseErrorCode::InvalidActor
        );
    }
}
