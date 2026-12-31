//! 在有界行列窗口内逐格编辑，选区、原值基线与暂存修改始终使用整表坐标。
use gpui::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    *,
};
use openape_desktop_source::editor::{
    CalibrationMetadata, Editor, ascii_byte, ascii_text_from_values, ascii_values_from_text,
};
use openape_workbench::selection::{Cell, CellRect, Selection};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    rc::Rc,
};

mod preview;

const ROWS: usize = 12;
const COLS: usize = 8;
const PREVIEW_LIMIT: usize = 160;
const HISTORY_LIMIT: usize = 32;
const ASSIST_SELECTION_LIMIT: usize = 256;

pub(super) struct Grid {
    data: Rc<GridData>,
    fill: Entity<InputState>,
    search: Entity<InputState>,
    _search_subscription: Subscription,
    selection_background: Hsla,
    selection_border: Hsla,
    modified_background: Hsla,
    modified_border: Hsla,
    invalid_background: Hsla,
    invalid_border: Hsla,
    muted_text: Hsla,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Change {
    sheet: usize,
    index: usize,
    before: String,
    after: String,
}

#[derive(Default)]
struct GridHistory {
    undo: Vec<Vec<Change>>,
    redo: Vec<Vec<Change>>,
}

impl GridHistory {
    fn record(&mut self, changes: Vec<Change>) {
        if changes.is_empty() {
            return;
        }
        self.redo.clear();
        push_bounded(&mut self.undo, changes);
    }

    fn take(&mut self, redo: bool) -> Option<Vec<Change>> {
        if redo {
            self.redo.pop()
        } else {
            self.undo.pop()
        }
    }

    fn restore(&mut self, redo: bool, changes: Vec<Change>) {
        if redo {
            push_bounded(&mut self.redo, changes);
        } else {
            push_bounded(&mut self.undo, changes);
        }
    }

    fn complete(&mut self, redo: bool, changes: Vec<Change>) {
        if redo {
            push_bounded(&mut self.undo, changes);
        } else {
            push_bounded(&mut self.redo, changes);
        }
    }

    fn discard_sheet(&mut self, sheet: usize) {
        for stack in [&mut self.undo, &mut self.redo] {
            for batch in stack.iter_mut() {
                batch.retain(|change| change.sheet != sheet);
            }
            stack.retain(|batch| !batch.is_empty());
        }
    }

    fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

fn push_bounded(stack: &mut Vec<Vec<Change>>, changes: Vec<Change>) {
    if stack.len() >= HISTORY_LIMIT {
        stack.remove(0);
    }
    stack.push(changes);
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FilterState {
    query: String,
    modified_only: bool,
}

impl FilterState {
    fn set_query(&mut self, query: &str) {
        self.query = query.trim().to_lowercase();
    }
}

struct GridData {
    history: RefCell<GridHistory>,
    sheets: Vec<Sheet>,
    notice: RefCell<String>,
    active_sheet: RefCell<Option<usize>>,
    active_cell: RefCell<Option<Cell>>,
    filter: RefCell<FilterState>,
    show_diff: std::cell::Cell<bool>,
}

struct Sheet {
    name: String,
    shape: Vec<u32>,
    rows: usize,
    width: usize,
    cell_count: usize,
    original: RefCell<Vec<f64>>,
    edits: RefCell<HashMap<usize, String>>,
    metadata: RefCell<CalibrationMetadata>,
    origin: std::cell::Cell<Cell>,
    visible: RefCell<BTreeMap<usize, VisibleCell>>,
    selection: Rc<RefCell<SelectionState>>,
    preview: std::cell::Cell<bool>,
    preview_3d: std::cell::Cell<bool>,
}

struct VisibleCell {
    input: Entity<InputState>,
    _subscription: Subscription,
}

struct SelectionState {
    rows: usize,
    cols: usize,
    selection: Selection,
    dragging: bool,
    focus: Option<Cell>,
    anchor: Option<Cell>,
}

#[derive(Debug)]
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
            anchor: None,
        }
    }

    fn begin(&mut self, cell: Cell, ctrl: bool, shift: bool) -> bool {
        if !self.selection.begin(cell, ctrl, shift) {
            return false;
        }
        if !shift || self.anchor.is_none() {
            self.anchor = Some(cell);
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
        self.anchor = Some(cell);
    }

    fn select_cells(&mut self, cells: &[Cell]) {
        self.clear();
        for (index, cell) in cells.iter().copied().enumerate() {
            let _ = self.begin(cell, index != 0, false);
            self.finish();
        }
        self.anchor = cells.first().copied();
        self.focus = cells.last().copied();
    }

    fn select_row(&mut self, row: usize, ctrl: bool, shift: bool) -> bool {
        self.select_axis(Axis::Row, row, ctrl, shift)
    }

    fn select_col(&mut self, col: usize, ctrl: bool, shift: bool) -> bool {
        self.select_axis(Axis::Col, col, ctrl, shift)
    }

    fn select_axis(&mut self, axis: Axis, index: usize, ctrl: bool, shift: bool) -> bool {
        if self.rows == 0 || self.cols == 0 {
            return false;
        }
        let limit = match axis {
            Axis::Row => self.rows,
            Axis::Col => self.cols,
        };
        if index >= limit {
            return false;
        }
        let anchor = self.anchor.unwrap_or(match axis {
            Axis::Row => Cell::new(index, 0),
            Axis::Col => Cell::new(0, index),
        });
        let (start, end) = match axis {
            Axis::Row => {
                let first = if shift { anchor.row.min(index) } else { index };
                let last = if shift { anchor.row.max(index) } else { index };
                (Cell::new(first, 0), Cell::new(last, self.cols - 1))
            }
            Axis::Col => {
                let first = if shift { anchor.col.min(index) } else { index };
                let last = if shift { anchor.col.max(index) } else { index };
                (Cell::new(0, first), Cell::new(self.rows - 1, last))
            }
        };
        let mut selection = if ctrl && !shift {
            self.selection.clone()
        } else {
            Selection::new(self.rows, self.cols)
        };
        if !selection.begin(start, ctrl, shift) {
            return false;
        }
        let _ = selection.drag_to(end);
        selection.finish();
        self.selection = selection;
        self.anchor = Some(start);
        self.focus = Some(end);
        self.dragging = false;
        true
    }

    fn select_all(&mut self) -> bool {
        if self.rows == 0 || self.cols == 0 {
            return false;
        }
        let start = Cell::new(0, 0);
        let end = Cell::new(self.rows - 1, self.cols - 1);
        let mut selection = Selection::new(self.rows, self.cols);
        if !selection.begin(start, false, false) {
            return false;
        }
        let _ = selection.drag_to(end);
        selection.finish();
        self.selection = selection;
        self.anchor = Some(start);
        self.focus = Some(end);
        self.dragging = false;
        true
    }

    fn clear(&mut self) -> bool {
        let had_selection = self.has_selection();
        self.selection = Selection::new(self.rows, self.cols);
        self.anchor = None;
        self.focus = None;
        self.dragging = false;
        had_selection
    }

    fn is_selected(&self, cell: Cell) -> bool {
        self.selection.is_selected(cell)
    }

    fn has_selection(&self) -> bool {
        self.selection.cells().next().is_some()
    }
}

#[derive(Clone, Copy)]
enum Axis {
    Row,
    Col,
}

impl Sheet {
    fn new(
        name: &str,
        shape: &[u32],
        values: &[f64],
        staged: Option<&[f64]>,
        metadata: CalibrationMetadata,
    ) -> Option<Self> {
        let (rows, width) = validate_sheet_shape(shape, values.len()).ok()?;
        let mut edits = HashMap::new();
        if let Some(staged) = staged
            && staged.len() == values.len()
        {
            for (index, (base, staged)) in values.iter().zip(staged).enumerate() {
                if base != staged {
                    edits.insert(index, staged.to_string());
                }
            }
        }
        Some(Self {
            name: name.to_owned(),
            shape: shape.to_vec(),
            rows,
            width,
            cell_count: values.len(),
            original: RefCell::new(values.to_vec()),
            edits: RefCell::new(edits),
            metadata: RefCell::new(metadata),
            origin: std::cell::Cell::new(Cell::new(0, 0)),
            visible: RefCell::default(),
            selection: Rc::new(RefCell::new(SelectionState::new(rows, width))),
            preview: std::cell::Cell::new(false),
            preview_3d: std::cell::Cell::new(false),
        })
    }

    fn shape_label(&self) -> String {
        shape_label(&self.shape)
    }

    fn header_detail(&self, ascii: Option<&Result<String, (usize, String)>>) -> String {
        let metadata = self.metadata.borrow();
        let raw = metadata.raw_hex().unwrap_or_else(|| "-".to_owned());
        let mut detail = format!(
            "完整维度 {}（{} 行 × {} 列，共 {} 格，维度校验通过） ｜ 单位 {} ｜ 量程 {} ｜ 原始 {raw}",
            self.shape_label(),
            self.rows,
            self.width,
            self.cell_count,
            if metadata.unit().is_empty() {
                "-"
            } else {
                metadata.unit()
            },
            metadata.range_label()
        );
        if let Some(result) = ascii {
            match result {
                Ok(text) => detail.push_str(&format!(" ｜ ASCII 文本 {text:?}")),
                Err((index, reason)) => {
                    detail.push_str(&format!(" ｜ ASCII 无效（第 {} 格：{reason}）", index + 1));
                }
            }
        }
        detail
    }

