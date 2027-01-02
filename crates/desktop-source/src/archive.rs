//! P10.13 离线试验归档：按车辆、工况和批次打包试验材料并独立校验重开。
//!
//! 归档是目录而非单文件。目录内固定包含 `manifest.json` 与 `SHA256SUMS`，
//! 其余载荷按角色放置：录制、脚本、审计、报告与单独添加的工程依赖分别位于
//! `recordings/`、`scripts/`、`audit/`、`report/` 与 `dependencies/`，便携工程
//! 原有依赖保留其包内安全相对路径；事件与前后 CDFX 固定为 `events/events.json`
//! 与 `cdfx/` 下三个文件。清单记录逐文件大小、SHA-256、MF4 重开摘要、事件计数、
//! CDFX 差异和轴引用；校验清单额外覆盖清单自身。
//!
//! 导出先写同父目录临时目录，全部校验通过后再整体改名，失败不留下半成品。
//! 重开从归档目录重新读取并复算：MF4 用独立读端重新解析，CDFX 差异按前后
//! 文件重新计算，工程引用按包内依赖重新核对。缺件、篡改和未支持的轴引用
//! 分别进入校验报告，不静默忽略。
//!
//! `ExperimentArchive::new` 保持回放轻量报告用途；完整可复现实验必须由
//! [`ReproducibleExperimentInput`] 严格构建，清单类别明确区分为
//! [`ArchiveKind::ReplayReport`] 与 [`ArchiveKind::ReproducibleExperiment`]。

use crate::package::{read_limited, validate_path_set, validate_relative_path};
use crate::portable::{DependencyKind, PortableProject, sha256_hex};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod cdfx;
mod complete;
mod draft;
mod manifest;
mod publish;
mod recording;
mod redaction;
mod validation;
mod verify;

use cdfx::{merge_axis_reference, scan_axis_references};
pub use complete::{ArchiveKind, ExperimentArtifact, ReproducibleExperimentInput};
pub use draft::{
    ExperimentArchivePreview, ExperimentArchivePreviewEntry, ExperimentMaterialSelection,
    MATERIAL_SELECTION_EXAMPLE, PreparedExperimentArchive, prepare_experiment_archive,
    preview_experiment_archive,
};
use validation::{dependency_kind_from_path, namespaced_path, path_conflicts, validate_role_path};
use verify::read_archive;

/// 当前试验归档格式版本。
pub const SCHEMA_VERSION: u32 = 2;
const LEGACY_SCHEMA_VERSION: u32 = 1;
/// 归档清单文件名。
pub const MANIFEST_FILE: &str = "manifest.json";
/// 校验清单文件名。
pub const CHECKSUM_FILE: &str = "SHA256SUMS";
/// 脱敏后的占位文本。
pub const REDACTED: &str = "[redacted]";
/// 单个归档条目上限（与 MF4 录制上限一致）。
pub const MAX_ENTRY_BYTES: u64 = 512 << 20;
/// 整份归档载荷总大小上限。
pub const MAX_ARCHIVE_BYTES: u64 = 2 << 30;
/// 清单 JSON 上限。
pub const MAX_MANIFEST_BYTES: u64 = 8 << 20;
/// 校验清单上限。
pub const MAX_CHECKSUM_BYTES: u64 = 1 << 20;
/// 归档条目数量上限。
pub const MAX_ENTRIES: usize = 512;

const EVENTS_PATH: &str = "events/events.json";
const CDFX_BEFORE_PATH: &str = "cdfx/before.cdfx";
const CDFX_AFTER_PATH: &str = "cdfx/after.cdfx";
const CDFX_DIFF_PATH: &str = "cdfx/diff.json";
const PROJECT_PATH: &str = "project.toml";
type BoxResult<T> = Result<T, String>;

