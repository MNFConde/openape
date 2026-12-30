//! 工作台人工界面与 MCP 共用的只读视图和受限操作。
//!
//! 本模块只处理工况页、选量、页内分组元数据、游标和展示开关。审批快照不包含
//! 实时样本、设备端点、文件路径或日志，因此后台继续采集不会使审批失效。调用方
//! 负责协议序列化、权限确认和把错误映射到现有 MCP 回执。

use crate::{Workbench, WorkspaceView};
use std::fmt;

/// 当前审批快照的结构版本。
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;
/// 工况名和分组名允许的最大 Unicode 标量字符数。
pub const MAX_NAME_CHARS: usize = 64;
/// 受限操作可接受的信号 ID 最大 Unicode 标量字符数。
pub const MAX_SIGNAL_ID_CHARS: usize = 256;

/// 可供人工确认并绑定后续操作的稳定工作台视图。
///
/// 快照只记录界面状态。采集点、流状态、连接信息、本地路径和日志不进入快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssistedViewSnapshot {
    /// 快照结构版本，对应 [`SNAPSHOT_SCHEMA_VERSION`]。
    pub schema_version: u32,
    /// 当前工作台视图。
    pub view: WorkspaceView,
    /// 当前活动工况页下标。
    pub active_page: usize,
    /// 工况页布局和成员编辑的单调版本。
    pub page_revision: u64,
    /// 按显示顺序排列的工况页。
    pub pages: Vec<AssistedPageSnapshot>,
    /// 图表是否隐藏。
    pub chart_hidden: bool,
    /// 预览是否暂停。
    pub preview_paused: bool,
    /// 界面持有的 A、B 游标时间，单位微秒。
    pub cursors: [Option<u64>; 2],
}

impl AssistedViewSnapshot {
    /// 从工作台和界面游标状态构建完整审批快照。
    ///
    /// 此方法只复制元数据，不复制采样历史，也不访问设备或文件系统。
    pub fn capture(data: &Workbench, cursors: [Option<u64>; 2]) -> Self {
        let groups = data.all_page_groups();
        let pages = data
            .page_members()
            .zip(data.page_shared_members())
            .zip(data.page_calibration_members())
            .zip(groups)
            .map(
                |(
                    (((name, selected), (_, shared)), (_, calibrations_a, calibrations_b)),
                    groups,
                )| {
                    AssistedPageSnapshot {
                        name: name.to_owned(),
                        selected: selected.to_vec(),
                        shared: shared.to_vec(),
                        calibrations_a: calibrations_a.to_vec(),
                        calibrations_b: calibrations_b.to_vec(),
                        groups: groups
                            .into_iter()
                            .map(|(name, members, collapsed)| AssistedGroupSnapshot {
                                name,
                                members,
                                collapsed,
                            })
                            .collect(),
                    }
                },
            )
            .collect();
        Self {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            view: data.view,
            active_page: data.active_page(),
            page_revision: data.page_group_revision(),
            pages,
            chart_hidden: data.chart_hidden(),
            preview_paused: data.preview_paused(),
            cursors,
        }
    }
}

/// 单个工况页的稳定元数据快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssistedPageSnapshot {
    /// 工况名。
    pub name: String,
    /// 页内选中的信号 ID，保持显示顺序。
    pub selected: Vec<String>,
    /// 页内显式共轴成员，保持界面顺序。
    pub shared: Vec<String>,
    /// A 通道标定量符号，保持页内顺序。
    pub calibrations_a: Vec<String>,
    /// B 通道标定量符号，保持页内顺序。
    pub calibrations_b: Vec<String>,
    /// 页内分组，空组名表示固定位于末尾的未分组。
    pub groups: Vec<AssistedGroupSnapshot>,
}

/// 单个页内分组的元数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssistedGroupSnapshot {
    /// 分组名，空串表示未分组。
    pub name: String,
    /// 分组成员，保持页内选量顺序。
    pub members: Vec<String>,
    /// 分组是否折叠。
    pub collapsed: bool,
}