    fn current_text(&self, index: usize) -> String {
        if let Some(text) = self.edits.borrow().get(&index) {
            return text.clone();
        }
        self.original.borrow()[index].to_string()
    }

    fn original_value(&self, index: usize) -> String {
        self.original.borrow()[index].to_string()
    }

    fn value(&self, index: usize, cx: &App) -> String {
        if let Some(cell) = self.visible.borrow().get(&index) {
            return cell.input.read(cx).value().to_string();
        }
        self.current_text(index)
    }

    fn set_override(&self, index: usize, value: String) {
        if index >= self.cell_count {
            return;
        }
        let original = self.original.borrow()[index].to_string();
        if value == original {
            self.edits.borrow_mut().remove(&index);
        } else {
            self.edits.borrow_mut().insert(index, value);
        }
    }

    fn set(&self, index: usize, value: String, window: &mut Window, cx: &mut App) {
        if let Some(input) = self
            .visible
            .borrow()
            .get(&index)
            .map(|cell| cell.input.clone())
        {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        } else {
            self.set_override(index, value);
        }
    }

    fn flush_visible(&self, cx: &App) {
        let visible = self.visible.borrow();
        for (index, cell) in visible.iter() {
            self.set_override(*index, cell.input.read(cx).value().to_string());
        }
    }

