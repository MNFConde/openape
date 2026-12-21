//! 将单路有界观测窗口存为 MF4 并独立重开。调用方在后台线程执行文件操作。
use openape_format_mf4::{ChannelSpec, Reader, Writer};
use std::path::{Path, PathBuf};

/// 仅返回重新解析的物理量，不伪造设备原始值。
#[derive(Debug)]
pub struct Playback {
    /// 独立文件的位置。
    pub path: PathBuf,
    /// 稳定观测量 ID。
    pub id: String,
    /// 相对时间（微秒）与物理量。
    pub points: Vec<(u64, f64)>,
}

/// 每份录制独占目录。即使多个窗口同时保存，也不能截断既有文件。
pub fn save_window(
    root: &Path,
    id: &str,
    points: &[(u64, f64)],
) -> Result<Playback, Box<dyn std::error::Error>> {
    if points.is_empty()
        || id.is_empty()
        || id == "time"
        || points.iter().any(|(_, v)| !v.is_finite())
        || points.windows(2).any(|pair| pair[0].0 > pair[1].0)
    {
        return Err("无有效录制数据或时间倒退".into());
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    std::fs::create_dir_all(root)?;
    let dir = root.join(format!("capture-{stamp}-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let path = dir.join("window.mf4");
    let mut writer = Writer::create(&path, &[ChannelSpec::new(id)])?;
    for &(time, value) in points {
        writer.write_row(time as f64 / 1_000_000.0, &[value])?;
    }
    writer.finish()?;
    let playback = reopen(&path)?;
    if playback.id != id || playback.points != points {
        return Err(format!("重开数据不一致：{}", path.display()).into());
    }
    Ok(playback)
}

/// 只接受窗口录制使用的单数据列布局。
pub fn reopen(path: &Path) -> Result<Playback, Box<dyn std::error::Error>> {
    let reader = Reader::open(path)?;
    let [id] = reader.channel_names() else {
        return Err("需要单通道 MF4".into());
    };
    let mut points = Vec::new();
    for row in reader.rows()? {
        let [value] = row.values.as_slice() else {
            return Err("MF4 数据列缺失".into());
        };
        points.push((row.timestamp_us, *value));
    }
    Ok(Playback {
        path: path.to_owned(),
        id: id.clone(),
        points,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn physical_window_round_trips_without_overwriting_previous_capture()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("openape-window-{}", std::process::id()));
        let points = [(100_123, -0.125), (300_456, 8.0)];
        let first = save_window(&dir, "can:00000100:EngineSpeed", &points)?;
        let second = save_window(&dir, "xcp:obs_flags", &points)?;
        assert_ne!(first.path, second.path);
        assert_eq!(reopen(&first.path)?.points, points);
        assert!(save_window(&dir, "", &points).is_err());
        assert!(save_window(&dir, "x", &[]).is_err());
        assert!(save_window(&dir, "x", &[(0, f64::NAN)]).is_err());
        assert!(save_window(&dir, "x", &[(1, 0.), (0, 0.)]).is_err());
        assert!(save_window(&first.path, "x", &points).is_err());
        assert!(save_window(&dir, "time", &points).is_err());
        let multi = dir.join("multi.mf4");
        let mut writer = Writer::create(&multi, &[ChannelSpec::new("a"), ChannelSpec::new("b")])?;
        writer.write_row(0.0, &[0., 1.])?;
        writer.finish()?;
        assert!(reopen(&multi).is_err());
        std::fs::remove_file(multi)?;
        for file in [first.path, second.path] {
            std::fs::remove_file(&file)?;
            assert!(reopen(&file).is_err());
            std::fs::remove_dir(file.parent().ok_or("缺少目录")?)?;
        }
        std::fs::remove_dir(dir)?;
        Ok(())
    }
}
