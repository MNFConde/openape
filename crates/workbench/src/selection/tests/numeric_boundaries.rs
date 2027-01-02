use super::*;

#[test]
fn rejected_drag_preserves_toggle_baseline_and_shift_anchor() {
    let mut s = Selection::new(2, 3);
    let a = Cell::new(0, 1);
    let b = Cell::new(1, 2);
    drag(&mut s, (0, 1), (1, 2), false, false);
    assert!(s.begin(b, true, false));
    assert!(s.drag_to(a));
    assert_eq!(s.cells().count(), 0);
    for outside in [Cell::new(2, 1), Cell::new(1, 3)] {
        assert!(!s.drag_to(outside));
        assert!(!s.begin(outside, false, false));
        assert_eq!(s.cells().count(), 0);
    }
    assert!(s.drag_to(Cell::new(1, 1)));
    s.finish();
    assert_eq!(s.cells().collect::<Vec<_>>(), [a, Cell::new(0, 2)]);
    assert!(!s.drag_to(b));
    assert!(s.begin(Cell::new(0, 2), true, true));
    s.finish();
    assert_eq!(s.cells().collect::<Vec<_>>(), [a, Cell::new(0, 2), b]);
    assert_eq!(s.rows().collect::<Vec<_>>(), [0, 1]);
}
