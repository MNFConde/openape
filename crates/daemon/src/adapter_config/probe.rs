//! 取消或到达期限后不再打开驱动。已启动的同步调用返回前不复用探测槽。
use std::time::Duration;

pub(super) fn expired(closed: bool, elapsed: Duration, budget: Duration) -> bool {
    closed || elapsed >= budget
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use std::sync::Arc;

    #[test]
    fn cancellation_and_exact_deadline_independently_stop_open() {
        let limit = Duration::from_millis(50);
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        assert!(!super::expired(
            tx.is_closed(),
            limit - Duration::from_nanos(1),
            limit
        ));
        assert!(super::expired(tx.is_closed(), limit, limit));
        drop(rx);
        assert!(super::expired(tx.is_closed(), Duration::ZERO, limit));
    }

    #[tokio::test]
    async fn probe_returns_backend_after_release_and_v2_can_clear_adapter() {
        let state = Arc::new(AppState::idle(Arc::new(openape_diag::Metrics::new())));
        let service = OpenApeService::new(state.clone());
        let local = "schema_version = 2\nchannel = \"vcan0\"\n";
        let current =
            BootConfig::from_toml(&format!("{local}[adapter]\ntimeout_ms = 400\n")).unwrap();
        let v2 = BootConfig::from_toml(local).unwrap();
        assert!(!clears_v2_fields(&current, &v2));
        assert!(clears_v2_fields(
            &current,
            &BootConfig::from_toml("schema_version = 1\n").unwrap()
        ));
        let reply = probe_with(&service, local, |target| {
            assert_eq!(target, "vcan0");
            Ok("test-can".into())
        })
        .await;
        assert!(reply.ok);
        assert_eq!(
            (reply.backend.as_str(), reply.device_lock.as_str()),
            ("test-can", "released")
        );
        assert!(state.probe_slot.clone().try_acquire_owned().is_ok());
    }

    #[test]
    fn review_closes_only_the_named_unknown_transaction() {
        let dir = std::env::temp_dir().join(format!("review-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        let mut state = AppState::idle(Arc::new(openape_diag::Metrics::new()));
        state.bind_state_dir(&dir).unwrap();
        let tx = state.config_tx.get_mut();
        let ledger = tx.ledger.as_ref().unwrap();
        let at = Timestamp::from_unix_ms(1709210096789);
        for id in ["first", "second"] {
            let op = OperationId::new(id).unwrap();
            ledger
                .append_intent(
                    &op,
                    "human:alice",
                    IntentKind::Device,
                    &BootConfig::default().digest(),
                    false,
                    at,
                )
                .unwrap();
            ledger
                .append_result(
                    &op,
                    TxOutcome::Unknown,
                    DeviceState::Unknown,
                    None,
                    "断流",
                    at,
                )
                .unwrap();
        }
        ledger
            .append_review(
                &OperationId::new("second").unwrap(),
                "human:bob",
                "独立读回一致",
                TxOutcome::Applied,
                at,
            )
            .unwrap();
        let rows = transactions_view(tx).unwrap().transactions;
        assert_eq!(rows.len(), 2);
        assert!(rows[0].open && !rows[0].reviewed && rows[0].actor == "human:alice");
        assert!(!rows[1].open && rows[1].reviewed && rows[1].actor == "human:bob");
        assert_eq!(rows[1].operation_id, "second");
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
