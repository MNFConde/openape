//! gRPC 契约与消息类型。
//!
//! 本 crate 是 L1 契约档：只有类型与服务签名，不含业务逻辑，也不依赖任何
//! 本项目 crate。它是 CLI、daemon 与 UI 三方唯一的对齐点——同一份 `.proto`
//! 既生成服务端的 trait，也生成客户端的 stub，还生成 CLI `--json` 用的
//! serde 结构（见 `build.rs`）。

#![forbid(unsafe_code)]

/// 契约的消息、服务与客户端/服务端桩。
///
/// 内部模块允许 `missing_docs`：字段文档在 `.proto` 里，生成代码里的字段不
/// 会带上它们，逐条补属于给生成物重复抄写一遍。
pub mod v1 {
    #![allow(missing_docs)]

    tonic::include_proto!("openape.v1");
}

pub use v1::*;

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
    /// 仅允许发布桌面当前已预览的工程包。
    ProjectPublish {},
    /// 当前工作台会话最近一页协作审计摘要。
    OperationHistory {},
    /// 当前写权和标定目录。
    SessionStatus {},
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
}

/// 成功批次末项回读核对完成时的采集时间，单位微秒。
pub const READBACK_US_HEADER: &str = "x-openape-readback-us";
/// 发起端的批次核查码，仅用于回执丢失后定位账本，不能代替请求去重或写权。
pub const CORRELATION_HEADER: &str = "x-openape-correlation";
/// 批次回执返回的审计事务编号；ListAudit 可指定同一编号筛选。
pub const TRANSACTION_HEADER: &str = "x-openape-transaction";
/// 恢复明细，每两字节为请求内零基下标和是否回写（0 原值未变、1 回写核对）。
pub const RECOVERY_HEADER: &str = "x-openape-recovery-bin";
