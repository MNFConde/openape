//! 工程内 UI 配置不进入采集 RPC，依赖文件只在显式打开工程时交给独立侧车。
use crate::portable::{
    CONFIG_FILE, DEPENDENCY_FIELDS, PortableProject, SIGNAL_PROFILE_FORMAT_VERSION, sha256_hex,
};
use openape_workbench::{Workbench, WorkspaceView};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    num::NonZeroUsize,
    path::Path,
};

pub use crate::portable::ExportPurpose;

/// 当前工程配置 schema 版本，与 daemon 配置 v2 对齐。
pub const CONFIG_SCHEMA_VERSION: u32 = 2;
const BINDING_PREVIEW_SCHEMA_VERSION: u32 = 1;
const MAX_REMAP_TEXT_BYTES: usize = 16 * 1024;
const MAX_REMAP_ITEM_BYTES: usize = 512;
const MAX_CHANNEL_REMAPS: usize = 64;
const MAX_OBJECT_REMAPS: usize = 256;
const MAX_OBJECT_ID_CHARS: usize = 256;
/// 无通道前缀的引用归入的逻辑通道，用于显式绑定本机单通道。
pub const DEFAULT_LOGICAL_CHANNEL: &str = "default";
const SIGNAL_PROFILE_SECTION: &str = "signal_profile";
const WORKBENCH_SECTION: &str = "workbench";
const MIGRATION_CONFIG_KEYS: [&str; 18] = [
    "schema_version",
    "channel",
    "xcp_udp",
    "xcp_udp_headered",
    "xcp_udp_global_ctr",
    "dto_header",
    "socketcand",
    "socketcand_channel",
    "tx_id",
    "rx_id",
    "daq_event",
    "address_extension",
    "daq_timestamp",
    "adapter",
    "a2l",
    "dbc",
    "elf",
    WORKBENCH_SECTION,
];
const ADAPTER_CONFIG_KEYS: [&str; 5] = [
    "source_id",
    "timeout_ms",
    "reconnect_attempts",
    "reconnect_delay_ms",
    "fields",
];
const ADAPTER_FIELD_KEYS: [&str; 12] = [
    "id",
    "can_id",
    "extended",
    "frame_len",
    "start_bit",
    "width",
    "endian",
    "signed",
    "scale",
    "offset",
    "mux_id",
    "mux_value",
];
const MIGRATION_EXCLUDED: [&str; 5] =
    ["凭据", "运行时租约", "日志与录制", "在线工具链", "绝对路径"];
const SIGNAL_PROFILE_EXCLUDED: [&str; 9] = [
    "个人布局",
    "车辆连接参数",
    "源文件",
    "绝对路径",
    "脚本",
    "草稿",
    "值",
    "凭据",
    "运行时租约",
];

type Group = (String, Vec<String>, bool);

#[derive(Serialize, Deserialize)]
#[serde(remote = "WorkspaceView", rename_all = "snake_case")]
enum ViewDef {
    Observation,
    Calibration,
    Mixed,
}

/// 保存页名、有序选量、显式共轴组及各通道标定量符号，不保存采集历史。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    #[serde(default)]
    active: usize,
    #[serde(default, with = "ViewDef")]
    view: WorkspaceView,
    #[serde(default)]
    chart_hidden: bool,
    pages: Vec<(String, Vec<String>)>,
    #[serde(default, alias = "shared_members")]
    shared: Vec<Vec<String>>,
    #[serde(default)]
    calibrations_a: Vec<Vec<String>>,
    #[serde(default)]
    calibrations_b: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<Vec<Group>>,
}
impl Layout {
    /// 校验布局可完整恢复到工作台，未知名称、重复成员和越界索引均拒绝。
    pub fn validate(&self) -> Result<(), String> {
        let mut model = Workbench::new(NonZeroUsize::MIN);
        self.clone().apply(&mut model)
    }

    /// 对当前工作台取轻量快照。
    pub fn capture(data: &Workbench) -> Self {
        Self {
            active: data.active_page(),
            view: data.view,
            chart_hidden: data.chart_hidden(),
            groups: data.all_page_groups(),
            pages: data
                .page_members()
                .map(|(n, s)| (n.to_owned(), s.to_vec()))
                .collect(),
            shared: data
                .page_shared_members()
                .map(|(_, s)| s.to_vec())
                .collect(),
            calibrations_a: data
                .page_calibration_members()
                .map(|(_, a, _)| a.to_vec())
                .collect(),
            calibrations_b: data
                .page_calibration_members()
                .map(|(_, _, b)| b.to_vec())
                .collect(),
        }
    }
    /// 从工程恢复分页，旧工程默认单页。
    pub fn parse(config: &str) -> Result<Self, String> {
        let mut table = toml::from_str::<toml::Table>(config).map_err(|e| e.to_string())?;
        validate_config_schema_version(&table, "工程配置")?;
        let mut model = Workbench::new(NonZeroUsize::MIN);
        if let Some(value) = table.remove("workbench") {
            let layout: Self = value
                .try_into()
                .map_err(|e: toml::de::Error| e.to_string())?;
            layout.apply(&mut model)?;
        }
        Ok(Self::capture(&model))
    }
    /// 将布局原子应用到现有模型。
    pub fn restore(self, data: &mut Workbench) -> Result<(), String> {
        if !self.groups.is_empty() {
            self.validate()?;
        }
        self.apply(data)
    }

    fn apply(self, data: &mut Workbench) -> Result<(), String> {
        let Self {
            groups,
            view,
            chart_hidden,
            active,
            pages,
            shared,
            calibrations_a,
            calibrations_b,
        } = self;
        data.restore_pages_with_shared_and_calibrations(
            pages,
            shared,
            calibrations_a,
            calibrations_b,
            active,
        )?;
        data.restore_page_groups(groups)?;
        data.view = view;
        data.set_chart_hidden(chart_hidden);
        Ok(())
    }
    /// 合并 UI 部分并内嵌依赖。
    pub fn pack(&self, config: &str, base: &Path) -> Result<PortableProject, String> {
        let mut model = Workbench::new(NonZeroUsize::MIN);
        self.clone().restore(&mut model)?;
        let mut table = toml::from_str::<toml::Table>(config).map_err(|e| e.to_string())?;
        table.insert(
            "workbench".into(),
            toml::Value::try_from(self).map_err(|e| e.to_string())?,
        );
        PortableProject::pack_config(&toml::to_string(&table).map_err(|e| e.to_string())?, base)
    }
}

/// 导出预览中的一个包内文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportFile {
    /// 包内相对路径。
    pub path: String,
    /// 文件角色：`config`、`a2l`、`dbc` 或 `elf`。
    pub role: String,
    /// 文件字节数。
    pub size: u64,
    /// 文件 SHA-256 小写十六进制。
    pub sha256: String,
}

/// 工程页摘要，保持页名、选量、共轴组与标定量顺序。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageSummary {
    /// 工况页名称。
    pub name: String,
    /// 有序选量引用。
    pub signals: Vec<String>,
    /// 显式共轴成员。
    pub shared: Vec<String>,
    /// 通道 A 有序标定量符号。
    pub calibrations_a: Vec<String>,
    /// 通道 B 有序标定量符号。
    pub calibrations_b: Vec<String>,
    /// 组名、有序成员和折叠状态。
    #[serde(default)]
    pub groups: Vec<Group>,
}

/// 导出前预览：列出包内文件、页内容、通道与事件，不写磁盘。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPreview {
    /// 导出用途。
    pub purpose: ExportPurpose,
    /// 该用途的格式版本。
    pub format_version: u32,
    /// 便携包容器版本。
    pub package_version: u32,
    /// 包内文件清单。
    pub files: Vec<ExportFile>,
    /// 页、选量、共轴和标定量预览；共享配置不含个人布局。
    pub pages: Vec<PageSummary>,
    /// 完整迁移的当前页；共享配置固定为 0。
    pub active_page: usize,
    /// 配置引用的逻辑通道，按名称排序。
    pub channels: Vec<String>,
    /// 事件选择，按事件号排序。
    pub events: Vec<u16>,
    /// 该用途固定排除的类别。
    pub excluded: Vec<String>,
    /// 从输入配置实际移除的字段名。
    pub dropped_fields: Vec<String>,
}

/// 已校验、尚未写盘的导出结果；界面应先展示 [`preview`](Self::preview) 再发布。
#[derive(Debug, Clone)]
pub struct PreparedExport {
    /// 导出前预览清单。
    pub preview: ExportPreview,
    /// 与预览一致的待导出便携包。
    pub package: PortableProject,
}

impl PreparedExport {
    /// 原子发布到目标文件；失败不破坏已有原包。
    pub fn export(&self, destination: &Path) -> Result<(), String> {
        self.package.export(destination)
    }
}

/// 仅信号配置中的一条稳定对象引用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalProfileItem {
    /// 页面内的完整引用（信号保留原引用，标定量带逻辑通道前缀）。
    pub reference: String,
    /// 逻辑通道；无前缀引用归入 [`DEFAULT_LOGICAL_CHANNEL`]。
    pub channel: String,
    /// 不带通道前缀的稳定对象 ID。
    pub object: String,
    /// 期望类别：`observation`、`can`、`calibration` 或 `signal`。
    pub kind: String,
    /// 可选兼容签名；非空时接收方须提供相同签名。
    #[serde(default)]
    pub signature: String,
}

/// 仅信号配置的白名单视图，不含连接参数、源文件与个人布局。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalProfile {
    /// 共享配置格式版本。
    pub format_version: u32,
    /// 逻辑通道列表，按名称排序。
    pub channels: Vec<String>,
    /// 事件选择列表，按事件号排序。
    pub events: Vec<u16>,
    /// 页、选量、共轴组与标定量顺序。
    pub pages: Vec<PageSummary>,
    /// 去重后的稳定对象引用。
    pub items: Vec<SignalProfileItem>,
}

/// 已导入到空工程的结果，保留用途、布局和共享配置视图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedProject {
    /// 包用途。
    pub purpose: ExportPurpose,
    /// 用途格式版本。
    pub format_version: u32,
    /// 完整校验后的内存工程包。
    pub package: PortableProject,
    /// 已规范化并校验的布局。
    pub layout: Layout,
    /// 仅信号配置时为解析后的白名单视图。
    pub signal: Option<SignalProfile>,
}