/// MCP 只读工具可直接返回的完整视图。
///
/// 审批只应保存 [`Self::snapshot`]，实时读数仅供展示。
#[derive(Clone, Debug, PartialEq)]
pub struct AssistedViewReadout {
    /// 稳定界面快照。
    pub snapshot: AssistedViewSnapshot,
    /// 当前活动页的双游标读数。
    pub cursor_readout: CursorReadout,
}

/// 采集当前只读视图和活动页双游标读数。
pub fn read_assisted_view(data: &Workbench, cursors: [Option<u64>; 2]) -> AssistedViewReadout {
    AssistedViewReadout {
        snapshot: AssistedViewSnapshot::capture(data, cursors),
        cursor_readout: cursor_readout(data, data.selected(), cursors),
    }
}

/// 双游标读数。
#[derive(Clone, Debug, PartialEq)]
pub struct CursorReadout {
    /// B 游标时间减 A 游标时间，允许为负；任一端缺失时为 `None`。
    pub time_delta_us: Option<i128>,
    /// 按调用方给定顺序排列的各路读数。
    pub rows: Vec<CursorSignalReadout>,
}

/// 单个信号在 A、B 游标处的读数。
#[derive(Clone, Debug, PartialEq)]
pub struct CursorSignalReadout {
    /// 信号 ID。
    pub id: String,
    /// A 游标处不晚于指针时刻的最后一个样本。
    pub a: Option<CursorSample>,
    /// B 游标处不晚于指针时刻的最后一个样本。
    pub b: Option<CursorSample>,
    /// B 值减 A 值；任一端缺失时为 `None`。
    pub delta: Option<f64>,
}

/// 游标处的一条只读样本投影。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorSample {
    /// 实际采用的样本时间，单位微秒。
    pub time_us: u64,
    /// 已换算的物理值。
    pub value: f64,
}

/// 按给定顺序返回 A、B 游标读数，不插值也不外推。
///
/// 每次取值沿用工作台的“不晚于时刻的最后一点”语义；只有两端均有样本时才计算
/// 值差。A、B 时间可以任意排序，时间差始终为 B 减 A。
pub fn cursor_readout<S: AsRef<str>>(
    data: &Workbench,
    ids: &[S],
    cursors: [Option<u64>; 2],
) -> CursorReadout {
    let rows = ids
        .iter()
        .map(|id| {
            let id = id.as_ref();
            let a = cursors[0]
                .and_then(|time_us| data.read_at(id, time_us))
                .map(|point| CursorSample {
                    time_us: point.time_us,
                    value: point.value,
                });
            let b = cursors[1]
                .and_then(|time_us| data.read_at(id, time_us))
                .map(|point| CursorSample {
                    time_us: point.time_us,
                    value: point.value,
                });
            CursorSignalReadout {
                id: id.to_owned(),
                a,
                b,
                delta: a.zip(b).map(|(a, b)| b.value - a.value),
            }
        })
        .collect();
    CursorReadout {
        time_delta_us: cursors[0]
            .zip(cursors[1])
            .map(|(a, b)| i128::from(b) - i128::from(a)),
        rows,
    }
}

/// 可放置游标的闭区间时间范围，单位微秒。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorBounds {
    start_us: u64,
    end_us: u64,
}

impl CursorBounds {
    /// 创建非空且方向正确的游标范围。
    pub fn new(start_us: u64, end_us: u64) -> Result<Self, ViewError> {
        if end_us <= start_us {
            return Err(ViewError::invalid("游标范围必须满足结束时间晚于开始时间"));
        }
        Ok(Self { start_us, end_us })
    }

    /// 范围起点，可放置。
    pub fn start_us(&self) -> u64 {
        self.start_us
    }

    /// 范围终点，可放置。
    pub fn end_us(&self) -> u64 {
        self.end_us
    }

    /// 判断时间是否位于闭区间内。
    pub fn contains(&self, time_us: u64) -> bool {
        (self.start_us..=self.end_us).contains(&time_us)
    }
}

