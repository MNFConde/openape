//! 人工批准后的工作台视图协作执行与脱敏 JSON。
//!
//! 本模块把 `workbench.pages`、`workbench.selection` 与
//! `workbench.timeline_cursors` 三个受限协议动作映射到工作台内存操作。审批快照
//! 必须与当前页、选量、分组、游标和展示开关完全一致。
//!
//! JSON 只包含审批快照及已选信号的游标读数，不包含采集缓存、连接状态、日志、
//! 设备端点或文件路径。路径样式文本会被替换为固定占位符。所有修改都在校验后
//! 执行，成功修改后只做不会失败的 JSON 渲染。

use crate::assist_read::has_windows_path;
use openape_proto::{
    AssistedAction, WorkbenchPageOperation as PageOp, WorkbenchSelectionOperation as SelectionOp,
    WorkbenchTimelineOperation as TimelineOp,
};
use openape_workbench::{
    WorkspaceView,
    assisted_view::{
        AssistedViewAction, AssistedViewSnapshot, CursorReadout, CursorSample, ViewError,
        ViewErrorKind, apply_view_command,
    },
};
use serde_json::{Value, json};

const CURSOR_READOUT_SCHEMA_VERSION: u32 = 1;
const MAX_CURSOR_IDS: usize = 256;
const REDACTED: &str = "[redacted]";

enum ViewRequest {
    Snapshot,
    Readout {
        ids: Vec<String>,
        a_us: u64,
        b_us: u64,
    },
    Apply(AssistedViewAction),
}

