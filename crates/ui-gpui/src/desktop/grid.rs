//! 小型曲线及二维表逐格编辑。较大批次保留完整文本，避免一次创建数千输入控件。
use gpui::{
    component::{
        h_flex,
        input::{Input, InputState},
        v_flex,
    },
    *,
};
use openape_desktop_source::editor::Editor;

pub(super) struct Grid(Vec<Sheet>);

struct Sheet {
    name: String,
    width: usize,
    cells: Vec<Entity<InputState>>,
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
            let cells = values
                .iter()
                .map(|v| cx.new(|cx| InputState::new(window, cx).default_value(v.to_string())))
                .collect();
            sheets.push(Sheet {
                name: name.into(),
                width,
                cells,
            });
        }
        Some(Self(sheets))
    }

    pub fn text(&self, cx: &App) -> Result<String, String> {
        let mut lines = Vec::new();
        for sheet in &self.0 {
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
        let mut grid = v_flex()
            .id("values-grid")
            .h(px(136.))
            .overflow_scroll()
            .gap_1();
        for sheet in &self.0 {
            grid = grid.child(div().child(sheet.name.clone()));
            for (r, row) in sheet.cells.chunks(sheet.width).enumerate() {
                let mut line = h_flex().gap_1();
                for (c, cell) in row.iter().enumerate() {
                    let label = format!("{} [{r},{c}]", sheet.name);
                    line = line.child(
                        div()
                            .w(px(120.))
                            .flex_none()
                            .child(Input::new(cell).aria_label(label)),
                    );
                }
                grid = grid.child(line.flex_none());
            }
        }
        grid.into_any_element()
    }
}