/// 受限界面操作。调用方只能构造这些明确变体，不能传递任意操作字符串。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssistedViewAction {
    /// 切换到指定工况页。
    ShowPage {
        /// 目标页下标。
        index: usize,
    },
    /// 新建空工况页并切换过去。
    AddPage {
        /// 新页名称。
        name: String,
    },
    /// 重命名当前页。
    RenamePage {
        /// 新页名称。
        name: String,
    },
    /// 移动当前页到指定位置并继续显示。
    MovePage {
        /// 目标页下标。
        index: usize,
    },
    /// 关闭当前页，至少保留一页。
    ClosePage,
    /// 把当前页选量复制到另一页。
    CopySelectionToPage {
        /// 目标页下标。
        target: usize,
    },
    /// 把当前页选量移动到另一页。
    MoveSelectionToPage {
        /// 目标页下标。
        target: usize,
    },
    /// 把当前页单条已选信号复制或移动到另一页。
    TransferSignal {
        /// 当前页已选信号 ID。
        id: String,
        /// 目标页下标。
        target: usize,
        /// `true` 表示移动，`false` 表示复制。
        move_item: bool,
    },
    /// 切换当前页一条信号的选中状态。
    ToggleSignal {
        /// 信号 ID。
        id: String,
    },
    /// 从当前页移除一条已选信号。
    RemoveSignal {
        /// 当前页已选信号 ID。
        id: String,
    },
    /// 清空当前页选量和共轴状态。
    ClearSelection,
    /// 切换当前页一条已选信号的共轴状态。
    ToggleCoaxis {
        /// 当前页已选信号 ID。
        id: String,
    },
    /// 同时设置 A、B 游标。
    SetCursors {
        /// A 游标时间。
        a_us: Option<u64>,
        /// B 游标时间。
        b_us: Option<u64>,
    },
    /// 清除 A、B 游标。
    ClearCursors,
    /// 设置图表是否隐藏。
    SetChartHidden {
        /// 是否隐藏图表。
        hidden: bool,
    },
    /// 设置预览是否暂停。
    SetPreviewPaused {
        /// 是否暂停预览。
        paused: bool,
    },
}

/// 一次受限操作的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssistedViewChange {
    /// 操作是否实际改变了快照。
    pub changed: bool,
    /// 操作后的完整快照。
    pub snapshot: AssistedViewSnapshot,
}

/// 受限操作失败类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewErrorKind {
    /// 参数格式、名称或目标关系无效。
    Invalid,
    /// 人工审批后界面状态已经改变。
    Stale,
    /// 页下标或游标时间越界。
    OutOfBounds,
    /// 目标信号、分页或分组在当前状态中不存在。
    NotFound,
    /// 当前状态不允许该操作，例如关闭最后一个工况页。
    Unsupported,
}

/// 受限操作错误，可直接映射为现有 MCP 错误回执。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewError {
    /// 错误类别。
    pub kind: ViewErrorKind,
    /// 不含用户原始输入、路径或日志的说明。
    pub detail: String,
}

impl ViewError {
    /// 构造稳定错误。
    pub fn new(kind: ViewErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    /// 映射到现有 MCP 错误前缀。
    ///
    /// 只有 [`ViewErrorKind::Stale`] 对应 `MCP_STOP`，其余参数或状态错误对应
    /// `MCP_ARGUMENT`。
    pub fn code(&self) -> &'static str {
        match self.kind {
            ViewErrorKind::Stale => "MCP_STOP",
            ViewErrorKind::Invalid
            | ViewErrorKind::OutOfBounds
            | ViewErrorKind::NotFound
            | ViewErrorKind::Unsupported => "MCP_ARGUMENT",
        }
    }

    fn invalid(detail: impl Into<String>) -> Self {
        Self::new(ViewErrorKind::Invalid, detail)
    }

    fn stale() -> Self {
        Self::new(ViewErrorKind::Stale, "工作台视图已改变，需重新预览并审批")
    }
}

impl fmt::Display for ViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.detail)
    }
}

impl std::error::Error for ViewError {}