impl ImportedProject {
    fn binding_profile(&self) -> Result<SignalProfile, String> {
        if let Some(signal) = &self.signal {
            return Ok(signal.clone());
        }
        let table = toml::from_str::<toml::Table>(&self.package.config)
            .map_err(|error| format!("工程配置 TOML 无效：{error}"))?;
        Ok(SignalProfile {
            format_version: SIGNAL_PROFILE_FORMAT_VERSION,
            channels: derive_channels(&self.layout),
            events: daq_event(&table)?.into_iter().collect(),
            pages: page_summaries(&self.layout),
            items: derive_profile_items(&self.layout),
        })
    }

    /// 按稳定 ID 生成两种导入用途的绑定报告；不修改工程或设备。
    pub fn binding_report(&self, local: &LocalCatalog) -> Result<BindingReport, String> {
        let profile = self.binding_profile()?;
        Ok(bind_signal_profile(&profile, local))
    }

    /// 按稳定 ID 解析仅信号配置的本地定义与通道；不触发任何设备写入。
    pub fn bind(&self, local: &LocalCatalog) -> Result<BindingReport, String> {
        let profile = self.signal.as_ref().ok_or("完整迁移包不包含共享信号配置")?;
        Ok(bind_signal_profile(profile, local))
    }

    /// 仅计算显式重映射后的布局、配置与绑定报告，不写磁盘或设备。
    pub fn remap(
        &self,
        local: &LocalCatalog,
        remap: &DeviceRemap,
    ) -> Result<RemappedProject, String> {
        let profile = self.binding_profile()?;
        let (targets, items) = resolve_device_remap(&profile, local, remap)?;
        let layout = remap_layout(&self.layout, &targets)?;
        let report = bind_signal_profile(
            &SignalProfile {
                format_version: profile.format_version,
                channels: derive_channels(&layout),
                events: profile.events,
                pages: page_summaries(&layout),
                items,
            },
            local,
        );
        Ok(RemappedProject {
            config: remapped_package_config(&self.package, &layout)?,
            layout,
            report,
        })
    }
}

/// 人工界面与 MCP 共用的一份只读绑定预览。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingPreview {
    /// 包用途。
    pub purpose: ExportPurpose,
    /// 用途格式版本。
    pub format_version: u32,
    /// 规范化包内容的 SHA-256，用于绑定同一次人工预览；不含路径。
    pub package_digest: String,
    /// 按当前映射与本机目录生成的逐项绑定结果。
    pub report: BindingReport,
}

#[derive(Serialize)]
struct BindingPreviewWire<'a> {
    schema_version: u32,
    purpose: ExportPurpose,
    format_version: u32,
    package_sha256: &'a str,
    complete: bool,
    summary: BindingSummary,
    entries: Vec<PublicBinding>,
}

// 按桌面报告顺序核对，不把外部工程或本地目录里的自由文本带出审批边界。
#[derive(Serialize)]
struct PublicBinding {
    index: usize,
    kind: &'static str,
    status: BindingStatus,
}

impl BindingPreview {
    /// 稳定的脱敏 JSON；只含用途、摘要与绑定项，不携带包路径或本机路径。
    pub fn to_json(&self) -> Result<String, String> {
        let wire = BindingPreviewWire {
            schema_version: BINDING_PREVIEW_SCHEMA_VERSION,
            purpose: self.purpose,
            format_version: self.format_version,
            package_sha256: &self.package_digest,
            complete: self.report.is_complete(),
            summary: self.report.summary(),
            entries: self
                .report
                .entries
                .iter()
                .enumerate()
                .map(|(index, entry)| PublicBinding {
                    index: index + 1,
                    kind: match normalized_kind(&entry.kind) {
                        "channel" => "channel",
                        "event" => "event",
                        "observation" => "observation",
                        "can" => "can",
                        "calibration" => "calibration",
                        _ => "other",
                    },
                    status: entry.status,
                })
                .collect(),
        };
        let text =
            serde_json::to_string(&wire).map_err(|error| format!("绑定预览序列化失败：{error}"))?;
        if text.len() > 256 * 1024 {
            return Err("绑定预览超出协作上限".into());
        }
        Ok(text)
    }
}

/// 校验通过、尚未写盘或写设备的重映射结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemappedProject {
    /// 引用已改写为本地通道与对象 ID 的布局。
    pub layout: Layout,
    /// 对重映射后布局逐项生成的本地绑定报告。
    pub report: BindingReport,
    /// 与布局一致、仍保持原导出用途的配置文本。
    pub config: String,
}

/// 本机可绑定目录，由接收方显式提供通道、稳定定义与可用事件。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalCatalog {
    /// 本机通道列表；匹配使用稳定通道 ID，不使用显示标签。
    #[serde(default)]
    pub channels: Vec<LocalChannel>,
}

/// 本机逻辑通道及其可绑定定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalChannel {
    /// 稳定通道 ID，须与共享包内的逻辑通道一致。
    pub id: String,
    /// 本机显示标签，仅用于报告，不参与匹配。
    #[serde(default)]
    pub label: String,
    /// 本通道可用的对象定义。
    #[serde(default)]
    pub objects: Vec<LocalObject>,
    /// 本通道支持的事件号。
    #[serde(default)]
    pub events: Vec<u16>,
}

/// 本机对象定义；绑定只按 `id` 精确匹配，`name` 禁止用于同名猜测。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalObject {
    /// 稳定对象 ID，不带通道前缀。
    pub id: String,
    /// 显示名，仅用于错误报告。
    #[serde(default)]
    pub name: String,
    /// 对象类别：`observation`、`can`、`calibration` 或 `signal`。
    #[serde(default)]
    pub kind: String,
    /// 可选兼容签名。
    #[serde(default)]
    pub signature: String,
}

/// 单项绑定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BindingStatus {
    /// 已精确绑定。
    Bound,
    /// 本地缺少通道、对象或事件。
    Missing,
    /// 本地存在多个同 ID 通道或对象。
    Ambiguous,
    /// 本地类别、签名或事件支持不兼容。
    Incompatible,
}

/// 一条通道、对象或事件的绑定报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingEntry {
    /// 条目类别：`channel`、对象类别或 `event`。
    pub kind: String,
    /// 共享配置中的原始引用。
    pub reference: String,
    /// 所属逻辑通道；事件为空。
    pub channel: String,
    /// 对象 ID、通道 ID 或事件号文本。
    pub object: String,
    /// 绑定状态。
    pub status: BindingStatus,
    /// 已绑定的本地 ID；未绑定或歧义时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<String>,
    /// 可直接展示的原因或结果。
    pub detail: String,
}

impl BindingStatus {
    /// 面向人工界面与诊断文本的稳定中文标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Bound => "已绑定",
            Self::Missing => "缺失",
            Self::Ambiguous => "歧义",
            Self::Incompatible => "不兼容",
        }
    }
}

/// 仅信号配置的只读绑定报告。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingReport {
    /// 通道、对象与事件逐项绑定结果。
    pub entries: Vec<BindingEntry>,
}

/// 绑定报告按状态汇总的数量。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingSummary {
    /// 已按稳定 ID 绑定。
    pub bound: usize,
    /// 本地缺少通道、对象或事件。
    pub missing: usize,
    /// 本地存在多个候选定义。
    pub ambiguous: usize,
    /// 类别、签名或事件支持不兼容。
    pub incompatible: usize,
}

impl BindingReport {
    /// 所有通道、对象与事件均已无歧义绑定。
    pub fn is_complete(&self) -> bool {
        self.entries
            .iter()
            .all(|entry| entry.status == BindingStatus::Bound)
    }

    /// 逐项列出缺失、歧义与不兼容条目。
    pub fn issues(&self) -> impl Iterator<Item = &BindingEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.status != BindingStatus::Bound)
    }

    /// 按状态汇总当前报告。
    pub fn summary(&self) -> BindingSummary {
        let mut summary = BindingSummary::default();
        for entry in &self.entries {
            match entry.status {
                BindingStatus::Bound => summary.bound += 1,
                BindingStatus::Missing => summary.missing += 1,
                BindingStatus::Ambiguous => summary.ambiguous += 1,
                BindingStatus::Incompatible => summary.incompatible += 1,
            }
        }
        summary
    }

    /// 生成不包含路径和原始值的稳定展示文本，供人工界面与诊断共用。
    pub fn display_lines(&self) -> Vec<String> {
        let summary = self.summary();
        let mut lines = Vec::with_capacity(self.entries.len() + 1);
        lines.push(format!(
            "绑定结果：已绑定 {} · 缺失 {} · 歧义 {} · 不兼容 {}",
            summary.bound, summary.missing, summary.ambiguous, summary.incompatible
        ));
        for entry in &self.entries {
            let local = entry
                .local
                .as_deref()
                .map(|value| format!(" → {value}"))
                .unwrap_or_default();
            lines.push(format!(
                "{} · {} {}{} · {}",
                entry.status.label(),
                entry.kind,
                entry.reference,
                local,
                entry.detail
            ));
        }
        lines
    }
}

/// 一条显式逻辑通道映射。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelRemap {
    /// 导入工程中的逻辑通道。
    pub from: String,
    /// 本机目标逻辑通道。
    pub to: String,
}

/// 一条显式对象映射；源与目标均按稳定 ID 精确匹配。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectRemap {
    /// 源逻辑通道。
    pub from_channel: String,
    /// 源对象 ID。
    pub from_object: String,
    /// 本地目标逻辑通道。
    pub to_channel: String,
    /// 本地目标对象 ID。
    pub to_object: String,
}

/// 导入后由用户显式提供的设备重映射；未填写的引用保持原样并继续报告。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceRemap {
    /// 逻辑通道级映射。
    #[serde(default)]
    pub channels: Vec<ChannelRemap>,
    /// 对象级映射；同一对象的映射优先于通道级映射。
    #[serde(default)]
    pub objects: Vec<ObjectRemap>,
}

impl DeviceRemap {
    /// 是否未填写任何映射。
    pub fn is_empty(&self) -> bool {
        self.channels.is_empty() && self.objects.is_empty()
    }

