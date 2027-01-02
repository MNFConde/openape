//! 只在本流程中识别持有人的完整会话号。普通设备入口继续拒绝 Held。
use super::*;
use openape_desktop_source::editor::{Action, Editor, EditorError};
use std::time::Instant;

pub(super) struct Ready {
    pub(super) prepared: Prepared,
    pub(super) editor: Editor,
    pub(super) environment: String,
}

pub(super) struct Permit {
    owner: String,
    until: Instant,
}

impl Permit {
    fn observe(editor: &Editor) -> Option<Self> {
        let now = Instant::now();
        let (owner, ms) = editor.workflow_observation()?;
        Some(Self {
            owner: owner.to_owned(),
            until: now.checked_add(Duration::from_millis(ms))?,
        })
    }
    pub(super) fn expired(&self) -> bool {
        Instant::now() >= self.until
    }
    fn matches(&self, access: &Access) -> bool {
        !self.expired()
            && matches!(access,Access::Held(owner, seconds) if owner == &self.owner && *seconds>0)
    }
}

impl Panel {
    pub(super) fn permits(&self, access: &Access) -> bool {
        match self.permit.as_ref() {
            Some(permit) => permit.matches(access),
            None => *access == Access::Free,
        }
    }
    pub(super) fn remaining(&self) -> Option<u64> {
        self.permit.as_ref().map(|permit| {
            let left = permit.until.saturating_duration_since(Instant::now());
            left.as_secs() + u64::from(left.subsec_nanos() != 0)
        })
    }
}

pub(super) fn stop_message(reason: Stop) -> &'static str {
    match reason {
        Stop::Timeout => "流程授权已到期，请重新申请，禁止自动重试",
        Stop::Takeover => "已请求人工接管，停止后续写入",
        Stop::Denied => "已撤销本次授权",
        Stop::Disconnected => "交互会话变化或连接中断，停止后续写入",
        _ => "预检条件变化，请核对后重新授权",
    }
}

enum PreparationError {
    Acquire(EditorError),
    Preflight(String),
}
impl std::fmt::Display for PreparationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Acquire(e) => write!(f, "双租约申请失败，请核对持有人 · {e}"),
            Self::Preflight(message) => f.write_str(message),
        }
    }
}

async fn prepare(
    editor: &mut Editor,
    port: u16,
    dir: PathBuf,
    template: Template,
) -> Result<(Prepared, Permit), PreparationError> {
    editor
        .acquire_workflow()
        .await
        .map_err(PreparationError::Acquire)?;
    let checked = async {
        editor
            .run_detailed(Action::Read(template.symbol.clone()))
            .await
            .map_err(|e| format!("模板基线读取失败 · {e}"))?;
        let actual = editor
            .draft(&template.symbol)
            .and_then(|(shape, values)| match values {
                [v] if shape.is_empty() => Some(*v),
                _ => None,
            })
            .ok_or("模板目标不是可写标量")?;
        if actual != template.expected {
            return Err(format!(
                "{} 读回 {actual}，模板预期 {}，请核对后修改模板",
                template.symbol, template.expected
            ));
        }
        let prepared = Prepared::capture(port, dir.clone(), template.clone())
            .await
            .map_err(|e| e.to_string())?;
        if !prepared.matches(editor) {
            return Err("写权、读取基线或目标值范围不符".to_owned());
        }
        tokio::task::spawn_blocking(move || template.remember(&dir))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or("模板保存失败，未发起测量或写入")?;
        let permit = Permit::observe(editor).ok_or("授权到期")?;
        Ok((prepared, permit))
    }
    .await;
    match checked {
        Ok(ready) => Ok(ready),
        Err(reason) => Err(PreparationError::Preflight(close(editor, &reason).await)),
    }
}

async fn close(editor: &mut Editor, reason: &str) -> String {
    match editor.release_workflow().await {
        Ok(()) => format!("{reason} · 双租约已归还"),
        Err(_) => format!("{reason} · 归还未确认，请核查交互与写权，勿重试"),
    }
}

impl Workspace {
    pub(super) fn return_editor(
        &mut self,
        editor: Option<Editor>,
        receipt: &str,
        cx: &mut Context<Self>,
    ) {
        let model = self.model.read(cx);
        let editor = editor.unwrap_or_else(|| {
            Editor::new(model.port)
                .with_timed_commits(model.commits.clone())
                .with_non_success_events(model.non_success_events.clone())
        });
        self.form.update(cx, |form, cx| {
            if form.editor.is_none() {
                form.editor = Some(editor);
                if !receipt.is_empty() {
                    form.report = format!("流程写入回执 · 重新标定前请重读基线\n{receipt}");
                }
            }
            cx.notify();
        });
    }

    fn check_workflow_access(&self) -> Result<(), WorkflowError> {
        if self.workflow.checking || self.workflow.running || self.workflow.ready.is_some() {
            return Err(WorkflowError::Busy);
        }
        if self.workflow.recovery.blocked() || self.block_invite() || !self.assist.workflow_clear()
        {
            return Err(WorkflowError::Blocked);
        }
        Ok(())
    }

