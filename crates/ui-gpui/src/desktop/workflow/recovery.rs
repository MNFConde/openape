//! 仅本机点击。复用当前会话的查询、归还和审计，不提供 MCP 签收或解锁参数。
use super::*;
use gpui::component::button::Button;
use openape_desktop_source::workflow::review::{self, Emergency, Review, Verified};
use openape_workbench::takeover::OperationId;

#[derive(Default)]
pub(super) struct Recovery {
    pub(super) last_remote: Option<u64>,
    ticket: Option<Ticket>,
    serial: u64,
    busy: bool,
    failed: bool,
}

enum Ticket {
    Check(Stamp, Box<Review>),
    Reset(Stamp, Emergency),
}
enum Output {
    Preview(Review),
    Confirmed(Verified),
}
type Stamp = (u16, u64, u64, u64, u64, Option<OperationId>);

impl Recovery {
    pub(super) fn blocked(&self) -> bool {
        self.busy || self.ticket.is_some() || self.failed
    }
    fn invalidate(&mut self) {
        self.serial = self.serial.wrapping_add(1);
        self.ticket = None;
    }
}

impl Panel {
    pub(in super::super) fn review_busy(&self) -> bool {
        self.recovery.blocked()
    }
    fn can_interrupt(&self) -> bool {
        self.running || self.ready.is_some() || self.applying
    }
    fn idle(&self) -> bool {
        !self.can_interrupt()
            && !self.checking
            && self.permit.is_none()
            && self.invitation.is_none()
            && self
                .session
                .as_ref()
                .is_none_or(|s| s.observer().terminal())
    }
}

impl Workspace {
    pub(in super::super) fn block_invite(&self) -> bool {
        self.assist.emergency()
            || self.workflow.review_busy()
            || review::latched(&self.workflow.dir)
            || review::pending(&self.workflow.dir)
    }

    pub(in super::super) fn latch_workflow(&mut self, cx: &mut Context<Self>) -> bool {
        let current = if self.workflow.running
            || !self.assist.workflow_clear() && self.workflow.recovery.last_remote.is_some()
        {
            self.workflow.session.as_ref().map(Session::observer)
        } else {
            None
        };
        self.workflow.recovery.invalidate();
        self.workflow_takeover(cx);
        let ok = Emergency::trip(&self.workflow.dir, current.as_ref()).is_ok();
        self.workflow.recovery.failed |= !ok;
        self.workflow.message = if ok {
            "急停闭锁 · 如有运行，须先核查，再单独复位"
        } else {
            "急停写盘失败，请停止操作并检查状态目录"
        }
        .into();
        ok
    }

    fn recovery_stamp(&self, cx: &App) -> Option<Stamp> {
        let m = self.model.read(cx);
        let p = &self.workflow;
        if !p.idle()
            || p.recovery.failed
            || m.taking
            || m.takeover.is_some()
            || m.data.status() != &Status::Live
            || m.playback.is_some()
        {
            return None;
        }
        let (id, op) = self.assist.review_scope(p.recovery.last_remote)?;
        Some((
            m.port,
            m.stream_serial,
            m.catalog_revision,
            p.generation,
            id,
            op,
        ))
    }

