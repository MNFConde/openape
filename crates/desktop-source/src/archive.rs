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

use crate::portable::{DependencyKind, PortableFile, PortableProject, dependency_config};
use openape_format_mf4::Reader;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

mod complete;
mod draft;
pub use complete::{ArchiveKind, ExperimentArtifact, ReproducibleExperimentInput};
pub use draft::{
    ExperimentArchivePreview, ExperimentArchivePreviewEntry, ExperimentMaterialSelection,
    MATERIAL_SELECTION_EXAMPLE, PreparedExperimentArchive, prepare_experiment_archive,
    preview_experiment_archive,
};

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
const REDACTION_KEYS: &[&str] = &[
    "vin",
    "serial",
    "device_serial",
    "token",
    "secret",
    "password",
    "passwd",
    "credential",
    "authorization",
    "cookie",
    "x-openape-lease",
    "x-openape-interaction",
];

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

    fn redacted(&self, policy: &Redaction) -> Self {
        Self {
            vehicle: redact_text(&self.vehicle, policy),
            condition: redact_text(&self.condition, policy),
            batch: redact_text(&self.batch, policy),
            experiment_id: redact_text(&self.experiment_id, policy),
            started_at_unix_ms: self.started_at_unix_ms,
            finished_at_unix_ms: self.finished_at_unix_ms,
            software_version: redact_text(&self.software_version, policy),
            versions: self
                .versions
                .iter()
                .map(|(name, version)| (name.clone(), redact_text(version, policy)))
                .collect(),
            vin: self.vin.as_ref().map(|_| REDACTED.to_owned()),
            device_serial: self.device_serial.as_ref().map(|_| REDACTED.to_owned()),
            operator: self.operator.as_ref().map(|_| REDACTED.to_owned()),
        }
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

    fn redacted(&self, policy: &Redaction) -> Self {
        Self {
            time_us: self.time_us,
            kind: redact_text(&self.kind, policy),
            source: redact_text(&self.source, policy),
            target: redact_text(&self.target, policy),
            detail: redact_text(&self.detail, policy),
            before: self.before.as_ref().map(|text| redact_text(text, policy)),
            after: self.after.as_ref().map(|text| redact_text(text, policy)),
        }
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

impl Redaction {
    /// 默认脱敏策略。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一个需要替换的秘密文本。
    pub fn secret(mut self, secret: impl Into<String>) -> Self {
        self.secrets.push(secret.into());
        self
    }

    fn ordered_secrets(&self) -> Vec<String> {
        let mut secrets: Vec<String> = self
            .secrets
            .iter()
            .filter(|secret| !secret.is_empty() && secret.as_str() != REDACTED)
            .cloned()
            .collect();
        secrets.sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
        secrets.dedup();
        secrets
    }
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

impl CdfxDiff {
    /// 从前后 CDFX 字节计算差异。优先按 `SW-INSTANCE` 的取值提取；
    /// 取值未变化或无法提取时退回逐行比较，避免单位、轴容器等变化被吞掉。
    /// 结果不依赖原始绝对路径，可独立复算。
    pub fn compute(before: &[u8], after: &[u8]) -> Self {
        let before_text = decode_text(before);
        let after_text = decode_text(after);
        let before_entries = xml_instances(&before_text);
        let after_entries = xml_instances(&after_text);
        if !before_entries.is_empty() || !after_entries.is_empty() {
            let symbols: BTreeSet<&String> =
                before_entries.keys().chain(after_entries.keys()).collect();
            let mut changes = Vec::new();
            for symbol in symbols {
                let before_values = before_entries.get(symbol);
                let after_values = after_entries.get(symbol);
                if before_values == after_values {
                    continue;
                }
                changes.push(CdfxChange {
                    symbol: symbol.clone(),
                    before: before_values.map(|values| values.join(", ")),
                    after: after_values.map(|values| values.join(", ")),
                });
            }
            if !changes.is_empty() {
                return Self { changes };
            }
        }
        Self {
            changes: line_diff(&before_text, &after_text),
        }
    }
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

impl CdfxPair {
    /// 校验非空并计算差异。
    pub fn new(before: impl Into<Vec<u8>>, after: impl Into<Vec<u8>>) -> BoxResult<Self> {
        let before = before.into();
        let after = after.into();
        if before.is_empty() || after.is_empty() {
            return Err("前后 CDFX 不能为空".into());
        }
        check_entry_size("CDFX 前文件", &before)?;
        check_entry_size("CDFX 后文件", &after)?;
        let diff = CdfxDiff::compute(&before, &after);
        Ok(Self {
            before,
            after,
            diff,
        })
    }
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

    /// 返回脱敏副本，不修改原归档。MF4、CDFX 与工程依赖保持原样，
    /// 试验敏感字段、事件、脚本、审计与报告按策略脱敏。
    ///
    /// 报告格式无法保证完整脱敏时返回错误，不生成带泄漏风险的副本。
    pub fn redacted(&self, policy: &Redaction) -> BoxResult<Self> {
        let mut files = Vec::with_capacity(self.files.len());
        for file in &self.files {
            let bytes = match file.role {
                Role::Audit => redact_audit(&file.bytes, policy),
                Role::Script => redact_document(&file.bytes, policy),
                Role::Report => redact_report(&file.path, &file.bytes, policy)?,
                _ => file.bytes.clone(),
            };
            files.push(ArchiveFile {
                path: file.path.clone(),
                role: file.role,
                bytes,
                kind: file.kind,
            });
        }
        Ok(Self {
            info: self.info.redacted(policy),
            events: self
                .events
                .iter()
                .map(|event| event.redacted(policy))
                .collect(),
            axis_references: self.axis_references.clone(),
            redacted: true,
            files,
            cdfx: self.cdfx.clone(),
            kind: self.kind,
        })
    }

    /// 原子导出到不存在或为空的目录。
    pub fn export(&self, destination: &Path) -> BoxResult<()> {
        self.validate()?;
        let parent = parent_dir(destination)?;
        let existed = prepare_empty_target(destination)?;
        let (staging, ()) = create_unique(parent, ".openape-archive", |path| fs::create_dir(path))?;
        let result = (|| {
            let payloads = self.build_payloads()?;
            let mut entries = Vec::with_capacity(payloads.len());
            let mut checksums = BTreeMap::new();
            let mut recordings = Vec::new();
            for payload in &payloads {
                let target = join_relative(&staging, &payload.path);
                if let Some(dir) = target.parent() {
                    fs::create_dir_all(dir)
                        .map_err(|error| format!("创建归档目录 {} 失败：{error}", dir.display()))?;
                }
                write_new(&target, &payload.bytes)?;
                if payload.role == Role::Recording {
                    recordings.push(summarize_mf4(&target, &payload.path, self.kind)?);
                }
                let sha256 = sha256_hex(&payload.bytes);
                checksums.insert(payload.path.clone(), sha256.clone());
                entries.push(ManifestEntry {
                    path: payload.path.clone(),
                    role: payload.role,
                    size: payload.bytes.len() as u64,
                    sha256,
                    kind: payload.kind.map(|kind| kind.as_str().to_owned()),
                });
            }
            entries.sort_by(|left, right| left.path.cmp(&right.path));
            recordings.sort_by(|left, right| left.path.cmp(&right.path));
            let manifest = Manifest {
                schema_version: SCHEMA_VERSION,
                kind: self.kind,
                redacted: self.redacted,
                info: self.info.clone(),
                event_count: self.events.len() as u64,
                axis_references: self.merged_axis_references()?,
                recordings,
                entries,
            };
            let manifest_bytes = serde_json::to_vec_pretty(&manifest)
                .map_err(|error| format!("清单序列化失败：{error}"))?;
            check_manifest_size(&manifest_bytes)?;
            write_new(&staging.join(MANIFEST_FILE), &manifest_bytes)?;
            checksums.insert(MANIFEST_FILE.to_owned(), sha256_hex(&manifest_bytes));
            let checksum_text = format_checksums(&checksums);
            check_checksum_size(&checksum_text)?;
            let total = payloads
                .iter()
                .try_fold(0u64, |sum, payload| {
                    sum.checked_add(payload.bytes.len() as u64)
                })
                .and_then(|sum| sum.checked_add(manifest_bytes.len() as u64))
                .and_then(|sum| sum.checked_add(checksum_text.len() as u64))
                .ok_or("归档大小溢出")?;
            if total > MAX_ARCHIVE_BYTES {
                return Err(format!(
                    "归档总大小 {total} 字节超过上限 {MAX_ARCHIVE_BYTES}"
                ));
            }
            write_new(&staging.join(CHECKSUM_FILE), &checksum_text)?;
            publish_directory(&staging, destination, existed)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    }

    /// 脱敏并原子导出；报告格式无法保证完整脱敏时返回错误，不创建目标目录。
    pub fn export_redacted(&self, destination: &Path, policy: &Redaction) -> BoxResult<()> {
        self.redacted(policy)?.export(destination)
    }

    /// 从归档目录独立重开。缺件、篡改、未声明文件或无效内容会返回错误；
    /// 未支持轴引用不阻止重开，可从重开后的 `axis_references` 查看。
    pub fn open(dir: &Path) -> BoxResult<Self> {
        let (archive, verification) = read_archive(dir)?;
        if verification.integrity_ok() {
            return Ok(archive);
        }
        let mut details = Vec::new();
        for path in &verification.missing {
            details.push(format!("缺件 {path}"));
        }
        for issue in &verification.tampered {
            details.push(format!("篡改 {}：{}", issue.path, issue.detail));
        }
        for path in &verification.unexpected {
            details.push(format!("未声明文件 {path}"));
        }
        for issue in &verification.invalid {
            details.push(format!("无效 {}：{}", issue.path, issue.detail));
        }
        Err(format!("试验归档校验失败：{}", details.join("；")))
    }

    /// 校验归档目录并返回完整报告。清单本身缺失、损坏或版本不支持时返回错误。
    pub fn verify(dir: &Path) -> BoxResult<Verification> {
        read_archive(dir).map(|(_, verification)| verification)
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

    fn check_new_file(
        &self,
        role: Role,
        path: &str,
        bytes: &[u8],
        kind: Option<DependencyKind>,
        pending: &[String],
    ) -> BoxResult<()> {
        validate_relative_path(path)?;
        validate_role_path(role, path)?;
        validate_role_kind(role, kind)?;
        check_entry_size(path, bytes)?;
        for internal in [
            MANIFEST_FILE,
            CHECKSUM_FILE,
            EVENTS_PATH,
            CDFX_BEFORE_PATH,
            CDFX_AFTER_PATH,
            CDFX_DIFF_PATH,
        ] {
            if path_conflicts(path, internal) {
                return Err(format!("路径 {path} 与归档保留路径冲突"));
            }
        }
        if path.starts_with("events/") || path.starts_with("cdfx/") {
            return Err(format!("路径 {path} 使用保留目录"));
        }
        if self
            .files
            .iter()
            .any(|file| path_conflicts(path, &file.path))
            || pending
                .iter()
                .any(|existing| path_conflicts(path, existing))
        {
            return Err(format!("归档路径冲突或重复：{path}"));
        }
        Ok(())
    }

    fn validate(&self) -> BoxResult<()> {
        self.info.validate()?;
        for event in &self.events {
            event.validate()?;
        }
        if self
            .events
            .windows(2)
            .any(|pair| pair[0].time_us > pair[1].time_us)
        {
            return Err("事件时间倒退".into());
        }
        for reference in &self.axis_references {
            reference.validate()?;
        }
        let mut paths = vec![EVENTS_PATH.to_owned()];
        if let Some(cdfx) = &self.cdfx {
            if cdfx.before.is_empty() || cdfx.after.is_empty() {
                return Err("前后 CDFX 不能为空".into());
            }
            check_entry_size("CDFX 前文件", &cdfx.before)?;
            check_entry_size("CDFX 后文件", &cdfx.after)?;
            if CdfxDiff::compute(&cdfx.before, &cdfx.after) != cdfx.diff {
                return Err("CDFX 差异与前后文件不一致".into());
            }
            paths.extend([
                CDFX_BEFORE_PATH.to_owned(),
                CDFX_AFTER_PATH.to_owned(),
                CDFX_DIFF_PATH.to_owned(),
            ]);
        }
        let mut total = 0u64;
        for file in &self.files {
            if !matches!(
                file.role,
                Role::Recording
                    | Role::Dependency
                    | Role::Project
                    | Role::Script
                    | Role::Audit
                    | Role::Report
            ) {
                return Err(format!("载荷文件 {} 的角色非法", file.path));
            }
            validate_relative_path(&file.path)?;
            validate_role_path(file.role, &file.path)?;
            validate_role_kind(file.role, file.kind)?;
            check_entry_size(&file.path, &file.bytes)?;
            total = total
                .checked_add(file.bytes.len() as u64)
                .ok_or("归档大小溢出")?;
            paths.push(file.path.clone());
        }
        if total > MAX_ARCHIVE_BYTES {
            return Err(format!(
                "归档载荷总大小 {total} 字节超过上限 {MAX_ARCHIVE_BYTES}"
            ));
        }
        validate_path_set(&paths)?;
        self.validate_project()?;
        complete::ensure_complete(self)?;
        Ok(())
    }

    fn validate_project(&self) -> BoxResult<()> {
        let projects: Vec<&ArchiveFile> = self
            .files
            .iter()
            .filter(|file| file.role == Role::Project)
            .collect();
        if projects.is_empty() {
            return Ok(());
        }
        if projects.len() > 1 {
            return Err("工程配置条目多于 1 个".into());
        }
        let config = std::str::from_utf8(&projects[0].bytes)
            .map_err(|_| "工程配置不是有效 UTF-8 文本".to_owned())?;
        let dependencies = self
            .files
            .iter()
            .filter(|file| file.role == Role::Dependency)
            .map(|file| (file.path.as_str(), file.kind, file.bytes.as_slice()));
        validate_project(config, dependencies)
    }

    fn merged_axis_references(&self) -> BoxResult<Vec<AxisReference>> {
        let mut merged = Vec::new();
        for reference in &self.axis_references {
            merge_axis_reference(&mut merged, reference.clone());
        }
        if let Some(cdfx) = &self.cdfx {
            for reference in scan_axis_references(&cdfx.before)?
                .into_iter()
                .chain(scan_axis_references(&cdfx.after)?)
            {
                merge_axis_reference(&mut merged, reference);
            }
        }
        merged.sort_by(|left, right| {
            left.owner
                .cmp(&right.owner)
                .then_with(|| left.reference.cmp(&right.reference))
        });
        Ok(merged)
    }

    fn build_payloads(&self) -> BoxResult<Vec<Payload<'_>>> {
        let mut payloads = Vec::with_capacity(self.files.len() + 4);
        for file in &self.files {
            payloads.push(Payload {
                path: file.path.clone(),
                role: file.role,
                bytes: Cow::Borrowed(&file.bytes),
                kind: file.kind,
            });
        }
        let events = serde_json::to_vec_pretty(&self.events)
            .map_err(|error| format!("事件序列化失败：{error}"))?;
        payloads.push(Payload {
            path: EVENTS_PATH.to_owned(),
            role: Role::Events,
            bytes: Cow::Owned(events),
            kind: None,
        });
        if let Some(cdfx) = &self.cdfx {
            let diff = serde_json::to_vec_pretty(&cdfx.diff)
                .map_err(|error| format!("CDFX 差异序列化失败：{error}"))?;
            payloads.push(Payload {
                path: CDFX_BEFORE_PATH.to_owned(),
                role: Role::CdfxBefore,
                bytes: Cow::Borrowed(&cdfx.before),
                kind: None,
            });
            payloads.push(Payload {
                path: CDFX_AFTER_PATH.to_owned(),
                role: Role::CdfxAfter,
                bytes: Cow::Borrowed(&cdfx.after),
                kind: None,
            });
            payloads.push(Payload {
                path: CDFX_DIFF_PATH.to_owned(),
                role: Role::CdfxDiff,
                bytes: Cow::Owned(diff),
                kind: None,
            });
        }
        payloads.sort_by(|left, right| left.path.cmp(&right.path));
        if payloads.len() > MAX_ENTRIES {
            return Err(format!(
                "归档条目过多：{}，上限 {MAX_ENTRIES}",
                payloads.len()
            ));
        }
        Ok(payloads)
    }
}

struct Payload<'a> {
    path: String,
    role: Role,
    bytes: Cow<'a, [u8]>,
    kind: Option<DependencyKind>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    #[serde(default)]
    kind: ArchiveKind,
    redacted: bool,
    info: ExperimentInfo,
    event_count: u64,
    axis_references: Vec<AxisReference>,
    recordings: Vec<RecordingSummary>,
    entries: Vec<ManifestEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestEntry {
    path: String,
    role: Role,
    size: u64,
    sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
}

fn read_archive(dir: &Path) -> Result<(ExperimentArchive, Verification), String> {
    let root_metadata = fs::symlink_metadata(dir)
        .map_err(|error| format!("无法打开试验归档 {}：{error}", dir.display()))?;
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return Err(format!("试验归档 {} 必须是真实目录", dir.display()));
    }
    let (actual_files, mut invalid) = walk_files(dir)?;
    let manifest_bytes = read_manifest_bytes(dir)?;
    let manifest = parse_manifest(&manifest_bytes)?;

    if let Err(error) = manifest.info.validate() {
        push_invalid(
            &mut invalid,
            MANIFEST_FILE,
            format!("试验信息无效：{error}"),
        );
    }
    let mut missing = BTreeSet::new();
    let mut unexpected = BTreeSet::new();
    let mut tampered: Vec<VerificationIssue> = Vec::new();
    let mut expected_paths = BTreeSet::new();
    expected_paths.insert(MANIFEST_FILE.to_owned());
    expected_paths.insert(CHECKSUM_FILE.to_owned());

    let entries_within_limit = manifest.entries.len() <= MAX_ENTRIES;
    let mut declared_total = 0u64;
    let mut declared_total_ok = true;
    let mut manifest_valid_paths = BTreeSet::new();
    let mut valid_entries: Vec<&ManifestEntry> = Vec::new();
    for entry in &manifest.entries {
        if let Err(error) = validate_relative_path(&entry.path) {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目路径 {} 无效：{error}", entry.path),
            );
            continue;
        }
        if path_conflicts(&entry.path, MANIFEST_FILE) || path_conflicts(&entry.path, CHECKSUM_FILE)
        {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目占用保留路径 {}", entry.path),
            );
            continue;
        }
        if let Err(error) = validate_role_path(entry.role, &entry.path) {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!(
                    "条目 {} 与角色 {} 不符：{error}",
                    entry.path,
                    entry.role.as_str()
                ),
            );
            continue;
        }
        if !manifest_valid_paths.insert(entry.path.clone()) {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("重复条目路径：{}", entry.path),
            );
            continue;
        }
        valid_entries.push(entry);
        expected_paths.insert(entry.path.clone());
        if entry.size == 0 || entry.size > MAX_ENTRY_BYTES {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目 {} 大小非法：{}", entry.path, entry.size),
            );
        }
        if !is_sha256(&entry.sha256) {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目 {} 的 sha256 非法", entry.path),
            );
        }
        if entry.role != Role::Dependency && entry.kind.is_some() {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目 {} 不是工程依赖，不能声明依赖类型", entry.path),
            );
        }
        if let Some(kind) = &entry.kind
            && DependencyKind::parse(kind).is_none()
        {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("条目 {} 的依赖类型无效：{kind}", entry.path),
            );
        }
        match declared_total.checked_add(entry.size) {
            Some(total) if total <= MAX_ARCHIVE_BYTES => declared_total = total,
            Some(total) => {
                if declared_total_ok {
                    push_invalid(
                        &mut invalid,
                        MANIFEST_FILE,
                        format!("归档声明总大小 {total} 字节超过上限 {MAX_ARCHIVE_BYTES}"),
                    );
                }
                declared_total = total;
                declared_total_ok = false;
            }
            None => {
                if declared_total_ok {
                    push_invalid(&mut invalid, MANIFEST_FILE, "归档声明总大小溢出");
                }
                declared_total_ok = false;
            }
        }
    }
    if !entries_within_limit {
        push_invalid(
            &mut invalid,
            MANIFEST_FILE,
            format!(
                "归档条目过多：{}，上限 {MAX_ENTRIES}",
                manifest.entries.len()
            ),
        );
    }
    if !manifest_valid_paths.is_empty() {
        let mut paths: Vec<String> = manifest_valid_paths.iter().cloned().collect();
        paths.sort();
        if let Err(error) = validate_path_set(&paths) {
            push_invalid(&mut invalid, MANIFEST_FILE, error);
        }
    }

    for path in &expected_paths {
        if !actual_files.contains(path) {
            missing.insert(path.clone());
        }
    }
    for path in &actual_files {
        if !expected_paths.contains(path) {
            unexpected.insert(path.clone());
        }
    }

    let checksum_map = if actual_files.contains(CHECKSUM_FILE) {
        match read_limited(&dir.join(CHECKSUM_FILE), MAX_CHECKSUM_BYTES, "校验清单") {
            Ok(bytes) => match parse_checksums(&bytes) {
                Ok(map) => {
                    let checksum_expected: BTreeSet<String> = expected_paths
                        .iter()
                        .filter(|path| path.as_str() != CHECKSUM_FILE)
                        .cloned()
                        .collect();
                    for path in &checksum_expected {
                        if !map.contains_key(path) {
                            push_invalid(
                                &mut invalid,
                                CHECKSUM_FILE,
                                format!("缺少对 {path} 的校验值"),
                            );
                        }
                    }
                    for path in map.keys() {
                        if !checksum_expected.contains(path) {
                            push_invalid(
                                &mut invalid,
                                CHECKSUM_FILE,
                                format!("列出未声明路径 {path}"),
                            );
                        }
                    }
                    Some(map)
                }
                Err(error) => {
                    push_invalid(&mut invalid, CHECKSUM_FILE, error);
                    None
                }
            },
            Err(error) => {
                push_invalid(&mut invalid, CHECKSUM_FILE, error);
                None
            }
        }
    } else {
        None
    };

    if let Some(map) = &checksum_map
        && let Some(listed) = map.get(MANIFEST_FILE)
    {
        let actual = sha256_hex(&manifest_bytes);
        if listed != &actual {
            push_tampered(
                &mut tampered,
                MANIFEST_FILE,
                format!("SHA-256 不符：校验清单 {listed}，实测 {actual}"),
            );
        }
    }

    let mut verified_bytes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for entry in &valid_entries {
        if !entries_within_limit || !declared_total_ok {
            continue;
        }
        if !actual_files.contains(&entry.path) {
            continue;
        }
        let file_path = join_relative(dir, &entry.path);
        let bytes = match read_limited(
            &file_path,
            MAX_ENTRY_BYTES,
            &format!("归档文件 {}", entry.path),
        ) {
            Ok(bytes) => bytes,
            Err(error) => {
                push_invalid(&mut invalid, &entry.path, error);
                continue;
            }
        };
        let actual_sha = sha256_hex(&bytes);
        let actual_size = bytes.len() as u64;
        let manifest_match = actual_size == entry.size && actual_sha == entry.sha256;
        let checksum_listed = checksum_map.as_ref().and_then(|map| map.get(&entry.path));
        let checksum_match = checksum_listed.is_none_or(|listed| listed == &actual_sha);
        if actual_size != entry.size {
            push_tampered(
                &mut tampered,
                &entry.path,
                format!("大小不符：清单 {}，实测 {actual_size}", entry.size),
            );
        } else if actual_sha != entry.sha256 {
            push_tampered(
                &mut tampered,
                &entry.path,
                format!("SHA-256 不符：清单 {}，实测 {actual_sha}", entry.sha256),
            );
        }
        if let Some(listed) = checksum_listed
            && listed != &actual_sha
        {
            if actual_sha == entry.sha256 {
                push_tampered(
                    &mut tampered,
                    CHECKSUM_FILE,
                    format!(
                        "{} 的校验值与实际不符：清单 {listed}，实测 {actual_sha}",
                        entry.path
                    ),
                );
            } else if !tampered.iter().any(|issue| issue.path == entry.path) {
                push_tampered(
                    &mut tampered,
                    &entry.path,
                    format!("SHA-256 不符：清单 {listed}，实测 {actual_sha}"),
                );
            }
        }
        if manifest_match && checksum_match {
            verified_bytes.insert(entry.path.clone(), bytes);
        }
    }

    let mut events = Vec::new();
    let events_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::Events)
        .collect();
    if events_entries.len() != 1 {
        push_invalid(
            &mut invalid,
            MANIFEST_FILE,
            format!("事件条目数量应为 1，实测 {}", events_entries.len()),
        );
    } else if let Some(bytes) = verified_bytes.get(&events_entries[0].path) {
        match serde_json::from_slice::<Vec<ExperimentEvent>>(bytes) {
            Ok(parsed) => {
                if parsed.len() as u64 != manifest.event_count {
                    push_invalid(
                        &mut invalid,
                        MANIFEST_FILE,
                        format!(
                            "event_count {} 与事件文件 {} 不符",
                            manifest.event_count,
                            parsed.len()
                        ),
                    );
                }
                for event in &parsed {
                    if let Err(error) = event.validate() {
                        push_invalid(&mut invalid, &events_entries[0].path, error);
                    }
                }
                if parsed
                    .windows(2)
                    .any(|pair| pair[0].time_us > pair[1].time_us)
                {
                    push_invalid(&mut invalid, &events_entries[0].path, "事件时间倒退");
                }
                events = parsed;
            }
            Err(error) => push_invalid(
                &mut invalid,
                &events_entries[0].path,
                format!("事件 JSON 无效：{error}"),
            ),
        }
    }

    let before_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::CdfxBefore)
        .collect();
    let after_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::CdfxAfter)
        .collect();
    let diff_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::CdfxDiff)
        .collect();
    let mut cdfx = None;
    let mut cdfx_changes = 0usize;
    let mut scanned_axis_refs = Vec::new();
    if !before_entries.is_empty() || !after_entries.is_empty() || !diff_entries.is_empty() {
        if before_entries.len() != 1 || after_entries.len() != 1 || diff_entries.len() != 1 {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!(
                    "CDFX 条目不完整或重复：before {}，after {}，diff {}",
                    before_entries.len(),
                    after_entries.len(),
                    diff_entries.len()
                ),
            );
        }
        let before = before_entries
            .first()
            .and_then(|entry| verified_bytes.get(&entry.path));
        let after = after_entries
            .first()
            .and_then(|entry| verified_bytes.get(&entry.path));
        let diff_bytes = diff_entries
            .first()
            .and_then(|entry| verified_bytes.get(&entry.path));
        if let (Some(before), Some(after)) = (before, after) {
            for (path, bytes) in [(CDFX_BEFORE_PATH, before), (CDFX_AFTER_PATH, after)] {
                match scan_axis_references(bytes) {
                    Ok(found) => scanned_axis_refs.extend(found),
                    Err(error) => push_invalid(&mut invalid, path, error),
                }
            }
        }
        if let (Some(before), Some(after), Some(diff_bytes)) = (before, after, diff_bytes) {
            match serde_json::from_slice::<CdfxDiff>(diff_bytes) {
                Ok(stored) => {
                    let computed = CdfxDiff::compute(before, after);
                    cdfx_changes = computed.changes.len();
                    if stored != computed {
                        push_tampered(
                            &mut tampered,
                            &diff_entries[0].path,
                            "差异与前后 CDFX 重新计算不一致",
                        );
                    } else {
                        cdfx = Some(CdfxPair {
                            before: before.clone(),
                            after: after.clone(),
                            diff: computed,
                        });
                    }
                }
                Err(error) => push_invalid(
                    &mut invalid,
                    &diff_entries[0].path,
                    format!("CDFX 差异 JSON 无效：{error}"),
                ),
            }
        }
    }

    let mut recordings = Vec::new();
    let mut recording_manifest: BTreeMap<&str, &RecordingSummary> = BTreeMap::new();
    for summary in &manifest.recordings {
        if let Err(error) = validate_relative_path(&summary.path)
            .and_then(|()| validate_role_path(Role::Recording, &summary.path))
        {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("录制摘要路径 {} 无效：{error}", summary.path),
            );
            continue;
        }
        if recording_manifest
            .insert(summary.path.as_str(), summary)
            .is_some()
        {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("重复录制摘要：{}", summary.path),
            );
        }
    }
    let recording_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::Recording)
        .collect();
    for entry in &recording_entries {
        if !verified_bytes.contains_key(&entry.path) {
            continue;
        }
        let file_path = join_relative(dir, &entry.path);
        match summarize_mf4(&file_path, &entry.path, manifest.kind) {
            Ok(summary) => match recording_manifest.get(entry.path.as_str()) {
                Some(expected) if **expected == summary => recordings.push(summary),
                Some(expected) => push_tampered(
                    &mut tampered,
                    &entry.path,
                    recording_mismatch(expected, &summary),
                ),
                None => push_invalid(
                    &mut invalid,
                    MANIFEST_FILE,
                    format!("缺少录制摘要：{}", entry.path),
                ),
            },
            Err(error) => {
                push_tampered(&mut tampered, &entry.path, format!("MF4 无法重开：{error}"))
            }
        }
    }
    for path in recording_manifest.keys() {
        if !recording_entries.iter().any(|entry| entry.path == *path) {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("录制摘要 {path} 无对应文件条目"),
            );
        }
    }

    let project_entries: Vec<&ManifestEntry> = valid_entries
        .iter()
        .copied()
        .filter(|entry| entry.role == Role::Project)
        .collect();
    if project_entries.len() > 1 {
        push_invalid(&mut invalid, MANIFEST_FILE, "工程配置条目多于 1 个");
    }
    if let Some(entry) = project_entries.first() {
        if entry.path != PROJECT_PATH {
            push_invalid(
                &mut invalid,
                MANIFEST_FILE,
                format!("工程配置路径应为 {PROJECT_PATH}，实测 {}", entry.path),
            );
        }
        if let Some(config_bytes) = verified_bytes.get(&entry.path) {
            match std::str::from_utf8(config_bytes) {
                Ok(config) => {
                    let dependency_entries: Vec<&ManifestEntry> = valid_entries
                        .iter()
                        .copied()
                        .filter(|entry| entry.role == Role::Dependency)
                        .collect();
                    let dependency_issue = dependency_entries.iter().any(|dependency| {
                        missing.contains(&dependency.path)
                            || tampered.iter().any(|issue| issue.path == dependency.path)
                    });
                    if !dependency_issue {
                        let mut dependencies = Vec::new();
                        let mut deps_valid = true;
                        for dependency in &dependency_entries {
                            let Some(bytes) = verified_bytes.get(&dependency.path) else {
                                deps_valid = false;
                                break;
                            };
                            let kind = dependency.kind.as_deref().and_then(DependencyKind::parse);
                            let Some(kind) = kind else {
                                push_invalid(
                                    &mut invalid,
                                    &dependency.path,
                                    "工程依赖缺少有效类型",
                                );
                                deps_valid = false;
                                continue;
                            };
                            dependencies.push((
                                dependency.path.as_str(),
                                Some(kind),
                                bytes.as_slice(),
                            ));
                        }
                        if deps_valid
                            && let Err(error) = validate_project(config, dependencies.into_iter())
                        {
                            push_invalid(&mut invalid, &entry.path, error);
                        }
                    }
                }
                Err(_) => push_invalid(&mut invalid, &entry.path, "工程配置不是有效 UTF-8"),
            }
        }
    }

    let mut axes: BTreeMap<(String, String), bool> = BTreeMap::new();
    for reference in manifest
        .axis_references
        .iter()
        .chain(scanned_axis_refs.iter())
    {
        if let Err(error) = reference.validate() {
            push_invalid(&mut invalid, MANIFEST_FILE, error);
            continue;
        }
        axes.entry((reference.owner.clone(), reference.reference.clone()))
            .and_modify(|supported| *supported = *supported && reference.supported)
            .or_insert(reference.supported);
    }
    let axis_references: Vec<AxisReference> = axes
        .iter()
        .map(|((owner, reference), supported)| AxisReference {
            owner: owner.clone(),
            reference: reference.clone(),
            supported: *supported,
        })
        .collect();
    let unsupported_axes = axis_references
        .iter()
        .filter(|reference| !reference.supported)
        .cloned()
        .collect();

    let mut files = Vec::new();
    for entry in valid_entries.iter().copied() {
        if matches!(
            entry.role,
            Role::Recording
                | Role::Dependency
                | Role::Project
                | Role::Script
                | Role::Audit
                | Role::Report
        ) && let Some(bytes) = verified_bytes.get(&entry.path)
        {
            files.push(ArchiveFile {
                path: entry.path.clone(),
                role: entry.role,
                bytes: bytes.clone(),
                kind: entry.kind.as_deref().and_then(DependencyKind::parse),
            });
        }
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    let archive = ExperimentArchive {
        info: manifest.info,
        events,
        axis_references,
        redacted: manifest.redacted,
        files,
        cdfx,
        kind: manifest.kind,
    };
    for issue in complete::completeness_issues(&archive) {
        push_invalid(&mut invalid, &issue.path, issue.detail);
    }

    tampered.sort_by(|left, right| left.path.cmp(&right.path));
    invalid.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.detail.cmp(&right.detail))
    });
    invalid.dedup();

    let verification = Verification {
        schema_version: manifest.schema_version,
        kind: archive.kind,
        redacted: archive.redacted,
        info: archive.info.clone(),
        recordings,
        events: archive.events.len() as u64,
        cdfx_changes,
        missing: missing.into_iter().collect(),
        tampered,
        unexpected: unexpected.into_iter().collect(),
        invalid,
        unsupported_axes,
    };
    Ok((archive, verification))
}