    /// 解析两段文本。每行一个 `源=目标`，同段可用 `;` 分隔多项，空行与 `#` 注释忽略。
    pub fn parse(channels: &str, objects: &str) -> Result<Self, String> {
        Ok(Self {
            channels: parse_channel_remaps(channels)?,
            objects: parse_object_remaps(objects)?,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignalProfileTable {
    format_version: u32,
    #[serde(default)]
    channels: Vec<String>,
    #[serde(default)]
    events: Vec<u16>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignalLayoutToml {
    pages: Vec<(String, Vec<String>)>,
    #[serde(default)]
    shared: Vec<Vec<String>>,
    #[serde(default)]
    calibrations_a: Vec<Vec<String>>,
    #[serde(default)]
    calibrations_b: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<Vec<Group>>,
}

fn split_reference(reference: &str) -> (String, String) {
    if let Some((channel, object)) = reference.split_once('/')
        && !channel.is_empty()
        && !object.is_empty()
        && !channel.contains(':')
        && channel.trim() == channel
    {
        return (channel.to_owned(), object.to_owned());
    }
    (DEFAULT_LOGICAL_CHANNEL.to_owned(), reference.to_owned())
}

fn expected_kind(object: &str, calibration: bool) -> &'static str {
    if calibration {
        "calibration"
    } else if object.starts_with("can:") {
        "can"
    } else if object.starts_with("xcp:") {
        "observation"
    } else {
        "signal"
    }
}

fn derive_channels(layout: &Layout) -> Vec<String> {
    let mut channels = BTreeSet::new();
    for (_, signals) in &layout.pages {
        for reference in signals {
            channels.insert(split_reference(reference).0);
        }
    }
    if layout
        .calibrations_a
        .iter()
        .any(|symbols| !symbols.is_empty())
    {
        channels.insert("A".to_owned());
    }
    if layout
        .calibrations_b
        .iter()
        .any(|symbols| !symbols.is_empty())
    {
        channels.insert("B".to_owned());
    }
    channels.into_iter().collect()
}

fn page_summaries(layout: &Layout) -> Vec<PageSummary> {
    layout
        .pages
        .iter()
        .enumerate()
        .map(|(index, (name, signals))| PageSummary {
            name: name.clone(),
            signals: signals.clone(),
            groups: layout.groups.get(index).cloned().unwrap_or_default(),
            shared: layout.shared.get(index).cloned().unwrap_or_default(),
            calibrations_a: layout
                .calibrations_a
                .get(index)
                .cloned()
                .unwrap_or_default(),
            calibrations_b: layout
                .calibrations_b
                .get(index)
                .cloned()
                .unwrap_or_default(),
        })
        .collect()
}

fn derive_profile_items(layout: &Layout) -> Vec<SignalProfileItem> {
    let mut seen = BTreeSet::new();
    let mut items = Vec::new();
    let mut push = |reference: String, channel: String, object: String, kind: &str| {
        if seen.insert((kind.to_owned(), channel.clone(), object.clone())) {
            items.push(SignalProfileItem {
                reference,
                channel,
                object,
                kind: kind.to_owned(),
                signature: String::new(),
            });
        }
    };
    for (_, signals) in &layout.pages {
        for reference in signals {
            let (channel, object) = split_reference(reference);
            let kind = expected_kind(&object, false);
            push(reference.clone(), channel, object, kind);
        }
    }
    for (index, _) in layout.pages.iter().enumerate() {
        for symbol in layout.calibrations_a.get(index).into_iter().flatten() {
            push(
                format!("A/{symbol}"),
                "A".to_owned(),
                symbol.clone(),
                "calibration",
            );
        }
        for symbol in layout.calibrations_b.get(index).into_iter().flatten() {
            push(
                format!("B/{symbol}"),
                "B".to_owned(),
                symbol.clone(),
                "calibration",
            );
        }
    }
    items
}

fn validate_channel_name(channel: &str) -> Result<(), String> {
    if channel.is_empty()
        || channel.len() > 64
        || channel.trim() != channel
        || channel
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '/')
    {
        return Err(format!("逻辑通道名无效：{channel:?}"));
    }
    Ok(())
}

fn validate_channels(channels: &[String]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for channel in channels {
        validate_channel_name(channel)?;
        if !seen.insert(channel.as_str()) {
            return Err(format!("逻辑通道重复：{channel}"));
        }
    }
    Ok(())
}

fn validate_config_schema_version(table: &toml::Table, label: &str) -> Result<(), String> {
    let schema_version = table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        .ok_or_else(|| format!("{label}缺少整数 schema_version"))?;
    if schema_version < 1 {
        return Err(format!("不支持的工程配置版本 {schema_version}"));
    }
    if schema_version > i64::from(CONFIG_SCHEMA_VERSION) {
        return Err(format!(
            "工程配置版本 {schema_version} 高于当前支持版本 {CONFIG_SCHEMA_VERSION}，请升级软件"
        ));
    }
    Ok(())
}

fn daq_event(table: &toml::Table) -> Result<Option<u16>, String> {
    match table.get("daq_event") {
        None => Ok(None),
        Some(value) => value
            .as_integer()
            .and_then(|raw| u16::try_from(raw).ok())
            .map(Some)
            .ok_or_else(|| "工程配置 daq_event 必须是 0–65535 的整数".to_owned()),
    }
}

fn sanitize_adapter(table: &mut toml::Table, dropped: &mut BTreeSet<String>) {
    let invalid_adapter = table
        .get("adapter")
        .is_some_and(|value| value.as_table().is_none());
    if invalid_adapter {
        let _ = table.remove("adapter");
        dropped.insert("adapter".to_owned());
        return;
    }
    let Some(adapter) = table.get_mut("adapter").and_then(toml::Value::as_table_mut) else {
        return;
    };
    let keys: Vec<String> = adapter.keys().cloned().collect();
    for key in keys {
        if !ADAPTER_CONFIG_KEYS.contains(&key.as_str()) {
            let _ = adapter.remove(&key);
            dropped.insert(format!("adapter.{key}"));
        }
    }
    let invalid_fields = adapter
        .get("fields")
        .is_some_and(|value| value.as_array().is_none());
    if invalid_fields {
        let _ = adapter.remove("fields");
        dropped.insert("adapter.fields".to_owned());
        return;
    }
    let Some(fields) = adapter
        .get_mut("fields")
        .and_then(toml::Value::as_array_mut)
    else {
        return;
    };
    let mut index = 0;
    fields.retain_mut(|field| {
        let keep = if let Some(field_table) = field.as_table_mut() {
            let keys: Vec<String> = field_table.keys().cloned().collect();
            for key in keys {
                if !ADAPTER_FIELD_KEYS.contains(&key.as_str()) {
                    let _ = field_table.remove(&key);
                    dropped.insert(format!("adapter.fields.{key}"));
                }
            }
            true
        } else {
            dropped.insert(format!("adapter.fields[{index}]"));
            false
        };
        index += 1;
        keep
    });
}

fn migration_package(
    config: &str,
    layout: &Layout,
    base_dir: &Path,
) -> Result<(PortableProject, Vec<String>), String> {
    layout.validate()?;
    let mut table = toml::from_str::<toml::Table>(config)
        .map_err(|error| format!("工程配置 TOML 无效：{error}"))?;
    let mut dropped = BTreeSet::new();
    let keys: Vec<String> = table.keys().cloned().collect();
    for key in keys {
        if !MIGRATION_CONFIG_KEYS.contains(&key.as_str()) {
            let _ = table.remove(&key);
            dropped.insert(key);
        }
    }
    sanitize_adapter(&mut table, &mut dropped);
    table.insert(
        WORKBENCH_SECTION.into(),
        toml::Value::try_from(layout).map_err(|error| format!("工作台布局序列化失败：{error}"))?,
    );
    let config = toml::to_string(&table).map_err(|error| format!("工程配置序列化失败：{error}"))?;
    let package = PortableProject::pack_config(&config, base_dir)?;
    Ok((package, dropped.into_iter().collect()))
}

fn signal_profile_package(
    config: &str,
    layout: &Layout,
) -> Result<(PortableProject, Vec<String>), String> {
    layout.validate()?;
    let source = toml::from_str::<toml::Table>(config)
        .map_err(|error| format!("工程配置 TOML 无效：{error}"))?;
    let mut dropped = BTreeSet::new();
    for key in source.keys() {
        let name = key.as_str();
        if name != "schema_version" && name != "daq_event" && name != WORKBENCH_SECTION {
            dropped.insert(key.clone());
        }
    }
    let events = daq_event(&source)?.into_iter().collect::<Vec<_>>();
    let channels = derive_channels(layout);
    let meta = SignalProfileTable {
        format_version: SIGNAL_PROFILE_FORMAT_VERSION,
        channels,
        events,
    };
    let mut workbench_value =
        toml::Value::try_from(layout).map_err(|error| format!("工作台布局序列化失败：{error}"))?;
    let workbench_table = workbench_value
        .as_table_mut()
        .ok_or("工作台布局不是 TOML 表")?;
    for key in ["active", "chart_hidden", "view"] {
        workbench_table.remove(key);
    }
    let mut table = toml::Table::new();
    table.insert(
        "schema_version".into(),
        toml::Value::Integer(i64::from(CONFIG_SCHEMA_VERSION)),
    );
    table.insert(
        SIGNAL_PROFILE_SECTION.into(),
        toml::Value::try_from(&meta)
            .map_err(|error| format!("signal_profile 序列化失败：{error}"))?,
    );
    table.insert(WORKBENCH_SECTION.into(), workbench_value);
    let config = toml::to_string(&table).map_err(|error| format!("信号配置序列化失败：{error}"))?;
    let package = PortableProject::new_for(ExportPurpose::SignalProfile, config, Vec::new())?;
    Ok((package, dropped.into_iter().collect()))
}

fn preview_from_package(
    package: &PortableProject,
    layout: &Layout,
    dropped_fields: Vec<String>,
) -> Result<ExportPreview, String> {
    let events = match package.purpose {
        ExportPurpose::SignalProfile => parse_signal_profile(&package.config)?.events,
        ExportPurpose::FullMigration => {
            let table = toml::from_str::<toml::Table>(&package.config)
                .map_err(|error| format!("工程配置 TOML 无效：{error}"))?;
            daq_event(&table)?.into_iter().collect()
        }
    };
    let mut files = Vec::with_capacity(package.files.len() + 1);
    files.push(ExportFile {
        path: CONFIG_FILE.to_owned(),
        role: "config".to_owned(),
        size: package.config.len() as u64,
        sha256: sha256_hex(package.config.as_bytes()),
    });
    for file in &package.files {
        files.push(ExportFile {
            path: file.path.clone(),
            role: file.kind.as_str().to_owned(),
            size: file.bytes.len() as u64,
            sha256: file.sha256(),
        });
    }
    let excluded: &[&str] = match package.purpose {
        ExportPurpose::FullMigration => &MIGRATION_EXCLUDED,
        ExportPurpose::SignalProfile => &SIGNAL_PROFILE_EXCLUDED,
    };
    let excluded = excluded
        .iter()
        .map(|category| (*category).to_owned())
        .collect();
    Ok(ExportPreview {
        purpose: package.purpose,
        format_version: package.purpose_version,
        package_version: package.schema_version,
        files,
        pages: page_summaries(layout),
        active_page: if package.purpose == ExportPurpose::SignalProfile {
            0
        } else {
            layout.active
        },
        channels: derive_channels(layout),
        events,
        excluded,
        dropped_fields,
    })
}

/// 准备一次导出：完成校验并生成预览与待发包，不写磁盘。
pub fn prepare_export(
    config: &str,
    layout: &Layout,
    base_dir: &Path,
    purpose: ExportPurpose,
) -> Result<PreparedExport, String> {
    let (package, dropped_fields) = match purpose {
        ExportPurpose::FullMigration => migration_package(config, layout, base_dir)?,
        ExportPurpose::SignalProfile => signal_profile_package(config, layout)?,
    };
    let preview = preview_from_package(&package, layout, dropped_fields)?;
    Ok(PreparedExport { preview, package })
}

/// 只生成导出预览清单，不写磁盘。
pub fn preview_export(
    config: &str,
    layout: &Layout,
    base_dir: &Path,
    purpose: ExportPurpose,
) -> Result<ExportPreview, String> {
    prepare_export(config, layout, base_dir, purpose).map(|prepared| prepared.preview)
}

/// 校验、预览并原子导出便携包，返回与文件一致的预览清单。
pub fn export_project(
    config: &str,
    layout: &Layout,
    base_dir: &Path,
    purpose: ExportPurpose,
    destination: &Path,
) -> Result<ExportPreview, String> {
    let prepared = prepare_export(config, layout, base_dir, purpose)?;
    prepared.export(destination)?;
    Ok(prepared.preview)
}

/// 解析并严格校验仅信号配置，拒绝任何越界字段。
pub fn parse_signal_profile(config: &str) -> Result<SignalProfile, String> {
    parse_profile_layout(config).map(|(profile, _)| profile)
}

fn parse_profile_layout(config: &str) -> Result<(SignalProfile, Layout), String> {
    let mut table = toml::from_str::<toml::Table>(config)
        .map_err(|error| format!("信号配置 TOML 无效：{error}"))?;
    for key in table.keys() {
        let name = key.as_str();
        if name != "schema_version" && name != SIGNAL_PROFILE_SECTION && name != WORKBENCH_SECTION {
            return Err(format!("信号配置包含越界字段：{key}"));
        }
    }
    validate_config_schema_version(&table, "信号配置")?;
    let meta_value = table
        .remove(SIGNAL_PROFILE_SECTION)
        .ok_or("信号配置缺少 signal_profile 表")?;
    let meta: SignalProfileTable = meta_value
        .try_into()
        .map_err(|error: toml::de::Error| format!("signal_profile 无效：{error}"))?;
    if meta.format_version != SIGNAL_PROFILE_FORMAT_VERSION {
        return Err(if meta.format_version > SIGNAL_PROFILE_FORMAT_VERSION {
            format!(
                "仅信号配置格式版本 {} 高于当前支持版本 {SIGNAL_PROFILE_FORMAT_VERSION}，请升级软件",
                meta.format_version
            )
        } else {
            format!(
                "不支持的仅信号配置格式版本 {}；当前支持 {SIGNAL_PROFILE_FORMAT_VERSION}",
                meta.format_version
            )
        });
    }
    validate_channels(&meta.channels)?;
    let mut events = meta.events;
    events.sort_unstable();
    if events.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err("signal_profile.events 含重复事件".into());
    }
    let workbench_value = table
        .remove(WORKBENCH_SECTION)
        .ok_or("信号配置缺少 workbench 表")?;
    let workbench: SignalLayoutToml = workbench_value
        .try_into()
        .map_err(|error: toml::de::Error| format!("workbench 布局无效：{error}"))?;
    let layout = Layout {
        active: 0,
        view: WorkspaceView::default(),
        chart_hidden: false,
        pages: workbench.pages,
        groups: workbench.groups,
        shared: workbench.shared,
        calibrations_a: workbench.calibrations_a,
        calibrations_b: workbench.calibrations_b,
    };
    layout.validate()?;
    let channels = derive_channels(&layout);
    let declared: BTreeSet<String> = meta.channels.into_iter().collect();
    let derived: BTreeSet<String> = channels.iter().cloned().collect();
    if declared != derived {
        return Err("signal_profile.channels 与工作台引用不一致".into());
    }
    Ok((
        SignalProfile {
            format_version: meta.format_version,
            channels,
            events,
            pages: page_summaries(&layout),
            items: derive_profile_items(&layout),
        },
        layout,
    ))
}

fn parse_project_package(
    contents: &PortableProject,
) -> Result<(Layout, Option<SignalProfile>), String> {
    match contents.purpose {
        ExportPurpose::FullMigration => {
            let layout = Layout::parse(&contents.config)?;
            openape_assembly::config::BootConfig::from_toml(&contents.config)
                .map_err(|error| format!("工程运行配置无效：{error}"))?;
            super::portable::dependency_config(contents, None)?;
            Ok((layout, None))
        }
        ExportPurpose::SignalProfile => {
            let (signal, layout) = parse_profile_layout(&contents.config)?;
            Ok((layout, Some(signal)))
        }
    }
}

fn read_project(package: &Path) -> Result<ImportedProject, String> {
    parse_import(PortableProject::read(package)?)
}

pub(crate) fn parse_import(contents: PortableProject) -> Result<ImportedProject, String> {
    let (layout, signal) = parse_project_package(&contents)?;
    Ok(ImportedProject {
        purpose: contents.purpose,
        format_version: contents.purpose_version,
        package: contents,
        layout,
        signal,
    })
}

fn ensure_empty_import_target(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(format!("目标工程 {} 必须是真实目录", path.display()));
            }
            let mut entries = fs::read_dir(path)
                .map_err(|error| format!("无法检查目标工程 {}：{error}", path.display()))?;
            if entries.next().is_some() {
                return Err(format!("仅允许导入空工程：{} 非空", path.display()));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("无法检查目标工程 {}：{error}", path.display())),
    }
}

