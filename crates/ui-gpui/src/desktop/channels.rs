//! 每个端口只有一个订阅。标定租约和写命令跟随端口，只有只读投影汇入同一表格。
use super::*;
use openape_desktop_source::recording::{TimelineEvent, TimelineOutcome, TimelineSource};
use openape_workbench::{AccessScope, Event};

#[derive(Clone)]
pub(super) enum Channel {
    Single,
    Primary,
    Secondary(WeakEntity<WorkspaceModel>),
}

impl Channel {
    pub(super) fn identity(&self) -> Option<(&'static str, usize)> {
        match self {
            Self::Single => None,
            Self::Primary => Some(("A/", 0)),
            Self::Secondary(_) => Some(("B/", 1)),
        }
    }
}

// 额外端口必须显式配置。本机没有第二个服务时绝不代为启动或重定向到 A。
pub(super) fn secondary_port(primary: u16) -> Result<Option<u16>, String> {
    let Some(value) = std::env::var_os("OPENAPE_SECONDARY_PORT") else {
        return Ok(None);
    };
    let port = value
        .to_str()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&p| p != 0 && p != primary)
        .ok_or_else(|| "第二通道端口无效或与主通道重复，已禁用 B".to_owned())?;
    Ok(Some(port))
}

fn recent_time_index(channel: &Channel) -> usize {
    channel.identity().map_or(0, |(_, index)| index)
}

fn stream_failure_event(event: &Event, recent_time: Option<u64>) -> Option<TimelineEvent> {
    let Event::Failed(_) = event else {
        return None;
    };
    let time_us = recent_time?;
    Some(TimelineEvent {
        time_us: Some(time_us),
        source: TimelineSource::Fault,
        outcome: TimelineOutcome::Failure,
        detail: "订阅连接失败".to_owned(),
    })
}

impl WorkspaceModel {
    pub(super) fn install_snapshot(
        &mut self,
        snapshot: openape_desktop_source::settings::Snapshot,
        cx: &mut Context<Self>,
    ) {
        self.catalog_ids = snapshot.signals.keys().cloned().collect();
        match &self.channel {
            Channel::Single => {
                self.snapshot = snapshot;
                self.catalog_revision = self.catalog_revision.wrapping_add(1);
            }
            Channel::Primary => self.replace_details("A/", snapshot),
            Channel::Secondary(target) => {
                let _ = target.update(cx, |model, cx| {
                    model.replace_details("B/", snapshot);
                    cx.notify();
                });
            }
        }
    }

    fn replace_details(
        &mut self,
        prefix: &str,
        snapshot: openape_desktop_source::settings::Snapshot,
    ) {
        self.catalog_revision = self.catalog_revision.wrapping_add(1);
        self.snapshot.event = snapshot.event;
        self.snapshot
            .signals
            .retain(|id, _| !id.starts_with(prefix));
        self.snapshot
            .characteristics
            .retain(|id, _| !id.starts_with(prefix));
        self.snapshot.signals.extend(
            snapshot
                .signals
                .into_iter()
                .map(|(id, details)| (format!("{prefix}{id}"), details)),
        );
        self.snapshot.characteristics.extend(
            snapshot
                .characteristics
                .into_iter()
                .map(|(id, details)| (format!("{prefix}{id}"), details)),
        );
    }

    pub(super) fn recording_uses_channel(&self, cx: &App) -> bool {
        match &self.channel {
            Channel::Single => self.recording.is_some(),
            Channel::Primary => self
                .recording
                .as_ref()
                .is_some_and(|r| r.includes_prefix("A/")),
            Channel::Secondary(target) => target.upgrade().is_some_and(|model| {
                model
                    .read(cx)
                    .recording
                    .as_ref()
                    .is_some_and(|r| r.includes_prefix("B/"))
            }),
        }
    }

