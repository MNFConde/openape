use std::{cell::RefCell, rc::Rc};

use gpui::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    *,
};

use super::{CalibrationPage, layout};

#[derive(Clone, Default)]
pub(super) struct State(Rc<RefCell<Inner>>);

#[derive(Default)]
struct Inner {
    window: Option<AnyWindowHandle>,
    opening: bool,
    placement: layout::NativePlacement,
}

impl State {
    pub fn begin_open(&self) -> bool {
        let mut inner = self.0.borrow_mut();
        if inner.window.is_some() || inner.opening {
            return false;
        }
        inner.opening = true;
        true
    }

    pub fn opened(&self, window: &Window) {
        let mut inner = self.0.borrow_mut();
        inner.window = Some(window.window_handle());
        inner.opening = false;
    }

    pub fn open_failed(&self) {
        let mut inner = self.0.borrow_mut();
        if inner.window.is_none() {
            inner.opening = false;
        }
    }

    pub fn activate(&self, cx: &mut App) -> bool {
        let Some(window) = self.0.borrow().window else {
            return false;
        };
        if window
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            return true;
        }
        self.0.borrow_mut().window = None;
        false
    }

    pub fn matches_window(&self, id: WindowId) -> bool {
        self.0
            .borrow()
            .window
            .is_some_and(|window| window.window_id() == id)
    }

    pub fn mark_closed(&self, id: WindowId) -> bool {
        let mut inner = self.0.borrow_mut();
        if inner.window.is_some_and(|window| window.window_id() == id) {
            inner.window = None;
            true
        } else {
            false
        }
    }

    pub fn placement(&self) -> layout::NativePlacement {
        self.0.borrow().placement.clone()
    }

    pub fn restore_placement(&self, placement: layout::NativePlacement) {
        let mut inner = self.0.borrow_mut();
        if inner.window.is_none() && !inner.opening {
            inner.placement = placement;
        }
    }

    fn record(&self, window: &Window, cx: &App) {
        let rect = layout::FloatRect::from_bounds(window.bounds());
        let displays = layout::display_areas(cx);
        let display = layout::display_for_rect(rect, &displays).map(|display| display.key.clone());
        self.0.borrow_mut().placement = layout::NativePlacement {
            display,
            rect: Some(rect),
        };
    }
}

pub(super) struct NativeCalibrationWindow {
    page: Entity<CalibrationPage>,
    _bounds: Subscription,
    _display: Subscription,
}

impl NativeCalibrationWindow {
    pub fn new(
        page: Entity<CalibrationPage>,
        state: State,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        state.opened(window);
        state.record(window, cx);
        let bounds_state = state.clone();
        let bounds = cx.observe_window_bounds(window, move |_, window, cx| {
            bounds_state.record(window, cx);
        });
        let display_state = state;
        let display = cx.observe_window_display(window, move |_, window, cx| {
            display_state.record(window, cx);
        });
        Self {
            page,
            _bounds: bounds,
            _display: display,
        }
    }
}

impl Render for NativeCalibrationWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                h_flex()
                    .h(px(36.))
                    .flex_none()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("标定 · 独立窗口"),
                    )
                    .child(
                        Button::new("calibration-native-dock")
                            .xsmall()
                            .ghost()
                            .label("停靠")
                            .on_click(cx.listener(|_, _, window, _| {
                                window.remove_window();
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.page.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::{State, layout};

    #[test]
    fn saved_placement_is_available_before_the_native_window_opens() {
        let state = State::default();
        let placement = layout::NativePlacement {
            display: Some("secondary".into()),
            rect: Some(layout::FloatRect {
                x: 2_100.,
                y: 140.,
                width: 900.,
                height: 700.,
            }),
        };
        state.restore_placement(placement.clone());
        assert_eq!(state.placement(), placement);
    }
}
