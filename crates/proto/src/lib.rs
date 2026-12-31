//! gRPC 契约与消息类型。
//!
//! 本 crate 是 L1 契约档：只有类型与服务签名，不含业务逻辑，也不依赖任何
//! 本项目 crate。它是 CLI、daemon 与 UI 三方唯一的对齐点——同一份 `.proto`
//! 既生成服务端的 trait，也生成客户端的 stub，还生成 CLI `--json` 用的
//! serde 结构（见 `build.rs`）。

#![forbid(unsafe_code)]

/// 人工批准后的只读协作事件共享线协议。
pub mod assist_feed;

/// 单条本机协作意图的 JSON 行字节预算，包含换行符。
pub const ASSIST_LINE_LIMIT: usize = 128 * 1024;

/// `memory_read` 单次允许读取的最大字节数。
pub const MEMORY_READ_MAX_BYTES: u16 = 256;

/// 配置校验内联 TOML 的最大字符数和 UTF-8 字节数。
pub const CONFIG_CHECK_MAX_CHARS: usize = 65_536;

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

/// 内联 dataset 的输入模式，沿用现有 dataset 的两档语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalibrationDatasetMode {
    /// 仅含 ELF 的原始字节。
    ElfOnly,
    /// ELF 加 A2L 的语义数值。
    WithA2l,
}

/// 标定数据集比较中的单条内联对象；地址不会出现在 MCP 结果中。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalibrationDatasetEntry {
    /// 工程内标定符号。
    pub symbol: String,
    /// 稳定内存地址，写作 `0x` 加 1～8 位十六进制。
    pub address: String,
    /// 原始字节的无分隔十六进制，最多 32 字节。
    pub raw_hex: String,
}

/// 一份有界内联 dataset；不接受文件路径或 URL。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalibrationDatasetInput {
    /// 与现有 dataset 相同的输入模式。
    pub mode: CalibrationDatasetMode,
    /// 1～64 条按符号唯一的原始取值。
    pub entries: Vec<CalibrationDatasetEntry>,
}

/// 暂存预览中的单项拟修改；只用于本地只读试算。
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalibrationEdit {
    /// 已在桌面读取并选中的标定符号。
    pub symbol: String,
    /// 目标物理值；数量和形状必须在当前读取基线内。
    pub values: Vec<f64>,
}

