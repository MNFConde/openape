//! 固定录制开始时的通道集合。后台保存可独立重开的分段，界面不等待磁盘。
use super::{
    Event as Mf4Event, Playback, TimelineSource, create_capture_dir,
    save_tracks_with_units_and_events, validate_track_id,
};
use openape_workbench::Event;
use std::{collections::HashMap, path::PathBuf, sync::mpsc, thread};

const SEGMENT: usize = 65536;
const PAUSES_FILE: &str = "pauses.json";
const PAUSE_SCHEMA_VERSION: u32 = 1;
const MAX_PAUSE_RECORDS: usize = 65_536;

enum RecordMessage {
    Sample {
        channel: usize,
        time_us: u64,
        value: f64,
    },
    Mark {
        time_us: u64,
        label: String,
        detail: String,
        source: TimelineSource,
    },
    Event(Mf4Event),
}

#[derive(Debug, serde::Serialize)]
struct PauseManifest {
    schema_version: u32,
    channels: Vec<ChannelPauses>,
}

#[derive(Debug, serde::Serialize)]
struct ChannelPauses {
    id: String,
    pauses: Vec<PauseInterval>,
}

#[derive(Debug, serde::Serialize)]
struct PauseInterval {
    paused_us: u64,
    resumed_us: Option<u64>,
}

#[derive(Default)]
struct PauseLog {
    channels: Vec<Vec<PauseInterval>>,
    records: usize,
    error: Option<String>,
}

impl PauseLog {
    fn new(channel_count: usize) -> Self {
        Self {
            channels: (0..channel_count).map(|_| Vec::new()).collect(),
            records: 0,
            error: None,
        }
    }

    fn observe_paused(&mut self, channel: usize, time_us: u64) {
        if self.error.is_some() {
            return;
        }
        let pauses = &mut self.channels[channel];
        if pauses
            .last()
            .is_some_and(|pause| pause.resumed_us.is_none())
        {
            return;
        }
        if self.records >= MAX_PAUSE_RECORDS {
            self.error = Some(format!("暂停标记超过上限：{MAX_PAUSE_RECORDS}"));
            return;
        }
        if let Err(error) = pauses.try_reserve(1) {
            self.error = Some(format!("暂停标记内存分配失败：{error}"));
            return;
        }
        pauses.push(PauseInterval {
            paused_us: time_us,
            resumed_us: None,
        });
        self.records += 1;
    }

    fn observe_resumed(&mut self, channel: usize, time_us: u64) {
        let paused_us = match self.channels[channel].last() {
            Some(pause) if pause.resumed_us.is_none() => pause.paused_us,
            _ => return,
        };
        if time_us < paused_us {
            if self.error.is_none() {
                self.error = Some(format!("暂停恢复样本时间倒退：{time_us} < {paused_us}"));
            }
            return;
        }
        if let Some(pause) = self.channels[channel].last_mut()
            && pause.resumed_us.is_none()
        {
            pause.resumed_us = Some(time_us);
        }
    }

    fn into_manifest(self, ids: Vec<String>) -> Result<PauseManifest, String> {
        if let Some(error) = self.error {
            return Err(error);
        }
        Ok(PauseManifest {
            schema_version: PAUSE_SCHEMA_VERSION,
            channels: ids
                .into_iter()
                .zip(self.channels)
                .filter_map(|(id, pauses)| {
                    (!pauses.is_empty()).then_some(ChannelPauses { id, pauses })
                })
                .collect(),
        })
    }
}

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
    ids: Vec<String>,
    tx: mpsc::SyncSender<RecordMessage>,
    task: thread::JoinHandle<Result<Completed, String>>,
    counts: Counts,
    paused: bool,
    marked_pause: bool,
    pause_log: PauseLog,
    latest_time_us: Option<u64>,
}

impl Recorder {
    /// 根据开始录制时固定的信号集合判断通道是否参与本次录制。
    pub fn includes_prefix(&self, prefix: &str) -> bool {
        self.index.keys().any(|id| id.starts_with(prefix))
    }

    /// 固定选量并启动后台写入。
    pub fn start(root: PathBuf, ids: &[String]) -> Result<Self, String> {
        Self::start_with_units(root, ids, HashMap::new())
    }