/// 将审批快照编码为稳定、脱敏的 JSON。
///
/// 只输出布局、选量、分组、标定符号、游标和展示开关。采样值、流状态、错误
/// 原因、设备端点和文件系统信息均不进入结果。
#[must_use]
pub fn snapshot_json(snapshot: &AssistedViewSnapshot) -> String {
    let pages = snapshot
        .pages
        .iter()
        .map(|page| {
            let groups = page
                .groups
                .iter()
                .map(|group| {
                    json!({
                        "name": redact_view_text(&group.name),
                        "members": redact_text_list(&group.members),
                        "collapsed": group.collapsed,
                    })
                })
                .collect::<Vec<_>>();
            json!({
                "name": redact_view_text(&page.name),
                "selected": redact_text_list(&page.selected),
                "shared": redact_text_list(&page.shared),
                "calibrations_a": redact_text_list(&page.calibrations_a),
                "calibrations_b": redact_text_list(&page.calibrations_b),
                "groups": groups,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "schema_version": snapshot.schema_version,
        "view": view_name(snapshot.view),
        "active_page": snapshot.active_page,
        "page_revision": snapshot.page_revision,
        "pages": pages,
        "chart_hidden": snapshot.chart_hidden,
        "preview_paused": snapshot.preview_paused,
        "cursors": [snapshot.cursors[0], snapshot.cursors[1]],
    })
    .to_string()
}

/// 将双游标读数编码为稳定、脱敏、有限的 JSON。
///
/// 非有限物理值或差值输出为 `null`。行顺序与请求中的已选信号顺序一致。
#[must_use]
pub fn cursor_readout_json(readout: &CursorReadout) -> String {
    let rows = readout
        .rows
        .iter()
        .map(|row| {
            json!({
                "id": redact_view_text(&row.id),
                "a": sample_json(row.a),
                "b": sample_json(row.b),
                "delta": finite_json(row.delta),
            })
        })
        .collect::<Vec<_>>();
    let rows = Value::Array(rows);
    let time_delta_us = readout
        .time_delta_us
        .map_or_else(|| "null".to_owned(), |value| value.to_string());
    format!(
        r#"{{"schema_version":{CURSOR_READOUT_SCHEMA_VERSION},"time_delta_us":{time_delta_us},"rows":{rows}}}"#
    )
}

/// 在审批快照匹配后执行一个受限工作台视图动作。
///
/// 页面和选量操作不依赖采样数据或游标范围。设置游标与游标读数要求有效
/// `range`。读数动作只允许读取审批快照中当前页的已选信号，未选信号会在任何
/// 样本访问前被拒绝。失败发生在修改之前，修改成功后不再返回错误。
pub fn apply(
    action: &openape_proto::AssistedAction,
    data: &mut openape_workbench::Workbench,
    cursors: &mut [Option<u64>; 2],
    approved: &openape_workbench::assisted_view::AssistedViewSnapshot,
    range: Option<(u64, u64)>,
) -> Result<String, String> {
    ViewRequest::try_from(action)
        .and_then(|request| match request {
            ViewRequest::Snapshot => {
                approved.verify(data, *cursors)?;
                Ok(snapshot_json(approved))
            }
            ViewRequest::Readout { ids, a_us, b_us } => {
                let readout =
                    approved.approved_readout(data, *cursors, &ids, [a_us, b_us], range)?;
                Ok(cursor_readout_json(&readout))
            }
            ViewRequest::Apply(command) => {
                let change = apply_view_command(data, cursors, approved, &command, range)?;
                Ok(snapshot_json(&change.snapshot))
            }
        })
        .map_err(|error| error.to_string())
}

impl TryFrom<&AssistedAction> for ViewRequest {
    type Error = ViewError;

    fn try_from(action: &AssistedAction) -> Result<Self, Self::Error> {
        match action {
            AssistedAction::WorkbenchPages {
                operation,
                index,
                target,
                name,
                id,
                move_item,
            } => Self::pages(
                *operation,
                *index,
                *target,
                name.as_deref(),
                id.as_deref(),
                *move_item,
            ),
            AssistedAction::WorkbenchSelection { operation, id } => {
                Self::selection(*operation, id.as_deref())
            }
            AssistedAction::WorkbenchTimelineCursors {
                operation,
                ids,
                a_us,
                b_us,
            } => Self::timeline(*operation, ids, *a_us, *b_us),
            _ => Err(ViewError::new(
                ViewErrorKind::Unsupported,
                "请求不是受限工作台视图操作",
            )),
        }
    }
}

impl ViewRequest {
    fn invalid_shape() -> ViewError {
        ViewError::new(
            ViewErrorKind::Invalid,
            "工作台视图操作参数与 operation 不匹配",
        )
    }

    fn pages(
        operation: PageOp,
        index: Option<usize>,
        target: Option<usize>,
        name: Option<&str>,
        id: Option<&str>,
        move_item: Option<bool>,
    ) -> Result<Self, ViewError> {
        match (operation, index, target, name, id, move_item) {
            (PageOp::Snapshot, None, None, None, None, None) => Ok(ViewRequest::Snapshot),
            (PageOp::ClosePage, None, None, None, None, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::ClosePage))
            }
            (PageOp::ShowPage, Some(index), None, None, None, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::ShowPage { index }))
            }
            (PageOp::AddPage, None, None, Some(name), None, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::AddPage {
                    name: name.to_owned(),
                }))
            }
            (PageOp::RenamePage, None, None, Some(name), None, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::RenamePage {
                    name: name.to_owned(),
                }))
            }
            (PageOp::MovePage, Some(index), None, None, None, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::MovePage { index }))
            }
            (PageOp::CopySelectionToPage, None, Some(target), None, None, None) => Ok(
                ViewRequest::Apply(AssistedViewAction::CopySelectionToPage { target }),
            ),
            (PageOp::MoveSelectionToPage, None, Some(target), None, None, None) => Ok(
                ViewRequest::Apply(AssistedViewAction::MoveSelectionToPage { target }),
            ),
            (PageOp::TransferSignal, None, Some(target), None, Some(id), Some(move_item)) => {
                Ok(ViewRequest::Apply(AssistedViewAction::TransferSignal {
                    id: id.to_owned(),
                    target,
                    move_item,
                }))
            }
            _ => Err(Self::invalid_shape()),
        }
    }

    fn selection(operation: SelectionOp, id: Option<&str>) -> Result<Self, ViewError> {
        match (operation, id) {
            (SelectionOp::Snapshot, None) => Ok(ViewRequest::Snapshot),
            (SelectionOp::ToggleSignal, Some(id)) => {
                Ok(ViewRequest::Apply(AssistedViewAction::ToggleSignal {
                    id: id.to_owned(),
                }))
            }
            (SelectionOp::RemoveSignal, Some(id)) => {
                Ok(ViewRequest::Apply(AssistedViewAction::RemoveSignal {
                    id: id.to_owned(),
                }))
            }
            (SelectionOp::ClearSelection, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::ClearSelection))
            }
            (SelectionOp::ToggleCoaxis, Some(id)) => {
                Ok(ViewRequest::Apply(AssistedViewAction::ToggleCoaxis {
                    id: id.to_owned(),
                }))
            }
            _ => Err(Self::invalid_shape()),
        }
    }

    fn timeline(
        operation: TimelineOp,
        ids: &[String],
        a_us: Option<u64>,
        b_us: Option<u64>,
    ) -> Result<Self, ViewError> {
        match (operation, ids, a_us, b_us) {
            (TimelineOp::Snapshot, [], None, None) => Ok(ViewRequest::Snapshot),
            (TimelineOp::Readout, ids, Some(a_us), Some(b_us))
                if !ids.is_empty() && ids.len() <= MAX_CURSOR_IDS =>
            {
                Ok(ViewRequest::Readout {
                    ids: ids.to_vec(),
                    a_us,
                    b_us,
                })
            }
            (TimelineOp::SetCursors, [], a_us, b_us) if a_us.is_some() || b_us.is_some() => {
                Ok(ViewRequest::Apply(AssistedViewAction::SetCursors {
                    a_us,
                    b_us,
                }))
            }
            (TimelineOp::ClearCursors, [], None, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::ClearCursors))
            }
            _ => Err(Self::invalid_shape()),
        }
    }
}

