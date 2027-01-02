use super::*;

#[test]
fn actor_byte_limit_and_token_width_are_exact() {
    let name = "测".repeat(42) + "ab";
    assert_eq!(Actor::cli(&name).expect("128 字节").name(), name);
    assert_eq!(
        Actor::cli(name + "c").expect_err("过长").code(),
        LeaseErrorCode::InvalidActor
    );
    let wire = "ab".repeat(32);
    assert_eq!(LeaseToken::parse_wire(&wire).expect("完整").to_wire(), wire);
    for n in [31, 33] {
        assert_eq!(
            LeaseToken::parse_wire(&"ab".repeat(n))
                .expect_err("错误长度")
                .code(),
            LeaseErrorCode::MalformedToken
        );
    }
}

#[test]
fn binding_requires_both_actor_and_live_grant() {
    let now = Instant::now();
    let actor = Actor::cli("agent").expect("署名");
    let mut writes = WriteLeaseBook::default();
    let mut old = writes.acquire(actor.clone(), now).expect("旧授权");
    let mut current = writes.take_over(actor.clone(), now).expect("新授权");
    let session = WriteLeaseBook::default()
        .acquire(actor, now)
        .expect("同名交互");
    let different = WriteLeaseBook::default()
        .acquire(Actor::cli("other").expect("署名"), now)
        .expect("异名交互");
    let before = current.view().clone();
    assert_eq!(
        writes
            .bind_interaction(&mut old, session.view())
            .expect_err("旧令牌")
            .code(),
        LeaseErrorCode::InvalidToken
    );
    assert_eq!(
        writes
            .bind_interaction(&mut current, different.view())
            .expect_err("异名")
            .code(),
        LeaseErrorCode::InvalidToken
    );
    assert_eq!(
        writes.authorize(current.token(), now).expect("归属未改"),
        before
    );
}

#[test]
fn exact_deadline_preserves_each_token_reason() {
    let start = Instant::now();
    let actor = Actor::cli("agent").expect("署名");
    let mut book = WriteLeaseBook::default();
    let old = book.acquire(actor.clone(), start).expect("旧");
    let new = book.take_over(actor, start).expect("新");
    let end = new.expires_at();
    assert!(matches!(
        book.status(end - Duration::from_nanos(1)),
        LeaseState::Held(_)
    ));
    assert!(matches!(book.status(end), LeaseState::Free));
    assert_eq!(
        book.authorize(old.token(), end).expect_err("已接管").code(),
        LeaseErrorCode::TakenOver
    );
    assert_eq!(
        book.authorize(new.token(), end).expect_err("已过期").code(),
        LeaseErrorCode::Expired
    );
    let another = book
        .acquire(Actor::cli("next").expect("署名"), end)
        .expect("到期后可重新申请");
    assert_eq!(
        book.release(another.token(), another.expires_at())
            .expect_err("不能释放过期令牌")
            .code(),
        LeaseErrorCode::Expired
    );
}

#[test]
fn retired_reason_window_evicts_only_the_oldest() {
    let now = Instant::now();
    let mut book = WriteLeaseBook::default();
    let mut tokens = Vec::new();
    for _ in 0..=RETIRED_LIMIT {
        let grant = book
            .acquire(Actor::cli("agent").expect("署名"), now)
            .expect("新授权");
        book.release(grant.token(), now).expect("释放");
        tokens.push(grant.token().clone());
    }
    assert_eq!(
        book.authorize(&tokens[0], now).expect_err("已淘汰").code(),
        LeaseErrorCode::InvalidToken
    );
    for token in &tokens[1..] {
        assert_eq!(
            book.authorize(token, now).expect_err("已释放").code(),
            LeaseErrorCode::Released
        );
    }
}
