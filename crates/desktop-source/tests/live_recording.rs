//! 连续分段录制的写入失败、段落重开与未完成标记回归。
#![allow(clippy::expect_used)]

use openape_desktop_source::recording::{
    Event as RecordingEvent, live::Recorder, open_playback, read_events, reopen_tracks,
};
use openape_format_mf4::{EVENT_CAUSE_USER, EVENT_TYPE_MARKER};
use openape_workbench::{Event, Point, Raw};
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ID: &str = "xcp:rpm";
const SEGMENT_POINTS: usize = 65_536;
const WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
static NEXT_CASE: AtomicU64 = AtomicU64::new(0);

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
        let _ = fs::remove_file(&self.0);
    }
}

fn candidate(name: &str) -> PathBuf {
    let case = NEXT_CASE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    env::temp_dir().join(format!(
        "openape-live-recording-{name}-{}-{case}-{nanos}",
        process::id()
    ))
}

fn temp_dir(name: &str) -> (Cleanup, PathBuf) {
    loop {
        let path = candidate(name);
        match fs::create_dir(&path) {
            Ok(()) => return (Cleanup(path.clone()), path),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => panic!("创建临时目录失败：{error}"),
        }
    }
}

fn temp_file(name: &str) -> (Cleanup, PathBuf) {
    loop {
        let path = candidate(name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return (Cleanup(path.clone()), path),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => panic!("创建临时文件失败：{error}"),
        }
    }
}

fn value_event(id: &str, time_us: u64, value: f64) -> Event {
    Event::Value(
        id.to_owned(),
        Point {
            time_us,
            raw: Raw::Daq(value),
            value,
        },
    )
}

fn sample_value(time_us: u64) -> f64 {
    time_us as f64 * 0.25 + 1.0
}

fn wait_for_recording_dir(root: &Path) -> PathBuf {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    loop {
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && path.join("incomplete").is_file() {
                    return path;
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "等待未完成录制目录超时：{}",
            root.display()
        );
        thread::sleep(POLL_INTERVAL);
    }
}

fn wait_for_segment_dir(recording_dir: &Path) -> PathBuf {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    loop {
        if let Ok(entries) = fs::read_dir(recording_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && path.join("manifest.json").is_file() {
                    return path;
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "等待已完成的录制段落超时：{}",
            recording_dir.display()
        );
        thread::sleep(POLL_INTERVAL);
    }
}

fn segment_dirs(recording_dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(recording_dir)
        .expect("读取录制目录")
        .map(|entry| entry.expect("读取录制目录项").path())
        .filter(|path| path.is_dir() && path.join("manifest.json").is_file())
        .collect()
}

#[test]
fn continuous_recording_reports_invalid_output_root() {
    let (_cleanup, root) = temp_file("invalid-root");
    let error = match Recorder::start(root.clone(), &[ID.to_owned()]) {
        Err(error) => error,
        Ok(mut recorder) => {
            recorder.observe(&value_event(ID, 0, 1.0));
            match recorder.finish() {
                Ok(_) => panic!("非法输出路径上的连续录制不应成功"),
                Err(error) => error,
            }
        }
    };
    assert!(!error.is_empty());
    assert!(fs::metadata(&root).expect("读取非法根路径").is_file());
    assert!(fs::read_dir(&root).is_err());
}

#[test]
fn unfinished_marker_is_present_until_finish_succeeds() {
    let (_cleanup, root) = temp_dir("marker");
    let mut recorder = Recorder::start(root.clone(), &[ID.to_owned()]).expect("开始连续录制");
    let recording_dir = wait_for_recording_dir(&root);

    assert!(recording_dir.join("incomplete").is_file());
    recorder.observe(&value_event(ID, 7, 2.5));
    assert!(recording_dir.join("incomplete").is_file());

    let done = recorder.finish().expect("等待末段落盘");
    assert_eq!(done.dir, recording_dir);
    assert!(!done.dir.join("incomplete").exists());
    assert!(done.dir.join("counts.json").is_file());
    assert_eq!(
        (
            done.counts.received,
            done.counts.paused,
            done.counts.written,
            done.counts.dropped
        ),
        (1, 0, 1, 0)
    );
    assert_eq!(done.last.len(), 1);
    assert_eq!(done.last[0].id, ID);
    assert_eq!(done.last[0].points, [(7, 2.5)]);
}

#[test]
fn write_failure_keeps_incomplete_marker_and_completed_segment() {
    let (_cleanup, root) = temp_dir("write-failure");
    let mut recorder = Recorder::start(root.clone(), &[ID.to_owned()]).expect("开始连续录制");
    let recording_dir = wait_for_recording_dir(&root);
    fs::create_dir(recording_dir.join("counts.json")).expect("用目录模拟计数写入失败");

    recorder.observe(&value_event(ID, 42, 6.25));
    let error = match recorder.finish() {
        Ok(_) => panic!("计数文件路径被目录占据时不应成功"),
        Err(error) => error,
    };

    assert!(!error.is_empty());
    assert!(recording_dir.join("incomplete").is_file());
    let segments = segment_dirs(&recording_dir);
    assert_eq!(segments.len(), 1);
    let tracks = reopen_tracks(&segments[0]).expect("已完成段落应保留并可重开");
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].id, ID);
    assert_eq!(tracks[0].points, [(42, 6.25)]);
}

