//! 在有界行列窗口内逐格编辑，选区、原值基线与暂存修改始终使用整表坐标。
use gpui::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        v_flex,
    },
    *,
};
use openape_desktop_source::editor::Editor;
use openape_workbench::selection::{Cell, CellRect, Selection};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

const ROWS: usize = 12;
const COLS: usize = 8;
const PREVIEW_LIMIT: usize = 160;

pub(super) struct Grid {
    data: Rc<GridData>,
    fill: Entity<InputState>,
    selection_background: Hsla,
    selection_border: Hsla,
    modified_background: Hsla,
    modified_border: Hsla,
    invalid_background: Hsla,
    invalid_border: Hsla,
    muted_text: Hsla,
}

struct Change {
    sheet: usize,
    index: usize,
    before: String,
    after: String,
}

struct GridData {
    undo: RefCell<Vec<Vec<Change>>>,
    redo: RefCell<Vec<Vec<Change>>>,
    sheets: Vec<Sheet>,
    notice: RefCell<String>,
    active_sheet: RefCell<Option<usize>>,
    active_cell: RefCell<Option<Cell>>,
}

struct Sheet {
    name: String,
    rows: usize,
    width: usize,
    original: RefCell<Vec<String>>,
    cells: Vec<RefCell<String>>,
    origin: std::cell::Cell<Cell>,
    visible: RefCell<BTreeMap<usize, Entity<InputState>>>,
    selection: Rc<RefCell<SelectionState>>,
}

struct SelectionState {
    rows: usize,
    cols: usize,
    selection: Selection,
    dragging: bool,
    focus: Option<Cell>,
}

struct TableError {
    message: String,
    offset: Option<(usize, usize)>,
}

impl TableError {
    fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            offset: None,
        }
    }

    fn at(message: impl Into<String>, row: usize, col: usize) -> Self {
        Self {
            message: message.into(),
            offset: Some((row, col)),
        }
    }
}

impl SelectionState {
    fn new(rows: usize, cols: usize) -> Self {
        Self {
            rows,
            cols,
            selection: Selection::new(rows, cols),
            dragging: false,
            focus: None,
        }
    }

    fn begin(&mut self, cell: Cell, ctrl: bool, shift: bool) -> bool {
        if !self.selection.begin(cell, ctrl, shift) {
            return false;
        }
        self.dragging = true;
        self.focus = Some(cell);
        true
    }

    fn drag_to(&mut self, cell: Cell) -> bool {
        if !self.dragging || self.focus == Some(cell) {
            return false;
        }
        if !self.selection.drag_to(cell) {
            return false;
        }
        self.focus = Some(cell);
        true
    }

    fn finish(&mut self) -> bool {
        let dragging = self.dragging;
        self.dragging = false;
        self.focus = None;
        self.selection.finish();
        dragging
    }

    fn select_only(&mut self, cell: Cell) {
        if cell.row >= self.rows || cell.col >= self.cols {
            return;
        }
        self.selection = Selection::new(self.rows, self.cols);
        self.selection.begin(cell, false, false);
        self.selection.finish();
        self.dragging = false;
        self.focus = Some(cell);
    }

    fn is_selected(&self, cell: Cell) -> bool {
        self.selection.is_selected(cell)
    }

    fn has_selection(&self) -> bool {
        self.selection.cells().next().is_some()
    }
}

impl Sheet {
    fn original_value(&self, index: usize) -> String {
        self.original.borrow()[index].clone()
    }

    fn value(&self, index: usize, cx: &App) -> String {
        self.visible.borrow().get(&index).map_or_else(
            || self.cells[index].borrow().clone(),
            |input| input.read(cx).value().to_string(),
        )
    }

    fn set(&self, index: usize, value: String, window: &mut Window, cx: &mut App) {
        if let Some(input) = self.visible.borrow().get(&index) {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        } else {
            self.cells[index].replace(value);
        }
    }

    fn flush_visible(&self, cx: &App) {
        let visible = self.visible.borrow();
        for (index, input) in visible.iter() {
            self.cells[*index].replace(input.read(cx).value().to_string());
        }
    }