fn view_name(view: WorkspaceView) -> &'static str {
    match view {
        WorkspaceView::Observation => "observation",
        WorkspaceView::Calibration => "calibration",
        WorkspaceView::Mixed => "mixed",
    }
}

fn redact_text_list(values: &[String]) -> Vec<String> {
    values.iter().map(|value| redact_view_text(value)).collect()
}

fn redact_view_text(text: &str) -> String {
    if text.split_whitespace().any(is_path_token) {
        REDACTED.to_owned()
    } else {
        text.to_owned()
    }
}

fn is_path_token(raw: &str) -> bool {
    let token = raw.trim_matches(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                '"' | '\'' | '`' | '(' | '[' | '{' | ')' | ']' | '}' | ',' | ';'
            )
    });
    if token.is_empty() {
        return false;
    }
    if token.contains("://") || token.contains("\\\\") || has_windows_path(token) {
        return true;
    }
    let lower = token.to_ascii_lowercase();
    if lower.starts_with("file:") {
        return true;
    }
    let value = token
        .split_once('=')
        .map_or(token, |(_, value)| trim_value(value));
    if value.len() > 1
        && (value.starts_with('/')
            || value.starts_with("./")
            || value.starts_with("../")
            || value.starts_with("~/")
            || value.starts_with(".\\")
            || value.starts_with("..\\")
            || value.starts_with("~\\"))
    {
        return true;
    }
    value.char_indices().any(|(position, character)| {
        character == '/'
            && value[position + 1..].chars().next().is_some()
            && value[..position]
                .chars()
                .next_back()
                .is_some_and(|previous| {
                    matches!(previous, '(' | '[' | '{' | '=' | '"' | '\'' | '`')
                })
    })
}

fn trim_value(raw: &str) -> &str {
    raw.trim_matches(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                '"' | '\'' | '`' | '(' | '[' | '{' | ')' | ']' | '}' | ',' | ';'
            )
    })
}

fn sample_json(sample: Option<CursorSample>) -> Value {
    match sample {
        Some(sample) => json!({
            "time_us": sample.time_us,
            "value": finite_json(Some(sample.value)),
        }),
        None => Value::Null,
    }
}

