//! 人工批准后的工作台视图协作执行与脱敏 JSON。
//!
//! 本模块把 `workbench.pages`、`workbench.selection` 与
//! `workbench.timeline_cursors` 三个受限协议动作映射到工作台内存操作。审批快照
//! 必须与当前页、选量、分组、游标和展示开关完全一致。
//!
//! JSON 只包含审批快照及已选信号的游标读数，不包含采集缓存、连接状态、日志、
//! 设备端点或文件路径。路径样式文本会被替换为固定占位符。所有修改都在校验后
//! 执行，成功修改后只做不会失败的 JSON 渲染。

use openape_proto::{
    AssistedAction, WorkbenchPageOperation as PageOp, WorkbenchSelectionOperation as SelectionOp,
    WorkbenchTimelineOperation as TimelineOp,
};
use openape_workbench::{
    WorkspaceView,
    assisted_view::{
        AssistedViewAction, AssistedViewSnapshot, CursorBounds, CursorReadout, CursorSample,
        apply_view_action, cursor_readout,
    },
};
use serde_json::{Value, json};

const CURSOR_READOUT_SCHEMA_VERSION: u32 = 1;
const MAX_CURSOR_IDS: usize = 256;
const REDACTED: &str = "[redacted]";

const ERROR_SHAPE: &str = "MCP_ARGUMENT: 工作台视图操作参数与 operation 不匹配";
const ERROR_UNSUPPORTED: &str = "MCP_ARGUMENT: 请求不是受限工作台视图操作";
const ERROR_STALE: &str = "MCP_STOP: 工作台视图已改变，需重新预览并审批";
const ERROR_NO_CURSOR_RANGE: &str = "MCP_ARGUMENT: 当前没有可用游标范围";
const ERROR_CURSOR_RANGE: &str = "MCP_ARGUMENT: 游标时间超出当前范围";
const ERROR_UNSELECTED: &str = "MCP_ARGUMENT: 只能读取当前页已选信号";
const ERROR_DUPLICATE_ID: &str = "MCP_ARGUMENT: 游标读数信号不得重复";
const ERROR_NO_ACTIVE_PAGE: &str = "MCP_ARGUMENT: 当前工作台没有工况页";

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
    let request = map_action(action)?;
    let current = AssistedViewSnapshot::capture(data, *cursors);
    if &current != approved {
        return Err(ERROR_STALE.to_owned());
    }

    match request {
        ViewRequest::Snapshot => Ok(snapshot_json(&current)),
        ViewRequest::Readout { ids, a_us, b_us } => {
            validate_selected_ids(&current, &ids)?;
            let bounds = required_bounds(range)?;
            if !bounds.contains(a_us) || !bounds.contains(b_us) {
                return Err(ERROR_CURSOR_RANGE.to_owned());
            }
            let readout = cursor_readout(data, ids.as_slice(), [Some(a_us), Some(b_us)]);
            Ok(cursor_readout_json(&readout))
        }
        ViewRequest::Apply(view_action) => {
            let bounds = if matches!(&view_action, AssistedViewAction::SetCursors { .. }) {
                required_bounds(range)?
            } else {
                neutral_bounds()?
            };
            let change = apply_view_action(data, cursors, approved, &view_action, bounds)
                .map_err(|error| error.to_string())?;
            Ok(snapshot_json(&change.snapshot))
        }
    }
}