/// 核对人工审批快照后执行一条受限操作。
///
/// 先比较完整快照，任何页、选量、分组、标定选量、展示开关或游标变化都会返回
/// [`ViewErrorKind::Stale`]。参数在修改前完成校验，失败不会产生部分修改。操作只
/// 修改内存中的工作台视图和传入游标数组，不访问设备、订阅、文件系统或日志。
pub fn apply_view_action(
    data: &mut Workbench,
    cursors: &mut [Option<u64>; 2],
    approved: &AssistedViewSnapshot,
    action: &AssistedViewAction,
    bounds: CursorBounds,
) -> Result<AssistedViewChange, ViewError> {
    let before = AssistedViewSnapshot::capture(data, *cursors);
    if approved != &before {
        return Err(ViewError::stale());
    }
    validate_action(&before, action, bounds)?;

    let mut next_cursors = *cursors;
    match action {
        AssistedViewAction::ShowPage { index } => {
            if !data.show_page(*index) {
                return Err(ViewError::new(
                    ViewErrorKind::OutOfBounds,
                    "目标工况页不存在",
                ));
            }
        }
        AssistedViewAction::AddPage { name } => {
            if !data.add_page(name) {
                return Err(ViewError::invalid("工况页名称无效或重复"));
            }
        }
        AssistedViewAction::RenamePage { name } => {
            if !data.rename_page(name) {
                return Err(ViewError::invalid("工况页名称无效或重复"));
            }
        }
        AssistedViewAction::MovePage { index } => {
            if !data.move_page(*index) {
                return Err(ViewError::new(
                    ViewErrorKind::OutOfBounds,
                    "目标工况页不存在",
                ));
            }
        }
        AssistedViewAction::ClosePage => {
            if !data.close_page() {
                return Err(ViewError::new(
                    ViewErrorKind::Unsupported,
                    "最后一个工况页不能关闭",
                ));
            }
        }
        AssistedViewAction::CopySelectionToPage { target } => {
            if !data.copy_selected_to_page(*target) {
                return Err(ViewError::new(
                    ViewErrorKind::Invalid,
                    "目标工况页不可用或当前页没有选量",
                ));
            }
        }
        AssistedViewAction::MoveSelectionToPage { target } => {
            if !data.move_selected_to_page(*target) {
                return Err(ViewError::new(
                    ViewErrorKind::Invalid,
                    "目标工况页不可用或当前页没有选量",
                ));
            }
        }
        AssistedViewAction::TransferSignal {
            id,
            target,
            move_item,
        } => {
            if !data.transfer_signal(id, *target, *move_item) {
                return Err(ViewError::new(
                    ViewErrorKind::NotFound,
                    "信号不在当前页或目标页已包含该信号",
                ));
            }
        }
        AssistedViewAction::ToggleSignal { id } => {
            let was_selected = active_page(&before)?.selected.contains(id);
            let added = data.toggle(id);
            if !was_selected && !added {
                return Err(ViewError::new(
                    ViewErrorKind::NotFound,
                    "当前工作台没有该信号",
                ));
            }
        }
        AssistedViewAction::RemoveSignal { id } => data.remove(id),
        AssistedViewAction::ClearSelection => data.clear(),
        AssistedViewAction::ToggleCoaxis { id } => {
            data.toggle_shared(id);
        }
        AssistedViewAction::SetCursors { a_us, b_us } => {
            next_cursors = [*a_us, *b_us];
        }
        AssistedViewAction::ClearCursors => {
            next_cursors = [None; 2];
        }
        AssistedViewAction::SetChartHidden { hidden } => {
            data.set_chart_hidden(*hidden);
        }
        AssistedViewAction::SetPreviewPaused { paused } => {
            data.set_preview_paused(*paused);
        }
    }

    let after = AssistedViewSnapshot::capture(data, next_cursors);
    *cursors = next_cursors;
    Ok(AssistedViewChange {
        changed: after != before,
        snapshot: after,
    })
}

fn active_page(snapshot: &AssistedViewSnapshot) -> Result<&AssistedPageSnapshot, ViewError> {
    snapshot
        .pages
        .get(snapshot.active_page)
        .ok_or_else(|| ViewError::new(ViewErrorKind::NotFound, "当前工况页不存在"))
}

