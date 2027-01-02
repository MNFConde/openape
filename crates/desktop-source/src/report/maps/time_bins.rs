use super::*;

fn track(start: i64) -> AlignedSeries {
    AlignedSeries {
        recording: "a".into(),
        source: 0,
        id: "x".into(),
        unit: "V".into(),
        points: vec![(start, 2.), (start + 5, 4.), (start + 10, 8.)],
    }
}

#[test]
fn bin_membership_is_invariant_under_clock_translation() {
    for start in [0, (1_i64 << 53) + 3, -(1_i64 << 53) - 13] {
        let s = track(start);
        let (a, b) = comparison_maps(&s, &s, 2).unwrap();
        assert_eq!(a.values[0], [Some(2.), Some(6.)]);
        assert_eq!(b.values, a.values);
    }
}

#[test]
fn integer_boundaries_and_last_timestamp_do_not_move_left() {
    let mut s = track(0);
    s.points = (0..=100).map(|t| (t, t as f64)).collect();
    let (a, _) = comparison_maps(&s, &s, 100).unwrap();
    for (i, value) in a.values[0].iter().enumerate() {
        assert_eq!(*value, Some(if i == 99 { 99.5 } else { i as f64 }));
    }
    let times = BTreeSet::from([i64::MIN, -1, 0, i64::MAX]);
    let axis = time_axis(&times, 2).unwrap();
    assert_eq!(
        times.into_iter().map(|t| axis.index(t)).collect::<Vec<_>>(),
        [0, 0, 1, 1]
    );
}
