//! 固定录制开始时的通道集合。后台保存可独立重开的分段，界面不等待磁盘。
use super::{Playback, create_capture_dir, save_tracks, validate_track_id};
use openape_workbench::Event;
use std::{collections::HashMap, path::PathBuf, sync::mpsc, thread};

const SEGMENT: usize = 65536;
type Sample = (usize, u64, f64);

/// 以选中通道的单个采样点为计数单位。
#[derive(Default, Debug, serde::Serialize)]
pub struct Counts {
    /// 选中通道的接收点数，含暂停。
    pub received: u64,
    /// 暂停期间收到的点数。
    pub paused: u64,
    /// 队列拒收点数。
    pub dropped: u64,
    /// 成功落盘并重开验证的点数。
    pub written: u64,
}

/// 播放最后一段，其余段保留在目录中。
pub struct Completed {
    /// 包含全部分段的录制目录。
    pub dir: PathBuf,
    /// 结束时的对账数据。
    pub counts: Counts,
    /// 最后一段的回放数据。
    pub last: Vec<Playback>,
}

/// 独占后台线程的有界录制句柄。
pub struct Recorder {
    index: HashMap<String, usize>,
    tx: mpsc::SyncSender<Sample>,
    task: thread::JoinHandle<Result<Completed, String>>,
    counts: Counts,
    paused: bool,
}

impl Recorder {
    /// 根据开始录制时固定的信号集合判断通道是否参与本次录制。
    pub fn includes_prefix(&self, prefix: &str) -> bool {
        self.index.keys().any(|id| id.starts_with(prefix))
    }

    /// 固定选量并启动后台写入。
    pub fn start(root: PathBuf, ids: &[String]) -> Result<Self, String> {
        if ids.is_empty() {
            return Err("请先选择录制信号".into());
        }
        let mut index = HashMap::new();
        for (i, id) in ids.iter().enumerate() {
            validate_track_id(id).map_err(|e| e.to_string())?;
            if index.insert(id.clone(), i).is_some() {
                return Err("录制通道重复".into());
            }
        }
        let (tx, rx) = mpsc::sync_channel::<Sample>(SEGMENT);
        let names = ids.to_vec();
        let task = thread::Builder::new()
            .name("mf4-segments".into())
            .spawn(move || {
                let dir = create_capture_dir(&root).map_err(|e| e.to_string())?;
                std::fs::write(dir.join("incomplete"), b"recording").map_err(|e| e.to_string())?;
                let mut result = Completed {
                    dir,
                    counts: Counts::default(),
                    last: vec![],
                };
                let mut tracks: Vec<_> = names.into_iter().map(|id| (id, Vec::new())).collect();
                let mut pending = 0;
                for (i, time, value) in rx {
                    tracks[i].1.push((time, value));
                    pending += 1;
                    if pending == SEGMENT {
                        result.flush(&mut tracks)?;
                        pending = 0;
                    }
                }
                if pending != 0 {
                    result.flush(&mut tracks)?;
                }
                Ok(result)
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            index,
            tx,
            task,
            counts: Counts::default(),
            paused: false,
        })
    }
    /// 暂停时仅计数。
    pub fn paused(&self) -> bool {
        self.paused
    }
    /// 暂停或恢复写入。
    pub fn toggle_pause(&mut self) {
        self.paused = !self.paused;
    }
    /// 后台已退出，调用 finish 取得结果。
    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }
    /// 提交一个接收事件，不等待磁盘。
    pub fn observe(&mut self, event: &Event) {
        let Event::Value(id, p) = event else {
            return;
        };
        let Some(&i) = self.index.get(id) else {
            return;
        };
        self.counts.received += 1;
        if self.paused {
            self.counts.paused += 1;
        } else if self.tx.try_send((i, p.time_us, p.value)).is_err() {
            self.counts.dropped += 1;
        }
    }
    /// 等待末段落盘。必须从后台线程调用。
    pub fn finish(self) -> Result<Completed, String> {
        drop(self.tx);
        let mut done = self.task.join().map_err(|_| "录制线程异常")??;
        let counts = Counts {
            written: done.counts.written,
            ..self.counts
        };
        if counts.received != counts.paused + counts.written + counts.dropped {
            return Err("录制计数不一致".into());
        }
        let report = serde_json::to_vec_pretty(&counts).map_err(|e| e.to_string())?;
        std::fs::write(done.dir.join("counts.json"), report).map_err(|e| e.to_string())?;
        std::fs::remove_file(done.dir.join("incomplete")).map_err(|e| e.to_string())?;
        done.counts = counts;
        Ok(done)
    }
}
impl Completed {
    fn flush(&mut self, tracks: &mut [(String, Vec<(u64, f64)>)]) -> Result<(), String> {
        let batch: Vec<_> = tracks
            .iter_mut()
            .filter(|(_, v)| !v.is_empty())
            .map(|(id, v)| (id.clone(), std::mem::take(v)))
            .collect();
        self.last =
            save_tracks(&self.dir, &batch).map_err(|e| format!("{} · {e}", self.dir.display()))?;
        self.counts.written += self.last.iter().map(|v| v.points.len() as u64).sum::<u64>();
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use openape_workbench::{Point, Raw};
    #[test]
    fn recording_pause_preserves_time_and_accounts_for_samples() {
        let root = std::env::temp_dir().join(format!("live-mf4-{}", std::process::id()));
        let mut rec = Recorder::start(root.clone(), &["a".into(), "b".into()]).unwrap();
        for t in 0..6 {
            if t == 1 || t == 3 {
                rec.toggle_pause();
            }
            for id in ["a", "b", "unselected"] {
                rec.observe(&Event::Value(
                    id.into(),
                    Point {
                        time_us: t,
                        raw: Raw::Daq(2.),
                        value: 2.,
                    },
                ));
            }
        }
        let done = rec.finish().unwrap();
        assert_eq!(
            (
                done.counts.received,
                done.counts.paused,
                done.counts.written,
                done.counts.dropped
            ),
            (12, 4, 8, 0)
        );
        assert_eq!(done.last[0].points, [(0, 2.), (3, 2.), (4, 2.), (5, 2.)]);
        assert!(!done.dir.join("incomplete").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