    fn reset_emergency(&mut self, ticket: Option<Ticket>, stamp: Stamp) {
        if !self.assist.can_reset() {
            self.workflow.message = "请先核清所有协作任务".into();
            return;
        }
        self.workflow.message = match ticket {
            None => match Emergency::preview(&self.workflow.dir) {
                Ok(t) => {
                    self.workflow.recovery.ticket = Some(Ticket::Reset(stamp, t));
                    "确认现场已安全？仅复位急停，不开启 AI、不恢复流程".into()
                }
                Err(_) => "请先核查原任务，急停仍闭锁".into(),
            },
            Some(Ticket::Reset(old, t)) if old == stamp => match self.assist.reset(t) {
                Ok(()) => "急停已复位 · AI 仍关闭，需重新预检".into(),
                Err(e) => e.to_string(),
            },
            _ => "确认已失效，急停仍闭锁".into(),
        };
    }
    fn recover_local(&mut self, serial: u64, reset: bool, cx: &mut Context<Self>) {
        if self.workflow.recovery.serial != serial || self.workflow.recovery.busy {
            return;
        }
        let ticket = self.workflow.recovery.ticket.take();
        self.workflow.recovery.invalidate();
        cx.notify();
        let Some(stamp) = self.recovery_stamp(cx) else {
            self.workflow.message = "尚有在途操作、审批或连接变化，禁止核销".into();
            return;
        };
        if self.model.read(cx).access != Access::Free {
            self.workflow.message = "请等待双租约归还并核对主通道持有人".into();
            return;
        }
        let dir = self.workflow.dir.clone();
        if reset {
            self.reset_emergency(ticket, stamp);
            return;
        }
        let previous = match ticket {
            None => None,
            Some(Ticket::Check(old, t)) if old == stamp => Some(*t),
            _ => {
                self.workflow.message = "核查条件变化，请重新核查".into();
                return;
            }
        };
        let watch = self.workflow.session.as_ref().map(Session::observer);
        let epoch = self.workflow.recovery.serial;
        self.workflow.recovery.busy = true;
        self.workflow.message = "核对历史、独占读回和事务审计中 · 不会下发写入".into();
        let job = tokio::spawn(async move {
            match previous {
                Some(t) => t
                    .recheck(stamp.0, watch.as_ref())
                    .await
                    .map(Output::Confirmed),
                None => Review::inspect(dir, stamp.0, watch.as_ref())
                    .await
                    .map(Output::Preview),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |v, cx| {
                v.workflow.recovery.busy = false;
                cx.notify();
                if v.workflow.recovery.serial != epoch || v.recovery_stamp(cx) != Some(stamp) {
                    v.workflow.message = "现场或会话已变，核查失效，保持闭锁".into();
                    return;
                }
                v.workflow.message = match result {
                    Ok(Ok(Output::Preview(t))) => {
                        let text = format!("{} · 请核对后签收", t.summary());
                        v.workflow.recovery.ticket = Some(Ticket::Check(stamp, Box::new(t)));
                        text
                    }
                    Ok(Ok(Output::Confirmed(t))) => match v.assist.sign_review(stamp.5, t) {
                        Ok(()) => "已签收实际结果 · 不重发，急停须另行复位".into(),
                        Err(e) => e.to_string(),
                    },
                    Ok(Err(e)) => format!("核查未闭合 · {e} · 请核对原始账本与持有人"),
                    Err(_) => "核查中断，禁止重试写入".into(),
                };
            });
        })
        .detach();
    }

    pub(super) fn recovery_controls(&self, cx: &Context<Self>) -> impl IntoElement {
        let p = &self.workflow;
        let mut row = h_flex().gap_2().flex_wrap();
        if !p.idle() {
            if p.can_interrupt() && !self.assist.emergency() {
                row = row.child(
                    Button::new("workflow-emergency")
                        .label("流程急停")
                        .on_click(cx.listener(|v, _, _, cx| v.emergency_local(cx))),
                );
            }
            return row;
        }
        let serial = p.recovery.serial;
        let choice = p.recovery.ticket.as_ref();
        if let Some(ticket) = choice {
            let prompt = match ticket {
                Ticket::Check(_, review) => review.summary(),
                Ticket::Reset(..) => "确认现场安全。仅解除急停，AI 保持关闭，旧审批和运行均不恢复",
            }
            .to_owned();
            row = row.child(
                div()
                    .id("workflow-frozen-proof")
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(prompt.clone())
                    .child(prompt),
            );
        }
        if !matches!(choice, Some(Ticket::Reset(..)))
            && (choice.is_some() || !self.assist.workflow_clear() || review::pending(&p.dir))
        {
            row = row.child(
                Button::new("workflow-review")
                    .label(if choice.is_some() {
                        "确认签收 · 重新独占读回"
                    } else {
                        "核查流程 · 申请双权只读回"
                    })
                    .disabled(p.recovery.busy || p.recovery.failed)
                    .on_click(cx.listener(move |v, _, _, cx| v.recover_local(serial, false, cx))),
            );
        }
        if self.assist.emergency() && !matches!(choice, Some(Ticket::Check(..))) {
            row = row.child(
                Button::new("workflow-reset")
                    .label(if choice.is_some() {
                        "确认仅复位急停"
                    } else {
                        "人工复位急停"
                    })
                    .disabled(p.recovery.busy || p.recovery.failed)
                    .on_click(cx.listener(move |v, _, _, cx| v.recover_local(serial, true, cx))),
            );
        }
        if choice.is_some() {
            row = row.child(
                Button::new("workflow-review-cancel")
                    .label("取消核查")
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if v.workflow.recovery.serial == serial {
                            v.workflow.recovery.invalidate();
                            v.workflow.message = "已取消，未改变闭锁状态".into();
                            cx.notify();
                        }
                    })),
            );
        }
        row
    }
}