fn validate_project<'a>(
    config: &str,
    dependencies: impl Iterator<Item = (&'a str, Option<DependencyKind>, &'a [u8])>,
) -> BoxResult<()> {
    let mut files = Vec::new();
    for (path, kind, bytes) in dependencies {
        let kind = kind.ok_or_else(|| format!("工程依赖 {path} 缺少有效类型"))?;
        files.push(PortableFile::new(path.to_owned(), kind, bytes.to_vec()));
    }
    let project = PortableProject::new(config.to_owned(), files)
        .map_err(|error| format!("工程配置无效：{error}"))?;
    dependency_config(&project, None).map_err(|error| format!("工程依赖引用无效：{error}"))?;
    Ok(())
}

fn summarize_mf4(
    path: &Path,
    logical_path: &str,
    kind: ArchiveKind,
) -> BoxResult<RecordingSummary> {
    let reader =
        Reader::open(path).map_err(|error| format!("无法重开 MF4 {}：{error}", path.display()))?;
    let mut channels = Vec::new();
    let mut units = Vec::new();
    for name in reader.channel_names() {
        channels.push(name.clone());
        let unit = reader
            .unit(name)
            .map_err(|error| format!("读取 MF4 通道单位失败 {}：{error}", path.display()))?;
        units.push(unit);
    }
    let rows = reader
        .rows()
        .map_err(|error| format!("读取 MF4 数据失败 {}：{error}", path.display()))?;
    if rows
        .windows(2)
        .any(|pair| pair[1].timestamp_us < pair[0].timestamp_us)
    {
        return Err(format!("MF4 时间倒退：{}", path.display()));
    }
    if rows.iter().any(|row| {
        row.values.iter().any(|value| {
            // 只有离线报告按缺测统计 NaN。完整试验必须仍可逐点复现。
            value.is_infinite() || (value.is_nan() && kind != ArchiveKind::ReplayReport)
        })
    }) {
        return Err(format!("MF4 含非有限值：{}", path.display()));
    }
    Ok(RecordingSummary {
        path: logical_path.to_owned(),
        channels,
        units,
        rows: rows.len() as u64,
        first_time_us: rows.first().map(|row| row.timestamp_us),
        last_time_us: rows.last().map(|row| row.timestamp_us),
    })
}

