use super::Workspace;
use gpui::{
    component::{ActiveTheme as _, h_flex, v_flex},
    *,
};

pub(super) fn panel(view: Entity<Workspace>, rows: usize) -> impl IntoElement {
    v_flex()
        .w(px(420.))
        .h_full()
        .gap_2()
        .child(
            h_flex()
                .justify_between()
                .child("信号")
                .child("原始值   /   物理值"),
        )
        .child(
            uniform_list("measurements", rows, move |range, _, cx| {
                let state = view.read(cx);
                let table = state.data.table();
                range
                    .filter_map(|i| {
                        let (id, point) = table.row(i)?;
                        let owner = view.downgrade();
                        Some(
                            h_flex()
                                .id(("signal", i))
                                .h(px(34.))
                                .px_2()
                                .rounded_md()
                                .justify_between()
                                .bg(if i == state.selected {
                                    cx.theme().accent
                                } else {
                                    cx.theme().background
                                })
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    let _ = owner.update(cx, |state, cx| {
                                        state.selected = i;
                                        cx.notify();
                                    });
                                })
                                .child(div().flex_1().truncate().child(id.to_owned()))
                                .child(format!("{}   /   {:.4}", point.raw, point.value)),
                        )
                    })
                    .collect()
            })
            .flex_1()
            .min_h_0(),
        )
}
