//! gRPC 契约与消息类型。
//!
//! 本 crate 是 L1 契约档：只有类型与服务签名，不含业务逻辑，也不依赖任何
//! 本项目 crate。它是 CLI、daemon 与 UI 三方唯一的对齐点——同一份 `.proto`
//! 既生成服务端的 trait，也生成客户端的 stub，还生成 CLI `--json` 用的
//! serde 结构（见 `build.rs`）。

#![forbid(unsafe_code)]

/// 人工批准后的只读协作事件共享线协议。
pub mod assist_feed;

/// 契约的消息、服务与客户端/服务端桩。
///
/// 内部模块允许 `missing_docs`：字段文档在 `.proto` 里，生成代码里的字段不
/// 会带上它们，逐条补属于给生成物重复抄写一遍。
pub mod v1 {
    #![allow(missing_docs)]

    tonic::include_proto!("openape.v1");
}

pub use v1::*;

/// 工况页受限操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkbenchPageOperation {
    /// 读取当前视图快照。
    Snapshot,
    /// 显示指定工况页。
    ShowPage,
    /// 新建空工况页并切换。
    AddPage,
    /// 重命名当前工况页。
    RenamePage,
    /// 移动当前工况页。
    MovePage,
    /// 关闭当前工况页。
    ClosePage,
    /// 复制当前页选量到目标页。
    CopySelectionToPage,
    /// 移动当前页选量到目标页。
    MoveSelectionToPage,
    /// 复制或移动单条已选信号。
    TransferSignal,
}

/// 当前页选量受限操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkbenchSelectionOperation {
    /// 读取当前视图快照。
    Snapshot,
    /// 切换一条信号。
    ToggleSignal,
    /// 移除一条已选信号。
    RemoveSignal,
    /// 清空当前页选量。
    ClearSelection,
    /// 切换一条已选信号的共轴状态。
    ToggleCoaxis,
}

/// 时间轴双游标受限操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkbenchTimelineOperation {
    /// 读取当前视图与游标快照。
    Snapshot,
    /// 按给定信号和时间点计算双游标读数。
    Readout,
    /// 修改界面 A、B 游标。
    SetCursors,
    /// 清除界面双游标。
    ClearCursors,
}