    fn detach_visible(&self, cx: &App) {
        let visible = std::mem::take(&mut *self.visible.borrow_mut());
        for (index, cell) in visible {
            self.set_override(index, cell.input.read(cx).value().to_string());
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

    fn commit_edits(&self) {
        let edits = std::mem::take(&mut *self.edits.borrow_mut());
        let mut original = self.original.borrow_mut();
        for (index, text) in edits {
            if let Ok(value) = text.trim().parse::<f64>()
                && value.is_finite()
                && let Some(slot) = original.get_mut(index)
            {
                *slot = value;
            }
        }
    }

    fn reset_baseline(&self, cx: &App) {
        self.flush_visible(cx);
        self.commit_edits();
        self.metadata.borrow_mut().clear_raw();
    }

    fn is_modified(&self, index: usize, cx: &App) -> bool {
        let original = self.original.borrow()[index];
        if let Some(cell) = self.visible.borrow().get(&index) {
            return !text_matches(&cell.input.read(cx).value(), original);
        }
        self.edits
            .borrow()
            .get(&index)
            .is_some_and(|text| !text_matches(text, original))
    }

    fn has_staged_edits(&self) -> bool {
        let original = self.original.borrow();
        self.edits.borrow().iter().any(|(&index, text)| {
            original
                .get(index)
                .is_some_and(|&value| !text_matches(text, value))
        })
    }

    fn has_changes(&self, cx: &App) -> bool {
        let original = self.original.borrow();
        let visible = self.visible.borrow();
        if visible.iter().any(|(&index, cell)| {
            original
                .get(index)
                .is_some_and(|&value| !text_matches(&cell.input.read(cx).value(), value))
        }) {
            return true;
        }
        self.edits.borrow().iter().any(|(&index, text)| {
            !visible.contains_key(&index)
                && original
                    .get(index)
                    .is_some_and(|&value| !text_matches(text, value))
        })
    }

    fn modified_count(&self, cx: &App) -> usize {
        let mut indices = self.edits.borrow().keys().copied().collect::<Vec<_>>();
        indices.extend(self.visible.borrow().keys().copied());
        indices.sort_unstable();
        indices.dedup();
        indices
            .into_iter()
            .filter(|&index| index < self.cell_count && self.is_modified(index, cx))
            .count()
    }

    fn clear_edits(&self) {
        self.edits.borrow_mut().clear();
    }

    fn discard_edits(&self, window: &mut Window, cx: &mut App) {
        let originals = self
            .original
            .borrow()
            .iter()
            .map(f64::to_string)
            .collect::<Vec<_>>();
        let visible = self
            .visible
            .borrow()
            .iter()
            .map(|(&index, cell)| (index, cell.input.clone()))
            .collect::<Vec<_>>();
        self.clear_edits();
        for (index, input) in visible {
            let value = originals.get(index).cloned().unwrap_or_default();
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
    }

    fn cell_error(&self, text: &str) -> Option<String> {
        let metadata = self.metadata.borrow();
        parse_cell(&metadata, text).err()
    }

    fn ascii_preview(&self, cx: &App) -> Result<String, (usize, String)> {
        let metadata = self.metadata.borrow();
        if !metadata.ascii() {
            return Ok(String::new());
        }
        ascii_preview(&metadata, self.cell_count, |index| self.value(index, cx))
    }

    fn control(&self, index: usize, window: &mut Window, cx: &mut App) -> Entity<InputState> {
        if let Some(input) = self
            .visible
            .borrow()
            .get(&index)
            .map(|cell| cell.input.clone())
        {
            return input;
        }
        let initial = self.current_text(index);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
        let subscription = cx.subscribe(&input, |_, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.refresh_windows();
            }
        });
        self.visible.borrow_mut().insert(
            index,
            VisibleCell {
                input: input.clone(),
                _subscription: subscription,
            },
        );
        input
    }

    fn has_selection(&self) -> bool {
        self.selection.borrow().has_selection()
    }

    fn preview_kind(&self) -> Option<preview::PreviewKind> {
        if self.metadata.borrow().ascii() {
            None
        } else {
            Some(preview::preview_kind(&self.shape))
        }
    }

    fn preview_enabled(&self) -> bool {
        self.preview.get()
    }

    fn set_preview_enabled(&self, enabled: bool) {
        self.preview.set(enabled && !self.metadata.borrow().ascii());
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

fn text_matches(text: &str, original: f64) -> bool {
    text.trim()
        .parse::<f64>()
        .is_ok_and(|value| value.is_finite() && value == original)
}

fn shape_label(shape: &[u32]) -> String {
    if shape.is_empty() {
        "-".to_owned()
    } else {
        shape
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join("x")
    }
}

fn validate_sheet_shape(shape: &[u32], value_count: usize) -> Result<(usize, usize), String> {
    if value_count == 0 {
        return Err("读取值为空，无法建立标定网格".into());
    }
    if shape.is_empty() {
        return Ok((1, value_count));
    }
    if shape.contains(&0) {
        return Err(format!(
            "完整维度 {} 含 0，宽度和行数必须大于 0",
            shape_label(shape)
        ));
    }
    let product = shape
        .iter()
        .try_fold(1usize, |total, &dim| total.checked_mul(dim as usize))
        .ok_or_else(|| format!("完整维度 {} 的乘积溢出", shape_label(shape)))?;
    if product != value_count {
        return Err(format!(
            "完整维度 {} 的乘积 {product} 与读取值数量 {value_count} 不一致",
            shape_label(shape)
        ));
    }
    let width = shape[shape.len() - 1] as usize;
    Ok((value_count / width, width))
}

fn sheet_metadata_matches(sheet: &Sheet, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    if sheet.name.to_lowercase().contains(&query) {
        return true;
    }
    if sheet.shape_label().to_lowercase().contains(&query) {
        return true;
    }
    let metadata = sheet.metadata.borrow();
    metadata.unit().to_lowercase().contains(&query)
}

fn parse_cell(metadata: &CalibrationMetadata, text: &str) -> Result<f64, String> {
    let trimmed = text.trim();
    let value = trimmed
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| format!("应填写有限数值：{trimmed:?}"))?;
    if metadata.ascii() {
        ascii_byte(value)?;
    }
    let (min, max) = metadata.bounds();
    if min.is_some_and(|min| value < min) || max.is_some_and(|max| value > max) {
        return Err(format!("{value} 超出量程 {}", metadata.range_label()));
    }
    Ok(value)
}

fn ascii_preview(
    metadata: &CalibrationMetadata,
    len: usize,
    mut text_at: impl FnMut(usize) -> String,
) -> Result<String, (usize, String)> {
    let mut values = Vec::with_capacity(len);
    for index in 0..len {
        let value = parse_cell(metadata, &text_at(index)).map_err(|reason| (index, reason))?;
        values.push(value);
    }
    ascii_text_from_values(&values).map_err(|error| (error.index, error.reason))
}

fn cell_message(sheet: &Sheet, index: usize, reason: &str) -> String {
    let row = index / sheet.width;
    let col = index % sheet.width;
    format!(
        "{} 行 {} 列 {}（第 {} 格）{reason}",
        sheet.name,
        row + 1,
        col + 1,
        index + 1
    )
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

    fn selected_sheet_count(&self) -> usize {
        self.sheets
            .iter()
            .filter(|sheet| sheet.has_selection())
            .count()
    }

    fn sheet_matches_filter(&self, sheet: &Sheet, cx: &App) -> bool {
        let filter = self.filter.borrow();
        if filter.modified_only && !sheet.has_changes(cx) {
            return false;
        }
        sheet_metadata_matches(sheet, &filter.query)
    }

    fn locate(&self, sheet_index: usize, index: usize, cx: &App) {
        let Some(sheet) = self.sheets.get(sheet_index) else {
            return;
        };
        if index >= sheet.cell_count {
            return;
        }
        let cell = Cell::new(index / sheet.width, index % sheet.width);
        sheet.reveal(cell, cx);
        *self.active_sheet.borrow_mut() = Some(sheet_index);
        *self.active_cell.borrow_mut() = Some(cell);
    }

    fn active_detail(&self, cx: &App) -> String {
        let selected = self.selected_count();
        let selected_sheets = self.selected_sheet_count();
        let Some((sheet_index, cell)) = self.active() else {
            return if selected == 0 {
                "未选择单元格；单击或拖动框选，行号选整行，列号选整列，Ctrl 切换，Shift 扩展。"
                    .into()
            } else {
                format!("已框选 {selected_sheets} 表 {selected} 格；单击或拖动可重新框选。")
            };
        };
        let Some(sheet) = self.sheets.get(sheet_index) else {
            return format!("已框选 {selected_sheets} 表 {selected} 格");
        };
        if cell.row >= sheet.rows || cell.col >= sheet.width {
            return format!("已框选 {selected_sheets} 表 {selected} 格");
        }
        let index = cell.row * sheet.width + cell.col;
        let original = sheet.original_value(index);
        let staged = sheet.value(index, cx);
        let status = if let Some(reason) = sheet.cell_error(&staged) {
            format!("非法值（{reason}）")
        } else if sheet.metadata.borrow().ascii() {
            match sheet.ascii_preview(cx) {
                Ok(_) if !same_value(&staged, &original) => "暂存修改".to_owned(),
                Ok(_) => "原始值".to_owned(),
                Err((bad, reason)) if bad == index => format!("非法值（{reason}）"),
                Err((bad, _)) => format!("非法值（表内第 {} 格）", bad + 1),
            }
        } else if !same_value(&staged, &original) {
            "暂存修改".to_owned()
        } else {
            "原始值".to_owned()
        };
        format!(
            "当前 {} 行 {} 列 {} ｜ 原始 {} ｜ 暂存 {} ｜ {} ｜ 已选 {} 表 {} 格",
            sheet.name,
            cell.row + 1,
            cell.col + 1,
            original.trim(),
            staged.trim(),
            status,
            selected_sheets,
            selected
        )
    }

    fn discard_all(&self, window: &mut Window, cx: &mut App) -> usize {
        let count = self
            .sheets
            .iter()
            .map(|sheet| sheet.modified_count(cx))
            .sum();
        for sheet in &self.sheets {
            sheet.discard_edits(window, cx);
        }
        self.history.borrow_mut().clear();
        count
    }

    fn discard_sheet(&self, sheet_index: usize, window: &mut Window, cx: &mut App) -> usize {
        let Some(sheet) = self.sheets.get(sheet_index) else {
            return 0;
        };
        let count = sheet.modified_count(cx);
        sheet.discard_edits(window, cx);
        self.history.borrow_mut().discard_sheet(sheet_index);
        count
    }

    fn clear_selections(&self) -> usize {
        self.sheets
            .iter()
            .map(|sheet| {
                let mut selection = sheet.selection.borrow_mut();
                let count = selection.selection.cells().count();
                selection.clear();
                count
            })
            .sum()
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
        self.history.borrow_mut().record(changes);
    }

    fn replay(&self, redo: bool, window: &mut Window, cx: &mut App) {
        let Some(changes) = self.history.borrow_mut().take(redo) else {
            self.set_notice("没有可用的批量操作");
            return;
        };
        if changes.iter().any(|edit| {
            let expected = if redo { &edit.before } else { &edit.after };
            self.sheets[edit.sheet].value(edit.index, cx) != *expected
        }) {
            self.history.borrow_mut().restore(redo, changes);
            self.set_notice("选区中已有手工改动，未覆盖");
            return;
        }
        for edit in &changes {
            let value = if redo { &edit.after } else { &edit.before };
            self.sheets[edit.sheet].set(edit.index, value.clone(), window, cx);
        }
        self.set_notice(format!("已更新 {} 格", changes.len()));
        self.history.borrow_mut().complete(redo, changes);
    }

    fn assist_select_cells(
        &self,
        sheet_name: &str,
        coords: &[(usize, usize)],
    ) -> Result<String, String> {
        let sheet_index = self
            .sheets
            .iter()
            .position(|sheet| sheet.name == sheet_name)
            .ok_or_else(|| format!("MCP_STOP: 未找到标定表 {sheet_name:?}"))?;
        let sheet = &self.sheets[sheet_index];
        let cells = validate_assist_cells(sheet.rows, sheet.width, coords)?;
        for (index, other) in self.sheets.iter().enumerate() {
            if index != sheet_index {
                other.selection.borrow_mut().clear();
            }
        }
        sheet.selection.borrow_mut().select_cells(&cells);
        if let Some(cell) = cells.last().copied() {
            *self.active_sheet.borrow_mut() = Some(sheet_index);
            *self.active_cell.borrow_mut() = Some(cell);
        }
        let label = format!("{} 格", cells.len());
        self.set_notice(format!(
            "MCP 本地选择：{}（{label}），未写入设备",
            sheet.name
        ));
        Ok(format!("{}: {label}", sheet.name))
    }

    fn assist_state(&self) -> String {
        use std::hash::{Hash as _, Hasher as _};

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let mut selected = 0usize;
        for (sheet_index, sheet) in self.sheets.iter().enumerate() {
            sheet_index.hash(&mut hasher);
            sheet.name.hash(&mut hasher);
            for cell in sheet.selection.borrow().selection.cells() {
                cell.row.hash(&mut hasher);
                cell.col.hash(&mut hasher);
                selected = selected.saturating_add(1);
            }
        }
        if let Some((sheet, cell)) = self.active() {
            sheet.hash(&mut hasher);
            cell.row.hash(&mut hasher);
            cell.col.hash(&mut hasher);
        }
        let history = self.history.borrow();
        for (redo, stack) in [(false, &history.undo), (true, &history.redo)] {
            redo.hash(&mut hasher);
            stack.len().hash(&mut hasher);
            for batch in stack {
                batch.len().hash(&mut hasher);
                for change in batch {
                    change.sheet.hash(&mut hasher);
                    change.index.hash(&mut hasher);
                    change.before.hash(&mut hasher);
                    change.after.hash(&mut hasher);
                }
            }
        }
        format!("selection={selected}:{:016x}", hasher.finish())
    }

    fn assist_undo(&self, window: &mut Window, cx: &mut App) -> Result<String, String> {
        if self.history.borrow().undo.is_empty() {
            return Err("MCP_STOP: 没有可撤销的本地网格批量修改".into());
        }
        let before = self.history.borrow().undo.len();
        self.replay(false, window, cx);
        if self.history.borrow().undo.len() == before {
            return Err("MCP_STOP: 当前值已手工改动，撤销已拒绝且草稿未覆盖".into());
        }
        Ok("已撤销一批本地网格修改，未写入设备".into())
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
        if value.is_empty() || !is_finite_text(&value) {
            return Err("批量填值请输入一个有限数值".into());
        }
        let targets = self.selected_targets()?;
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

    fn selected_targets(&self) -> Result<Vec<(usize, usize)>, String> {
        let mut targets = Vec::new();
        for (sheet_index, sheet) in self.sheets.iter().enumerate() {
            let selection = sheet.selection.borrow();
            for cell in selection.selection.cells() {
                let index = cell
                    .row
                    .checked_mul(sheet.width)
                    .and_then(|base| base.checked_add(cell.col))
                    .filter(|&index| index < sheet.cell_count)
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
        Ok(targets)
    }

    fn fill_ascii_selected(
        &self,
        fill: &Entity<InputState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<usize, String> {
        let text = fill.read(cx).value().to_string();
        if text.is_empty() {
            return Err("请输入要转换的 ASCII 字符串".into());
        }
        let targets = self.selected_targets()?;
        if targets.is_empty() {
            return Err("请先选择要填写 ASCII 字符串的单元格".into());
        }
        let sheet_index = targets[0].0;
        if targets.iter().any(|(index, _)| *index != sheet_index) {
            return Err("ASCII 字符串填充请在单个标定表中选择".into());
        }
        let sheet = &self.sheets[sheet_index];
        if !sheet.metadata.borrow().ascii() {
            return Err(format!("{} 不是 ASCII 标定量", sheet.name));
        }
        let values =
            ascii_values_from_text(&text, targets.len()).map_err(|error| error.to_string())?;
        let count = targets.len();
        self.apply(
            targets
                .into_iter()
                .zip(values)
                .map(|((sheet, index), value)| (sheet, index, value.to_string())),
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
                    .filter(|&index| index < sheet.cell_count)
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

fn validate_assist_cells(
    rows: usize,
    cols: usize,
    coords: &[(usize, usize)],
) -> Result<Vec<Cell>, String> {
    if coords.is_empty() {
        return Err("MCP_STOP: 至少选择一个单元格".into());
    }
    if coords.len() > ASSIST_SELECTION_LIMIT {
        return Err(format!(
            "MCP_STOP: 单次最多选择 {ASSIST_SELECTION_LIMIT} 格"
        ));
    }
    let mut cells = Vec::with_capacity(coords.len());
    for &(row, col) in coords {
        if row >= rows || col >= cols {
            return Err(format!(
                "MCP_STOP: 单元格越界（行 {}，列 {}；表为 {rows}×{cols}，坐标从 0 开始）",
                row.saturating_add(1),
                col.saturating_add(1)
            ));
        }
        let cell = Cell::new(row, col);
        if !cells.contains(&cell) {
            cells.push(cell);
        }
    }
    Ok(cells)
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
                editor.draft(name).map(|(shape, values)| {
                    (
                        name,
                        shape,
                        values,
                        editor.metadata(name).cloned().unwrap_or_default(),
                        editor.staged_values(name),
                    )
                })
            })
            .collect::<Option<Vec<_>>>()?;
        if items.is_empty() || items.iter().all(|(_, shape, ..)| shape.is_empty()) {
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
        let mut sheets = Vec::with_capacity(items.len());
        for (name, shape, values, metadata, staged) in items {
            sheets.push(Sheet::new(name, shape, values, staged, metadata)?);
        }
        let has_ascii = sheets.iter().any(|sheet| sheet.metadata.borrow().ascii());
        let placeholder = if has_ascii {
            "批量填值 / ASCII 文本"
        } else {
            "批量填值"
        };
        let fill = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let data = Rc::new(GridData {
            sheets,
            history: RefCell::default(),
            notice: RefCell::new(
                "拖动框选单元格；行号选整行，列号选整列；Ctrl 切换，Shift 扩展；越界停在最后有效格。橙色为暂存修改，红色为非法值。".into(),
            ),
            active_sheet: RefCell::default(),
            active_cell: RefCell::default(),
            filter: RefCell::default(),
            show_diff: std::cell::Cell::new(false),
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("筛选符号/单位/维度"));
        let search_events = search.clone();
        // 取消搜索订阅时 GPUI 正在修改订阅表。回调不能持有最后一份
        // GridData，否则其单元格会在此期间再次取消订阅。
        let filter_data = Rc::downgrade(&data);
        let search_subscription = cx.subscribe(&search, move |_, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(filter_data) = filter_data.upgrade()
            {
                let query = search_events.read(cx).value().to_string();
                filter_data.filter.borrow_mut().set_query(&query);
                cx.refresh_windows();
            }
        });
        Some(Self {
            data,
            fill,
            search,
            _search_subscription: search_subscription,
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
            .map(|sheet| sheet.cell_count)
            .sum::<usize>();
        let staged = self
            .data
            .sheets
            .iter()
            .filter(|sheet| sheet.has_staged_edits())
            .count();
        if staged == 0 {
            format!("{items} 项，共 {total} 格；当前均为原始读取值")
        } else {
            format!("{items} 项，共 {total} 格；{staged} 项叠加暂存修改")
        }
    }

    /// 返回选区与本地撤销栈摘要，供本地协作审批快照比对使用。
    pub(super) fn assist_state(&self) -> String {
        self.data.assist_state()
    }

    /// 选择同一标定表内最多 256 格。坐标从 0 开始，非法输入不会改变当前选区。
    /// 此接口只更新桌面本地选区，不读写 ECU。
    pub(super) fn assist_select_cells(
        &self,
        sheet_name: &str,
        coords: &[(usize, usize)],
    ) -> Result<String, String> {
        self.data.assist_select_cells(sheet_name, coords)
    }

    /// 撤销最近一批网格本地修改；发现当前值与撤销基线冲突时保持草稿并报错。
    pub(super) fn assist_undo(&self, window: &mut Window, cx: &mut App) -> Result<String, String> {
        self.data.assist_undo(window, cx)
    }

    pub fn preview_changes(&self, cx: &App) -> String {
        let mut lines = Vec::new();
        let mut total = 0;
        for sheet in &self.data.sheets {
            let mut indices = {
                let edits = sheet.edits.borrow();
                edits.keys().copied().collect::<Vec<_>>()
            };
            {
                let visible = sheet.visible.borrow();
                indices.extend(visible.keys().copied());
            }
            indices.sort_unstable();
            indices.dedup();
            for index in indices {
                if index >= sheet.cell_count || !sheet.is_modified(index, cx) {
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
            let is_ascii = sheet.metadata.borrow().ascii();
            let mut values = Vec::with_capacity(sheet.cell_count);
            let mut ascii_terminated = false;
            for index in 0..sheet.cell_count {
                let raw = sheet.value(index, cx);
                let parsed = {
                    let metadata = sheet.metadata.borrow();
                    parse_cell(&metadata, &raw)
                };
                let value = match parsed {
                    Ok(value) => value,
                    Err(reason) => {
                        return Err((sheet_index, index, cell_message(sheet, index, &reason)));
                    }
                };
                if is_ascii {
                    let byte = match ascii_byte(value) {
                        Ok(byte) => byte,
                        Err(reason) => {
                            return Err((sheet_index, index, cell_message(sheet, index, &reason)));
                        }
                    };
                    if byte == 0 {
                        ascii_terminated = true;
                    } else if ascii_terminated {
                        let reason = format!("0x{byte:02X} 位于尾零之后");
                        return Err((sheet_index, index, cell_message(sheet, index, &reason)));
                    }
                }
                values.push(raw.trim().to_owned());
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
        self.data.history.borrow_mut().clear();
        self.data
            .set_notice("写入成功；当前值已转为新基线，继续修改前请重新读取。");
        true
    }

    pub fn view(&self, window: &mut Window, cx: &mut App) -> AnyElement {
        let notice = self.data.notice.borrow().clone();
        let status = self.data.active_detail(cx);
        let filter = self.data.filter.borrow().clone();
        let show_diff = self.data.show_diff.get();
        let has_filter = !filter.query.is_empty() || filter.modified_only;
        let fill_data = self.data.clone();
        let fill_input = self.fill.clone();
        let ascii_data = self.data.clone();
        let ascii_input = self.fill.clone();
        let paste_data = self.data.clone();
        let copy = self.data.clone();
        let diff_text = show_diff.then(|| self.preview_changes(cx));
        let has_ascii = self
            .data
            .sheets
            .iter()
            .any(|sheet| sheet.metadata.borrow().ascii());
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
            );
        if has_ascii {
            toolbar = toolbar.child(
                Button::new("fill-ascii-selected")
                    .xsmall()
                    .ghost()
                    .label("填入 ASCII")
                    .on_click(move |_, window, cx| {
                        let result = ascii_data.fill_ascii_selected(&ascii_input, window, cx);
                        ascii_data.set_notice(match result {
                            Ok(count) => format!("已填入 ASCII 并转为 {count} 个数值"),
                            Err(message) => message,
                        });
                        window.refresh();
                    }),
            );
        }
        toolbar = toolbar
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
        toolbar = toolbar.child(
            div()
                .w(px(136.))
                .flex_none()
                .child(Input::new(&self.search).aria_label("筛选标定量")),
        );
        let filter_data = self.data.clone();
        let modified_button = Button::new("grid-filter-modified")
            .xsmall()
            .label("仅改动")
            .toggled(filter.modified_only);
        let modified_button = if filter.modified_only {
            modified_button.primary()
        } else {
            modified_button.ghost()
        };
        toolbar = toolbar.child(modified_button.on_click(move |_, window, _| {
            let modified_only = {
                let mut filter = filter_data.filter.borrow_mut();
                filter.modified_only = !filter.modified_only;
                filter.modified_only
            };
            filter_data.set_notice(if modified_only {
                "仅显示有暂存修改的标定量"
            } else {
                "显示全部标定量"
            });
            window.refresh();
        }));
        if has_filter {
            let clear_data = self.data.clone();
            let clear_search = self.search.clone();
            toolbar = toolbar.child(
                Button::new("grid-clear-filter")
                    .xsmall()
                    .ghost()
                    .label("清空筛选")
                    .on_click(move |_, window, cx| {
                        clear_search.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                        });
                        {
                            let mut filter = clear_data.filter.borrow_mut();
                            filter.query.clear();
                            filter.modified_only = false;
                        }
                        clear_data.set_notice("已清空标定量筛选");
                        window.refresh();
                    }),
            );
        }
        let diff_data = self.data.clone();
        let diff_button = Button::new("grid-toggle-diff")
            .xsmall()
            .label("差异预览")
            .toggled(show_diff);
        let diff_button = if show_diff {
            diff_button.primary()
        } else {
            diff_button.ghost()
        };
        toolbar = toolbar.child(diff_button.on_click(move |_, window, _| {
            let next = !diff_data.show_diff.get();
            diff_data.show_diff.set(next);
            diff_data.set_notice(if next {
                "差异预览已展开；确认写入前设备不会收到修改"
            } else {
                "差异预览已收起"
            });
            window.refresh();
        }));
        let discard_data = self.data.clone();
        toolbar = toolbar.child(
            Button::new("discard-grid")
                .xsmall()
                .ghost()
                .label("丢弃全部")
                .on_click(move |_, window, cx| {
                    let count = discard_data.discard_all(window, cx);
                    discard_data.set_notice(format!("已还原 {count} 格为读取原值，未写入设备"));
                    window.refresh();
                }),
        );
        let selection_data = self.data.clone();
        toolbar = toolbar.child(
            Button::new("clear-grid-selection")
                .xsmall()
                .ghost()
                .label("清空选区")
                .on_click(move |_, window, _| {
                    let count = selection_data.clear_selections();
                    selection_data.set_notice(format!("已清空 {count} 格选区"));
                    window.refresh();
                }),
        );
        let toolbar =
            toolbar.child(div().text_xs().text_color(self.muted_text).child(
                "行号/列号选整行整列 · 反向拖动归一 · 越界停在末格 · Ctrl 切换 · Shift 扩展",
            ));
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
        let mut rendered_sheets = 0usize;
        for (sheet_index, sheet) in self.data.sheets.iter().enumerate() {
            if !self.data.sheet_matches_filter(sheet, cx) {
                sheet.detach_visible(cx);
                continue;
            }
            rendered_sheets += 1;
            let ascii_status = if sheet.metadata.borrow().ascii() {
                Some(sheet.ascii_preview(cx))
            } else {
                None
            };
            let ascii_invalid = ascii_status
                .as_ref()
                .and_then(|result| result.as_ref().err().map(|(index, _)| *index));
            let origin = sheet.origin.get();
            let end_row = (origin.row + ROWS).min(sheet.rows);
            let end_col = (origin.col + COLS).min(sheet.width);
            let modified = (origin.row..end_row)
                .flat_map(|row| (origin.col..end_col).map(move |col| row * sheet.width + col))
                .filter(|&index| sheet.is_modified(index, cx))
                .count();
            let sheet_changes = sheet.has_changes(cx);
            let sheet_name = sheet.name.clone();
            let mut heading = h_flex().gap_1().items_center().flex_wrap().child(format!(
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
            if let Some(kind) = sheet.preview_kind() {
                let preview_button = Button::new(("grid-preview-toggle", sheet_index))
                    .xsmall()
                    .label(match kind {
                        preview::PreviewKind::Curve => "曲线预览",
                        preview::PreviewKind::Heatmap => "热力图预览",
                    })
                    .toggled(sheet.preview_enabled());
                let preview_button = if sheet.preview_enabled() {
                    preview_button.primary()
                } else {
                    preview_button.ghost()
                };
                let preview_data = self.data.clone();
                heading = heading.child(preview_button.on_click(move |_, window, _| {
                    let sheet = &preview_data.sheets[sheet_index];
                    sheet.set_preview_enabled(!sheet.preview_enabled());
                    window.refresh();
                }));
                if kind == preview::PreviewKind::Heatmap && sheet.preview_enabled() {
                    let is_3d = sheet.preview_3d.get();
                    let mode_button = Button::new(("grid-preview-3d", sheet_index))
                        .xsmall()
                        .label("三维")
                        .toggled(is_3d);
                    let mode_button = if is_3d {
                        mode_button.primary()
                    } else {
                        mode_button.ghost()
                    };
                    let mode_data = self.data.clone();
                    heading = heading.child(mode_button.on_click(move |_, window, _| {
                        let sheet = &mode_data.sheets[sheet_index];
                        sheet.preview_3d.set(!sheet.preview_3d.get());
                        window.refresh();
                    }));
                }
            }
            let all_data = self.data.clone();
            let all_selection = sheet.selection.clone();
            let all_cell = Cell::new(origin.row, origin.col);
            let all_name = sheet_name.clone();
            let all_count = sheet.cell_count;
            heading = heading.child(
                Button::new(("grid-select-all", sheet_index))
                    .xsmall()
                    .ghost()
                    .label("全选")
                    .on_click(move |_, window, _| {
                        all_selection.borrow_mut().select_all();
                        *all_data.active_sheet.borrow_mut() = Some(sheet_index);
                        *all_data.active_cell.borrow_mut() = Some(all_cell);
                        all_data.set_notice(format!(
                            "已选择 {all_name} 全表 {all_count} 格；可继续多选其他标定量"
                        ));
                        window.refresh();
                    }),
            );
            if sheet_changes {
                let discard_data = self.data.clone();
                let discard_name = sheet_name.clone();
                heading = heading.child(
                    Button::new(("grid-discard-sheet", sheet_index))
                        .xsmall()
                        .ghost()
                        .label("还原")
                        .on_click(move |_, window, cx| {
                            let count = discard_data.discard_sheet(sheet_index, window, cx);
                            discard_data.set_notice(format!(
                                "已还原 {discard_name} 的 {count} 格暂存修改，未写入设备"
                            ));
                            window.refresh();
                        }),
                );
            }
            grid = grid.child(heading.flex_none());
            let detail = sheet.header_detail(ascii_status.as_ref());
            grid = grid.child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(self.muted_text)
                    .id(("calibration-shape", sheet_index))
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(detail.clone())
                    .child(detail),
            );
            if sheet.preview_enabled() {
                let active = if *self.data.active_sheet.borrow() == Some(sheet_index) {
                    *self.data.active_cell.borrow()
                } else {
                    None
                };
                grid = grid.child(preview::render(
                    sheet_index,
                    sheet,
                    active,
                    sheet.preview_3d.get(),
                    cx,
                ));
            }
            let mut columns = h_flex().gap_1().items_center().child(
                div()
                    .w(px(56.))
                    .flex_none()
                    .text_xs()
                    .text_color(self.muted_text)
                    .child("行列"),
            );
            for c in origin.col..end_col {
                let col_selection = sheet.selection.clone();
                let col_data = self.data.clone();
                let col_cell = Cell::new(origin.row, c);
                columns = columns.child(
                    div()
                        .w(px(128.))
                        .flex_none()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(self.muted_text)
                        .on_mouse_down(MouseButton::Left, move |event, window, _| {
                            *col_data.active_sheet.borrow_mut() = Some(sheet_index);
                            *col_data.active_cell.borrow_mut() = Some(col_cell);
                            if col_selection.borrow_mut().select_col(
                                c,
                                event.modifiers.control,
                                event.modifiers.shift,
                            ) {
                                col_data.set_notice(format!(
                                    "已选择列 {}（{} 格）",
                                    c + 1,
                                    col_data.sheets[sheet_index].rows
                                ));
                                window.refresh();
                            }
                        })
                        .child(format!("列 {}", c + 1)),
                );
            }
            grid = grid.child(columns.flex_none());
            for r in origin.row..end_row {
                let row_selection = sheet.selection.clone();
                let row_data = self.data.clone();
                let row_cell = Cell::new(r, origin.col);
                let mut line = h_flex().gap_1().items_center().child(
                    div()
                        .w(px(56.))
                        .flex_none()
                        .cursor_pointer()
                        .text_color(self.muted_text)
                        .on_mouse_down(MouseButton::Left, move |event, window, _| {
                            *row_data.active_sheet.borrow_mut() = Some(sheet_index);
                            *row_data.active_cell.borrow_mut() = Some(row_cell);
                            if row_selection.borrow_mut().select_row(
                                r,
                                event.modifiers.control,
                                event.modifiers.shift,
                            ) {
                                row_data.set_notice(format!(
                                    "已选择行 {}（{} 格）",
                                    r + 1,
                                    row_data.sheets[sheet_index].width
                                ));
                                window.refresh();
                            }
                        })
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
                    let invalid =
                        sheet.cell_error(&staged).is_some() || ascii_invalid == Some(index);
                    let label = format!(
                        "{} 行 {} 列 {}，原始 {}，暂存 {}",
                        sheet.name,
                        r + 1,
                        c + 1,
                        original.trim(),
                        staged.trim()
                    );
                    let mut input = Input::new(&cell).aria_label(label);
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
        if rendered_sheets == 0 {
            grid = grid.child(
                div()
                    .flex_none()
                    .text_sm()
                    .text_color(self.muted_text)
                    .child("没有匹配的标定量；可调整筛选或点击「清空筛选」。"),
            );
        }
        let mut root = v_flex()
            .w_full()
            .gap_1()
            .child(toolbar)
            .child(
                div()
                    .id("calibration-grid-status")
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(status.clone())
                    .text_xs()
                    .text_color(self.muted_text)
                    .child(status),
            )
            .child(
                div()
                    .id("calibration-grid-notice")
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(notice.clone())
                    .text_sm()
                    .child(notice),
            );
        if let Some(diff) = diff_text {
            root = root.child(
                div()
                    .w_full()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(self.muted_text.alpha(0.35))
                    .bg(self.modified_background)
                    .p_2()
                    .max_h(px(108.))
                    .id("grid-diff-scroll")
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(diff.clone())
                    .overflow_scroll()
                    .text_xs()
                    .text_color(self.muted_text)
                    .child(diff),
            );
        }
        root.child(grid).into_any_element()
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

#[cfg(test)]
mod tests {
    use super::{
        Change, FilterState, GridData, GridHistory, HISTORY_LIMIT, SelectionState, Sheet,
        ascii_preview, cell_message, parse_cell, parse_table, shape_label, sheet_metadata_matches,
        validate_sheet_shape,
    };
    use openape_desktop_source::editor::{CalibrationMetadata, ascii_values_from_text};
    use openape_workbench::selection::Cell;
    use std::cell::RefCell;

    fn data_with(sheets: Vec<Sheet>) -> GridData {
        GridData {
            history: RefCell::default(),
            sheets,
            notice: RefCell::default(),
            active_sheet: RefCell::default(),
            active_cell: RefCell::default(),
            filter: RefCell::default(),
            show_diff: std::cell::Cell::new(false),
        }
    }

    fn selected_cells(state: &SelectionState) -> Vec<(usize, usize)> {
        state
            .selection
            .cells()
            .map(|cell| (cell.row, cell.col))
            .collect()
    }

    fn escape_state(value: &str) -> String {
        let mut escaped = String::with_capacity(value.len());
        for character in value.chars() {
            match character {
                '\\' => escaped.push_str("\\\\"),
                '\n' => escaped.push_str("\\n"),
                '\r' => escaped.push_str("\\r"),
                '\t' => escaped.push_str("\\t"),
                other => escaped.push(other),
            }
        }
        escaped
    }

    fn serialize_grid(data: &GridData) -> String {
        let mut lines = vec![
            format!("active_sheet={:?}", *data.active_sheet.borrow()),
            format!(
                "active_cell={:?}",
                (*data.active_cell.borrow()).map(|cell| (cell.row, cell.col))
            ),
            format!("show_diff={}", data.show_diff.get()),
        ];
        let filter = data.filter.borrow().clone();
        lines.push(format!(
            "filter={}|{}",
            escape_state(&filter.query),
            filter.modified_only
        ));
        for (sheet_index, sheet) in data.sheets.iter().enumerate() {
            lines.push(format!(
                "sheet={sheet_index}|{}|{}|{}|{}|{}|{}",
                escape_state(&sheet.name),
                shape_label(&sheet.shape),
                sheet.rows,
                sheet.width,
                sheet.cell_count,
                sheet.preview_enabled()
            ));
            let mut edits = sheet
                .edits
                .borrow()
                .iter()
                .map(|(&index, value)| (index, value.clone()))
                .collect::<Vec<_>>();
            edits.sort_unstable_by_key(|(index, _)| *index);
            for (index, value) in edits {
                lines.push(format!("edit={index}|{}", escape_state(&value)));
            }
            for cell in sheet.selection.borrow().selection.cells() {
                lines.push(format!("selected={},{}", cell.row, cell.col));
            }
        }
        let history = data.history.borrow();
        for (name, stack) in [("undo", &history.undo), ("redo", &history.redo)] {
            for (batch_index, batch) in stack.iter().enumerate() {
                lines.push(format!("{name}_batch={batch_index}|{}", batch.len()));
                for change in batch {
                    lines.push(format!(
                        "{name}_change={}|{}|{}|{}",
                        change.sheet,
                        change.index,
                        escape_state(&change.before),
                        escape_state(&change.after)
                    ));
                }
            }
        }
        lines.join("\n")
    }

    #[test]
    fn shape_label_and_cell_message_cover_full_dimensions() {
        assert_eq!(shape_label(&[]), "-");
        assert_eq!(shape_label(&[16]), "16");
        assert_eq!(shape_label(&[2, 3, 4]), "2x3x4");

        let sheet = Sheet::new(
            "map",
            &[2, 3, 4],
            &[0.0; 24],
            None,
            CalibrationMetadata::default(),
        )
        .expect("三维表");
        assert_eq!(sheet.shape_label(), "2x3x4");
        assert_eq!(sheet.rows, 6);
        assert_eq!(sheet.width, 4);
        assert_eq!(sheet.cell_count, 24);
        assert_eq!(
            cell_message(&sheet, 5, "应填写有限数值"),
            "map 行 2 列 2（第 6 格）应填写有限数值"
        );
    }

    #[test]
    fn parse_cell_validates_finite_range_and_ascii_bytes() {
        let ranged = CalibrationMetadata::new(false, None, Some(-10.0), Some(10.0));
        assert_eq!(parse_cell(&ranged, " 10 ").expect("上界"), 10.0);
        assert_eq!(parse_cell(&ranged, "-10").expect("下界"), -10.0);
        assert!(
            parse_cell(&ranged, "10.1")
                .expect_err("超上界")
                .contains("超出量程")
        );
        assert!(
            parse_cell(&ranged, "-10.1")
                .expect_err("超下界")
                .contains("超出量程")
        );
        for text in ["NaN", "inf", "abc", ""] {
            assert!(parse_cell(&ranged, text).is_err(), "非法数值: {text:?}");
        }

        let inverted = CalibrationMetadata::new(false, None, Some(10.0), Some(-10.0));
        assert_eq!(
            parse_cell(&inverted, "1000").expect("上下限颠倒视为未声明量程"),
            1000.0
        );
        assert_eq!(inverted.range_label(), "-");

        let ascii = CalibrationMetadata::new(true, None, Some(0.0), Some(255.0));
        for (text, expected) in [("0", 0.0), ("32", 32.0), ("126", 126.0)] {
            assert_eq!(parse_cell(&ascii, text).expect("合法 ASCII 字节"), expected);
        }
        assert!(
            parse_cell(&ascii, "1")
                .expect_err("不可打印字节")
                .contains("可打印 ASCII")
        );
        for text in ["31", "127", "255", "65.5", "256", "-1"] {
            assert!(parse_cell(&ascii, text).is_err(), "非法 ASCII: {text}");
        }
    }

    #[test]
    fn ascii_preview_requires_printable_prefix_and_trailing_zeros() {
        let ascii = CalibrationMetadata::new(true, None, Some(0.0), Some(255.0));
        let values = [79.0, 80.0, 69.0, 78.0, 0.0, 0.0];
        assert_eq!(
            ascii_preview(&ascii, values.len(), |index| values[index].to_string())
                .expect("合法 ASCII"),
            "OPEN"
        );

        let full = [65.0, 66.0, 67.0];
        assert_eq!(
            ascii_preview(&ascii, full.len(), |index| full[index].to_string()).expect("填满无尾零"),
            "ABC"
        );
        assert_eq!(
            ascii_preview(&ascii, 3, |_| "0".to_owned()).expect("全零"),
            ""
        );

        let bad_byte = [65.0, 1.0, 0.0];
        let (index, reason) =
            ascii_preview(&ascii, bad_byte.len(), |index| bad_byte[index].to_string())
                .expect_err("非法字节");
        assert_eq!(index, 1);
        assert!(reason.contains("可打印 ASCII"), "{reason}");

        let bad_padding = [65.0, 0.0, 66.0];
        let (index, reason) = ascii_preview(&ascii, bad_padding.len(), |index| {
            bad_padding[index].to_string()
        })
        .expect_err("尾零后非零");
        assert_eq!(index, 2);
        assert!(reason.contains("尾零之后"), "{reason}");

        let printable_only = CalibrationMetadata::new(true, None, Some(32.0), Some(126.0));
        let padded = [65.0, 0.0];
        let (index, reason) = ascii_preview(&printable_only, padded.len(), |index| {
            padded[index].to_string()
        })
        .expect_err("尾零超出量程");
        assert_eq!(index, 1);
        assert!(reason.contains("超出量程"), "{reason}");
    }

    #[test]
    fn sparse_sheet_keeps_large_map_edits_and_folds_committed_values() {
        let values = (0..4096).map(f64::from).collect::<Vec<_>>();
        let mut staged = values.clone();
        staged[7] = 7000.0;
        staged[4095] = -1.0;
        let metadata = CalibrationMetadata::new(false, Some(vec![0xaa, 0xbb]), None, None);
        let sheet =
            Sheet::new("big_map", &[2, 2048], &values, Some(&staged), metadata).expect("大 Map");
        assert_eq!(sheet.rows, 2);
        assert_eq!(sheet.width, 2048);
        assert_eq!(sheet.cell_count, 4096);
        {
            let edits = sheet.edits.borrow();
            assert_eq!(edits.len(), 2, "只为有差异的格建立覆盖");
            assert_eq!(edits.get(&7).map(String::as_str), Some("7000"));
            assert_eq!(edits.get(&4095).map(String::as_str), Some("-1"));
        }
        assert_eq!(sheet.current_text(0), "0");
        assert_eq!(sheet.current_text(7), "7000");
        assert_eq!(sheet.original_value(7), "7");
        assert!(sheet.has_staged_edits());

        sheet.set_override(7, "7".to_owned());
        assert_eq!(sheet.current_text(7), "7");
        assert_eq!(sheet.edits.borrow().len(), 1, "恢复原值即移除覆盖");
        sheet.set_override(4095, "4095".to_owned());
        assert!(!sheet.has_staged_edits());

        sheet.set_override(10, "10.0".to_owned());
        assert_eq!(sheet.current_text(10), "10.0");
        assert!(!sheet.has_staged_edits(), "文本不同但数值未变不计暂存修改");
        sheet.set_override(10, "11".to_owned());
        sheet.set_override(11, "12".to_owned());
        assert!(sheet.has_staged_edits());
        assert_eq!(sheet.edits.borrow().len(), 2);
        sheet.set_override(sheet.cell_count, "越界".to_owned());
        assert_eq!(sheet.edits.borrow().len(), 2);

        sheet.commit_edits();
        assert_eq!(sheet.original_value(10), "11");
        assert_eq!(sheet.original_value(11), "12");
        assert_eq!(sheet.current_text(4095), "4095");
        assert!(sheet.edits.borrow().is_empty());
        assert!(!sheet.has_staged_edits());

        sheet.set_override(0, "bad".to_owned());
        sheet.commit_edits();
        assert_eq!(sheet.original_value(0), "0", "非法文本不得改写基线");
        assert!(sheet.edits.borrow().is_empty());
    }

    #[test]
    fn ascii_text_fill_converts_selection_to_padded_values() {
        let values = ascii_values_from_text("OK", 4).expect("ASCII 转换");
        assert_eq!(values, [79.0, 75.0, 0.0, 0.0]);
        let metadata = CalibrationMetadata::new(true, None, Some(0.0), Some(255.0));
        let sheet = Sheet::new("label", &[4], &[0.0; 4], None, metadata).expect("ASCII 表");
        for (index, value) in values.into_iter().enumerate() {
            sheet.set_override(index, value.to_string());
        }
        let metadata = sheet.metadata.borrow();
        assert_eq!(
            ascii_preview(&metadata, sheet.cell_count, |index| sheet
                .current_text(index))
            .expect("ASCII 预览"),
            "OK"
        );
        assert_eq!(sheet.current_text(3), "0");
        assert!(ascii_values_from_text("TOO-LONG", 4).is_err());
    }

    #[test]
    fn sheet_new_rejects_mismatched_shape_and_empty_values() {
        assert!(
            Sheet::new(
                "bad",
                &[2, 3],
                &[1.0, 2.0],
                None,
                CalibrationMetadata::default()
            )
            .is_none()
        );
        assert!(Sheet::new("empty", &[0], &[], None, CalibrationMetadata::default()).is_none());
        assert!(
            Sheet::new(
                "zero",
                &[0, 1],
                &[1.0],
                None,
                CalibrationMetadata::default()
            )
            .is_none()
        );
    }

    #[test]
    fn sheet_shape_validation_reports_zero_overflow_mismatch_and_empty() {
        assert_eq!(
            validate_sheet_shape(&[], 3).expect("未声明维度按一维"),
            (1, 3)
        );
        assert_eq!(validate_sheet_shape(&[2, 3], 6).expect("二维"), (2, 3));
        assert!(
            validate_sheet_shape(&[], 0)
                .expect_err("空值")
                .contains("读取值为空")
        );
        assert!(
            validate_sheet_shape(&[0, 2], 2)
                .expect_err("零维度")
                .contains("含 0")
        );
        assert!(
            validate_sheet_shape(&[2, 3], 5)
                .expect_err("维度不一致")
                .contains("不一致")
        );
        assert!(
            validate_sheet_shape(&[u32::MAX, u32::MAX, u32::MAX, 4], 4)
                .expect_err("乘积溢出")
                .contains("溢出")
        );
    }

    #[test]
    fn preview_toggle_matches_shape_and_skips_ascii_sheets() {
        let curve = Sheet::new(
            "curve",
            &[4],
            &[1.0, 2.0, 3.0, 4.0],
            None,
            CalibrationMetadata::default(),
        )
        .expect("Curve 表");
        assert_eq!(
            curve.preview_kind(),
            Some(super::preview::PreviewKind::Curve)
        );
        curve.set_preview_enabled(true);
        assert!(curve.preview_enabled());

        let map = Sheet::new(
            "map",
            &[2, 2],
            &[1.0, 2.0, 3.0, 4.0],
            None,
            CalibrationMetadata::default(),
        )
        .expect("Map 表");
        assert_eq!(
            map.preview_kind(),
            Some(super::preview::PreviewKind::Heatmap)
        );

        let ascii = Sheet::new(
            "label",
            &[4],
            &[65.0, 66.0, 67.0, 0.0],
            None,
            CalibrationMetadata::new(true, None, Some(0.0), Some(255.0)),
        )
        .expect("ASCII 表");
        assert_eq!(ascii.preview_kind(), None);
        ascii.set_preview_enabled(true);
        assert!(!ascii.preview_enabled());
    }

    #[test]
    fn selection_state_covers_rows_columns_ctrl_shift_and_out_of_bounds() {
        let mut state = SelectionState::new(4, 5);
        assert!(state.begin(Cell::new(1, 2), false, false));
        state.finish();
        assert_eq!(selected_cells(&state), [(1, 2)]);

        assert!(state.begin(Cell::new(3, 4), false, false));
        assert!(state.drag_to(Cell::new(2, 3)));
        state.finish();
        assert_eq!(
            selected_cells(&state),
            [(2, 3), (2, 4), (3, 3), (3, 4)],
            "反向拖动按矩形归一"
        );

        assert!(!state.begin(Cell::new(4, 0), false, false));
        assert!(!state.begin(Cell::new(0, 5), false, false));
        assert_eq!(selected_cells(&state).len(), 4);

        assert!(state.begin(Cell::new(1, 1), false, false));
        assert!(!state.drag_to(Cell::new(4, 4)), "越界拖动被拒绝");
        state.finish();
        assert_eq!(
            selected_cells(&state),
            [(1, 1)],
            "越界停在最后有效位置，不改变已有效区域"
        );

        assert!(state.begin(Cell::new(0, 0), true, false));
        state.finish();
        assert_eq!(selected_cells(&state), [(0, 0), (1, 1)]);
        assert!(state.begin(Cell::new(0, 0), true, false));
        state.finish();
        assert_eq!(selected_cells(&state), [(1, 1)], "Ctrl 再次点击切换移除");

        assert!(state.begin(Cell::new(2, 2), false, true));
        state.finish();
        assert_eq!(selected_cells(&state).len(), 9, "Shift 从锚点扩展矩形");

        assert!(state.select_row(1, false, false));
        assert_eq!(
            selected_cells(&state),
            [(1, 0), (1, 1), (1, 2), (1, 3), (1, 4)]
        );
        assert!(state.select_row(1, true, false));
        assert!(
            selected_cells(&state).is_empty(),
            "Ctrl 点击已选整行可切换取消"
        );
        assert!(state.select_row(0, false, false));
        assert!(state.select_row(2, true, false));
        assert_eq!(selected_cells(&state).len(), 10, "Ctrl 追加另一整行");
        assert!(state.select_row(3, false, true));
        assert_eq!(selected_cells(&state).len(), 10, "Shift 扩展相邻行");
        assert!(state.is_selected(Cell::new(2, 0)));
        assert!(state.is_selected(Cell::new(3, 4)));
        assert!(!state.select_row(4, false, false));

        assert!(state.select_col(4, false, false));
        assert_eq!(selected_cells(&state), [(0, 4), (1, 4), (2, 4), (3, 4)]);
        assert!(state.select_col(2, true, false));
        assert_eq!(selected_cells(&state).len(), 8, "Ctrl 追加整列");
        assert!(!state.select_col(5, false, false));

        assert!(state.select_all());
        assert_eq!(selected_cells(&state).len(), 20, "全选覆盖整表");
        assert!(state.clear());
        assert!(selected_cells(&state).is_empty());
        assert!(!state.clear());
    }

    #[test]
    fn filter_matches_name_and_shape_and_tracks_query_normalization() {
        let sheet = Sheet::new(
            "EngineMap",
            &[2, 4],
            &[0.0; 8],
            None,
            CalibrationMetadata::default(),
        )
        .expect("二维表");
        assert!(sheet_metadata_matches(&sheet, ""));
        assert!(sheet_metadata_matches(&sheet, " engine "));
        assert!(sheet_metadata_matches(&sheet, "2X4"));
        assert!(!sheet_metadata_matches(&sheet, "4x2"));

        let mut filter = FilterState::default();
        filter.set_query("  ENGINE  ");
        assert_eq!(filter.query, "engine");
        assert!(!filter.modified_only);
    }

    #[test]
    fn history_is_bounded_and_discard_prunes_sheet_changes() {
        let mut history = GridHistory::default();
        let change = |sheet: usize, index: usize| Change {
            sheet,
            index,
            before: "0".to_owned(),
            after: (index + 1).to_string(),
        };
        for index in 0..(HISTORY_LIMIT + 5) {
            history.record(vec![change(0, index)]);
        }
        assert_eq!(history.undo.len(), HISTORY_LIMIT);
        assert_eq!(history.undo[0][0].index, 5, "最旧批次被移出");

        let mut undone = 0;
        while let Some(batch) = history.take(false) {
            undone += 1;
            history.complete(false, batch);
        }
        assert_eq!(undone, HISTORY_LIMIT);
        assert!(history.undo.is_empty());
        assert_eq!(history.redo.len(), HISTORY_LIMIT);
        assert!(history.take(false).is_none(), "撤销不越界");

        let mut redone = 0;
        while let Some(batch) = history.take(true) {
            redone += 1;
            history.complete(true, batch);
        }
        assert_eq!(redone, HISTORY_LIMIT);
        assert!(history.redo.is_empty());
        assert_eq!(history.undo.len(), HISTORY_LIMIT);
        assert!(history.take(true).is_none(), "重做不越界");

        let batch = history.take(false).expect("可撤销批次");
        history.complete(false, batch);
        assert_eq!(history.redo.len(), 1);
        history.record(vec![change(1, 0)]);
        assert!(history.redo.is_empty(), "新操作清空重做栈");

        history.record(vec![change(0, 1), change(1, 1)]);
        history.discard_sheet(1);
        assert!(
            history
                .undo
                .iter()
                .flatten()
                .all(|change| change.sheet == 0)
        );

        let batch = history.take(false).expect("可撤销批次");
        let remaining = history.undo.len();
        history.restore(false, batch);
        assert_eq!(history.undo.len(), remaining + 1, "冲突时可恢复原批次");
        history.clear();
        assert!(history.undo.is_empty() && history.redo.is_empty());
    }

    #[test]
    fn multi_sheet_selection_and_discard_keep_original_values_untouched() {
        let curve = Sheet::new(
            "curve",
            &[4],
            &[1.0, 2.0, 3.0, 4.0],
            Some(&[1.0, 9.0, 3.0, 4.0]),
            CalibrationMetadata::default(),
        )
        .expect("Curve 表");
        let map = Sheet::new(
            "map",
            &[2, 2],
            &[10.0, 20.0, 30.0, 40.0],
            Some(&[10.0, 25.0, 30.0, 41.0]),
            CalibrationMetadata::default(),
        )
        .expect("Map 表");
        let data = data_with(vec![curve, map]);

        data.sheets[0]
            .selection
            .borrow_mut()
            .select_row(0, false, false);
        data.sheets[1]
            .selection
            .borrow_mut()
            .select_col(1, false, false);
        assert_eq!(data.selected_sheet_count(), 2);
        assert_eq!(data.selected_count(), 6);
        assert_eq!(
            data.selected_targets().expect("跨表选区"),
            [(0, 0), (0, 1), (0, 2), (0, 3), (1, 1), (1, 3)]
        );
        assert_eq!(data.sheets[0].original_value(1), "2");
        assert_eq!(data.sheets[0].current_text(1), "9");
        assert_eq!(data.sheets[1].original_value(1), "20");
        assert_eq!(data.sheets[1].current_text(1), "25");
        assert_eq!(
            data.sheets[1].edits.borrow().len(),
            2,
            "选择只改变选区，不触发编辑或写入"
        );

        data.sheets[0].clear_edits();
        assert_eq!(data.sheets[0].original_value(1), "2");
        assert_eq!(data.sheets[0].current_text(1), "2");
        assert!(!data.sheets[0].has_staged_edits());
        assert_eq!(data.sheets[1].current_text(1), "25");
    }

    #[test]
    fn grid_state_serialization_tracks_drafts_history_and_filter() {
        let curve = Sheet::new(
            "curve",
            &[4],
            &[1.0, 2.0, 3.0, 4.0],
            Some(&[1.0, 9.0, 3.0, 4.0]),
            CalibrationMetadata::default(),
        )
        .expect("Curve 表");
        let map = Sheet::new(
            "map",
            &[2, 2],
            &[10.0, 20.0, 30.0, 40.0],
            Some(&[10.0, 20.0, 30.0, 41.0]),
            CalibrationMetadata::default(),
        )
        .expect("Map 表");
        let data = data_with(vec![curve, map]);
        data.sheets[0]
            .selection
            .borrow_mut()
            .select_row(0, false, false);
        data.sheets[1]
            .selection
            .borrow_mut()
            .select_col(1, false, false);
        *data.active_sheet.borrow_mut() = Some(1);
        *data.active_cell.borrow_mut() = Some(Cell::new(1, 1));
        data.filter.borrow_mut().set_query(" Map ");
        data.filter.borrow_mut().modified_only = true;
        data.show_diff.set(true);
        data.history.borrow_mut().record(vec![Change {
            sheet: 0,
            index: 1,
            before: "2".to_owned(),
            after: "9".to_owned(),
        }]);

        let encoded = serialize_grid(&data);
        assert!(encoded.contains("active_sheet=Some(1)"), "{encoded}");
        assert!(encoded.contains("active_cell=Some((1, 1))"), "{encoded}");
        assert!(encoded.contains("show_diff=true"), "{encoded}");
        assert!(encoded.contains("filter=map|true"), "{encoded}");
        assert!(encoded.contains("sheet=0|curve|4|1|4|4|false"), "{encoded}");
        assert!(encoded.contains("edit=1|9"), "{encoded}");
        assert!(encoded.contains("selected=0,0"), "{encoded}");
        assert!(encoded.contains("selected=1,1"), "{encoded}");
        assert!(encoded.contains("undo_batch=0|1"), "{encoded}");
        assert!(encoded.contains("undo_change=0|1|2|9"), "{encoded}");
        assert_eq!(encoded, serialize_grid(&data), "序列化文本确定且可复核");

        data.sheets[0].clear_edits();
        data.history.borrow_mut().discard_sheet(0);
        let cleared = serialize_grid(&data);
        assert!(!cleared.contains("edit=1|9"), "{cleared}");
        assert!(!cleared.contains("undo_batch"), "{cleared}");
        assert_eq!(data.sheets[0].original_value(1), "2");
    }

    #[test]
    fn parse_table_validates_shape_and_locates_invalid_cells() {
        let table = parse_table("1\t2\n3\t4\n").expect("合法表格");
        assert_eq!(
            table,
            vec![
                vec!["1".to_owned(), "2".to_owned()],
                vec!["3".to_owned(), "4".to_owned()]
            ]
        );

        let ragged = parse_table("1\t2\n3").expect_err("列数不一致");
        assert_eq!(ragged.offset, Some((1, 1)));
        assert!(ragged.message.contains("应为 2 列"), "{}", ragged.message);

        let empty = parse_table("1\t\n").expect_err("空单元格");
        assert_eq!(empty.offset, Some((0, 1)));
        assert!(empty.message.contains("为空"), "{}", empty.message);

        let non_numeric = parse_table("1\tabc").expect_err("非数值");
        assert_eq!(non_numeric.offset, Some((0, 1)));
        assert!(
            non_numeric.message.contains("不是数值"),
            "{}",
            non_numeric.message
        );

        let non_finite = parse_table("1\tNaN").expect_err("非有限数值");
        assert_eq!(non_finite.offset, Some((0, 1)));
        assert!(
            non_finite.message.contains("不是有限数值"),
            "{}",
            non_finite.message
        );
    }

    #[test]
    fn header_detail_shows_shape_range_raw_hex_and_ascii_preview() {
        let metadata =
            CalibrationMetadata::new(true, Some(b"OPEN\0".to_vec()), Some(0.0), Some(255.0));
        let sheet = Sheet::new(
            "label",
            &[5],
            &[79.0, 80.0, 69.0, 78.0, 0.0],
            None,
            metadata,
        )
        .expect("ASCII 表");
        let ok: Result<String, (usize, String)> = Ok("OPEN".to_owned());
        let detail = sheet.header_detail(Some(&ok));
        assert!(detail.contains("完整维度 5"), "{detail}");
        assert!(detail.contains("维度校验通过"), "{detail}");
        assert!(detail.contains("量程 [0, 255]"), "{detail}");
        assert!(detail.contains("原始 4f 50 45 4e 00"), "{detail}");
        assert!(detail.contains("ASCII 文本 \"OPEN\""), "{detail}");

        let invalid: Result<String, (usize, String)> = Err((2, "0x01 不是可打印 ASCII".to_owned()));
        let detail = sheet.header_detail(Some(&invalid));
        assert!(
            detail.contains("ASCII 无效（第 3 格：0x01 不是可打印 ASCII）"),
            "{detail}"
        );

        sheet.metadata.borrow_mut().clear_raw();
        let detail = sheet.header_detail(None);
        assert!(detail.contains("完整维度 5"), "{detail}");
        assert!(detail.contains("量程 [0, 255]"), "{detail}");
        assert!(detail.contains("原始 -"), "{detail}");
        assert!(!detail.contains("ASCII"), "{detail}");

        let plain = Sheet::new("plain", &[1], &[1.0], None, CalibrationMetadata::default())
            .expect("普通表");
        let detail = plain.header_detail(None);
        assert_eq!(
            detail,
            "完整维度 1（1 行 × 1 列，共 1 格，维度校验通过） ｜ 单位 - ｜ 量程 - ｜ 原始 -"
        );
    }

    #[test]
    fn assist_cell_selection_is_bounded_deduplicated_and_rejects_invalid_input() {
        use super::{ASSIST_SELECTION_LIMIT, validate_assist_cells};

        assert!(validate_assist_cells(4, 5, &[]).is_err());
        assert!(validate_assist_cells(4, 5, &[(4, 0)]).is_err());
        assert!(validate_assist_cells(4, 5, &[(0, 5)]).is_err());

        let cells =
            validate_assist_cells(4, 5, &[(1, 2), (0, 0), (1, 2)]).expect("有效且重复坐标应规范化");
        assert_eq!(
            cells,
            [Cell::new(1, 2), Cell::new(0, 0)],
            "保持用户给定次序并去重"
        );

        let maximum = (0..ASSIST_SELECTION_LIMIT)
            .map(|index| (index / 16, index % 16))
            .collect::<Vec<_>>();
        assert_eq!(
            validate_assist_cells(16, 16, &maximum).unwrap().len(),
            ASSIST_SELECTION_LIMIT
        );
        let over_limit = (0..=ASSIST_SELECTION_LIMIT)
            .map(|index| (index / 16, index % 16))
            .collect::<Vec<_>>();
        assert!(
            validate_assist_cells(1, 1, &over_limit)
                .expect_err("超过上限应拒绝")
                .contains("最多选择")
        );
    }

    #[test]
    fn assist_cell_selection_keeps_sparse_cells_without_expanding_a_rectangle() {
        use super::validate_assist_cells;

        let cells = validate_assist_cells(5, 5, &[(0, 0), (4, 4)]).expect("有效格");
        let mut state = SelectionState::new(5, 5);
        state.select_cells(&cells);
        assert_eq!(selected_cells(&state), [(0, 0), (4, 4)]);
    }
}
