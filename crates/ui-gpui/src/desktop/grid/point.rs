//! 通过当前网格和现有批量历史应用差异。禁止向 Editor 发出写入或暂存命令。
use super::*;
use crate::desktop::{WorkspaceModel, operating_point::Live};
use openape_desktop_source::{
    operating_point::{self as op, Rejection, Stream},
    point_request::Request,
};
use openape_workbench::operating_point::{Grid as Axes, MAX_CELLS};
use std::sync::atomic::{AtomicU64, Ordering};

static SERIAL: AtomicU64 = AtomicU64::new(1);
fn next() -> u64 {
    SERIAL.fetch_add(1, Ordering::Relaxed)
}

struct Binding {
    request: Request,
    axes: Axes,
    labels: String,
    axis_versions: Vec<(u8, u64)>,
    live: Rc<RefCell<Live>>,
}

struct Pending {
    stamp: String,
    batch: Vec<Change>,
}

pub(super) struct State {
    revision: u64,
    binding: Option<Binding>,
    pending: Option<Pending>,
    visible: bool,
    max: u64,
}
impl Default for State {
    fn default() -> Self {
        Self {
            revision: next(),
            binding: None,
            pending: None,
            visible: false,
            max: 0,
        }
    }
}
impl Grid {
    pub(in crate::desktop) fn point_is_map(&self, sheet: u8) -> bool {
        self.target(sheet).is_ok_and(|s| s.shape.len() == 2)
    }
    fn target(&self, id: u8) -> Result<&Sheet, Rejection> {
        let sheet = self
            .data
            .sheets
            .get(usize::from(id))
            .ok_or(Rejection::Binding)?;
        if sheet.metadata.borrow().ascii()
            || !matches!(sheet.shape.len(), 1 | 2)
            || sheet.cell_count > MAX_CELLS
        {
            return Err(Rejection::Binding);
        }
        Ok(sheet)
    }
    pub(in crate::desktop) fn point_names(&self) -> Vec<String> {
        self.data
            .sheets
            .iter()
            .take(256)
            .map(|s| format!("{} {:?} {}", s.name, s.shape, s.metadata.borrow().unit()))
            .collect()
    }
    fn axis(&self, id: u8, cx: &App) -> Result<Vec<f64>, Rejection> {
        let sheet = self.target(id)?;
        if sheet.shape.len() != 1 || sheet.has_changes(cx) {
            return Err(Rejection::Binding);
        }
        Ok(sheet.original.borrow().clone())
    }
    fn axes(&self, request: Request, cx: &App) -> Result<Axes, Rejection> {
        let Request::Bind {
            sheet,
            x_axis,
            y_axis,
            ..
        } = request
        else {
            return Err(Rejection::Binding);
        };
        let target = self.target(sheet)?;
        let x = self.axis(x_axis, cx)?;
        let y = y_axis.map(|id| self.axis(id, cx)).transpose()?;
        Axes::new(&target.shape, &x, y.as_deref()).map_err(|_| Rejection::Binding)
    }
    fn bind(
        &self,
        request: Request,
        model: &mut WorkspaceModel,
        cx: &App,
    ) -> Result<Binding, Rejection> {
        let axes = self.axes(request, cx)?;
        let bound = op::bound_axes(&request, &model.data)?;
        let mut labels = Vec::with_capacity(2);
        let mut axis_versions = Vec::with_capacity(bound.len());
        for (id, axis) in &bound {
            let sheet = *axis;
            let axis = self.target(sheet)?;
            axis_versions.push((sheet, axis.edit_revision.get()));
            let unit = model
                .playback
                .as_ref()
                .and_then(|tracks| tracks.iter().find(|t| &t.id == id).map(|t| t.unit.as_str()))
                .or_else(|| model.snapshot.signals.get(id).map(|d| d.unit.as_str()))
                .unwrap_or_default();
            let meta = axis.metadata.borrow();
            if !unit.is_empty() && !meta.unit().is_empty() && meta.unit() != unit {
                return Err(Rejection::Unit);
            }
            labels.push(format!("{} ← {id} {unit}", axis.name));
        }
        let stream = Stream::new(
            axes.clone(),
            &bound[0].0,
            bound.get(1).map(|v| v.0.as_str()),
        )?;
        let live = Live::attach(stream, model)?;
        Ok(Binding {
            axes,
            request,
            axis_versions,
            labels: labels.join(" · "),
            live,
        })
    }
    pub(in crate::desktop) fn point_inputs(&self, cx: &App) -> Result<String, Rejection> {
        let mut count = 0usize;
        for s in &self.data.sheets {
            count = count.saturating_add(s.cell_count);
            if count > MAX_CELLS * 4 {
                return Err(Rejection::Range);
            }
        }
        let revisions = self
            .data
            .sheets
            .iter()
            .map(|s| s.edit_revision.get())
            .collect::<Vec<_>>();
        let text = self.render_text(cx).map_err(|_| Rejection::Range)?;
        Ok(op::fingerprint(&[
            &text,
            &self.assist_state(),
            &format!("{revisions:?}"),
        ]))
    }
    pub(in crate::desktop) fn point_revision(&self) -> u64 {
        self.point.borrow().revision
    }
    fn valid(&self, b: &Binding, model: &WorkspaceModel, cx: &App) -> bool {
        b.live.borrow().source == model.point_source()
            && b.axis_versions.iter().all(|&(id, version)| {
                self.target(id)
                    .is_ok_and(|s| s.edit_revision.get() == version && !s.has_changes(cx))
            })
    }
    pub(in crate::desktop) fn point_ready(
        &self,
        request: Request,
        model: &WorkspaceModel,
        cx: &App,
    ) -> bool {
        self.point
            .borrow()
            .binding
            .as_ref()
            .is_some_and(|b| b.request == request && self.valid(b, model, cx))
    }
    pub(in crate::desktop) fn point_pending(&self) -> bool {
        self.point.borrow().pending.is_some()
    }
    pub(in crate::desktop) fn point_undoable(&self, sheet: u8) -> bool {
        self.data.history.borrow().point_batch(sheet).is_some()
    }
    pub(in crate::desktop) fn bound_request(&self) -> Option<Request> {
        self.point.borrow().binding.as_ref().map(|b| b.request)
    }
    pub(in crate::desktop) fn point_command(
        &self,
        r: Request,
        stamp: String,
        model: &mut WorkspaceModel,
        cx: &App,
    ) -> Result<String, Rejection> {
        r.validate().map_err(|_| Rejection::Binding)?;
        let mut state = self.point.borrow_mut();
        let sheet = r.sheet();
        if matches!(r, Request::Bind { .. }) {
            let binding = self.bind(r, model, cx)?;
            state.binding = Some(binding);
            state.pending = None;
            state.revision = next();
        }
        let b = state
            .binding
            .as_ref()
            .filter(|b| b.request.sheet() == sheet && self.valid(b, model, cx))
            .ok_or(Rejection::Stale)?;
        // 真正执行时仍逐值检查轴快照，刷新路径只核代次与未提交输入。
        let (x, y) = b.axes.axes();
        for ((id, _), axis) in b.axis_versions.iter().zip(std::iter::once(x).chain(y)) {
            if self.target(*id)?.original.borrow().as_slice() != axis {
                return Err(Rejection::Stale);
            }
        }
        let target = self.target(sheet)?;
        match r {
            Request::Bind { .. } | Request::Query { .. } => {
                let mut live = b.live.borrow_mut();
                live.expire();
                Ok(live
                    .stream
                    .query(&b.request, model.playback.is_some(), model.point_paused()))
            }
            Request::Smooth { .. } | Request::Interpolate { .. } => {
                let axes = b.axes.clone();
                let (pending, json) = self.prepare(r, axes, target, stamp, cx)?;
                state.pending = Some(pending);
                state.revision = next();
                Ok(json)
            }
            Request::Apply { .. } => self.apply_point(&mut state, target, &stamp, cx),
            Request::Undo { .. } => self.undo_point(&mut state, target, sheet, cx),
        }
    }

