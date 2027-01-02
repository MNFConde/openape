use super::*;
use gpui::component::{button::Button, input::Input};
use openape_desktop_source::workflow::{FIELD_LABELS, Phase, WriteState};

fn halted_message(reason: Stop) -> &'static str {
    match reason {
        Stop::Timeout => "已停止 · 阶段超时或授权到期",
        Stop::Denied => "已停止 · 拒绝或撤销批准",
        Stop::Disconnected => "已停止 · 连接或会话失效",
        Stop::Takeover => "已停止 · 人工接管",
        Stop::InvalidInput => "已停止 · 输入或基线变化",
        Stop::Failed => "已停止 · 执行失败",
        Stop::Unknown => "已停止 · 结果未知，须对账",
    }
}

fn write_label(write: WriteState) -> &'static str {
    match write {
        WriteState::NotSent => "未下发",
        WriteState::InFlight => "在途",
        WriteState::Committed => "已提交",
        WriteState::Rejected => "被拒绝",
        WriteState::Unknown => "结果未知，禁止重试",
    }
}

impl Panel {
    pub(in super::super) fn new(
        dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let load = Template::recalled(&dir).and_then(|value| {
            value
                .map(|t| t.form_values().map(|fields| (t, fields)))
                .transpose()
        });
        let (template, values, message) = match load {
            Ok(Some((template, values))) => (
                template,
                values,
                "已载入上次预检的参数 · 请核对工程和基线，再重新申请授权",
            ),
            missing => {
                let (t, fields) = Template::rpm_form(digest(""));
                let message = if missing.is_err() {
                    "上次模板已损坏或不适用于主通道 · 当前为示例参数，请重新核对"
                } else {
                    "先释放普通 F4 写权 · 申请后自动重读标量，人工和 MCP 共用一次授权，不自动续租"
                };
                (t, fields, message)
            }
        };
        let input = if template.script.is_some() {
            script_input::Selection::Inspecting
        } else {
            script_input::Selection::Native
        };
        let fields = values
            .into_iter()
            .map(|value| cx.new(|cx| InputState::new(window, cx).default_value(value)))
            .collect();
        Self {
            open: false,
            dir,
            fields,
            input,
            template,
            ready: None,
            permit: None,
            invitation: None,
            remote_generation: None,
            recovery: Default::default(),
            checking: false,
            applying: false,
            generation: 0,
            running: false,
            environment: String::new(),
            session: None,
            message: message.into(),
            peer: None,
        }
    }

    pub(super) fn parse(&self, cx: &App, project: String) -> Result<Template, WorkflowError> {
        let values = std::array::from_fn(|i| self.fields[i].read(cx).value().to_string());
        self.template
            .edited(project, values, self.input.pin()?)
            .map_err(|_| WorkflowError::Invalid)
    }

    fn can_replay(&self) -> bool {
        !self.running
            && self.ready.is_none()
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.progress().archived == Some(true))
    }

    fn status(&self) -> String {
        if self.ready.is_some() {
            return "基线已冻结 · 可撤销授权，或在协作栏允许一次请求".into();
        }
        let Some(s) = &self.session else {
            return "等待预检".into();
        };
        let p = s.progress();
        let state = match p.phase {
            None => "已受理，复核中",
            Some(Phase::Trigger) => "等待稳定触发",
            Some(Phase::Measure) => "测量中",
            Some(Phase::Approval) if s.awaiting_decision() => "待人工批准",
            Some(Phase::Approval) => "等待复核",
            Some(Phase::InFlight) => "已进入写入，等待回执",
            Some(Phase::Judge) => "写后复测",
            Some(Phase::Evaluated(true)) => "达标",
            Some(Phase::Evaluated(false)) => "未达标",
            Some(Phase::Halted(reason)) => halted_message(reason),
        };
        let mean = |v: Option<f64>| v.map_or("—".into(), |n| format!("{n:.4}"));
        format!(
            "{} · {} · {} · 均值 {} → {} · 写入 {} · 归档 {} · {}",
            if p.remote {
                "协作发起"
            } else {
                "人工发起"
            },
            p.run_id,
            state,
            mean(p.before),
            mean(p.after),
            write_label(p.write),
            match p.archived {
                None => "—",
                Some(true) => "成功",
                Some(false) => "失败",
            },
            p.error.unwrap_or_default()
        )
    }
}

