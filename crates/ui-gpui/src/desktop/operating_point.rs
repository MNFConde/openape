//! 工作点采集只旁路现有订阅；录制回放与在线输入互斥。
use super::*;
use openape_desktop_source::{
    operating_point::{Rejection, Stream},
    point_request::Request,
};
use std::{
    rc::{Rc, Weak},
    time::Instant,
};

#[derive(Default)]
pub(super) struct Source {
    generation: u64,
    pub(super) revision: u64,
    paused: bool,
    live: Weak<RefCell<Live>>,
    pub(super) replay_breaks: Option<Vec<u64>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SourceKey {
    port: u16,
    catalog: u64,
    generation: u64,
    replay: u64,
    page: usize,
    selection: u64,
}
pub(super) struct Live {
    pub(super) stream: Stream,
    arrivals: [Option<Instant>; 2],
    replay: bool,
    pub(super) source: SourceKey,
}
impl Live {
    pub(super) fn attach(
        mut stream: Stream,
        model: &mut WorkspaceModel,
    ) -> Result<Rc<RefCell<Self>>, Rejection> {
        let replay = model.playback.is_some();
        if let Some(tracks) = &model.playback {
            stream.replay(
                tracks,
                model
                    .point
                    .replay_breaks
                    .as_deref()
                    .ok_or(Rejection::Replay)?,
            )?;
        }
        let live = Rc::new(RefCell::new(Self {
            stream,
            arrivals: [None; 2],
            replay,
            source: model.point_source(),
        }));
        model.point.live = Rc::downgrade(&live);
        Ok(live)
    }
    fn interrupt(&mut self) {
        self.stream.gap();
        self.arrivals = [None; 2];
    }
    fn expire_at(&mut self, now: Instant) {
        if self
            .arrivals
            .iter()
            .flatten()
            .any(|&at| now.saturating_duration_since(at) > Duration::from_micros(Stream::TTL_US))
        {
            self.interrupt();
        }
    }
    pub(super) fn expire(&mut self) {
        self.expire_at(Instant::now());
    }
    fn observe_at(&mut self, index: usize, id: &str, p: openape_workbench::Point, now: Instant) {
        self.expire_at(now);
        let located = self.stream.position().is_some();
        if self.stream.observe(id, p) {
            self.arrivals[index] = Some(now);
        } else if located && self.stream.position().is_none() {
            // 冲突或倒序样本可能已清除工作点；不要让旧到达时刻延缓重绘。
            self.interrupt();
        }
    }
}
impl Source {
    pub(super) fn pause(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        if let Some(live) = self.live.upgrade() {
            let mut live = live.borrow_mut();
            if !live.replay {
                live.interrupt();
            }
        }
    }
    pub(super) fn break_stream(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.pause();
        self.live = Weak::new();
    }
}

impl WorkspaceModel {
    pub(super) fn observe_point(&mut self, id: &str, p: openape_workbench::Point) {
        if self.playback.is_some() || self.point.live.strong_count() == 0 {
            return;
        }
        let paused = self.point_paused();
        if self.point.paused != paused {
            self.point.pause();
            self.point.paused = paused;
        }
        if paused {
            return;
        }
        let Some(live) = self.point.live.upgrade() else {
            return;
        };
        let mut live = live.borrow_mut();
        let Some(index) = live.stream.axis_index(id) else {
            return;
        };
        if live.replay || live.source != self.point_source() {
            if !live.replay {
                live.interrupt();
            }
            return;
        }
        live.observe_at(index, id, p, Instant::now());
    }
    pub(super) fn point_source(&self) -> SourceKey {
        SourceKey {
            port: self.port,
            catalog: self.catalog_revision,
            generation: self.point.generation,
            replay: self.replay_generation,
            page: self.data.active_page(),
            selection: self.data.page_group_revision(),
        }
    }
    /// 刷新只检查最后样本是否过期，不靠墙钟累计驻留。
    pub(super) fn point_render_key(&self) -> (SourceKey, u64, bool, Option<Instant>) {
        let last = self.point.live.upgrade().and_then(|live| {
            let mut live = live.borrow_mut();
            live.expire();
            live.arrivals.into_iter().flatten().max()
        });
        (
            self.point_source(),
            self.point.revision,
            self.point_paused(),
            last,
        )
    }
    pub(super) fn point_paused(&self) -> bool {
        self.data.preview_paused()
            || (self.playback.is_none() && self.recording.as_ref().is_some_and(Recorder::paused))
    }
}

impl Workspace {
    pub(super) fn operating_point_fingerprint(&self, cx: &App) -> Option<String> {
        self.form.read(cx).point_fingerprint(cx).ok()
    }
    pub(super) fn operating_point_request(
        &self,
        request: &Request,
        cx: &mut Context<Self>,
    ) -> Result<String, Rejection> {
        self.form.update(cx, |form, cx| form.run_point(request, cx))
    }
}

pub(super) struct Manual {
    pub(super) request: Request,
    pub(super) frozen: String,
}
impl EventEmitter<Manual> for editor::Form {}

/// 主标定面板可在独立窗口中，命令仍归同一工作台处理。
pub(super) fn connect(form: &Entity<editor::Form>, cx: &mut Context<Workspace>) {
    cx.subscribe(form, |workspace, _, command: &Manual, cx| {
        let result = openape_desktop_source::operating_point::manual(
            &workspace.history_dir,
            command.request,
            || {
                if workspace.operating_point_fingerprint(cx).as_ref() != Some(&command.frozen) {
                    return Err(Rejection::Stale);
                }
                workspace.operating_point_request(&command.request, cx)
            },
        );
        if let Err(error) = result {
            workspace
                .form
                .update(cx, |form, cx| form.point_error(error, cx));
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{Duration, Instant, Live, SourceKey, Stream};
    use openape_workbench::{Point, Raw, operating_point::Grid};

    #[test]
    fn fast_x_must_not_keep_silent_y_alive() {
        let grid = Grid::new(&[2, 3], &[0., 1., 3.], Some(&[0., 2.])).unwrap();
        let mut live = Live {
            stream: Stream::new(grid, "x", Some("y")).unwrap(),
            arrivals: [None; 2],
            replay: false,
            source: SourceKey {
                port: 1,
                catalog: 0,
                generation: 0,
                replay: 0,
                page: 0,
                selection: 0,
            },
        };
        let start = Instant::now();
        let at = |n| start + Duration::from_micros(n);
        let sample = |time_us| Point {
            time_us,
            value: 0.,
            raw: Raw::Can(0),
        };
        live.observe_at(1, "y", sample(0), start);
        live.observe_at(0, "x", sample(0), start);
        live.observe_at(0, "x", sample(100), at(400_000));
        live.expire_at(at(Stream::TTL_US));
        assert!(live.stream.position().is_some());
        live.expire_at(at(Stream::TTL_US + 1));
        assert_eq!(live.stream.position(), None);
        live.observe_at(0, "x", sample(200), at(510_000));
        assert_eq!(live.stream.position(), None);
        live.observe_at(1, "y", sample(200), at(510_000));
        assert!(live.stream.position().is_some());
        assert_eq!(live.stream.dwell_us(), [100, 0, 0, 0, 0, 0]);
    }
}
