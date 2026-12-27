//! 小型曲线及二维表逐格编辑。较大批次保留完整文本，避免一次创建数千输入控件。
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
use std::{cell::RefCell, rc::Rc};

pub(super) struct Grid {
    data: Rc<GridData>,
    fill: Entity<InputState>,
    selection_background: Hsla,
    selection_border: Hsla,
}

struct GridData {
    sheets: Vec<Sheet>,
    notice: RefCell<String>,
    active_sheet: RefCell<Option<usize>>,
}

struct Sheet {
    name: String,
    rows: usize,
    width: usize,
    cells: Vec<Entity<InputState>>,
    selection: Rc<RefCell<SelectionState>>,
}

struct SelectionState {
    selection: Selection,
    dragging: bool,
    focus: Option<Cell>,
}

impl SelectionState {
    fn new(rows: usize, cols: usize) -> Self {
        Self {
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

    fn is_selected(&self, cell: Cell) -> bool {
        self.selection.is_selected(cell)
    }

    fn has_selection(&self) -> bool {
        self.selection.cells().next().is_some()
    }
}

impl Sheet {
    fn has_selection(&self) -> bool {
        self.selection.borrow().has_selection()
    }
}

impl GridData {
    fn set_notice(&self, message: impl Into<String>) {
        *self.notice.borrow_mut() = message.into();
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
                        format!("{} 的单元格 [{},{}] 越界", sheet.name, cell.row, cell.col)
                    })?;
                targets.push((sheet_index, index));
            }
        }
        if targets.is_empty() {
            return Err("请先选择要填充的单元格".into());
        }
        let count = targets.len();
        for (sheet_index, index) in targets {
            let cell = self.sheets[sheet_index].cells[index].clone();
            cell.update(cx, |input, cx| input.set_value(value.clone(), window, cx));
        }
        Ok(count)
    }

    fn paste_table(
        &self,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<(usize, usize, usize), String> {
        let table = parse_table(text)?;
        let sheet_index = self.paste_sheet()?;
        let sheet = &self.sheets[sheet_index];
        let selected = sheet
            .selection
            .borrow()
            .selection
            .cells()
            .collect::<Vec<_>>();
        let (Some(&first), Some(&last)) = (selected.first(), selected.last()) else {
            return Err("请先选择粘贴目标单元格".into());
        };
        let rect = CellRect::between(first, last);
        if !rect.cells().eq(selected.iter().copied()) {
            return Err("表格粘贴需要连续的矩形选区".into());
        }
        let selected_rows = last.row - first.row + 1;
        let selected_cols = last.col - first.col + 1;
        let table_rows = table.len();
        let Some(first_row) = table.first() else {
            return Err("粘贴内容为空".into());
        };
        let table_cols = first_row.len();
        if selected.len() > 1 && (table_rows != selected_rows || table_cols != selected_cols) {
            return Err(format!(
                "粘贴表格为 {table_rows} 行 × {table_cols} 列，与选区 {selected_rows} 行 × {selected_cols} 列不一致"
            ));
        }
        let Some(end_row) = first.row.checked_add(table_rows) else {
            return Err("粘贴行范围溢出".into());
        };
        let Some(end_col) = first.col.checked_add(table_cols) else {
            return Err("粘贴列范围溢出".into());
        };
        if end_row > sheet.rows || end_col > sheet.width {
            return Err(format!(
                "粘贴区域超出 {} 的 {} 行 × {} 列范围",
                sheet.name, sheet.rows, sheet.width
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
                    .ok_or_else(|| format!("粘贴坐标 [{row},{col}] 越界"))?;
                updates.push((index, value.clone()));
            }
        }
        for (index, value) in &updates {
            sheet.cells[*index].update(cx, |input, cx| {
                input.set_value(value.clone(), window, cx);
            });
        }
        Ok((table_rows, table_cols, updates.len()))
    }
}

fn parse_table(text: &str) -> Result<Vec<Vec<String>>, String> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let body = normalized.strip_suffix('\n').unwrap_or(&normalized);
    if body.is_empty() {
        return Err("粘贴内容为空".into());
    }
    let mut table = Vec::new();
    let mut expected_cols: Option<usize> = None;
    for (row_index, line) in body.split('\n').enumerate() {
        let raw_cells = line.split('\t').collect::<Vec<_>>();
        let cols = raw_cells.len();
        if let Some(expected) = expected_cols
            && cols != expected
        {
            return Err(format!(
                "粘贴表格第 {} 行有 {} 列，应为 {} 列",
                row_index + 1,
                cols,
                expected
            ));
        }
        if expected_cols.is_none() {
            expected_cols = Some(cols);
        }
        let mut row = Vec::with_capacity(cols);
        for (col_index, raw) in raw_cells.into_iter().enumerate() {
            let value = raw.trim();
            if value.is_empty() {
                return Err(format!(
                    "粘贴表格第 {} 行第 {} 列为空",
                    row_index + 1,
                    col_index + 1
                ));
            }
            let Ok(number) = value.parse::<f64>() else {
                return Err(format!(
                    "粘贴表格第 {} 行第 {} 列不是数值：{}",
                    row_index + 1,
                    col_index + 1,
                    value
                ));
            };
            if !number.is_finite() {
                return Err(format!(
                    "粘贴表格第 {} 行第 {} 列不是有限数值：{}",
                    row_index + 1,
                    col_index + 1,
                    value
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
        if items.iter().all(|(_, shape, _)| shape.is_empty())
            || items
                .iter()
                .map(|(_, _, values)| values.len())
                .sum::<usize>()
                > 256
        {
            return None;
        }
        let theme = cx.theme();
        let selection_background = theme.selection;
        let selection_border = theme.selection.alpha(0.9);
        let fill = cx.new(|cx| InputState::new(window, cx).placeholder("批量填值"));
        let mut sheets = Vec::new();
        for (name, shape, values) in items {
            let width = match shape {
                [x, y] if (*x as usize).checked_mul(*y as usize) == Some(values.len()) => {
                    *x as usize
                }
                [] | [_] => values.len(),
                _ => return None,
            };
            if width == 0 {
                return None;
            }
            let rows = values.len() / width;
            let cells = values
                .iter()
                .map(|v| cx.new(|cx| InputState::new(window, cx).default_value(v.to_string())))
                .collect();
            sheets.push(Sheet {
                name: name.into(),
                rows,
                width,
                cells,
                selection: Rc::new(RefCell::new(SelectionState::new(rows, width))),
            });
        }
        Some(Self {
            data: Rc::new(GridData {
                sheets,
                notice: RefCell::new(String::new()),
                active_sheet: RefCell::new(None),
            }),
            fill,
            selection_background,
            selection_border,
        })
    }

    pub fn text(&self, cx: &App) -> Result<String, String> {
        let mut lines = Vec::new();
        for sheet in &self.data.sheets {
            let mut values = Vec::new();
            for (i, cell) in sheet.cells.iter().enumerate() {
                let value = cell.read(cx).value();
                if value.trim().parse::<f64>().is_err() {
                    return Err(format!("{} 第 {} 格应填写一个数值", sheet.name, i + 1));
                }
                values.push(value.trim().to_owned());
            }
            lines.push(format!("{} = {}", sheet.name, values.join(" ")));
        }
        Ok(lines.join("\n"))
    }

    pub fn view(&self) -> AnyElement {
        let notice = self.data.notice.borrow().clone();
        let fill_data = self.data.clone();
        let fill_input = self.fill.clone();
        let paste_data = self.data.clone();
        let toolbar = h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(120.))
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
            .child(div().text_sm().child(notice));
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
            .h(px(136.))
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
            grid = grid.child(div().child(sheet.name.clone()));
            for (r, row) in sheet.cells.chunks(sheet.width).enumerate() {
                let mut line = h_flex().gap_1();
                for (c, cell) in row.iter().enumerate() {
                    let coord = Cell::new(r, c);
                    let label = format!("{} [{r},{c}]", sheet.name);
                    let selected = sheet.selection.borrow().is_selected(coord);
                    let mut input = Input::new(cell).aria_label(label);
                    if selected {
                        input = input
                            .bg(self.selection_background)
                            .border_color(self.selection_border);
                    }
                    let down = sheet.selection.clone();
                    let moving = sheet.selection.clone();
                    let up = sheet.selection.clone();
                    let active = self.data.clone();
                    line = line.child(
                        div()
                            .w(px(120.))
                            .flex_none()
                            .on_mouse_down(MouseButton::Left, move |event, window, _| {
                                *active.active_sheet.borrow_mut() = Some(sheet_index);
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