    /// 固定选量、关联各通道单位并启动后台写入。
    pub fn start_with_units(
        root: PathBuf,
        ids: &[String],
        units: HashMap<String, String>,
    ) -> Result<Self, String> {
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
        let (tx, rx) = mpsc::sync_channel::<RecordMessage>(SEGMENT);
        let names = ids.to_vec();
        let thread_names = names.clone();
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
                let mut tracks: Vec<_> = thread_names
                    .into_iter()
                    .map(|id| (id, Vec::new()))
                    .collect();
                let mut pending = 0;
                let mut pending_events = Vec::new();
                for message in rx {
                    match message {
                        RecordMessage::Sample {
                            channel,
                            time_us,
                            value,
                        } => {
                            tracks[channel].1.push((time_us, value));
                            pending += 1;
                            if pending == SEGMENT {
                                result.flush(&mut tracks, &units, &mut pending_events)?;
                                pending = 0;
                            }
                        }
                        RecordMessage::Mark {
                            time_us,
                            label,
                            detail,
                            source,
                        } => {
                            pending_events.push(
                                Mf4Event::marker(time_us, label)
                                    .with_cause(source.mf4_cause())
                                    .with_comment(detail),
                            );
                        }
                        RecordMessage::Event(event) => pending_events.push(event),
                    }
                }
                if pending != 0 || !pending_events.is_empty() {
                    result.flush(&mut tracks, &units, &mut pending_events)?;
                }
                Ok(result)
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            index,
            ids: names,
            tx,
            task,
            counts: Counts::default(),
            paused: false,
            marked_pause: false,
            pause_log: PauseLog::new(ids.len()),
            latest_time_us: None,
        })
    }
    /// 绑定录制实例及固定选量，避免待审批的停止误作用于下一次录制。
    pub fn identity(&self) -> (std::thread::ThreadId, &[String]) {
        (self.task.thread().id(), &self.ids)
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
    /// 写入一条外部提交成功的时间轴事件。
    ///
    /// 时间取当前录制基准（选中通道已收到样本的最大微秒时间），事件随
    /// 当前正在写入的分段落盘到该段每路 MF4。暂停录制期间仍可登记：
    /// 暂停样本不写入数据，但会推进时间基准，因此事件可落在暂停数据
    /// 缺口内，暂停区间仍由 `pauses.json` 记录；暂停后尚无新样本时沿用
    /// 暂停前最后的时间基准。尚未收到任何选中通道样本时返回错误。
    pub fn mark(&mut self, label: String, detail: String) -> Result<(), String> {
        let time_us = self
            .latest_time_us
            .ok_or_else(|| "尚未收到录制样本，无法对齐时间轴事件".to_owned())?;
        self.mark_at(time_us, label, detail)
    }

    /// 使用来源通道的采样时间，防止其它通道的更新把事件推向未来。
    pub fn mark_at(&mut self, time_us: u64, label: String, detail: String) -> Result<(), String> {
        self.mark_at_with_source(time_us, label, detail, TimelineSource::Manual)
    }

    /// 使用显式来源登记成功标记，供桌面、MCP 与脚本提交共用。
    pub fn mark_at_with_source(
        &mut self,
        time_us: u64,
        label: String,
        detail: String,
        source: TimelineSource,
    ) -> Result<(), String> {
        if self.latest_time_us.is_none() {
            return Err("尚未收到录制样本，无法对齐时间轴事件".into());
        }
        if label.trim().is_empty() {
            return Err("事件标签不能为空".into());
        }
        if label.contains('\0') || detail.contains('\0') {
            return Err("事件标签或详情不能包含 NUL".into());
        }
        if i64::try_from(time_us).is_err() {
            return Err("事件时间超出 MF4 时间基范围".into());
        }
        self.tx
            .try_send(RecordMessage::Mark {
                time_us,
                label,
                detail,
                source,
            })
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => "录制队列已满，时间轴事件未写入".to_owned(),
                mpsc::TrySendError::Disconnected(_) => {
                    "录制线程已退出，时间轴事件未写入".to_owned()
                }
            })
    }

    /// 将带有显式 MDF4 来源和结果类别的事件加入当前录制，不等待磁盘。
    pub fn event_at(&mut self, event: Mf4Event) -> Result<(), String> {
        if self.latest_time_us.is_none() {
            return Err("尚未收到录制样本，无法对齐时间轴事件".into());
        }
        if event.name.contains('\0') || event.comment.contains('\0') {
            return Err("事件名或注释不能包含 NUL".into());
        }
        if i64::try_from(event.timestamp_us).is_err() {
            return Err("事件时间超出 MF4 时间基范围".into());
        }
        self.tx
            .try_send(RecordMessage::Event(event))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => "录制队列已满，时间轴事件未写入".to_owned(),
                mpsc::TrySendError::Disconnected(_) => {
                    "录制线程已退出，时间轴事件未写入".to_owned()
                }
            })
    }
    /// 提交一个接收事件，不等待磁盘。
    pub fn observe(&mut self, event: &Event) {
        let Event::Value(id, p) = event else {
            return;
        };
        let Some(&i) = self.index.get(id) else {
            return;
        };
        self.latest_time_us = Some(
            self.latest_time_us
                .map_or(p.time_us, |latest| latest.max(p.time_us)),
        );
        self.counts.received += 1;
        // 同一次状态转换只登记一个录制级事件。无样本的切换不制造缺口。
        if self.paused != self.marked_pause && self.pause_log.error.is_none() {
            let label = if self.paused {
                "录制暂停"
            } else {
                "录制恢复"
            };
            if let Err(error) = self.mark(label.into(), String::new()) {
                self.pause_log.error = Some(format!("{label}事件失败：{error}"));
            }
            self.marked_pause = self.paused;
        }
        if self.paused {
            self.counts.paused += 1;
            self.pause_log.observe_paused(i, p.time_us);
        } else {
            self.pause_log.observe_resumed(i, p.time_us);
            if self
                .tx
                .try_send(RecordMessage::Sample {
                    channel: i,
                    time_us: p.time_us,
                    value: p.value,
                })
                .is_err()
            {
                self.counts.dropped += 1;
            }
        }
    }
    /// 等待末段落盘。必须从后台线程调用。
    pub fn finish(self) -> Result<Completed, String> {
        self.finish_with_metadata(|path, bytes| std::fs::write(path, bytes))
    }

    fn finish_with_metadata(
        self,
        write: impl Fn(&std::path::Path, &[u8]) -> std::io::Result<()>,
    ) -> Result<Completed, String> {
        drop(self.tx);
        let mut done = self.task.join().map_err(|_| "录制线程异常")??;
        let counts = Counts {
            written: done.counts.written,
            ..self.counts
        };
        if counts.received != counts.paused + counts.written + counts.dropped {
            return Err("录制计数不一致".into());
        }
        let pauses = self
            .pause_log
            .into_manifest(self.ids)
            .map_err(|error| format!("{} · {error}", done.dir.display()))?;
        let pause_report = serde_json::to_vec_pretty(&pauses)
            .map_err(|error| format!("{} · 序列化暂停标记失败：{error}", done.dir.display()))?;
        write(&done.dir.join(PAUSES_FILE), &pause_report).map_err(|error| {
            format!("{} · 写入 {PAUSES_FILE} 失败：{error}", done.dir.display())
        })?;
        let report = serde_json::to_vec_pretty(&counts).map_err(|e| e.to_string())?;
        write(&done.dir.join("counts.json"), &report)
            .map_err(|e| format!("{} · 写入 counts.json 失败：{e}", done.dir.display()))?;
        std::fs::remove_file(done.dir.join("incomplete")).map_err(|e| e.to_string())?;
        done.counts = counts;
        Ok(done)
    }
}
impl Completed {
    fn flush(
        &mut self,
        tracks: &mut [(String, Vec<(u64, f64)>)],
        units: &HashMap<String, String>,
        events: &mut Vec<Mf4Event>,
    ) -> Result<(), String> {
        let mut batch: Vec<_> = tracks
            .iter_mut()
            .filter(|(_, v)| !v.is_empty())
            .map(|(id, v)| (id.clone(), std::mem::take(v)))
            .collect();
        if batch.is_empty() {
            if events.is_empty() {
                return Ok(());
            }
            batch = tracks
                .iter()
                .map(|(id, _)| (id.clone(), Vec::new()))
                .collect();
        }
        self.last = save_tracks_with_units_and_events(&self.dir, &batch, units, events)
            .map_err(|e| format!("{} · {e}", self.dir.display()))?;
        events.clear();
        self.counts.written += self.last.iter().map(|v| v.points.len() as u64).sum::<u64>();
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use openape_workbench::{Point, Raw};

    fn value_event(id: &str, time_us: u64, value: f64) -> Event {
        Event::Value(
            id.into(),
            Point {
                time_us,
                raw: Raw::Daq(value),
                value,
            },
        )
    }

    fn test_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("live-mf4-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    fn wait_for_recording_dir(root: &std::path::Path) -> PathBuf {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(entries) = std::fs::read_dir(root) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.join("incomplete").is_file() {
                        return path;
                    }
                }
            }
            assert!(std::time::Instant::now() < deadline, "等待录制目录超时");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn explicit_timeline_event_keeps_source_and_outcome_in_recording() {
        let root = test_root("explicit-event");
        let mut recorder = Recorder::start(root.clone(), &["a".into()]).expect("start recorder");
        recorder.observe(&value_event("a", 42, 1.0));
        let event = Mf4Event::marker(42, "回滚")
            .with_cause(openape_format_mf4::EVENT_CAUSE_ERROR)
            .with_comment("设备写入失败，批次已恢复");
        recorder
            .event_at(event.clone())
            .expect("enqueue explicit event");
        let completed = recorder.finish().expect("finish recording");
        assert_eq!(completed.last[0].events().expect("read event"), [event]);
        std::fs::remove_dir_all(root).expect("remove test recording");
    }

    #[test]
    fn continuous_mark_keeps_original_timeline_source() {
        let root = test_root("source-mark");
        let mut recorder = Recorder::start(root.clone(), &["a".into()]).expect("start recorder");
        recorder.observe(&value_event("a", 42, 1.0));
        recorder
            .mark_at_with_source(
                42,
                "1".into(),
                "脚本写入回读".into(),
                TimelineSource::Script,
            )
            .expect("enqueue script mark");
        let completed = recorder.finish().expect("finish recording");
        let events = completed.last[0].events().expect("read event");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].cause, TimelineSource::Script.mf4_cause());
        std::fs::remove_dir_all(root).expect("remove test recording");
    }

    #[test]
    fn storage_full_during_finalization_preserves_segment_and_incomplete_flag() {
        for target in [PAUSES_FILE, "counts.json"] {
            let root = test_root(target);
            let mut recorder = Recorder::start(root.clone(), &["a".into()]).unwrap();
            recorder.observe(&value_event("a", 2, 4.0));
            for n in 1..=3 {
                recorder.toggle_pause();
                recorder.observe(&value_event("a", 2 * n + 1, 5.0));
                recorder.toggle_pause();
                recorder.observe(&value_event("a", 2 * n + 2, 6.0));
            }
            let dir = wait_for_recording_dir(&root);
            let result = recorder.finish_with_metadata(|path, bytes| {
                if path.ends_with(target) {
                    Err(std::io::ErrorKind::StorageFull.into())
                } else {
                    std::fs::write(path, bytes)
                }
            });
            assert!(
                matches!(result,Err(e) if e.contains(target) && e.contains(&*dir.to_string_lossy()))
            );
            assert!(dir.join("incomplete").is_file());
            let segments = crate::recording::list_segments(&dir).unwrap();
            let restored = crate::recording::reopen_tracks(&segments[0]).unwrap();
            assert_eq!(restored[0].points, [(2, 4.), (4, 6.), (6, 6.), (8, 6.)]);
            assert_eq!(restored[0].events().unwrap().len(), 6);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn recording_pause_preserves_time_and_accounts_for_samples() {
        let root = test_root("basic");
        let mut rec = Recorder::start(root.clone(), &["a".into(), "b".into()]).unwrap();
        for t in 0..6 {
            if t == 1 || t == 3 {
                rec.toggle_pause();
            }
            for id in ["a", "b", "unselected"] {
                rec.observe(&value_event(id, t, 2.));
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
        let pauses: serde_json::Value =
            serde_json::from_slice(&std::fs::read(done.dir.join(PAUSES_FILE)).unwrap()).unwrap();
        assert_eq!(pauses["schema_version"], 1);
        assert_eq!(
            pauses["channels"],
            serde_json::json!([
                {"id": "a", "pauses": [{"paused_us": 1, "resumed_us": 3}]},
                {"id": "b", "pauses": [{"paused_us": 1, "resumed_us": 3}]}
            ])
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recording_pause_uses_first_paused_and_resumed_sample_per_channel() {
        let root = test_root("channels");
        let units = HashMap::from([("a".to_owned(), "rev/min".to_owned())]);
        let mut rec =
            Recorder::start_with_units(root.clone(), &["a".into(), "b".into(), "c".into()], units)
                .unwrap();

        rec.observe(&value_event("a", 0, 0.0));
        rec.observe(&value_event("b", 1, 1.0));
        rec.toggle_pause();
        rec.observe(&value_event("a", 10, 10.0));
        rec.observe(&value_event("a", 11, 11.0));
        rec.observe(&value_event("b", 12, 12.0));
        rec.observe(&value_event("b", 13, 13.0));
        rec.toggle_pause();
        rec.observe(&value_event("a", 20, 20.0));
        rec.observe(&value_event("a", 21, 21.0));
        rec.observe(&value_event("b", 22, 22.0));
        rec.toggle_pause();
        rec.observe(&value_event("b", 30, 30.0));
        rec.observe(&value_event("a", 31, 31.0));
        rec.toggle_pause();
        rec.observe(&value_event("b", 40, 40.0));
        rec.observe(&value_event("a", 41, 41.0));
        rec.observe(&value_event("a", 50, 50.0));
        rec.observe(&value_event("b", 51, 51.0));

        let done = rec.finish().unwrap();
        assert_eq!(
            (
                done.counts.received,
                done.counts.paused,
                done.counts.written,
                done.counts.dropped
            ),
            (15, 6, 9, 0)
        );
        assert_eq!(
            done.last[0].points,
            [(0, 0.0), (20, 20.0), (21, 21.0), (41, 41.0), (50, 50.0)]
        );
        assert_eq!(
            done.last[1].points,
            [(1, 1.0), (22, 22.0), (40, 40.0), (51, 51.0)]
        );
        assert!(contains_bytes(
            &std::fs::read(&done.last[0].path).unwrap(),
            b"rev/min"
        ));
        assert!(!contains_bytes(
            &std::fs::read(&done.last[1].path).unwrap(),
            b"rev/min"
        ));

        let pauses: serde_json::Value =
            serde_json::from_slice(&std::fs::read(done.dir.join(PAUSES_FILE)).unwrap()).unwrap();
        assert_eq!(
            pauses["channels"],
            serde_json::json!([
                {
                    "id": "a",
                    "pauses": [
                        {"paused_us": 10, "resumed_us": 20},
                        {"paused_us": 31, "resumed_us": 41}
                    ]
                },
                {
                    "id": "b",
                    "pauses": [
                        {"paused_us": 12, "resumed_us": 22},
                        {"paused_us": 30, "resumed_us": 40}
                    ]
                }
            ])
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recording_finish_while_paused_keeps_unresolved_marker() {
        let root = test_root("open");
        let mut rec = Recorder::start(root.clone(), &["a".into()]).unwrap();
        rec.observe(&value_event("a", 5, 5.0));
        rec.toggle_pause();
        rec.observe(&value_event("a", 9, 9.0));
        rec.observe(&value_event("a", 10, 10.0));

        let done = rec.finish().unwrap();
        let pauses: serde_json::Value =
            serde_json::from_slice(&std::fs::read(done.dir.join(PAUSES_FILE)).unwrap()).unwrap();
        assert_eq!(
            pauses["channels"][0]["pauses"][0],
            serde_json::json!({"paused_us": 9, "resumed_us": null})
        );
        assert_eq!(done.last[0].points, [(5, 5.0)]);
        assert_eq!(
            (
                done.counts.received,
                done.counts.paused,
                done.counts.written
            ),
            (3, 2, 1)
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pause_log_reports_limit_without_dropping_markers() {
        let mut log = PauseLog::new(1);
        for cycle in 0..MAX_PAUSE_RECORDS {
            let time = cycle as u64 * 2;
            log.observe_paused(0, time);
            log.observe_resumed(0, time + 1);
            assert!(log.error.is_none());
        }
        assert_eq!(log.records, MAX_PAUSE_RECORDS);
        assert_eq!(log.channels[0].len(), MAX_PAUSE_RECORDS);

        log.observe_paused(0, MAX_PAUSE_RECORDS as u64 * 2);
        let error = log.error.take().unwrap();
        assert!(error.contains("暂停标记"), "{error}");
        assert_eq!(log.channels[0].len(), MAX_PAUSE_RECORDS);
    }

    #[test]
    fn recording_finish_reports_pause_marker_failure_and_keeps_incomplete() {
        let root = test_root("marker-failure");
        let mut rec = Recorder::start(root.clone(), &["a".into()]).unwrap();
        let dir = wait_for_recording_dir(&root);
        rec.pause_log.error = Some("暂停标记超过上限".into());
        rec.observe(&value_event("a", 0, 1.0));

        let error = match rec.finish() {
            Ok(_) => panic!("暂停标记失败时不应完成收尾"),
            Err(error) => error,
        };
        assert!(error.contains("暂停标记"), "{error}");
        assert!(dir.join("incomplete").is_file());
        assert!(!dir.join("counts.json").exists());
        assert!(!dir.join(PAUSES_FILE).exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recording_finish_reports_pauses_json_write_failure() {
        let root = test_root("pauses-write-failure");
        let mut rec = Recorder::start(root.clone(), &["a".into()]).unwrap();
        let dir = wait_for_recording_dir(&root);
        std::fs::create_dir(dir.join(PAUSES_FILE)).unwrap();
        rec.observe(&value_event("a", 0, 1.0));

        let error = match rec.finish() {
            Ok(_) => panic!("pauses.json 写入失败时不应完成收尾"),
            Err(error) => error,
        };
        assert!(error.contains(PAUSES_FILE), "{error}");
        assert!(dir.join("incomplete").is_file());
        assert!(!dir.join("counts.json").exists());
        assert!(std::fs::metadata(dir.join(PAUSES_FILE)).unwrap().is_dir());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn backpressure_counts_keep_pause_identity_and_recover_without_sleep() {
        let root = test_root("backpressure");
        let dir = root.join("capture");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("incomplete"), b"recording").unwrap();

        let (tx, rx) = std::sync::mpsc::sync_channel::<RecordMessage>(1);
        let (command_tx, command_rx) = std::sync::mpsc::channel::<()>();
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();
        let worker_dir = dir.clone();
        let task: std::thread::JoinHandle<Result<Completed, String>> =
            std::thread::spawn(move || {
                let mut written = 0u64;
                while command_rx.recv().is_ok() {
                    while let Ok(message) = rx.try_recv() {
                        if matches!(message, RecordMessage::Sample { .. }) {
                            written += 1;
                        }
                    }
                    ack_tx.send(()).unwrap();
                }
                for message in rx {
                    if matches!(message, RecordMessage::Sample { .. }) {
                        written += 1;
                    }
                }
                Ok(Completed {
                    dir: worker_dir,
                    counts: Counts {
                        written,
                        ..Counts::default()
                    },
                    last: Vec::new(),
                })
            });
        let mut rec = Recorder {
            index: HashMap::from([("a".to_owned(), 0)]),
            ids: vec!["a".to_owned()],
            tx,
            task,
            counts: Counts::default(),
            paused: false,
            marked_pause: false,
            pause_log: PauseLog::new(1),
            latest_time_us: None,
        };

        rec.observe(&value_event("a", 10, 1.0));
        rec.observe(&value_event("a", 11, 2.0));
        assert_eq!(rec.counts.received, 2);
        assert_eq!(rec.counts.dropped, 1, "队列满时必须确定性拒收");

        command_tx.send(()).unwrap();
        ack_rx.recv().unwrap();

        rec.toggle_pause();
        rec.observe(&value_event("a", 12, 3.0));
        rec.observe(&value_event("a", 13, 4.0));
        rec.observe(&value_event("a", 14, 5.0));
        assert_eq!(rec.counts.paused, 3);

        command_tx.send(()).unwrap();
        ack_rx.recv().unwrap();

        rec.toggle_pause();
        rec.observe(&value_event("a", 15, 6.0));
        assert_eq!(
            rec.counts.dropped, 2,
            "恢复标记占满容量时恢复样本仍须计入 dropped"
        );

        command_tx.send(()).unwrap();
        ack_rx.recv().unwrap();

        rec.observe(&value_event("a", 16, 7.0));
        assert_eq!(rec.counts.received, 7);
        assert_eq!(rec.counts.dropped, 2, "队列排空后的样本必须恢复接收");
        assert!(!rec.paused);

        drop(command_tx);
        let done = rec.finish().unwrap();
        assert_eq!(
            (
                done.counts.received,
                done.counts.paused,
                done.counts.written,
                done.counts.dropped
            ),
            (7, 3, 2, 2)
        );
        assert_eq!(
            done.counts.received,
            done.counts.paused + done.counts.written + done.counts.dropped
        );
        let pauses: serde_json::Value =
            serde_json::from_slice(&std::fs::read(done.dir.join(PAUSES_FILE)).unwrap()).unwrap();
        assert_eq!(
            pauses["channels"][0]["pauses"][0],
            serde_json::json!({"paused_us": 12, "resumed_us": 15})
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
