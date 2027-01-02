//! 标定提交优先使用回读时刻；缺失时按接收通道最近采样时间估算，并在详情中注明。
use super::{WorkspaceModel, channels::Channel};
use gpui::*;
use openape_desktop_source::recording::{Playback, TimelineEvent, TimelineOutcome, TimelineSource};
use tokio::sync::mpsc;

static MARKER_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Clone)]
pub(super) struct Marker {
    pub(super) id: u64,
    pub(super) number: u64,
    pub(super) kind: MarkerKind,
    pub(super) label: String,
    pub(super) time_us: u64,
    pub(super) detail: String,
    pub(super) cause: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MarkerKind {
    Success,
    Failure,
    Rollback,
}

pub(super) fn subscribe(
    channel: &Channel,
    source: TimelineSource,
    cx: &mut Context<WorkspaceModel>,
) -> mpsc::UnboundedSender<(Option<u64>, String)> {
    let target = match channel {
        Channel::Secondary(parent) => parent.clone(),
        _ => cx.weak_entity(),
    };
    let (prefix, index) = channel.identity().unwrap_or(("主通道", 0));
    let (tx, mut rx) = mpsc::unbounded_channel::<(Option<u64>, String)>();
    cx.spawn(async move |_, cx| {
        while let Some((readback_time, raw_detail)) = rx.recv().await {
            if target
                .update(cx, |model, cx| {
                    let number = next_success_number(&mut model.mark_number, true)
                        .unwrap_or(model.mark_number);
                    let (time, estimated) =
                        select_commit_time(readback_time, model.recent_time[index]);
                    let detail = commit_detail(
                        format!("{} · {raw_detail}", prefix.trim_end_matches('/')),
                        estimated,
                    );
                    if let Some(time_us) = time {
                        push_marker(
                            model,
                            number,
                            MarkerKind::Success,
                            number.to_string(),
                            time_us,
                            detail.clone(),
                            source,
                        );
                    }
                    model.notice = match (time, estimated) {
                        (Some(_), true) => {
                            format!("标定 #{number} 已回读，时间为最近采样估算")
                        }
                        (Some(_), false) => format!("标定 #{number} 已回读"),
                        (None, _) => format!("标定 #{number} 已回读，暂无采样时间"),
                    };
                    if let Some(rec) = model.recording.as_mut()
                        && let Some(time_us) = time
                        && let Err(e) =
                            rec.mark_at_with_source(time_us, number.to_string(), detail, source)
                    {
                        model.notice = format!("标定 #{number} 已回读，录制标记失败 · {e}");
                    }
                    cx.notify();
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
    tx
}

/// 失败、回滚与设备故障的独立入口，不参与成功编号。
pub(super) fn subscribe_non_success(
    channel: &Channel,
    cx: &mut Context<WorkspaceModel>,
) -> mpsc::UnboundedSender<TimelineEvent> {
    let target = match channel {
        Channel::Secondary(parent) => parent.clone(),
        _ => cx.weak_entity(),
    };
    let (prefix, index) = channel.identity().unwrap_or(("主通道", 0));
    let (tx, mut rx) = mpsc::unbounded_channel::<TimelineEvent>();
    cx.spawn(async move |_, cx| {
        while let Some(event) = rx.recv().await {
            if event.outcome == TimelineOutcome::Success {
                continue;
            }
            if target
                .update(cx, |model, cx| {
                    let kind = if event.outcome == TimelineOutcome::Rollback {
                        MarkerKind::Rollback
                    } else {
                        MarkerKind::Failure
                    };
                    let label = event.label(None);
                    let (time, estimated) = if event.time_us.is_some() {
                        (event.time_us, false)
                    } else {
                        (model.recent_time[index], model.recent_time[index].is_some())
                    };
                    let detail = commit_detail(
                        format!("{} · {}", prefix.trim_end_matches('/'), event.detail),
                        estimated,
                    );
                    if let Some(time_us) = time {
                        push_marker(model, 0, kind, label, time_us, detail.clone(), event.source);
                    }
                    model.notice = match kind {
                        MarkerKind::Failure => format!("失败事件 · {}", event.detail),
                        MarkerKind::Rollback => format!("回滚事件 · {}", event.detail),
                        MarkerKind::Success => unreachable!(),
                    };
                    if let Some(rec) = model.recording.as_mut()
                        && let Some(record_event) = (TimelineEvent {
                            time_us: time,
                            detail,
                            ..event.clone()
                        })
                        .to_mf4_event(None)
                        && let Err(error) = rec.event_at(record_event)
                    {
                        model.notice = format!("时间轴事件未写入录制 · {error}");
                    }
                    cx.notify();
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
    tx
}

fn push_marker(
    model: &mut WorkspaceModel,
    number: u64,
    kind: MarkerKind,
    label: String,
    time_us: u64,
    detail: String,
    cause: TimelineSource,
) {
    let list = if model.playback.is_some() {
        &mut model.live_markers
    } else {
        &mut model.markers
    };
    if list.len() >= 1024 {
        list.remove(0);
    }
    list.push(Marker {
        id: MARKER_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        number,
        kind,
        label,
        time_us,
        detail,
        cause: cause.mf4_cause(),
    });
}

fn select_commit_time(readback: Option<u64>, recent: Option<u64>) -> (Option<u64>, bool) {
    match readback {
        Some(time_us) => (Some(time_us), false),
        None => (recent, recent.is_some()),
    }
}

fn next_success_number(counter: &mut u64, successful: bool) -> Option<u64> {
    if !successful {
        return None;
    }
    *counter = counter.saturating_add(1);
    Some(*counter)
}

fn commit_detail(detail: String, estimated: bool) -> String {
    if estimated {
        format!("{detail} · 时间按最近采样估算")
    } else {
        detail
    }
}

impl WorkspaceModel {
    pub(super) fn set_replay(&mut self, tracks: Vec<Playback>, cx: &mut Context<Self>) {
        if self.playback.is_none() {
            self.live_markers = std::mem::take(&mut self.markers);
        }
        self.markers.clear();
        self.replay_generation += 1;
        let generation = self.replay_generation;
        let paths = tracks
            .iter()
            .map(|track| track.path.clone())
            .collect::<Vec<_>>();
        self.point.replay_breaks = None;
        self.playback = Some(tracks);
        let task = tokio::task::spawn_blocking(move || {
            (
                openape_desktop_source::report::replay_markers_with_cause(&paths),
                openape_desktop_source::operating_point::replay_breaks(&paths),
            )
        });
        cx.spawn(async move |this, cx| {
            let (result, breaks) = task.await.unwrap_or_else(|e| (Err(e.to_string()), None));
            let _ = this.update(cx, |model, cx| {
                if model.replay_generation != generation {
                    return;
                }
                model.point.replay_breaks = breaks;
                match result {
                    Ok(items) => {
                        model.markers = items
                            .into_iter()
                            .map(|(time_us, number, detail, cause)| {
                                let (kind, label, detail) = if number == 0 {
                                    if let Some(detail) = detail.strip_prefix("回滚 · ") {
                                        (MarkerKind::Rollback, "回滚".to_owned(), detail.to_owned())
                                    } else if let Some(detail) = detail.strip_prefix("失败 · ") {
                                        (MarkerKind::Failure, "失败".to_owned(), detail.to_owned())
                                    } else {
                                        (MarkerKind::Failure, "失败".to_owned(), detail)
                                    }
                                } else {
                                    (MarkerKind::Success, number.to_string(), detail)
                                };
                                Marker {
                                    id: MARKER_SEQUENCE
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                                    number,
                                    kind,
                                    label,
                                    time_us,
                                    detail,
                                    cause,
                                }
                            })
                            .collect()
                    }
                    Err(e) => model.notice = format!("曲线已打开，时间标记读取失败 · {e}"),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{commit_detail, next_success_number, select_commit_time};

    #[test]
    fn non_success_markers_do_not_consume_calibration_numbers() {
        let mut counter = 0;
        assert_eq!(next_success_number(&mut counter, false), None);
        assert_eq!(next_success_number(&mut counter, false), None);
        assert_eq!(counter, 0);
        assert_eq!(next_success_number(&mut counter, true), Some(1));
        assert_eq!(next_success_number(&mut counter, false), None);
        assert_eq!(next_success_number(&mut counter, true), Some(2));
    }

    #[test]
    fn commit_marker_prefers_readback_and_marks_recent_fallback_estimated() {
        assert_eq!(
            select_commit_time(Some(1_200), Some(900)),
            (Some(1_200), false)
        );
        assert_eq!(select_commit_time(None, Some(900)), (Some(900), true));

        assert_eq!(commit_detail("回读完成".to_owned(), false), "回读完成");
        let estimated = commit_detail("回读完成".to_owned(), true);
        assert!(estimated.contains("回读完成"));
        assert!(estimated.contains("估算"));
    }
}