fn map_action(action: &AssistedAction) -> Result<ViewRequest, String> {
    match action {
        AssistedAction::WorkbenchPages {
            operation,
            index,
            target,
            name,
            id,
            move_item,
        } => match (*operation, index, target, name, id, move_item) {
            (PageOp::Snapshot, None, None, None, None, None) => Ok(ViewRequest::Snapshot),
            (PageOp::ClosePage, None, None, None, None, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::ClosePage))
            }
            (PageOp::ShowPage, Some(index), None, None, None, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::ShowPage {
                    index: *index,
                }))
            }
            (PageOp::AddPage, None, None, Some(name), None, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::AddPage {
                    name: name.clone(),
                }))
            }
            (PageOp::RenamePage, None, None, Some(name), None, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::RenamePage {
                    name: name.clone(),
                }))
            }
            (PageOp::MovePage, Some(index), None, None, None, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::MovePage {
                    index: *index,
                }))
            }
            (PageOp::CopySelectionToPage, None, Some(target), None, None, None) => Ok(
                ViewRequest::Apply(AssistedViewAction::CopySelectionToPage { target: *target }),
            ),
            (PageOp::MoveSelectionToPage, None, Some(target), None, None, None) => Ok(
                ViewRequest::Apply(AssistedViewAction::MoveSelectionToPage { target: *target }),
            ),
            (PageOp::TransferSignal, None, Some(target), None, Some(id), Some(move_item)) => {
                Ok(ViewRequest::Apply(AssistedViewAction::TransferSignal {
                    id: id.clone(),
                    target: *target,
                    move_item: *move_item,
                }))
            }
            _ => Err(ERROR_SHAPE.to_owned()),
        },
        AssistedAction::WorkbenchSelection { operation, id } => match (*operation, id) {
            (SelectionOp::Snapshot, None) => Ok(ViewRequest::Snapshot),
            (SelectionOp::ToggleSignal, Some(id)) => {
                Ok(ViewRequest::Apply(AssistedViewAction::ToggleSignal {
                    id: id.clone(),
                }))
            }
            (SelectionOp::RemoveSignal, Some(id)) => {
                Ok(ViewRequest::Apply(AssistedViewAction::RemoveSignal {
                    id: id.clone(),
                }))
            }
            (SelectionOp::ClearSelection, None) => {
                Ok(ViewRequest::Apply(AssistedViewAction::ClearSelection))
            }
            (SelectionOp::ToggleCoaxis, Some(id)) => {
                Ok(ViewRequest::Apply(AssistedViewAction::ToggleCoaxis {
                    id: id.clone(),
                }))
            }
            _ => Err(ERROR_SHAPE.to_owned()),
        },
        AssistedAction::WorkbenchTimelineCursors {
            operation,
            ids,
            a_us,
            b_us,
        } => match (*operation, ids, a_us, b_us) {
            (TimelineOp::Snapshot, ids, None, None) if ids.is_empty() => Ok(ViewRequest::Snapshot),
            (TimelineOp::Readout, ids, Some(a_us), Some(b_us))
                if !ids.is_empty() && ids.len() <= MAX_CURSOR_IDS =>
            {
                Ok(ViewRequest::Readout {
                    ids: ids.clone(),
                    a_us: *a_us,
                    b_us: *b_us,
                })
            }
            (TimelineOp::SetCursors, ids, a_us, b_us)
                if ids.is_empty() && (a_us.is_some() || b_us.is_some()) =>
            {
                Ok(ViewRequest::Apply(AssistedViewAction::SetCursors {
                    a_us: *a_us,
                    b_us: *b_us,
                }))
            }
            (TimelineOp::ClearCursors, ids, None, None) if ids.is_empty() => {
                Ok(ViewRequest::Apply(AssistedViewAction::ClearCursors))
            }
            _ => Err(ERROR_SHAPE.to_owned()),
        },
        _ => Err(ERROR_UNSUPPORTED.to_owned()),
    }
}

fn validate_selected_ids(snapshot: &AssistedViewSnapshot, ids: &[String]) -> Result<(), String> {
    let page = snapshot
        .pages
        .get(snapshot.active_page)
        .ok_or_else(|| ERROR_NO_ACTIVE_PAGE.to_owned())?;
    for (index, id) in ids.iter().enumerate() {
        if ids[..index].iter().any(|seen| seen == id) {
            return Err(ERROR_DUPLICATE_ID.to_owned());
        }
        if !page.selected.iter().any(|selected| selected == id) {
            return Err(ERROR_UNSELECTED.to_owned());
        }
    }
    Ok(())
}

fn required_bounds(range: Option<(u64, u64)>) -> Result<CursorBounds, String> {
    let (start_us, end_us) = range.ok_or_else(|| ERROR_NO_CURSOR_RANGE.to_owned())?;
    CursorBounds::new(start_us, end_us).map_err(|error| error.to_string())
}

fn neutral_bounds() -> Result<CursorBounds, String> {
    CursorBounds::new(0, 1).map_err(|error| error.to_string())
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

fn has_windows_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.windows(3).enumerate().any(|(position, window)| {
        window[0].is_ascii_alphabetic()
            && window[1] == b':'
            && matches!(window[2], b'\\' | b'/')
            && (position == 0 || !bytes[position - 1].is_ascii_alphanumeric())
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
        assert_eq!(error, ERROR_UNSELECTED);
        assert_eq!(AssistedViewSnapshot::capture(&data, cursors), approved);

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
        assert_eq!(error, ERROR_NO_CURSOR_RANGE);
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
            Err(ERROR_SHAPE.to_owned())
        );
        assert_eq!(AssistedViewSnapshot::capture(&data, cursors), approved);

        assert!(data.set_chart_hidden(true));
        let snapshot = AssistedAction::WorkbenchSelection {
            operation: SelectionOp::Snapshot,
            id: None,
        };
        assert_eq!(
            apply(&snapshot, &mut data, &mut cursors, &approved, None),
            Err(ERROR_STALE.to_owned())
        );
        let unsupported = AssistedAction::SessionStatus {};
        let approved = AssistedViewSnapshot::capture(&data, cursors);
        assert_eq!(
            apply(&unsupported, &mut data, &mut cursors, &approved, None),
            Err(ERROR_UNSUPPORTED.to_owned())
        );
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
}
