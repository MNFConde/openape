//! 完整试验归档的严格输入、构建与可复现核验。
//!
//! 轻量回放报告与可复现实验共享底层归档目录格式，但可复现实验必须通过
//! [`ReproducibleExperimentInput`] 显式提交所有必选材料，并在导出和重开时
//! 重新核对类别与完整性。

use super::{
    AxisReference, BoxResult, ExperimentArchive, ExperimentEvent, ExperimentInfo, MANIFEST_FILE,
    Role, Verification, VerificationIssue, read_archive,
};
use crate::portable::PortableProject;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// 归档类别。旧版 v1 清单没有该字段，读取时按回放轻量报告处理。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveKind {
    /// 供离线查看的回放轻量报告，不承诺包含全部复现材料。
    #[default]
    ReplayReport,
    /// 包含身份、录制、事件、CDFX、工程依赖、脚本、审计与报告的完整实验。
    ReproducibleExperiment,
}

impl ArchiveKind {
    /// 清单中的稳定名称。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReplayReport => "replay_report",
            Self::ReproducibleExperiment => "reproducible_experiment",
        }
    }
}

/// 完整试验输入中的一份具名载荷。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperimentArtifact {
    /// 角色目录内文件名；也可显式携带对应角色目录前缀。
    pub name: String,
    /// 原始文件字节。
    pub bytes: Vec<u8>,
}

impl ExperimentArtifact {
    /// 构造具名载荷。
    pub fn new(name: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            bytes: bytes.into(),
        }
    }
}

/// 完整可复现实验的严格输入。
///
/// 构建和导出都会检查：试验编号与起止时间完整、版本清单非空且值不为空、
/// 至少包含一份 MF4、一个事件、前后 CDFX（差异自动计算）、一个工程配置
/// 与至少一份工程依赖，以及脚本、审计和报告。录制内容在导出时由 MF4
/// 独立读端校验，CDFX 在构建时解析并扫描轴引用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReproducibleExperimentInput {
    /// 试验身份、批次、时间窗和版本信息。
    pub info: ExperimentInfo,
    /// MF4 录制集合，文件名落在 `recordings/` 下。
    pub recordings: Vec<ExperimentArtifact>,
    /// 时间轴事件，时间不得倒退。
    pub events: Vec<ExperimentEvent>,
    /// 变化前 CDFX 原始字节。
    pub cdfx_before: Vec<u8>,
    /// 变化后 CDFX 原始字节。
    pub cdfx_after: Vec<u8>,
    /// 完整便携工程，内嵌依赖会作为工程依赖归档。
    pub project: PortableProject,
    /// 工程内嵌依赖之外的附加依赖，文件名按 `dependencies/` 处理。
    pub dependencies: Vec<ExperimentArtifact>,
    /// 脚本源文件，文件名落在 `scripts/` 下。
    pub scripts: Vec<ExperimentArtifact>,
    /// 写入审计文件，文件名落在 `audit/` 下。
    pub audits: Vec<ExperimentArtifact>,
    /// 试验报告文件，文件名落在 `report/` 下。
    pub reports: Vec<ExperimentArtifact>,
    /// 调用方显式声明的轴引用；CDFX 扫描结果会自动合并。
    pub axis_references: Vec<AxisReference>,
}

impl ReproducibleExperimentInput {
    /// 严格构建可复现实验归档。
    pub fn build(self) -> Result<ExperimentArchive, String> {
        ExperimentArchive::from_reproducible(self)
    }
}

impl ExperimentArchive {
    /// 从完整输入严格构建可复现实验归档。
    ///
    /// 输入缺项、路径冲突、事件倒退、CDFX 无效或工程依赖不一致时返回错误。
    /// 未支持的轴引用仍会归档并明确报告，但不会通过可复现核验。
    pub fn from_reproducible(input: ReproducibleExperimentInput) -> Result<Self, String> {
        build(input)
    }

    /// 严格核验目录是可复现实验。
    ///
    /// 与 [`ExperimentArchive::verify`] 不同，轻量回放报告、缺少必选材料、
    /// 篡改、未声明文件或未支持轴引用都会使该入口返回错误。需要结构化报告时
    /// 使用 `verify` 并检查 [`Verification::reproducible_ok`]。
    pub fn verify_reproducible(dir: &Path) -> Result<Verification, String> {
        let (_, verification) = read_archive(dir)?;
        if verification.reproducible_ok() {
            Ok(verification)
        } else {
            Err(reproducible_failure(&verification))
        }
    }
}