    fn prepare(
        &self,
        r: Request,
        axes: Axes,
        s: &Sheet,
        stamp: String,
        cx: &App,
    ) -> Result<(Pending, String), Rejection> {
        let values = (0..s.cell_count)
            .map(|i| {
                parse_cell(&s.metadata.borrow(), &s.value(i, cx)).map_err(|_| Rejection::Range)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let preview = op::preview(
            axes,
            &values,
            s.metadata.borrow().bounds(),
            s.selection.borrow().selection.cells(),
            &r,
        )?;
        let batch = preview
            .changes()
            .iter()
            .map(|c| {
                let index = c.cell.row * s.width + c.cell.col;
                Change {
                    point_batch: true,
                    sheet: usize::from(r.sheet()),
                    index,
                    before: s.value(index, cx),
                    after: c.after.to_string(),
                }
            })
            .collect();
        Ok((
            Pending { stamp, batch },
            op::preview_json(r.sheet(), &preview),
        ))
    }
    fn apply_point(
        &self,
        state: &mut State,
        s: &Sheet,
        stamp: &str,
        cx: &App,
    ) -> Result<String, Rejection> {
        let pending = state.checked(stamp)?;
        let n = pending.batch.len();
        if n > 0 {
            write_batch(s, &pending.batch, false, cx)?;
            self.data.history.borrow_mut().record(pending.batch.clone());
        }
        state.pending = None;
        state.revision = next();
        Ok(format!(r#"{{"draft_only":true,"applied":{n}}}"#))
    }
    fn undo_point(
        &self,
        state: &mut State,
        s: &Sheet,
        id: u8,
        cx: &App,
    ) -> Result<String, Rejection> {
        let mut history = self.data.history.borrow_mut();
        let batch = history.point_batch(id).ok_or(Rejection::Stale)?;
        let n = batch.len();
        write_batch(s, batch, true, cx)?;
        if let Some(changes) = history.take(false) {
            history.complete(false, changes)
        }
        state.pending = None;
        state.revision = next();
        Ok(format!(r#"{{"draft_only":true,"undone":{n}}}"#))
    }
}

fn write_batch(s: &Sheet, batch: &[Change], undo: bool, cx: &App) -> Result<(), Rejection> {
    for c in batch {
        let expected = if undo { &c.after } else { &c.before };
        if c.index >= s.cell_count || s.value(c.index, cx) != *expected {
            return Err(Rejection::Stale);
        }
    }
    s.detach_visible(cx);
    for c in batch {
        s.set_override(
            c.index,
            if undo {
                c.before.clone()
            } else {
                c.after.clone()
            },
        )
    }
    Ok(())
}

impl Grid {
    pub(in crate::desktop) fn point_status(&self, m: &WorkspaceModel, cx: &App) -> Option<String> {
        let mut state = self.point.borrow_mut();
        state.visible = false;
        let binding = state.binding.as_ref()?;
        if !self.valid(binding, m, cx) {
            if state.pending.take().is_some() {
                state.revision = next();
            }
            return Some("来源、选量或物理轴已变，请重新绑定".into());
        }
        let sheet = usize::from(binding.request.sheet());
        let target = &self.data.sheets[sheet];
        let mut live = binding.live.borrow_mut();
        live.expire();
        let stream = &live.stream;
        let heat = stream.dwell_us();
        let max = stream.max_dwell_us();
        let pos = if m.point_paused() {
            None
        } else {
            stream.position()
        };
        let detail = pos.map_or_else(
            || "等待有效采样（暂停、过期或超出轴范围）".to_owned(),
            |p| {
                let at = heat[p.cell.row * target.width + p.cell.col];
                let y = p.y.map_or(String::new(), |v| format!("  Y {v:.4}"));
                format!(
                    "X {:.4}{y} · 行 {} 列 {} · 驻留 {at} μs · 采样 {} μs",
                    p.x,
                    p.cell.row + 1,
                    p.cell.col + 1,
                    p.time_us
                )
            },
        );
        drop(live);
        let source = if m.playback.is_some() {
            "回放"
        } else {
            "实时"
        };
        let name = format!("{} · {}", target.name, binding.labels);
        state.visible = !m.point_paused();
        state.max = max;
        Some(format!(
            "{source} · {name} · {detail} · 蓝色工作点 / 绿色驻留峰值 {max} μs"
        ))
    }
    pub(in crate::desktop) fn point_diff(&self) -> Option<String> {
        let state = self.point.borrow();
        let pending = state.pending.as_ref()?;
        let mut text = format!("草稿预览 · {} 格变化", pending.batch.len());
        for c in &pending.batch {
            let s = &self.data.sheets[c.sheet];
            text.push_str(&format!(
                "\n{} 行 {} 列 {}   {} → {}",
                s.name,
                c.index / s.width + 1,
                c.index % s.width + 1,
                c.before,
                c.after
            ));
        }
        Some(text)
    }
    pub(super) fn point_cell(&self, sheet: usize) -> Option<Cell> {
        let state = self.point.borrow();
        let b = state.binding.as_ref()?;
        if !state.visible || sheet != usize::from(b.request.sheet()) {
            return None;
        }
        b.live.borrow().stream.position().map(|p| p.cell)
    }
    pub(super) fn heat_input<I: Styled>(
        &self,
        sheet: usize,
        index: usize,
        coord: Cell,
        mut input: I,
        [selected, invalid, modified]: [bool; 3],
    ) -> I {
        if selected {
            let background = if invalid {
                self.invalid_background
            } else if modified {
                self.modified_background
            } else {
                self.selection_background
            };
            input = input.bg(background).border_color(self.selection_border);
        } else if invalid {
            input = input
                .bg(self.invalid_background)
                .border_color(self.invalid_border);
        } else if modified {
            input = input
                .bg(self.modified_background)
                .border_color(self.modified_border);
        }
        let protected = selected || invalid || modified;
        let state = self.point.borrow();
        let Some(b) = state
            .binding
            .as_ref()
            .filter(|b| state.visible && sheet == usize::from(b.request.sheet()))
        else {
            return input;
        };
        if self.point_cell(sheet) == Some(coord) {
            return input.border_2().border_color(rgb(0x268bff));
        }
        let dwell = b.live.borrow().stream.dwell_us()[index];
        if dwell == 0 || protected {
            return input;
        }
        let color: Hsla = rgb(0x0bb787).into();
        input.bg(color.alpha(0.12 + 0.58 * (dwell as f32 / state.max.max(1) as f32).sqrt()))
    }
}

impl Grid {
    /// 缩略图涵盖未滚入 12×8 网格的格点，使用与本地命令完全相同的峰值投影。
    pub(in crate::desktop) fn point_overview(&self) -> Option<AnyElement> {
        let state = self.point.borrow();
        if !state.visible {
            return None;
        }
        let map = state.binding.as_ref()?.live.borrow().stream.heatmap();
        let maximum = state.max.max(1) as f32;
        let height = (map.height as f32 * 12.).clamp(20., 104.);
        let accent: Hsla = rgb(0x0bb787).into();
        let active: Hsla = rgb(0x268bff).into();
        Some(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let dx = bounds.size.width * (1. / map.width as f32);
                    let dy = bounds.size.height * (1. / map.height as f32);
                    for (index, us) in map.peaks.iter().copied().enumerate() {
                        let col = index % map.width;
                        let row = index / map.width;
                        let rect = Bounds::new(
                            point(
                                bounds.left() + dx * col as f32,
                                bounds.top() + dy * row as f32,
                            ),
                            size((dx - px(1.)).max(px(1.)), (dy - px(1.)).max(px(1.))),
                        );
                        let opacity = if us == 0 {
                            0.07
                        } else {
                            0.22 + 0.78 * (us as f32 / maximum).sqrt()
                        };
                        window.paint_quad(fill(rect, accent.alpha(opacity)));
                        if map.active == Some(index) {
                            window.paint_quad(quad(
                                rect,
                                px(0.),
                                active.alpha(0.2),
                                Edges::all(px(2.)),
                                active,
                                BorderStyle::Solid,
                            ));
                        }
                    }
                },
            )
            .w_full()
            .h(px(height))
            .into_any_element(),
        )
    }
}

impl State {
    fn checked(&self, stamp: &str) -> Result<&Pending, Rejection> {
        self.pending
            .as_ref()
            .filter(|p| p.stamp == stamp)
            .ok_or(Rejection::Stale)
    }
}
impl GridHistory {
    fn point_batch(&self, id: u8) -> Option<&[Change]> {
        let batch = self.undo.last()?;
        (!batch.is_empty()
            && batch
                .iter()
                .all(|c| c.point_batch && c.sheet == usize::from(id)))
        .then_some(batch.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::{Change, GridHistory, Pending, Rejection, State};
    #[test]
    fn operating_point_history_refuses_other_sheets_and_identical_manual_replacement() {
        let mut history = GridHistory::default();
        let mut change = Change {
            sheet: 0,
            index: 1,
            before: "2".into(),
            after: "3".into(),
            point_batch: true,
        };
        history.record(vec![change.clone()]);
        assert!(history.point_batch(1).is_none());
        assert_eq!(history.point_batch(0), Some(std::slice::from_ref(&change)));
        change.point_batch = false;
        history.record(vec![change.clone()]);
        assert!(history.point_batch(0).is_none());
        assert_eq!(history.take(false), Some(vec![change]));
        assert!(history.point_batch(0).is_some());
        history.discard_sheet(0);
        assert!(history.point_batch(0).is_none());
    }

    #[test]
    fn operating_point_approval_requires_frozen_preview_and_fresh_grid() {
        let state = State {
            pending: Some(Pending {
                stamp: "first".into(),
                batch: Vec::new(),
            }),
            ..Default::default()
        };
        assert!(state.checked("first").is_ok());
        assert!(matches!(state.checked("different"), Err(Rejection::Stale)));
        let reread = State::default();
        assert_ne!(reread.revision, state.revision);
        assert!(matches!(reread.checked("first"), Err(Rejection::Stale)));
    }
}