fn validate_name(value: &str) -> Result<(), ViewError> {
    if value.trim().is_empty()
        || value.trim() != value
        || value.chars().count() > MAX_NAME_CHARS
        || value.chars().any(char::is_control)
    {
        return Err(ViewError::invalid(
            "名称须为 1～64 个字符，不得有首尾空白或控制字符",
        ));
    }
    Ok(())
}

fn validate_signal_id(value: &str) -> Result<(), ViewError> {
    if value.trim().is_empty()
        || value.chars().count() > MAX_SIGNAL_ID_CHARS
        || value.chars().any(char::is_control)
    {
        return Err(ViewError::invalid("信号 ID 为空、过长或含控制字符"));
    }
    Ok(())
}

fn validate_transfer_target(
    snapshot: &AssistedViewSnapshot,
    target: usize,
) -> Result<&AssistedPageSnapshot, ViewError> {
    if snapshot.active_page >= snapshot.pages.len() {
        return Err(ViewError::new(ViewErrorKind::NotFound, "当前工况页不存在"));
    }
    if target >= snapshot.pages.len() {
        return Err(ViewError::new(
            ViewErrorKind::OutOfBounds,
            "目标工况页不存在",
        ));
    }
    if target == snapshot.active_page {
        return Err(ViewError::invalid("目标工况页必须不同于当前页"));
    }
    snapshot
        .pages
        .get(target)
        .ok_or_else(|| ViewError::new(ViewErrorKind::OutOfBounds, "目标工况页不存在"))
}

