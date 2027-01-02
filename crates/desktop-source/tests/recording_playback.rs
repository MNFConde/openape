//! 跨段回放：单文件、分段目录、整次录制目录、恢复与安全拒绝回归。

use openape_desktop_source::recording::{list_segments, open_playback, save_tracks, save_window};
use std::env;
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

static NEXT_CASE: AtomicU64 = AtomicU64::new(0);

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn workspace(name: &str) -> (Cleanup, PathBuf) {
    let case = NEXT_CASE.fetch_add(1, Ordering::Relaxed);
    let path = env::temp_dir().join(format!(
        "openape-recording-playback-{name}-{}-{case}",
        process::id()
    ));
    let _ = fs::remove_dir_all(&path);
    (Cleanup(path.clone()), path)
}

#[test]
fn single_file_and_containing_directory_open_through_playback_layer() -> Result<(), Box<dyn Error>>
{
    let (_cleanup, root) = workspace("single");
    let points = [(100, 1.5), (200, -2.5)];
    let saved = save_window(&root, "xcp:rpm", &points)?;

    assert_eq!(list_segments(&saved.path)?, vec![saved.path.clone()]);
    let playbacks = open_playback(&saved.path)?;
    assert_eq!(playbacks.len(), 1);
    assert_eq!(playbacks[0].id, "xcp:rpm");
    assert_eq!(playbacks[0].points, points);

    let parent = saved.path.parent().ok_or("缺少录制父目录")?;
    assert_eq!(list_segments(parent)?, vec![saved.path.clone()]);
    let playbacks = open_playback(parent)?;
    assert_eq!(playbacks.len(), 1);
    assert_eq!(playbacks[0].points, points);
    Ok(())
}

#[test]
fn whole_recording_recovers_segments_in_write_order_and_opens_last() -> Result<(), Box<dyn Error>> {
    let (_cleanup, whole) = workspace("segments");
    let first_saved = save_tracks(
        &whole,
        &[
            ("xcp:rpm".to_owned(), vec![(0, 1.0), (10, 2.0)]),
            ("can:00000100:Speed".to_owned(), vec![(5, 3.0)]),
        ],
    )?;
    let first_dir = first_saved[0]
        .path
        .parent()
        .ok_or("缺少首段目录")?
        .to_path_buf();

    thread::sleep(Duration::from_millis(10));
    let second_saved = save_tracks(
        &whole,
        &[
            ("xcp:rpm".to_owned(), vec![(20, 4.0)]),
            ("can:00000100:Speed".to_owned(), vec![(25, 5.0)]),
        ],
    )?;
    let second_dir = second_saved[0]
        .path
        .parent()
        .ok_or("缺少末段目录")?
        .to_path_buf();

    fs::write(whole.join("incomplete"), b"recording")?;
    assert_eq!(
        list_segments(&whole)?,
        vec![first_dir.clone(), second_dir.clone()]
    );

    let first = open_playback(&first_dir)?;
    assert_eq!(
        first
            .iter()
            .map(|track| track.id.as_str())
            .collect::<Vec<_>>(),
        vec!["xcp:rpm", "can:00000100:Speed"]
    );
    assert_eq!(first[0].points, [(0, 1.0), (10, 2.0)]);

    let last = open_playback(&whole)?;
    assert_eq!(last.len(), 2);
    assert_eq!(last[0].id, "xcp:rpm");
    assert_eq!(last[0].points, [(20, 4.0)]);
    assert_eq!(last[1].id, "can:00000100:Speed");
    assert_eq!(last[1].points, [(25, 5.0)]);
    Ok(())
}

#[test]
fn opening_last_segment_does_not_read_earlier_track_payloads() -> Result<(), Box<dyn Error>> {
    let (_cleanup, whole) = workspace("last-only");
    let first_saved = save_tracks(&whole, &[("xcp:rpm".to_owned(), vec![(0, 1.0)])])?;
    let first_dir = first_saved[0]
        .path
        .parent()
        .ok_or("缺少首段目录")?
        .to_path_buf();
    thread::sleep(Duration::from_millis(10));
    let second_saved = save_tracks(&whole, &[("xcp:rpm".to_owned(), vec![(1, 2.0)])])?;
    let second_dir = second_saved[0]
        .path
        .parent()
        .ok_or("缺少末段目录")?
        .to_path_buf();

    fs::write(&first_saved[0].path, b"not an mf4")?;
    assert_eq!(list_segments(&whole)?, vec![first_dir.clone(), second_dir]);
    let last = open_playback(&whole)?;
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].points, [(1, 2.0)]);
    assert!(open_playback(&first_dir).is_err());
    Ok(())
}

