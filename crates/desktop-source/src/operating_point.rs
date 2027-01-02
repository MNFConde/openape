//! 工作点的本机命令。输入仅含当前工作台数据，输出无符号、路径、凭据或写入命令。
mod stream;
#[cfg(test)]
mod udp;
use crate::point_request::Request;
use openape_workbench::{
    operating_point::{Draft, Edit, Grid, Preview},
    selection::{Cell, CellRect},
};
use serde_json::json;
use sha2::{Digest, Sha256};
pub use stream::{Stream, replay_breaks};

/// 固定拒绝原因，禁止拼接外部输入。
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Rejection {
    /// 信号、维度或物理轴无效。
    Binding,
    /// 已声明信号单位与物理轴不一致。
    Unit,
    /// 选区为空、离散或过大。
    Selection,
    /// 草稿超限或非法。
    Range,
    /// 编辑器忙或正在确认写入。
    Busy,
    /// 绑定、草稿、依赖或批次已变化。
    Stale,
    /// 同源回放数据不可用。
    Replay,
    /// 操作前无法开始本机记录。
    Audit,
    /// 草稿可能已变化，必须人工核对。
    Unknown,
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Binding => {
                "MCP_ARGUMENT: 请核对本页信号、已读一维轴和 Curve/Map 的维度及递增顺序"
            }
            Self::Unit => "MCP_ARGUMENT: 信号单位与物理轴不一致，请选择同单位信号",
            Self::Selection => "MCP_ARGUMENT: 请在目标表框选 1 至 256 格连续矩形",
            Self::Range => "MCP_ARGUMENT: 工作点表格超限、数值无效或超出量程",
            Self::Busy => "MCP_STOP: 请等待编辑器空闲并取消待确认写入",
            Self::Stale => "MCP_CONFLICT: 绑定、选区、草稿或历史已变化，请重新绑定或预览",
            Self::Audit => "MCP_STOP: 无法建立本机操作记录",
            Self::Unknown => "MCP_UNKNOWN: 请人工核对草稿和任务历史，禁止重复应用",
            Self::Replay => "MCP_STOP: 请等待同源回放就绪并检查信号、时间及样本上限",
        })
    }
}
impl std::error::Error for Rejection {}

/// 人工点击复用桌面任务历史。自动刷新工作点和采样不产生控制任务。
pub fn manual<T>(
    dir: &std::path::Path,
    request: Request,
    run: impl FnOnce() -> Result<T, Rejection>,
) -> Result<T, Rejection> {
    request.validate().map_err(|_| Rejection::Binding)?;
    crate::assist::manual::local(
        dir,
        openape_proto::AssistedAction::CalibrationOperatingPoint { request },
        Rejection::Audit,
        Rejection::Unknown,
        run,
    )
}

/// 对审批依赖作长度分隔摘要；不把内容返回到协作通道。
pub fn fingerprint(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part.len().to_le_bytes());
        hash.update(part.as_bytes());
    }
    use std::fmt::Write as _;
    let mut out = String::with_capacity(64);
    for b in hash.finalize() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 只允许绑定当前页实际已选的信号。返回信号 ID 及其对应的物理轴表序号。
pub fn bound_axes(
    request: &Request,
    data: &openape_workbench::Workbench,
) -> Result<Vec<(String, u8)>, Rejection> {
    request.validate().map_err(|_| Rejection::Binding)?;
    let Request::Bind {
        x,
        y,
        x_axis,
        y_axis,
        ..
    } = *request
    else {
        return Err(Rejection::Binding);
    };
    std::iter::once((x, x_axis))
        .chain(y.zip(y_axis))
        .map(|(index, sheet)| {
            let id = data
                .selected()
                .get(usize::from(index))
                .ok_or(Rejection::Binding)?;
            Ok((id.clone(), sheet))
        })
        .collect()
}

/// 从现有网格选区建立只读差异。拒绝洞、跨行错列、越界和离散多选。
pub fn preview(
    grid: Grid,
    values: &[f64],
    bounds: (Option<f64>, Option<f64>),
    cells: impl Iterator<Item = Cell>,
    request: &Request,
) -> Result<Preview, Rejection> {
    let edit = match request {
        Request::Smooth { .. } => Edit::Smooth,
        Request::Interpolate { .. } => Edit::Interpolate,
        _ => return Err(Rejection::Selection),
    };
    let selected: Vec<_> = cells.take(257).collect();
    let first = *selected.first().ok_or(Rejection::Selection)?;
    let last = *selected.last().ok_or(Rejection::Selection)?;
    let rect = CellRect::between(first, last);
    if selected.len() > 256 || !rect.cells().eq(selected) {
        return Err(Rejection::Selection);
    }
    Draft::new(grid, values, bounds)
        .map_err(|_| Rejection::Range)?
        .preview(rect, edit)
        .map_err(|_| Rejection::Range)
}