/// 完整标定目标；形状和原物理值均须与设备重新读取的基线一致。
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchChange {
    /// 当前工程内的唯一标定符号。
    pub symbol: String,
    /// 空数组表示标量，多维量使用设备返回的维度顺序。
    pub shape: Vec<u32>,
    /// 原物理值。
    pub expected: Vec<f64>,
    /// 拟写物理值。
    pub values: Vec<f64>,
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
    /// 人工批准后按显式动作开始、暂停、恢复或停止本机连续录制。
    RecordingLiveContinuous {
        /// 明确动作。
        operation: String,
    },
    /// 人工批准后保存并重开当前单路窗口，不接受路径。
    RecordingSaveWindow {},
    /// 人工批准后保存并重开当前多路窗口，不接受路径。
    RecordingMultiTrack {},
    /// 人工批准后打开录制列表中已选录制的末段，不接受路径。
    RecordingPlaybackOpen {},
    /// 人工批准后探测指定本机 CAN 通道，可能短暂打开设备，不解锁。
    SessionChannelProbe {
        /// 本机通道名。
        channel: String,
    },
    /// 人工批准后按通道生成候选配置并探测设备锁，不应用配置。
    AdapterConfigProbe {
        /// 本机通道名。
        channel: String,
    },
    /// 人工批准后共享有效配置 v2 文档，包含连接地址、回放路径和字段映射。
    AdapterConfigExport {},
    /// 人工批准后按当前主通道配置连接 ECU，不重试。
    SessionConnect {},
    /// 人工批准后断开主通道，写权随之失效。
    SessionDisconnect {},
    /// 人工批准后重载本机启动参数指定的工程，不接受路径。
    ProjectLoad {},
    /// 人工批准后整体应用桌面中人工编辑的配置草稿，不接受远程路径或文档。
    ConfigurationReplace {},
    /// 人工批准后按事件、预分频和完整信号列表替换主通道采集。
    CaptureSet {
        /// 目标事件。
        event: u16,
        /// 事件预分频。
        divider: u8,
        /// 工程观测量列表。
        ids: Vec<String>,
    },
    /// 人工批准后切换已查询列表的事件，绑定原事件和目录代次。
    DaqEventsSwitch {
        /// 列表下标。
        list: u16,
        /// 原事件。
        expected: u16,
        /// 目标事件。
        event: u16,
    },
    /// 人工批准后从冻结 ELF 导出含符号和地址的 A2L，须列出全部角色。
    ProjectA2lExport {
        /// 变量名列表。
        measurements: Vec<String>,
        /// 变量名列表。
        characteristics: Vec<String>,
    },
    /// 人工批准后解析内联 DBC 并返回有界消息和信号清单。
    ProjectDbcImport {
        /// 内联文本。
        text: String,
    },
    /// 人工批准后解析内联 CDF 并按明确名称核对匹配项。
    ProjectCdfImport {
        /// 内联文本。
        text: String,
        /// 变量名列表。
        names: Vec<String>,
    },
    /// 应用人工编辑的适配配置草稿并复读有效配置。
    AdapterConfigApply {
        /// 唯一操作编号。
        operation_id: String,
        /// 人工核对的当前配置版本。
        expected_revision: u64,
    },
    /// 回滚最近一次适配配置并复读有效配置。
    AdapterConfigRollback {
        /// 唯一操作编号。
        operation_id: String,
        /// 人工核对的当前配置版本。
        expected_revision: u64,
    },
    /// 在主通道标定网格选择单表零基单元格，或撤销最近一批本地编辑。
    WorkbenchCalibrationPanels {
        /// 本地动作。
        operation: String,
        /// 选择时的表名，撤销传空。
        sheet: String,
        /// 行列对，撤销传空。
        cells: Vec<(usize, usize)>,
    },
    /// 将人工选定的便携包导入指定空目录，不加载设备。
    WorkbenchPortablePackage {},
    /// 人工批准后一次申请、心跳确认并释放交互租约，不接管。
    SessionInteractiveLease {},
    /// 人工批准后一次申请、复核并释放主通道写权，不接管。
    SessionWriteLease {},
    /// 人工批准后分别查询本机 A/B 通道状态，不传入端口。
    SessionDualChannel {},
    /// 人工批准后使用主通道现有授权服务请求 ECU 解锁一次。
    SessionEcuUnlock {},
    /// 按预期当前页切换主通道标定页并回读。
    CalibrationPageSet {
        /// 标定页编号。
        expected: u8,
        /// 标定页编号。
        target: u8,
    },
    /// 核查、隔离试运行、部署或回退无写权 Lua 宿主，部署前执行隔离样例。
    ScriptHostRuntime {
        /// 动作。
        operation: String,
        /// 试运行或部署用内联 Lua，核查与回退传空。
        source: String,
    },
    /// 人工核对单个标定符号、地址和前后字节，独占复核后写入。
    CalibrationRawWrite {
        /// 内联数据集。
        expected: CalibrationDatasetInput,
        /// 内联数据集。
        target: CalibrationDatasetInput,
    },
    /// 按已批准的符号和原始字节批量恢复同模式快照。
    CalibrationDatasetRestore {
        /// 内联数据集。
        expected: CalibrationDatasetInput,
        /// 内联数据集。
        target: CalibrationDatasetInput,
    },
    /// 隔离运行 Lua 一拍，仅当唯一意图与人工批准的标定地址和字节一致时写入。
    ScriptIntentWrite {
        /// 内联数据集。
        expected: CalibrationDatasetInput,
        /// 内联数据集。
        target: CalibrationDatasetInput,
        /// 内联 Lua 候选。
        source: String,
    },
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
    /// 共享人工已在桌面生成的只读绑定预览；不导入、不写磁盘或设备。
    ProjectBindingPreview {
        /// 显式通道映射文本；每行一项，也可用分号分隔。
        channels: String,
        /// 显式对象映射文本；不含任何本机路径。
        objects: String,
    },
    /// 只读探测桌面已选并冻结的 ELF/A2L 内存快照；不接受路径。
    ProjectDescriptorProbe {},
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
    /// 主通道 · 录制样本，共享DAQ 时间、PID 与帧长度，订阅最多 1 秒、8 帧。
    RecordingSampleStream {},
    /// 主通道 · 版本订阅，共享版本、代次、序号、信号物理值与缺口，订阅最多 1 秒、8 帧。
    AdapterVersionedSubscription {},
    /// 主通道 · 桌面观测，共享每帧最多 16 个信号物理值和帧摘要，订阅最多 1 秒、8 帧。
    TelemetryStreamValues {},
    /// 主通道 · 混合观测，共享DAQ 帧长度和 CAN 物理值，订阅最多 1 秒、8 帧。
    ObservationStreamMixed {},
    /// 人工确认后按受限地址和长度读取主通道原始内存；不申请写权。
    MemoryRead {
        /// `0x` 加 1～8 位十六进制 32 位地址。
        address: String,
        /// 读取字节数，1～256。
        len: u16,
    },
    /// 人工确认后查询配置事务。
    AdapterConfigTransactions {},
    /// 人工确认后只读预校验一份内联配置 TOML。
    AdapterConfigCheck {
        /// 完整配置 TOML，最多 64 KiB；不接受文件路径。
        toml: String,
    },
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
    /// 人工批准全部差异后，按原顺序执行一次事务。
    CalibrationBatchWrite {
        /// 唯一且非空的标定变更。
        changes: Vec<BatchChange>,
    },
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
    /// 逐次批准后只重读当前标定选量中指定的已授权对象。
    CalibrationReadValues {
        /// 当前标定选量中的至多 16 个唯一符号。
        symbols: Vec<String>,
    },
    /// 逐次批准后只读预检桌面当前暂存批次。
    CalibrationPrepare {},
    /// 逐次批准后只读试算拟暂存值，不修改真实暂存。
    CalibrationStagePreview {
        /// 至多 16 项拟修改。
        edits: Vec<CalibrationEdit>,
    },
    /// 逐次批准后只读比较两个 ECU 标定页。
    CalibrationPageDiff {
        /// 参考页号，0～255。
        reference: u8,
        /// 工作页号，0～255。
        working: u8,
    },
    /// 逐次批准后比较两份内联有界数据集，不读取文件。
    CalibrationDatasetDiff {
        /// 左侧内联 dataset。
        left: CalibrationDatasetInput,
        /// 右侧内联 dataset。
        right: CalibrationDatasetInput,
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
    /// 只读共享人工已选定导出目标的布局预览，不写文件。
    WorkbenchLayoutExport {},
}

/// 成功批次末项回读核对完成时的采集时间，单位微秒。
pub const READBACK_US_HEADER: &str = "x-openape-readback-us";
/// 发起端的批次核查码，仅用于回执丢失后定位账本，不能代替请求去重或写权。
pub const CORRELATION_HEADER: &str = "x-openape-correlation";
/// 批次回执返回的审计事务编号；ListAudit 可指定同一编号筛选。
pub const TRANSACTION_HEADER: &str = "x-openape-transaction";
/// 恢复明细，每两字节为请求内零基下标和是否回写（0 原值未变、1 回写核对）。
pub const RECOVERY_HEADER: &str = "x-openape-recovery-bin";

/// 校验配置预校验的内联 TOML 边界；错误不回显文档内容。
pub fn validate_config_check_input(toml: &str) -> Result<(), String> {
    if toml.is_empty()
        || toml.len() > CONFIG_CHECK_MAX_CHARS
        || toml.chars().count() > CONFIG_CHECK_MAX_CHARS
    {
        return Err(
            "MCP_ARGUMENT: adapter_config_check 只接受 1～65536 字符且不超过 64 KiB 的内联 TOML"
                .into(),
        );
    }
    if toml
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err("MCP_ARGUMENT: adapter_config_check 只接受换行、回车和制表符控制字符".into());
    }
    Ok(())
}

