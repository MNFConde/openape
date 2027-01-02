//! 只有本机操作者能选择已经审核的运行版本。发起与调参确认分别检查。
use super::*;
use gpui::component::button::Button;
use openape_desktop_source::workflow::ScriptPin;

#[derive(Default)]
pub(super) enum Selection {
    #[default]
    Native,
    Inspecting,
    Candidate(ScriptPin),
    Reviewed(ScriptPin),
}
impl Selection {
    pub(super) fn pin(&self) -> Result<Option<ScriptPin>, WorkflowError> {
        match self {
            Self::Native => Ok(None),
            Self::Reviewed(pin) => Ok(Some(pin.clone())),
            _ => Err(WorkflowError::Stale),
        }
    }
    fn summary(&self) -> String {
        let (pin, state) = match self {
            Self::Native => return "原生观测 · 使用脚本时先在观测量栏填写输出键".into(),
            Self::Inspecting => return "脚本输入未核对，请重新读取或明确切回原生观测".into(),
            Self::Candidate(pin) => (pin, "待核对"),
            Self::Reviewed(pin) => (pin, "已核对"),
        };
        format!(
            "{} · {} · 脚本代次 {} · 配置 {} · 连接 {} · 源码 {} · 制品 {} · 映射 {}",
            state,
            pin.key,
            pin.generation,
            pin.revision,
            pin.epoch,
            &pin.source[..16],
            &pin.artifact[..16],
            &pin.mapping[..16]
        )
    }
}

impl Workspace {
    fn load_output(&mut self, cx: &mut Context<Self>) {
        let Some(env) = self.environment(cx) else {
            self.workflow.message = WorkflowError::Stale.to_string();
            cx.notify();
            return;
        };
        let panel = &mut self.workflow;
        if panel.checking || panel.running || panel.ready.is_some() {
            return;
        }
        let key = panel.fields[0].read(cx).value().trim().to_owned();
        let generation = panel.generation;
        let port = self.model.read(cx).port;
        panel.input = Selection::Inspecting;
        panel.checking = true;
        panel.message = "读取当前无写权脚本的已提交输出…".into();
        let job = tokio::spawn(async move { ScriptPin::inspect(port, &key).await });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |view, cx| {
                let valid = view.environment(cx).as_ref() == Some(&env)
                    && generation == view.workflow.generation;
                let panel = &mut view.workflow;
                panel.checking = false;
                panel.message = match result {
                    Ok(Ok(pin)) if valid => {
                        panel.input = Selection::Candidate(pin);
                        "请对照已审核版本核实摘要，再选择该输出".into()
                    }
                    _ => "未取得有效输出，请核对运行状态、脚本权限与输出键".into(),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn input_controls(&self, cx: &Context<Self>) -> impl IntoElement {
        let panel = &self.workflow;
        let mut row = h_flex().flex_wrap().gap_2();
        if !panel.running && panel.ready.is_none() {
            row = row
                .child(
                    Button::new("workflow-native")
                        .xsmall()
                        .label("原生观测")
                        .disabled(panel.checking)
                        .on_click(cx.listener(|v, _, _, cx| {
                            if !v.workflow.running && v.workflow.ready.is_none() {
                                v.workflow.input = Selection::Native;
                                cx.notify();
                            }
                        })),
                )
                .child(
                    Button::new("workflow-script")
                        .xsmall()
                        .label("读取运行脚本")
                        .disabled(panel.checking)
                        .on_click(cx.listener(|v, _, _, cx| v.load_output(cx))),
                );
            if let Selection::Candidate(candidate) = &panel.input {
                let pin = candidate.clone();
                row = row.child(
                    Button::new("workflow-reviewed")
                        .xsmall()
                        .label("已核对审核版本，选择此输出")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let p = &mut v.workflow;
                            if matches!(&p.input,Selection::Candidate(actual) if actual==&pin)
                                && p.fields[0].read(cx).value().trim() == pin.key
                            {
                                p.input = Selection::Reviewed(pin.clone());
                                p.message = "已选择只读脚本输出，换版或停用会中断流程".into();
                            } else {
                                p.message = WorkflowError::Stale.to_string();
                            }
                            cx.notify();
                        })),
                );
            }
        }
        row.child(panel.input.summary())
    }
}
