use super::*;
use crate::{
    Point, Raw,
    selection::{Cell, CellRect},
};

fn map() -> Grid {
    Grid::new(&[3, 3], &[0., 1., 4.], Some(&[0., 6., 8.])).unwrap()
}
fn point(time_us: u64, value: f64) -> Point {
    Point {
        time_us,
        value,
        raw: Raw::Can(999),
    }
}
fn rect(r: usize, c: usize) -> CellRect {
    CellRect::between(Cell::new(r, c), Cell::new(0, 0))
}
fn curve() -> Grid {
    Grid::new(&[3], &[0., 2., 8.], None).unwrap()
}
fn tracker() -> Tracker {
    Tracker::new(curve(), "x", None, 10).unwrap()
}
fn feed(t: &mut Tracker, time: u64) -> Result<Position, Error> {
    t.sample(time, &[("x", point(time, 1.))])
}

#[test]
fn replay_and_live_use_physical_samples_and_identical_dwell() {
    let run = |delay| {
        let mut t = Tracker::new(map(), "A/x", Some("A/y"), 30).unwrap();
        for (time, x, y, cell) in [
            (4, 0., 0., Cell::new(0, 0)),
            (9, 2.5, 7., Cell::new(1, 1)),
            (23, 4., 8., Cell::new(2, 2)),
        ] {
            let p = t
                .sample(
                    time + delay,
                    &[("A/y", point(time - 1, y)), ("A/x", point(time, x))],
                )
                .unwrap();
            assert_eq!(p.cell, cell);
            assert_eq!(p.time_us, time);
            if time == 9 {
                assert_eq!((p.row, p.col), (1.5, 1.5))
            }
        }
        t.dwell_us().to_vec()
    };
    assert_eq!(run(0), [5, 0, 0, 0, 14, 0, 0, 0, 0]);
    assert_eq!(run(3), run(0));
}

#[test]
fn invalid_intervals_never_bridge() {
    let mut t = tracker();
    feed(&mut t, 1).unwrap();
    feed(&mut t, 4).unwrap();
    feed(&mut t, 4).unwrap();
    assert_eq!(t.sample(5, &[]), Err(Error::Missing));
    feed(&mut t, 6).unwrap();
    assert_eq!(t.sample(7, &[("x", point(5, 1.))]), Err(Error::Timestamp));
    feed(&mut t, 8).unwrap();
    t.set_paused(true, 9).unwrap();
    assert_eq!(feed(&mut t, 10), Err(Error::Inactive));
    t.set_paused(false, 12).unwrap();
    assert_eq!(t.sample(12, &[("x", point(11, 1.))]), Err(Error::Timestamp));
    feed(&mut t, 13).unwrap();
    feed(&mut t, 15).unwrap();
    assert_eq!(t.current(26), Ok(None));
    assert_eq!(t.sample(26, &[("x", point(15, 1.))]), Err(Error::Expired));
    feed(&mut t, 27).unwrap();
    feed(&mut t, 50).unwrap();
    t.disconnect();
    assert_eq!(feed(&mut t, 51), Err(Error::Inactive));
    t.reconnect();
    feed(&mut t, 0).unwrap();
    feed(&mut t, 10).unwrap();
    assert_eq!(t.dwell_us(), [15, 0, 0]);
}

#[test]
fn bindings_and_each_axis_are_checked() {
    for id in ["", "A/", "B/y", "A/x", "A/\n"] {
        assert!(Tracker::new(map(), "A/x", Some(id), 1).is_err())
    }
    assert!(Tracker::new(curve(), "x", Some("y"), 1).is_err());
    assert!(Tracker::new(curve(), &"a".repeat(257), None, 1).is_err());
    let mut t = Tracker::new(map(), "x", Some("y"), 10).unwrap();
    let pair = |a, b| [("x", point(a, 0.)), ("y", point(b, 0.))];
    t.sample(9, &pair(9, 8)).unwrap();
    assert_eq!(t.sample(10, &pair(10, 7)), Err(Error::Timestamp));
    assert_eq!(t.sample(11, &pair(12, 11)), Err(Error::Timestamp));
    assert_eq!(t.sample(20, &pair(20, 9)), Err(Error::Expired));
    assert_eq!(
        t.sample(21, &[("x", point(21, 0.)); 2]),
        Err(Error::Missing)
    );
    for v in [f64::NAN, -1., 4.1, f64::INFINITY] {
        assert_eq!(
            t.sample(22, &[("x", point(22, v)), ("y", point(22, 0.))]),
            Err(Error::Range)
        );
    }
    assert_eq!(t.dwell_us(), [0; 9]);
}