fn recording_mismatch(expected: &RecordingSummary, actual: &RecordingSummary) -> String {
    if expected.rows != actual.rows {
        return format!(
            "MF4 重开结果与清单不符：行数清单 {}，实测 {}",
            expected.rows, actual.rows
        );
    }
    if expected.channels != actual.channels {
        return format!(
            "MF4 重开结果与清单不符：通道清单 {:?}，实测 {:?}",
            expected.channels, actual.channels
        );
    }
    if expected.units != actual.units {
        return format!(
            "MF4 重开结果与清单不符：单位清单 {:?}，实测 {:?}",
            expected.units, actual.units
        );
    }
    if expected.first_time_us != actual.first_time_us
        || expected.last_time_us != actual.last_time_us
    {
        return format!(
            "MF4 重开结果与清单不符：时间范围清单 {:?}..{:?}，实测 {:?}..{:?}",
            expected.first_time_us,
            expected.last_time_us,
            actual.first_time_us,
            actual.last_time_us
        );
    }
    "MF4 重开结果与清单不符".into()
}

fn read_manifest_bytes(dir: &Path) -> BoxResult<Vec<u8>> {
    let path = dir.join(MANIFEST_FILE);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(format!("{} 必须是普通文件", path.display()));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("缺少 {MANIFEST_FILE}：{}", path.display()));
        }
        Err(error) => {
            return Err(format!("无法读取 {}：{error}", path.display()));
        }
    }
    read_limited(&path, MAX_MANIFEST_BYTES, "归档清单")
}

fn parse_manifest(bytes: &[u8]) -> Result<Manifest, String> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("{MANIFEST_FILE} JSON 无效：{error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| format!("{MANIFEST_FILE} 必须是 JSON 对象"))?;
    let version = object
        .get("schema_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{MANIFEST_FILE} 缺少有效的 schema_version"))?;
    if version > u64::from(SCHEMA_VERSION) {
        return Err(format!(
            "试验归档版本 {version} 高于当前支持版本 {SCHEMA_VERSION}，请升级软件"
        ));
    }
    if version != u64::from(LEGACY_SCHEMA_VERSION) && version != u64::from(SCHEMA_VERSION) {
        return Err(format!(
            "不支持的试验归档版本 {version}；当前支持 {LEGACY_SCHEMA_VERSION} 至 {SCHEMA_VERSION}"
        ));
    }
    if version == u64::from(LEGACY_SCHEMA_VERSION) && object.contains_key("kind") {
        return Err(format!("{MANIFEST_FILE} 版本 1 清单不能包含 kind"));
    }
    if version == u64::from(SCHEMA_VERSION) && !object.contains_key("kind") {
        return Err(format!("{MANIFEST_FILE} 缺少有效的 kind"));
    }
    serde_json::from_value(value).map_err(|error| format!("{MANIFEST_FILE} 无效：{error}"))
}

fn walk_files(dir: &Path) -> Result<(BTreeSet<String>, Vec<VerificationIssue>), String> {
    let mut files = BTreeSet::new();
    let mut invalid = Vec::new();
    walk_dir(dir, "", &mut files, &mut invalid)?;
    Ok((files, invalid))
}

fn walk_dir(
    dir: &Path,
    prefix: &str,
    files: &mut BTreeSet<String>,
    invalid: &mut Vec<VerificationIssue>,
) -> BoxResult<()> {
    let entries = fs::read_dir(dir)
        .map_err(|error| format!("无法读取归档目录 {}：{error}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("无法读取归档目录项：{error}"))?;
        let name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(raw) => {
                let display = raw.to_string_lossy().into_owned();
                let relative = if prefix.is_empty() {
                    display
                } else {
                    format!("{prefix}/{display}")
                };
                push_invalid(invalid, &relative, "归档内存在非 UTF-8 文件名");
                continue;
            }
        };
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let file_type = entry
            .file_type()
            .map_err(|error| format!("无法读取 {} 类型：{error}", entry.path().display()))?;
        if file_type.is_symlink() {
            push_invalid(invalid, &relative, "归档内不允许符号链接");
            continue;
        }
        if file_type.is_dir() {
            walk_dir(&entry.path(), &relative, files, invalid)?;
            continue;
        }
        if !file_type.is_file() {
            push_invalid(invalid, &relative, "归档内包含不支持的条目类型");
            continue;
        }
        if let Err(error) = validate_relative_path(&relative) {
            push_invalid(invalid, &relative, format!("归档内路径无效：{error}"));
            continue;
        }
        files.insert(relative);
    }
    Ok(())
}

fn parse_checksums(bytes: &[u8]) -> BoxResult<BTreeMap<String, String>> {
    let text = std::str::from_utf8(bytes).map_err(|_| "SHA256SUMS 不是有效 UTF-8".to_owned())?;
    let mut map = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let (sha, path) = line
            .split_once("  ")
            .ok_or_else(|| format!("SHA256SUMS 第 {} 行缺少双空格分隔", index + 1))?;
        if !is_sha256(sha) {
            return Err(format!("SHA256SUMS 第 {} 行摘要非法", index + 1));
        }
        if path == CHECKSUM_FILE {
            return Err("SHA256SUMS 不能列出自身".into());
        }
        validate_relative_path(path)
            .map_err(|error| format!("SHA256SUMS 第 {} 行路径无效：{error}", index + 1))?;
        if map
            .insert(path.to_owned(), sha.to_ascii_lowercase())
            .is_some()
        {
            return Err(format!("SHA256SUMS 重复路径：{path}"));
        }
    }
    if map.is_empty() {
        return Err("SHA256SUMS 为空".into());
    }
    Ok(map)
}

fn format_checksums(checksums: &BTreeMap<String, String>) -> Vec<u8> {
    let mut text = String::new();
    for (path, sha) in checksums {
        let _ = writeln!(&mut text, "{sha}  {path}");
    }
    text.into_bytes()
}

fn namespaced_path(prefix: &str, name: &str) -> BoxResult<String> {
    if name.trim().is_empty() {
        return Err("归档文件名不能为空".into());
    }
    let path = if name.starts_with(&format!("{prefix}/")) {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    };
    validate_relative_path(&path)?;
    Ok(path)
}

fn dependency_kind_from_path(path: &str) -> Option<DependencyKind> {
    let extension = path.rsplit('.').next()?.to_ascii_lowercase();
    match extension.as_str() {
        "a2l" => Some(DependencyKind::A2l),
        "dbc" => Some(DependencyKind::Dbc),
        "elf" => Some(DependencyKind::Elf),
        _ => None,
    }
}

