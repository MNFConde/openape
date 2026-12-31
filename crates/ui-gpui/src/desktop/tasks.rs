//! 主通道任务时间线。分页只沿已显示的序号前进，查询成功后才切页。
mod pages;
use super::*;
use gpui::component::{
    button::Button,
    input::{Input, InputState},
};
use openape_desktop_source::history::TaskEvent;
use pages::Pages;

struct Row {
    seq: u64,
    task: String,
    title: String,
    detail: String,
    alert: bool,
}

impl From<TaskEvent> for Row {
    fn from(e: TaskEvent) -> Self {
        let mut detail = format!("{} ms (Unix) · {}", e.unix_ms, e.summary);
        for (label, value) in [
            ("父任务", e.parent),
            ("请求", e.request),
            ("事务", e.transaction),
            ("诊断", e.diagnostic.clone()),
        ] {
            if !value.is_empty() {
                detail.push_str(&format!(" · {label} {value}"));
            }
        }
        let alert =
            matches!(e.phase.as_str(), "failed" | "denied" | "unknown") || !e.diagnostic.is_empty();
        let title = format!(
            "#{} · 步骤 {} · {} · 累计 {} µs · {} · {}{}",
            e.seq,
            e.step,
            e.phase,
            e.elapsed_us,
            e.method,
            e.source,
            if e.incomplete {
                " · 记录不完整"
            } else {
                ""
            }
        );
        Row {
            seq: e.seq,
            task: e.task,
            title,
            detail,
            alert,
        }
    }
}

// 服务端给出任务累计用时。倒序页可能交错多个任务，不能用相邻两行直接相减。
fn rows(events: Vec<TaskEvent>) -> Vec<Row> {
    let mut previous = std::collections::HashMap::new();
    let mut rows = Vec::with_capacity(events.len());
    for event in events.into_iter().rev() {
        let prior = previous.insert(event.task.clone(), (event.step, event.elapsed_us));
        let start = match prior {
            _ if event.step == 1 => Some(0),
            Some((step, elapsed)) if step.checked_add(1) == Some(event.step) => Some(elapsed),
            _ => None,
        };
        let duration = start.and_then(|time| event.elapsed_us.checked_sub(time));
        let mut row = Row::from(event);
        if let Some(us) = duration {
            row.title.push_str(&format!(" · 本步 {us} µs"));
        }
        rows.push(row);
    }
    rows.reverse();
    rows
}

pub(super) struct Timeline {
    input: Entity<InputState>,
    page: Pages,
    rows: Vec<Row>,
    message: String,
    loading: Option<Task<()>>,
}

