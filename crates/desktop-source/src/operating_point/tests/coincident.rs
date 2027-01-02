use super::*;
#[test]
fn invalid_second_axis_at_same_tick_does_not_create_phantom_dwell() {
    for invalid in [f64::NAN, 2.0_f64.next_up()] {
        let tracks = [
            playback("x", &[(0, 0.), (10, 0.), (20, 1.), (30, 3.), (40, 3.)]),
            playback("y", &[(0, 1.), (10, 1.), (20, invalid), (30, 2.), (40, 2.)]),
        ];
        let mut replay = stream();
        replay.replay(&tracks, &[]).unwrap();
        assert_eq!(replay.dwell_us(), [10, 0, 0, 0, 0, 10]);
        for order in [[0, 1], [1, 0]] {
            let mut live = stream();
            for i in 0..5 {
                for index in order {
                    let t = &tracks[index];
                    let (time_us, value) = t.points[i];
                    live.observe(
                        &t.id,
                        Point {
                            time_us,
                            value,
                            raw: Raw::Daq(value),
                        },
                    );
                }
                if i == 2 {
                    assert!(live.position().is_none());
                    assert_eq!(live.dwell_us(), [10, 0, 0, 0, 0, 0]);
                    assert_eq!(live.max_dwell_us(), 10);
                    assert_eq!(live.heatmap().peaks, [10, 0, 0, 0, 0, 0]);
                }
            }
            assert_eq!(live.position(), replay.position());
            assert_eq!(live.heatmap(), replay.heatmap());
            assert_eq!(live.dwell_us(), replay.dwell_us());
        }
    }
}

#[test]
fn ttl_endpoint_and_midpoint_are_inclusive_and_a_pause_breaks_dwell() {
    let t = Stream::TTL_US;
    let tracks = [
        playback("x", &[(0, 0.5), (t, 2.), (2 * t + 1, 3.), (2 * t + 2, 1.)]),
        playback("y", &[(0, 1.5), (t, 2.), (2 * t + 1, 2.), (2 * t + 2, 1.)]),
    ];
    for (breaks, first) in [(vec![], t), (vec![t], 0)] {
        let mut replay = stream();
        replay.replay(&tracks, &breaks).unwrap();
        assert_eq!(replay.dwell_us(), [first, 0, 0, 0, 0, 1]);
        let mut live = stream();
        for i in 0..4 {
            if i == 1 && !breaks.is_empty() {
                live.gap();
            }
            for track in tracks.iter().rev() {
                let (time_us, value) = track.points[i];
                live.observe(
                    &track.id,
                    Point {
                        time_us,
                        value,
                        raw: Raw::Can(0),
                    },
                );
            }
        }
        assert_eq!(live.heatmap(), replay.heatmap());
        assert_eq!(live.position(), replay.position());
    }
}

#[test]
fn recorded_y_first_invalid_tick_and_staggered_resume_match_reopened_heat() {
    use crate::recording::{live::Recorder, open_playback};
    use openape_workbench::Event;
    let (root, ()) = crate::package::create_unique(&std::env::temp_dir(), "point-qa", |dir| {
        std::fs::create_dir(dir)
    })
    .unwrap();
    let mut rec = Recorder::start(root.clone(), &["x".into(), "y".into()]).unwrap();
    let mut live = stream();
    for (time_us, id, value) in [
        (0, "y", 1.),
        (0, "x", 0.),
        (10, "y", 3.),
        (10, "x", 1.),
        (20, "y", 1.),
        (20, "x", 1.),
        (30, "x", 1.),
        (31, "y", 1.),
        (40, "x", 3.),
        (41, "y", 2.),
        (50, "x", 3.),
        (50, "y", 2.),
    ] {
        if matches!(time_us, 30 | 40) {
            rec.toggle_pause();
            live.gap();
        }
        let p = Point {
            time_us,
            value,
            raw: Raw::Daq(value),
        };
        rec.observe(&Event::Value(id.into(), p));
        if !rec.paused() {
            live.observe(id, p);
        }
    }
    let done = rec.finish().unwrap();
    let tracks = open_playback(&done.dir).unwrap();
    let paths = tracks.iter().map(|t| t.path.clone()).collect::<Vec<_>>();
    let gaps = replay_breaks(&paths).unwrap();
    let mut reopened = stream();
    reopened.replay(&tracks, &gaps).unwrap();
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(gaps, [30, 40]);
    assert_eq!(live.dwell_us(), [0, 0, 0, 0, 0, 9]);
    assert_eq!(reopened.dwell_us(), live.dwell_us());
    assert_eq!(reopened.heatmap(), live.heatmap());
    assert_eq!(reopened.position(), live.position());
    let req = Request::Bind {
        sheet: 0,
        x: 0,
        y: Some(1),
        x_axis: 1,
        y_axis: Some(2),
    };
    let data: serde_json::Value = serde_json::from_str(&reopened.query(&req, true, false)).unwrap();
    assert_eq!(data["visited"], 1);
}
