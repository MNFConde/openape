//! 标定提交优先使用回读时刻；缺失时按接收通道最近采样时间估算，并在详情中注明。
use super::{WorkspaceModel, channels::Channel};
use gpui::*;
use openape_desktop_source::recording::Playback;
use tokio::sync::mpsc;

#[derive(Clone)]
pub(super) struct Marker {
    pub(super) number: u64,
    pub(super) time_us: u64,
    pub(super) detail: String,
}

pub(super) fn subscribe(
    channel: &Channel,
    cx: &mut Context<WorkspaceModel>,
) -> mpsc::UnboundedSender<(Option<u64>, String)> {
    let target = match channel {
        Channel::Secondary(parent) => parent.clone(),
        _ => cx.weak_entity(),
    };
    let (prefix, index) = channel.identity().unwrap_or(("主通道", 0));
    let (tx, mut rx) = mpsc::unbounded_channel::<(Option<u64>, String)>();
    cx.spawn(async move |_, cx| {
        while let Some((readback_time, detail)) = rx.recv().await {
            if target
                .update(cx, |model, cx| {
                    model.mark_number += 1;
                    let number = model.mark_number;
                    let (time, estimated) =
                        select_commit_time(readback_time, model.recent_time[index]);
                    let detail = commit_detail(
                        format!("{} · {detail}", prefix.trim_end_matches('/')),
                        estimated,
                    );
                    if let Some(time_us) = time {
                        let list = if model.playback.is_some() {
                            &mut model.live_markers
                        } else {
                            &mut model.markers
                        };
                        if list.len() >= 1024 {
                            list.remove(0);
                        }
                        list.push(Marker {
                            number,
                            time_us,
                            detail: detail.clone(),
                        });
                    }
                    model.notice = match (time, estimated) {
                        (Some(_), true) => {
                            format!("标定 #{number} 已回读，时间为最近采样估算")
                        }
                        (Some(_), false) => format!("标定 #{number} 已回读"),
                        (None, _) => format!("标定 #{number} 已回读，暂无采样时间"),
                    };
                    if let (Some(rec), Some(time_us)) = (model.recording.as_mut(), time)
                        && let Err(e) = rec.mark_at(time_us, number.to_string(), detail)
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

fn select_commit_time(readback: Option<u64>, recent: Option<u64>) -> (Option<u64>, bool) {
    match readback {
        Some(time_us) => (Some(time_us), false),
        None => (recent, recent.is_some()),
    }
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
        self.playback = Some(tracks);
        let task = tokio::task::spawn_blocking(move || {
            openape_desktop_source::report::replay_markers(&paths)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |model, cx| {
                if model.replay_generation != generation {
                    return;
                }
                match result {
                    Ok(items) => {
                        model.markers = items
                            .into_iter()
                            .map(|(time_us, number, detail)| Marker {
                                number,
                                time_us,
                                detail,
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
    use super::{commit_detail, select_commit_time};

    #[test]
    fn commit_marker_prefers_readback_and_marks_recent_fallback_estimated() {
        assert_eq!(
            select_commit_time(Some(1_200), Some(900)),
            (Some(1_200), false)
        );
        assert_eq!(select_commit_time(None, Some(900)), (Some(900), true));
        assert_eq!(select_commit_time(None, None), (None, false));

        assert_eq!(commit_detail("回读完成".to_owned(), false), "回读完成");
        let estimated = commit_detail("回读完成".to_owned(), true);
        assert!(estimated.contains("回读完成"));
        assert!(estimated.contains("估算"));
    }
}
