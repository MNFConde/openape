//! 只有本机明确邀请才可开启 AI。状态核对和急停复位不经过此入口。
use super::*;
impl Workspace {
    pub(super) fn prepare_invitation(&mut self, cx: &mut Context<Self>) -> bool {
        if self.block_invite() {
            self.assist.label = "流程闭锁 · 请先人工核查或复位".into();
            cx.notify();
            return false;
        }
        if self.assist.reading {
            return false;
        }
        let panel = &mut self.assist;
        if panel.waiting.is_some() || panel.pending.is_some() || panel.stop.is_some() {
            return false;
        }
        panel.history_snapshot = None;
        panel.recording = None;
        panel.control = None;
        panel.view_snapshot = None;
        panel.marker_context = None;
        panel.report = None;
        panel.analysis = None;
        panel.export = None;
        panel.layout_export = None;
        panel.binding_preview = None;
        panel.selection = None;
        panel.layout = None;
        panel.calibration = None;
        let now = now_ms();
        if let Err(error) = panel.sync(now) {
            panel.label = format!("未开放 · {error}");
            cx.notify();
            return false;
        }
        // 「允许一次请求」是人工明确授权入口。连接、重同步和重启监视本身绝不
        // 恢复 AI 授权；接管、急停和核对后的旧授权仍须由本次人工操作解除。
        if !panel.safety.ai_allowed()
            && let Err(error) = panel.safety.authorize_ai(&human(), now)
        {
            panel.label = format!("未授权 · {error}");
            cx.notify();
            return false;
        }
        true
    }

    pub(super) fn bind_invitation(&mut self, cx: &mut Context<Self>) -> u64 {
        let panel = &mut self.assist;
        let mut restart = self.model.read(cx).restart.clone();
        restart.borrow_and_update();
        panel.restart = Some(restart.clone());
        panel.generation += 1;
        let id = panel.generation;
        // 一次邀请只绑定一个 daemon 实例。即便还没有点确认，重启也必须使旧邀请失效。
        panel.restart_guard = Some(cx.spawn(async move |this, cx| {
            let _ = restart.changed().await;
            let _ = this.update(cx, |view, cx| {
                let panel = &mut view.assist;
                if panel.generation != id {
                    return;
                }
                panel.safety.disconnect(now_ms());
                if let Some(task) = panel.waiting.take() {
                    task.abort();
                }
                if let Some(intent) = panel.pending.take() {
                    tokio::spawn(async move {
                        let _ = intent.reject().await;
                    });
                }
                panel.restart = None;
                panel.layout = None;
                panel.selection = None;
                panel.calibration = None;
                panel.export = None;
                panel.layout_export = None;
                panel.binding_preview = None;
                panel.descriptor_probe = None;
                panel.report = None;
                panel.analysis = None;
                if let Some(stop) = panel.stop.as_mut() {
                    if let Some(tx) = stop.take() {
                        let _ = tx.send(());
                    }
                    panel.label = "连接变更，等待在途结果，禁止重发".into();
                } else {
                    panel.generation += 1;
                    panel.label = "连接变更，旧授权失效，请重新核对".into();
                }
                cx.notify();
            });
        }));
        id
    }
}
