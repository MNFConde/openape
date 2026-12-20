use super::Workspace;
use gpui::{
    component::{ActiveTheme as _, h_flex, v_flex},
    *,
};

fn columns(name: String, raw: String, physical: String) -> impl IntoElement {
    let number = |value: String| {
        div()
            .w(px(100.))
            .flex_none()
            .text_right()
            .truncate()
            .child(value)
    };
    h_flex()
        .w_full()
        .gap_3()
        .px_2()
        .text_sm()
        .child(div().flex_1().min_w_0().truncate().child(name))
        .child(number(raw))
        .child(number(physical))
}

pub(super) fn panel(view: Entity<Workspace>, rows: usize) -> impl IntoElement {
    v_flex()
        .w(px(460.))
        .h_full()
        .gap_2()
        .child(columns("信号".into(), "原始值".into(), "物理值".into()))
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
                                .w_full()
                                .h(px(34.))
                                .rounded_md()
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
                                .child(columns(
                                    id.to_owned(),
                                    point.raw.to_string(),
                                    format!("{:.4}", point.value),
                                )),
                        )
                    })
                    .collect()
            })
            .flex_1()
            .min_h_0(),
        )
}
