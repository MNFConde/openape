use super::*;

#[test]
fn next_delay_spans_the_whole_jitter_band() {
    let config = SimEcuConfig {
        event_period: Duration::from_millis(20),
        jitter: Duration::from_millis(5),
        jitter_seed: 7,
        ..SimEcuConfig::default_ids()
    };
    let mut rng = Lcg::new(config.jitter_seed);
    let mut low = u128::MAX;
    let mut high = 0u128;
    for _ in 0..64 {
        let delay = next_delay(&config, &mut rng).as_nanos();
        low = low.min(delay);
        high = high.max(delay);
    }
    assert!(
        low >= Duration::from_millis(15).as_nanos(),
        "下界是 period - jitter"
    );
    assert!(
        high > Duration::from_millis(22).as_nanos(),
        "上界要摸到 period + jitter 附近"
    );
    assert!(
        high <= Duration::from_millis(25).as_nanos(),
        "不该越过 period + jitter"
    );
}

#[test]
fn fixed_rate_only_catches_up_within_the_burst_budget() {
    let tick = Duration::from_millis(1);
    let planned = tokio::time::Instant::now();
    let late = planned + tick * 32;
    assert_eq!(
        udp_deadline(planned, late, tick, true).expect("正常节拍"),
        planned + tick
    );
    assert_eq!(
        udp_deadline(planned, late, tick, false).expect("正常节拍"),
        late + tick
    );
    assert_eq!(
        udp_deadline(planned, late + tick, tick, true).expect("正常节拍"),
        late + tick * 2
    );
}

#[test]
fn next_delay_without_jitter_is_constant() {
    let config = SimEcuConfig {
        event_period: Duration::from_millis(12),
        jitter: Duration::ZERO,
        ..SimEcuConfig::default_ids()
    };
    let mut rng = Lcg::new(1);
    for _ in 0..4 {
        assert_eq!(next_delay(&config, &mut rng), Duration::from_millis(12));
    }
}

#[test]
fn jitter_larger_than_period_never_exceeds_the_upper_bound() {
    let cfg = SimEcuConfig {
        event_period: Duration::from_nanos(10),
        jitter: Duration::from_nanos(20),
        ..SimEcuConfig::default_ids()
    };
    let mut rng = Lcg::new(1);
    for _ in 0..64 {
        assert!(next_delay(&cfg, &mut rng) <= Duration::from_nanos(30));
    }
}

#[test]
fn extreme_jitter_does_not_wrap_the_span() {
    for nanos in [u64::MAX / 2 + 1, u64::MAX] {
        let cfg = SimEcuConfig {
            event_period: Duration::from_millis(5),
            jitter: Duration::from_nanos(nanos),
            ..SimEcuConfig::default_ids()
        };
        let delay = next_delay(&cfg, &mut Lcg::new(1));
        assert!(delay <= cfg.event_period + cfg.jitter);
        assert!(!delay.is_zero());
    }
}

#[test]
fn impossible_tick_is_rejected_before_sleeping() {
    let now = tokio::time::Instant::now();
    assert!(checked_tick(now, Duration::MAX).is_err());
    for fixed in [false, true] {
        assert!(udp_deadline(now, now, Duration::MAX, fixed).is_err());
        assert_eq!(
            udp_deadline(now, now, Duration::ZERO, fixed).expect("零延时"),
            now
        );
    }
}

#[test]
fn multi_second_jitter_samples_both_sides_of_the_period() {
    let cfg = SimEcuConfig {
        event_period: Duration::from_secs(20),
        jitter: Duration::from_secs(5),
        ..SimEcuConfig::default_ids()
    };
    let mut rng = Lcg::new(1);
    let delays = std::array::from_fn::<_, 64, _>(|_| next_delay(&cfg, &mut rng));
    assert!(
        delays
            .iter()
            .all(|d| (Duration::from_secs(15)..=Duration::from_secs(25)).contains(d))
    );
    assert!(delays.iter().any(|d| *d > cfg.event_period));
    assert!(delays.iter().any(|d| *d < cfg.event_period));
}

#[test]
fn unrepresentable_timer_tick_is_rejected() {
    assert!(checked_tick(tokio::time::Instant::now(), Duration::from_millis(u64::MAX)).is_err());
}