#[test]
fn bilinear_diff_is_atomic_and_undo_invalidates_old_previews() {
    let values = [0., 0., 4., 0., 0., 0., 8., 0., 20.];
    let make = || Draft::new(map(), &values, (Some(0.), Some(20.))).unwrap();
    let mut d = make();
    let preview = |d: &Draft| d.preview(rect(2, 2), Edit::Interpolate).unwrap();
    let old = preview(&d);
    assert_eq!(old.changes().len(), 5);
    assert_eq!(
        old.changes()[2],
        Change {
            cell: Cell::new(1, 1),
            before: 0.,
            after: 8.5
        }
    );
    assert_eq!(d.values(), values);
    assert_eq!(d.apply(preview(&make())), Err(Error::StalePreview));
    d.apply(preview(&d)).unwrap();
    assert_eq!(d.values(), [0., 1., 4., 6., 8.5, 16., 8., 11., 20.]);
    let second = preview(&d);
    assert!(second.changes().is_empty());
    assert!(d.undo());
    assert_eq!(d.apply(old), Err(Error::StalePreview));
    assert_eq!(d.apply(second), Err(Error::StalePreview));
    assert_eq!(d.values(), values);
    assert!(!d.undo());
}

#[test]
fn smooth_reads_original_selection_only_and_linear_respects_axes() {
    let mut d = Draft::new(map(), &[0., 0., 4., 0., 8., 4., 8., 4., 4.], (None, None)).unwrap();
    d.apply(d.preview(rect(1, 1), Edit::Smooth).unwrap())
        .unwrap();
    assert_eq!(d.values(), [2., 2., 4., 2., 2., 4., 8., 4., 4.]);
    assert!(d.undo());
    for (area, index, expected) in [(rect(0, 2), 1, 1.), (rect(2, 0), 3, 6.)] {
        d.apply(d.preview(area, Edit::Interpolate).unwrap())
            .unwrap();
        assert_eq!(d.values()[index], expected);
    }
    assert_eq!(
        d.preview(rect(usize::MAX, usize::MAX), Edit::Smooth)
            .unwrap_err(),
        Error::Range
    );
}

#[test]
fn shape_limits_singletons_and_extreme_values() {
    for axis in [[1., 1.], [2., 1.], [0., f64::NAN]] {
        assert!(Grid::new(&[2], &axis, None).is_err())
    }
    assert!(Grid::new(&[0], &[], None).is_err());
    assert!(Grid::new(&[2, 3], &[0.; 3], None).is_err());
    assert!(matches!(
        Grid::new(&[65537], &[0.; MAX_CELLS + 1], None),
        Err(Error::Limit)
    ));
    assert!(Draft::new(curve(), &[0.], (None, None)).is_err());
    for bounds in [(Some(1.), None), (None, Some(-1.)), (None, Some(f64::NAN))] {
        assert!(Draft::new(curve(), &[0.; 3], bounds).is_err())
    }
    assert!(Draft::new(curve(), &[f64::INFINITY; 3], (None, None)).is_err());
    let one = Grid::new(&[1], &[1.], None).unwrap();
    let d = Draft::new(one, &[3.], (None, None)).unwrap();
    assert!(
        d.preview(rect(0, 0), Edit::Smooth)
            .unwrap()
            .changes()
            .is_empty()
    );
    let axis = [-f64::MAX, 0., f64::MAX];
    let grid = Grid::new(&[3], &axis, None).unwrap();
    let mut d = Draft::new(grid.clone(), &[axis[0], 1., axis[2]], (None, None)).unwrap();
    d.apply(d.preview(rect(0, 2), Edit::Interpolate).unwrap())
        .unwrap();
    assert_eq!(d.values(), axis);
    assert_eq!(grid.axes(), (&axis[..], None));
}

