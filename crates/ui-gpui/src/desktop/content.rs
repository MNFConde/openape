//! 工作台主体布局，沿用工具栏读取的同一组停靠与图表可见状态。
use super::*;
use gpui::component::button::Button;

impl Workspace {
    pub(super) fn workspace_content(
        &self,
        chart_hidden: bool,
        calibration_floating: bool,
        calibration_native: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        if self.version.open {
            return self.version_panel(cx);
        }
        let body = self.workbench_body(chart_hidden, calibration_floating, calibration_native, cx);
        if self.view != WorkspaceView::Calibration && self.version.desk.review().is_none() {
            return body;
        }
        v_flex()
            .size_full()
            .child(self.version_bar(cx))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn workbench_body(
        &self,
        chart_hidden: bool,
        calibration_floating: bool,
        calibration_native: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        if self.view == WorkspaceView::Calibration {
            if calibration_native {
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child("标定编辑器已在独立窗口打开")
                    .child(
                        Button::new("calibration-native-focus")
                            .label("定位独立标定窗口")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.native_window.activate(cx);
                            })),
                    )
                    .into_any_element()
            } else {
                self.calibration.clone().into_any_element()
            }
        } else if chart_hidden {
            let below = match self.view {
                WorkspaceView::Mixed if !calibration_floating && !calibration_native => h_flex()
                    .size_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.selection.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.calibration.clone()),
                    )
                    .into_any_element(),
                _ => self.selection.clone().into_any_element(),
            };
            v_flex()
                .size_full()
                .min_h_0()
                .child(
                    div()
                        .flex_none()
                        .w_full()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(self.curve.clone()),
                )
                .child(div().flex_1().min_h_0().child(below))
                .into_any_element()
        } else if self.chart_focus && self.view == WorkspaceView::Observation {
            self.curve.clone().into_any_element()
        } else {
            self.area.clone().into_any_element()
        }
    }
}