/// 试验身份与批次信息。车辆、工况、批次是归档检索键，敏感标识单列以便脱敏。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentInfo {
    /// 车辆标识或脱敏代号。
    pub vehicle: String,
    /// 工况名称。
    pub condition: String,
    /// 试验批次。
    pub batch: String,
    /// 试验编号，可为空。
    #[serde(default)]
    pub experiment_id: String,
    /// 开始时间（Unix 毫秒，0 表示未记录）。
    #[serde(default)]
    pub started_at_unix_ms: u64,
    /// 结束时间（Unix 毫秒，0 表示未记录）。
    #[serde(default)]
    pub finished_at_unix_ms: u64,
    /// 生成归档的软件版本。
    #[serde(default)]
    pub software_version: String,
    /// 其他版本信息，按名称排序保存。
    #[serde(default)]
    pub versions: BTreeMap<String, String>,
    /// 车辆识别代号，属于敏感信息。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vin: Option<String>,
    /// 设备序列号，属于敏感信息。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_serial: Option<String>,
    /// 操作者，属于敏感信息。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
}

impl ExperimentInfo {
    /// 新建试验信息，默认记录当前 crate 版本。
    pub fn new(
        vehicle: impl Into<String>,
        condition: impl Into<String>,
        batch: impl Into<String>,
    ) -> Self {
        Self {
            vehicle: vehicle.into(),
            condition: condition.into(),
            batch: batch.into(),
            experiment_id: String::new(),
            started_at_unix_ms: 0,
            finished_at_unix_ms: 0,
            software_version: env!("CARGO_PKG_VERSION").to_owned(),
            versions: BTreeMap::new(),
            vin: None,
            device_serial: None,
            operator: None,
        }
    }

    /// 设置试验编号。
    pub fn with_identifier(mut self, identifier: impl Into<String>) -> Self {
        self.experiment_id = identifier.into();
        self
    }

    /// 设置试验时间窗（Unix 毫秒）。
    pub fn with_window(mut self, started_at_unix_ms: u64, finished_at_unix_ms: u64) -> Self {
        self.started_at_unix_ms = started_at_unix_ms;
        self.finished_at_unix_ms = finished_at_unix_ms;
        self
    }

    /// 覆盖软件版本。
    pub fn with_software(mut self, version: impl Into<String>) -> Self {
        self.software_version = version.into();
        self
    }

    /// 追加一项版本信息。
    pub fn with_version(mut self, name: impl Into<String>, version: impl Into<String>) -> Self {
        self.versions.insert(name.into(), version.into());
        self
    }

    /// 设置脱敏前的车辆识别代号。
    pub fn with_vin(mut self, vin: impl Into<String>) -> Self {
        self.vin = Some(vin.into());
        self
    }

    /// 设置脱敏前的设备序列号。
    pub fn with_device_serial(mut self, serial: impl Into<String>) -> Self {
        self.device_serial = Some(serial.into());
        self
    }

    /// 设置脱敏前的操作者。
    pub fn with_operator(mut self, operator: impl Into<String>) -> Self {
        self.operator = Some(operator.into());
        self
    }

    fn validate(&self) -> BoxResult<()> {
        for (label, value) in [
            ("车辆", &self.vehicle),
            ("工况", &self.condition),
            ("批次", &self.batch),
            ("软件版本", &self.software_version),
        ] {
            if value.trim().is_empty() {
                return Err(format!("试验信息缺少{label}"));
            }
        }
        if self.finished_at_unix_ms != 0 && self.finished_at_unix_ms < self.started_at_unix_ms {
            return Err("试验结束时间早于开始时间".into());
        }
        if self.versions.keys().any(|key| key.trim().is_empty()) {
            return Err("版本名称不能为空".into());
        }
        Ok(())
    }
}

/// 一条时间轴事件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentEvent {
    /// 相对采集起点的微秒时间。
    pub time_us: u64,
    /// 事件类型或动作名。
    pub kind: String,
    /// 来源（人工、脚本或故障等）。
    #[serde(default)]
    pub source: String,
    /// 目标对象。
    #[serde(default)]
    pub target: String,
    /// 补充说明。
    #[serde(default)]
    pub detail: String,
    /// 变化前内容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// 变化后内容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

impl ExperimentEvent {
    /// 新建事件，其余字段可随后补全。
    pub fn new(time_us: u64, kind: impl Into<String>) -> Self {
        Self {
            time_us,
            kind: kind.into(),
            source: String::new(),
            target: String::new(),
            detail: String::new(),
            before: None,
            after: None,
        }
    }

    fn validate(&self) -> BoxResult<()> {
        if self.kind.trim().is_empty() {
            return Err("事件 kind 不能为空".into());
        }
        Ok(())
    }
}

