use super::{
    CurveInteraction, PLAYBACK_SOURCE, TimeWindow, cursor_for_pointer_down,
    playback::{playback_cursor_summary, playback_track_readout},
};
use openape_desktop_source::recording::{Playback, open_playback, save_tracks_with_units};
use openape_workbench::{Event, Point as SamplePoint, Raw, Workbench};
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_CASE: AtomicU64 = AtomicU64::new(0);

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn workspace(name: &str) -> (Cleanup, PathBuf) {
    let case = NEXT_CASE.fetch_add(1, Ordering::Relaxed);
    let root = env::temp_dir().join(format!(
        "openape-curve-p904-{name}-{}-{case}",
        process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("创建临时录制目录");
    (Cleanup(root.clone()), root)
}

struct RealRecording {
    dir: PathBuf,
    tracks: Vec<Playback>,
    files: BTreeMap<PathBuf, Vec<u8>>,
}

impl RealRecording {
    fn open(root: &Path) -> Self {
        let rpm_id = "z:rpm";
        let temp_id = "a:temp";
        let flags_id = "m:flags";
        let temp = (10..=90)
            .map(|index| (index * 10, 20.0 + index as f64 * 0.25))
            .collect::<Vec<_>>();
        let flags = (0..=104)
            .map(|index| (index * 10, if index % 2 == 0 { 0.0 } else { 1.0 }))
            .collect::<Vec<_>>();
        let tracks = vec![
            (
                rpm_id.to_owned(),
                vec![
                    (0, 1000.0),
                    (10, 1100.0),
                    (20, 1200.0),
                    (1000, 1300.0),
                    (1010, 1400.0),
                    (1020, 1500.0),
                    (1030, 1600.0),
                    (1040, 1700.0),
                ],
            ),
            (temp_id.to_owned(), temp),
            (flags_id.to_owned(), flags),
        ];
        let mut units = HashMap::new();
        units.insert(rpm_id.to_owned(), "rev/min".to_owned());
        units.insert(temp_id.to_owned(), "°C".to_owned());
        units.insert(flags_id.to_owned(), "state".to_owned());
        let saved = save_tracks_with_units(root, &tracks, &units).expect("写入真实临时 MF4");
        let dir = saved[0].path.parent().expect("录制目录").to_path_buf();
        let files = snapshot_files(&dir);
        let tracks = open_playback(&dir).expect("重开真实 MF4");
        Self { dir, tracks, files }
    }

    fn readout(&self, cursors: [Option<u64>; 2]) -> Vec<String> {
        self.tracks
            .iter()
            .map(|track| playback_track_readout(track, None, cursors))
            .collect()
    }

    fn assert_files_unchanged(&self) {
        assert_eq!(
            snapshot_files(&self.dir),
            self.files,
            "拖动、暂停或缩放不得改写录制文件"
        );
    }
}

fn snapshot_files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(dir).expect("读取录制目录") {
        let path = entry.expect("读取目录项").path();
        if path.is_file() {
            files.insert(path.clone(), fs::read(path).expect("读取录制文件"));
        }
    }
    files
}

fn live_sample(time_us: u64, value: f64) -> SamplePoint {
    SamplePoint {
        time_us,
        raw: Raw::Can(value as i64),
        value,
    }
}

fn paused_live_model() -> Workbench {
    let mut live = Workbench::new(NonZeroUsize::new(8).expect("非零历史容量"));
    live.apply(Event::Value("live:rpm".to_owned(), live_sample(5, 1200.0)));
    live.set_preview_paused(true);
    live.apply(Event::Value("live:rpm".to_owned(), live_sample(6, 1300.0)));
    live
}

#[test]
fn real_mf4_dual_cursor_drag_preserves_order_endpoints_and_missing_values() {
    let (_cleanup, root) = workspace("endpoints");
    let recording = RealRecording::open(&root);
    assert_eq!(
        recording
            .tracks
            .iter()
            .map(|track| track.id.as_str())
            .collect::<Vec<_>>(),
        ["z:rpm", "a:temp", "m:flags"]
    );
    assert_eq!(
        recording
            .tracks
            .iter()
            .map(|track| track.unit.as_str())
            .collect::<Vec<_>>(),
        ["rev/min", "°C", "state"]
    );

    let window = TimeWindow {
        start_us: 0,
        end_us: 1040,
    };
    let mut interaction = CurveInteraction::default();

    let cursor = cursor_for_pointer_down(PLAYBACK_SOURCE, true, false, None);
    assert_eq!(cursor, Some(0));
    interaction.pointer_down(PLAYBACK_SOURCE, cursor, 0.0, 0.5, window);
    assert_eq!(interaction.cursors, [Some(0), None]);
    assert!(interaction.pointer_move(PLAYBACK_SOURCE, Some(0.5), (0.5, 0.5), true, false, window,));
    assert_eq!(interaction.cursors[0], Some(520));
    assert!(interaction.pointer_up(PLAYBACK_SOURCE));

    let cursor = cursor_for_pointer_down(PLAYBACK_SOURCE, false, true, None);
    assert_eq!(cursor, Some(1));
    interaction.pointer_down(PLAYBACK_SOURCE, cursor, 0.25, 0.5, window);
    assert_eq!(interaction.cursors[1], Some(260));
    assert!(interaction.pointer_move(PLAYBACK_SOURCE, Some(1.0), (1.0, 0.5), true, false, window,));
    assert_eq!(interaction.cursors[1], Some(1040));
    assert!(interaction.pointer_up(PLAYBACK_SOURCE));

    assert_eq!(
        playback_cursor_summary(interaction.cursors),
        "A 520 µs    B 1040 µs    Δt 520 µs"
    );
    assert_eq!(
        recording.readout(interaction.cursors),
        [
            "z:rpm    指针 —  —    A 缺测 · 末次 1200 rev/min @ 20 µs    B 1700 rev/min @ 1040 µs",
            "a:temp    指针 —  —    A 33 °C @ 520 µs    B 缺测",
            "m:flags    指针 —  —    A 0 state @ 520 µs    B 0 state @ 1040 µs",
        ]
    );

    interaction.armed_cursor = Some(0);
    let cursor = cursor_for_pointer_down(PLAYBACK_SOURCE, false, false, interaction.armed_cursor);
    assert_eq!(cursor, Some(0));
    interaction.pointer_down(PLAYBACK_SOURCE, cursor, 0.0, 0.5, window);
    assert_eq!(interaction.armed_cursor, None);
    assert_eq!(interaction.cursors, [Some(0), Some(1040)]);
    assert!(interaction.pointer_up(PLAYBACK_SOURCE));

    assert_eq!(
        playback_cursor_summary(interaction.cursors),
        "A 0 µs    B 1040 µs    Δt 1040 µs"
    );
    assert_eq!(
        playback_cursor_summary([Some(1040), Some(0)]),
        "A 1040 µs    B 0 µs    Δt -1040 µs"
    );
    assert_eq!(
        recording.readout(interaction.cursors),
        [
            "z:rpm    指针 —  —    A 1000 rev/min @ 0 µs    B 1700 rev/min @ 1040 µs",
            "a:temp    指针 —  —    A 缺测    B 缺测",
            "m:flags    指针 —  —    A 0 state @ 0 µs    B 0 state @ 1040 µs",
        ]
    );
    recording.assert_files_unchanged();
}

#[test]
fn real_mf4_dual_cursor_remains_operable_while_preview_paused_and_zoomed() {
    let (_cleanup, root) = workspace("paused-zoom");
    let recording = RealRecording::open(&root);
    let live = paused_live_model();
    let paused_snapshot = live
        .curve("live:rpm")
        .expect("暂停快照")
        .iter()
        .copied()
        .collect::<Vec<_>>();
    assert!(live.preview_paused());

    let mut interaction = CurveInteraction::default();
    interaction.zoom(2.0, Some((0.25, 0.5)), false, PLAYBACK_SOURCE);
    let zoomed = interaction.viewport.time_window(0, 1040);
    assert_eq!(
        zoomed,
        TimeWindow {
            start_us: 130,
            end_us: 650,
        }
    );

    interaction.pointer_down(PLAYBACK_SOURCE, Some(0), 0.0, 0.5, zoomed);
    assert_eq!(interaction.cursors[0], Some(130));
    assert!(interaction.pointer_up(PLAYBACK_SOURCE));
    interaction.pointer_down(PLAYBACK_SOURCE, Some(1), 1.0, 0.5, zoomed);
    assert_eq!(interaction.cursors[1], Some(650));
    assert!(interaction.pointer_up(PLAYBACK_SOURCE));

    assert_eq!(
        playback_cursor_summary(interaction.cursors),
        "A 130 µs    B 650 µs    Δt 520 µs"
    );
    assert_eq!(
        recording.readout(interaction.cursors),
        [
            "z:rpm    指针 —  —    A 缺测 · 末次 1200 rev/min @ 20 µs    B 缺测 · 末次 1200 rev/min @ 20 µs",
            "a:temp    指针 —  —    A 23.25 °C @ 130 µs    B 36.25 °C @ 650 µs",
            "m:flags    指针 —  —    A 1 state @ 130 µs    B 1 state @ 650 µs",
        ]
    );

    interaction.pointer_down(PLAYBACK_SOURCE, Some(0), 0.0, 0.5, zoomed);
    assert!(interaction.pointer_move(PLAYBACK_SOURCE, Some(0.5), (0.5, 0.5), true, false, zoomed,));
    assert_eq!(interaction.cursors[0], Some(390));
    assert!(interaction.pointer_up(PLAYBACK_SOURCE));
    assert_eq!(
        playback_cursor_summary(interaction.cursors),
        "A 390 µs    B 650 µs    Δt 260 µs"
    );

    assert!(live.preview_paused());
    assert_eq!(
        live.curve("live:rpm")
            .expect("暂停快照")
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        paused_snapshot
    );
    assert_eq!(
        cursor_for_pointer_down(7, true, true, Some(0)),
        None,
        "实时图不绑定回放游标"
    );
    recording.assert_files_unchanged();
}