#[test]
fn malformed_manifests_markers_and_escapes_are_rejected() -> Result<(), Box<dyn Error>> {
    let (_cleanup, root) = workspace("reject");
    let saved = save_tracks(
        &root,
        &[
            ("xcp:rpm".to_owned(), vec![(0, 1.0)]),
            ("xcp:flags".to_owned(), vec![(1, 2.0)]),
        ],
    )?;
    let dir = saved[0].path.parent().ok_or("缺少分段目录")?;
    let manifest_path = dir.join("manifest.json");
    let original = fs::read(&manifest_path)?;

    fs::write(&manifest_path, b"{")?;
    assert!(list_segments(dir).is_err());
    assert!(open_playback(dir).is_err());
    fs::write(&manifest_path, &original)?;

    let mut wrong_version: serde_json::Value = serde_json::from_slice(&original)?;
    wrong_version["schema_version"] = serde_json::Value::from(2_u64);
    fs::write(&manifest_path, serde_json::to_vec(&wrong_version)?)?;
    assert!(list_segments(dir).is_err());
    assert!(open_playback(dir).is_err());
    fs::write(&manifest_path, &original)?;

    let mut empty_tracks: serde_json::Value = serde_json::from_slice(&original)?;
    empty_tracks["tracks"] = serde_json::Value::Array(Vec::new());
    fs::write(&manifest_path, serde_json::to_vec(&empty_tracks)?)?;
    assert!(list_segments(dir).is_err());
    assert!(open_playback(dir).is_err());
    fs::write(&manifest_path, &original)?;

    let mut escaped: serde_json::Value = serde_json::from_slice(&original)?;
    escaped["tracks"][0]["path"] = serde_json::Value::String("../outside.mf4".to_owned());
    fs::write(&manifest_path, serde_json::to_vec(&escaped)?)?;
    assert!(list_segments(dir).is_err());
    assert!(open_playback(dir).is_err());
    fs::write(&manifest_path, &original)?;

    let marker = dir.join("incomplete");
    fs::write(&marker, b"recording")?;
    assert!(list_segments(dir).is_err());
    assert!(open_playback(dir).is_err());
    assert!(list_segments(&marker).is_err());
    assert!(open_playback(&marker).is_err());
    fs::remove_file(&marker)?;

    assert_eq!(list_segments(dir)?.len(), 1);
    assert_eq!(open_playback(dir)?.len(), 2);
    Ok(())
}

#[cfg(unix)]
#[test]
fn whole_recording_rejects_symlink_escape() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::symlink;

    let (_cleanup, root) = workspace("symlink");
    let whole = root.join("whole");
    fs::create_dir_all(&whole)?;
    let outside = root.join("outside");
    let outside_saved = save_tracks(&outside, &[("xcp:rpm".to_owned(), vec![(0, 1.0)])])?;
    let outside_segment = outside_saved[0].path.parent().ok_or("缺少外部段目录")?;
    symlink(outside_segment, whole.join("escape"))?;

    assert!(list_segments(&whole).is_err());
    assert!(open_playback(&whole).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn oversized_external_mf4_is_rejected_before_parsing() -> Result<(), Box<dyn Error>> {
    use openape_desktop_source::recording::MAX_MF4_BYTES;

    let (_cleanup, root) = workspace("oversize");
    fs::create_dir_all(&root)?;
    let path = root.join("oversized.mf4");
    let file = fs::File::create(&path)?;
    file.set_len(MAX_MF4_BYTES + 1)?;
    drop(file);

    assert_eq!(list_segments(&path)?, vec![path.clone()]);
    assert!(open_playback(&path).is_err());
    Ok(())
}