/// 一条轴引用及其当前软件是否支持。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AxisReference {
    /// 引用方实例或对象。
    pub owner: String,
    /// 被引用的轴符号或路径。
    pub reference: String,
    /// 当前软件能否复现该轴引用。
    pub supported: bool,
}

impl AxisReference {
    /// 构造轴引用记录。
    pub fn new(owner: impl Into<String>, reference: impl Into<String>, supported: bool) -> Self {
        Self {
            owner: owner.into(),
            reference: reference.into(),
            supported,
        }
    }

    /// 构造未支持的轴引用记录。
    pub fn unsupported(owner: impl Into<String>, reference: impl Into<String>) -> Self {
        Self::new(owner, reference, false)
    }

    fn validate(&self) -> BoxResult<()> {
        if self.owner.trim().is_empty() || self.reference.trim().is_empty() {
            return Err("轴引用的 owner 与 reference 不能为空".into());
        }
        Ok(())
    }
}

/// 脱敏策略。默认脱敏试验信息的敏感字段和审计 JSON 中的凭据键；
/// 追加的 secret 会在文本载荷与结构化字段中原样替换为 [`REDACTED`]。
#[derive(Debug, Clone, Default)]
pub struct Redaction {
    secrets: Vec<String>,
}

/// 前后 CDFX 的单条差异。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CdfxChange {
    /// 标定量符号；无法按 CDFX 结构解析时退回 `line <行号>`。
    pub symbol: String,
    /// 变化前取值或行文本；新增项为空。
    pub before: Option<String>,
    /// 变化后取值或行文本；删除项为空。
    pub after: Option<String>,
}

/// CDFX 前后差异集。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CdfxDiff {
    /// 按符号或行号排序的差异条目。
    pub changes: Vec<CdfxChange>,
}

/// 一组前后 CDFX 与自动计算的差异。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdfxPair {
    /// 变化前 CDFX 原始字节。
    pub before: Vec<u8>,
    /// 变化后 CDFX 原始字节。
    pub after: Vec<u8>,
    /// 由前后文件计算的差异。
    pub diff: CdfxDiff,
}

/// 归档条目的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// MF4 录制文件。
    Recording,
    /// A2L/DBC/ELF 等工程依赖。
    Dependency,
    /// 工程配置 `project.toml`。
    Project,
    /// 脚本源文件。
    Script,
    /// 写入审计日志。
    Audit,
    /// 试验报告。
    Report,
    /// 事件时间线 JSON。
    Events,
    /// 变化前 CDFX。
    CdfxBefore,
    /// 变化后 CDFX。
    CdfxAfter,
    /// CDFX 差异 JSON。
    CdfxDiff,
}

impl Role {
    /// 清单中的稳定名称。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Dependency => "dependency",
            Self::Project => "project",
            Self::Script => "script",
            Self::Audit => "audit",
            Self::Report => "report",
            Self::Events => "events",
            Self::CdfxBefore => "cdfx_before",
            Self::CdfxAfter => "cdfx_after",
            Self::CdfxDiff => "cdfx_diff",
        }
    }
}

/// 归档中的一个载荷文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveFile {
    /// 归档内 `/` 分隔的安全相对路径。
    pub path: String,
    /// 文件角色。
    pub role: Role,
    /// 文件原始字节（脱敏后为脱敏内容）。
    pub bytes: Vec<u8>,
    kind: Option<DependencyKind>,
}

impl ArchiveFile {
    /// 依赖文件的已知类型；非依赖或无明确类型时返回 `None`。
    pub fn dependency_kind(&self) -> Option<DependencyKind> {
        self.kind
    }
}

/// MF4 独立重开得到的摘要，用于核对归档清单与复现结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordingSummary {
    /// 归档内 MF4 相对路径。
    pub path: String,
    /// 数据通道名，按文件写序。
    pub channels: Vec<String>,
    /// 与 `channels` 一一对应的物理单位，未声明时为空串。
    pub units: Vec<String>,
    /// 数据行数。
    pub rows: u64,
    /// 首行时间（微秒），空文件为 `None`。
    pub first_time_us: Option<u64>,
    /// 末行时间（微秒），空文件为 `None`。
    pub last_time_us: Option<u64>,
}

