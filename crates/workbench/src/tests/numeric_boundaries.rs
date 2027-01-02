use super::*;

#[test]
fn equal_timestamp_across_a_gap_keeps_both_values_until_eviction() {
    let mut w = Workbench::new(NonZeroUsize::new(3).expect("容量"));
    let value = |id: &str, p| Event::Value(id.into(), p);
    let old = point(u64::MAX - 1);
    let mut next = old;
    next.value = 9.;
    w.apply(value("A/rpm", old));
    w.apply(value("B/rpm", old));
    w.mark_stream_break("A/");
    let mut invalid = next;
    invalid.value = f64::NAN;
    w.apply(value("A/rpm", invalid));
    w.apply(value("A/rpm", next));
    w.apply(value("B/rpm", next));
    assert_eq!(w.counts(), (0, 1));
    assert_eq!(w.curve("A/rpm").expect("A"), &[old, next]);
    assert_eq!(w.curve_breaks("A/rpm"), Some(&[1][..]));
    assert_eq!(w.curve_breaks("B/rpm"), Some(&[][..]));
    w.apply(value("A/rpm", point(u64::MAX - 2)));
    assert_eq!(w.counts(), (0, 2));
    w.apply(value("A/rpm", point(u64::MAX)));
    w.apply(value("A/rpm", point(u64::MAX)));
    assert_eq!(
        w.curve("A/rpm").expect("淘汰旧段"),
        &[next, point(u64::MAX), point(u64::MAX)]
    );
    assert_eq!(w.curve_breaks("A/rpm"), Some(&[][..]));
}
