//! 离线实验归档面板。
//!
//! 面板独立于工作台当前会话，只编辑材料根目录与输出目录。实验身份、时间窗和
//! 相对材料选择在预览时从材料根下的 `selection.json` 严格读取，发布前再次核对
//! 其字节未变化；读取、发布和复核均在后台线程执行。

use gpui::{
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::Button,
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    *,
};
use openape_desktop_source::archive::{
    ExperimentArchive, ExperimentArchivePreview, ExperimentInfo, PreparedExperimentArchive,
    Verification, prepare_experiment_archive,
};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Idle,
    Previewing,
    Publishing,
    Verifying,
}

/// 独立离线归档面板，通过 [`Self::show`] 在模态框中打开。
pub(super) struct ExperimentArchivePanel {
    material_root: Entity<InputState>,
    output_dir: Entity<InputState>,
    _material_events: Subscription,
    _output_events: Subscription,
    operation: Operation,
    generation: u64,
    preview: Option<ExperimentArchivePreview>,
    prepared: Option<PreparedExperimentArchive>,
    verification: Option<Verification>,
    verified_path: Option<String>,
    notice: String,
}

impl ExperimentArchivePanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let material_root = path_input(
            "实验材料根目录（包含 selection.json、project.toml、events、cdfx 等）",
            window,
            cx,
        );
        let output_dir = path_input(
            "归档输出目录（不存在或为空目录；发布时原子写入）",
            window,
            cx,
        );
        let material_events = cx.subscribe(
            &material_root,
            |this: &mut Self, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && !this.busy() {
                    this.invalidate_preview();
                    this.notice =
                        "材料根目录已变更，原预览、发布快照与复核结果已清除，请重新读取。"
                            .to_owned();
                    cx.notify();
                }
            },
        );
        let output_events =
            cx.subscribe(&output_dir, |this: &mut Self, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && !this.busy() {
                    this.verification = None;
                    this.verified_path = None;
                    this.notice = if this.prepared.is_some() {
                        "输出目录已变更；当前冻结预览仍可用于发布，原复核结果已清除。".to_owned()
                    } else {
                        "输出目录已变更；请重新读取严格预览后发布，或对已有目录执行复核。"
                            .to_owned()
                    };
                    cx.notify();
                }
            });
        Self {
            material_root,
            output_dir,
            _material_events: material_events,
            _output_events: output_events,
            operation: Operation::Idle,
            generation: 0,
            preview: None,
            prepared: None,
            verification: None,
            verified_path: None,
            notice: "材料根目录必须包含显式 selection.json。读取严格预览后展示真实实验身份、时间窗与摘要，预览阶段不写盘。".to_owned(),
        }
    }

    /// 在独立模态框打开同一面板；操作进行中禁止关闭。
    pub(super) fn show(panel: Entity<Self>, window: &mut Window, cx: &mut App) {
        if window.has_active_dialog(cx) {
            return;
        }
        let title = "离线实验归档".to_owned();
        let panel_for_dialog = panel.clone();
        let cancel_panel = panel;
        window.open_dialog(cx, move |dialog, _, _| {
            let panel = panel_for_dialog.clone();
            let cancel_panel = cancel_panel.clone();
            dialog
                .title(title.clone())
                .width(px(1040.))
                .overlay_closable(false)
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, _, cx| !cancel_panel.read(cx).busy())
                .child(panel)
        });
    }

    fn busy(&self) -> bool {
        self.operation != Operation::Idle
    }

    fn next_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn invalidate_preview(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.operation = Operation::Idle;
        self.preview = None;
        self.prepared = None;
        self.verification = None;
        self.verified_path = None;
    }

    fn path_inputs(&self, cx: &App) -> (String, String) {
        (
            self.material_root.read(cx).value().trim().to_owned(),
            self.output_dir.read(cx).value().trim().to_owned(),
        )
    }

    fn preview(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (root, _) = self.path_inputs(cx);
        if root.is_empty() {
            self.notice = "请先填写实验材料根目录。".to_owned();
            cx.notify();
            return;
        }
        let root = PathBuf::from(root);
        let generation = self.next_generation();
        self.operation = Operation::Previewing;
        self.preview = None;
        self.prepared = None;
        self.verification = None;
        self.verified_path = None;
        self.notice =
            "正在后台读取 selection.json 与全部材料并生成严格预览；此阶段不写盘，输入已锁定…"
                .to_owned();
        cx.notify();

        let task = tokio::task::spawn_blocking(move || prepare_experiment_archive(&root));
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(|error| format!("预览线程失败：{error}"))
                .and_then(|result| result);
            let _ = this.update(cx, |panel, cx| {
                if panel.generation != generation {
                    return;
                }
                panel.operation = Operation::Idle;
                match result {
                    Ok(prepared) => {
                        let preview = prepared.preview().clone();
                        panel.notice = if preview.ready {
                            format!(
                                "严格预览通过，尚未写盘：{} · {} · {}，{} 项载荷。请核对真实身份、时间窗与摘要后批准发布。",
                                preview.info.vehicle,
                                preview.info.condition,
                                preview.info.batch,
                                preview.entry_count,
                            )
                        } else {
                            format!(
                                "严格预览已生成，但存在阻止发布项：{}",
                                preview.blocked_reasons.join("；")
                            )
                        };
                        panel.prepared = preview.ready.then_some(prepared);
                        panel.preview = Some(preview);
                    }
                    Err(error) => {
                        panel.preview = None;
                        panel.prepared = None;
                        panel.verification = None;
                        panel.verified_path = None;
                        panel.notice = format!("读取预览失败，尚未写盘：{error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn approval(&self, cx: &App) -> Option<(u64, String, PathBuf)> {
        let preview = self.prepared.as_ref()?.preview();
        let (_, path) = self.path_inputs(cx);
        (!self.busy() && preview.ready && !path.is_empty()).then(|| {
            (
                self.generation,
                preview.archive_sha256.clone(),
                PathBuf::from(path),
            )
        })
    }

    pub(super) fn take_approved(
        &mut self,
        expected: &(u64, String, PathBuf),
        cx: &mut Context<Self>,
    ) -> Option<PreparedExperimentArchive> {
        if self.approval(cx).as_ref() != Some(expected) {
            return None;
        }
        let prepared = self.prepared.take()?;
        self.invalidate_preview();
        self.notice = "已交给协作栏处理，请核对发布回执。再次发布前请重新预览。".into();
        cx.notify();
        Some(prepared)
    }

    fn publish(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (_, output) = self.path_inputs(cx);
        if output.is_empty() {
            self.notice = "请先填写归档输出目录。".to_owned();
            cx.notify();
            return;
        }
        let Some(prepared) = self.prepared.take() else {
            self.notice = "请先读取严格预览，并确认没有阻止发布项。".to_owned();
            cx.notify();
            return;
        };
        let destination = PathBuf::from(output);
        let destination_label = destination.display().to_string();
        let generation = self.next_generation();
        self.operation = Operation::Publishing;
        self.verification = None;
        self.verified_path = None;
        self.notice =
            "正在核对审批后 selection.json 与材料是否变化、发布冻结归档并立即独立重开复核；请等待回执…"
                .to_owned();
        cx.notify();

        let task = tokio::task::spawn_blocking(move || prepared.publish(&destination));
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(|error| format!("发布线程失败：{error}"))
                .and_then(|result| result);
            let _ = this.update(cx, |panel, cx| {
                if panel.generation != generation {
                    return;
                }
                panel.operation = Operation::Idle;
                match result {
                    Ok(verification) => {
                        panel.notice = format!(
                            "发布成功并通过独立复核：{}，输出目录 {destination_label}。如需再次发布，请重新读取预览。",
                            verification_summary(&verification)
                        );
                        panel.verification = Some(verification);
                        panel.verified_path = Some(destination_label);
                    }
                    Err(error) => {
                        panel.verification = None;
                        panel.verified_path = None;
                        panel.notice = format!(
                            "发布未完成或复核失败，发布快照已清除，请核对目标与材料后重新读取预览：{error}"
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn verify(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (_, output) = self.path_inputs(cx);
        if output.is_empty() {
            self.notice = "请先填写要复核的归档输出目录。".to_owned();
            cx.notify();
            return;
        }
        let destination = PathBuf::from(output);
        let destination_label = destination.display().to_string();
        let generation = self.next_generation();
        self.operation = Operation::Verifying;
        self.verification = None;
        self.verified_path = None;
        self.notice = "正在后台独立重开输出目录，复核完整性与可复现门禁…".to_owned();
        cx.notify();

        let task = tokio::task::spawn_blocking(move || ExperimentArchive::verify(&destination));
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(|error| format!("复核线程失败：{error}"))
                .and_then(|result| result);
            let _ = this.update(cx, |panel, cx| {
                if panel.generation != generation {
                    return;
                }
                panel.operation = Operation::Idle;
                match result {
                    Ok(verification) => {
                        panel.notice = if verification.reproducible_ok() {
                            format!(
                                "独立复核通过：{}，输出目录 {destination_label}。",
                                verification_summary(&verification)
                            )
                        } else {
                            format!(
                                "独立复核未通过：缺件 {}，篡改 {}，额外 {}，无效 {}，未支持轴 {}。输出目录 {destination_label}。",
                                verification.missing.len(),
                                verification.tampered.len(),
                                verification.unexpected.len(),
                                verification.invalid.len(),
                                verification.unsupported_axes.len()
                            )
                        };
                        panel.verification = Some(verification);
                        panel.verified_path = Some(destination_label);
                    }
                    Err(error) => {
                        panel.verification = None;
                        panel.verified_path = None;
                        panel.notice = format!("独立复核失败：{error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn identity_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let lines = if let Some(preview) = self.preview.as_ref() {
            identity_lines(
                &preview.info,
                &preview.selection_sha256,
                &preview.source_sha256,
                &preview.archive_sha256,
            )
        } else {
            Vec::<String>::new()
        };
        let mut section = v_flex()
            .id("archive-identity")
            .gap_1()
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .px_2()
            .py_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("真实实验身份、时间窗与摘要"),
            );
        if lines.is_empty() {
            section = section.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("读取材料根目录下的 selection.json 后，在此展示预览中的真实身份、时间窗和摘要；独立复核身份显示在下方复核区。"),
            );
        } else {
            section = section.children(lines.into_iter().map(|line| {
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(line)
            }));
        }
        section.into_any_element()
    }

    fn preview_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(preview) = self.preview.as_ref() else {
            return div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(
                    "尚无严格预览。点击“读取并预览”后，将展示最终载荷清单、CDFX/事件统计和未支持轴引用。",
                )
                .into_any_element();
        };
        let status = if !preview.ready {
            "已阻止发布"
        } else if self.operation == Operation::Publishing {
            "正在发布"
        } else if self.prepared.is_some() {
            "已冻结，待批准发布"
        } else {
            "预览通过，发布快照未保留"
        };
        let status_color = if preview.ready {
            theme.muted_foreground
        } else {
            theme.warning
        };
        let mut summary = vec![
            format!(
                "状态：{status} · 类别 {} · 载荷 {} 项 · 总计 {} 字节",
                preview.kind.as_str(),
                preview.entry_count,
                preview.total_bytes
            ),
            format!(
                "事件 {} 条 · CDFX 差异 {} 条 · 轴引用 {} 条 · 不支持 {} 条",
                preview.events,
                preview.cdfx_changes,
                preview.axis_references.len(),
                preview.unsupported_axes.len()
            ),
        ];
        if !preview.blocked_reasons.is_empty() {
            summary.push(format!("阻止原因：{}", preview.blocked_reasons.join("；")));
        }
        let mut section = v_flex()
            .gap_1()
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .px_2()
            .py_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(status_color)
                    .child(format!("严格预览 · {status}")),
            )
            .children(summary.into_iter().map(|line| {
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(line)
            }));
        if !preview.unsupported_axes.is_empty() {
            let axes = preview
                .unsupported_axes
                .iter()
                .map(|axis| format!("{} -> {}", axis.owner, axis.reference))
                .collect::<Vec<_>>()
                .join("；");
            section = section.child(
                div()
                    .id("archive-unsupported-axes")
                    .max_h(px(64.))
                    .overflow_y_scroll()
                    .text_xs()
                    .text_color(theme.warning)
                    .child(format!("未支持轴引用：{axes}")),
            );
        }
        let entries = v_flex()
            .id("archive-preview-entries")
            .max_h(px(210.))
            .overflow_y_scroll()
            .gap_1()
            .children(preview.entries.iter().map(|entry| {
                div().text_xs().child(format!(
                    "{} · {} · {} 字节 · sha256 {}",
                    entry.path,
                    entry.role.as_str(),
                    entry.size,
                    entry.sha256
                ))
            }));
        section.child(entries).into_any_element()
    }

    fn verification_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(verification) = self.verification.as_ref() else {
            return div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(
                    "发布成功后会自动展示独立重开结果；也可点击“复核输出”对已有归档目录重新执行完整性与可复现门禁。",
                )
                .into_any_element();
        };
        let passed = verification.reproducible_ok();
        let status = if passed {
            "复核通过"
        } else {
            "复核未通过"
        };
        let status_color = if passed {
            theme.muted_foreground
        } else {
            theme.danger
        };
        let title = match self.verified_path.as_deref() {
            Some(path) => format!("独立复核 · {status} · {path}"),
            None => format!("独立复核 · {status}"),
        };
        let mut lines = experiment_identity_lines(&verification.info);
        lines.extend([
            format!(
                "schema v{} · 类别 {} · 脱敏 {} · 录制 {} 份 · 事件 {} 条 · CDFX 差异 {} 条",
                verification.schema_version,
                verification.kind.as_str(),
                if verification.redacted { "是" } else { "否" },
                verification.recordings.len(),
                verification.events,
                verification.cdfx_changes
            ),
            format!(
                "缺件 {} · 篡改 {} · 额外 {} · 无效 {} · 未支持轴 {}",
                verification.missing.len(),
                verification.tampered.len(),
                verification.unexpected.len(),
                verification.invalid.len(),
                verification.unsupported_axes.len()
            ),
        ]);
        lines.extend(verification_issue_lines(verification));
        v_flex()
            .gap_1()
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .px_2()
            .py_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(status_color)
                    .child(title),
            )
            .child(
                v_flex()
                    .id("archive-verification")
                    .max_h(px(190.))
                    .overflow_y_scroll()
                    .gap_1()
                    .children(lines.into_iter().map(|line| div().text_xs().child(line))),
            )
            .into_any_element()
    }
}

impl Render for ExperimentArchivePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy();
        let (_, output) = self.path_inputs(cx);
        let output_ready = !output.is_empty();
        let preview_label = if self.preview.is_some() {
            "重新读取预览"
        } else {
            "读取并预览"
        };
        let preview_loading = self.operation == Operation::Previewing;
        let publish_loading = self.operation == Operation::Publishing;
        let verify_loading = self.operation == Operation::Verifying;
        let can_publish = !busy && output_ready && self.prepared.is_some();
        let notice = self.notice.clone();
        let identity = self.identity_section(cx);
        let preview = self.preview_section(cx);
        let verification = self.verification_section(cx);
        let theme = cx.theme();

        v_flex()
            .size_full()
            .p_3()
            .gap_3()
            .text_sm()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("离线实验归档"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("严格预览 · 审批后发布 · 独立重开复核"),
                    ),
            )
            .child(identity)
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(88.)).child("材料根目录"))
                    .child(
                        div().flex_1().child(
                            Input::new(&self.material_root)
                                .aria_label("实验材料根目录")
                                .disabled(busy),
                        ),
                    )
                    .child(
                        Button::new("archive-preview")
                            .label(preview_label)
                            .disabled(busy)
                            .loading(preview_loading)
                            .on_click(cx.listener(|this, _, _, cx| this.preview(cx))),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(88.)).child("输出目录"))
                    .child(
                        div().flex_1().child(
                            Input::new(&self.output_dir)
                                .aria_label("归档输出目录")
                                .disabled(busy),
                        ),
                    )
                    .child(
                        Button::new("archive-verify")
                            .label("复核输出")
                            .disabled(busy || !output_ready)
                            .loading(verify_loading)
                            .on_click(cx.listener(|this, _, _, cx| this.verify(cx))),
                    )
                    .child(
                        Button::new("archive-publish")
                            .label("批准并发布")
                            .disabled(!can_publish)
                            .loading(publish_loading)
                            .on_click(cx.listener(|this, _, _, cx| this.publish(cx))),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(
                        "材料根目录必须包含显式 selection.json，身份与时间窗只取自该文件。链接、路径穿越、空材料、超限、遗漏及审批后 selection.json 或材料变化都会拒绝。输出目录由原有导出逻辑原子发布。",
                    ),
            )
            .child(
                div()
                    .id("archive-notice")
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(notice.clone())
                    .h(px(42.))
                    .overflow_y_scroll()
                    .child(notice),
            )
            .child(preview)
            .child(verification)
    }
}

fn path_input(
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut Context<ExperimentArchivePanel>,
) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
}

fn experiment_identity_lines(info: &ExperimentInfo) -> Vec<String> {
    let versions = if info.versions.is_empty() {
        "无".to_owned()
    } else {
        info.versions
            .iter()
            .map(|(name, version)| format!("{name}={version}"))
            .collect::<Vec<_>>()
            .join("、")
    };
    vec![
        format!(
            "车辆 {} · 工况 {} · 批次 {} · 实验编号 {}",
            display_or_unknown(&info.vehicle),
            display_or_unknown(&info.condition),
            display_or_unknown(&info.batch),
            display_or_unknown(&info.experiment_id),
        ),
        format!(
            "时间窗 {}..{} ms（{} ms） · 软件版本 {} · 版本清单 {}",
            info.started_at_unix_ms,
            info.finished_at_unix_ms,
            info.finished_at_unix_ms
                .saturating_sub(info.started_at_unix_ms),
            display_or_unknown(&info.software_version),
            versions,
        ),
    ]
}

fn identity_lines(
    info: &ExperimentInfo,
    selection_sha256: &str,
    source_sha256: &str,
    archive_sha256: &str,
) -> Vec<String> {
    let mut lines = experiment_identity_lines(info);
    lines.push(format!("selection.json 摘要 {selection_sha256}"));
    lines.push(format!("源材料摘要 {source_sha256}"));
    lines.push(format!("归档内容摘要 {archive_sha256}"));
    lines
}

fn display_or_unknown(value: &str) -> &str {
    let value = value.trim();
    if value.is_empty() { "未设置" } else { value }
}

fn verification_summary(verification: &Verification) -> String {
    format!(
        "{} 份录制，{} 条事件，{} 条 CDFX 差异，类别 {}",
        verification.recordings.len(),
        verification.events,
        verification.cdfx_changes,
        verification.kind.as_str()
    )
}

fn verification_issue_lines(verification: &Verification) -> Vec<String> {
    let mut lines = Vec::new();
    for path in &verification.missing {
        lines.push(format!("缺件 · {path}"));
    }
    for issue in &verification.tampered {
        lines.push(format!("篡改 · {} · {}", issue.path, issue.detail));
    }
    for path in &verification.unexpected {
        lines.push(format!("未声明文件 · {path}"));
    }
    for issue in &verification.invalid {
        lines.push(format!("无效 · {} · {}", issue.path, issue.detail));
    }
    for axis in &verification.unsupported_axes {
        lines.push(format!("未支持轴 · {} -> {}", axis.owner, axis.reference));
    }
    for recording in &verification.recordings {
        lines.push(format!(
            "录制 · {} · {} 行 · {} 通道 · 时间 {:?}..{:?} µs",
            recording.path,
            recording.rows,
            recording.channels.len(),
            recording.first_time_us,
            recording.last_time_us,
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::{ExperimentInfo, experiment_identity_lines, identity_lines};

    #[test]
    fn identity_lines_show_selection_identity_window_and_digests() {
        let info = ExperimentInfo::new("车A", "怠速", "B-01")
            .with_identifier("exp-001")
            .with_window(1_000, 2_000)
            .with_software("0.5.0")
            .with_version("daemon", "0.5.0");
        let lines = identity_lines(&info, "selection-sha", "source-sha", "archive-sha");
        assert_eq!(
            lines,
            vec![
                "车辆 车A · 工况 怠速 · 批次 B-01 · 实验编号 exp-001",
                "时间窗 1000..2000 ms（1000 ms） · 软件版本 0.5.0 · 版本清单 daemon=0.5.0",
                "selection.json 摘要 selection-sha",
                "源材料摘要 source-sha",
                "归档内容摘要 archive-sha",
            ]
        );
    }

    #[test]
    fn identity_lines_mark_blank_fields_and_clamp_invalid_window() {
        let info = ExperimentInfo::new("", " ", "B-01")
            .with_window(2_000, 1_000)
            .with_software(" ");
        let lines = experiment_identity_lines(&info);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("车辆 未设置"));
        assert!(lines[0].contains("工况 未设置"));
        assert!(lines[1].contains("时间窗 2000..1000 ms（0 ms）"));
        assert!(lines[1].contains("软件版本 未设置"));
        assert!(lines[1].contains("版本清单 无"));
    }
}