/// 校验报告中的一条带路径问题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationIssue {
    /// 归档内相关路径。
    pub path: String,
    /// 具体原因。
    pub detail: String,
}

/// 独立重开与复现校验报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verification {
    /// 清单格式版本。
    pub schema_version: u32,
    /// 清单声明的归档类别。
    pub kind: ArchiveKind,
    /// 归档是否经过脱敏。
    pub redacted: bool,
    /// 从清单读取的试验信息。
    pub info: ExperimentInfo,
    /// 成功重开的 MF4 摘要。
    pub recordings: Vec<RecordingSummary>,
    /// 事件条数。
    pub events: u64,
    /// CDFX 差异条数。
    pub cdfx_changes: usize,
    /// 缺失的声明文件。
    pub missing: Vec<String>,
    /// 摘要、大小、差异或 MF4 重开不一致的篡改项。
    pub tampered: Vec<VerificationIssue>,
    /// 归档目录内未声明的额外文件。
    pub unexpected: Vec<String>,
    /// 结构错误或语义校验失败项。
    pub invalid: Vec<VerificationIssue>,
    /// 明确报告但当前软件不支持的轴引用。
    pub unsupported_axes: Vec<AxisReference>,
}

impl Verification {
    /// 文件完整性是否通过：无缺件、篡改、未声明文件或无效内容。
    /// 未支持的轴引用单列在 `unsupported_axes`，不阻止重开但需调用方处理。
    pub fn integrity_ok(&self) -> bool {
        self.missing.is_empty()
            && self.tampered.is_empty()
            && self.unexpected.is_empty()
            && self.invalid.is_empty()
    }

    /// 按清单声明类别是否完整：完整性通过且没有未支持的轴引用。
    /// 轻量回放报告可通过本项，但不会因此成为可复现实验。
    pub fn ok(&self) -> bool {
        self.integrity_ok() && self.unsupported_axes.is_empty()
    }

    /// 是否通过可复现实验门禁：清单必须明确声明为可复现实验，
    /// 并通过完整性、必选材料及轴引用校验。
    pub fn reproducible_ok(&self) -> bool {
        self.kind == ArchiveKind::ReproducibleExperiment && self.ok()
    }
}

/// 内存中的离线试验归档。
#[derive(Debug, Clone, PartialEq)]
pub struct ExperimentArchive {
    /// 试验身份与批次信息。
    pub info: ExperimentInfo,
    /// 时间轴事件。
    pub events: Vec<ExperimentEvent>,
    /// 声明的轴引用；其中 `supported == false` 的项会进入校验报告。
    pub axis_references: Vec<AxisReference>,
    /// 是否经过脱敏。
    pub redacted: bool,
    files: Vec<ArchiveFile>,
    cdfx: Option<CdfxPair>,
    kind: ArchiveKind,
}

impl ExperimentArchive {
    /// 新建回放轻量归档并校验试验信息。
    ///
    /// 需要可复现实验语义时使用 [`ExperimentArchive::from_reproducible`]。
    pub fn new(info: ExperimentInfo) -> BoxResult<Self> {
        info.validate()?;
        Ok(Self {
            info,
            events: Vec::new(),
            axis_references: Vec::new(),
            redacted: false,
            files: Vec::new(),
            cdfx: None,
            kind: ArchiveKind::ReplayReport,
        })
    }

    /// 当前归档类别。
    pub fn kind(&self) -> ArchiveKind {
        self.kind
    }

    /// 追加一条事件，要求时间不倒退。
    pub fn add_event(&mut self, event: ExperimentEvent) -> BoxResult<()> {
        event.validate()?;
        if self
            .events
            .last()
            .is_some_and(|last| event.time_us < last.time_us)
        {
            return Err("事件时间倒退".into());
        }
        self.events.push(event);
        Ok(())
    }