fn merge_axis_reference(merged: &mut Vec<AxisReference>, record: AxisReference) {
    if let Some(existing) = merged
        .iter_mut()
        .find(|item| item.owner == record.owner && item.reference == record.reference)
    {
        existing.supported = existing.supported && record.supported;
    } else {
        merged.push(record);
    }
}

fn scan_axis_references(bytes: &[u8]) -> BoxResult<Vec<AxisReference>> {
    let text = decode_text(bytes);
    let options = roxmltree::ParsingOptions {
        nodes_limit: 2_000_000,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(&text, options)
        .map_err(|error| format!("无法核对 CDFX 轴引用：{error}"))?;
    let mut references = BTreeSet::new();
    let mut remaining = MAX_MANIFEST_BYTES;
    for node in doc
        .descendants()
        .filter(|n| n.has_tag_name("SW-INSTANCE-REF"))
    {
        if !node.ancestors().any(|n| n.has_tag_name("SW-AXIS-CONTS")) {
            continue;
        }
        let owner = node
            .ancestors()
            .find(|n| n.has_tag_name("SW-INSTANCE"))
            .and_then(|instance| instance.children().find(|n| n.has_tag_name("SHORT-NAME")))
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown");
        let value: String = node
            .children()
            .filter(|n| n.is_text())
            .filter_map(|n| n.text())
            .collect();
        let reference = match value.trim() {
            "" => "<未填写引用>",
            name => name,
        };
        // 重复引用只计一次，避免同一长实例名按轴数无限放大。
        if references.insert((owner, reference.to_owned())) {
            remaining = remaining
                .checked_sub((owner.len() + reference.len()) as u64)
                .ok_or("CDFX 轴引用超出归档清单大小限制")?;
        }
    }
    Ok(references
        .into_iter()
        .map(|(owner, reference)| AxisReference::unsupported(owner, reference))
        .collect())
}

fn xml_instances(text: &str) -> BTreeMap<String, Vec<String>> {
    if !text.trim_start().starts_with('<') {
        return BTreeMap::new();
    }
    let mut instances: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut stack: Vec<InstanceFrame> = Vec::new();
    let mut values_stack: Vec<Vec<String>> = Vec::new();
    let mut name_capture: Option<String> = None;
    let mut value_capture: Option<String> = None;
    let mut cursor = 0usize;
    while cursor < text.len() {
        let Some(offset) = text[cursor..].find('<') else {
            let chunk = &text[cursor..];
            if let Some(buffer) = name_capture.as_mut() {
                buffer.push_str(chunk);
            }
            if let Some(buffer) = value_capture.as_mut() {
                buffer.push_str(chunk);
            }
            break;
        };
        let text_end = cursor + offset;
        if text_end > cursor {
            let chunk = &text[cursor..text_end];
            if let Some(buffer) = name_capture.as_mut() {
                buffer.push_str(chunk);
            }
            if let Some(buffer) = value_capture.as_mut() {
                buffer.push_str(chunk);
            }
        }
        if text[text_end..].starts_with("<!--") {
            cursor = text[text_end..]
                .find("-->")
                .map_or(text.len(), |end| text_end + end + 3);
            continue;
        }
        if text[text_end..].starts_with("<![CDATA[") {
            let content_start = text_end + "<![CDATA[".len();
            let Some(end_rel) = text[content_start..].find("]]>") else {
                break;
            };
            let content = &text[content_start..content_start + end_rel];
            if let Some(buffer) = name_capture.as_mut() {
                buffer.push_str(content);
            }
            if let Some(buffer) = value_capture.as_mut() {
                buffer.push_str(content);
            }
            cursor = content_start + end_rel + 3;
            continue;
        }
        let Some(tag_end_rel) = text[text_end..].find('>') else {
            break;
        };
        let tag_end = text_end + tag_end_rel + 1;
        let raw = &text[text_end + 1..tag_end - 1];
        let raw_trimmed = raw.trim();
        cursor = tag_end;
        if raw_trimmed.starts_with('?') || raw_trimmed.starts_with('!') {
            continue;
        }
        if let Some(name) = raw_trimmed.strip_prefix('/') {
            let name = name.trim();
            if name == "SHORT-NAME" {
                if let Some(buffer) = name_capture.take() {
                    let value = decode_entities(buffer.trim());
                    if stack.len() >= 2 && stack[stack.len() - 2].tag == "SW-INSTANCE" {
                        let index = stack.len() - 2;
                        stack[index].name = Some(value);
                    }
                }
            } else if matches!(name, "V" | "VT") {
                if let Some(buffer) = value_capture.take() {
                    let value = decode_entities(buffer.trim());
                    if let Some(values) = values_stack.last_mut()
                        && !value.is_empty()
                    {
                        values.push(value);
                    }
                }
            } else if name == "SW-VALUES-PHYS"
                && let Some(values) = values_stack.pop()
            {
                let path = stack
                    .iter()
                    .filter(|frame| frame.tag == "SW-INSTANCE")
                    .filter_map(|frame| frame.name.as_deref())
                    .collect::<Vec<_>>()
                    .join(".");
                if !path.is_empty() && !values.is_empty() {
                    instances.entry(path).or_insert(values);
                }
            }
            if let Some(index) = stack.iter().rposition(|frame| frame.tag == name) {
                stack.truncate(index);
            }
            continue;
        }
        let self_closing = raw_trimmed.ends_with('/');
        let tag_content = raw_trimmed.trim_end_matches('/').trim();
        let tag = tag_content
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned();
        if tag.is_empty() {
            continue;
        }
        if !self_closing {
            if tag == "SHORT-NAME" {
                name_capture = Some(String::new());
            } else if matches!(tag.as_str(), "V" | "VT") && !values_stack.is_empty() {
                value_capture = Some(String::new());
            } else if tag == "SW-VALUES-PHYS" {
                values_stack.push(Vec::new());
            }
            stack.push(InstanceFrame { tag, name: None });
        }
    }
    instances
}

struct InstanceFrame {
    tag: String,
    name: Option<String>,
}

fn line_diff(before: &str, after: &str) -> Vec<CdfxChange> {
    let before_lines: Vec<&str> = before.lines().collect();
    let after_lines: Vec<&str> = after.lines().collect();
    let count = before_lines.len().max(after_lines.len());
    let mut changes = Vec::new();
    for index in 0..count {
        let before_line = before_lines.get(index).copied();
        let after_line = after_lines.get(index).copied();
        if before_line == after_line {
            continue;
        }
        changes.push(CdfxChange {
            symbol: format!("line {}", index + 1),
            before: before_line.map(ToOwned::to_owned),
            after: after_line.map(ToOwned::to_owned),
        });
    }
    changes
}

fn decode_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes.iter().map(|&byte| char::from(byte)).collect(),
    }
}

fn decode_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn redact_text(text: &str, policy: &Redaction) -> String {
    let mut out = text.to_owned();
    for secret in policy.ordered_secrets() {
        out = out.replace(&secret, REDACTED);
    }
    out
}

fn redact_audit(bytes: &[u8], policy: &Redaction) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return bytes.to_vec();
    };
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        let has_newline = line.ends_with('\n');
        let body = line.strip_suffix('\n').unwrap_or(line);
        let body = body.strip_suffix('\r').unwrap_or(body);
        if body.trim().is_empty() {
            out.push_str(body);
        } else if let Ok(mut value) = serde_json::from_str::<Value>(body) {
            redact_json_value(&mut value, policy);
            if let Ok(serialized) = serde_json::to_string(&value) {
                out.push_str(&serialized);
            } else {
                out.push_str(&redact_text(body, policy));
            }
        } else {
            out.push_str(&redact_text(body, policy));
        }
        if has_newline {
            out.push('\n');
        }
    }
    out.into_bytes()
}

fn redact_document(bytes: &[u8], policy: &Redaction) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return bytes.to_vec();
    };
    let trimmed = text.trim_start();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(mut value) = serde_json::from_str::<Value>(text)
    {
        redact_json_value(&mut value, policy);
        if let Ok(serialized) = serde_json::to_string_pretty(&value) {
            return serialized.into_bytes();
        }
    }
    redact_text(text, policy).into_bytes()
}

fn report_extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn binary_report_format(extension: &str) -> Option<&'static str> {
    match extension {
        "png" => Some("PNG 二进制格式"),
        "pdf" => Some("PDF 二进制格式"),
        "jpg" | "jpeg" => Some("JPEG 二进制格式"),
        "gif" => Some("GIF 二进制格式"),
        "bmp" => Some("BMP 二进制格式"),
        "webp" => Some("WebP 二进制格式"),
        "tif" | "tiff" => Some("TIFF 二进制格式"),
        "ico" => Some("ICO 二进制格式"),
        "zip" => Some("ZIP 压缩格式"),
        "gz" | "gzip" => Some("GZIP 压缩格式"),
        "xz" => Some("XZ 压缩格式"),
        "bz2" => Some("BZIP2 压缩格式"),
        "7z" => Some("7Z 压缩格式"),
        "zst" => Some("ZSTD 压缩格式"),
        "docx" | "xlsx" | "pptx" => Some("OOXML 压缩包"),
        "odt" | "ods" | "odp" => Some("OpenDocument 压缩包"),
        "doc" | "xls" | "ppt" => Some("Office 二进制格式"),
        "bin" => Some("未知二进制格式"),
        _ => None,
    }
}

fn binary_report_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"%PDF-") {
        return Some("PDF");
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("PNG");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return Some("JPEG");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("GIF");
    }
    if bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
    {
        return Some("ZIP");
    }
    if bytes.starts_with(b"\x1f\x8b") {
        return Some("GZIP");
    }
    if bytes.starts_with(b"\x7fELF") {
        return Some("ELF");
    }
    if bytes.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1") {
        return Some("OLE");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WEBP"[..]) {
        return Some("WebP");
    }
    None
}

fn report_text<'a>(path: &str, bytes: &'a [u8]) -> BoxResult<&'a str> {
    if bytes.contains(&0) {
        return Err(format!(
            "报告 {path} 含 NUL 字节，疑似二进制内容，无法保证脱敏，已拒绝生成脱敏副本"
        ));
    }
    std::str::from_utf8(bytes)
        .map_err(|_| format!("报告 {path} 不是有效的 UTF-8 文本，无法保证脱敏，已拒绝生成脱敏副本"))
}

fn redact_report(path: &str, bytes: &[u8], policy: &Redaction) -> BoxResult<Vec<u8>> {
    let extension = report_extension(path);
    if extension.is_empty() {
        return Err(format!(
            "报告 {path} 无扩展名，无法保证脱敏，已拒绝生成脱敏副本"
        ));
    }
    if let Some(format) = binary_report_format(&extension) {
        return Err(format!(
            "报告 {path} 为 {format}，无法保证脱敏，已拒绝生成脱敏副本"
        ));
    }
    if let Some(format) = binary_report_magic(bytes) {
        return Err(format!(
            "报告 {path} 内容为 {format} 二进制格式，无法保证脱敏，已拒绝生成脱敏副本"
        ));
    }
    if matches!(extension.as_str(), "html" | "htm" | "svg" | "xml") {
        return Err(format!(
            "报告 {path} 为标记格式，可能包含实体转义或内联资源，当前无法保证完整脱敏，已拒绝生成脱敏副本"
        ));
    }
    match extension.as_str() {
        "md" | "markdown" | "txt" | "log" => {
            let text = report_text(path, bytes)?;
            Ok(redact_text(text, policy).into_bytes())
        }
        "json" => {
            let text = report_text(path, bytes)?;
            redact_json_report(path, text, policy)
        }
        "csv" => {
            let text = report_text(path, bytes)?;
            redact_csv_report(path, text, policy)
        }
        _ => Err(format!(
            "报告 {path} 的格式无法保证完整脱敏，已拒绝生成脱敏副本；仅支持纯文本、JSON 与 CSV 报告"
        )),
    }
}

fn redact_json_report(path: &str, text: &str, policy: &Redaction) -> BoxResult<Vec<u8>> {
    let mut value: Value = serde_json::from_str(text)
        .map_err(|error| format!("报告 {path} 不是有效 JSON，无法保证脱敏：{error}"))?;
    redact_json_value(&mut value, policy);
    let serialized = serde_json::to_string_pretty(&value)
        .map_err(|error| format!("报告 {path} 脱敏后序列化失败：{error}"))?;
    Ok(serialized.into_bytes())
}

fn redact_csv_report(path: &str, text: &str, policy: &Redaction) -> BoxResult<Vec<u8>> {
    let (bom, text) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let mut output = String::with_capacity(text.len() + bom.len());
    output.push_str(bom);
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    let mut field_started = false;
    let mut after_quote = false;
    while let Some(character) = chars.next() {
        if quoted {
            if character == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                    after_quote = true;
                }
            } else {
                field.push(character);
            }
            continue;
        }
        if after_quote {
            match character {
                ',' => {
                    write_csv_field(&mut output, &redact_text(&field, policy));
                    field.clear();
                    field_started = false;
                    after_quote = false;
                }
                '\r' if chars.peek() == Some(&'\n') => {
                    chars.next();
                    write_csv_field(&mut output, &redact_text(&field, policy));
                    output.push_str("\r\n");
                    field.clear();
                    field_started = false;
                    after_quote = false;
                }
                '\n' => {
                    write_csv_field(&mut output, &redact_text(&field, policy));
                    output.push('\n');
                    field.clear();
                    field_started = false;
                    after_quote = false;
                }
                _ => {
                    return Err(format!(
                        "报告 {path} 的 CSV 引号后存在非法字符，无法保证脱敏"
                    ));
                }
            }
            continue;
        }
        match character {
            '"' if !field_started => {
                quoted = true;
                field_started = true;
            }
            '"' => {
                return Err(format!("报告 {path} 的 CSV 未转义引号非法，无法保证脱敏"));
            }
            ',' => {
                write_csv_field(&mut output, &redact_text(&field, policy));
                field.clear();
                field_started = false;
            }
            '\r' if chars.peek() == Some(&'\n') => {
                chars.next();
                write_csv_field(&mut output, &redact_text(&field, policy));
                output.push_str("\r\n");
                field.clear();
                field_started = false;
            }
            '\n' => {
                write_csv_field(&mut output, &redact_text(&field, policy));
                output.push('\n');
                field.clear();
                field_started = false;
            }
            _ => {
                field.push(character);
                field_started = true;
            }
        }
    }
    if quoted {
        return Err(format!("报告 {path} 的 CSV 引号未闭合，无法保证脱敏"));
    }
    if after_quote || field_started || text.ends_with(',') {
        write_csv_field(&mut output, &redact_text(&field, policy));
    }
    Ok(output.into_bytes())
}