    fn detach_visible(&self, cx: &App) {
        let visible = std::mem::take(&mut *self.visible.borrow_mut());
        for (index, input) in visible {
            self.cells[index].replace(input.read(cx).value().to_string());
        }
    }

    fn scroll(&self, next: Cell, cx: &App) {
        self.detach_visible(cx);
        self.origin.set(next);
        self.selection.borrow_mut().finish();
    }

    fn reveal(&self, cell: Cell, cx: &App) {
        if cell.row >= self.rows || cell.col >= self.width {
            return;
        }
        self.detach_visible(cx);
        self.origin
            .set(Cell::new(cell.row / ROWS * ROWS, cell.col / COLS * COLS));
        self.selection.borrow_mut().select_only(cell);
    }

    fn reset_baseline(&self, cx: &App) {
        self.flush_visible(cx);
        let mut original = self.original.borrow_mut();
        for (index, cell) in self.cells.iter().enumerate() {
            original[index] = cell.borrow().clone();
        }
    }

    fn is_modified(&self, index: usize, cx: &App) -> bool {
        let value = self.value(index, cx);
        let original = self.original.borrow();
        !same_value(&value, &original[index])
    }

    fn control(&self, index: usize, window: &mut Window, cx: &mut App) -> Entity<InputState> {
        self.visible
            .borrow_mut()
            .entry(index)
            .or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx).default_value(self.cells[index].borrow().clone())
                })
            })
            .clone()
    }

    fn has_selection(&self) -> bool {
        self.selection.borrow().has_selection()
    }
}

fn is_finite_text(value: &str) -> bool {
    value
        .trim()
        .parse::<f64>()
        .is_ok_and(|number| number.is_finite())
}

fn same_value(left: &str, right: &str) -> bool {
    match (left.trim().parse::<f64>(), right.trim().parse::<f64>()) {
        (Ok(left), Ok(right)) if left.is_finite() && right.is_finite() => left == right,
        _ => left.trim() == right.trim(),
    }
}

impl GridData {
    fn set_notice(&self, message: impl Into<String>) {
        *self.notice.borrow_mut() = message.into();
    }

    fn active(&self) -> Option<(usize, Cell)> {
        let sheet = (*self.active_sheet.borrow())?;
        let cell = (*self.active_cell.borrow())?;
        Some((sheet, cell))
    }

    fn selected_count(&self) -> usize {
        self.sheets
            .iter()
            .map(|sheet| sheet.selection.borrow().selection.cells().count())
            .sum()
    }

    fn locate(&self, sheet_index: usize, index: usize, cx: &App) {
        let Some(sheet) = self.sheets.get(sheet_index) else {
            return;
        };
        if index >= sheet.cells.len() {
            return;
        }
        let cell = Cell::new(index / sheet.width, index % sheet.width);
        sheet.reveal(cell, cx);
        *self.active_sheet.borrow_mut() = Some(sheet_index);
        *self.active_cell.borrow_mut() = Some(cell);
    }

    fn active_detail(&self, cx: &App) -> String {
        let selected = self.selected_count();
        let Some((sheet_index, cell)) = self.active() else {
            return if selected == 0 {
                "未选择单元格；单击或拖动框选，Ctrl 切换，Shift 扩展。".into()
            } else {
                format!("已框选 {selected} 格；单击或拖动可重新框选。")
            };
        };
        let Some(sheet) = self.sheets.get(sheet_index) else {
            return format!("已框选 {selected} 格");
        };
        if cell.row >= sheet.rows || cell.col >= sheet.width {
            return format!("已框选 {selected} 格");
        }
        let index = cell.row * sheet.width + cell.col;
        let original = sheet.original_value(index);
        let staged = sheet.value(index, cx);
        let status = if !is_finite_text(&staged) {
            "非法值"
        } else if !same_value(&staged, &original) {
            "暂存修改"
        } else {
            "原始值"
        };
        format!(
            "当前 {} 行 {} 列 {} ｜ 原始 {} ｜ 暂存 {} ｜ {} ｜ 已选 {} 格",
            sheet.name,
            cell.row + 1,
            cell.col + 1,
            original.trim(),
            staged.trim(),
            status,
            selected
        )
    }