impl Workspace {
    pub(super) fn toggle_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.timeline.take().is_none() {
            self.assist.diagnostics_open = false;
            self.timeline = Some(Timeline {
                input: cx.new(|cx| InputState::new(window, cx).placeholder("任务号，留空查看全部")),
                page: Pages::default(),
                rows: Vec::new(),
                message: String::new(),
                loading: None,
            });
            self.fetch_tasks(Pages::default(), cx);
        }
        cx.notify();
    }

    fn fetch_tasks(&mut self, page: Pages, cx: &mut Context<Self>) {
        let Some(panel) = self.timeline.as_mut() else {
            return;
        };
        if panel.loading.is_some() {
            return;
        }
        let port = self.model.read(cx).port;
        let job = tokio::spawn(openape_desktop_source::history::page(
            port,
            page.before,
            page.task.clone(),
        ));
        panel.message = "查询中…".into();
        panel.loading = Some(cx.spawn(async move |this, cx| {
            let result = job
                .await
                .map_err(|e| e.to_string())
                .and_then(|reply| reply.map_err(|e| e.to_string()));
            let _ = this.update(cx, |view, cx| {
                let Some(panel) = view.timeline.as_mut() else {
                    return;
                };
                panel.loading = None;
                match result {
                    Err(error) => panel.message = format!("任务查询失败 · {error}"),
                    Ok(events) => {
                        panel.page = page;
                        panel.rows = rows(events.events);
                        panel.message = if events.history_loss {
                            "历史曾丢步，请核对独立审计".into()
                        } else if panel.rows.is_empty() {
                            "暂无记录".into()
                        } else {
                            format!("{} 条 · 按序号倒序", panel.rows.len())
                        };
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn filter_tasks(&mut self, task: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.timeline.as_ref() else {
            return;
        };
        panel
            .input
            .update(cx, |input, cx| input.set_value(task.clone(), window, cx));
        self.fetch_tasks(Pages::latest(task), cx);
    }
}

impl Timeline {
    pub(super) fn render(&self, height: f32, cx: &Context<Workspace>) -> impl IntoElement {
        let busy = self.loading.is_some();
        let mut controls = h_flex()
            .gap_2()
            .flex_wrap()
            .child("主通道任务")
            .child(
                div()
                    .w(px(192.))
                    .child(Input::new(&self.input).aria_label("按任务号筛选")),
            )
            .child(
                Button::new("task-search")
                    .xsmall()
                    .label("查询最新")
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(panel) = &view.timeline {
                            let task = panel.input.read(cx).value().trim().to_owned();
                            view.fetch_tasks(Pages::latest(task), cx);
                        }
                    })),
            )
            .child(
                Button::new("task-all")
                    .xsmall()
                    .label("全部任务")
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.filter_tasks(String::new(), window, cx)
                    })),
            );
        let older = self
            .rows
            .last()
            .filter(|_| self.rows.len() == 32)
            .and_then(|r| self.page.older(r.seq));
        for (id, label, page) in [
            ("task-newer", "较新", self.page.newer()),
            ("task-older", "更早", older),
        ] {
            controls = controls.child(
                Button::new(id)
                    .xsmall()
                    .label(label)
                    .disabled(busy || page.is_none())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(page) = &page {
                            view.fetch_tasks(page.clone(), cx);
                        }
                    })),
            );
        }
        let mut list = v_flex()
            .id("task-timeline")
            .max_h(px(height))
            .overflow_y_scroll()
            .gap_1();
        let filter = if self.page.task.is_empty() {
            "全部"
        } else {
            &self.page.task
        };
        list = list.child(
            div()
                .flex_none()
                .child(format!("当前范围 · {filter} · {}", self.message)),
        );
        for (index, row) in self.rows.iter().enumerate() {
            let task = row.task.clone();
            let text = format!("{} · {}\n{}", task, row.title, row.detail);
            list = list.child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .items_start()
                    .child(
                        Button::new(("task-filter", index))
                            .xsmall()
                            .label("仅此任务")
                            .disabled(busy || task.is_empty())
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.filter_tasks(task.clone(), window, cx)
                            })),
                    )
                    .child(
                        div()
                            .id(("task-step", index))
                            .role(gpui::accesskit::Role::Label)
                            .aria_value(text.clone())
                            .flex_1()
                            .min_w_0()
                            .when(row.alert, |line| line.text_color(cx.theme().warning))
                            .child(text),
                    ),
            );
        }
        v_flex()
            .w_full()
            .flex_none()
            .px_4()
            .text_sm()
            .child(controls)
            .child(list)
    }
}

#[cfg(test)]
mod tests {
    use super::{Row, TaskEvent, rows};
    #[test]
    fn failed_step_keeps_diagnostic_and_correlations() {
        let row = Row::from(TaskEvent {
            task: "batch-4".into(),
            step: 3,
            phase: "failed".into(),
            elapsed_us: 1709,
            method: "Write".into(),
            source: "MCP".into(),
            summary: "20 → 21".into(),
            diagnostic: "VERIFY".into(),
            transaction: "tx-7".into(),
            incomplete: true,
            request: "req-9".into(),
            parent: "parent-5".into(),
            unix_ms: 12345,
            ..Default::default()
        });
        assert!(row.alert);
        assert_eq!(row.task, "batch-4");
        for field in ["步骤 3", "failed", "1709 µs", "Write", "MCP", "记录不完整"] {
            assert!(row.title.contains(field), "{field}");
        }
        for field in ["20 → 21", "VERIFY", "tx-7", "req-9", "parent-5", "12345"] {
            assert!(row.detail.contains(field), "{field}");
        }
    }

    #[test]
    fn step_duration_needs_adjacent_events_in_the_same_task() {
        let event = |task: &str, step, elapsed_us| TaskEvent {
            task: task.into(),
            step,
            elapsed_us,
            ..Default::default()
        };
        let page = rows(vec![
            event("a", 4, 95),
            event("b", 2, 72),
            event("a", 3, 70),
            event("a", 1, 10),
        ]);
        assert!(page[0].title.contains("本步 25 µs"));
        assert!(page[0].title.contains("累计 95 µs"));
        assert!(!page[1].title.contains("本步"));
        assert!(!page[2].title.contains("本步"));
        assert!(page[3].title.contains("本步 10 µs"));
    }
}