    /// 添加一份 MF4 录制，路径落在 `recordings/` 下。
    pub fn add_recording(
        &mut self,
        name: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> BoxResult<()> {
        let path = namespaced_path("recordings", &name.into())?;
        self.push_file(Role::Recording, path, bytes.into(), None)
    }

    /// 添加一份完整的便携工程（`project.toml` 与内嵌依赖）。
    pub fn add_project(&mut self, project: &PortableProject) -> BoxResult<()> {
        project.validate()?;
        let mut pending = Vec::with_capacity(project.files.len() + 1);
        pending.push((
            Role::Project,
            PROJECT_PATH.to_owned(),
            project.config.as_bytes().to_vec(),
            None,
        ));
        for file in &project.files {
            pending.push((
                Role::Dependency,
                file.path.clone(),
                file.bytes.clone(),
                Some(file.kind),
            ));
        }
        let mut staged_paths = Vec::with_capacity(pending.len());
        for (role, path, bytes, kind) in &pending {
            self.check_new_file(*role, path, bytes, *kind, &staged_paths)?;
            staged_paths.push(path.clone());
        }
        for (role, path, bytes, kind) in pending {
            self.files.push(ArchiveFile {
                path,
                role,
                bytes,
                kind,
            });
        }
        self.files.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(())
    }

    /// 添加一份工程依赖文件，路径落在 `dependencies/` 下。
    pub fn add_dependency(
        &mut self,
        name: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> BoxResult<()> {
        let path = namespaced_path("dependencies", &name.into())?;
        let kind = dependency_kind_from_path(&path);
        self.push_file(Role::Dependency, path, bytes.into(), kind)
    }

    /// 添加脚本源文件，路径落在 `scripts/` 下。
    pub fn add_script(
        &mut self,
        name: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> BoxResult<()> {
        let path = namespaced_path("scripts", &name.into())?;
        self.push_file(Role::Script, path, bytes.into(), None)
    }

    /// 添加写入审计文件，路径落在 `audit/` 下。
    pub fn add_audit(
        &mut self,
        name: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> BoxResult<()> {
        let path = namespaced_path("audit", &name.into())?;
        self.push_file(Role::Audit, path, bytes.into(), None)
    }

    /// 添加试验报告，路径落在 `report/` 下。
    pub fn add_report(
        &mut self,
        name: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> BoxResult<()> {
        let path = namespaced_path("report", &name.into())?;
        self.push_file(Role::Report, path, bytes.into(), None)
    }

    /// 声明一条轴引用。相同对象与引用合并，任一标记为不支持即保留不支持。
    pub fn add_axis_reference(
        &mut self,
        owner: impl Into<String>,
        reference: impl Into<String>,
        supported: bool,
    ) -> BoxResult<()> {
        let record = AxisReference::new(owner, reference, supported);
        record.validate()?;
        merge_axis_reference(&mut self.axis_references, record);
        Ok(())
    }

    /// 设置前后 CDFX，自动计算差异并登记检测到的未支持轴引用。
    pub fn set_cdfx(
        &mut self,
        before: impl Into<Vec<u8>>,
        after: impl Into<Vec<u8>>,
    ) -> BoxResult<()> {
        let pair = CdfxPair::new(before, after)?;
        let mut detected = scan_axis_references(&pair.before)?;
        detected.extend(scan_axis_references(&pair.after)?);
        for reference in detected {
            merge_axis_reference(&mut self.axis_references, reference);
        }
        self.cdfx = Some(pair);
        Ok(())
    }

    /// 只读查看非事件、非 CDFX 载荷。
    pub fn files(&self) -> &[ArchiveFile] {
        &self.files
    }

    /// 按归档内路径查找载荷。
    pub fn file(&self, path: &str) -> Option<&ArchiveFile> {
        self.files.iter().find(|file| file.path == path)
    }

    /// 前后 CDFX 与差异。
    pub fn cdfx(&self) -> Option<&CdfxPair> {
        self.cdfx.as_ref()
    }

    /// 当前声明的未支持轴引用。
    pub fn unsupported_axes(&self) -> impl Iterator<Item = &AxisReference> {
        self.axis_references
            .iter()
            .filter(|reference| !reference.supported)
    }

    fn push_file(
        &mut self,
        role: Role,
        path: String,
        bytes: Vec<u8>,
        kind: Option<DependencyKind>,
    ) -> BoxResult<()> {
        self.check_new_file(role, &path, &bytes, kind, &[])?;
        self.files.push(ArchiveFile {
            path,
            role,
            bytes,
            kind,
        });
        self.files.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
