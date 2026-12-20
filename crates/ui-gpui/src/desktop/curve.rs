use gpui::{
    component::{chart::LineChart, v_flex},
    *,
};
use openape_workbench::Workbench;

pub(super) fn panel(data: &Workbench, selected: usize) -> impl IntoElement {
    let panel = v_flex().flex_1().min_w_0().h_full().gap_3();
    let Some((id, latest)) = data.table().row(selected) else {
        return panel
            .items_center()
            .justify_center()
            .child("等待 CAN 信号")
            .child("请在本机 daemon 装载 DBC 并启动采集");
    };
    let points = data
        .curve(id)
        .into_iter()
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    let panel = panel.child(id.to_owned()).child(format!(
        "原始值 {}    ·    物理值 {:.4}    ·    {} µs",
        latest.raw, latest.value, latest.time_us
    ));
    if points.len() < 2 {
        return panel.child("等待更多采样点");
    }
    let chart = LineChart::new(points)
        .id("history")
        .x(|p: &openape_workbench::Point| p.time_us.to_string())
        .y(|p: &openape_workbench::Point| p.value as f32)
        .linear()
        .stroke(rgb(0x3182ce))
        .grid(true)
        .x_axis(false)
        .appear(false);
    panel
        .child(div().flex_1().min_h_0().child(chart))
        .child("最近 1024 点 · 横轴按采样顺序排列")
}
