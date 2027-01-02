//! 全局快捷键沿用当前工作台的权限和焦点检查。
use super::*;

impl Workspace {
    pub(super) fn observe_shortcuts(
        recording: Entity<WorkspaceModel>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.observe_keystrokes(move |workspace, event, window, cx| {
            let Some(shortcut) = global_shortcut(&event.keystroke) else {
                return;
            };
            let allowed = {
                let model = recording.read(cx);
                match shortcut.scope(model.playback.is_some()) {
                    // F6 与按钮走相同的选量通道检查，不能用 A 的持锁状态拦截仅 B 的录制。
                    AccessScope::Device => !model.recording_blocked(cx),
                    scope => model.access.allows(scope),
                }
            };
            if !allowed {
                return;
            }
            match shortcut {
                GlobalShortcut::CaptureWindow => {
                    recording.update(cx, |model, cx| model.capture_window(cx));
                }
                GlobalShortcut::OpenEditor => workspace.show_editor_dialog(window, cx),
                GlobalShortcut::PreviousPage | GlobalShortcut::NextPage => {
                    if !window.has_focused_input(cx) && !window.has_active_dialog(cx) {
                        let offset = if matches!(shortcut, GlobalShortcut::PreviousPage) {
                            -1
                        } else {
                            1
                        };
                        workspace
                            .model
                            .update(cx, |model, cx| model.cycle_page(offset, cx));
                    }
                }
                GlobalShortcut::OpenPages => {
                    if !window.has_focused_input(cx) {
                        pagination::Pages::show(workspace.pages.clone(), window, cx);
                    }
                }
            }
        })
    }
}
