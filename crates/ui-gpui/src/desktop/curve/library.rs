//! 录制目录、分段选择和异步重开。
use super::*;
use recordings::{OpenRequest, Scope};
use std::path::PathBuf;
impl CurvePanel {
    pub(in crate::desktop) fn approved_segment(&self) -> Option<PathBuf> {
        let list = &self.recordings;
        if list.loading || list.opening.is_some() || !list.open {
            return None;
        }
        Some(
            list.entries
                .get(list.selected?)?
                .segments
                .last()?
                .path
                .clone(),
        )
    }
    pub(super) fn refresh_recordings(&mut self, cx: &mut Context<Self>) {
        if self.recordings.loading {
            return;
        }
        let root = match crate::desktop::recording_root() {
            Ok(root) => root,
            Err(error) => {
                self.recordings.root = None;
                self.recordings.message = format!("录制目录不可用 · {error}");
                cx.notify();
                return;
            }
        };
        self.recordings.root = Some(root.clone());
        self.recordings.loading = true;
        self.recordings.message = "正在读取录制列表…".into();
        cx.notify();

        let task = tokio::task::spawn_blocking(move || recordings::load_recordings(&root));
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(|error| format!("读取线程失败：{error}"))
                .and_then(|result| result);
            let _ = this.update(cx, |panel, cx| {
                panel.recordings.loading = false;
                match result {
                    Ok(entries) => {
                        let selected_path = panel
                            .recordings
                            .selected
                            .and_then(|index| panel.recordings.entries.get(index))
                            .map(|entry| entry.path.clone());
                        panel.recordings.selected = selected_path
                            .and_then(|path| entries.iter().position(|entry| entry.path == path));
                        let count = entries.len();
                        panel.recordings.entries = entries;
                        panel.recordings.message = if count == 0 {
                            "录制目录中暂无已完成录制".into()
                        } else {
                            format!("共 {count} 项录制 · 可打开末段或按分段重开")
                        };
                    }
                    Err(error) => {
                        panel.recordings.message = format!("读取录制列表失败 · {error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_recording(
        &mut self,
        path: PathBuf,
        scope: Scope,
        entry_index: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.open_with_reply(path, scope, entry_index, None, cx);
    }
    pub(in crate::desktop) fn open_approved_segment(
        &mut self,
        path: PathBuf,
        reply: crate::desktop::assist::RecordingReply,
        cx: &mut Context<Self>,
    ) {
        self.open_with_reply(
            path,
            Scope::Segment,
            self.recordings.selected,
            Some(reply),
            cx,
        );
    }
    fn open_with_reply(
        &mut self,
        path: PathBuf,
        scope: Scope,
        entry_index: Option<usize>,
        reply: Option<crate::desktop::assist::RecordingReply>,
        cx: &mut Context<Self>,
    ) {
        if self.recordings.opening.is_some() {
            return;
        }
        let blocked = {
            let model = self.model.read(cx);
            if model.recording.is_some() {
                Some("录制进行中，停止录制后再打开回放")
            } else if model.saving {
                Some("正在保存录制，请稍后再打开回放")
            } else {
                None
            }
        };
        if let Some(reason) = blocked {
            self.recordings.message = reason.to_owned();
            cx.notify();
            return;
        }

        let title = match scope {
            Scope::Latest => "末段回放",
            Scope::Segment => "单段回放",
        };
        self.recordings.opening = Some(OpenRequest {
            path: path.clone(),
            scope,
        });
        self.recordings.message = format!("正在后台打开{title}…");
        self.model.update(cx, |model, cx| {
            model.notice = format!("正在重开录制 · {}", path.display());
            cx.notify();
        });
        cx.notify();

        let task = tokio::task::spawn_blocking(move || {
            openape_desktop_source::recording::open_playback(&path)
                .map_err(|error| error.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(|error| format!("回放线程失败：{error}"))
                .and_then(|result| result);
            let _ = this.update(cx, |panel, cx| {
                panel.recordings.opening = None;
                let mut receipt = Err("MCP_RECORDING: 无法打开已选分段，请核对本机状态".to_owned());
                match result {
                    Ok(playback) => {
                        let blocked = {
                            let model = panel.model.read(cx);
                            if model.recording.is_some() {
                                Some("录制已开始，未切换回放；请停止录制后重试")
                            } else if model.saving {
                                Some("录制正在保存，未切换回放；请稍后重试")
                            } else {
                                None
                            }
                        };
                        if let Some(reason) = blocked {
                            panel.recordings.message = reason.to_owned();
                            panel.model.update(cx, |model, cx| {
                                model.notice = reason.to_owned();
                                cx.notify();
                            });
                        } else {
                            let tracks = playback.len();
                            receipt = Ok(format!("已重开录制 · {tracks} 路"));
                            let points = playback
                                .iter()
                                .map(|track| track.points.len())
                                .sum::<usize>();
                            panel.interaction.reset();
                            panel.recordings.selected =
                                entry_index.filter(|index| *index < panel.recordings.entries.len());
                            let message = format!("{title} · {tracks} 路 · {points} 点");
                            panel.recordings.message = message.clone();
                            panel.model.update(cx, |model, cx| {
                                model.set_replay(playback, cx);
                                model.notice = message;
                                cx.notify();
                            });
                        }
                    }
                    Err(error) => {
                        let message = format!("回放打开失败 · {error}");
                        panel.recordings.message = message.clone();
                        panel.model.update(cx, |model, cx| {
                            model.notice = message;
                            cx.notify();
                        });
                    }
                }
                if let Some(tx) = reply {
                    let _ = tx.send(receipt);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn recording_area(
        &self,
        view: Entity<CurvePanel>,
        theme: &Theme,
        open_locked: bool,
        list_height: f32,
    ) -> AnyElement {
        let border = theme.border;
        let muted = theme.muted_foreground;
        let background = theme.background;
        let root_hint = self
            .recordings
            .root
            .as_ref()
            .map(|root| root.display().to_string())
            .unwrap_or_else(|| "未定位录制目录".into());
        let status = if self.recordings.loading && self.recordings.entries.is_empty() {
            "正在读取录制列表…".to_owned()
        } else if !self.recordings.message.is_empty() {
            self.recordings.message.clone()
        } else if self.recordings.entries.is_empty() {
            "暂无已完成录制".to_owned()
        } else {
            format!("共 {} 项录制", self.recordings.entries.len())
        };
        let status = if open_locked {
            format!("{status} · 录制或保存中暂不可回放")
        } else {
            status
        };

        let refresh_view = view.clone();
        let toggle_view = view.clone();
        let toolbar = h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("录制回放"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(muted)
                    .id("recording-list-status")
                    .role(gpui::accesskit::Role::Label)
                    .aria_value(status.clone())
                    .child(status),
            )
            .child(
                Button::new("recordings-refresh")
                    .xsmall()
                    .ghost()
                    .label(if self.recordings.loading {
                        "读取中…"
                    } else {
                        "刷新"
                    })
                    .loading(self.recordings.loading)
                    .disabled(self.recordings.loading)
                    .on_click(move |_, _, cx| {
                        refresh_view.update(cx, |panel, cx| panel.refresh_recordings(cx));
                    }),
            )
            .child(
                Button::new("recordings-toggle")
                    .xsmall()
                    .ghost()
                    .label(if self.recordings.open {
                        "收起列表"
                    } else {
                        "录制列表"
                    })
                    .on_click(move |_, _, cx| {
                        toggle_view.update(cx, |panel, cx| {
                            panel.recordings.open = !panel.recordings.open;
                            let opened = panel.recordings.open;
                            cx.notify();
                            if opened {
                                panel.refresh_recordings(cx);
                            }
                        });
                    }),
            );

        let list = self.recordings.open.then(|| {
            let open_enabled = !open_locked && self.recordings.opening.is_none();
            let body = if self.recordings.loading && self.recordings.entries.is_empty() {
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("正在后台读取录制目录…")
                    .into_any_element()
            } else if self.recordings.entries.is_empty() {
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("录制目录中暂无已完成录制"),
                    )
                    .child(div().text_xs().text_color(muted).child(root_hint.clone()))
                    .into_any_element()
            } else {
                let mut cards = v_flex()
                    .id("recording-list")
                    .w_full()
                    .max_h(px(list_height))
                    .overflow_y_scroll()
                    .gap_1();
                for (index, entry) in self.recordings.entries.iter().enumerate() {
                    let expanded = self.recordings.selected == Some(index);
                    let select_view = view.clone();
                    let whole_view = view.clone();
                    let whole_path = entry.path.clone();
                    let whole_loading = self.recordings.is_opening_latest(&entry.path);
                    let select_label = if expanded {
                        "收起分段".to_owned()
                    } else {
                        format!("分段 {}", entry.segments.len())
                    };
                    let mut card = v_flex()
                        .w_full()
                        .p_1()
                        .gap_1()
                        .rounded_md()
                        .border_1()
                        .border_color(if expanded {
                            border
                        } else {
                            border.opacity(0.45)
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .child(entry.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(format!("{} 段", entry.segments.len())),
                                )
                                .child(
                                    Button::new(format!("recording-select-{index}"))
                                        .xsmall()
                                        .ghost()
                                        .label(select_label)
                                        .on_click(move |_, _, cx| {
                                            select_view.update(cx, |panel, cx| {
                                                panel.recordings.selected =
                                                    if panel.recordings.selected == Some(index) {
                                                        None
                                                    } else {
                                                        Some(index)
                                                    };
                                                cx.notify();
                                            });
                                        }),
                                )
                                .child(
                                    Button::new(format!("recording-whole-{index}"))
                                        .xsmall()
                                        .ghost()
                                        .label("打开末段")
                                        .disabled(!open_enabled)
                                        .loading(whole_loading)
                                        .on_click(move |_, _, cx| {
                                            whole_view.update(cx, |panel, cx| {
                                                panel.open_recording(
                                                    whole_path.clone(),
                                                    Scope::Latest,
                                                    Some(index),
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        );
                    if expanded {
                        let segments =
                            entry
                                .segments
                                .iter()
                                .enumerate()
                                .map(|(segment_index, segment)| {
                                    let segment_view = view.clone();
                                    let segment_path = segment.path.clone();
                                    let segment_loading =
                                        self.recordings.is_opening_segment(&segment.path);
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .w(px(54.))
                                                .flex_none()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(format!("第 {} 段", segment_index + 1)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .child(segment.name.clone()),
                                        )
                                        .child(
                                            Button::new(format!(
                                                "recording-segment-{index}-{segment_index}"
                                            ))
                                            .xsmall()
                                            .ghost()
                                            .label("单段重开")
                                            .disabled(!open_enabled)
                                            .loading(segment_loading)
                                            .on_click(move |_, _, cx| {
                                                segment_view.update(cx, |panel, cx| {
                                                    panel.open_recording(
                                                        segment_path.clone(),
                                                        Scope::Segment,
                                                        Some(index),
                                                        cx,
                                                    );
                                                });
                                            }),
                                        )
                                        .into_any_element()
                                })
                                .collect::<Vec<_>>();
                        card = card.child(v_flex().w_full().pl_4().gap_1().children(segments));
                    }
                    cards = cards.child(card);
                }
                cards.into_any_element()
            };
            v_flex()
                .w_full()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(format!(
                            "目录 {} · 打开末段读取最新完成分段，分段可逐段重开",
                            root_hint
                        )),
                )
                .child(body)
                .into_any_element()
        });

        v_flex()
            .w_full()
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(background)
            .child(toolbar)
            .children(list)
            .into_any_element()
    }
}