fn read_and_import_project(
    package: &Path,
    empty_project: &Path,
) -> Result<ImportedProject, String> {
    let imported = read_project(package)?;
    imported.package.materialize(empty_project)?;
    Ok(imported)
}

/// 读取便携包并导入到不存在或空的工程目录；失败保持目标不变并清理临时目录。
pub fn import_project(package: &Path, empty_project: &Path) -> Result<ImportedProject, String> {
    ensure_empty_import_target(empty_project)?;
    read_and_import_project(package, empty_project)
}

/// 只读校验便携包并按显式映射生成绑定预览；不导入、不写盘、不访问设备。
pub fn preview_project_bindings(
    package: &Path,
    local: &LocalCatalog,
    remap: &DeviceRemap,
) -> Result<BindingPreview, String> {
    let imported = read_project(package)?;
    let report = if remap.is_empty() {
        imported.binding_report(local)?
    } else {
        imported.remap(local, remap)?.report
    };
    let encoded = imported.package.encode()?;
    Ok(BindingPreview {
        purpose: imported.purpose,
        format_version: imported.format_version,
        package_digest: sha256_hex(&encoded),
        report,
    })
}

/// 先按显式设备映射改写布局与配置，再原子导入空工程；任一步失败均不写目标。
pub fn import_project_remapped(
    package: &Path,
    empty_project: &Path,
    local: &LocalCatalog,
    remap: &DeviceRemap,
) -> Result<ImportedProject, String> {
    ensure_empty_import_target(empty_project)?;
    if remap.is_empty() {
        return read_and_import_project(package, empty_project);
    }
    let mut imported = read_project(package)?;
    let remapped = imported.remap(local, remap)?;
    if !remapped.report.is_complete() {
        return Err(format!(
            "重映射后仍有未绑定项，未写入工程：{}",
            remapped.report.display_lines().join(" · ")
        ));
    }
    imported.package.config = remapped.config;
    imported.package.validate()?;
    let (layout, signal) = parse_project_package(&imported.package)?;
    imported.layout = layout;
    imported.signal = signal;
    imported.package.materialize(empty_project)?;
    Ok(imported)
}

/// 校验布局和包内依赖后才发布文件，保留相对引用以便目录移动后重新打开。
pub fn extract(package: &Path, destination: &Path) -> Result<(), String> {
    import_project(package, destination).map(|_| ())
}

enum ChannelLookup {
    Bound(usize),
    Missing,
    Ambiguous(Vec<usize>),
}

fn normalized_kind(kind: &str) -> &str {
    match kind {
        "xcp" | "xcp_observation" | "observation" => "observation",
        "can" | "can_signal" => "can",
        "calibration" | "cal" => "calibration",
        _ => kind,
    }
}

fn kind_compatible(expected: &str, actual: &str) -> bool {
    actual.is_empty() || normalized_kind(expected) == normalized_kind(actual)
}