#[test]
fn continuous_recording_segments_reopen_and_match_last_segment() {
    let (_cleanup, root) = temp_dir("segments");
    let mut recorder = Recorder::start(root.clone(), &[ID.to_owned()]).expect("开始连续录制");
    let recording_dir = wait_for_recording_dir(&root);

    for index in 0..SEGMENT_POINTS {
        let time_us = index as u64;
        recorder.observe(&value_event(ID, time_us, sample_value(time_us)));
    }
    wait_for_segment_dir(&recording_dir);

    let final_time = SEGMENT_POINTS as u64;
    recorder.observe(&value_event(ID, final_time, sample_value(final_time)));
    let done = recorder.finish().expect("完成分段录制");

    assert_eq!(
        (
            done.counts.received,
            done.counts.paused,
            done.counts.written,
            done.counts.dropped
        ),
        (final_time + 1, 0, final_time + 1, 0)
    );
    assert!(!done.dir.join("incomplete").exists());
    assert!(done.dir.join("counts.json").is_file());

    let mut playbacks = segment_dirs(&done.dir)
        .into_iter()
        .map(|dir| {
            let mut tracks = reopen_tracks(&dir).expect("每个段落都应能独立重开");
            assert_eq!(tracks.len(), 1);
            tracks.pop().expect("段落回放")
        })
        .collect::<Vec<_>>();
    assert_eq!(playbacks.len(), 2);
    playbacks.sort_by_key(|playback| playback.points[0].0);

    assert_eq!(playbacks[0].id, ID);
    assert_eq!(playbacks[0].points.len(), SEGMENT_POINTS);
    for (index, point) in playbacks[0].points.iter().enumerate() {
        let time_us = index as u64;
        assert_eq!(
            *point,
            (time_us, sample_value(time_us)),
            "首段第 {index} 个点不一致"
        );
    }

    assert_eq!(playbacks[1].id, ID);
    assert_eq!(
        playbacks[1].points,
        [(final_time, sample_value(final_time))]
    );
    assert_eq!(done.last.len(), 1);
    assert_eq!(done.last[0].id, ID);
    assert_eq!(done.last[0].path, playbacks[1].path);
    assert_eq!(done.last[0].points, playbacks[1].points);
}