#[test]
fn asynchronous_axes_can_hold_a_fresh_value_but_not_replace_it_at_the_same_time() {
    let mut t = Tracker::new(map(), "x", Some("y"), 10).unwrap();
    let pair = |time, y| [("x", point(time, 4.)), ("y", point(2, y))];
    t.sample(2, &pair(2, 0.)).unwrap();
    t.sample(6, &pair(6, 0.)).unwrap();
    assert_eq!(t.sample(7, &pair(7, 1.)), Err(Error::Timestamp));
    assert_eq!(t.sample(8, &pair(8, 0.)), Err(Error::Timestamp));
    assert_eq!(t.dwell_us()[2], 4);
}

#[test]
fn reconnect_cannot_wrap_accumulated_microseconds() {
    let mut t = Tracker::new(curve(), "x", None, u64::MAX).unwrap();
    feed(&mut t, 0).unwrap();
    feed(&mut t, u64::MAX).unwrap();
    t.disconnect();
    t.reconnect();
    feed(&mut t, 0).unwrap();
    assert_eq!(feed(&mut t, 1), Err(Error::Limit));
    assert_eq!(t.dwell_us(), [u64::MAX, 0, 0]);
    assert_eq!(t.current(1), Ok(None));
}

#[test]
fn bounded_heat_keeps_last_corner_and_uses_peak_instead_of_sum() {
    let axis = (0..128).map(f64::from).collect::<Vec<_>>();
    let grid = Grid::new(&[128, 128], &axis, Some(&axis)).unwrap();
    let mut t = Tracker::new(grid, "x", Some("y"), 20).unwrap();
    for (time, v) in [(0, 126.), (3, 127.), (10, 127.)] {
        t.sample(time, &[("x", point(time, v)), ("y", point(time, v))])
            .unwrap();
    }
    let view = t.heatmap();
    assert_eq!((view.width, view.height, view.active), (64, 32, Some(2047)));
    assert_eq!(view.peaks.len(), 2048);
    assert_eq!(view.peaks[2047], 7);
    assert_eq!(t.current_dwell_us(), Some(7));
    assert_eq!(t.dwell_us().iter().sum::<u64>(), 10);
    t.disconnect();
    assert_eq!(t.heatmap().active, None);
    assert_eq!(t.heatmap().peaks, view.peaks);
}

#[test]
fn incremental_peaks_match_rectangular_scan_after_gaps() {
    let x: Vec<_> = (0..129).map(f64::from).collect();
    let y: Vec<_> = (0..35).map(f64::from).collect();
    let grid = Grid::new(&[35, 129], &x, Some(&y)).unwrap();
    let mut t = Tracker::new(grid, "x", Some("y"), 20).unwrap();
    for (time, r, c) in [
        (0, 34, 128),
        (8, 0, 1),
        (8, 0, 1),
        (12, 0, 0),
        (15, 0, 1),
        (24, 12, 80),
        (100, 34, 128),
        (104, 0, 0),
    ] {
        t.sample(time, &[("x", point(time, x[c])), ("y", point(time, y[r]))])
            .unwrap();
        let mut peaks = vec![0_u64; 2048];
        for (i, &value) in t.dwell_us().iter().enumerate() {
            let bin = (i / 129 * 32 / 35) * 64 + i % 129 * 64 / 129;
            peaks[bin] = peaks[bin].max(value);
        }
        assert_eq!(t.heatmap().peaks, peaks);
        assert_eq!(
            t.visited(),
            t.dwell_us().iter().filter(|&&d| d != 0).count()
        );
        assert_eq!(t.max_dwell_us(), *peaks.iter().max().unwrap());
    }
    t.reconnect();
    assert_eq!(t.dwell_us()[35 * 129 - 1], 12);
    assert_eq!(t.max_dwell_us(), 13);
    assert_eq!(t.visited(), 3);
}