    fn paste_sheet(&self) -> Result<usize, String> {
        let active = *self.active_sheet.borrow();
        if let Some(index) = active
            && self.sheets.get(index).is_some_and(Sheet::has_selection)
        {
            return Ok(index);
        }
        let mut selected = self
            .sheets
            .iter()
            .enumerate()
            .filter(|(_, sheet)| sheet.has_selection());
        let Some((index, _)) = selected.next() else {
            return Err("请先选择要粘贴的单元格".into());
        };
        if selected.next().is_some() {
            return Err("请在单个 Curve/Map 中选择粘贴区域".into());
        }
        Ok(index)
    }

    fn apply(
        &self,
        edits: impl Iterator<Item = (usize, usize, String)>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let changes: Vec<_> = edits
            .filter_map(|(sheet, index, after)| {
                let before = self.sheets[sheet].value(index, cx);
                (before != after).then_some(Change {
                    sheet,
                    index,
                    before,
                    after,
                })
            })
            .collect();
        if changes.is_empty() {
            return;
        }
        for edit in &changes {
            self.sheets[edit.sheet].set(edit.index, edit.after.clone(), window, cx);
        }
        self.redo.borrow_mut().clear();
        let mut undo = self.undo.borrow_mut();
        if undo.len() >= 32 {
            undo.remove(0);
        }
        undo.push(changes);
    }

    fn replay(&self, redo: bool, window: &mut Window, cx: &mut App) {
        let (source, target) = if redo {
            (&self.redo, &self.undo)
        } else {
            (&self.undo, &self.redo)
        };
        let Some(changes) = source.borrow_mut().pop() else {
            self.set_notice("没有可用的批量操作");
            return;
        };
        if changes.iter().any(|edit| {
            let expected = if redo { &edit.before } else { &edit.after };
            self.sheets[edit.sheet].value(edit.index, cx) != *expected
        }) {
            source.borrow_mut().push(changes);
            self.set_notice("选区中已有手工改动，未覆盖");
            return;
        }
        for edit in &changes {
            let value = if redo { &edit.after } else { &edit.before };
            self.sheets[edit.sheet].set(edit.index, value.clone(), window, cx);
        }
        self.set_notice(format!("已更新 {} 格", changes.len()));
        target.borrow_mut().push(changes);
    }

    fn copy_table(&self, cx: &mut App) -> Result<String, String> {
        let sheet = &self.sheets[self.paste_sheet()?];
        let cells: Vec<_> = sheet.selection.borrow().selection.cells().collect();
        let (Some(&a), Some(&b)) = (cells.first(), cells.last()) else {
            return Err("请先框选区域".into());
        };
        if !CellRect::between(a, b).cells().eq(cells.iter().copied()) {
            return Err("请框选连续矩形".into());
        }
        let mut rows = Vec::new();
        for row in a.row..=b.row {
            let line = (a.col..=b.col)
                .map(|col| sheet.value(row * sheet.width + col, cx))
                .collect::<Vec<_>>();
            rows.push(line.join("\t"));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(rows.join("\n")));
        Ok(format!("已复制 {} 格", cells.len()))
    }

