use super::*;
#[test]
fn real_recording_does_not_bridge_short_segment_loss() {
    use crate::operating_point::{Stream, replay_breaks};
    use openape_workbench::operating_point::Grid;
    let root = test_root("point-interrupted");
    let mut rec = Recorder::start(root.clone(), &["a".into()]).unwrap();
    for time in [10, 20, 30, 40] {
        if time == 30 {
            rec.interrupt();
            rec.interrupt();
        }
        rec.observe(&value_event("a", time, 1.));
    }
    rec.mark_at_with_source(40, "录制暂停".into(), String::new(), TimelineSource::Script)
        .unwrap();
    let done = rec.finish().unwrap();
    let breaks = replay_breaks(std::slice::from_ref(&done.last[0].path)).unwrap();
    assert_eq!(breaks, [30]);
    let grid = Grid::new(&[2], &[0., 1.], None).unwrap();
    let mut replay = Stream::new(grid, "a", None).unwrap();
    replay.replay(&done.last, &breaks).unwrap();
    assert_eq!(replay.dwell_us(), [0, 20]);
    assert_eq!(replay.position().unwrap().time_us, 40);
    std::fs::remove_dir_all(root).unwrap();
}
