use super::*;

mod fixtures;
mod grant_boundaries;
use fixtures::*;

#[test]
fn to_fault_maps_every_lease_error_and_only_held_has_context() {
    let cases = [
        (LeaseError::held(holder(0xAB)), seq::LEASE_HELD),
        (LeaseError::expired(), seq::LEASE_EXPIRED),
        (LeaseError::invalid_token(), seq::LEASE_INVALID_TOKEN),
        (LeaseError::malformed_token(), seq::LEASE_TOKEN_FORMAT),
        (
            LeaseError::retired(RetirementReason::TakenOver),
            seq::LEASE_TAKEN_OVER,
        ),
        (
            LeaseError::retired(RetirementReason::Released),
            seq::LEASE_RELEASED,
        ),
        (LeaseError::invalid_actor("署名无效"), seq::LEASE_ACTOR),
        (LeaseError::invalid_ttl(), seq::LEASE_TTL),
        (LeaseError::entropy_unavailable(), seq::LEASE_ENTROPY),
    ];

    for (error, sequence) in cases {
        let fault = error.to_fault();
        assert_eq!(
            fault.code(),
            FaultCode::from_const(Domain::Session, sequence)
        );
        assert_eq!(fault.severity(), Severity::Error);
        assert_eq!(fault.message(), error.message());
        assert_eq!(fault.hint(), Some(error.next_action().hint()));

        let json = serde_json::to_value(&fault).expect("故障应可序列化");
        if let Some(current) = error.holder() {
            assert_eq!(
                json["context"]["holder"].as_str(),
                Some(current.audit_label().as_str())
            );
        } else {
            assert!(
                json.get("context").is_none(),
                "非 Held 错误不应伪造 holder 上下文"
            );
        }
    }
}

#[test]
fn held_to_fault_context_never_exposes_the_secret_token() {
    let now = Instant::now();
    let mut book = WriteLeaseBook::new(DEFAULT_LEASE_TTL).expect("测试租约簿应能创建");
    let grant = book
        .acquire(
            Actor::new(ActorKind::Human, "alice").expect("测试署名应合法"),
            now,
        )
        .expect("空闲时应取得写权");
    let denied = book
        .acquire(
            Actor::new(ActorKind::Ai, "optimizer").expect("测试署名应合法"),
            now,
        )
        .expect_err("已有租约时应拒绝");
    let secret = grant.token().to_wire();

    let fault = denied.to_fault();
    let json = serde_json::to_string(&fault).expect("故障应可序列化");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).expect("应能读回 JSON")
            ["context"]["holder"]
            .as_str(),
        Some(grant.owner().audit_label().as_str())
    );
    assert!(!json.contains(&secret), "序列化上下文不得包含秘密令牌");
    assert!(
        !format!("{fault:?}").contains(&secret),
        "调试输出不得包含秘密令牌"
    );
}