fn write_csv_field(output: &mut String, field: &str) {
    if field
        .chars()
        .any(|character| matches!(character, ',' | '"' | '\n' | '\r'))
    {
        output.push('"');
        for character in field.chars() {
            if character == '"' {
                output.push('"');
            }
            output.push(character);
        }
        output.push('"');
    } else {
        output.push_str(field);
    }
}

fn redact_json_value(value: &mut Value, policy: &Redaction) {
    match value {
        Value::Object(object) => {
            let original = std::mem::take(object);
            let mut redacted = serde_json::Map::with_capacity(original.len());
            for (key, mut child) in original {
                let sensitive = is_sensitive_key(&key);
                let redacted_key = redact_text(&key, policy);
                if sensitive {
                    child = Value::String(REDACTED.to_owned());
                } else {
                    redact_json_value(&mut child, policy);
                }
                let mut unique_key = redacted_key.clone();
                let mut suffix = 1usize;
                while redacted.contains_key(&unique_key) {
                    unique_key = format!("{redacted_key}#{suffix}");
                    suffix += 1;
                }
                redacted.insert(unique_key, child);
            }
            *object = redacted;
        }
        Value::Array(items) => {
            for item in items {
                redact_json_value(item, policy);
            }
        }
        Value::String(text) => *text = redact_text(text, policy),
        _ => {}
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    REDACTION_KEYS.contains(&lower.as_str())
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("credential")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn check_entry_size(label: &str, bytes: &[u8]) -> BoxResult<()> {
    if bytes.is_empty() {
        return Err(format!("{label} 为空"));
    }
    if bytes.len() as u64 > MAX_ENTRY_BYTES {
        return Err(format!(
            "{label} 过大：{} 字节，上限 {MAX_ENTRY_BYTES}",
            bytes.len()
        ));
    }
    Ok(())
}

fn check_manifest_size(bytes: &[u8]) -> BoxResult<()> {
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!(
            "归档清单过大：{} 字节，上限 {MAX_MANIFEST_BYTES}",
            bytes.len()
        ));
    }
    Ok(())
}

fn check_checksum_size(bytes: &[u8]) -> BoxResult<()> {
    if bytes.len() as u64 > MAX_CHECKSUM_BYTES {
        return Err(format!(
            "校验清单过大：{} 字节，上限 {MAX_CHECKSUM_BYTES}",
            bytes.len()
        ));
    }
    Ok(())
}