/// 本机 MCP 请求。设备地址、授权及操作者均由桌面持有。
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "name",
    content = "arguments",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum AssistedAction {
    /// 在当前桌面图表中定位已存在的标记。不更改录制、采集或标定。
    MarkerPreview {
        /// 标记编号。
        number: u64,
        /// 与编号共同绑定的时间。
        time_us: u64,
    },
    /// 仅改变当前工况页的本地视图。
    WorkbenchGroup {
        /// 当前工况名。
        page: String,
        /// 操作名。
        operation: String,
        /// 组名，空串指未分组。
        group: String,
        /// assign 的完整有序成员列表。
        members: Vec<String>,
    },
    /// 仅导出人工已打开的回放。
    ReplayReport {},
    /// 只读汇总桌面当前回放的离线分析结果。
    ReplayAnalysis {},
    /// 仅允许发布桌面当前已预览的工程包。
    ProjectPublish {},
    /// 仅发布桌面冻结的离线试验归档，不接受远程路径。
    ExperimentPublish {},
    /// 当前工作台会话最近一页协作审计摘要。
    OperationHistory {
        /// 显式请求持续共享的秒数。缺省仅取审批前的快照。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        follow_seconds: Option<u8>,
    },
    /// 当前写权和标定目录。
    SessionStatus {},
    /// 只读查询主通道DAQ 事件。
    DaqEventsQuery {},
    /// 只读查询主通道工程目录。
    ProjectCatalog {},
    /// 只读查询主通道最近故障。
    DiagnosticsFaults {},
    /// 只读查询主通道运行指标。
    DiagnosticsMetrics {},
    /// 只读查询主通道健康状态。
    SessionHealth {},
    /// 人工确认后查询配置事务。
    AdapterConfigTransactions {},
    /// 人工确认后查询适配有效值。
    AdapterConfigEffective {},
    /// 人工确认后查询配置摘要。
    ConfigurationRead {},
    /// 人工确认后查询适配能力。
    AdapterCapabilities {},
    /// 人工确认后查询当前标定页。
    CalibrationPageGet {},
    /// 人工确认后查询写入审计摘要。
    CalibrationAuditList {},
    /// 人工确认后查询会话参数。
    SessionReport {},
    /// 人工确认后查询通道列表。
    SessionChannelsList {},
    /// 仅限一个有名的标量，提交前核对原值。
    CalibrationWrite {
        /// 工程内符号。
        symbol: String,
        /// 用户确认的原物理值。
        expected: f64,
        /// 目标物理值。
        value: f64,
    },
    /// 按通道汇总当前工程各页的去重标定符号并载入桌面选量。
    CalibrationSelection {
        /// 通道，仅接受 A 或 B。
        channel: String,
    },
    /// 读取或调整工况页视图，参数须与受限操作匹配。
    WorkbenchPages {
        /// 受限操作。
        operation: WorkbenchPageOperation,
        /// 当前页或目标页下标。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
        /// 跨页目标下标。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<usize>,
        /// 工况页名称。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// 单条信号 ID。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// 单条信号转移是否移动。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        move_item: Option<bool>,
    },
    /// 读取或调整当前页信号选量，不访问设备。
    WorkbenchSelection {
        /// 受限操作。
        operation: WorkbenchSelectionOperation,
        /// 单条信号 ID。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// 读取双游标读数或调整桌面游标，不访问设备。
    WorkbenchTimelineCursors {
        /// 受限操作。
        operation: WorkbenchTimelineOperation,
        /// 只读分析使用的有序信号 ID。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ids: Vec<String>,
        /// A 游标时间，单位微秒。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        a_us: Option<u64>,
        /// B 游标时间，单位微秒。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        b_us: Option<u64>,
    },
}

/// 成功批次末项回读核对完成时的采集时间，单位微秒。
pub const READBACK_US_HEADER: &str = "x-openape-readback-us";
/// 发起端的批次核查码，仅用于回执丢失后定位账本，不能代替请求去重或写权。
pub const CORRELATION_HEADER: &str = "x-openape-correlation";
/// 批次回执返回的审计事务编号；ListAudit 可指定同一编号筛选。
pub const TRANSACTION_HEADER: &str = "x-openape-transaction";
/// 恢复明细，每两字节为请求内零基下标和是否回写（0 原值未变、1 回写核对）。
pub const RECOVERY_HEADER: &str = "x-openape-recovery-bin";

/// 校验工况、选量与游标请求的参数组合。其他请求由各自入口校验。
pub fn validate_view_action(action: &AssistedAction) -> Result<(), String> {
    use crate::{
        WorkbenchPageOperation as PageOp, WorkbenchSelectionOperation as SelectionOp,
        WorkbenchTimelineOperation as TimelineOp,
    };

    match action {
        AssistedAction::OperationHistory {
            follow_seconds: Some(n),
        } if !(1..=60).contains(n) => return Err("MCP_ARGUMENT: 订阅时长须在 1～60 秒内".into()),
        AssistedAction::WorkbenchPages {
            operation,
            index,
            target,
            name,
            id,
            move_item,
        } => {
            let shape_ok = match *operation {
                PageOp::Snapshot | PageOp::ClosePage => {
                    index.is_none()
                        && target.is_none()
                        && name.is_none()
                        && id.is_none()
                        && move_item.is_none()
                }
                PageOp::ShowPage | PageOp::MovePage => {
                    index.is_some()
                        && target.is_none()
                        && name.is_none()
                        && id.is_none()
                        && move_item.is_none()
                }
                PageOp::AddPage | PageOp::RenamePage => {
                    index.is_none()
                        && target.is_none()
                        && name.is_some()
                        && id.is_none()
                        && move_item.is_none()
                }
                PageOp::CopySelectionToPage | PageOp::MoveSelectionToPage => {
                    index.is_none()
                        && target.is_some()
                        && name.is_none()
                        && id.is_none()
                        && move_item.is_none()
                }
                PageOp::TransferSignal => {
                    index.is_none()
                        && target.is_some()
                        && name.is_none()
                        && id.is_some()
                        && move_item.is_some()
                }
            };
            if !shape_ok {
                return Err("MCP_ARGUMENT: workbench_pages 参数与 operation 不匹配".into());
            }
            if let Some(name) = name {
                validate_view_name(name)?;
            }
            if let Some(id) = id {
                validate_view_signal(id)?;
            }
        }
        AssistedAction::WorkbenchSelection { operation, id } => {
            let expect_id = match *operation {
                SelectionOp::Snapshot | SelectionOp::ClearSelection => false,
                SelectionOp::ToggleSignal
                | SelectionOp::RemoveSignal
                | SelectionOp::ToggleCoaxis => true,
            };
            if id.is_some() != expect_id {
                return Err("MCP_ARGUMENT: workbench_selection 参数与 operation 不匹配".into());
            }
            if let Some(id) = id {
                validate_view_signal(id)?;
            }
        }
        AssistedAction::WorkbenchTimelineCursors {
            operation,
            ids,
            a_us,
            b_us,
        } => {
            let shape_ok = match *operation {
                TimelineOp::Snapshot => ids.is_empty() && a_us.is_none() && b_us.is_none(),
                TimelineOp::Readout => {
                    !ids.is_empty() && ids.len() <= 256 && a_us.is_some() && b_us.is_some()
                }
                TimelineOp::SetCursors => ids.is_empty() && (a_us.is_some() || b_us.is_some()),
                TimelineOp::ClearCursors => ids.is_empty() && a_us.is_none() && b_us.is_none(),
            };
            if !shape_ok {
                return Err(
                    "MCP_ARGUMENT: workbench_timeline_cursors 参数与 operation 不匹配".into(),
                );
            }
            if matches!(*operation, TimelineOp::Readout) {
                for (index, id) in ids.iter().enumerate() {
                    validate_view_signal(id)?;
                    if ids[..index].iter().any(|seen| seen == id) {
                        return Err("MCP_ARGUMENT: workbench_timeline_cursors.ids 不得重复".into());
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_view_name(value: &str) -> Result<(), String> {
    if value.trim().is_empty()
        || value.trim() != value
        || value.chars().count() > 64
        || value.chars().any(char::is_control)
    {
        return Err("MCP_ARGUMENT: 工况页名称须为 1～64 个字符且无首尾空白或控制字符".into());
    }
    Ok(())
}

fn validate_view_signal(value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.chars().count() > 256 || value.chars().any(char::is_control)
    {
        return Err("MCP_ARGUMENT: 信号 ID 为空、过长或含控制字符".into());
    }
    Ok(())
}