fn finite_json(value: Option<f64>) -> Value {
    match value {
        Some(value) if value.is_finite() => Value::from(value),
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_workbench::{Event, Point, Raw, Workbench};
    use std::num::NonZeroUsize;

    fn workbench() -> Workbench {
        Workbench::new(NonZeroUsize::new(16).expect("容量"))
    }

    fn seed(data: &mut Workbench, id: &str, time_us: u64, value: f64) {
        data.apply(Event::Value(
            id.to_owned(),
            Point {
                time_us,
                raw: Raw::Can(value as i64),
                value,
            },
        ));
    }

    fn page_action(
        operation: PageOp,
        index: Option<usize>,
        target: Option<usize>,
        name: Option<&str>,
        id: Option<&str>,
        move_item: Option<bool>,
    ) -> AssistedAction {
        AssistedAction::WorkbenchPages {
            operation,
            index,
            target,
            name: name.map(str::to_owned),
            id: id.map(str::to_owned),
            move_item,
        }
    }

    fn timeline_action(
        operation: TimelineOp,
        ids: &[&str],
        a_us: Option<u64>,
        b_us: Option<u64>,
    ) -> AssistedAction {
        AssistedAction::WorkbenchTimelineCursors {
            operation,
            ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            a_us,
            b_us,
        }
    }

    #[test]
    fn snapshot_json_is_redacted_whitelisted_and_omits_unselected_samples() {
        let mut data = workbench();
        seed(&mut data, "A/rpm", 10, 100.0);
        seed(&mut data, "unselected", 10, 13579.25);
        assert!(data.toggle("A/rpm"));
        assert!(data.toggle_shared("A/rpm"));
        data.set_page_calibrations("A", vec!["cal_kp".to_owned()])
            .expect("标定符号");
        assert!(data.create_page_group("/home/alice/group"));
        data.set_page_group_members("/home/alice/group", &["A/rpm".to_owned()])
            .expect("分组成员");
        assert!(data.set_chart_hidden(true));
        data.set_preview_paused(true);
        data.apply(Event::Failed("/home/alice/daemon.log".to_owned()));

        let snapshot = AssistedViewSnapshot::capture(&data, [Some(10), None]);
        let raw = snapshot_json(&snapshot);
        assert!(!raw.contains("/home/alice"));
        assert!(!raw.contains("daemon.log"));
        assert!(!raw.contains("13579.25"));
        assert!(!raw.contains("\"unselected\""));

        let json: Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["view"], "observation");
        assert_eq!(json["pages"][0]["selected"][0], "A/rpm");
        assert_eq!(json["pages"][0]["shared"][0], "A/rpm");
        assert_eq!(json["pages"][0]["calibrations_a"][0], "cal_kp");
        assert_eq!(json["pages"][0]["groups"][0]["name"], REDACTED);
        assert_eq!(json["pages"][0]["groups"][0]["members"][0], "A/rpm");
        assert_eq!(json["chart_hidden"], true);
        assert_eq!(json["preview_paused"], true);
        assert_eq!(json["cursors"][0], 10);
        assert!(json["cursors"][1].is_null());
        assert!(json.get("status").is_none());
        assert!(json.get("counts").is_none());
    }

    #[test]
    fn non_cursor_actions_execute_without_samples_or_range() {
        let mut data = workbench();
        let mut cursors = [None, None];
        let approved = AssistedViewSnapshot::capture(&data, cursors);
        let action = page_action(PageOp::AddPage, None, None, Some("空页"), None, None);

        let raw = apply(&action, &mut data, &mut cursors, &approved, None).expect("无样本仍可建页");
        let json: Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["active_page"], 1);
        assert_eq!(json["pages"][1]["name"], "空页");
        assert_eq!(cursors, [None, None]);

        let approved = AssistedViewSnapshot::capture(&data, cursors);
        let snapshot = AssistedAction::WorkbenchSelection {
            operation: SelectionOp::Snapshot,
            id: None,
        };
        let raw =
            apply(&snapshot, &mut data, &mut cursors, &approved, None).expect("无样本仍可读取快照");
        assert!(raw.contains("\"active_page\":1"));
    }

    #[test]
    fn readout_rejects_unselected_signals_before_reading_samples() {
        let mut data = workbench();
        for (id, time_us, value) in [
            ("can:a", 10, 1.0),
            ("can:a", 20, 2.0),
            ("can:b", 10, 999.0),
            ("can:c", 10, 30.0),
            ("can:c", 20, 30.0),
        ] {
            seed(&mut data, id, time_us, value);
        }
        assert!(data.toggle("can:a"));
        assert!(data.toggle("can:c"));
        let mut cursors = [None, None];
        let approved = AssistedViewSnapshot::capture(&data, cursors);

        let unselected = timeline_action(TimelineOp::Readout, &["can:b"], Some(15), Some(25));
        let error = apply(
            &unselected,
            &mut data,
            &mut cursors,
            &approved,
            Some((0, 30)),
        )
        .expect_err("不得读取未选信号");
        assert_eq!(error, "MCP_ARGUMENT: 只能读取当前页已选信号");
        assert_eq!(AssistedViewSnapshot::capture(&data, cursors), approved);

        for (ids, error) in [
            (vec!["can:a", "can:a"], "MCP_ARGUMENT: 游标读数信号不得重复"),
            (vec!["can:a"], "MCP_ARGUMENT: 游标时间超出当前范围"),
        ] {
            let request = timeline_action(TimelineOp::Readout, &ids, Some(15), Some(31));
            assert_eq!(
                apply(&request, &mut data, &mut cursors, &approved, Some((0, 30)))
                    .expect_err("无效读数"),
                error
            );
            assert_eq!(AssistedViewSnapshot::capture(&data, cursors), approved);
        }

        let selected =
            timeline_action(TimelineOp::Readout, &["can:c", "can:a"], Some(15), Some(25));
        let raw = apply(&selected, &mut data, &mut cursors, &approved, Some((0, 30)))
            .expect("已选信号读数");
        assert!(!raw.contains("can:b"));
        assert!(!raw.contains("999.0"));
        let json: Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["time_delta_us"], 10);
        assert_eq!(json["rows"][0]["id"], "can:c");
        assert_eq!(json["rows"][1]["id"], "can:a");
        assert_eq!(json["rows"][1]["a"]["value"], 1.0);
        assert_eq!(json["rows"][1]["b"]["value"], 2.0);
        assert_eq!(json["rows"][1]["delta"], 1.0);
        assert_eq!(AssistedViewSnapshot::capture(&data, cursors), approved);
    }

    #[test]
    fn cursor_actions_require_range_and_fail_before_mutation() {
        let mut data = workbench();
        let mut cursors = [Some(5), Some(6)];
        let approved = AssistedViewSnapshot::capture(&data, cursors);
        let set = timeline_action(TimelineOp::SetCursors, &[], Some(10), None);

        let error =
            apply(&set, &mut data, &mut cursors, &approved, None).expect_err("无范围不得设置游标");
        assert_eq!(error, "MCP_ARGUMENT: 当前没有可用游标范围");
        assert_eq!(cursors, [Some(5), Some(6)]);
        assert_eq!(AssistedViewSnapshot::capture(&data, cursors), approved);

        let raw =
            apply(&set, &mut data, &mut cursors, &approved, Some((0, 20))).expect("范围内设置游标");
        let json: Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(cursors, [Some(10), None]);
        assert_eq!(json["cursors"][0], 10);
        assert!(json["cursors"][1].is_null());

        let approved = AssistedViewSnapshot::capture(&data, cursors);
        let clear = timeline_action(TimelineOp::ClearCursors, &[], None, None);
        let raw =
            apply(&clear, &mut data, &mut cursors, &approved, None).expect("无数据仍可清游标");
        let json: Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(cursors, [None, None]);
        assert!(json["cursors"][0].is_null());
        assert!(json["cursors"][1].is_null());
    }

    #[test]
    fn stale_or_malformed_actions_never_modify_state() {
        let mut data = workbench();
        let mut cursors = [None, None];
        let approved = AssistedViewSnapshot::capture(&data, cursors);
        let malformed = page_action(PageOp::ShowPage, None, Some(0), None, None, None);
        assert_eq!(
            apply(&malformed, &mut data, &mut cursors, &approved, None),
            Err("MCP_ARGUMENT: 工作台视图操作参数与 operation 不匹配".to_owned())
        );
        assert_eq!(AssistedViewSnapshot::capture(&data, cursors), approved);

        assert!(data.set_chart_hidden(true));
        let snapshot = AssistedAction::WorkbenchSelection {
            operation: SelectionOp::Snapshot,
            id: None,
        };
        assert_eq!(
            apply(&snapshot, &mut data, &mut cursors, &approved, None),
            Err("MCP_STOP: 工作台视图已改变，需重新预览并审批".to_owned())
        );
        let unsupported = AssistedAction::SessionStatus {};
        let approved = AssistedViewSnapshot::capture(&data, cursors);
        assert_eq!(
            apply(&unsupported, &mut data, &mut cursors, &approved, None),
            Err("MCP_ARGUMENT: 请求不是受限工作台视图操作".to_owned())
        );
    }

    #[test]
    fn view_redacts_whole_labels_but_preserves_non_drive_colons() {
        for label in [r"rpm (d:\private)", "rpm file=a:/secret", "file:private"] {
            assert_eq!(redact_view_text(label), REDACTED);
        }
        assert_eq!(redact_view_text("signal:/rpm"), "signal:/rpm");
    }

    #[test]
    fn readout_json_escapes_paths_and_maps_non_finite_values_to_null() {
        let readout = CursorReadout {
            time_delta_us: Some(-50),
            rows: vec![openape_workbench::assisted_view::CursorSignalReadout {
                id: "/home/alice/signal".to_owned(),
                a: Some(CursorSample {
                    time_us: 10,
                    value: f64::NAN,
                }),
                b: Some(CursorSample {
                    time_us: 20,
                    value: f64::INFINITY,
                }),
                delta: Some(f64::NEG_INFINITY),
            }],
        };
        let raw = cursor_readout_json(&readout);
        assert!(!raw.contains("/home/alice"));
        let json: Value = serde_json::from_str(&raw).expect("有效 JSON");
        assert_eq!(json["time_delta_us"], -50);
        assert_eq!(json["rows"][0]["id"], REDACTED);
        assert!(json["rows"][0]["a"]["value"].is_null());
        assert!(json["rows"][0]["b"]["value"].is_null());
        assert!(json["rows"][0]["delta"].is_null());
    }

    #[test]
    fn direct_and_protocol_cursor_commands_agree_at_boundaries() {
        use openape_workbench::assisted_view::{CursorBounds, apply_view_action};
        for time in [0, 9, 10, 11, 20, 21, u64::MAX] {
            for stale in [false, true] {
                let mut direct = workbench();
                let mut remote = workbench();
                let approved = AssistedViewSnapshot::capture(&direct, [None; 2]);
                let mut left = [stale.then_some(1), None];
                let mut right = left;
                let local = apply_view_action(
                    &mut direct,
                    &mut left,
                    &approved,
                    &AssistedViewAction::SetCursors {
                        a_us: Some(time),
                        b_us: None,
                    },
                    CursorBounds::new(10, 20).expect("范围"),
                )
                .map(|change| snapshot_json(&change.snapshot))
                .map_err(|e| e.to_string());
                let protocol = apply(
                    &timeline_action(TimelineOp::SetCursors, &[], Some(time), None),
                    &mut remote,
                    &mut right,
                    &approved,
                    Some((10, 20)),
                );
                assert_eq!(local, protocol);
                assert_eq!(left, right);
                assert_eq!(protocol.is_ok(), !stale && (10..=20).contains(&time));
            }
        }
    }
}