fn bind_item(
    item: &SignalProfileItem,
    local: &LocalCatalog,
    channels: &BTreeMap<String, ChannelLookup>,
) -> BindingEntry {
    let lookup = channels.get(&item.channel);
    let bound_channel = match lookup {
        Some(ChannelLookup::Bound(index)) => &local.channels[*index],
        Some(ChannelLookup::Missing) | None => {
            return BindingEntry {
                kind: item.kind.clone(),
                reference: item.reference.clone(),
                channel: item.channel.clone(),
                object: item.object.clone(),
                status: BindingStatus::Missing,
                local: None,
                detail: format!("逻辑通道 {} 未绑定", item.channel),
            };
        }
        Some(ChannelLookup::Ambiguous(indices)) => {
            return BindingEntry {
                kind: item.kind.clone(),
                reference: item.reference.clone(),
                channel: item.channel.clone(),
                object: item.object.clone(),
                status: BindingStatus::Ambiguous,
                local: None,
                detail: format!("逻辑通道 {} 有 {} 个本地定义", item.channel, indices.len()),
            };
        }
    };
    let candidates: Vec<&LocalObject> = bound_channel
        .objects
        .iter()
        .filter(|object| object.id == item.object)
        .collect();
    match candidates.as_slice() {
        [] => {
            let same_name = bound_channel
                .objects
                .iter()
                .find(|object| !object.name.is_empty() && object.name == item.object);
            let detail = match same_name {
                Some(other) => format!(
                    "本地缺少对象 {}；存在同名定义 {}，禁止按显示名绑定",
                    item.object, other.id
                ),
                None => format!("本地通道 {} 缺少对象 {}", item.channel, item.object),
            };
            BindingEntry {
                kind: item.kind.clone(),
                reference: item.reference.clone(),
                channel: item.channel.clone(),
                object: item.object.clone(),
                status: BindingStatus::Missing,
                local: None,
                detail,
            }
        }
        [one] => {
            if !kind_compatible(&item.kind, &one.kind) {
                return BindingEntry {
                    kind: item.kind.clone(),
                    reference: item.reference.clone(),
                    channel: item.channel.clone(),
                    object: item.object.clone(),
                    status: BindingStatus::Incompatible,
                    local: Some(one.id.clone()),
                    detail: format!("期望类别 {}，本地类别 {}", item.kind, one.kind),
                };
            }
            if !item.signature.is_empty() && item.signature != one.signature {
                let local_signature = if one.signature.is_empty() {
                    "缺失"
                } else {
                    one.signature.as_str()
                };
                return BindingEntry {
                    kind: item.kind.clone(),
                    reference: item.reference.clone(),
                    channel: item.channel.clone(),
                    object: item.object.clone(),
                    status: BindingStatus::Incompatible,
                    local: Some(one.id.clone()),
                    detail: format!(
                        "本地签名 {local_signature} 与配置签名 {} 不一致",
                        item.signature
                    ),
                };
            }
            BindingEntry {
                kind: item.kind.clone(),
                reference: item.reference.clone(),
                channel: item.channel.clone(),
                object: item.object.clone(),
                status: BindingStatus::Bound,
                local: Some(one.id.clone()),
                detail: "已绑定本地定义".to_owned(),
            }
        }
        many => BindingEntry {
            kind: item.kind.clone(),
            reference: item.reference.clone(),
            channel: item.channel.clone(),
            object: item.object.clone(),
            status: BindingStatus::Ambiguous,
            local: None,
            detail: format!("本地对象 ID {} 有 {} 个定义", item.object, many.len()),
        },
    }
}

fn bind_event(
    event: u16,
    profile: &SignalProfile,
    local: &LocalCatalog,
    channels: &BTreeMap<String, ChannelLookup>,
) -> BindingEntry {
    let reference = format!("event:{event}");
    let entry = |status: BindingStatus, local: Option<String>, detail: String| BindingEntry {
        kind: "event".to_owned(),
        reference: reference.clone(),
        channel: String::new(),
        object: event.to_string(),
        status,
        local,
        detail,
    };
    if profile.channels.is_empty() {
        let supporting: Vec<&LocalChannel> = local
            .channels
            .iter()
            .filter(|channel| channel.events.contains(&event))
            .collect();
        return match supporting.as_slice() {
            [] => entry(
                BindingStatus::Missing,
                None,
                format!("本地没有支持事件 {event} 的通道"),
            ),
            [one] => entry(
                BindingStatus::Bound,
                Some(one.id.clone()),
                format!("已绑定事件 {event}"),
            ),
            many => entry(
                BindingStatus::Ambiguous,
                None,
                format!("本地有 {} 个通道支持事件 {event}", many.len()),
            ),
        };
    }
    let mut bound_indices = Vec::new();
    let mut seen = BTreeSet::new();
    for channel in &profile.channels {
        if !seen.insert(channel.as_str()) {
            continue;
        }
        match channels.get(channel) {
            Some(ChannelLookup::Bound(index)) => bound_indices.push(*index),
            Some(ChannelLookup::Missing) | None => {
                return entry(
                    BindingStatus::Missing,
                    None,
                    format!("逻辑通道 {channel} 未绑定，无法确认事件 {event}"),
                );
            }
            Some(ChannelLookup::Ambiguous(_)) => {
                return entry(
                    BindingStatus::Ambiguous,
                    None,
                    format!("逻辑通道 {channel} 定义不唯一，无法确认事件 {event}"),
                );
            }
        }
    }
    let unsupported: Vec<String> = bound_indices
        .iter()
        .filter_map(|index| {
            let channel = &local.channels[*index];
            (!channel.events.contains(&event)).then(|| {
                if channel.label.is_empty() {
                    channel.id.clone()
                } else {
                    channel.label.clone()
                }
            })
        })
        .collect();
    if !unsupported.is_empty() {
        return entry(
            BindingStatus::Incompatible,
            None,
            format!("本地通道 {} 不支持事件 {event}", unsupported.join("、")),
        );
    }
    let ids: Vec<String> = bound_indices
        .iter()
        .map(|index| local.channels[*index].id.clone())
        .collect();
    entry(
        BindingStatus::Bound,
        Some(ids.join(",")),
        format!("已绑定事件 {event}"),
    )
}

/// 将仅信号配置按稳定 ID 绑定到本地通道与定义，缺失、歧义和不兼容逐项报告。
pub fn bind_signal_profile(profile: &SignalProfile, local: &LocalCatalog) -> BindingReport {
    let mut entries = Vec::new();
    let mut channels = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for channel in &profile.channels {
        if !seen.insert(channel.as_str()) {
            continue;
        }
        let candidates: Vec<usize> = local
            .channels
            .iter()
            .enumerate()
            .filter(|(_, candidate)| candidate.id.as_str() == channel.as_str())
            .map(|(index, _)| index)
            .collect();
        match candidates.as_slice() {
            [] => {
                channels.insert(channel.clone(), ChannelLookup::Missing);
                entries.push(BindingEntry {
                    kind: "channel".to_owned(),
                    reference: channel.clone(),
                    channel: channel.clone(),
                    object: channel.clone(),
                    status: BindingStatus::Missing,
                    local: None,
                    detail: format!("本地缺少逻辑通道 {channel}"),
                });
            }
            [index] => {
                channels.insert(channel.clone(), ChannelLookup::Bound(*index));
                let local_channel = &local.channels[*index];
                let label = if local_channel.label.is_empty() {
                    local_channel.id.as_str()
                } else {
                    local_channel.label.as_str()
                };
                entries.push(BindingEntry {
                    kind: "channel".to_owned(),
                    reference: channel.clone(),
                    channel: channel.clone(),
                    object: channel.clone(),
                    status: BindingStatus::Bound,
                    local: Some(local_channel.id.clone()),
                    detail: format!("已绑定本地通道 {label}"),
                });
            }
            many => {
                channels.insert(channel.clone(), ChannelLookup::Ambiguous(many.to_vec()));
                entries.push(BindingEntry {
                    kind: "channel".to_owned(),
                    reference: channel.clone(),
                    channel: channel.clone(),
                    object: channel.clone(),
                    status: BindingStatus::Ambiguous,
                    local: None,
                    detail: format!("本地逻辑通道 {channel} 有 {} 个定义", many.len()),
                });
            }
        }
    }
    for item in &profile.items {
        entries.push(bind_item(item, local, &channels));
    }
    for event in &profile.events {
        entries.push(bind_event(*event, profile, local, &channels));
    }
    BindingReport { entries }
}

fn mapping_pairs(
    input: &str,
    label: &str,
    max_entries: usize,
) -> Result<Vec<(String, String)>, String> {
    if input.len() > MAX_REMAP_TEXT_BYTES {
        return Err(format!("{label}文本超过 {MAX_REMAP_TEXT_BYTES} 字节上限"));
    }
    if input
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(format!("{label}含非法控制字符"));
    }
    let mut entries = Vec::new();
    for (index, line) in input.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        for item in line.split(';') {
            let item = item.trim();
            if item.is_empty() || item.starts_with('#') {
                continue;
            }
            if item.len() > MAX_REMAP_ITEM_BYTES {
                return Err(format!(
                    "{label}第 {} 行单项超过 {MAX_REMAP_ITEM_BYTES} 字节上限",
                    index + 1
                ));
            }
            let (from, to) = item
                .split_once('=')
                .ok_or_else(|| format!("{label}第 {} 行缺少 =", index + 1))?;
            if to.contains('=') {
                return Err(format!("{label}第 {} 行存在多个 =", index + 1));
            }
            let from = from.trim();
            let to = to.trim();
            if from.is_empty() || to.is_empty() {
                return Err(format!("{label}第 {} 行缺少源或目标", index + 1));
            }
            if entries.len() >= max_entries {
                return Err(format!("{label}最多支持 {max_entries} 项"));
            }
            entries.push((from.to_owned(), to.to_owned()));
        }
    }
    Ok(entries)
}

fn parse_channel_remaps(input: &str) -> Result<Vec<ChannelRemap>, String> {
    let mut seen = BTreeSet::new();
    let mut remaps = Vec::new();
    for (from, to) in mapping_pairs(input, "通道映射", MAX_CHANNEL_REMAPS)? {
        validate_channel_name(&from)?;
        validate_channel_name(&to)?;
        if !seen.insert(from.clone()) {
            return Err(format!("通道映射重复源：{from}"));
        }
        remaps.push(ChannelRemap { from, to });
    }
    Ok(remaps)
}

fn validate_object_name(object: &str) -> Result<(), String> {
    if object.is_empty()
        || object.trim() != object
        || object.chars().count() > MAX_OBJECT_ID_CHARS
        || object.chars().any(|ch| ch.is_control() || ch == '/')
    {
        return Err(format!("对象 ID 无效：{object:?}"));
    }
    Ok(())
}

fn parse_remap_reference(reference: &str) -> Result<(String, String), String> {
    if let Some((channel, object)) = reference.split_once('/') {
        if object.contains('/') {
            return Err(format!("对象引用含多余分隔符：{reference}"));
        }
        validate_channel_name(channel)?;
        validate_object_name(object)?;
        Ok((channel.to_owned(), object.to_owned()))
    } else {
        validate_object_name(reference)?;
        Ok((DEFAULT_LOGICAL_CHANNEL.to_owned(), reference.to_owned()))
    }
}