pub(super) fn ensure_complete(archive: &ExperimentArchive) -> BoxResult<()> {
    let issues = completeness_issues(archive);
    if issues.is_empty() {
        return Ok(());
    }
    let details = issues
        .into_iter()
        .map(|issue| issue.detail)
        .collect::<Vec<_>>()
        .join("；");
    Err(format!("可复现试验归档不完整：{details}"))
}

pub(super) fn completeness_issues(archive: &ExperimentArchive) -> Vec<VerificationIssue> {
    if archive.kind != ArchiveKind::ReproducibleExperiment {
        return Vec::new();
    }
    let mut issues = Vec::new();

    if archive.info.experiment_id.trim().is_empty() {
        push_completeness_issue(&mut issues, "缺少试验编号");
    }
    if archive.info.started_at_unix_ms == 0 {
        push_completeness_issue(&mut issues, "缺少试验开始时间");
    }
    if archive.info.finished_at_unix_ms == 0 {
        push_completeness_issue(&mut issues, "缺少试验结束时间");
    }
    if archive.info.versions.is_empty() {
        push_completeness_issue(&mut issues, "缺少版本信息");
    } else if archive
        .info
        .versions
        .iter()
        .any(|(name, version)| name.trim().is_empty() || version.trim().is_empty())
    {
        push_completeness_issue(&mut issues, "版本信息存在空值");
    }

    let has_role = |role| archive.files.iter().any(|file| file.role == role);
    if !has_role(Role::Recording) {
        push_completeness_issue(&mut issues, "缺少 MF4 录制");
    }
    if !has_role(Role::Dependency) {
        push_completeness_issue(&mut issues, "缺少工程依赖");
    }
    if !has_role(Role::Project) {
        push_completeness_issue(&mut issues, "缺少工程配置");
    }
    if !has_role(Role::Script) {
        push_completeness_issue(&mut issues, "缺少脚本");
    }
    if !has_role(Role::Audit) {
        push_completeness_issue(&mut issues, "缺少审计");
    }
    if !has_role(Role::Report) {
        push_completeness_issue(&mut issues, "缺少报告");
    }
    if archive.events.is_empty() {
        push_completeness_issue(&mut issues, "缺少时间轴事件");
    }
    if archive.cdfx.is_none() {
        push_completeness_issue(&mut issues, "缺少完整的前后 CDFX 与差异");
    }
    issues
}

fn push_completeness_issue(issues: &mut Vec<VerificationIssue>, detail: &str) {
    issues.push(VerificationIssue {
        path: MANIFEST_FILE.to_owned(),
        detail: detail.to_owned(),
    });
}

fn build(input: ReproducibleExperimentInput) -> Result<ExperimentArchive, String> {
    let ReproducibleExperimentInput {
        info,
        recordings,
        events,
        cdfx_before,
        cdfx_after,
        project,
        dependencies,
        scripts,
        audits,
        reports,
        axis_references,
    } = input;

    let mut archive = ExperimentArchive::new(info)?;
    archive.kind = ArchiveKind::ReproducibleExperiment;
    archive.set_cdfx(cdfx_before, cdfx_after)?;
    for recording in recordings {
        archive.add_recording(recording.name, recording.bytes)?;
    }
    for event in events {
        archive.add_event(event)?;
    }
    archive.add_project(&project)?;
    for dependency in dependencies {
        archive.add_dependency(dependency.name, dependency.bytes)?;
    }
    for script in scripts {
        archive.add_script(script.name, script.bytes)?;
    }
    for audit in audits {
        archive.add_audit(audit.name, audit.bytes)?;
    }
    for report in reports {
        archive.add_report(report.name, report.bytes)?;
    }
    for reference in axis_references {
        archive.add_axis_reference(reference.owner, reference.reference, reference.supported)?;
    }
    archive.validate()?;
    Ok(archive)
}

fn reproducible_failure(verification: &Verification) -> String {
    let mut details = Vec::new();
    if verification.kind != ArchiveKind::ReproducibleExperiment {
        details.push(format!(
            "清单类别为 {}，不是可复现实验",
            verification.kind.as_str()
        ));
    }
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
    for axis in &verification.unsupported_axes {
        details.push(format!("未支持轴引用 {} -> {}", axis.owner, axis.reference));
    }
    format!("可复现试验归档校验失败：{}", details.join("；"))
}
