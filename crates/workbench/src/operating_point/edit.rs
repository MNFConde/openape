use super::{Error, Grid, fraction};
use crate::selection::{Cell, CellRect};
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone, Copy, Debug)]
/// 选区计算方式。
pub enum Edit {
    /// 单行或单列线性，否则按四角双线性。
    Interpolate,
    /// 仅使用选区内原始 3×3 邻域，含中心。
    Smooth,
}

#[derive(Debug, PartialEq)]
/// 单个格点的物理值差异。
pub struct Change {
    /// 格点位置。
    pub cell: Cell,
    /// 原始值。
    pub before: f64,
    /// 计算值。
    pub after: f64,
}

#[derive(Debug)]
/// 绑定单个草稿版本的只读预览。
pub struct Preview {
    version: Arc<()>,
    changes: Vec<Change>,
}
impl Preview {
    /// 按行优先返回实际变化。
    pub fn changes(&self) -> &[Change] {
        &self.changes
    }
}

/// 仅修改本地草稿。外部换值或换轴时重建，旧预览自动失效。
pub struct Draft {
    grid: Grid,
    values: Vec<f64>,
    bounds: (Option<f64>, Option<f64>),
    version: Arc<()>,
    history: VecDeque<Vec<Change>>,
}

impl Draft {
    /// 从标定值和可选上下界建立草稿。
    pub fn new(
        grid: Grid,
        values: &[f64],
        bounds: (Option<f64>, Option<f64>),
    ) -> Result<Self, Error> {
        if grid.size() != values.len() {
            return Err(Error::Shape);
        }
        let (min, max) = bounds;
        if min.is_some_and(|v| !v.is_finite())
            || max.is_some_and(|v| !v.is_finite())
            || values.iter().any(|&v| !allowed(bounds, v))
        {
            return Err(Error::Range);
        }
        Ok(Self {
            grid,
            values: values.into(),
            bounds,
            version: Arc::new(()),
            history: VecDeque::new(),
        })
    }
    /// 当前行优先物理值。
    pub fn values(&self) -> &[f64] {
        &self.values
    }
    /// 从同一版本计算选区，保留原草稿。
    pub fn preview(&self, rect: CellRect, edit: Edit) -> Result<Preview, Error> {
        let first = rect.cells().next().ok_or(Error::Shape)?;
        let mut last = first;
        for cell in rect.cells() {
            if !self.grid.contains(cell) {
                return Err(Error::Range);
            }
            last = cell;
        }
        let mut changes = Vec::new();
        for cell in rect.cells() {
            let before = self.value(cell);
            let after = match edit {
                Edit::Interpolate => self.interpolate(first, last, cell),
                Edit::Smooth => self.smooth(first, last, cell),
            };
            if !allowed(self.bounds, after) {
                return Err(Error::Range);
            }
            if before != after {
                changes.push(Change {
                    cell,
                    before,
                    after,
                })
            }
        }
        Ok(Preview {
            version: self.version.clone(),
            changes,
        })
    }
    /// 原子应用当前版本预览。
    pub fn apply(&mut self, preview: Preview) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.version, &preview.version) {
            return Err(Error::StalePreview);
        }
        if preview.changes.is_empty() {
            return Ok(());
        }
        for change in &preview.changes {
            self.values[self.grid.index(change.cell)] = change.after
        }
        self.version = Arc::new(());
        if self.history.len() == 32 {
            self.history.pop_front();
        }
        self.history.push_back(preview.changes);
        Ok(())
    }
    /// 撤销最近一次有效应用，最多保留32次。
    pub fn undo(&mut self) -> bool {
        let Some(changes) = self.history.pop_back() else {
            return false;
        };
        for change in changes {
            self.values[self.grid.index(change.cell)] = change.before
        }
        self.version = Arc::new(());
        true
    }
    fn value(&self, c: Cell) -> f64 {
        self.values[self.grid.index(c)]
    }
    fn interpolate(&self, a: Cell, b: Cell, c: Cell) -> f64 {
        let x = &self.grid.x;
        let t = fraction(x[a.col], x[b.col], x[c.col]);
        let at = |row| {
            lerp(
                self.value(Cell::new(row, a.col)),
                self.value(Cell::new(row, b.col)),
                t,
            )
        };
        let Some(y) = &self.grid.y else {
            return at(a.row);
        };
        lerp(at(a.row), at(b.row), fraction(y[a.row], y[b.row], y[c.row]))
    }
    fn smooth(&self, a: Cell, b: Cell, c: Cell) -> f64 {
        let start = Cell::new(
            a.row.max(c.row.saturating_sub(1)),
            a.col.max(c.col.saturating_sub(1)),
        );
        let end = Cell::new(b.row.min(c.row + 1), b.col.min(c.col + 1));
        let rect = CellRect::between(start, end);
        let mut scale = 0_f64;
        let mut min = f64::MAX;
        let mut max = f64::MIN;
        for cell in rect.cells() {
            let v = self.value(cell);
            min = min.min(v);
            max = max.max(v);
            scale = scale.max(v.abs());
        }
        if min == max {
            return min;
        }
        let mut sum = 0_f64;
        let mut correction = 0.;
        let mut count = 0.;
        for cell in rect.cells() {
            let term = self.value(cell) / scale;
            let next = sum + term;
            correction += if sum.abs() >= term.abs() {
                (sum - next) + term
            } else {
                (term - next) + sum
            };
            sum = next;
            count += 1.;
        }
        (((sum + correction) / count) * scale).clamp(min, max)
    }
}
fn allowed((min, max): (Option<f64>, Option<f64>), v: f64) -> bool {
    v.is_finite() && min.is_none_or(|lo| v >= lo) && max.is_none_or(|hi| v <= hi)
}
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    if t == 0. || a == b {
        return a;
    }
    if t == 1. {
        return b;
    }
    if (b - a).is_finite() {
        (b - a).mul_add(t, a).clamp(a.min(b), a.max(b))
    } else {
        a * (1. - t) + b * t
    }
}

#[cfg(test)]
mod precision {
    use super::*;
    #[test]
    fn smoothing_preserves_small_residual_and_can_be_undone() {
        let grid = Grid::new(&[3], &[0., 1., 2.], None).unwrap();
        let original = [1e16, 1., -1e16];
        let mut draft = Draft::new(grid, &original, (None, None)).unwrap();
        let area = CellRect::between(Cell::new(0, 0), Cell::new(0, 2));
        draft
            .apply(draft.preview(area, Edit::Smooth).unwrap())
            .unwrap();
        assert!((draft.values()[1] - 1. / 3.).abs() < 1e-15);
        assert!(draft.undo());
        assert_eq!(draft.values(), original);
    }
}