fn format_reference(channel: &str, object: &str) -> String {
    if channel == DEFAULT_LOGICAL_CHANNEL {
        object.to_owned()
    } else {
        format!("{channel}/{object}")
    }
}

fn parse_object_remaps(input: &str) -> Result<Vec<ObjectRemap>, String> {
    let mut seen = BTreeSet::new();
    let mut remaps = Vec::new();
    for (from, to) in mapping_pairs(input, "对象映射", MAX_OBJECT_REMAPS)? {
        let (from_channel, from_object) = parse_remap_reference(&from)?;
        let (to_channel, to_object) = parse_remap_reference(&to)?;
        let source = (from_channel.clone(), from_object.clone());
        if !seen.insert(source) {
            return Err(format!("对象映射重复源：{from}"));
        }
        remaps.push(ObjectRemap {
            from_channel,
            from_object,
            to_channel,
            to_object,
        });
    }
    Ok(remaps)
}

fn unique_local_channel<'a>(
    local: &'a LocalCatalog,
    id: &str,
    context: &str,
) -> Result<&'a LocalChannel, String> {
    let mut matches = local.channels.iter().filter(|channel| channel.id == id);
    let Some(channel) = matches.next() else {
        return Err(format!("{context}：本地缺少逻辑通道 {id}"));
    };
    if matches.next().is_some() {
        return Err(format!("{context}：本地逻辑通道 {id} 定义不唯一"));
    }
    Ok(channel)
}

fn validate_object_target(
    item: &SignalProfileItem,
    local: &LocalCatalog,
    channel_id: &str,
    object_id: &str,
) -> Result<(), String> {
    let channel = unique_local_channel(local, channel_id, &format!("对象 {}", item.reference))?;
    let mut matches = channel
        .objects
        .iter()
        .filter(|object| object.id == object_id);
    let Some(object) = matches.next() else {
        let same_name = channel
            .objects
            .iter()
            .find(|object| !object.name.is_empty() && object.name == object_id);
        return Err(match same_name {
            Some(other) => format!(
                "本地缺少对象 {object_id}；存在同名定义 {}，禁止按显示名绑定",
                other.id
            ),
            None => format!("本地通道 {channel_id} 缺少对象 {object_id}"),
        });
    };
    if matches.next().is_some() {
        return Err(format!(
            "本地通道 {channel_id} 的对象 ID {object_id} 定义不唯一"
        ));
    }
    if !kind_compatible(&item.kind, &object.kind) {
        return Err(format!(
            "对象 {} 期望类别 {}，本地类别 {}",
            item.reference, item.kind, object.kind
        ));
    }
    if !item.signature.is_empty() && item.signature != object.signature {
        let local_signature = if object.signature.is_empty() {
            "缺失"
        } else {
            object.signature.as_str()
        };
        return Err(format!(
            "对象 {} 本地签名 {local_signature} 与配置签名 {} 不一致",
            item.reference, item.signature
        ));
    }
    Ok(())
}

type DeviceTargets = BTreeMap<(String, String), (String, String)>;

fn resolve_device_remap(
    profile: &SignalProfile,
    local: &LocalCatalog,
    remap: &DeviceRemap,
) -> Result<(DeviceTargets, Vec<SignalProfileItem>), String> {
    let profile_channels: BTreeSet<&str> = profile.channels.iter().map(String::as_str).collect();
    let mut channel_targets = BTreeMap::new();
    for mapping in &remap.channels {
        validate_channel_name(&mapping.from)?;
        validate_channel_name(&mapping.to)?;
        if !profile_channels.contains(mapping.from.as_str()) {
            return Err(format!(
                "通道映射引用了工程中不存在的通道：{}",
                mapping.from
            ));
        }
        unique_local_channel(local, &mapping.to, &format!("通道 {}", mapping.from))?;
        if channel_targets
            .insert(mapping.from.clone(), mapping.to.clone())
            .is_some()
        {
            return Err(format!("通道映射重复源：{}", mapping.from));
        }
    }
    let mut effective_channels = BTreeMap::new();
    for source in &profile.channels {
        let target = channel_targets
            .get(source)
            .cloned()
            .unwrap_or_else(|| source.clone());
        if let Some(previous) = effective_channels.insert(target.clone(), source.clone()) {
            return Err(format!(
                "通道重映射会将 {previous} 与 {source} 合并到 {target}"
            ));
        }
    }

    let items_by_source: BTreeMap<(String, String), &SignalProfileItem> = profile
        .items
        .iter()
        .map(|item| ((item.channel.clone(), item.object.clone()), item))
        .collect();
    let mut explicit_objects = BTreeMap::new();
    for mapping in &remap.objects {
        validate_channel_name(&mapping.from_channel)?;
        validate_channel_name(&mapping.to_channel)?;
        validate_object_name(&mapping.from_object)?;
        validate_object_name(&mapping.to_object)?;
        let source = (mapping.from_channel.clone(), mapping.from_object.clone());
        let Some(item) = items_by_source.get(&source) else {
            return Err(format!(
                "对象映射引用了工程中不存在的对象：{}",
                format_reference(&mapping.from_channel, &mapping.from_object)
            ));
        };
        validate_object_target(item, local, &mapping.to_channel, &mapping.to_object)?;
        if explicit_objects
            .insert(
                source,
                (mapping.to_channel.clone(), mapping.to_object.clone()),
            )
            .is_some()
        {
            return Err(format!(
                "对象映射重复源：{}",
                format_reference(&mapping.from_channel, &mapping.from_object)
            ));
        }
    }

    let mut targets = BTreeMap::new();
    let mut target_sources = BTreeMap::new();
    for item in &profile.items {
        let source = (item.channel.clone(), item.object.clone());
        let target = if let Some(target) = explicit_objects.get(&source) {
            target.clone()
        } else if let Some(channel) = channel_targets.get(&item.channel) {
            (channel.clone(), item.object.clone())
        } else {
            source.clone()
        };
        if let Some(previous) = target_sources.insert(target.clone(), source.clone())
            && previous != source
        {
            return Err(format!(
                "重映射会将 {} 与 {} 合并到 {}",
                format_reference(&previous.0, &previous.1),
                format_reference(&source.0, &source.1),
                format_reference(&target.0, &target.1)
            ));
        }
        targets.insert(source, target);
    }

    let mut items = Vec::with_capacity(profile.items.len());
    for item in &profile.items {
        let source = (item.channel.clone(), item.object.clone());
        let (channel, object) = targets
            .get(&source)
            .ok_or_else(|| format!("对象 {} 缺少重映射结果", item.reference))?;
        items.push(SignalProfileItem {
            reference: format_reference(channel, object),
            channel: channel.clone(),
            object: object.clone(),
            kind: item.kind.clone(),
            signature: item.signature.clone(),
        });
    }
    Ok((targets, items))
}