/// 有界差异回执，顺序与网格相同。
pub fn preview_json(sheet: u8, preview: &Preview) -> String {
    let changes: Vec<_> = preview
        .changes()
        .iter()
        .map(|c| json!({"row":c.cell.row,"col":c.cell.col,"before":c.before,"after":c.after}))
        .collect();
    json!({"sheet":sheet,"draft_only":true,"changes":changes}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::Playback;
    use openape_workbench::{Point, Raw};
    #[tokio::test]
    async fn human_draft_commands_record_distinct_results_without_exposing_values() {
        use openape_history::History;
        use openape_proto::TaskQuery;
        let (dir, ()) =
            crate::package::create_unique(&std::env::temp_dir(), "point-commands", |p| {
                std::fs::create_dir(p)
            })
            .unwrap();
        let request = Request::Apply { sheet: 1 };
        let private = "engine-secret=123.456";
        assert_eq!(manual(&dir, request, || Ok(private)), Ok(private));
        assert_eq!(
            manual::<()>(&dir, request, || Err(Rejection::Stale)),
            Err(Rejection::Stale)
        );
        let reader = History::open(&dir).unwrap();
        let page = reader.page(TaskQuery::default()).await.unwrap();
        assert!(!page.history_loss);
        assert!(!serde_json::to_string(&page).unwrap().contains(private));
        let mut tasks = std::collections::BTreeMap::new();
        for e in page.events.iter().rev() {
            assert!(!e.incomplete);
            assert_eq!(e.method, "calibration.operating_point");
            let list = tasks.entry(&e.task).or_insert_with(Vec::new);
            assert_eq!(e.step, list.len() as u64 + 1);
            list.push(e.phase.as_str());
        }
        assert_eq!(tasks.len(), 2);
        let mut ends = tasks
            .values()
            .map(|steps| {
                assert_eq!(steps[0], "intent_shown");
                *steps.last().unwrap()
            })
            .collect::<Vec<_>>();
        ends.sort();
        assert_eq!(ends, ["done", "failed"]);
        drop(reader);
        let bad = dir.join("tasks.sqlite3");
        assert_eq!(
            manual::<()>(&bad, request, || panic!("未建立记录时禁止修改草稿")),
            Err(Rejection::Audit)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    mod coincident;

    fn playback(id: &str, points: &[(u64, f64)]) -> Playback {
        Playback {
            path: format!("set/{id}.mf4").into(),
            id: id.into(),
            unit: String::new(),
            points: points.to_vec(),
        }
    }
    fn stream() -> Stream {
        Stream::new(
            Grid::new(&[2, 3], &[0., 1., 3.], Some(&[1., 2.])).unwrap(),
            "x",
            Some("y"),
        )
        .unwrap()
    }
    #[test]
    fn two_axis_replay_matches_live_and_honors_short_pauses() {
        let tracks = [
            playback("x", &[(1, 0.), (11, 1.), (21, 3.)]),
            playback("y", &[(1, 1.), (11, 2.), (21, 1.)]),
        ];
        let mut live = stream();
        for i in 0..3 {
            for track in &tracks {
                let (time_us, value) = track.points[i];
                live.observe(
                    &track.id,
                    Point {
                        time_us,
                        value,
                        raw: Raw::Daq(value),
                    },
                );
            }
        }
        let mut replay = stream();
        replay.replay(&tracks, &[]).unwrap();
        assert_eq!(replay.position(), live.position());
        assert_eq!(replay.dwell_us(), [10, 0, 0, 0, 10, 0]);
        assert_eq!(replay.dwell_us(), live.dwell_us());
        let mut paused = stream();
        paused.replay(&tracks, &[5, 11]).unwrap();
        assert_eq!(paused.dwell_us(), [0, 0, 0, 0, 10, 0]);
        let binding = Request::Bind {
            sheet: 0,
            x: 0,
            y: Some(1),
            x_axis: 1,
            y_axis: Some(2),
        };
        let receipt = paused.query(&binding, true, true);
        assert!(!receipt.contains("mf4"));
        let value: serde_json::Value = serde_json::from_str(&receipt).unwrap();
        assert!(value["position"].is_null());
        assert_eq!(value["max_dwell_us"], 10);
        assert_eq!(value["peak_us"], json!([0, 0, 0, 0, 10, 0]));
        assert_eq!(value["heat_shape"], json!([2, 3]));
    }
    #[test]
    fn replay_rejects_mixed_or_missing_source() {
        let mut tracks = [playback("x", &[(1, 0.)]), playback("y", &[(1, 1.)])];
        tracks[1].path = "other/y.mf4".into();
        assert_eq!(stream().replay(&tracks, &[]), Err(Rejection::Replay));
        assert_eq!(stream().replay(&tracks[..1], &[]), Err(Rejection::Replay));
    }
    #[test]
    fn preview_rejects_holes_and_preserves_original() {
        let grid = Grid::new(&[3], &[0., 1., 3.], None).unwrap();
        let req = Request::Interpolate { sheet: 0 };
        let values = [0., 0., 6.];
        let run = |cols: Vec<usize>| {
            preview(
                grid.clone(),
                &values,
                (None, None),
                cols.into_iter().map(|c| Cell::new(0, c)),
                &req,
            )
        };
        assert_eq!(run(vec![0, 2]).unwrap_err(), Rejection::Selection);
        assert_eq!(run(vec![0; 257]).unwrap_err(), Rejection::Selection);
        let p = run(vec![0, 1, 2]).unwrap();
        assert_eq!(p.changes()[0].after, 2.);
        assert_eq!(values, [0., 0., 6.]);
        assert_ne!(fingerprint(&["a", "bc"]), fingerprint(&["ab", "c"]));
    }

    #[test]
    fn recorded_map_pause_reopens_without_bridging_or_private_paths() {
        use crate::recording::live::Recorder;
        use openape_workbench::Event;
        let root = std::env::temp_dir().join(format!("openape-point-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let mut rec = Recorder::start(root.clone(), &["x".into(), "y".into()]).unwrap();
        let mut live = stream();
        for time_us in [0, 100, 200, 300, 400, 500] {
            if matches!(time_us, 200 | 400) {
                rec.toggle_pause();
                live.gap();
            }
            for (id, value) in [("x", 0.), ("y", 1.)] {
                let p = Point {
                    time_us,
                    value,
                    raw: Raw::Daq(value),
                };
                rec.observe(&Event::Value(id.into(), p));
                if !rec.paused() {
                    live.observe(id, p);
                }
            }
        }
        let done = rec.finish().unwrap();
        let paths = done.last.iter().map(|t| t.path.clone()).collect::<Vec<_>>();
        let breaks = replay_breaks(&paths).unwrap();
        let mut replay = stream();
        replay.replay(&done.last, &breaks).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(breaks, [200, 400]);
        assert_eq!(replay.dwell_us(), [200, 0, 0, 0, 0, 0]);
        assert_eq!(replay.dwell_us(), live.dwell_us());
        assert_eq!(replay.position(), live.position());
    }

    #[test]
    fn invalid_and_expired_pairs_clear_position_without_adding_dwell() {
        let mut live = stream();
        let p = |time_us, value| Point {
            time_us,
            value,
            raw: Raw::Daq(value),
        };
        assert!(!live.observe("other", p(1, 1.)));
        live.observe("x", p(1, 0.));
        assert_eq!(live.position(), None);
        live.observe("y", p(1, 1.));
        assert!(live.position().is_some());
        live.observe("x", p(0, 0.));
        assert_eq!(live.position(), None);
        live.observe("x", p(800000, 1.));
        assert_eq!(live.position(), None);
        live.observe("y", p(800000, 1.));
        assert!(live.position().is_some());
        live.observe("x", p(800001, f64::NAN));
        assert_eq!(live.position(), None);
        assert_eq!(live.dwell_us(), [0; 6]);
    }

    #[test]
    fn sim_map_axes_use_physical_distance_and_never_commit_local_changes() {
        use openape_sim_ecu::{SimEcu, SimEcuConfig, calibration};
        let mut ecu = SimEcu::new(SimEcuConfig::default_ids());
        calibration::install(&mut ecu);
        let map = calibration::fixture("cal_map_f32").unwrap();
        let axis = |id: &str| {
            calibration::fixture(id)
                .unwrap()
                .read_physical(&ecu)
                .unwrap()
        };
        let x = axis(map.axes[1]);
        let y = axis(map.axes[0]);
        assert_eq!(x, [0., 1000., 2500., 5000.]);
        assert_eq!(y, [-20., 25., 100.]);
        let grid = Grid::new(map.dims, &x, Some(&y)).unwrap();
        let mut tracking = Stream::new(grid.clone(), "A/rpm", Some("A/temperature")).unwrap();
        for (time_us, rpm, temp) in [(0, 1000., 25.), (10000, 2500., 100.)] {
            for (id, value) in [("A/rpm", rpm), ("A/temperature", temp)] {
                tracking.observe(
                    id,
                    Point {
                        time_us,
                        value,
                        raw: Raw::Daq(value),
                    },
                );
            }
        }
        assert_eq!(tracking.position().unwrap().cell, Cell::new(2, 2));
        assert_eq!(tracking.dwell_us()[5], 10000);
        let values = map.read_physical(&ecu).unwrap();
        let rect = CellRect::between(Cell::new(0, 0), Cell::new(2, 3));
        let mut draft = Draft::new(grid, &values, (Some(map.min), Some(map.max))).unwrap();
        let diff = draft.preview(rect, Edit::Interpolate).unwrap();
        draft.apply(diff).unwrap();
        assert!((draft.values()[5] - 4.6).abs() < 1e-12);
        assert_eq!(map.read_physical(&ecu).unwrap(), values);
        assert!(draft.undo());
        assert_eq!(draft.values(), values);
    }

    #[test]
    fn stale_duplicate_cannot_restart_interrupted_curve() {
        let grid = Grid::new(&[2], &[0., 1.], None).unwrap();
        let mut stream = Stream::new(grid, "A/rpm", None).unwrap();
        let sample = |time_us| Point {
            time_us,
            value: 0.,
            raw: Raw::Can(0),
        };
        assert!(stream.observe("A/rpm", sample(100)));
        assert!(!stream.observe("A/rpm", sample(100)));
        stream.gap();
        assert!(!stream.observe("A/rpm", sample(100)));
        assert_eq!(stream.position(), None);
        assert!(stream.observe("A/rpm", sample(300)));
        assert_eq!(stream.dwell_us(), [0, 0]);
        assert!(stream.observe("A/rpm", sample(333)));
        assert_eq!(stream.dwell_us(), [33, 0]);
        assert_eq!(stream.replay(&[], &[]), Err(Rejection::Replay));
    }

    #[test]
    fn rectangular_preview_keeps_outside_cells_and_rejects_stale_application() {
        let grid = Grid::new(&[3, 5], &[0., 1., 2., 5., 9.], Some(&[0., 1., 4.])).unwrap();
        let original = [
            90., 0., 99., 8., 91., 92., 99., 99., 99., 93., 94., 4., 99., 20., 95.,
        ];
        let bounds = (Some(0.), Some(100.));
        let rect = CellRect::between(Cell::new(2, 3), Cell::new(0, 1));
        let req = Request::Interpolate { sheet: 0 };
        let display = preview(grid.clone(), &original, bounds, rect.cells(), &req).unwrap();
        let mut draft = Draft::new(grid, &original, bounds).unwrap();
        let approved = draft.preview(rect, Edit::Interpolate).unwrap();
        assert_eq!(display.changes(), approved.changes());
        assert_eq!(
            draft.apply(display),
            Err(openape_workbench::operating_point::Error::StalePreview)
        );
        assert_eq!(draft.values(), original);
        let stale = draft.preview(rect, Edit::Smooth).unwrap();
        draft.apply(approved).unwrap();
        assert_eq!(
            draft.values(),
            [
                90., 0., 2., 8., 91., 92., 1., 3.5, 11., 93., 94., 4., 8., 20., 95.
            ]
        );
        assert!(draft.undo());
        assert_eq!(draft.values(), original);
        assert_eq!(
            draft.apply(stale),
            Err(openape_workbench::operating_point::Error::StalePreview)
        );
        assert!(!draft.undo());
    }

    #[test]
    fn selection_limit_is_inclusive_and_does_not_wrap_to_next_row() {
        let axis: Vec<_> = (0..257).map(f64::from).collect();
        let grid = Grid::new(&[257], &axis, None).unwrap();
        let check = |row, end| {
            preview(
                grid.clone(),
                &axis,
                (None, None),
                (1..=end).map(|c| Cell::new(row, c)),
                &Request::Smooth { sheet: 0 },
            )
        };
        let valid = check(0, 256).unwrap();
        assert_eq!(valid.changes().first().unwrap().cell, Cell::new(0, 1));
        assert_eq!(valid.changes().last().unwrap().cell, Cell::new(0, 256));
        assert_eq!(check(0, 257).unwrap_err(), Rejection::Selection);
        assert_eq!(check(1, 256).unwrap_err(), Rejection::Range);
        assert_eq!(
            preview(
                grid,
                &axis,
                (None, None),
                [Cell::new(0, 257)].into_iter(),
                &Request::Smooth { sheet: 0 }
            )
            .unwrap_err(),
            Rejection::Range
        );
    }
}