/// 解析 `memory_read` 的严格十六进制地址；拒绝十进制、空白和越界输入。
#[must_use]
pub fn parse_memory_read_address(address: &str) -> Option<u32> {
    let digits = address
        .strip_prefix("0x")
        .or_else(|| address.strip_prefix("0X"))?;
    if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

/// 校验工况、标定只读组等协作请求的固定参数组合。其他请求由各自入口校验。
pub fn validate_view_action(action: &AssistedAction) -> Result<(), String> {
    use crate::{
        WorkbenchPageOperation as PageOp, WorkbenchSelectionOperation as SelectionOp,
        WorkbenchTimelineOperation as TimelineOp,
    };

    match action {
        AssistedAction::AdapterConfigApply { operation_id, .. }
        | AssistedAction::AdapterConfigRollback { operation_id, .. }
            if operation_id.is_empty()
                || operation_id.len() > 64
                || !operation_id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)) =>
        {
            return Err("MCP_ARGUMENT: 无效事务编号".into());
        }
        AssistedAction::ProjectA2lExport {
            measurements,
            characteristics,
        } => {
            let count = measurements.len() + characteristics.len();
            let mut seen = std::collections::HashSet::new();
            if !(1..=2048).contains(&count)
                || measurements.iter().chain(characteristics).any(|s| {
                    s.is_empty()
                        || s.trim() != s
                        || s.len() > 256
                        || s.chars().any(char::is_control)
                        || !seen.insert(s)
                })
            {
                return Err("MCP_ARGUMENT: A2L 角色清单无效".into());
            }
        }
        AssistedAction::ProjectCdfImport { text, .. }
        | AssistedAction::ProjectDbcImport { text } => {
            validate_config_check_input(text)
                .map_err(|_| "MCP_ARGUMENT: 格式文本无效或超过 64 KiB")?;
            if let AssistedAction::ProjectCdfImport { names, .. } = action {
                let mut seen = std::collections::HashSet::new();
                if names.len() > 256
                    || names.iter().any(|s| {
                        s.is_empty()
                            || s.trim() != s
                            || s.len() > 128
                            || s.chars().any(char::is_control)
                            || !seen.insert(s)
                    })
                {
                    return Err("MCP_ARGUMENT: CDF 变量清单无效".into());
                }
            }
        }
        AssistedAction::WorkbenchCalibrationPanels {
            operation,
            sheet,
            cells,
        } => {
            let valid = match operation.as_str() {
                "select" => {
                    !sheet.is_empty()
                        && sheet.trim() == sheet
                        && sheet.len() <= 256
                        && !sheet.chars().any(char::is_control)
                        && (1..=256).contains(&cells.len())
                        && cells.iter().all(|&(row, col)| row <= 65535 && col <= 65535)
                }
                "undo" => sheet.is_empty() && cells.is_empty(),
                _ => false,
            };
            if !valid {
                return Err("MCP_ARGUMENT: 网格选择或撤销参数无效".into());
            }
        }
        AssistedAction::CalibrationPageSet { expected, target } if expected == target => {
            return Err("MCP_ARGUMENT: 目标页与原页相同".into());
        }
        AssistedAction::ScriptHostRuntime { operation, source } => {
            let valid = match operation.as_str() {
                "inspect" | "rollback" => source.is_empty(),
                "trial" | "deploy" => {
                    validate_config_check_input(source).is_ok() && !source.trim().is_empty()
                }
                _ => false,
            };
            if !valid {
                return Err("MCP_ARGUMENT: 脚本动作或内联源码无效".into());
            }
        }
        AssistedAction::AdapterConfigCheck { toml } => {
            validate_config_check_input(toml)?;
        }
        AssistedAction::AdapterConfigProbe { channel }
        | AssistedAction::SessionChannelProbe { channel }
            if channel.is_empty()
                || channel.len() > 64
                || matches!(channel.as_str(), "." | "..")
                || !channel
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b)) =>
        {
            return Err("MCP_ARGUMENT: 本地通道名无效".into());
        }
        AssistedAction::CaptureSet { divider, ids, .. } => {
            let mut unique = std::collections::HashSet::new();
            if *divider == 0
                || ids.is_empty()
                || ids.len() > 128
                || ids.iter().any(|id| {
                    id.is_empty()
                        || id.len() > 128
                        || id.chars().any(|c| c.is_whitespace() || c.is_control())
                        || !unique.insert(id)
                })
            {
                return Err(
                    "MCP_ARGUMENT: 采集列表须含 1 至 128 个不同的有效 ID，预分频非零".into(),
                );
            }
        }
        AssistedAction::DaqEventsSwitch {
            expected, event, ..
        } if expected == event => return Err("MCP_ARGUMENT: 事件未变化".into()),
        AssistedAction::RecordingLiveContinuous { operation }
            if !matches!(operation.as_str(), "start" | "pause" | "resume" | "stop") =>
        {
            return Err("MCP_ARGUMENT: 录制动作无效".into());
        }
        AssistedAction::MemoryRead { address, len } => {
            let Some(address) = parse_memory_read_address(address) else {
                return Err("MCP_ARGUMENT: memory_read.address 须为 0x 加 1～8 位十六进制".into());
            };
            if !(1..=MEMORY_READ_MAX_BYTES).contains(len) {
                return Err("MCP_ARGUMENT: memory_read.len 须在 1～256 字节内".into());
            }
            if address.checked_add(u32::from(*len - 1)).is_none() {
                return Err("MCP_ARGUMENT: memory_read 地址范围超出 32 位地址空间".into());
            }
        }
        AssistedAction::OperationHistory {
            follow_seconds: Some(n),
        } if !(1..=60).contains(n) => return Err("MCP_ARGUMENT: 订阅时长须在 1～60 秒内".into()),
        AssistedAction::ProjectBindingPreview { channels, objects } => {
            validate_binding_preview_action(channels, objects)?;
        }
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
        AssistedAction::CalibrationReadValues { symbols } => {
            if symbols.is_empty() || symbols.len() > 16 {
                return Err("MCP_ARGUMENT: calibration_read_values 只接受 1～16 个符号".into());
            }
            for (index, symbol) in symbols.iter().enumerate() {
                validate_calibration_symbol(symbol)?;
                if symbols[..index].iter().any(|seen| seen == symbol) {
                    return Err("MCP_ARGUMENT: calibration_read_values.symbols 不得重复".into());
                }
            }
        }
        AssistedAction::CalibrationBatchWrite { changes } => {
            if changes.is_empty() || changes.len() > 256 {
                return Err("MCP_ARGUMENT: 批写须有 1～256 项".into());
            }
            let mut total = 0usize;
            for (index, change) in changes.iter().enumerate() {
                validate_calibration_symbol(&change.symbol)?;
                if changes[..index]
                    .iter()
                    .any(|old| old.symbol == change.symbol)
                {
                    return Err("MCP_ARGUMENT: 批写符号重复".into());
                }
                if change.shape.len() > 5
                    || change.shape.contains(&0)
                    || change
                        .shape
                        .iter()
                        .try_fold(1usize, |n, &dim| n.checked_mul(dim as usize))
                        != Some(change.values.len())
                    || change.values.len() != change.expected.len()
                    || change.values == change.expected
                    || !change
                        .values
                        .iter()
                        .chain(&change.expected)
                        .all(|v| v.is_finite())
                {
                    return Err("MCP_ARGUMENT: 批写形状、数量或数值无效，须逐项提供实际变更".into());
                }
                total = total.saturating_add(change.values.len());
                if total > 1024 {
                    return Err("MCP_ARGUMENT: 批写总计最多 1024 个值".into());
                }
            }
        }
        AssistedAction::CalibrationPrepare {} => {}
        AssistedAction::CalibrationStagePreview { edits } => {
            if edits.is_empty() || edits.len() > 16 {
                return Err("MCP_ARGUMENT: calibration_stage_preview 只接受 1～16 项".into());
            }
            let mut total_values = 0usize;
            for (index, edit) in edits.iter().enumerate() {
                validate_calibration_symbol(&edit.symbol)?;
                if edits[..index].iter().any(|seen| seen.symbol == edit.symbol) {
                    return Err("MCP_ARGUMENT: calibration_stage_preview 符号不得重复".into());
                }
                if edit.values.is_empty()
                    || edit.values.len() > 64
                    || edit.values.iter().any(|value| !value.is_finite())
                {
                    return Err(
                        "MCP_ARGUMENT: calibration_stage_preview 每项须为 1～64 个有限数值".into(),
                    );
                }
                total_values = total_values.saturating_add(edit.values.len());
            }
            if total_values > 256 {
                return Err("MCP_ARGUMENT: calibration_stage_preview 数值总数不得超过 256".into());
            }
        }
        AssistedAction::CalibrationPageDiff { .. } => {}
        AssistedAction::CalibrationRawWrite { expected, target }
        | AssistedAction::CalibrationDatasetRestore { expected, target }
        | AssistedAction::ScriptIntentWrite {
            expected, target, ..
        } => {
            validate_calibration_dataset(expected)?;
            validate_calibration_dataset(target)?;
            if expected.mode != target.mode
                || expected.entries.len() != target.entries.len()
                || (!matches!(action, AssistedAction::CalibrationDatasetRestore { .. })
                    && expected.entries.len() != 1)
            {
                return Err("MCP_ARGUMENT: 目标模式或条目数不匹配".into());
            }
            if let AssistedAction::ScriptIntentWrite { source, .. } = action {
                validate_config_check_input(source).map_err(|_| "MCP_ARGUMENT: Lua 源码无效")?;
            }
        }
        AssistedAction::CalibrationDatasetDiff { left, right } => {
            validate_calibration_dataset(left)?;
            validate_calibration_dataset(right)?;
            if left.mode != right.mode {
                return Err("MCP_ARGUMENT: 两侧 dataset 模式必须一致".into());
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_calibration_symbol(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
    {
        return Err("MCP_ARGUMENT: 标定符号须为 1～64 字节的字母、数字、下划线或点".into());
    }
    Ok(())
}

fn validate_calibration_dataset(dataset: &CalibrationDatasetInput) -> Result<(), String> {
    if dataset.entries.is_empty() || dataset.entries.len() > 64 {
        return Err("MCP_ARGUMENT: 内联 dataset 只接受 1～64 条".into());
    }
    for (index, entry) in dataset.entries.iter().enumerate() {
        validate_calibration_symbol(&entry.symbol)?;
        if dataset.entries[..index]
            .iter()
            .any(|seen| seen.symbol == entry.symbol)
        {
            return Err("MCP_ARGUMENT: 内联 dataset 符号不得重复".into());
        }
        let digits = entry
            .address
            .strip_prefix("0x")
            .or_else(|| entry.address.strip_prefix("0X"));
        if digits.is_none_or(|digits| {
            digits.is_empty()
                || digits.len() > 8
                || !digits.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) {
            return Err("MCP_ARGUMENT: dataset 地址须为 0x 加 1～8 位十六进制".into());
        }
        if entry.raw_hex.len() < 2
            || entry.raw_hex.len() > 64
            || !entry.raw_hex.len().is_multiple_of(2)
            || !entry.raw_hex.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("MCP_ARGUMENT: dataset raw_hex 须为 1～32 字节十六进制".into());
        }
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

// 协议侧只做无状态的格式与上限预检，确保错误在连接桌面前返回 MCP_ARGUMENT。
// 桌面侧 DeviceRemap::parse 仍是最终解析入口，并继续核对工程内源引用与本机目标。
fn validate_binding_preview_action(channels: &str, objects: &str) -> Result<(), String> {
    validate_binding_remap_text(channels, "通道映射", 64, true)?;
    validate_binding_remap_text(objects, "对象映射", 256, false)
}

fn validate_binding_remap_text(
    input: &str,
    label: &str,
    max_entries: usize,
    channels: bool,
) -> Result<(), String> {
    if input.len() > 16 * 1024 {
        return Err(format!("MCP_ARGUMENT: {label}文本超过 16384 字节上限"));
    }
    if input
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(format!("MCP_ARGUMENT: {label}含非法控制字符"));
    }
    let mut entries = 0usize;
    let mut seen_channels = std::collections::BTreeSet::new();
    let mut seen_objects = std::collections::BTreeSet::new();
    for (line_index, line) in input.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        for item in line.split(';') {
            let item = item.trim();
            if item.is_empty() || item.starts_with('#') {
                continue;
            }
            if item.len() > 512 {
                return Err(format!(
                    "MCP_ARGUMENT: {label}第 {} 行单项超过 512 字节上限",
                    line_index + 1
                ));
            }
            let (from, to) = item
                .split_once('=')
                .ok_or_else(|| format!("MCP_ARGUMENT: {label}第 {} 行缺少 =", line_index + 1))?;
            if to.contains('=') {
                return Err(format!(
                    "MCP_ARGUMENT: {label}第 {} 行存在多个 =",
                    line_index + 1
                ));
            }
            let from = from.trim();
            let to = to.trim();
            if from.is_empty() || to.is_empty() {
                return Err(format!(
                    "MCP_ARGUMENT: {label}第 {} 行缺少源或目标",
                    line_index + 1
                ));
            }
            entries += 1;
            if entries > max_entries {
                return Err(format!("MCP_ARGUMENT: {label}超过 {max_entries} 项上限"));
            }
            if channels {
                validate_binding_channel(from).map_err(|detail| {
                    format!("MCP_ARGUMENT: {label}第 {} 行{detail}", line_index + 1)
                })?;
                validate_binding_channel(to).map_err(|detail| {
                    format!("MCP_ARGUMENT: {label}第 {} 行{detail}", line_index + 1)
                })?;
                if !seen_channels.insert(from.to_owned()) {
                    return Err(format!("MCP_ARGUMENT: {label}重复源：{from}"));
                }
            } else {
                let source = validate_binding_reference(from).map_err(|detail| {
                    format!("MCP_ARGUMENT: {label}第 {} 行源{detail}", line_index + 1)
                })?;
                validate_binding_reference(to).map_err(|detail| {
                    format!("MCP_ARGUMENT: {label}第 {} 行目标{detail}", line_index + 1)
                })?;
                if !seen_objects.insert(source) {
                    return Err(format!("MCP_ARGUMENT: {label}重复源：{from}"));
                }
            }
        }
    }
    Ok(())
}

fn validate_binding_channel(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 64
        || value.trim() != value
        || value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '/')
    {
        return Err(format!("逻辑通道名无效：{value:?}"));
    }
    Ok(())
}

fn validate_binding_reference(reference: &str) -> Result<(String, String), String> {
    if let Some((channel, object)) = reference.split_once('/') {
        if object.contains('/') {
            return Err(format!("对象引用含多余分隔符：{reference}"));
        }
        validate_binding_channel(channel)?;
        validate_binding_object(object)?;
        Ok((channel.to_owned(), object.to_owned()))
    } else {
        validate_binding_object(reference)?;
        Ok(("default".to_owned(), reference.to_owned()))
    }
}

fn validate_binding_object(object: &str) -> Result<(), String> {
    if object.is_empty()
        || object.trim() != object
        || object.chars().count() > 256
        || object.chars().any(|ch| ch.is_control() || ch == '/')
    {
        return Err(format!("对象 ID 无效：{object:?}"));
    }
    Ok(())
}

#[cfg(test)]
mod calibration_action_tests {
    use super::*;

    fn entry(symbol: &str, address: &str, raw_hex: &str) -> CalibrationDatasetEntry {
        CalibrationDatasetEntry {
            symbol: symbol.into(),
            address: address.into(),
            raw_hex: raw_hex.into(),
        }
    }

    #[test]
    fn calibration_readonly_actions_enforce_fixed_shapes_without_echo() {
        let valid = AssistedAction::CalibrationReadValues {
            symbols: vec!["cal_kp".into()],
        };
        assert!(validate_view_action(&valid).is_ok());

        let path_like = AssistedAction::CalibrationReadValues {
            symbols: vec!["/private/secret".into()],
        };
        let error = validate_view_action(&path_like).expect_err("路径不得作为符号");
        assert!(!error.contains("/private/secret"));

        let too_wide = AssistedAction::CalibrationStagePreview {
            edits: vec![CalibrationEdit {
                symbol: "cal_map".into(),
                values: vec![0.0; 65],
            }],
        };
        assert!(validate_view_action(&too_wide).is_err());

        let duplicate = AssistedAction::CalibrationReadValues {
            symbols: vec!["cal_kp".into(), "cal_kp".into()],
        };
        assert!(validate_view_action(&duplicate).is_err());
    }

    #[test]
    fn calibration_dataset_inputs_are_inline_bounded_and_mode_matched() {
        let dataset = |mode, entries| CalibrationDatasetInput { mode, entries };
        let valid = AssistedAction::CalibrationDatasetDiff {
            left: dataset(
                CalibrationDatasetMode::WithA2l,
                vec![entry("cal_kp", "0x00001000", "0000c03f")],
            ),
            right: dataset(
                CalibrationDatasetMode::WithA2l,
                vec![entry("cal_kp", "0x00001000", "00002040")],
            ),
        };
        assert!(validate_view_action(&valid).is_ok());

        let mismatch = AssistedAction::CalibrationDatasetDiff {
            left: dataset(
                CalibrationDatasetMode::ElfOnly,
                vec![entry("cal_kp", "0x00001000", "0000c03f")],
            ),
            right: dataset(
                CalibrationDatasetMode::WithA2l,
                vec![entry("cal_kp", "0x00001000", "00002040")],
            ),
        };
        assert!(validate_view_action(&mismatch).is_err());

        let bad_address = AssistedAction::CalibrationDatasetDiff {
            left: dataset(
                CalibrationDatasetMode::WithA2l,
                vec![entry("cal_kp", "/tmp/data", "00")],
            ),
            right: dataset(
                CalibrationDatasetMode::WithA2l,
                vec![entry("cal_kp", "0x00001000", "01")],
            ),
        };
        let error = validate_view_action(&bad_address).expect_err("地址不得为路径");
        assert!(!error.contains("/tmp/data"));
    }
}

#[cfg(test)]
mod config_check_action_tests {
    use super::*;

    #[test]
    fn config_check_action_is_inline_bounded_and_never_echoes_secret() {
        let valid = AssistedAction::AdapterConfigCheck {
            toml: "schema_version = 2\r\n\t".into(),
        };
        assert!(validate_view_action(&valid).is_ok());

        let secret = "/home/alice/config password=TOPSECRET";
        let control = AssistedAction::AdapterConfigCheck {
            toml: format!("schema_version = 2\n\u{1b}{secret}"),
        };
        let error = validate_view_action(&control).expect_err("控制字符");
        assert!(!error.contains(secret));
        assert!(!error.contains("/home/alice"));
        assert!(!error.contains("TOPSECRET"));

        let oversized = AssistedAction::AdapterConfigCheck {
            toml: "x".repeat(CONFIG_CHECK_MAX_CHARS + 1),
        };
        let error = validate_view_action(&oversized).expect_err("超出固定上限");
        assert!(!error.contains("xxxxxxxx"));

        assert_eq!(
            validate_view_action(&AssistedAction::AdapterConfigCheck {
                toml: String::new(),
            }),
            Err(
                "MCP_ARGUMENT: adapter_config_check 只接受 1～65536 字符且不超过 64 KiB 的内联 TOML"
                    .into()
            )
        );
    }
}

#[cfg(test)]
mod descriptor_probe_action_tests {
    use super::*;

    #[test]
    fn descriptor_probe_action_has_no_path_fields() {
        let action: AssistedAction =
            serde_json::from_str(r#"{"name":"project_descriptor_probe","arguments":{}}"#)
                .expect("无参数动作");
        assert_eq!(action, AssistedAction::ProjectDescriptorProbe {});
        assert!(validate_view_action(&action).is_ok());

        let secret = "/private/ecus/secret.a2l";
        let error = serde_json::from_str::<AssistedAction>(
            r#"{"name":"project_descriptor_probe","arguments":{"path":"/private/ecus/secret.a2l"}}"#,
        )
        .expect_err("路径参数必须拒绝");
        assert!(!error.to_string().contains(secret));
    }
}

#[cfg(test)]
mod layout_export_action_tests {
    use super::*;

    #[test]
    fn layout_export_action_has_no_target_fields() {
        let action: AssistedAction =
            serde_json::from_str(r#"{"name":"workbench_layout_export","arguments":{}}"#)
                .expect("无参数动作");
        assert_eq!(action, AssistedAction::WorkbenchLayoutExport {});
        assert!(validate_view_action(&action).is_ok());

        let secret = "/private/exports/layout.openape";
        let error = serde_json::from_str::<AssistedAction>(
            r#"{"name":"workbench_layout_export","arguments":{"destination":"/private/exports/layout.openape"}}"#,
        )
        .expect_err("目标路径参数必须拒绝");
        assert!(!error.to_string().contains(secret));
    }
}

#[cfg(test)]
mod memory_read_action_tests {
    use super::*;

    #[test]
    fn memory_read_action_limits_address_and_len_without_echo() {
        assert_eq!(parse_memory_read_address("0x0"), Some(0));
        assert_eq!(parse_memory_read_address("0XFFFFFFFF"), Some(u32::MAX));
        assert_eq!(parse_memory_read_address("1000"), None);
        assert_eq!(parse_memory_read_address("0x100000000"), None);

        for (address, len) in [
            ("0x0", 1),
            ("0XFFFFFFFF", 1),
            ("0xFFFFFF00", MEMORY_READ_MAX_BYTES),
            ("0xFFFFFF01", 255),
        ] {
            let valid = AssistedAction::MemoryRead {
                address: address.into(),
                len,
            };
            assert!(validate_view_action(&valid).is_ok());
        }

        let zero = validate_view_action(&AssistedAction::MemoryRead {
            address: "0x00001000".into(),
            len: 0,
        })
        .expect_err("零长度必须拒绝");
        assert_eq!(zero, "MCP_ARGUMENT: memory_read.len 须在 1～256 字节内");

        let oversized = AssistedAction::MemoryRead {
            address: "0x00001000".into(),
            len: MEMORY_READ_MAX_BYTES + 1,
        };
        assert_eq!(
            validate_view_action(&oversized),
            Err("MCP_ARGUMENT: memory_read.len 须在 1～256 字节内".into())
        );

        for (address, len) in [("0xFFFFFFFF", 2), ("0xFFFFFF01", 256)] {
            let overflow = AssistedAction::MemoryRead {
                address: address.into(),
                len,
            };
            assert_eq!(
                validate_view_action(&overflow),
                Err("MCP_ARGUMENT: memory_read 地址范围超出 32 位地址空间".into())
            );
        }

        let private = "/private/memory-secret";
        let bad_address = AssistedAction::MemoryRead {
            address: private.into(),
            len: 4,
        };
        let error = validate_view_action(&bad_address).expect_err("路径不得作为地址");
        assert!(!error.contains(private));
        for address in ["1000", "0x100000000"] {
            let action = AssistedAction::MemoryRead {
                address: address.into(),
                len: 4,
            };
            let error = validate_view_action(&action).expect_err("非法地址");
            assert!(!error.contains(address));
        }
    }
}

#[cfg(test)]
mod batch_action_tests {
    use super::*;

    #[test]
    fn batch_changes_require_distinct_finite_complete_targets() {
        let item = BatchChange {
            symbol: "cal_kp".into(),
            shape: vec![],
            expected: vec![1.5],
            values: vec![2.5],
        };
        let check =
            |changes| validate_view_action(&AssistedAction::CalibrationBatchWrite { changes });
        assert!(check(vec![item.clone()]).is_ok());
        assert!(check(vec![]).is_err());
        assert!(check(vec![item.clone(), item.clone()]).is_err());
        for bad in [
            BatchChange {
                shape: vec![2],
                ..item.clone()
            },
            BatchChange {
                shape: vec![u32::MAX; 5],
                ..item.clone()
            },
            BatchChange {
                expected: vec![2.5],
                ..item.clone()
            },
            BatchChange {
                values: vec![f64::NAN],
                ..item.clone()
            },
            BatchChange {
                symbol: "x=y".into(),
                ..item.clone()
            },
            BatchChange {
                shape: vec![1025],
                expected: vec![0.; 1025],
                values: vec![1.; 1025],
                ..item.clone()
            },
        ] {
            assert!(check(vec![bad]).is_err());
        }
    }
}