impl Workspace {
    pub(in super::super) fn workflow_buttons(&self, cx: &Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_2()
            .child(
                Button::new("workflow-toggle")
                    .xsmall()
                    .label(if self.workflow.open {
                        "收起流程"
                    } else if self.workflow.running {
                        "流程运行中"
                    } else {
                        "标定流程"
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.workflow.open = !v.workflow.open;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("task-history")
                    .xsmall()
                    .label(if self.timeline.is_some() {
                        "收起任务"
                    } else {
                        "任务历史"
                    })
                    .on_click(cx.listener(|v, _, window, cx| v.toggle_tasks(window, cx))),
            )
    }

    pub(in super::super) fn workflow_view(&self, cx: &Context<Self>) -> impl IntoElement {
        let panel = &self.workflow;
        let t = &panel.template;
        let frozen = panel.ready.is_some() || panel.running;
        let mut root = v_flex()
            .w_full()
            .flex_none()
            .gap_1()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(format!(
                "{} v{} · ① 稳定触发 → ② 测量 → ③ 人工调参 → ④ 均值判定 → ⑤ 归档 · 最大间隔 {} ms",
                t.id,
                t.revision,
                t.max_gap_us as f64 / 1000.
            ));
        root = root.child(self.input_controls(cx));
        if frozen {
            root = root
                .child(format!(
                    "主通道 {} ∈ [{}, {}] 稳定 {} ms · 每窗 {} 点 · 超时 {} ms · 判定 [{}, {}]",
                    t.signal,
                    t.trigger.low,
                    t.trigger.high,
                    t.stable_us / 1000,
                    t.samples,
                    t.timeout_ms,
                    t.acceptance.low,
                    t.acceptance.high
                ))
                .child(format!(
                    "写入 {}  {} → {} · 审批限时 {} ms · 模板摘要 {}",
                    t.symbol,
                    t.expected,
                    t.target,
                    t.approval_ms,
                    t.fingerprint()
                        .unwrap_or_default()
                        .chars()
                        .take(16)
                        .collect::<String>()
                ));
        } else {
            for start in [0, 6] {
                let mut row = h_flex().gap_2().w_full();
                for (i, &label) in FIELD_LABELS.iter().enumerate().skip(start).take(6) {
                    row = row.child(
                        v_flex().flex_1().min_w_0().child(label).child(
                            Input::new(&panel.fields[i])
                                .aria_label(label)
                                .disabled(panel.checking || panel.review_busy()),
                        ),
                    );
                }
                root = root.child(row);
            }
        }
        if let Some(seconds) = panel.remaining() {
            let tip = if panel.invitation.is_some() {
                "MCP 等待本机审批，拒绝将归还授权"
            } else {
                "仅限本次流程，调参需另行批准"
            };
            let remaining = format!("独占与写权 · 剩余约 {seconds} 秒 · {tip}");
            root = root.child(
                div()
                    .id("workflow-lease")
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(remaining.clone())
                    .child(remaining),
            );
        }
        let status = panel.status();
        root.child(self.recovery_controls(cx))
            .child(
                div()
                    .id("workflow-status")
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(status.clone())
                    .child(status),
            )
            .child(self.workflow_actions(cx))
    }

    fn replay_workflow(&mut self, cx: &mut Context<Self>) {
        let panel = &mut self.workflow;
        if panel.running || panel.checking {
            return;
        }
        let Some(session) = &panel.session else {
            return;
        };
        let id = session.progress().run_id;
        let path = panel.dir.join(format!("workflow-{id}"));
        panel.checking = true;
        panel.message = "正在核对试验包与原始窗口…".into();
        let job = tokio::task::spawn_blocking(move || {
            openape_desktop_source::workflow::Replay::open(&path)
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |v, cx| {
                v.workflow.checking = false;
                v.workflow.message = match result {
                    Ok(Ok(r)) if r.task == id => format!(
                        "复算相符 · {} v{} · {:.4} → {:.4} · {}",
                        r.template.id,
                        r.template.revision,
                        r.before,
                        r.after,
                        if r.passed { "达标" } else { "未达标" }
                    ),
                    _ => "未完成判定或归档校验失败，请核对任务历史".into(),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn approve_workflow(&mut self, approval: &str, cx: &mut Context<Self>) {
        self.workflow_monitor(cx);
        if let Some(s) = &mut self.workflow.session
            && s.awaiting_decision()
        {
            self.workflow.message = match s.approve_local(approval) {
                Ok(()) => "已确认，等待写前复核和设备回执".into(),
                Err(e) => e.to_string(),
            };
        }
    }
    fn workflow_actions(&self, cx: &Context<Self>) -> impl IntoElement {
        let panel = &self.workflow;
        let mut row = h_flex().gap_2().flex_wrap();
        if panel.running {
            if let Some(s) = &panel.session {
                let p = s.progress();
                let id = p.run_id;
                if s.awaiting_decision() {
                    let approval = id.clone();
                    row = row.child(
                        Button::new("workflow-approve")
                            .label("批准本次写入")
                            .primary()
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.approve_workflow(&approval, cx);
                                cx.notify();
                            })),
                    );
                }
                row = row.child(
                    Button::new("workflow-stop")
                        .label(if s.awaiting_decision() {
                            "拒绝并停止"
                        } else {
                            "停止流程"
                        })
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.workflow.message = match v
                                .workflow_request(&Request::Stop { run_id: id.clone() }, cx)
                            {
                                Ok(_) => "已请求停止，等待在途对账".into(),
                                Err(e) => e.to_string(),
                            };
                        })),
                );
            }
        } else if panel.applying {
            row = row.child(
                Button::new("workflow-cancel-apply")
                    .label("撤销申请")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if v.workflow.applying {
                            v.workflow_interrupt(Stop::Denied, cx);
                            cx.notify();
                        }
                    })),
            );
        } else if panel.ready.is_some() {
            let req = Request::Start {
                template_id: panel.template.id.clone(),
                revision: panel.template.revision,
            };
            let frozen = self.workflow_fingerprint(cx);
            row = row
                .child(
                    Button::new("workflow-start")
                        .label("发起测量")
                        .disabled(frozen.is_none() || panel.invitation.is_some())
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if frozen.is_none() || frozen != v.freeze(cx) {
                                v.workflow_monitor(cx);
                            } else if let Err(e) = v.workflow_command(&req, None, cx) {
                                v.workflow.message = e.to_string();
                            }
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("workflow-edit")
                        .label("撤销授权并归还")
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.workflow_interrupt(Stop::Denied, cx);
                            cx.notify();
                        })),
                );
        } else {
            row = row.child(
                Button::new("workflow-check")
                    .label("申请独占和写权 · 读取并预检")
                    .disabled(panel.checking || panel.review_busy())
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Err(e) = v.prepare_workflow(cx) {
                            v.workflow.message = format!("{} · {}", e.code(), e);
                        }
                        cx.notify();
                    })),
            );
        }
        if panel.can_replay() {
            row = row.child(
                Button::new("workflow-replay")
                    .label("只读复算")
                    .disabled(panel.checking || panel.review_busy())
                    .on_click(cx.listener(|v, _, _, cx| v.replay_workflow(cx))),
            );
        }
        row.child(
            div()
                .id("workflow-message")
                .role(gpui::accesskit::Role::Label)
                .aria_value(panel.message.clone())
                .child(panel.message.clone()),
        )
    }
}