    fn fill_selected(
        &self,
        fill: &Entity<InputState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<usize, String> {
        let value = fill.read(cx).value().trim().to_owned();
        if value.is_empty() || !value.parse::<f64>().is_ok_and(|number| number.is_finite()) {
            return Err("批量填值请输入一个有限数值".into());
        }
        let mut targets = Vec::new();
        for (sheet_index, sheet) in self.sheets.iter().enumerate() {
            let selection = sheet.selection.borrow();
            for cell in selection.selection.cells() {
                let index = cell
                    .row
                    .checked_mul(sheet.width)
                    .and_then(|base| base.checked_add(cell.col))
                    .filter(|&index| index < sheet.cells.len())
                    .ok_or_else(|| {
                        format!(
                            "{} 行 {} 列 {} 越界",
                            sheet.name,
                            cell.row + 1,
                            cell.col + 1
                        )
                    })?;
                targets.push((sheet_index, index));
            }
        }
        if targets.is_empty() {
            return Err("请先选择要填充的单元格".into());
        }
        let count = targets.len();
        self.apply(
            targets
                .into_iter()
                .map(|(sheet, index)| (sheet, index, value.clone())),
            window,
            cx,
        );
        Ok(count)
    }

    fn paste_table(
        &self,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<(usize, usize, usize), String> {
        let sheet_index = self.paste_sheet()?;
        let sheet = &self.sheets[sheet_index];
        let selected = {
            sheet
                .selection
                .borrow()
                .selection
                .cells()
                .collect::<Vec<_>>()
        };
        let (Some(&first), Some(&last)) = (selected.first(), selected.last()) else {
            return Err("请先选择粘贴目标单元格".into());
        };
        let rect = CellRect::between(first, last);
        if !rect.cells().eq(selected.iter().copied()) {
            return Err("表格粘贴需要连续的矩形选区".into());
        }
        let selected_rows = last.row - first.row + 1;
        let selected_cols = last.col - first.col + 1;
        let table = match parse_table(text) {
            Ok(table) => table,
            Err(error) => {
                if let Some((row_offset, col_offset)) = error.offset {
                    let row = first
                        .row
                        .saturating_add(row_offset)
                        .min(sheet.rows.saturating_sub(1));
                    let col = first
                        .col
                        .saturating_add(col_offset)
                        .min(sheet.width.saturating_sub(1));
                    self.locate(sheet_index, row * sheet.width + col, cx);
                    return Err(format!(
                        "{}（目标行 {} 列 {}）",
                        error.message,
                        row + 1,
                        col + 1
                    ));
                }
                self.locate(sheet_index, first.row * sheet.width + first.col, cx);
                return Err(error.message);
            }
        };
        let table_rows = table.len();
        let Some(first_row) = table.first() else {
            self.locate(sheet_index, first.row * sheet.width + first.col, cx);
            return Err("粘贴内容为空".into());
        };
        let table_cols = first_row.len();
        if selected.len() > 1 && (table_rows != selected_rows || table_cols != selected_cols) {
            self.locate(sheet_index, first.row * sheet.width + first.col, cx);
            return Err(format!(
                "粘贴表格为 {table_rows} 行 × {table_cols} 列，与选区 {selected_rows} 行 × {selected_cols} 列不一致（目标行 {} 列 {}）",
                first.row + 1,
                first.col + 1
            ));
        }
        let Some(end_row) = first.row.checked_add(table_rows) else {
            return Err("粘贴行范围溢出".into());
        };
        let Some(end_col) = first.col.checked_add(table_cols) else {
            return Err("粘贴列范围溢出".into());
        };
        if end_row > sheet.rows || end_col > sheet.width {
            let row = first
                .row
                .saturating_add(table_rows.saturating_sub(1))
                .min(sheet.rows.saturating_sub(1));
            let col = first
                .col
                .saturating_add(table_cols.saturating_sub(1))
                .min(sheet.width.saturating_sub(1));
            self.locate(sheet_index, row * sheet.width + col, cx);
            return Err(format!(
                "粘贴区域超出 {} 的 {} 行 × {} 列范围（目标行 {} 列 {}）",
                sheet.name,
                sheet.rows,
                sheet.width,
                row + 1,
                col + 1
            ));
        }
        let mut updates = Vec::with_capacity(table_rows * table_cols);
        for (row_offset, row) in table.iter().enumerate() {
            for (col_offset, value) in row.iter().enumerate() {
                let row = first.row + row_offset;
                let col = first.col + col_offset;
                let index = row
                    .checked_mul(sheet.width)
                    .and_then(|base| base.checked_add(col))
                    .filter(|&index| index < sheet.cells.len())
                    .ok_or_else(|| format!("粘贴坐标 行 {} 列 {} 越界", row + 1, col + 1))?;
                updates.push((index, value.clone()));
            }
        }
        let count = updates.len();
        self.apply(
            updates.into_iter().map(|(i, v)| (sheet_index, i, v)),
            window,
            cx,
        );
        *self.active_sheet.borrow_mut() = Some(sheet_index);
        *self.active_cell.borrow_mut() = Some(first);
        Ok((table_rows, table_cols, count))
    }
}

fn parse_table(text: &str) -> Result<Vec<Vec<String>>, TableError> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let body = normalized.strip_suffix('\n').unwrap_or(&normalized);
    if body.is_empty() {
        return Err(TableError::plain("粘贴内容为空"));
    }
    let mut table = Vec::new();
    let mut expected_cols: Option<usize> = None;
    for (row_index, line) in body.split('\n').enumerate() {
        let raw_cells = line.split('\t').collect::<Vec<_>>();
        let cols = raw_cells.len();
        if let Some(expected) = expected_cols
            && cols != expected
        {
            return Err(TableError::at(
                format!(
                    "粘贴表格第 {} 行有 {} 列，应为 {} 列",
                    row_index + 1,
                    cols,
                    expected
                ),
                row_index,
                expected.min(cols),
            ));
        }
        if expected_cols.is_none() {
            expected_cols = Some(cols);
        }
        let mut row = Vec::with_capacity(cols);
        for (col_index, raw) in raw_cells.into_iter().enumerate() {
            let value = raw.trim();
            if value.is_empty() {
                return Err(TableError::at(
                    format!("粘贴表格第 {} 行第 {} 列为空", row_index + 1, col_index + 1),
                    row_index,
                    col_index,
                ));
            }
            let Ok(number) = value.parse::<f64>() else {
                return Err(TableError::at(
                    format!(
                        "粘贴表格第 {} 行第 {} 列不是数值：{}",
                        row_index + 1,
                        col_index + 1,
                        value
                    ),
                    row_index,
                    col_index,
                ));
            };
            if !number.is_finite() {
                return Err(TableError::at(
                    format!(
                        "粘贴表格第 {} 行第 {} 列不是有限数值：{}",
                        row_index + 1,
                        col_index + 1,
                        value
                    ),
                    row_index,
                    col_index,
                ));
            }
            row.push(value.to_owned());
        }
        table.push(row);
    }
    Ok(table)
}

impl Grid {
    pub fn from_read(
        editor: &Editor,
        names: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Self> {
        let items = names
            .split_whitespace()
            .map(|name| {
                editor
                    .draft(name)
                    .map(|(shape, values)| (name, shape, values))
            })
            .collect::<Option<Vec<_>>>()?;
        if items.is_empty() || items.iter().all(|(_, shape, _)| shape.is_empty()) {
            return None;
        }
        let theme = cx.theme();
        let selection_background = theme.selection;
        let selection_border = theme.selection.alpha(0.9);
        let modified_background = theme.warning.alpha(0.16);
        let modified_border = theme.warning.alpha(0.8);
        let invalid_background = theme.danger.alpha(0.18);
        let invalid_border = theme.danger.alpha(0.9);
        let muted_text = theme.muted_foreground;
        let fill = cx.new(|cx| InputState::new(window, cx).placeholder("批量填值"));
        let mut sheets = Vec::new();
        for (name, shape, values) in items {
            let width = match shape {
                [x, ..]
                    if shape
                        .iter()
                        .try_fold(1usize, |a, b| a.checked_mul(*b as usize))
                        == Some(values.len()) =>
                {
                    *x as usize
                }
                [] => values.len(),
                _ => return None,
            };
            if width == 0 || values.is_empty() {
                return None;
            }
            let rows = values.len() / width;
            let original = RefCell::new(values.iter().map(|value| value.to_string()).collect());
            let cells = editor
                .staged_values(name)
                .unwrap_or(values)
                .iter()
                .map(|value| RefCell::new(value.to_string()))
                .collect();
            sheets.push(Sheet {
                name: name.into(),
                rows,
                width,
                original,
                cells,
                origin: std::cell::Cell::new(Cell::new(0, 0)),
                visible: RefCell::default(),
                selection: Rc::new(RefCell::new(SelectionState::new(rows, width))),
            });
        }
        Some(Self {
            data: Rc::new(GridData {
                sheets,
                undo: RefCell::default(),
                redo: RefCell::default(),
                notice: RefCell::new(
                    "拖动框选单元格；Ctrl 切换，Shift 扩展；橙色为暂存修改，红色为非法值。".into(),
                ),
                active_sheet: RefCell::default(),
                active_cell: RefCell::default(),
            }),
            fill,
            selection_background,
            selection_border,
            modified_background,
            modified_border,
            invalid_background,
            invalid_border,
            muted_text,
        })
    }

    pub fn summary(&self) -> String {
        let items = self.data.sheets.len();
        let total = self
            .data
            .sheets
            .iter()
            .map(|sheet| sheet.cells.len())
            .sum::<usize>();
        format!("{items} 项，共 {total} 格；当前均为原始读取值")
    }

    pub fn preview_changes(&self, cx: &App) -> String {
        let mut lines = Vec::new();
        let mut total = 0;
        for sheet in &self.data.sheets {
            for index in 0..sheet.cells.len() {
                if !sheet.is_modified(index, cx) {
                    continue;
                }
                total += 1;
                if lines.len() >= PREVIEW_LIMIT {
                    continue;
                }
                let row = index / sheet.width;
                let col = index % sheet.width;
                lines.push(format!(
                    "{} 行 {} 列 {}：{} → {}",
                    sheet.name,
                    row + 1,
                    col + 1,
                    sheet.original_value(index).trim(),
                    sheet.value(index, cx).trim()
                ));
            }
        }
        if total == 0 {
            return "（无暂存修改）".into();
        }
        if total > lines.len() {
            lines.push(format!("… 其余 {} 格未展开", total - lines.len()));
        }
        lines.join("\n")
    }

    fn render_text(&self, cx: &App) -> Result<String, (usize, usize, String)> {
        let mut lines = Vec::new();
        for (sheet_index, sheet) in self.data.sheets.iter().enumerate() {
            let mut values = Vec::with_capacity(sheet.cells.len());
            for index in 0..sheet.cells.len() {
                let value = sheet.value(index, cx);
                if !is_finite_text(&value) {
                    let row = index / sheet.width;
                    let col = index % sheet.width;
                    let message = format!(
                        "{} 行 {} 列 {}（第 {} 格）应填写有限数值：{:?}",
                        sheet.name,
                        row + 1,
                        col + 1,
                        index + 1,
                        value.trim()
                    );
                    return Err((sheet_index, index, message));
                }
                values.push(value.trim().to_owned());
            }
            lines.push(format!("{} = {}", sheet.name, values.join(" ")));
        }
        Ok(lines.join("\n"))
    }

    pub fn text(&self, cx: &App) -> Result<String, String> {
        match self.render_text(cx) {
            Ok(text) => Ok(text),
            Err((sheet_index, index, message)) => {
                self.data.locate(sheet_index, index, cx);
                self.data.set_notice(message.clone());
                Err(message)
            }
        }
    }

    pub fn mark_committed(&self, expected: &str, cx: &App) -> bool {
        let current = match self.render_text(cx) {
            Ok(current) => current,
            Err(_) => {
                self.data.set_notice(
                    "写入已完成，但提交期间暂存出现非法值；未更新基线，请重新读取核对。",
                );
                return false;
            }
        };
        if current != expected {
            self.data.set_notice(
                "写入已完成，但提交期间暂存又有变化；当前显示未自动转为基线，请重新读取核对。",
            );
            return false;
        }
        for sheet in &self.data.sheets {
            sheet.reset_baseline(cx);
        }
        self.data.undo.borrow_mut().clear();
        self.data.redo.borrow_mut().clear();
        self.data
            .set_notice("写入成功；当前值已转为新基线，继续修改前请重新读取。");
        true
    }

    pub fn view(&self, window: &mut Window, cx: &mut App) -> AnyElement {
        let notice = self.data.notice.borrow().clone();
        let status = self.data.active_detail(cx);
        let fill_data = self.data.clone();
        let fill_input = self.fill.clone();
        let paste_data = self.data.clone();
        let copy = self.data.clone();
        let mut toolbar = h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .flex_wrap()
            .child(
                div()
                    .w(px(104.))
                    .flex_none()
                    .child(Input::new(&self.fill).aria_label("批量填值")),
            )
            .child(
                Button::new("fill-selected")
                    .xsmall()
                    .ghost()
                    .label("填充所选")
                    .on_click(move |_, window, cx| {
                        let result = fill_data.fill_selected(&fill_input, window, cx);
                        fill_data.set_notice(match result {
                            Ok(count) => format!("已填充 {count} 格"),
                            Err(message) => message,
                        });
                        window.refresh();
                    }),
            )
            .child(
                Button::new("paste-table")
                    .xsmall()
                    .ghost()
                    .label("粘贴表格")
                    .on_click(move |_, window, cx| {
                        let result = cx
                            .read_from_clipboard()
                            .and_then(|item| item.text())
                            .ok_or_else(|| "剪贴板没有可粘贴的文本".to_owned())
                            .and_then(|text| paste_data.paste_table(&text, window, cx));
                        paste_data.set_notice(match result {
                            Ok((rows, cols, cells)) => {
                                format!("已粘贴 {rows} 行 × {cols} 列（{cells} 格）")
                            }
                            Err(message) => message,
                        });
                        window.refresh();
                    }),
            )
            .child(
                Button::new("copy-grid")
                    .xsmall()
                    .ghost()
                    .label("复制")
                    .on_click(move |_, window, cx| {
                        copy.set_notice(copy.copy_table(cx).unwrap_or_else(|error| error));
                        window.refresh();
                    }),
            );
        for (id, title, redo) in [
            ("undo-grid", "撤销批量", false),
            ("redo-grid", "重做批量", true),
        ] {
            let data = self.data.clone();
            toolbar = toolbar.child(Button::new(id).xsmall().ghost().label(title).on_click(
                move |_, window, cx| {
                    data.replay(redo, window, cx);
                    window.refresh();
                },
            ));
        }
        let toolbar = toolbar.child(
            div()
                .text_xs()
                .text_color(self.muted_text)
                .child("拖动框选 · Ctrl 切换 · Shift 扩展"),
        );
        let states = self
            .data
            .sheets
            .iter()
            .map(|sheet| sheet.selection.clone())
            .collect::<Vec<_>>();
        let up_states = states.clone();
        let out_states = states.clone();
        let down_out_states = states;
        let mut grid = v_flex()
            .id("values-grid")
            .h(px(176.))
            .overflow_scroll()
            .gap_1()
            .on_mouse_down_out(move |_, window, _| {
                finish_selection(&down_out_states, window);
            })
            .on_mouse_up(MouseButton::Left, move |_, window, _| {
                finish_selection(&up_states, window);
            })
            .on_mouse_up_out(MouseButton::Left, move |_, window, _| {
                finish_selection(&out_states, window);
            });
        for (sheet_index, sheet) in self.data.sheets.iter().enumerate() {
            let origin = sheet.origin.get();
            let end_row = (origin.row + ROWS).min(sheet.rows);
            let end_col = (origin.col + COLS).min(sheet.width);
            let modified = (origin.row..end_row)
                .flat_map(|row| (origin.col..end_col).map(move |col| row * sheet.width + col))
                .filter(|&index| sheet.is_modified(index, cx))
                .count();
            let mut heading = h_flex().gap_1().items_center().child(format!(
                "{} ｜ 块 行 {}–{} / {}，列 {}–{} / {} ｜ 本块暂存 {} 格",
                sheet.name,
                origin.row + 1,
                end_row,
                sheet.rows,
                origin.col + 1,
                end_col,
                sheet.width,
                modified
            ));
            for (id, title, next) in [
                (
                    "up",
                    "上",
                    origin
                        .row
                        .checked_sub(ROWS)
                        .map(|row| Cell::new(row, origin.col)),
                ),
                (
                    "down",
                    "下",
                    (end_row < sheet.rows).then_some(Cell::new(end_row, origin.col)),
                ),
                (
                    "left",
                    "左",
                    origin
                        .col
                        .checked_sub(COLS)
                        .map(|col| Cell::new(origin.row, col)),
                ),
                (
                    "right",
                    "右",
                    (end_col < sheet.width).then_some(Cell::new(origin.row, end_col)),
                ),
            ] {
                if let Some(next) = next {
                    let data = self.data.clone();
                    heading = heading.child(
                        Button::new((id, sheet_index))
                            .xsmall()
                            .label(title)
                            .on_click(move |_, window, cx| {
                                *data.active_sheet.borrow_mut() = Some(sheet_index);
                                data.sheets[sheet_index].scroll(next, cx);
                                *data.active_cell.borrow_mut() = Some(next);
                                window.refresh();
                            }),
                    );
                }
            }
            grid = grid.child(heading.flex_none());
            let mut columns = h_flex().gap_1().items_center().child(
                div()
                    .w(px(56.))
                    .flex_none()
                    .text_xs()
                    .text_color(self.muted_text)
                    .child("行列"),
            );
            for c in origin.col..end_col {
                columns = columns.child(
                    div()
                        .w(px(128.))
                        .flex_none()
                        .text_xs()
                        .text_color(self.muted_text)
                        .child(format!("列 {}", c + 1)),
                );
            }
            grid = grid.child(columns.flex_none());
            for r in origin.row..end_row {
                let mut line = h_flex().gap_1().items_center().child(
                    div()
                        .w(px(56.))
                        .flex_none()
                        .text_color(self.muted_text)
                        .child(format!("行 {}", r + 1)),
                );
                for c in origin.col..end_col {
                    let index = r * sheet.width + c;
                    let cell = sheet.control(index, window, cx);
                    let coord = Cell::new(r, c);
                    let staged = sheet.value(index, cx);
                    let original = sheet.original_value(index);
                    let selected = sheet.selection.borrow().is_selected(coord);
                    let modified = !same_value(&staged, &original);
                    let invalid = !is_finite_text(&staged);
                    let label = format!(
                        "{} 行 {} 列 {}，原始 {}，暂存 {}",
                        sheet.name,
                        r + 1,
                        c + 1,
                        original.trim(),
                        staged.trim()
                    );
                    let mut input = Input::new(&cell).aria_label(label);
                    if invalid {
                        input = input
                            .bg(self.invalid_background)
                            .border_color(self.invalid_border);
                    } else if selected {
                        let background = if modified {
                            self.modified_background
                        } else {
                            self.selection_background
                        };
                        input = input.bg(background).border_color(self.selection_border);
                    } else if modified {
                        input = input
                            .bg(self.modified_background)
                            .border_color(self.modified_border);
                    }
                    let down = sheet.selection.clone();
                    let moving = sheet.selection.clone();
                    let up = sheet.selection.clone();
                    let active = self.data.clone();
                    line = line.child(
                        div()
                            .w(px(128.))
                            .flex_none()
                            .on_mouse_down(MouseButton::Left, move |event, window, _| {
                                *active.active_sheet.borrow_mut() = Some(sheet_index);
                                *active.active_cell.borrow_mut() = Some(coord);
                                if down.borrow_mut().begin(
                                    coord,
                                    event.modifiers.control,
                                    event.modifiers.shift,
                                ) {
                                    window.refresh();
                                }
                            })
                            .on_mouse_move(move |event, window, _| {
                                if event.pressed_button == Some(MouseButton::Left)
                                    && moving.borrow_mut().drag_to(coord)
                                {
                                    window.refresh();
                                }
                            })
                            .on_mouse_up(MouseButton::Left, move |_, window, _| {
                                if up.borrow_mut().drag_to(coord) {
                                    window.refresh();
                                }
                            })
                            .child(input),
                    );
                }
                grid = grid.child(line.flex_none());
            }
        }
        v_flex()
            .w_full()
            .gap_1()
            .child(toolbar)
            .child(
                div()
                    .id("calibration-grid-status")
                    .text_xs()
                    .text_color(self.muted_text)
                    .child(status),
            )
            .child(div().text_sm().child(notice))
            .child(grid)
            .into_any_element()
    }
}

fn finish_selection(states: &[Rc<RefCell<SelectionState>>], window: &mut Window) {
    let mut changed = false;
    for state in states {
        changed |= state.borrow_mut().finish();
    }
    if changed {
        window.refresh();
    }
}