fn validate_action(
    snapshot: &AssistedViewSnapshot,
    action: &AssistedViewAction,
    bounds: CursorBounds,
) -> Result<(), ViewError> {
    if snapshot.pages.is_empty() {
        return Err(ViewError::new(
            ViewErrorKind::NotFound,
            "当前工作台没有工况页",
        ));
    }
    match action {
        AssistedViewAction::ShowPage { index } | AssistedViewAction::MovePage { index } => {
            if *index >= snapshot.pages.len() {
                return Err(ViewError::new(
                    ViewErrorKind::OutOfBounds,
                    "目标工况页不存在",
                ));
            }
        }
        AssistedViewAction::AddPage { name } => {
            validate_name(name)?;
            if snapshot.pages.iter().any(|page| page.name == *name) {
                return Err(ViewError::invalid("工况页名称重复"));
            }
        }
        AssistedViewAction::RenamePage { name } => {
            validate_name(name)?;
            if snapshot
                .pages
                .iter()
                .enumerate()
                .any(|(index, page)| index != snapshot.active_page && page.name == *name)
            {
                return Err(ViewError::invalid("工况页名称重复"));
            }
        }
        AssistedViewAction::ClosePage => {
            if snapshot.pages.len() == 1 {
                return Err(ViewError::new(
                    ViewErrorKind::Unsupported,
                    "最后一个工况页不能关闭",
                ));
            }
        }
        AssistedViewAction::CopySelectionToPage { target }
        | AssistedViewAction::MoveSelectionToPage { target } => {
            validate_transfer_target(snapshot, *target)?;
            if active_page(snapshot)?.selected.is_empty() {
                return Err(ViewError::invalid("当前工况页没有选量"));
            }
        }
        AssistedViewAction::TransferSignal { id, target, .. } => {
            validate_signal_id(id)?;
            let target_page = validate_transfer_target(snapshot, *target)?;
            let source = active_page(snapshot)?;
            if !source.selected.contains(id) {
                return Err(ViewError::new(
                    ViewErrorKind::NotFound,
                    "信号不在当前工况页",
                ));
            }
            if target_page.selected.contains(id) {
                return Err(ViewError::invalid("目标工况页已包含该信号"));
            }
        }
        AssistedViewAction::ToggleSignal { id } => validate_signal_id(id)?,
        AssistedViewAction::RemoveSignal { id } | AssistedViewAction::ToggleCoaxis { id } => {
            validate_signal_id(id)?;
            if !active_page(snapshot)?.selected.contains(id) {
                return Err(ViewError::new(
                    ViewErrorKind::NotFound,
                    "信号不在当前工况页",
                ));
            }
        }
        AssistedViewAction::ClearSelection | AssistedViewAction::ClearCursors => {}
        AssistedViewAction::SetCursors { a_us, b_us } => {
            if bounds.end_us() <= bounds.start_us() {
                return Err(ViewError::invalid("游标范围无效"));
            }
            if a_us.is_some_and(|time_us| !bounds.contains(time_us))
                || b_us.is_some_and(|time_us| !bounds.contains(time_us))
            {
                return Err(ViewError::new(
                    ViewErrorKind::OutOfBounds,
                    "游标时间超出当前范围",
                ));
            }
        }
        AssistedViewAction::SetChartHidden { .. } | AssistedViewAction::SetPreviewPaused { .. } => {
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, Point, Raw};
    use std::num::NonZeroUsize;

    fn workbench(capacity: usize) -> Workbench {
        Workbench::new(NonZeroUsize::new(capacity).expect("容量"))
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

    fn bounds() -> CursorBounds {
        CursorBounds::new(0, 1_000).expect("范围")
    }

    #[test]
    fn snapshot_keeps_order_metadata_and_group_boundaries() {
        let mut data = workbench(8);
        seed(&mut data, "can:rpm", 10, 1_000.0);
        seed(&mut data, "xcp:rpm", 20, 1_010.0);
        assert!(data.toggle("can:rpm"));
        assert!(data.toggle("xcp:rpm"));
        assert!(data.toggle_shared("can:rpm"));
        data.set_page_calibrations("A", vec!["cal_kp".into()])
            .expect("A");
        data.set_page_calibrations("B", vec!["cal_mode".into()])
            .expect("B");
        assert!(data.create_page_group("动力"));
        data.set_page_group_members("动力", &["xcp:rpm".to_owned(), "can:rpm".to_owned()])
            .expect("成员");
        assert!(data.add_page("巡航"));
        assert!(data.show_page(0));
        data.view = WorkspaceView::Mixed;
        assert!(data.set_chart_hidden(true));
        data.set_preview_paused(true);

        let snapshot = AssistedViewSnapshot::capture(&data, [Some(100), Some(50)]);

        assert_eq!(snapshot.schema_version, SNAPSHOT_SCHEMA_VERSION);
        assert_eq!(snapshot.view, WorkspaceView::Mixed);
        assert_eq!(snapshot.active_page, 0);
        assert_eq!(snapshot.pages.len(), 2);
        assert!(snapshot.chart_hidden);
        assert!(snapshot.preview_paused);
        assert_eq!(snapshot.cursors, [Some(100), Some(50)]);
        assert_eq!(snapshot.pages[0].name, "工况 1");
        assert_eq!(snapshot.pages[0].selected, ["xcp:rpm", "can:rpm"]);
        assert_eq!(snapshot.pages[0].shared, ["can:rpm"]);
        assert_eq!(snapshot.pages[0].calibrations_a, ["cal_kp"]);
        assert_eq!(snapshot.pages[0].calibrations_b, ["cal_mode"]);
        assert_eq!(
            snapshot.pages[0].groups,
            vec![
                AssistedGroupSnapshot {
                    name: "动力".into(),
                    members: vec!["xcp:rpm".into(), "can:rpm".into()],
                    collapsed: false,
                },
                AssistedGroupSnapshot {
                    name: String::new(),
                    members: Vec::new(),
                    collapsed: false,
                },
            ]
        );
        assert_eq!(snapshot.pages[1].name, "巡航");
        assert!(snapshot.pages[1].selected.is_empty());
        assert!(!format!("{snapshot:?}").contains("1000.0"));
    }

    #[test]
    fn ingest_changes_readout_but_not_approval_snapshot() {
        let mut data = workbench(8);
        seed(&mut data, "can:rpm", 10, 100.0);
        assert!(data.toggle("can:rpm"));
        let cursors = [Some(10), Some(20)];
        let approved = AssistedViewSnapshot::capture(&data, cursors);

        seed(&mut data, "can:rpm", 20, 125.0);

        assert_eq!(AssistedViewSnapshot::capture(&data, cursors), approved);
        let readout = read_assisted_view(&data, cursors);
        assert_eq!(readout.snapshot, approved);
        assert_eq!(readout.cursor_readout.rows[0].a.unwrap().value, 100.0);
        assert_eq!(readout.cursor_readout.rows[0].b.unwrap().value, 125.0);
        assert_eq!(readout.cursor_readout.rows[0].delta, Some(25.0));
    }

    #[test]
    fn cursor_readout_preserves_order_signed_delta_and_missing_values() {
        let mut data = workbench(8);
        for (id, time_us, value) in [
            ("a", 10, 1.0),
            ("a", 100, 3.0),
            ("b", 50, 4.0),
            ("b", 150, 9.0),
        ] {
            seed(&mut data, id, time_us, value);
        }

        let readout = cursor_readout(&data, &["a", "b", "missing"], [Some(100), Some(50)]);

        assert_eq!(readout.time_delta_us, Some(-50));
        assert_eq!(readout.rows.len(), 3);
        assert_eq!(readout.rows[0].id, "a");
        assert_eq!(readout.rows[0].a.map(|sample| sample.value), Some(3.0));
        assert_eq!(readout.rows[0].b.map(|sample| sample.value), Some(1.0));
        assert_eq!(readout.rows[0].delta, Some(-2.0));
        assert_eq!(readout.rows[1].delta, Some(0.0));
        assert_eq!(readout.rows[2].a, None);
        assert_eq!(readout.rows[2].b, None);
        assert_eq!(readout.rows[2].delta, None);

        let no_extrapolation = cursor_readout(&data, &["a"], [Some(0), Some(10)]);
        assert_eq!(no_extrapolation.time_delta_us, Some(10));
        assert_eq!(no_extrapolation.rows[0].a, None);
        assert_eq!(
            no_extrapolation.rows[0].b.map(|sample| sample.time_us),
            Some(10)
        );
        assert_eq!(no_extrapolation.rows[0].delta, None);
    }

    #[test]
    fn cursor_bounds_require_nonempty_ordered_range() {
        assert!(CursorBounds::new(10, 10).is_err());
        assert!(CursorBounds::new(20, 10).is_err());
        let bounds = CursorBounds::new(10, 20).expect("范围");
        assert!(bounds.contains(10));
        assert!(bounds.contains(15));
        assert!(bounds.contains(20));
        assert!(!bounds.contains(9));
        assert!(!bounds.contains(21));
    }

    #[test]
    fn action_requires_matching_snapshot_and_leaves_state_unchanged_on_error() {
        let mut data = workbench(8);
        seed(&mut data, "can:rpm", 10, 100.0);
        assert!(data.toggle("can:rpm"));
        assert!(data.add_page("巡航"));
        let mut cursors = [Some(20), Some(10)];
        let approved = AssistedViewSnapshot::capture(&data, cursors);
        assert!(data.set_chart_hidden(true));
        let before = AssistedViewSnapshot::capture(&data, cursors);

        let error = apply_view_action(
            &mut data,
            &mut cursors,
            &approved,
            &AssistedViewAction::ShowPage { index: 0 },
            bounds(),
        )
        .expect_err("陈旧审批");

        assert_eq!(error.kind, ViewErrorKind::Stale);
        assert_eq!(error.code(), "MCP_STOP");
        assert_eq!(AssistedViewSnapshot::capture(&data, cursors), before);
    }

    #[test]
    fn restricted_actions_change_only_approved_view_state() {
        let mut data = workbench(8);
        seed(&mut data, "can:rpm", 10, 100.0);
        seed(&mut data, "xcp:rpm", 20, 101.0);
        assert!(data.toggle("can:rpm"));
        let mut cursors = [None, None];

        let approved = AssistedViewSnapshot::capture(&data, cursors);
        let change = apply_view_action(
            &mut data,
            &mut cursors,
            &approved,
            &AssistedViewAction::AddPage {
                name: "巡航".into(),
            },
            bounds(),
        )
        .expect("新页");
        assert!(change.changed);
        assert_eq!(change.snapshot.active_page, 1);

        let approved = change.snapshot;
        let change = apply_view_action(
            &mut data,
            &mut cursors,
            &approved,
            &AssistedViewAction::ShowPage { index: 0 },
            bounds(),
        )
        .expect("切换");
        assert!(change.changed);

        let approved = change.snapshot;
        let change = apply_view_action(
            &mut data,
            &mut cursors,
            &approved,
            &AssistedViewAction::ToggleCoaxis {
                id: "can:rpm".into(),
            },
            bounds(),
        )
        .expect("共轴");
        assert_eq!(change.snapshot.pages[0].shared, ["can:rpm"]);

        let approved = change.snapshot;
        let change = apply_view_action(
            &mut data,
            &mut cursors,
            &approved,
            &AssistedViewAction::SetCursors {
                a_us: Some(20),
                b_us: Some(10),
            },
            bounds(),
        )
        .expect("游标");
        assert_eq!(cursors, [Some(20), Some(10)]);
        assert_eq!(change.snapshot.cursors, [Some(20), Some(10)]);

        let approved = change.snapshot;
        let change = apply_view_action(
            &mut data,
            &mut cursors,
            &approved,
            &AssistedViewAction::SetPreviewPaused { paused: true },
            bounds(),
        )
        .expect("暂停");
        assert!(change.snapshot.preview_paused);

        let approved = change.snapshot;
        let change = apply_view_action(
            &mut data,
            &mut cursors,
            &approved,
            &AssistedViewAction::ClearCursors,
            bounds(),
        )
        .expect("清游标");
        assert_eq!(cursors, [None, None]);
        assert_eq!(change.snapshot.cursors, [None, None]);
    }

    #[test]
    fn invalid_names_bounds_and_targets_never_partially_mutate() {
        let mut data = workbench(8);
        seed(&mut data, "can:rpm", 10, 100.0);
        assert!(data.toggle("can:rpm"));
        let mut cursors = [Some(10), Some(20)];
        let approved = AssistedViewSnapshot::capture(&data, cursors);
        let before = approved.clone();

        for action in [
            AssistedViewAction::AddPage {
                name: " 巡航 ".into(),
            },
            AssistedViewAction::AddPage {
                name: "x".repeat(MAX_NAME_CHARS + 1),
            },
            AssistedViewAction::AddPage {
                name: "巡航\n".into(),
            },
            AssistedViewAction::RemoveSignal {
                id: "missing".into(),
            },
            AssistedViewAction::ToggleCoaxis {
                id: "missing".into(),
            },
            AssistedViewAction::ToggleSignal {
                id: "x".repeat(MAX_SIGNAL_ID_CHARS + 1),
            },
            AssistedViewAction::SetCursors {
                a_us: Some(1_001),
                b_us: Some(10),
            },
            AssistedViewAction::ClosePage,
        ] {
            let error = apply_view_action(&mut data, &mut cursors, &approved, &action, bounds());
            let error = error.expect_err("应拒绝");
            assert_ne!(error.kind, ViewErrorKind::Stale);
            assert_eq!(error.code(), "MCP_ARGUMENT");
            assert_eq!(AssistedViewSnapshot::capture(&data, cursors), before);
            assert_eq!(cursors, approved.cursors);
        }
    }

    #[test]
    fn close_last_page_and_invalid_range_are_rejected_without_changes() {
        let mut data = workbench(8);
        let mut cursors = [None, None];
        let approved = AssistedViewSnapshot::capture(&data, cursors);

        let close = apply_view_action(
            &mut data,
            &mut cursors,
            &approved,
            &AssistedViewAction::ClosePage,
            bounds(),
        )
        .expect_err("最后页");
        assert_eq!(close.kind, ViewErrorKind::Unsupported);
        assert!(CursorBounds::new(5, 5).is_err());
        assert_eq!(AssistedViewSnapshot::capture(&data, cursors), approved);
        assert_eq!(cursors, [None, None]);
    }
}