#[test]
fn killed_recorder_preserves_completed_segment_and_marks_unfinished_tail() {
    const CHILD_ROOT: &str = "OPENAPE_TEST_KILLED_RECORDER_ROOT";
    if let Some(root) = env::var_os(CHILD_ROOT) {
        let root = PathBuf::from(root);
        let mut recorder = Recorder::start(root.clone(), &[ID.to_owned()]).expect("开始录制");
        for time in 0..SEGMENT_POINTS as u64 {
            recorder.observe(&value_event(ID, time, sample_value(time)));
        }
        let dir = wait_for_recording_dir(&root);
        let segment = wait_for_segment_dir(&dir);
        let deadline = Instant::now() + WAIT_TIMEOUT;
        while segment.join("incomplete").exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(POLL_INTERVAL);
        }
        recorder.observe(&value_event(ID, SEGMENT_POINTS as u64, 42.0));
        fs::write(root.join("ready"), b"pending").expect("通知父进程");
        thread::sleep(WAIT_TIMEOUT);
        panic!("父进程没有按时终止录制");
    }
    let (_cleanup, root) = temp_dir("kill");
    let mut child = process::Command::new(env::current_exe().expect("测试入口"))
        .args([
            "--exact",
            "killed_recorder_preserves_completed_segment_and_marks_unfinished_tail",
        ])
        .env(CHILD_ROOT, &root)
        .spawn()
        .expect("启动独立录制进程");
    let deadline = Instant::now() + WAIT_TIMEOUT;
    while !root.join("ready").is_file() && Instant::now() < deadline {
        assert!(
            child.try_wait().expect("检查录制进程").is_none(),
            "录制进程提前退出"
        );
        thread::sleep(POLL_INTERVAL);
    }
    child.kill().expect("强制终止录制进程");
    assert!(!child.wait().expect("回收录制进程").success());
    assert!(root.join("ready").is_file(), "首段未在期限内写完");
    let dir = wait_for_recording_dir(&root);
    assert!(!dir.join("counts.json").exists());
    let tracks = openape_desktop_source::recording::open_playback(&dir).expect("强退后重开");
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].id, ID);
    assert_eq!(tracks[0].points.len(), SEGMENT_POINTS);
    for (time, point) in (0_u64..).zip(&tracks[0].points) {
        assert_eq!(*point, (time, sample_value(time)));
    }
    assert!(dir.join("incomplete").is_file());
}

#[test]
fn marks_use_recording_time_base_and_round_trip_in_mf4() {
    let (_cleanup, root) = temp_dir("marks");
    let mut recorder = Recorder::start(
        root.clone(),
        &[ID.to_owned(), "can:00000100:Speed".to_owned()],
    )
    .expect("开始连续录制");
    assert!(recorder.mark("过早".into(), String::new()).is_err());

    recorder.observe(&value_event(ID, 10, 1.0));
    recorder.observe(&value_event("can:00000100:Speed", 12, 2.0));
    recorder.observe(&value_event("unselected", 999, 3.0));
    recorder
        .mark_at(10, "1".into(), "来源通道回读".into())
        .expect("按来源通道对齐");
    recorder
        .mark("手动".into(), "写回成功".into())
        .expect("登记手动事件");
    recorder
        .mark_at(19, "2".into(), "采样间回读".into())
        .expect("读回时刻不吸附到相邻样本");
    recorder.observe(&value_event(ID, 30, 4.0));
    recorder.observe(&value_event("can:00000100:Speed", 28, 5.0));
    recorder
        .mark("脚本".into(), String::new())
        .expect("登记脚本事件");
    assert!(recorder.mark(" ".into(), String::new()).is_err());
    assert!(recorder.mark("bad\0label".into(), String::new()).is_err());
    assert!(recorder.mark("bad".into(), "bad\0detail".into()).is_err());

    let done = recorder.finish().expect("完成连续录制");
    let expected = vec![
        RecordingEvent {
            timestamp_us: 10,
            event_type: EVENT_TYPE_MARKER,
            cause: EVENT_CAUSE_USER,
            name: "1".into(),
            comment: "来源通道回读".into(),
        },
        RecordingEvent {
            timestamp_us: 12,
            event_type: EVENT_TYPE_MARKER,
            cause: EVENT_CAUSE_USER,
            name: "手动".into(),
            comment: "写回成功".into(),
        },
        RecordingEvent {
            timestamp_us: 19,
            event_type: EVENT_TYPE_MARKER,
            cause: EVENT_CAUSE_USER,
            name: "2".into(),
            comment: "采样间回读".into(),
        },
        RecordingEvent {
            timestamp_us: 30,
            event_type: EVENT_TYPE_MARKER,
            cause: EVENT_CAUSE_USER,
            name: "脚本".into(),
            comment: String::new(),
        },
    ];
    assert_eq!(done.last.len(), 2);
    for track in &done.last {
        assert_eq!(track.events().expect("单文件回放事件"), expected);
        assert_eq!(read_events(&track.path).expect("单文件事件"), expected);
    }
    let segments = segment_dirs(&done.dir);
    assert_eq!(segments.len(), 1);
    assert_eq!(read_events(&segments[0]).expect("分段事件"), expected);
    assert_eq!(read_events(&done.dir).expect("整次录制事件"), expected);
    let playbacks = open_playback(&done.dir).expect("打开末段回放");
    assert_eq!(playbacks.len(), 2);
    for playback in &playbacks {
        assert_eq!(playback.events().expect("回放事件"), expected);
    }
}

