use super::*;
pub(super) fn holder(session_byte: u8) -> LeaseView {
    LeaseView {
        owner: LeaseOwner {
            actor: Actor::new(ActorKind::Human, "alice").expect("测试署名应合法"),
            session_id: LeaseSessionId([session_byte; LEASE_SESSION_BYTES]),
        },
        expires_at: Instant::now() + DEFAULT_LEASE_TTL,
    }
}