    pub(super) fn prepare_workflow(&mut self, cx: &mut Context<Self>) -> Result<(), WorkflowError> {
        self.check_workflow_access()?;
        let environment = self.environment(cx).ok_or(WorkflowError::Stale)?;
        let template = self
            .workflow
            .parse(cx, digest(&self.settings.read(cx).draft_text(cx)))?;
        let form = self.form.read(cx);
        let local = form
            .assist_local_snapshot(cx)
            .map_err(|_| WorkflowError::Busy)?;
        if local.staged_uncommitted || !form.editor.as_ref().is_some_and(Editor::workflow_available)
        {
            return Err(WorkflowError::Stale);
        }
        let mut editor = self
            .form
            .update(cx, |form, cx| {
                let editor = form.editor.take();
                cx.notify();
                editor
            })
            .ok_or(WorkflowError::Busy)?;
        let port = self.model.read(cx).port;
        let panel = &mut self.workflow;
        panel.generation = panel.generation.wrapping_add(1);
        let generation = panel.generation;
        panel.checking = true;
        panel.applying = true;
        panel.message = format!("申请独占和写权，读取 {} 并核对模板…", template.symbol);
        let dir = panel.dir.clone();
        let task = tokio::spawn(async move {
            let result = prepare(&mut editor, port, dir, template.clone()).await;
            (editor, template, result)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            // 只等待模型轮询追上已由 daemon 证实的同一会话，不改全局 Access。
            if let Ok((_, _, Ok((_, permit)))) = &result {
                for _ in 0..30 {
                    let pending = this.update(cx, |v, cx| {
                        let m = v.model.read(cx);
                        v.workflow.generation == generation
                            && m.access == Access::Free
                            && !permit.expired()
                    });
                    if !matches!(pending, Ok(true)) {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                }
            }
            let _ = this.update(cx, |v, cx| {
                v.workflow.checking = false;
                v.workflow.applying = false;
                match result {
                    Ok((editor, template, Ok((prepared, permit)))) => {
                        v.workflow.permit = Some(permit);
                        v.workflow.ready = Some(Ready {
                            editor,
                            prepared,
                            environment,
                        });
                        if v.workflow.generation != generation {
                            v.workflow_interrupt(Stop::Denied, cx);
                        } else if v.freeze(cx).is_none() {
                            v.workflow_interrupt(Stop::InvalidInput, cx);
                        } else {
                            v.workflow.template = template;
                            v.workflow.message =
                                "基线相符 · 可人工发起或批准一次 MCP 发起，调参须另行批准".into();
                            v.watch_authorization(generation, cx);
                        }
                    }
                    Ok((editor, _, Err(reason))) => {
                        v.return_editor(Some(editor), "", cx);
                        v.workflow.message = reason.to_string();
                    }
                    Err(_) => {
                        v.return_editor(None, "", cx);
                        v.workflow.message = "预检异常中断，请核实双租约状态".into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        Ok(())
    }

    fn watch_authorization(&mut self, generation: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let active = this.update(cx, |view, cx| {
                    if view.workflow.generation != generation || view.workflow.ready.is_none() {
                        return false;
                    }
                    view.workflow_monitor(cx);
                    cx.notify();
                    view.workflow.ready.is_some()
                });
                if !matches!(active, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn return_authorization(
        &mut self,
        mut editor: Editor,
        reason: Stop,
        cx: &mut Context<Self>,
    ) {
        self.workflow.permit = None;
        self.workflow.checking = true;
        self.workflow.message = format!("{} · 正在归还双租约", stop_message(reason));
        let task = tokio::spawn(async move {
            let message = close(&mut editor, stop_message(reason)).await;
            (editor, message)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.workflow.checking = false;
                let (editor, message) = match result {
                    Ok((editor, message)) => (Some(editor), message),
                    Err(_) => (None, "归还中断，须人工核对持有人".into()),
                };
                view.return_editor(editor, "", cx);
                view.workflow.message = message;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{Access, AccessScope, Duration, Instant, Permit};
    #[test]
    fn workflow_uses_only_unexpired_exact_owner_and_never_opens_device_access() {
        let owner = "human:desktop@one".to_owned();
        let mut permit = Permit {
            owner: owner.clone(),
            until: Instant::now() + Duration::from_secs(10),
        };
        let held = Access::Held(owner.clone(), 10);
        assert!(permit.matches(&held));
        assert!(!held.allows(AccessScope::Device));
        for state in [
            Access::Free,
            Access::Unknown,
            Access::Held(owner, 0),
            Access::Held("human:desktop@two".into(), 10),
        ] {
            assert!(!permit.matches(&state));
        }
        permit.until = Instant::now();
        assert!(!permit.matches(&held));
    }
}