fn remap_layout(
    layout: &Layout,
    targets: &BTreeMap<(String, String), (String, String)>,
) -> Result<Layout, String> {
    let map_reference = |reference: &str| -> Result<String, String> {
        let (channel, object) = split_reference(reference);
        let source = (channel, object);
        let target = targets
            .get(&source)
            .ok_or_else(|| format!("布局引用不在对象清单中：{reference}"))?;
        if target == &source {
            Ok(reference.to_owned())
        } else {
            Ok(format_reference(&target.0, &target.1))
        }
    };

    let mut pages = Vec::with_capacity(layout.pages.len());
    for (name, signals) in &layout.pages {
        let mapped = signals
            .iter()
            .map(|reference| map_reference(reference))
            .collect::<Result<Vec<_>, _>>()?;
        pages.push((name.clone(), mapped));
    }
    let shared = layout
        .shared
        .iter()
        .map(|members| {
            members
                .iter()
                .map(|reference| map_reference(reference))
                .collect::<Result<Vec<_>, String>>()
        })
        .collect::<Result<Vec<_>, _>>()?;
    let groups: Vec<Vec<Group>> = layout
        .groups
        .iter()
        .map(|page| {
            page.iter()
                .map(|(name, members, collapsed)| {
                    let mapped = members
                        .iter()
                        .map(|reference| map_reference(reference))
                        .collect::<Result<Vec<_>, String>>()?;
                    Ok((name.clone(), mapped, *collapsed))
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .collect::<Result<Vec<_>, _>>()?;

    if layout.calibrations_a.len() > layout.pages.len()
        || layout.calibrations_b.len() > layout.pages.len()
    {
        return Err("标定选量页数与工况页不一致".into());
    }
    let mut calibrations_a = vec![Vec::new(); layout.pages.len()];
    let mut calibrations_b = vec![Vec::new(); layout.pages.len()];
    for (index, symbols) in layout.calibrations_a.iter().enumerate() {
        for symbol in symbols {
            let source = ("A".to_owned(), symbol.clone());
            let (channel, object) = targets
                .get(&source)
                .ok_or_else(|| format!("标定 A 引用缺少重映射结果：{symbol}"))?;
            match channel.as_str() {
                "A" => calibrations_a[index].push(object.clone()),
                "B" => calibrations_b[index].push(object.clone()),
                target => {
                    return Err(format!(
                        "标定 A/{symbol} 只能重映射到本地通道 A 或 B，不能映射到 {target}"
                    ));
                }
            }
        }
    }
    for (index, symbols) in layout.calibrations_b.iter().enumerate() {
        for symbol in symbols {
            let source = ("B".to_owned(), symbol.clone());
            let (channel, object) = targets
                .get(&source)
                .ok_or_else(|| format!("标定 B 引用缺少重映射结果：{symbol}"))?;
            match channel.as_str() {
                "A" => calibrations_a[index].push(object.clone()),
                "B" => calibrations_b[index].push(object.clone()),
                target => {
                    return Err(format!(
                        "标定 B/{symbol} 只能重映射到本地通道 A 或 B，不能映射到 {target}"
                    ));
                }
            }
        }
    }

    let mut remapped = layout.clone();
    remapped.pages = pages;
    remapped.shared = shared;
    remapped.groups = groups;
    remapped.calibrations_a = calibrations_a;
    remapped.calibrations_b = calibrations_b;
    remapped.validate()?;
    Ok(remapped)
}

fn remapped_package_config(package: &PortableProject, layout: &Layout) -> Result<String, String> {
    let mut table = toml::from_str::<toml::Table>(&package.config)
        .map_err(|error| format!("工程配置 TOML 无效：{error}"))?;
    match package.purpose {
        ExportPurpose::FullMigration => {
            table.insert(
                WORKBENCH_SECTION.into(),
                toml::Value::try_from(layout)
                    .map_err(|error| format!("工作台布局序列化失败：{error}"))?,
            );
        }
        ExportPurpose::SignalProfile => {
            let meta_value = table
                .remove(SIGNAL_PROFILE_SECTION)
                .ok_or("仅信号配置缺少 signal_profile 表")?;
            let mut meta: SignalProfileTable = meta_value
                .try_into()
                .map_err(|error: toml::de::Error| format!("signal_profile 无效：{error}"))?;
            meta.channels = derive_channels(layout);
            let mut workbench_value = toml::Value::try_from(layout)
                .map_err(|error| format!("工作台布局序列化失败：{error}"))?;
            let workbench = workbench_value
                .as_table_mut()
                .ok_or("工作台布局不是 TOML 表")?;
            for key in ["active", "chart_hidden", "view"] {
                workbench.remove(key);
            }
            table.insert(
                SIGNAL_PROFILE_SECTION.into(),
                toml::Value::try_from(&meta)
                    .map_err(|error| format!("signal_profile 序列化失败：{error}"))?,
            );
            table.insert(WORKBENCH_SECTION.into(), workbench_value);
        }
    }
    let config = toml::to_string(&table).map_err(|error| format!("工程配置序列化失败：{error}"))?;
    match package.purpose {
        ExportPurpose::FullMigration => {
            Layout::parse(&config)?;
        }
        ExportPurpose::SignalProfile => {
            parse_profile_layout(&config)?;
        }
    }
    Ok(config)
}

/// 已提取的工程，显式打开时构造侧车参数。
#[derive(Clone)]
pub struct Project {
    /// 原始配置供编辑和再次导出。
    pub config: String,
    /// 工况与选量。
    pub layout: Layout,
    /// 只传递本地配置和已提取的依赖文件。
    pub args: Vec<String>,
}
impl Project {
    /// 只接受工程目录内的文件，拒绝导入完成后被篡改的越界引用。
    pub fn open(dir: &Path) -> Result<Self, String> {
        let dir = dir.canonicalize().map_err(|e| e.to_string())?;
        let path = dir.join(CONFIG_FILE);
        let config = super::portable::read_config_file(&path)?;
        let table = toml::from_str::<toml::Table>(&config).map_err(|e| e.to_string())?;
        let mut args = vec!["--config".into(), path.to_string_lossy().into_owned()];
        for (key, _) in DEPENDENCY_FIELDS {
            if let Some(value) = table.get(key) {
                let file = dir
                    .join(value.as_str().ok_or_else(|| format!("{key} 路径无效"))?)
                    .canonicalize()
                    .map_err(|e| format!("{key}：{e}"))?;
                if !file.starts_with(&dir) || !file.is_file() {
                    return Err(format!("{key} 不在工程目录中"));
                }
                args.extend([format!("--{key}"), file.to_string_lossy().into_owned()]);
            }
        }
        let layout = Layout::parse(&config)?;
        Ok(Self {
            config,
            layout,
            args,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portable::{DependencyKind, PortableFile};
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SERIAL: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "openape-project-{label}-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn shared_references_round_trip_before_first_sample() {
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages(
            vec![
                ("低速".into(), vec!["a".into()]),
                ("高速".into(), vec!["b".into(), "a".into()]),
            ],
            1,
        )
        .unwrap();
        let pack = Layout::capture(&data)
            .pack("schema_version=1", Path::new("."))
            .unwrap();
        let bytes = pack.encode().unwrap();
        let mut restored = Workbench::new(NonZeroUsize::MIN);
        Layout::parse(&PortableProject::decode(&bytes).unwrap().config)
            .unwrap()
            .restore(&mut restored)
            .unwrap();
        restored.reset_stream();
        assert_eq!(restored.selected(), ["b", "a"]);
        assert!(restored.show_page(0));
        assert_eq!(restored.selected(), ["a"]);
        assert!(
            restored
                .restore_pages(vec![("x".into(), vec!["a".into(), "a".into()])], 0)
                .is_err()
        );
        assert_eq!(restored.selected(), ["a"]);
    }

    #[test]
    fn shared_groups_round_trip_and_legacy_layout_defaults_empty() {
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages_with_shared(
            vec![
                ("低速".into(), vec!["a".into(), "b".into()]),
                ("高速".into(), vec!["b".into(), "a".into()]),
            ],
            vec![vec!["a".into()], vec!["b".into(), "a".into()]],
            1,
        )
        .unwrap();
        let pack = Layout::capture(&data)
            .pack("schema_version=1", Path::new("."))
            .unwrap();
        let config = PortableProject::decode(&pack.encode().unwrap())
            .unwrap()
            .config;
        let mut restored = Workbench::new(NonZeroUsize::MIN);
        Layout::parse(&config)
            .unwrap()
            .restore(&mut restored)
            .unwrap();
        assert_eq!(restored.active_page(), 1);
        assert_eq!(restored.selected(), ["b", "a"]);
        assert_eq!(restored.shared_members(), ["b", "a"]);
        assert!(restored.show_page(0));
        assert_eq!(restored.shared_members(), ["a"]);

        let legacy = r#"
schema_version = 1
[workbench]
active = 0
pages = [["旧页", ["a", "b"]]]
"#;
        let parsed = Layout::parse(legacy).unwrap();
        assert_eq!(parsed.shared, vec![Vec::<String>::new()]);
        assert_eq!(parsed.calibrations_a, vec![Vec::<String>::new()]);
        assert_eq!(parsed.calibrations_b, vec![Vec::<String>::new()]);
        let mut old = Workbench::new(NonZeroUsize::MIN);
        parsed.restore(&mut old).unwrap();
        assert_eq!(old.selected(), ["a", "b"]);
        assert!(old.shared_members().is_empty());
        assert!(old.page_calibrations("A").is_empty());
        assert!(old.page_calibrations("B").is_empty());
    }

    #[test]
    fn invalid_shared_layout_is_rejected_before_atomic_restore() {
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages_with_shared(
            vec![("旧页".into(), vec!["a".into(), "b".into()])],
            vec![vec!["a".into()]],
            0,
        )
        .unwrap();
        let invalid = [
            Layout {
                active: 0,
                view: WorkspaceView::default(),
                chart_hidden: false,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: vec![vec![], vec![]],
                calibrations_a: Vec::new(),
                calibrations_b: Vec::new(),
                groups: Vec::new(),
            },
            Layout {
                active: 0,
                view: WorkspaceView::default(),
                chart_hidden: false,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: vec![vec!["b".into()]],
                calibrations_a: Vec::new(),
                calibrations_b: Vec::new(),
                groups: Vec::new(),
            },
            Layout {
                active: 0,
                view: WorkspaceView::default(),
                chart_hidden: false,
                pages: vec![("新页".into(), vec!["a".into(), "b".into()])],
                shared: vec![vec!["a".into(), "a".into()]],
                calibrations_a: Vec::new(),
                calibrations_b: Vec::new(),
                groups: Vec::new(),
            },
        ];
        for layout in invalid {
            assert!(layout.restore(&mut data).is_err());
            assert_eq!(data.page_names().collect::<Vec<_>>(), ["旧页"]);
            assert_eq!(data.selected(), ["a", "b"]);
            assert_eq!(data.shared_members(), ["a"]);
        }
        assert!(
            data.restore_pages_with_shared(
                vec![
                    ("甲".into(), vec!["a".into()]),
                    ("乙".into(), vec!["b".into()]),
                ],
                vec![vec!["a".into()], vec!["a".into()]],
                0,
            )
            .is_err()
        );
        assert_eq!(data.selected(), ["a", "b"]);
        assert_eq!(data.shared_members(), ["a"]);
        assert!(
            Layout::parse(
                r#"
schema_version = 1
[workbench]
active = 0
pages = [["新页", ["a"]]]
shared = [["missing"]]
"#
            )
            .is_err()
        );
    }

    #[test]
    fn page_calibrations_round_trip_and_legacy_layout_defaults_empty() {
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages_with_shared_and_calibrations(
            vec![
                ("低速".into(), vec!["a".into(), "b".into()]),
                ("高速".into(), vec!["b".into()]),
            ],
            vec![vec!["a".into()], Vec::new()],
            vec![vec!["cal_a".into(), "cal_b".into()], Vec::new()],
            vec![Vec::new(), vec!["cal_c".into(), "cal_a".into()]],
            1,
        )
        .unwrap();
        let pack = Layout::capture(&data)
            .pack("schema_version=1", Path::new("."))
            .unwrap();
        let config = PortableProject::decode(&pack.encode().unwrap())
            .unwrap()
            .config;
        assert!(config.contains("calibrations_a"));
        assert!(config.contains("calibrations_b"));
        let mut restored = Workbench::new(NonZeroUsize::MIN);
        Layout::parse(&config)
            .unwrap()
            .restore(&mut restored)
            .unwrap();
        assert_eq!(restored.active_page(), 1);
        assert!(restored.page_calibrations("A").is_empty());
        assert_eq!(restored.page_calibrations("B"), ["cal_c", "cal_a"]);
        assert!(restored.show_page(0));
        assert_eq!(restored.page_calibrations("A"), ["cal_a", "cal_b"]);
        assert!(restored.page_calibrations("B").is_empty());

        let legacy = r#"
schema_version = 1
[workbench]
active = 0
pages = [["旧页", ["a", "b"]], ["第二页", ["b"]]]
"#;
        let parsed = Layout::parse(legacy).unwrap();
        assert_eq!(
            parsed.calibrations_a,
            vec![Vec::<String>::new(), Vec::<String>::new()]
        );
        assert_eq!(
            parsed.calibrations_b,
            vec![Vec::<String>::new(), Vec::<String>::new()]
        );
        let mut old = Workbench::new(NonZeroUsize::MIN);
        parsed.restore(&mut old).unwrap();
        assert!(old.page_calibrations("A").is_empty());
        assert!(old.page_calibrations("B").is_empty());
        assert!(old.show_page(1));
        assert!(old.page_calibrations("A").is_empty());
    }

    #[test]
    fn invalid_calibration_layout_is_rejected_before_atomic_restore() {
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages_with_shared_and_calibrations(
            vec![("旧页".into(), vec!["a".into()])],
            vec![Vec::new()],
            vec![vec!["old_a".into()]],
            vec![vec!["old_b".into()]],
            0,
        )
        .unwrap();
        let too_many: Vec<String> = (0..257).map(|index| format!("cal_{index}")).collect();
        let invalid = [
            Layout {
                active: 0,
                view: WorkspaceView::default(),
                chart_hidden: false,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: Vec::new(),
                calibrations_a: vec![Vec::new(), Vec::new()],
                calibrations_b: vec![Vec::new()],
                groups: Vec::new(),
            },
            Layout {
                active: 0,
                view: WorkspaceView::default(),
                chart_hidden: false,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: Vec::new(),
                calibrations_a: vec![vec!["a".into(), "a".into()]],
                calibrations_b: vec![Vec::new()],
                groups: Vec::new(),
            },
            Layout {
                active: 0,
                view: WorkspaceView::default(),
                chart_hidden: false,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: Vec::new(),
                calibrations_a: vec![too_many],
                calibrations_b: vec![Vec::new()],
                groups: Vec::new(),
            },
            Layout {
                active: 0,
                view: WorkspaceView::default(),
                chart_hidden: false,
                pages: vec![("新页".into(), vec!["a".into()])],
                shared: Vec::new(),
                calibrations_a: vec![vec!["bad=symbol".into()]],
                calibrations_b: vec![Vec::new()],
                groups: Vec::new(),
            },
        ];
        for layout in invalid {
            assert!(layout.restore(&mut data).is_err());
            assert_eq!(data.page_names().collect::<Vec<_>>(), ["旧页"]);
            assert_eq!(data.selected(), ["a"]);
            assert_eq!(data.page_calibrations("A"), ["old_a"]);
            assert_eq!(data.page_calibrations("B"), ["old_b"]);
        }
        assert!(
            Layout::parse(
                r#"
schema_version = 1
[workbench]
active = 0
pages = [["新页", ["a"]]]
calibrations_a = [["dup", "dup"]]
calibrations_b = [[]]
"#
            )
            .is_err()
        );
    }

    #[test]
    fn calibration_layout_restore_keeps_live_history() {
        use openape_workbench::{Event, Point, Raw};

        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.apply(Event::Value(
            "a".into(),
            Point {
                time_us: 1,
                raw: Raw::Can(1),
                value: 2.0,
            },
        ));
        data.apply(Event::DaqReceived);
        Layout {
            active: 0,
            view: WorkspaceView::default(),
            chart_hidden: false,
            pages: vec![("新页".into(), vec!["a".into()])],
            shared: Vec::new(),
            calibrations_a: vec![vec!["cal_a".into()]],
            calibrations_b: vec![vec!["cal_b".into()]],
            groups: Vec::new(),
        }
        .restore(&mut data)
        .unwrap();
        assert_eq!(data.table().row_count(), 1);
        assert_eq!(data.curve("a").unwrap().len(), 1);
        assert_eq!(data.counts(), (1, 0));
        assert_eq!(data.page_calibrations("A"), ["cal_a"]);
        assert_eq!(data.page_calibrations("B"), ["cal_b"]);
    }

    #[test]
    fn extracted_project_keeps_relative_dependencies_and_reopens_after_move() {
        let root = TempDir::new("move");
        let config = r#"schema_version = 1
a2l = "dependencies/ecu.a2l"
dbc = "dependencies/car.dbc"
elf = "dependencies/ecu.elf"

[workbench]
active = 1
pages = [["低速", ["A/rpm", "can:rpm"]], ["高速", ["B/rpm", "A/rpm"]]]
shared = [[], ["B/rpm"]]
calibrations_a = [["cal_a"], ["cal_b"]]
calibrations_b = [[], ["cal_c"]]
"#;
        let package = PortableProject::new(
            config,
            vec![
                PortableFile::new(
                    "dependencies/ecu.a2l",
                    DependencyKind::A2l,
                    b"ASAP2".to_vec(),
                ),
                PortableFile::new(
                    "dependencies/car.dbc",
                    DependencyKind::Dbc,
                    b"VERSION \"\"\n".to_vec(),
                ),
                PortableFile::new(
                    "dependencies/ecu.elf",
                    DependencyKind::Elf,
                    vec![0x7f, b'E', b'L', b'F'],
                ),
            ],
        )
        .unwrap();
        let package_path = root.path().join("project.openape");
        package.export(&package_path).unwrap();

        let target = root.path().join("imported");
        extract(&package_path, &target).unwrap();
        assert_eq!(
            fs::read_to_string(target.join(CONFIG_FILE)).unwrap(),
            config
        );
        let target = target.canonicalize().unwrap();
        let opened = Project::open(&target).unwrap();
        assert_eq!(opened.config, config);
        assert_eq!(opened.args[0], "--config");
        assert_eq!(
            Path::new(&opened.args[1]),
            target.join(CONFIG_FILE).as_path()
        );
        for (flag, name) in [
            ("--a2l", "ecu.a2l"),
            ("--dbc", "car.dbc"),
            ("--elf", "ecu.elf"),
        ] {
            let index = opened.args.iter().position(|arg| arg == flag).unwrap();
            let expected = target.join("dependencies").join(name);
            assert_eq!(Path::new(&opened.args[index + 1]), expected.as_path());
        }

        let mut restored = Workbench::new(NonZeroUsize::MIN);
        opened.layout.restore(&mut restored).unwrap();
        assert_eq!(restored.active_page(), 1);
        assert_eq!(restored.selected(), ["B/rpm", "A/rpm"]);
        assert_eq!(restored.shared_members(), ["B/rpm"]);
        assert_eq!(restored.page_calibrations("B"), ["cal_c"]);
        assert!(restored.show_page(0));
        assert_eq!(restored.selected(), ["A/rpm", "can:rpm"]);
        assert_eq!(restored.page_calibrations("A"), ["cal_a"]);

        let moved = root.path().join("moved");
        fs::rename(&target, &moved).unwrap();
        let moved = moved.canonicalize().unwrap();
        let reopened = Project::open(&moved).unwrap();
        assert_eq!(reopened.layout.active, 1);
        let index = reopened.args.iter().position(|arg| arg == "--a2l").unwrap();
        assert_eq!(
            Path::new(&reopened.args[index + 1]),
            moved.join("dependencies/ecu.a2l").as_path()
        );
    }

    #[test]
    fn extract_rejects_invalid_layout_and_dependency_references_without_touching_target() {
        let root = TempDir::new("reject");
        let embedded = || {
            PortableFile::new(
                "dependencies/ecu.a2l",
                DependencyKind::A2l,
                b"ASAP2".to_vec(),
            )
        };
        let cases = [
            (
                "layout",
                PortableProject::new(
                    "schema_version = 1\n[workbench]\nactive = 0\npages = []\n",
                    Vec::new(),
                )
                .unwrap(),
            ),
            (
                "missing",
                PortableProject::new(
                    "schema_version = 1\na2l = \"dependencies/missing.a2l\"\n",
                    vec![embedded()],
                )
                .unwrap(),
            ),
            (
                "escape",
                PortableProject::new(
                    "schema_version = 1\na2l = \"../outside.a2l\"\n",
                    vec![embedded()],
                )
                .unwrap(),
            ),
        ];
        for (name, package) in cases {
            let package_path = root.path().join(format!("{name}.openape"));
            package.export(&package_path).unwrap();
            let target = root.path().join(format!("target-{name}"));
            fs::create_dir(&target).unwrap();
            assert!(extract(&package_path, &target).is_err(), "{name}");
            assert!(
                fs::read_dir(&target).unwrap().next().is_none(),
                "{name} 目标必须保持为空"
            );
        }
        let leftovers: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with(".openape-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn pack_rejects_invalid_layout() {
        let invalid = Layout {
            active: 0,
            view: WorkspaceView::default(),
            chart_hidden: false,
            pages: vec![
                ("重复".into(), vec!["a".into()]),
                ("重复".into(), Vec::new()),
            ],
            shared: Vec::new(),
            calibrations_a: Vec::new(),
            calibrations_b: Vec::new(),
            groups: Vec::new(),
        };
        let error = invalid
            .pack("schema_version = 1", Path::new("."))
            .unwrap_err();
        assert!(error.contains("重复"), "{error}");
    }

    #[test]
    fn legacy_project_without_workbench_restores_one_empty_page() {
        let layout = Layout::parse("schema_version = 1\n").unwrap();
        let mut restored = Workbench::new(NonZeroUsize::MIN);
        layout.restore(&mut restored).unwrap();
        assert_eq!(restored.page_names().collect::<Vec<_>>(), ["工况 1"]);
        assert!(restored.selected().is_empty());
        assert!(restored.shared_members().is_empty());
        assert!(restored.page_calibrations("A").is_empty());
        assert!(restored.page_calibrations("B").is_empty());
    }

    #[test]
    fn remap_parser_enforces_text_count_and_item_bounds() {
        let channels = (0..=MAX_CHANNEL_REMAPS)
            .map(|index| format!("c{index}=d{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let error = DeviceRemap::parse(&channels, "").unwrap_err();
        assert!(error.contains("最多支持"), "{error}");

        let objects = (0..=MAX_OBJECT_REMAPS)
            .map(|index| format!("A/o{index}=B/o{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let error = DeviceRemap::parse("", &objects).unwrap_err();
        assert!(error.contains("最多支持"), "{error}");

        let oversized = format!("x={}", "a".repeat(MAX_REMAP_ITEM_BYTES + 1));
        let error = DeviceRemap::parse(&oversized, "").unwrap_err();
        assert!(error.contains("单项超过"), "{error}");

        let error = DeviceRemap::parse("A=B\0", "").unwrap_err();
        assert!(error.contains("控制字符"), "{error}");

        let long_object = "x".repeat(MAX_OBJECT_ID_CHARS + 1);
        let error = DeviceRemap::parse("", &format!("A/x=A/{long_object}")).unwrap_err();
        assert!(error.contains("对象 ID 无效"), "{error}");
    }
}
