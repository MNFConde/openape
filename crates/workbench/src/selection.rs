//! 可复用的单元格矩形选择，Curve 使用一行，Map 使用多行。

use std::collections::BTreeSet;

/// 从 0 开始的行列坐标。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cell {
    /// 数据行。
    pub row: usize,
    /// 数据列。
    pub col: usize,
}

impl Cell {
    /// 构造单元格。
    pub const fn new(row: usize, col: usize) -> Self {
        Self { row, col }
    }
}

/// 归一化的闭区间矩形，反向拖动得到同一区域。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellRect(Cell, Cell);

impl CellRect {
    /// 由任意两个角构造矩形。
    pub fn between(a: Cell, b: Cell) -> Self {
        Self(
            Cell::new(a.row.min(b.row), a.col.min(b.col)),
            Cell::new(a.row.max(b.row), a.col.max(b.col)),
        )
    }

    /// 按行优先遍历矩形内单元格。
    pub fn cells(&self) -> impl Iterator<Item = Cell> + '_ {
        let (first, last) = (self.0, self.1);
        (first.row..=last.row)
            .flat_map(move |row| (first.col..=last.col).map(move |col| Cell::new(row, col)))
    }
}

#[derive(Clone, Debug)]
struct Drag {
    anchor: Cell,
    ctrl: bool,
    shift: bool,
    base: Option<BTreeSet<Cell>>,
}

/// 单元格选择状态机；集合按行列有序且自然去重。
#[derive(Clone, Debug, Default)]
pub struct Selection {
    rows: usize,
    cols: usize,
    cells: BTreeSet<Cell>,
    anchor: Option<Cell>,
    drag: Option<Drag>,
}

impl Selection {
    /// 按行列上限构造空选择；Curve 传 `rows = 1`。
    pub fn new(rows: usize, cols: usize) -> Self {
        Self {
            rows,
            cols,
            ..Self::default()
        }
    }

    /// 按下单元格开始拖动；越界时不改变状态。`ctrl` 追加/切换，`shift` 扩展。
    pub fn begin(&mut self, cell: Cell, ctrl: bool, shift: bool) -> bool {
        if cell.row >= self.rows || cell.col >= self.cols {
            return false;
        }
        let anchor = self.anchor.filter(|_| shift).unwrap_or(cell);
        let base = ctrl.then(|| self.cells.clone());
        self.anchor = Some(anchor);
        self.drag = Some(Drag {
            anchor,
            ctrl,
            shift,
            base,
        });
        self.paint(cell);
        true
    }

    /// 拖动到目标单元格；无活动拖动或越界时拒绝。
    pub fn drag_to(&mut self, cell: Cell) -> bool {
        if cell.row >= self.rows || cell.col >= self.cols || self.drag.is_none() {
            return false;
        }
        self.paint(cell);
        true
    }

    /// 结束当前拖动并保留选择。
    pub fn finish(&mut self) {
        self.drag = None;
    }

    /// 按行优先返回选中单元格，重复项只出现一次。
    pub fn cells(&self) -> impl Iterator<Item = Cell> + '_ {
        self.cells.iter().copied()
    }

    /// 升序返回选中的行，同行去重。
    pub fn rows(&self) -> impl Iterator<Item = usize> + '_ {
        let mut last = None;
        self.cells.iter().map(|c| c.row).filter(move |&row| {
            let unseen = last != Some(row);
            last = Some(row);
            unseen
        })
    }

    /// 判断单元格是否已选中。
    pub fn is_selected(&self, cell: Cell) -> bool {
        self.cells.contains(&cell)
    }

    fn paint(&mut self, focus: Cell) {
        let Some(drag) = self.drag.as_ref() else {
            return;
        };
        let (anchor, ctrl, shift, base) = (drag.anchor, drag.ctrl, drag.shift, drag.base.clone());
        let mut next = base.unwrap_or_default();
        let rect = CellRect::between(anchor, focus);
        if !ctrl || shift {
            next.extend(rect.cells());
        } else {
            for cell in rect.cells() {
                if !next.remove(&cell) {
                    next.insert(cell);
                }
            }
        }
        self.cells = next;
    }
}

#[cfg(test)]
mod tests {
    mod numeric_boundaries;

    use super::*;

    fn drag(s: &mut Selection, a: (usize, usize), b: (usize, usize), c: bool, sh: bool) {
        assert!(s.begin(Cell::new(a.0, a.1), c, sh));
        assert!(s.drag_to(Cell::new(b.0, b.1)));
        s.finish();
    }

    #[test]
    fn opposite_diagonals_match() {
        let mut s = Selection::new(4, 5);
        for (a, b) in [((3, 1), (1, 4)), ((1, 4), (3, 1))] {
            drag(&mut s, a, b, false, false);
            assert!(
                s.cells()
                    .eq(CellRect::between(Cell::new(1, 1), Cell::new(3, 4)).cells())
            );
        }
    }

    #[test]
    fn curve_single_row_reverse_drag_and_bounds() {
        let mut s = Selection::new(1, 5);
        assert!(!s.begin(Cell::new(1, 0), false, false));
        assert!(!s.begin(Cell::new(0, 5), false, false));
        assert!(s.begin(Cell::new(0, 3), false, false));
        assert!(s.drag_to(Cell::new(0, 1)));
        assert!(!s.drag_to(Cell::new(1, 1)));
        let cells: Vec<_> = s.cells().map(|c| (c.row, c.col)).collect();
        assert_eq!(cells, [(0, 1), (0, 2), (0, 3)]);
        assert_eq!(s.rows().collect::<Vec<_>>(), [0]);
        s.finish();
        assert!(!s.drag_to(Cell::new(0, 4)));
    }

    #[test]
    fn map_reverse_drag_ctrl_toggle_and_append() {
        let mut s = Selection::new(3, 4);
        drag(&mut s, (2, 2), (1, 1), false, false);
        assert_eq!(s.cells().count(), 4);
        drag(&mut s, (1, 1), (2, 2), true, false);
        assert_eq!(s.cells().count(), 0);
        drag(&mut s, (0, 0), (0, 0), true, false);
        drag(&mut s, (2, 3), (2, 3), true, false);
        let cells: Vec<_> = s.cells().map(|c| (c.row, c.col)).collect();
        assert_eq!(cells, [(0, 0), (2, 3)]);
        assert_eq!(s.rows().collect::<Vec<_>>(), [0, 2]);
    }

    #[test]
    fn shift_extends_and_overlap_is_row_deduplicated() {
        let mut s = Selection::new(4, 4);
        drag(&mut s, (1, 1), (1, 1), false, false);
        drag(&mut s, (3, 3), (3, 3), false, true);
        assert_eq!(s.cells().count(), 9);
        drag(&mut s, (0, 0), (0, 0), true, true);
        assert_eq!(s.cells().count(), 12);
        assert_eq!(s.rows().collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert!(s.is_selected(Cell::new(1, 1)));
    }

    #[test]
    fn cell_rect_normalizes_corners() {
        let rect = CellRect::between(Cell::new(2, 3), Cell::new(1, 1));
        assert_eq!(rect.cells().count(), 6);
        assert!(rect.cells().any(|cell| cell == Cell::new(2, 1)));
    }
}