    pub(super) fn recording_blocked(&self, cx: &App) -> bool {
        let Some(second) = &self.secondary else {
            return !self.access.allows(AccessScope::Device);
        };
        self.selected().iter().any(|id| {
            if id.starts_with("B/") {
                !second.read(cx).access.allows(AccessScope::Device)
            } else if id.starts_with("A/") {
                !self.access.allows(AccessScope::Device)
            } else {
                true
            }
        })
    }
    pub(super) fn subscribe(&mut self, cx: &mut Context<Self>) {
        let port = self.port;
        let channel = self.channel.clone();
        let target = match &channel {
            Channel::Secondary(target) => target.clone(),
            _ => cx.weak_entity(),
        };
        let mut restart = self.restart.clone();
        restart.borrow_and_update();
        if !matches!(channel, Channel::Secondary(_)) {
            self.reset_stream(&channel);
        }
        let mut rx = subscribe_segmented(port, Vec::new());
        let stream = cx.spawn(async move |_, cx| {
            let mut events = Vec::new();
            if matches!(channel, Channel::Secondary(_))
                && target
                    .update(cx, |m, cx| {
                        m.reset_stream(&channel);
                        cx.notify();
                    })
                    .is_err()
            {
                return;
            }
            loop {
                if rx.recv_many(&mut events, 4096).await == 0 {
                    if restart.changed().await.is_err() {
                        break;
                    }
                    if target
                        .update(cx, |model, cx| {
                            if let Some((prefix, _)) = channel.identity() {
                                if model
                                    .recording
                                    .as_ref()
                                    .is_some_and(|r| r.includes_prefix(prefix))
                                {
                                    model.finish_recording(cx);
                                }
                                model.replace_details(prefix, Default::default());
                            } else {
                                model.finish_recording(cx);
                                model.snapshot = Default::default();
                                model.catalog_revision = model.catalog_revision.wrapping_add(1);
                            }
                            model.catalog_ids.clear();
                            model.reset_stream(&channel);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                    rx = subscribe_segmented(port, Vec::new());
                    continue;
                }
                if target
                    .update(cx, |model, cx| {
                        for event in events.drain(..) {
                            if let Some(event) = event {
                                model.receive(&channel, event, cx);
                            } else {
                                model.point.pause();
                                if let Some(rec) = model.recording.as_mut() {
                                    rec.interrupt();
                                }
                                model.stream_serial = model.stream_serial.wrapping_add(1);
                                model.data.mark_stream_break(
                                    channel.identity().map_or("", |(prefix, _)| prefix),
                                );
                            }
                        }
                        if model.recording.as_ref().is_some_and(Recorder::finished) {
                            model.finish_recording(cx);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            }
        });
        self._stream = Some(stream);
    }
    fn reset_stream(&mut self, channel: &channels::Channel) {
        self.point.break_stream();
        self.stream_serial = self.stream_serial.wrapping_add(1);
        if let Some((source, index)) = channel.identity() {
            self.recent_time[index] = None;
            self.data.begin_stream(source);
            self.links[index] = "等待数据".into();
        } else {
            self.recent_time = [None; 2];
            self.data.begin_stream("");
        }
        self.filter_cache.get_mut().invalidate();
    }

    fn receive(&mut self, channel: &Channel, mut event: Event, cx: &mut Context<Self>) {
        let time_index = recent_time_index(channel);
        if matches!(&event, Event::End | Event::Failed(_)) {
            self.point.break_stream();
            if let Some(rec) = self.recording.as_mut() {
                rec.interrupt();
            }
            self.stream_serial = self.stream_serial.wrapping_add(1);
            self.data
                .mark_stream_break(channel.identity().map_or("", |(prefix, _)| prefix));
        }
        if let Some(failure) = stream_failure_event(&event, self.recent_time[time_index]) {
            self.send_stream_failure(channel, failure, cx);
        }
        if let Some((prefix, index)) = channel.identity() {
            match &mut event {
                Event::Value(id, _) => {
                    id.insert_str(0, prefix);
                    if self.links[index] != "接收中" {
                        self.links[index] = "接收中".into();
                    }
                }
                Event::DaqReceived => {}
                Event::End => {
                    self.links[index] = "订阅结束".into();
                    return;
                }
                Event::Failed(reason) => {
                    self.links[index] = format!("连接失败 · {reason}");
                    return;
                }
            }
        }
        if let Event::Value(id, p) = &event {
            self.observe_point(id, *p);
            self.recent_time[time_index] = Some(p.time_us);
        }
        if let Some(rec) = self.recording.as_mut() {
            rec.observe(&event);
        }
        self.data.apply(event);
    }

    fn send_stream_failure(
        &mut self,
        channel: &Channel,
        failure: TimelineEvent,
        cx: &mut Context<Self>,
    ) {
        match channel {
            Channel::Secondary(_) => {
                if let Some(secondary) = self.secondary.as_ref() {
                    secondary.update(cx, |secondary, _| {
                        let _ = secondary.non_success_events.send(failure);
                    });
                }
            }
            Channel::Single | Channel::Primary => {
                let _ = self.non_success_events.send(failure);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Channel, Event, TimelineOutcome, TimelineSource, recent_time_index, stream_failure_event,
    };

    #[test]
    fn stream_failure_uses_recent_time_without_exposing_reason() {
        let event = Event::Failed("/home/alice/daemon.log · token=secret".into());
        let failure = stream_failure_event(&event, Some(420)).expect("最近采样时间可靠");
        assert_eq!(failure.time_us, Some(420));
        assert_eq!(failure.source, TimelineSource::Fault);
        assert_eq!(failure.outcome, TimelineOutcome::Failure);
        assert_eq!(failure.detail, "订阅连接失败");
        assert!(!failure.detail.contains("alice"));
        assert!(!failure.detail.contains("secret"));
        assert!(stream_failure_event(&event, None).is_none());
        assert!(stream_failure_event(&Event::DaqReceived, Some(420)).is_none());
    }

    #[test]
    fn stream_failure_uses_its_own_channel_time_slot() {
        assert_eq!(Channel::Single.identity(), None);
        assert_eq!(Channel::Primary.identity(), Some(("A/", 0)));
        assert_eq!(recent_time_index(&Channel::Single), 0);
        assert_eq!(recent_time_index(&Channel::Primary), 0);
    }
}