#[test]
fn marks_during_pause_follow_time_base_and_record_data_gap() {
    let (_cleanup, root) = temp_dir("marks-pause");
    let mut recorder = Recorder::start_with_units(
        root.clone(),
        &[ID.to_owned()],
        [(ID.to_owned(), "rpm".to_owned())].into(),
    )
    .expect("开始连续录制");
    recorder.observe(&value_event(ID, 5, 1.0));
    recorder
        .mark("暂停前".into(), String::new())
        .expect("登记暂停前事件");
    recorder.toggle_pause();
    recorder
        .mark("暂停起点".into(), "沿用暂停前基准".into())
        .expect("暂停后尚未来样本时仍可登记");
    recorder.observe(&value_event(ID, 10, 2.0));
    recorder
        .mark("暂停中".into(), "暂停样本推进基准".into())
        .expect("暂停中来样本后登记");
    recorder.observe(&value_event(ID, 15, 3.0));
    recorder.toggle_pause();
    recorder.observe(&value_event(ID, 20, 4.0));

    let done = recorder.finish().expect("完成暂停录制");
    assert_eq!(
        (
            done.counts.received,
            done.counts.paused,
            done.counts.written,
            done.counts.dropped
        ),
        (4, 2, 2, 0)
    );
    assert_eq!(done.last.len(), 1);
    assert_eq!(done.last[0].points, [(5, 1.0), (20, 4.0)]);
    let expected = vec![
        RecordingEvent {
            timestamp_us: 5,
            event_type: EVENT_TYPE_MARKER,
            cause: EVENT_CAUSE_USER,
            name: "暂停前".into(),
            comment: String::new(),
        },
        RecordingEvent {
            timestamp_us: 5,
            event_type: EVENT_TYPE_MARKER,
            cause: EVENT_CAUSE_USER,
            name: "暂停起点".into(),
            comment: "沿用暂停前基准".into(),
        },
        RecordingEvent {
            timestamp_us: 10,
            event_type: EVENT_TYPE_MARKER,
            cause: EVENT_CAUSE_USER,
            name: "录制暂停".into(),
            comment: String::new(),
        },
        RecordingEvent {
            timestamp_us: 10,
            event_type: EVENT_TYPE_MARKER,
            cause: EVENT_CAUSE_USER,
            name: "暂停中".into(),
            comment: "暂停样本推进基准".into(),
        },
        RecordingEvent {
            timestamp_us: 20,
            event_type: EVENT_TYPE_MARKER,
            cause: EVENT_CAUSE_USER,
            name: "录制恢复".into(),
            comment: String::new(),
        },
    ];
    assert_eq!(done.last[0].events().expect("暂停期间事件"), expected);
    assert_eq!(read_events(&done.dir).expect("整次暂停事件"), expected);
    if env::var_os("OPENAPE_ASAMMDF_INTEROP").is_some() {
        let script = r#"
import sys
from asammdf import MDF
with MDF(sys.argv[1]) as m:
    rpm = m.get("xcp:rpm")
    assert rpm.unit == "rpm"
    assert [e.cause for e in m.events] == [4] * 5
    assert list(rpm.samples) == [1.0, 4.0]
    assert [round(t*1e6) for t in rpm.timestamps] == [5, 20]
    assert [(e.name,round(e.value*1e6)) for e in m.events] == [
        ("暂停前",5),("暂停起点",5),("录制暂停",10),("暂停中",10),("录制恢复",20)]
"#;
        let output = process::Command::new("uv")
            .args([
                "run",
                "--no-project",
                "--with",
                "asammdf==8.8.32",
                "python",
                "-c",
                script,
            ])
            .arg(&done.last[0].path)
            .env(
                "UV_CACHE_DIR",
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/uv-cache"),
            )
            .output()
            .expect("运行第三方 MF4 回读");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let pauses: serde_json::Value =
        serde_json::from_slice(&fs::read(done.dir.join("pauses.json")).expect("读取暂停清单"))
            .expect("解析暂停清单");
    assert_eq!(
        pauses["channels"][0]["pauses"][0],
        serde_json::json!({"paused_us": 10, "resumed_us": 20})
    );
}

#[test]
fn marks_follow_segment_ownership_across_flush() {
    let (_cleanup, root) = temp_dir("marks-segments");
    let mut recorder = Recorder::start(root.clone(), &[ID.to_owned()]).expect("开始连续录制");
    let recording_dir = wait_for_recording_dir(&root);

    for index in 0..SEGMENT_POINTS - 1 {
        let time_us = index as u64;
        recorder.observe(&value_event(ID, time_us, sample_value(time_us)));
    }
    recorder
        .mark("首段".into(), "刷盘前".into())
        .expect("登记首段事件");
    let last_first = (SEGMENT_POINTS - 1) as u64;
    recorder.observe(&value_event(ID, last_first, sample_value(last_first)));
    wait_for_segment_dir(&recording_dir);

    let second_time = SEGMENT_POINTS as u64;
    recorder.observe(&value_event(ID, second_time, sample_value(second_time)));
    recorder
        .mark("次段".into(), "刷盘后".into())
        .expect("登记次段事件");
    let done = recorder.finish().expect("完成分段录制");

    let mut segments: Vec<_> = segment_dirs(&done.dir)
        .into_iter()
        .map(|dir| {
            let tracks = reopen_tracks(&dir).expect("重开分段");
            (dir, tracks)
        })
        .collect();
    assert_eq!(segments.len(), 2);
    segments.sort_by_key(|(_, tracks)| tracks[0].points[0].0);

    let first_events = read_events(&segments[0].0).expect("首段事件");
    assert_eq!(first_events.len(), 1);
    assert_eq!(first_events[0].timestamp_us, last_first - 1);
    assert_eq!(first_events[0].name, "首段");
    assert_eq!(first_events[0].comment, "刷盘前");

    let second_events = read_events(&segments[1].0).expect("次段事件");
    assert_eq!(second_events.len(), 1);
    assert_eq!(second_events[0].timestamp_us, second_time);
    assert_eq!(second_events[0].name, "次段");
    assert_eq!(second_events[0].comment, "刷盘后");

    let all = read_events(&done.dir).expect("整次录制事件");
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].name, "首段");
    assert_eq!(all[1].name, "次段");
}