fn path_conflicts(left: &str, right: &str) -> bool {
    let left = left.to_ascii_lowercase();
    let right = right.to_ascii_lowercase();
    left == right
        || left
            .strip_prefix(&right)
            .is_some_and(|rest| rest.starts_with('/'))
        || right
            .strip_prefix(&left)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn validate_path_set(paths: &[String]) -> BoxResult<()> {
    let mut seen = BTreeSet::new();
    for path in paths {
        validate_relative_path(path)?;
        let lower = path.to_ascii_lowercase();
        if !seen.insert(lower) {
            return Err(format!("重复路径：{path}"));
        }
    }
    for path in paths {
        let lower = path.to_ascii_lowercase();
        let segments: Vec<&str> = lower.split('/').collect();
        let mut prefix = String::new();
        for segment in &segments[..segments.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(segment);
            if seen.contains(&prefix) {
                return Err(format!("路径冲突：{prefix} 与 {path}"));
            }
        }
    }
    Ok(())
}

fn validate_role_path(role: Role, path: &str) -> BoxResult<()> {
    match role {
        Role::Project if path == PROJECT_PATH => {}
        Role::Project => {
            return Err(format!("工程配置路径必须为 {PROJECT_PATH}，实测 {path}"));
        }
        Role::Events if path == EVENTS_PATH => {}
        Role::Events => {
            return Err(format!("事件文件路径必须为 {EVENTS_PATH}，实测 {path}"));
        }
        Role::CdfxBefore if path == CDFX_BEFORE_PATH => {}
        Role::CdfxBefore => {
            return Err(format!(
                "CDFX 前文件路径必须为 {CDFX_BEFORE_PATH}，实测 {path}"
            ));
        }
        Role::CdfxAfter if path == CDFX_AFTER_PATH => {}
        Role::CdfxAfter => {
            return Err(format!(
                "CDFX 后文件路径必须为 {CDFX_AFTER_PATH}，实测 {path}"
            ));
        }
        Role::CdfxDiff if path == CDFX_DIFF_PATH => {}
        Role::CdfxDiff => {
            return Err(format!("CDFX 差异路径必须为 {CDFX_DIFF_PATH}，实测 {path}"));
        }
        Role::Recording => require_role_dir("录制", path, "recordings")?,
        Role::Script => require_role_dir("脚本", path, "scripts")?,
        Role::Audit => require_role_dir("审计", path, "audit")?,
        Role::Report => require_role_dir("报告", path, "report")?,
        Role::Dependency => {
            if path.eq_ignore_ascii_case(PROJECT_PATH) {
                return Err(format!("路径 {PROJECT_PATH} 仅用于工程配置"));
            }
            if let Some(root) = path.split('/').next()
                && ["events", "cdfx", "recordings", "scripts", "audit", "report"]
                    .iter()
                    .any(|reserved| root.eq_ignore_ascii_case(reserved))
            {
                return Err(format!("工程依赖路径 {path} 使用了归档保留目录"));
            }
        }
    }
    Ok(())
}

fn require_role_dir(label: &str, path: &str, directory: &str) -> BoxResult<()> {
    if path
        .strip_prefix(directory)
        .is_some_and(|rest| rest.starts_with('/'))
    {
        Ok(())
    } else {
        Err(format!("{label}路径必须位于 {directory}/ 下：{path}"))
    }
}

fn validate_role_kind(role: Role, kind: Option<DependencyKind>) -> BoxResult<()> {
    if role != Role::Dependency && kind.is_some() {
        return Err(format!("角色 {} 不能携带工程依赖类型", role.as_str()));
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> BoxResult<()> {
    if path.is_empty()
        || path.len() > 512
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains('\0')
    {
        return Err(format!("非法相对路径 {path:?}：只允许 / 分隔的相对路径"));
    }
    for part in path.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.len() > 255
            || part.ends_with('.')
            || part.ends_with(' ')
            || part
                .chars()
                .any(|ch| ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
            || is_windows_reserved(part)
        {
            return Err(format!("非法相对路径 {path:?}：包含越界或跨平台不安全片段"));
        }
    }
    Ok(())
}

fn is_windows_reserved(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn join_relative(root: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

fn read_limited(path: &Path, limit: u64, label: &str) -> BoxResult<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("读取{label} {} 失败：{error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("{label} {} 必须是普通文件", path.display()));
    }
    if metadata.len() > limit {
        return Err(format!(
            "{label}过大：{} 字节，上限 {limit}",
            metadata.len()
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("读取{label} {} 失败：{error}", path.display()))?;
    if bytes.len() as u64 > limit {
        return Err(format!("{label}过大：{} 字节，上限 {limit}", bytes.len()));
    }
    Ok(bytes)
}

fn parent_dir(path: &Path) -> BoxResult<&Path> {
    if path.file_name().is_none() {
        return Err(format!("路径 {} 缺少文件名", path.display()));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let metadata = fs::symlink_metadata(parent)
        .map_err(|error| format!("无法访问父目录 {}：{error}", parent.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!("父目录 {} 必须是真实目录", parent.display()));
    }
    Ok(parent)
}

fn prepare_empty_target(destination: &Path) -> BoxResult<bool> {
    match fs::symlink_metadata(destination) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(format!("目标归档 {} 必须是真实目录", destination.display()));
            }
            let mut entries = fs::read_dir(destination)
                .map_err(|error| format!("无法检查目标归档 {}：{error}", destination.display()))?;
            if entries.next().is_some() {
                return Err(format!(
                    "仅允许导出到不存在或空的目录：{} 非空",
                    destination.display()
                ));
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!(
            "无法检查目标归档 {}：{error}",
            destination.display()
        )),
    }
}

fn publish_directory(staging: &Path, destination: &Path, existed: bool) -> BoxResult<()> {
    if let Err(first) = fs::rename(staging, destination) {
        if !existed {
            return Err(format!("发布归档目录失败：{first}"));
        }
        fs::remove_dir(destination).map_err(|error| format!("替换空归档目录失败：{error}"))?;
        if let Err(second) = fs::rename(staging, destination) {
            let _ = fs::create_dir(destination);
            return Err(format!("发布归档目录失败：{second}"));
        }
    }
    Ok(())
}

fn create_unique<T>(
    parent: &Path,
    prefix: &str,
    create: impl Fn(&Path) -> std::io::Result<T>,
) -> Result<(PathBuf, T), String> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    for _ in 0..32 {
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("{prefix}-{}-{serial}.tmp", std::process::id()));
        match create(&path) {
            Ok(value) => return Ok((path, value)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(format!("无法创建临时项 {}：{error}", path.display()));
            }
        }
    }
    Err("无法创建唯一临时项".into())
}

fn write_new(path: &Path, bytes: &[u8]) -> BoxResult<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("创建 {} 失败：{error}", path.display()))?;
    file.write_all(bytes)
        .map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    file.sync_all()
        .map_err(|error| format!("同步 {} 失败：{error}", path.display()))
}

fn push_tampered(issues: &mut Vec<VerificationIssue>, path: &str, detail: impl Into<String>) {
    if !issues.iter().any(|issue| issue.path == path) {
        issues.push(VerificationIssue {
            path: path.to_owned(),
            detail: detail.into(),
        });
    }
}

fn push_invalid(issues: &mut Vec<VerificationIssue>, path: &str, detail: impl Into<String>) {
    let issue = VerificationIssue {
        path: path.to_owned(),
        detail: detail.into(),
    };
    if !issues.contains(&issue) {
        issues.push(issue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_format_mf4::{ChannelSpec, Writer};
    use serde_json::json;

    fn temp_dir(label: &str) -> PathBuf {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "openape-archive-{label}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    fn sample_info() -> ExperimentInfo {
        ExperimentInfo::new("车A", "怠速", "B-01")
            .with_identifier("exp-001")
            .with_window(1_000, 2_000)
            .with_software("0.5.0-test")
            .with_version("daemon", "0.5.0")
            .with_vin("VIN12345678901234")
            .with_device_serial("SER-999")
            .with_operator("alice")
    }

    #[test]
    fn only_replay_reports_accept_nan_as_missing_and_neither_accepts_infinity() {
        let root = temp_dir("missing-samples");
        for (name, value) in [
            ("nan.mf4", f64::NAN),
            ("inf.mf4", f64::INFINITY),
            ("neg.mf4", f64::NEG_INFINITY),
        ] {
            let path = root.join(name);
            let mut writer =
                Writer::create_with_units(&path, &[ChannelSpec::new("rpm")], &["rpm"]).unwrap();
            writer.write_row(0., &[value]).unwrap();
            writer.finish().unwrap();
            assert_eq!(
                summarize_mf4(&path, name, ArchiveKind::ReplayReport).is_ok(),
                value.is_nan()
            );
            assert!(summarize_mf4(&path, name, ArchiveKind::ReproducibleExperiment).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }

    fn sample_mf4(root: &Path) -> Vec<u8> {
        let path = root.join("source-window.mf4");
        let channels = [ChannelSpec::new("rpm"), ChannelSpec::new("temp")];
        let mut writer = Writer::create_with_units(&path, &channels, &["rpm", "°C"]).unwrap();
        writer.write_row(0.0, &[1000.0, 20.0]).unwrap();
        writer.write_row(0.5, &[1500.0, 21.5]).unwrap();
        writer.write_row(1.0, &[2000.0, 23.0]).unwrap();
        writer.finish().unwrap();
        fs::read(path).unwrap()
    }

    fn sample_cdfx(value: &str, with_axis_reference: bool) -> String {
        let axis = if with_axis_reference {
            "<SW-AXIS-CONTS><SW-INSTANCE-REF>cal_axis_x</SW-INSTANCE-REF></SW-AXIS-CONTS>"
        } else {
            ""
        };
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <MSRSW><SHORT-NAME>sample</SHORT-NAME><CATEGORY>CALIBRATION</CATEGORY><SW-SYSTEMS><SW-SYSTEM><SHORT-NAME>Engine</SHORT-NAME><CATEGORY>ECU</CATEGORY><SW-INSTANCE-SPEC><SW-INSTANCE-TREE><SHORT-NAME>Calibration</SHORT-NAME>\
             <SW-INSTANCE><SHORT-NAME>n_max</SHORT-NAME><CATEGORY>VALUE</CATEGORY><SW-VALUE-CONT><UNIT-DISPLAY-NAME>rpm</UNIT-DISPLAY-NAME><SW-VALUES-PHYS><V>{value}</V></SW-VALUES-PHYS></SW-VALUE-CONT></SW-INSTANCE>\
             <SW-INSTANCE><SHORT-NAME>kf_curve</SHORT-NAME><CATEGORY>CURVE</CATEGORY>{axis}<SW-VALUE-CONT><SW-VALUES-PHYS><V>1.0</V><V>1.5</V><V>2.0</V></SW-VALUES-PHYS></SW-VALUE-CONT></SW-INSTANCE>\
             </SW-INSTANCE-TREE></SW-INSTANCE-SPEC></SW-SYSTEM></SW-SYSTEMS></MSRSW>\n"
        )
    }

    fn sample_archive(root: &Path, with_axis_reference: bool) -> ExperimentArchive {
        let mut archive = ExperimentArchive::new(sample_info()).unwrap();
        archive.add_recording("run.mf4", sample_mf4(root)).unwrap();
        let mut event = ExperimentEvent::new(0, "start");
        event.source = "人工".into();
        event.target = "exp-001".into();
        event.detail = "secret s3cr3t".into();
        archive.add_event(event).unwrap();
        let mut stop = ExperimentEvent::new(500_000, "stop");
        stop.before = Some("1".into());
        stop.after = Some("2".into());
        archive.add_event(stop).unwrap();
        archive
            .set_cdfx(
                sample_cdfx("6500", false).into_bytes(),
                sample_cdfx("6600", with_axis_reference).into_bytes(),
            )
            .unwrap();
        let project = PortableProject::new(
            "schema_version = 1\na2l = \"dependencies/ecu.a2l\"\n",
            vec![PortableFile::new(
                "dependencies/ecu.a2l",
                DependencyKind::A2l,
                b"ASAP2\n".to_vec(),
            )],
        )
        .unwrap();
        archive.add_project(&project).unwrap();
        archive
            .add_dependency("notes.dbc", b"VERSION \"\"\n".to_vec())
            .unwrap();
        archive
            .add_script(
                "check.lua",
                b"local token = \"s3cr3t\"\nprint(token)\n".to_vec(),
            )
            .unwrap();
        archive
            .add_audit(
                "write-audit.jsonl",
                b"{\"actor\":\"alice\",\"token\":\"tok123\",\"note\":\"s3cr3t\"}\n".to_vec(),
            )
            .unwrap();
        archive
            .add_report("report.md", b"# Report\nsecret s3cr3t\n".to_vec())
            .unwrap();
        if with_axis_reference {
            archive
                .add_axis_reference("map", "cal_axis_y", false)
                .unwrap();
        }
        archive
    }

    fn sample_reproducible_input(
        root: &Path,
        with_axis_reference: bool,
    ) -> ReproducibleExperimentInput {
        let project = PortableProject::new(
            "schema_version = 1\na2l = \"dependencies/ecu.a2l\"\n",
            vec![PortableFile::new(
                "dependencies/ecu.a2l",
                DependencyKind::A2l,
                b"ASAP2\n".to_vec(),
            )],
        )
        .unwrap();
        ReproducibleExperimentInput {
            info: sample_info(),
            recordings: vec![ExperimentArtifact::new("run.mf4", sample_mf4(root))],
            events: vec![
                ExperimentEvent::new(0, "start"),
                ExperimentEvent::new(500_000, "stop"),
            ],
            cdfx_before: sample_cdfx("6500", false).into_bytes(),
            cdfx_after: sample_cdfx("6600", with_axis_reference).into_bytes(),
            project,
            dependencies: vec![ExperimentArtifact::new(
                "notes.dbc",
                b"VERSION \"\"\n".to_vec(),
            )],
            scripts: vec![ExperimentArtifact::new(
                "check.lua",
                b"print(\"ok\")\n".to_vec(),
            )],
            audits: vec![ExperimentArtifact::new(
                "write-audit.jsonl",
                b"{\"ok\":true}\n".to_vec(),
            )],
            reports: vec![ExperimentArtifact::new("report.md", b"# Report\n".to_vec())],
            axis_references: Vec::new(),
        }
    }

    fn read_sums(root: &Path) -> BTreeMap<String, String> {
        parse_checksums(&fs::read(root.join(CHECKSUM_FILE)).unwrap()).unwrap()
    }

    fn write_sums(root: &Path, sums: &BTreeMap<String, String>) {
        fs::write(root.join(CHECKSUM_FILE), format_checksums(sums)).unwrap();
    }

    fn mutate_manifest(root: &Path, mutate: impl FnOnce(&mut Value)) {
        let path = root.join(MANIFEST_FILE);
        let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        mutate(&mut manifest);
        let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
        fs::write(&path, &bytes).unwrap();
        let mut sums = read_sums(root);
        sums.insert(MANIFEST_FILE.to_owned(), sha256_hex(&bytes));
        write_sums(root, &sums);
    }

    fn replace_entry(root: &Path, path: &str, bytes: &[u8]) {
        fs::write(root.join(path), bytes).unwrap();
        let sha = sha256_hex(bytes);
        mutate_manifest(root, |manifest| {
            let entries = manifest["entries"].as_array_mut().unwrap();
            let entry = entries
                .iter_mut()
                .find(|entry| entry["path"].as_str() == Some(path))
                .unwrap();
            entry["size"] = Value::from(bytes.len() as u64);
            entry["sha256"] = Value::from(sha.clone());
        });
        let mut sums = read_sums(root);
        sums.insert(path.to_owned(), sha);
        write_sums(root, &sums);
    }

    fn walk_archive(root: &Path) -> BTreeSet<String> {
        let (files, issues) = walk_files(root).unwrap();
        assert!(issues.is_empty(), "{issues:?}");
        files
    }

    #[test]
    fn round_trips_and_reopens_in_independent_directory() {
        let root = temp_dir("roundtrip");
        let archive = sample_archive(&root, false);
        let out = root.join("archive");
        archive.export(&out).unwrap();
        fs::remove_file(root.join("source-window.mf4")).unwrap();

        let report = ExperimentArchive::verify(&out).unwrap();
        assert!(report.ok(), "{report:?}");
        assert!(!report.redacted);
        assert_eq!(report.events, 2);
        assert_eq!(report.info.vehicle, "车A");
        assert_eq!(report.info.condition, "怠速");
        assert_eq!(report.info.batch, "B-01");
        assert_eq!(
            report.info.versions.get("daemon").map(String::as_str),
            Some("0.5.0")
        );
        assert_eq!(
            report.cdfx_changes,
            archive.cdfx().unwrap().diff.changes.len()
        );
        assert!(report.missing.is_empty());
        assert!(report.tampered.is_empty());
        assert!(report.invalid.is_empty());
        assert!(report.unsupported_axes.is_empty());
        let recording = &report.recordings[0];
        assert_eq!(recording.path, "recordings/run.mf4");
        assert_eq!(recording.channels, ["rpm", "temp"]);
        assert_eq!(recording.units, ["rpm", "°C"]);
        assert_eq!(recording.rows, 3);
        assert_eq!(recording.first_time_us, Some(0));
        assert_eq!(recording.last_time_us, Some(1_000_000));

        let sums = fs::read_to_string(out.join(CHECKSUM_FILE)).unwrap();
        assert!(sums.contains("manifest.json"));
        assert!(sums.contains("recordings/run.mf4"));

        let reopened = ExperimentArchive::open(&out).unwrap();
        assert_eq!(reopened.info, archive.info);
        assert_eq!(reopened.events, archive.events);
        assert_eq!(reopened.cdfx(), archive.cdfx());
        assert_eq!(
            reopened.file("recordings/run.mf4").unwrap().bytes,
            archive.file("recordings/run.mf4").unwrap().bytes
        );
        assert_eq!(
            reopened.file("project.toml").unwrap().bytes,
            b"schema_version = 1\na2l = \"dependencies/ecu.a2l\"\n"
        );
        for path in [
            "dependencies/ecu.a2l",
            "dependencies/notes.dbc",
            "scripts/check.lua",
            "audit/write-audit.jsonl",
            "report/report.md",
        ] {
            assert!(reopened.file(path).is_some(), "重开缺少 {path}");
        }

        let moved = root.join("moved-elsewhere");
        fs::rename(&out, &moved).unwrap();
        let moved_report = ExperimentArchive::verify(&moved).unwrap();
        assert!(moved_report.ok(), "{moved_report:?}");
        assert_eq!(moved_report.recordings, report.recordings);
        let moved_archive = ExperimentArchive::open(&moved).unwrap();
        assert_eq!(moved_archive.cdfx(), archive.cdfx());
        let reader = Reader::open(&moved.join("recordings/run.mf4")).unwrap();
        let rows = reader.rows().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].timestamp_us, 500_000);
        assert_eq!(rows[1].values, [1500.0, 21.5]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn builds_and_strictly_verifies_reproducible_experiment() {
        let root = temp_dir("reproducible-roundtrip");
        let archive = sample_reproducible_input(&root, false).build().unwrap();
        assert_eq!(archive.kind(), ArchiveKind::ReproducibleExperiment);
        let out = root.join("archive");
        archive.export(&out).unwrap();

        let manifest: Value =
            serde_json::from_slice(&fs::read(out.join(MANIFEST_FILE)).unwrap()).unwrap();
        assert_eq!(manifest["schema_version"], json!(SCHEMA_VERSION));
        assert_eq!(manifest["kind"], json!("reproducible_experiment"));

        let report = ExperimentArchive::verify(&out).unwrap();
        assert_eq!(report.schema_version, SCHEMA_VERSION);
        assert_eq!(report.kind, ArchiveKind::ReproducibleExperiment);
        assert!(report.ok(), "{report:?}");
        assert!(report.reproducible_ok(), "{report:?}");
        let strict = ExperimentArchive::verify_reproducible(&out).unwrap();
        assert!(strict.reproducible_ok(), "{strict:?}");

        let reopened = ExperimentArchive::open(&out).unwrap();
        assert_eq!(reopened.kind(), ArchiveKind::ReproducibleExperiment);
        assert_eq!(reopened.events.len(), 2);
        assert!(reopened.file("project.toml").is_some());
        assert!(reopened.file("dependencies/ecu.a2l").is_some());
        assert!(reopened.file("scripts/check.lua").is_some());
        assert!(reopened.file("audit/write-audit.jsonl").is_some());
        assert!(reopened.file("report/report.md").is_some());

        let redacted = archive.redacted(&Redaction::new()).unwrap();
        assert_eq!(redacted.kind(), ArchiveKind::ReproducibleExperiment);
        let redacted_out = root.join("redacted");
        redacted.export(&redacted_out).unwrap();
        assert!(
            ExperimentArchive::verify_reproducible(&redacted_out)
                .unwrap()
                .reproducible_ok()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_incomplete_or_inconsistent_reproducible_inputs() {
        let root = temp_dir("reproducible-input");
        let base = sample_reproducible_input(&root, false);

        let mut input = base.clone();
        input.recordings.clear();
        assert!(input.build().unwrap_err().contains("缺少 MF4 录制"));

        let mut input = base.clone();
        input.events.clear();
        assert!(input.build().unwrap_err().contains("缺少时间轴事件"));

        let mut input = base.clone();
        input.cdfx_before.clear();
        assert!(input.build().unwrap_err().contains("CDFX"));

        let mut input = base.clone();
        input.cdfx_before = b"<SW-AXIS-CONTS>".to_vec();
        assert!(input.build().unwrap_err().contains("CDFX"));

        let mut input = base.clone();
        input.project = PortableProject::new("schema_version = 1\n", Vec::new()).unwrap();
        input.dependencies.clear();
        assert!(input.build().unwrap_err().contains("缺少工程依赖"));

        let mut input = base.clone();
        input.scripts.clear();
        assert!(input.build().unwrap_err().contains("缺少脚本"));

        let mut input = base.clone();
        input.audits.clear();
        assert!(input.build().unwrap_err().contains("缺少审计"));

        let mut input = base.clone();
        input.reports.clear();
        assert!(input.build().unwrap_err().contains("缺少报告"));

        let mut input = base.clone();
        input.info.experiment_id.clear();
        assert!(input.build().unwrap_err().contains("缺少试验编号"));

        let mut input = base.clone();
        input.info.started_at_unix_ms = 0;
        assert!(input.build().unwrap_err().contains("缺少试验开始时间"));

        let mut input = base.clone();
        input.info.finished_at_unix_ms = 0;
        assert!(input.build().unwrap_err().contains("缺少试验结束时间"));

        let mut input = base.clone();
        input.info.versions.clear();
        assert!(input.build().unwrap_err().contains("缺少版本信息"));

        let mut input = base.clone();
        input.info.versions.insert("daemon".into(), " ".into());
        assert!(input.build().unwrap_err().contains("版本信息存在空值"));

        let mut input = base.clone();
        input.recordings[0].name = "../run.mf4".into();
        assert!(input.build().unwrap_err().contains("非法相对路径"));

        let mut input = base.clone();
        input.events.reverse();
        assert!(input.build().unwrap_err().contains("事件时间倒退"));

        let mut input = base.clone();
        input.dependencies = vec![ExperimentArtifact::new(
            "dependencies/ecu.a2l",
            b"ASAP2\n".to_vec(),
        )];
        assert!(input.build().unwrap_err().contains("冲突或重复"));

        let mut archive = base.build().unwrap();
        archive.events.clear();
        let out = root.join("incomplete-after-build");
        assert!(archive.export(&out).unwrap_err().contains("缺少时间轴事件"));
        assert!(!out.exists(), "导出失败不应留下目标目录");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn distinguishes_replay_report_from_reproducible_experiment() {
        let root = temp_dir("archive-kind");
        let mut replay = ExperimentArchive::new(sample_info()).unwrap();
        replay.add_recording("run.mf4", sample_mf4(&root)).unwrap();
        replay.add_event(ExperimentEvent::new(0, "start")).unwrap();
        replay
            .add_report("report.md", b"# Replay\n".to_vec())
            .unwrap();

        let replay_dir = root.join("replay");
        replay.export(&replay_dir).unwrap();
        let report = ExperimentArchive::verify(&replay_dir).unwrap();
        assert_eq!(report.kind, ArchiveKind::ReplayReport);
        assert!(report.ok(), "{report:?}");
        assert!(!report.reproducible_ok());
        let error = ExperimentArchive::verify_reproducible(&replay_dir).unwrap_err();
        assert!(error.contains("不是可复现实验"), "{error}");

        let spoofed = root.join("spoofed-reproducible");
        replay.export(&spoofed).unwrap();
        mutate_manifest(&spoofed, |manifest| {
            manifest["kind"] = json!("reproducible_experiment");
        });
        let report = ExperimentArchive::verify(&spoofed).unwrap();
        assert_eq!(report.kind, ArchiveKind::ReproducibleExperiment);
        assert!(!report.ok(), "冒充可复现实验必须被拒绝：{report:?}");
        assert!(!report.reproducible_ok());
        assert!(report.invalid.iter().any(|issue| {
            issue.path == MANIFEST_FILE && issue.detail.contains("缺少工程配置")
        }));
        assert!(report.invalid.iter().any(|issue| {
            issue.path == MANIFEST_FILE && issue.detail.contains("缺少完整的前后 CDFX 与差异")
        }));
        assert!(ExperimentArchive::open(&spoofed).is_err());
        assert!(ExperimentArchive::verify_reproducible(&spoofed).is_err());

        let full_dir = root.join("downgraded-replay");
        sample_reproducible_input(&root, false)
            .build()
            .unwrap()
            .export(&full_dir)
            .unwrap();
        mutate_manifest(&full_dir, |manifest| {
            manifest["kind"] = json!("replay_report");
        });
        let report = ExperimentArchive::verify(&full_dir).unwrap();
        assert_eq!(report.kind, ArchiveKind::ReplayReport);
        assert!(report.ok(), "{report:?}");
        assert!(!report.reproducible_ok());
        let error = ExperimentArchive::verify_reproducible(&full_dir).unwrap_err();
        assert!(error.contains("不是可复现实验"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reads_legacy_v1_manifest_and_enforces_kind_field() {
        let root = temp_dir("archive-version");
        let archive = sample_archive(&root, false);

        let legacy = root.join("legacy");
        archive.export(&legacy).unwrap();
        mutate_manifest(&legacy, |manifest| {
            manifest["schema_version"] = json!(LEGACY_SCHEMA_VERSION);
            manifest.as_object_mut().unwrap().remove("kind");
        });
        let report = ExperimentArchive::verify(&legacy).unwrap();
        assert_eq!(report.schema_version, LEGACY_SCHEMA_VERSION);
        assert_eq!(report.kind, ArchiveKind::ReplayReport);
        assert!(report.ok(), "{report:?}");
        assert!(!report.reproducible_ok());
        assert!(ExperimentArchive::open(&legacy).is_ok());

        mutate_manifest(&legacy, |manifest| {
            manifest["kind"] = json!("replay_report");
        });
        let error = ExperimentArchive::verify(&legacy).unwrap_err();
        assert!(error.contains("版本 1 清单不能包含 kind"), "{error}");

        let missing_kind = root.join("missing-kind");
        archive.export(&missing_kind).unwrap();
        mutate_manifest(&missing_kind, |manifest| {
            manifest.as_object_mut().unwrap().remove("kind");
        });
        let error = ExperimentArchive::verify(&missing_kind).unwrap_err();
        assert!(error.contains("缺少有效的 kind"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn strict_verification_reports_missing_tampered_and_unsupported_axes() {
        let root = temp_dir("reproducible-strict-negatives");

        let unsupported_dir = root.join("unsupported");
        sample_reproducible_input(&root, true)
            .build()
            .unwrap()
            .export(&unsupported_dir)
            .unwrap();
        let report = ExperimentArchive::verify(&unsupported_dir).unwrap();
        assert!(report.integrity_ok(), "{report:?}");
        assert!(!report.ok());
        assert!(!report.reproducible_ok());
        assert!(!report.unsupported_axes.is_empty());
        let error = ExperimentArchive::verify_reproducible(&unsupported_dir).unwrap_err();
        assert!(error.contains("未支持轴引用"), "{error}");

        let complete = sample_reproducible_input(&root, false).build().unwrap();
        let missing_dir = root.join("missing");
        complete.export(&missing_dir).unwrap();
        fs::remove_file(missing_dir.join("report/report.md")).unwrap();
        let report = ExperimentArchive::verify(&missing_dir).unwrap();
        assert!(!report.ok());
        assert!(report.missing.contains(&"report/report.md".to_owned()));
        assert!(
            report.invalid.iter().any(|issue| {
                issue.path == MANIFEST_FILE && issue.detail.contains("缺少报告")
            })
        );
        assert!(ExperimentArchive::verify_reproducible(&missing_dir).is_err());

        let tampered_dir = root.join("tampered");
        complete.export(&tampered_dir).unwrap();
        fs::write(tampered_dir.join("audit/write-audit.jsonl"), b"changed").unwrap();
        let report = ExperimentArchive::verify(&tampered_dir).unwrap();
        assert!(!report.ok());
        assert!(
            report
                .tampered
                .iter()
                .any(|issue| issue.path == "audit/write-audit.jsonl")
        );
        assert!(
            report.invalid.iter().any(|issue| {
                issue.path == MANIFEST_FILE && issue.detail.contains("缺少审计")
            })
        );
        assert!(ExperimentArchive::verify_reproducible(&tampered_dir).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reports_missing_tampered_unexpected_and_axis_references() {
        let root = temp_dir("verify-issues");
        let archive = sample_archive(&root, true);
        let out = root.join("archive");
        archive.export(&out).unwrap();

        let report = ExperimentArchive::verify(&out).unwrap();
        assert!(report.integrity_ok(), "{report:?}");
        assert!(!report.ok(), "未支持轴引用必须使完整校验不通过");
        assert!(report.unsupported_axes.iter().any(|axis| {
            axis.owner == "kf_curve" && axis.reference == "cal_axis_x" && !axis.supported
        }));
        assert!(report.unsupported_axes.iter().any(|axis| {
            axis.owner == "map" && axis.reference == "cal_axis_y" && !axis.supported
        }));
        let reopened = ExperimentArchive::open(&out).unwrap();
        assert_eq!(reopened.unsupported_axes().count(), 2);

        let missing_root = root.join("missing");
        fs::rename(&out, &missing_root).unwrap();
        fs::remove_file(missing_root.join("report/report.md")).unwrap();
        let report = ExperimentArchive::verify(&missing_root).unwrap();
        assert!(!report.ok());
        assert!(report.missing.contains(&"report/report.md".to_owned()));
        let error = ExperimentArchive::open(&missing_root).unwrap_err();
        assert!(error.contains("report/report.md"), "{error}");

        let tampered_root = root.join("tampered");
        fs::rename(&missing_root, &tampered_root).unwrap();
        fs::write(tampered_root.join("report/report.md"), b"tampered").unwrap();
        let report = ExperimentArchive::verify(&tampered_root).unwrap();
        assert!(!report.ok());
        assert!(
            report
                .tampered
                .iter()
                .any(|issue| issue.path == "report/report.md"),
            "{report:?}"
        );

        fs::write(tampered_root.join("extra.txt"), b"extra").unwrap();
        let report = ExperimentArchive::verify(&tampered_root).unwrap();
        assert!(report.unexpected.contains(&"extra.txt".to_owned()));

        let diff_root = root.join("diff-mismatch");
        archive.export(&diff_root).unwrap();
        replace_entry(&diff_root, "cdfx/diff.json", b"{\"changes\":[]}");
        let report = ExperimentArchive::verify(&diff_root).unwrap();
        assert!(!report.ok());
        assert!(
            report
                .tampered
                .iter()
                .any(|issue| issue.path == "cdfx/diff.json" && issue.detail.contains("差异")),
            "{report:?}"
        );

        let manifest_root = root.join("manifest-mismatch");
        archive.export(&manifest_root).unwrap();
        mutate_manifest(&manifest_root, |manifest| {
            manifest["recordings"][0]["rows"] = json!(4);
        });
        let report = ExperimentArchive::verify(&manifest_root).unwrap();
        assert!(!report.ok());
        assert!(
            report
                .tampered
                .iter()
                .any(|issue| issue.path == "recordings/run.mf4" && issue.detail.contains("重开")),
            "{report:?}"
        );

        let future_root = root.join("future");
        archive.export(&future_root).unwrap();
        let manifest_path = future_root.join(MANIFEST_FILE);
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest["schema_version"] = json!(SCHEMA_VERSION + 1);
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let error = ExperimentArchive::verify(&future_root).unwrap_err();
        assert!(error.contains("高于当前支持版本"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn redacts_sensitive_metadata_and_credentials_without_touching_mf4() {
        let root = temp_dir("redact");
        let original = sample_archive(&root, false);
        let policy = Redaction::new().secret("s3cr3t");
        let redacted = original.redacted(&policy).unwrap();
        assert!(redacted.redacted);
        assert_eq!(
            original.info.vin.as_deref(),
            Some("VIN12345678901234"),
            "脱敏不能修改原归档"
        );

        let out = root.join("redacted");
        redacted.export(&out).unwrap();
        let report = ExperimentArchive::verify(&out).unwrap();
        assert!(report.ok(), "{report:?}");
        assert!(report.redacted);
        assert_eq!(report.info.vin.as_deref(), Some(REDACTED));
        assert_eq!(report.info.device_serial.as_deref(), Some(REDACTED));
        assert_eq!(report.info.operator.as_deref(), Some(REDACTED));
        assert_eq!(report.events, 2);
        assert_eq!(report.recordings[0].rows, 3);

        for path in walk_archive(&out) {
            let bytes = fs::read(out.join(&path)).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            for secret in ["VIN12345678901234", "SER-999", "tok123", "s3cr3t"] {
                assert!(!text.contains(secret), "{path} 仍包含 {secret}");
            }
        }
        let audit = String::from_utf8(
            redacted
                .file("audit/write-audit.jsonl")
                .unwrap()
                .bytes
                .clone(),
        )
        .unwrap();
        assert!(audit.contains(REDACTED));
        assert!(audit.contains("alice"), "非敏感字段应保留：{audit}");
        assert!(
            String::from_utf8(redacted.file("scripts/check.lua").unwrap().bytes.clone())
                .unwrap()
                .contains(REDACTED)
        );
        assert!(
            String::from_utf8(redacted.file("report/report.md").unwrap().bytes.clone())
                .unwrap()
                .contains(REDACTED)
        );

        let reader = Reader::open(&out.join("recordings/run.mf4")).unwrap();
        assert_eq!(reader.rows().unwrap().len(), 3);
        assert_eq!(redacted.cdfx(), original.cdfx());

        let second = root.join("redacted-again");
        original.export_redacted(&second, &policy).unwrap();
        assert_eq!(
            ExperimentArchive::open(&second)
                .unwrap()
                .info
                .vin
                .as_deref(),
            Some(REDACTED)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn redacts_report_text_and_structured_formats_without_leaking_escaped_values() {
        let mut archive = ExperimentArchive::new(sample_info()).unwrap();
        archive
            .add_report(
                "report.csv",
                b"track,note\n\"TRK-1\",\"prefix a\"\"b, tail\"\n".to_vec(),
            )
            .unwrap();
        archive
            .add_report(
                "report.json",
                br#"{"s3cr3t":"value","note":"keep s3cr3t"}"#.to_vec(),
            )
            .unwrap();

        let policy = Redaction::new().secret("s3cr3t").secret("a\"b");
        let redacted = archive.redacted(&policy).unwrap();

        let csv =
            String::from_utf8(redacted.file("report/report.csv").unwrap().bytes.clone()).unwrap();
        assert!(csv.contains(REDACTED), "{csv}");
        assert!(!csv.contains("a\"\"b"), "{csv}");
        assert!(!csv.contains("a\"b"), "{csv}");

        let json =
            String::from_utf8(redacted.file("report/report.json").unwrap().bytes.clone()).unwrap();
        assert!(json.contains(REDACTED), "{json}");
        assert!(!json.contains("s3cr3t"), "{json}");
    }

    #[test]
    fn rejects_report_formats_that_cannot_be_guaranteed_redacted() {
        let policy = Redaction::new().secret("s3cr3t");
        let cases: [(&str, Vec<u8>, &str); 6] = [
            ("report.png", b"\x89PNG\r\n\x1a\nsecret".to_vec(), "PNG"),
            ("report.pdf", b"%PDF-1.7\nsecret s3cr3t\n".to_vec(), "PDF"),
            ("report.html", b"<p>secret s3cr3t</p>".to_vec(), "标记格式"),
            (
                "report.svg",
                b"<svg><text>secret s3cr3t</text></svg>".to_vec(),
                "标记格式",
            ),
            ("report.docx", vec![0x50, 0x4b, 0x03, 0x04], "OOXML"),
            ("report.bin", vec![0, 1, 2], "二进制"),
        ];
        for (name, bytes, expected) in cases {
            let mut archive = ExperimentArchive::new(sample_info()).unwrap();
            archive.add_report(name, bytes).unwrap();
            let error = archive.redacted(&policy).unwrap_err();
            assert!(error.contains(&format!("report/{name}")), "{error}");
            assert!(error.contains(expected), "{error}");
            assert!(error.contains("无法保证"), "{error}");
        }

        let mut disguised = ExperimentArchive::new(sample_info()).unwrap();
        disguised
            .add_report("report.md", b"%PDF-1.7\nsecret s3cr3t\n".to_vec())
            .unwrap();
        let error = disguised.redacted(&policy).unwrap_err();
        assert!(error.contains("report/report.md"), "{error}");
        assert!(error.contains("PDF"), "{error}");

        let mut binary_text = ExperimentArchive::new(sample_info()).unwrap();
        binary_text
            .add_report("report.md", vec![0xff, 0xfe, 0xfd])
            .unwrap();
        let error = binary_text.redacted(&policy).unwrap_err();
        assert!(error.contains("UTF-8"), "{error}");
    }

    #[test]
    fn rejects_malformed_structured_reports_during_redaction() {
        let policy = Redaction::new().secret("s3cr3t");

        let mut csv = ExperimentArchive::new(sample_info()).unwrap();
        csv.add_report("report.csv", b"\"unterminated".to_vec())
            .unwrap();
        let error = csv.redacted(&policy).unwrap_err();
        assert!(error.contains("report/report.csv"), "{error}");
        assert!(error.contains("CSV"), "{error}");

        let mut json = ExperimentArchive::new(sample_info()).unwrap();
        json.add_report("report.json", b"{not-json".to_vec())
            .unwrap();
        let error = json.redacted(&policy).unwrap_err();
        assert!(error.contains("report/report.json"), "{error}");
        assert!(error.contains("JSON"), "{error}");
    }

    #[test]
    fn export_redacted_refuses_binary_report_without_creating_destination() {
        let root = temp_dir("redact-reject-export");
        let mut archive = ExperimentArchive::new(sample_info()).unwrap();
        archive
            .add_report("report.pdf", b"%PDF-1.7\nsecret s3cr3t\n".to_vec())
            .unwrap();
        let destination = root.join("redacted");
        let error = archive
            .export_redacted(&destination, &Redaction::new().secret("s3cr3t"))
            .unwrap_err();
        assert!(error.contains("report/report.pdf"), "{error}");
        assert!(error.contains("PDF"), "{error}");
        assert!(!destination.exists(), "拒绝脱敏时不应创建目标目录");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_bad_inputs_and_keeps_target_unchanged_on_failure() {
        assert!(ExperimentArchive::new(ExperimentInfo::new(" ", "怠速", "B-01")).is_err());
        assert!(
            ExperimentArchive::new(
                ExperimentInfo::new("车A", "怠速", "B-01").with_window(2_000, 1_000)
            )
            .is_err()
        );
        let root = temp_dir("invalid");
        let mut archive = ExperimentArchive::new(sample_info()).unwrap();
        assert!(archive.add_recording("run.mf4", Vec::new()).is_err());
        assert!(archive.add_recording("../run.mf4", vec![1]).is_err());
        assert!(archive.add_recording("/abs.mf4", vec![1]).is_err());
        assert!(archive.add_script("a.lua", b"x").is_ok());
        assert!(archive.add_script("a.lua", b"y").is_err());
        assert!(archive.add_dependency("../x.a2l", b"x").is_err());
        assert!(archive.add_event(ExperimentEvent::new(10, "ok")).is_ok());
        assert!(archive.add_event(ExperimentEvent::new(5, "back")).is_err());
        assert!(archive.add_axis_reference("", "x", false).is_err());
        assert!(archive.set_cdfx(Vec::new(), b"<x/>".to_vec()).is_err());

        let mut conflict = ExperimentArchive::new(sample_info()).unwrap();
        conflict
            .add_dependency("ecu.a2l", b"existing".to_vec())
            .unwrap();
        let conflicting_project = PortableProject::new(
            "schema_version = 1\na2l = \"dependencies/ecu.a2l\"\n",
            vec![PortableFile::new(
                "dependencies/ecu.a2l",
                DependencyKind::A2l,
                b"ASAP2\n".to_vec(),
            )],
        )
        .unwrap();
        assert!(conflict.add_project(&conflicting_project).is_err());
        assert!(conflict.file("project.toml").is_none());
        assert_eq!(conflict.files().len(), 1);

        let reserved_dependency = PortableProject::new(
            "schema_version = 1\na2l = \"report/ecu.a2l\"\n",
            vec![PortableFile::new(
                "report/ecu.a2l",
                DependencyKind::A2l,
                b"ASAP2\n".to_vec(),
            )],
        )
        .unwrap();
        let mut reserved = ExperimentArchive::new(sample_info()).unwrap();
        let error = reserved.add_project(&reserved_dependency).unwrap_err();
        assert!(error.contains("保留目录"), "{error}");
        assert!(reserved.file("project.toml").is_none());

        let mut bad = ExperimentArchive::new(sample_info()).unwrap();
        bad.add_recording("run.mf4", b"not mf4".to_vec()).unwrap();
        let bad_target = root.join("bad-out");
        let error = bad.export(&bad_target).unwrap_err();
        assert!(error.contains("MF4"), "{error}");
        assert!(!bad_target.exists());
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".openape-archive-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        let valid = sample_archive(&root, false);
        let non_empty = root.join("non-empty");
        fs::create_dir(&non_empty).unwrap();
        fs::write(non_empty.join("keep.txt"), b"keep").unwrap();
        assert!(valid.export(&non_empty).unwrap_err().contains("非空"));
        assert_eq!(fs::read(non_empty.join("keep.txt")).unwrap(), b"keep");

        let missing_ref = PortableProject::new(
            "schema_version = 1\na2l = \"dependencies/missing.a2l\"\n",
            vec![],
        )
        .unwrap();
        let mut broken = ExperimentArchive::new(sample_info()).unwrap();
        broken.add_project(&missing_ref).unwrap();
        let error = broken.export(&root.join("broken-project")).unwrap_err();
        assert!(error.contains("工程依赖"), "{error}");
        assert!(!root.join("broken-project").exists());

        let empty = root.join("empty-target");
        fs::create_dir(&empty).unwrap();
        valid.export(&empty).unwrap();
        assert!(ExperimentArchive::verify(&empty).unwrap().ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_manifest_role_path_and_kind_mismatches() {
        let root = temp_dir("manifest-role");
        let archive = sample_archive(&root, false);

        let role_root = root.join("role-mismatch");
        archive.export(&role_root).unwrap();
        mutate_manifest(&role_root, |manifest| {
            let entry = manifest["entries"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|entry| entry["path"].as_str() == Some("report/report.md"))
                .unwrap();
            entry["role"] = json!("dependency");
            entry["kind"] = json!("a2l");
        });
        let report = ExperimentArchive::verify(&role_root).unwrap();
        assert!(!report.ok());
        assert!(report.invalid.iter().any(|issue| {
            issue.path == MANIFEST_FILE
                && issue.detail.contains("report/report.md")
                && issue.detail.contains("保留目录")
        }));
        assert!(ExperimentArchive::open(&role_root).is_err());

        let path_root = root.join("fixed-path-mismatch");
        archive.export(&path_root).unwrap();
        mutate_manifest(&path_root, |manifest| {
            let entry = manifest["entries"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|entry| entry["path"].as_str() == Some(CDFX_BEFORE_PATH))
                .unwrap();
            entry["path"] = json!("cdfx/old.cdfx");
        });
        let report = ExperimentArchive::verify(&path_root).unwrap();
        assert!(!report.ok());
        assert!(report.invalid.iter().any(|issue| {
            issue.path == MANIFEST_FILE && issue.detail.contains("CDFX 前文件路径必须为")
        }));
        assert!(ExperimentArchive::open(&path_root).is_err());

        let kind_root = root.join("kind-mismatch");
        archive.export(&kind_root).unwrap();
        mutate_manifest(&kind_root, |manifest| {
            let entry = manifest["entries"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|entry| entry["path"].as_str() == Some("report/report.md"))
                .unwrap();
            entry["kind"] = json!("a2l");
        });
        let report = ExperimentArchive::verify(&kind_root).unwrap();
        assert!(!report.ok());
        assert!(report.invalid.iter().any(|issue| {
            issue.path == MANIFEST_FILE
                && issue.detail.contains("report/report.md")
                && issue.detail.contains("不能声明依赖类型")
        }));
        assert!(ExperimentArchive::open(&kind_root).is_err());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reports_checksum_event_cdfx_size_and_manifest_failures() {
        let root = temp_dir("verify-negatives");
        let archive = sample_archive(&root, false);

        let checksum_root = root.join("checksum");
        archive.export(&checksum_root).unwrap();
        let mut sums = read_sums(&checksum_root);
        sums.insert("report/report.md".to_owned(), "0".repeat(64));
        write_sums(&checksum_root, &sums);
        let report = ExperimentArchive::verify(&checksum_root).unwrap();
        assert!(!report.ok());
        assert!(report.tampered.iter().any(|issue| {
            issue.path == CHECKSUM_FILE && issue.detail.contains("report/report.md")
        }));
        assert!(ExperimentArchive::open(&checksum_root).is_err());

        let missing_sums_root = root.join("missing-sums");
        archive.export(&missing_sums_root).unwrap();
        fs::remove_file(missing_sums_root.join(CHECKSUM_FILE)).unwrap();
        let report = ExperimentArchive::verify(&missing_sums_root).unwrap();
        assert!(!report.ok());
        assert!(report.missing.contains(&CHECKSUM_FILE.to_owned()));
        assert!(ExperimentArchive::open(&missing_sums_root).is_err());

        let events_root = root.join("events");
        archive.export(&events_root).unwrap();
        replace_entry(&events_root, EVENTS_PATH, b"not-json");
        let report = ExperimentArchive::verify(&events_root).unwrap();
        assert!(!report.ok());
        assert!(report.invalid.iter().any(|issue| {
            issue.path == EVENTS_PATH && issue.detail.contains("事件 JSON 无效")
        }));
        assert!(ExperimentArchive::open(&events_root).is_err());

        let mf4_root = root.join("mf4");
        archive.export(&mf4_root).unwrap();
        replace_entry(&mf4_root, "recordings/run.mf4", b"not-mf4");
        let report = ExperimentArchive::verify(&mf4_root).unwrap();
        assert!(!report.ok());
        assert!(report.tampered.iter().any(|issue| {
            issue.path == "recordings/run.mf4" && issue.detail.contains("MF4 无法重开")
        }));
        assert!(ExperimentArchive::open(&mf4_root).is_err());

        let cdfx_root = root.join("partial-cdfx");
        archive.export(&cdfx_root).unwrap();
        fs::remove_file(cdfx_root.join(CDFX_AFTER_PATH)).unwrap();
        let report = ExperimentArchive::verify(&cdfx_root).unwrap();
        assert!(!report.ok());
        assert!(report.missing.contains(&CDFX_AFTER_PATH.to_owned()));
        assert_eq!(report.cdfx_changes, 0);
        assert!(ExperimentArchive::open(&cdfx_root).is_err());

        let size_root = root.join("declared-size");
        archive.export(&size_root).unwrap();
        mutate_manifest(&size_root, |manifest| {
            manifest["entries"][0]["size"] = json!(MAX_ARCHIVE_BYTES + 1);
        });
        let report = ExperimentArchive::verify(&size_root).unwrap();
        assert!(!report.ok());
        assert!(report.invalid.iter().any(|issue| {
            issue.path == MANIFEST_FILE
                && issue.detail.contains("归档声明总大小")
                && issue.detail.contains("超过上限")
        }));
        assert!(ExperimentArchive::open(&size_root).is_err());

        let missing_manifest_root = root.join("missing-manifest");
        archive.export(&missing_manifest_root).unwrap();
        fs::remove_file(missing_manifest_root.join(MANIFEST_FILE)).unwrap();
        let error = ExperimentArchive::verify(&missing_manifest_root).unwrap_err();
        assert!(error.contains("缺少 manifest.json"), "{error}");
        assert!(ExperimentArchive::open(&missing_manifest_root).is_err());

        let corrupt_manifest_root = root.join("corrupt-manifest");
        archive.export(&corrupt_manifest_root).unwrap();
        fs::write(corrupt_manifest_root.join(MANIFEST_FILE), b"{").unwrap();
        let error = ExperimentArchive::verify(&corrupt_manifest_root).unwrap_err();
        assert!(error.contains("JSON 无效"), "{error}");
        assert!(ExperimentArchive::open(&corrupt_manifest_root).is_err());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cdfx_diff_and_axis_scan_cover_structural_and_namespaced_changes() {
        let before = sample_cdfx("6500", false);
        let after = before.replace("<UNIT-DISPLAY-NAME>rpm", "<UNIT-DISPLAY-NAME>Nm");
        assert_ne!(before, after);
        let diff = CdfxDiff::compute(before.as_bytes(), after.as_bytes());
        assert!(!diff.changes.is_empty());
        assert!(diff.changes.iter().any(|change| {
            change
                .before
                .as_deref()
                .is_some_and(|line| line.contains("<UNIT-DISPLAY-NAME>rpm"))
                && change
                    .after
                    .as_deref()
                    .is_some_and(|line| line.contains("<UNIT-DISPLAY-NAME>Nm"))
        }));

        let xml = concat!(
            "<MSRSW xmlns:cdfx='urn:test'><SW-SYSTEMS><SW-SYSTEM><SW-INSTANCE-SPEC><SW-INSTANCE>",
            "<SHORT-NAME>kf_curve</SHORT-NAME>",
            "<!-- <SW-AXIS-CONTS><SW-INSTANCE-REF>comment</SW-INSTANCE-REF></SW-AXIS-CONTS> -->",
            "<SW-AXIS-CONTS-EXT><SW-INSTANCE-REF>extension</SW-INSTANCE-REF></SW-AXIS-CONTS-EXT>",
            "<cdfx:SW-AXIS-CONTS><cdfx:SW-INSTANCE-REF>cal_axis_x</cdfx:SW-INSTANCE-REF></cdfx:SW-AXIS-CONTS>",
            "</SW-INSTANCE></SW-INSTANCE-SPEC></SW-SYSTEM></SW-SYSTEMS></MSRSW>"
        );
        assert_eq!(
            scan_axis_references(xml.as_bytes()).expect("合法 XML"),
            vec![AxisReference::unsupported("kf_curve", "cal_axis_x")]
        );

        assert!(scan_axis_references(b"<SW-AXIS-CONTS>").is_err());
        let empty = concat!(
            "<MSRSW><SW-INSTANCE><SHORT-NAME>map</SHORT-NAME>",
            "<SW-AXIS-CONTS><SW-INSTANCE-REF/></SW-AXIS-CONTS>",
            "</SW-INSTANCE></MSRSW>"
        );
        assert_eq!(
            scan_axis_references(empty.as_bytes()).expect("合法 XML"),
            vec![AxisReference::unsupported("map", "<未填写引用>")]
        );
    }

    #[test]
    fn cdfx_diff_tracks_symbols_and_axis_references() {
        let before = sample_cdfx("6500", false);
        let after = sample_cdfx("6600", true);
        let diff = CdfxDiff::compute(before.as_bytes(), after.as_bytes());
        assert_eq!(
            diff,
            CdfxDiff {
                changes: vec![CdfxChange {
                    symbol: "n_max".into(),
                    before: Some("6500".into()),
                    after: Some("6600".into()),
                }]
            }
        );
        assert_eq!(
            scan_axis_references(after.as_bytes()).expect("合法 XML"),
            vec![AxisReference::unsupported("kf_curve", "cal_axis_x")]
        );
        assert!(
            scan_axis_references(before.as_bytes())
                .expect("合法 XML")
                .is_empty()
        );

        let fallback = CdfxDiff::compute(b"a\nb\n", b"a\nc\n");
        assert_eq!(
            fallback.changes,
            vec![CdfxChange {
                symbol: "line 2".into(),
                before: Some("b".into()),
                after: Some("c".into()),
            }]
        );
        assert_eq!(CdfxDiff::compute(b"a\n", b"a\n").changes, vec![]);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_inside_archive() {
        use std::os::unix::fs::symlink;
        let root = temp_dir("symlink");
        let archive = sample_archive(&root, false);
        let out = root.join("archive");
        archive.export(&out).unwrap();
        let outside = root.join("outside.txt");
        fs::write(&outside, b"outside").unwrap();
        symlink(&outside, out.join("link.txt")).unwrap();
        let report = ExperimentArchive::verify(&out).unwrap();
        assert!(!report.ok());
        assert!(report.invalid.iter().any(|issue| issue.path == "link.txt"));
        assert!(ExperimentArchive::open(&out).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
