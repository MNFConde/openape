//! 已选描述文件的内存探测与交叉校验。
//!
//! 本模块只消费界面冻结的 ELF/A2L 字节，不接受路径，也不重新打开文件。
//! MCP 回执只含计数、固定分类与大小；不输出符号、自由文本、路径、
//! 原始值或解析器错误。人工界面保留自己的快照与审批上下文。

use crate::{
    assist_read::{OutputFlags, encode},
    portable::{DependencyKind, PortableProject, sha256_hex},
};
use openape_cal_core::{Notice, NoticeSeverity, VariableTree};
use serde::Serialize;
use std::{fmt, path::Path};

/// 能力清单中的稳定标识。
pub const CAPABILITY: &str = "project.descriptor_probe";

/// 已冻结的一份描述文件；不保存任何来源路径。
#[derive(Clone, PartialEq, Eq)]
pub struct DescriptorFile {
    kind: DependencyKind,
    bytes: Vec<u8>,
    sha256: String,
}

impl fmt::Debug for DescriptorFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DescriptorFile")
            .field("kind", &self.kind.as_str())
            .field("bytes", &self.bytes.len())
            .field("sha256", &self.sha256)
            .finish()
    }
}

impl DescriptorFile {
    /// 构造一份严格有界的 ELF 或 A2L 内存输入。
    pub fn new(kind: DependencyKind, bytes: Vec<u8>) -> Result<Self, String> {
        if !matches!(kind, DependencyKind::A2l | DependencyKind::Elf) {
            return Err("descriptor_kind_invalid".into());
        }
        if bytes.is_empty() {
            return Err("descriptor_empty".into());
        }
        if bytes.len() as u64 > kind.max_bytes() {
            return Err("descriptor_too_large".into());
        }
        let sha256 = sha256_hex(&bytes);
        Ok(Self {
            kind,
            bytes,
            sha256,
        })
    }

    /// 文件类别。
    pub fn kind(&self) -> DependencyKind {
        self.kind
    }

    /// 字节数。
    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    /// 冻结内容的 SHA-256。
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    fn validate(&self) -> Result<(), String> {
        if !matches!(self.kind, DependencyKind::A2l | DependencyKind::Elf) {
            return Err("descriptor_kind_invalid".into());
        }
        if self.bytes.is_empty() || self.bytes.len() as u64 > self.kind.max_bytes() {
            return Err("descriptor_size_invalid".into());
        }
        if self.sha256 != sha256_hex(&self.bytes) {
            return Err("descriptor_digest_mismatch".into());
        }
        Ok(())
    }
}

/// 人工界面冻结、供审批后只读探测的描述文件集合。
#[derive(Clone, PartialEq, Eq)]
pub struct DescriptorProbeInput {
    files: Vec<DescriptorFile>,
}

impl fmt::Debug for DescriptorProbeInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DescriptorProbeInput")
            .field("files", &self.files)
            .finish()
    }
}

impl DescriptorProbeInput {
    /// 由内存文件构造快照；排序固定且每类至多一份。
    pub fn new(mut files: Vec<DescriptorFile>) -> Result<Self, String> {
        files.sort_by_key(|file| file.kind.as_str());
        let input = Self { files };
        input.validate()?;
        Ok(input)
    }

    /// 从已校验的便携工程中只提取 ELF/A2L 字节并丢弃包内路径。
    pub fn from_package(project: PortableProject) -> Result<Self, String> {
        let files = project
            .files
            .into_iter()
            .filter(|file| matches!(file.kind, DependencyKind::A2l | DependencyKind::Elf))
            .map(|file| DescriptorFile::new(file.kind, file.bytes))
            .collect::<Result<Vec<_>, _>>()?;
        Self::new(files)
    }

    /// 快照必须至少包含一份且不含重复类别，所有摘要与大小在解析前复核。
    pub(crate) fn elf_bytes(&self) -> Option<&[u8]> {
        self.files
            .iter()
            .find(|file| file.kind == DependencyKind::Elf)
            .map(|file| file.bytes.as_slice())
    }
    /// 复核文件类型与摘要。
    pub fn validate(&self) -> Result<(), String> {
        if self.files.is_empty() || self.files.len() > 2 {
            return Err("descriptor_snapshot_invalid".into());
        }
        let mut a2l = false;
        let mut elf = false;
        for file in &self.files {
            file.validate()?;
            let slot = match file.kind {
                DependencyKind::A2l => &mut a2l,
                DependencyKind::Elf => &mut elf,
                DependencyKind::Dbc => return Err("descriptor_kind_invalid".into()),
            };
            if *slot {
                return Err("descriptor_duplicate_kind".into());
            }
            *slot = true;
        }
        Ok(())
    }

    /// 已冻结文件，不含任何路径。
    pub fn files(&self) -> &[DescriptorFile] {
        &self.files
    }
}

/// 界面显式选择当前工程目录和配置后调用；只在此处读取被引用的依赖并立即冻结。
pub fn prepare_descriptor_probe_input(
    config: &str,
    base_dir: &Path,
) -> Result<DescriptorProbeInput, String> {
    if !base_dir.is_absolute() {
        return Err("descriptor_directory_invalid".into());
    }
    let package = PortableProject::pack_config(config, base_dir)
        .map_err(|_| "descriptor_read_failed".to_owned())?;
    DescriptorProbeInput::from_package(package).map_err(|_| "descriptor_sources_missing".to_owned())
}

#[derive(Serialize, Default)]
struct VariableCounts {
    total: usize,
    scalar: usize,
    array: usize,
    with_role: usize,
    without_role: usize,
    with_semantics: usize,
    without_semantics: usize,
}

#[derive(Serialize, Default)]
struct NoteCounts {
    total: usize,
    info: usize,
    warning: usize,
}

#[derive(Serialize)]
struct PublicSource {
    index: usize,
    kind: &'static str,
    bytes: usize,
    variables: VariableCounts,
    notes: NoteCounts,
}

#[derive(Serialize)]
struct PublicCrossCheck {
    consistent: bool,
    conflicts_total: usize,
    address_conflicts: usize,
    elem_conflicts: usize,
    dims_conflicts: usize,
    only_in_elf: usize,
    only_in_a2l: usize,
}

#[derive(Serialize)]
struct MissingMetadata {
    variables_missing_role: usize,
    variables_missing_semantics: usize,
    notes_total: usize,
    info_notes: usize,
    warning_notes: usize,
}

#[derive(Serialize)]
struct ProbeData {
    read_only: bool,
    sources: Vec<PublicSource>,
    cross_check: Option<PublicCrossCheck>,
    missing_metadata: MissingMetadata,
}

fn count_variables(tree: &VariableTree) -> VariableCounts {
    let mut counts = VariableCounts::default();
    for variable in tree.iter() {
        counts.total = counts.total.saturating_add(1);
        if variable.dims().is_empty() {
            counts.scalar = counts.scalar.saturating_add(1);
        } else {
            counts.array = counts.array.saturating_add(1);
        }
        if variable.role().is_some() {
            counts.with_role = counts.with_role.saturating_add(1);
        } else {
            counts.without_role = counts.without_role.saturating_add(1);
        }
        if variable.semantics().is_empty() {
            counts.without_semantics = counts.without_semantics.saturating_add(1);
        } else {
            counts.with_semantics = counts.with_semantics.saturating_add(1);
        }
    }
    counts
}

fn count_notes(notes: &[Notice]) -> NoteCounts {
    let mut counts = NoteCounts {
        total: notes.len(),
        ..NoteCounts::default()
    };
    for note in notes {
        match note.severity() {
            NoticeSeverity::Info => counts.info = counts.info.saturating_add(1),
            NoticeSeverity::Warning => counts.warning = counts.warning.saturating_add(1),
        }
    }
    counts
}

/// 只读探测已冻结的 ELF/A2L 字节并返回纯计数、固定分类的稳定 JSON。
pub fn probe_descriptors(input: &DescriptorProbeInput) -> Result<String, String> {
    input.validate()?;
    let mut sources = Vec::new();
    let mut missing_role = 0usize;
    let mut missing_semantics = 0usize;
    let mut notes_total = 0usize;
    let mut info_notes = 0usize;
    let mut warning_notes = 0usize;
    let mut elf_tree = None;
    let mut a2l_tree = None;

    for (offset, file) in input.files.iter().enumerate() {
        let index = offset + 1;
        let (tree, source_notes) = match file.kind {
            DependencyKind::Elf => {
                let parsed = openape_format_elf::load_bytes(&file.bytes)
                    .map_err(|_| "descriptor_elf_failed".to_owned())?;
                parsed
                    .to_ir()
                    .map_err(|_| "descriptor_elf_failed".to_owned())?
            }
            DependencyKind::A2l => {
                let text = std::str::from_utf8(&file.bytes)
                    .map_err(|_| "descriptor_a2l_failed".to_owned())?;
                let parsed = openape_format_a2l::load_str(text, None)
                    .map_err(|_| "descriptor_a2l_failed".to_owned())?;
                (parsed.tree().clone(), parsed.notes().to_vec())
            }
            DependencyKind::Dbc => return Err("descriptor_kind_invalid".into()),
        };
        let variables = count_variables(&tree);
        let notes = count_notes(&source_notes);
        missing_role = missing_role.saturating_add(variables.without_role);
        missing_semantics = missing_semantics.saturating_add(variables.without_semantics);
        notes_total = notes_total.saturating_add(notes.total);
        info_notes = info_notes.saturating_add(notes.info);
        warning_notes = warning_notes.saturating_add(notes.warning);
        sources.push(PublicSource {
            index,
            kind: file.kind.as_str(),
            bytes: file.bytes.len(),
            variables,
            notes,
        });
        match file.kind {
            DependencyKind::Elf => elf_tree = Some(tree),
            DependencyKind::A2l => a2l_tree = Some(tree),
            DependencyKind::Dbc => unreachable!(),
        }
    }

    let cross_check = match (&elf_tree, &a2l_tree) {
        (Some(elf), Some(a2l)) => {
            let report = openape_assembly::cross_check(elf, a2l);
            let mut address_conflicts = 0usize;
            let mut elem_conflicts = 0usize;
            let mut dims_conflicts = 0usize;
            for conflict in report.conflicts() {
                match conflict.field() {
                    openape_assembly::Field::Address => {
                        address_conflicts = address_conflicts.saturating_add(1)
                    }
                    openape_assembly::Field::Elem => {
                        elem_conflicts = elem_conflicts.saturating_add(1)
                    }
                    openape_assembly::Field::Dims => {
                        dims_conflicts = dims_conflicts.saturating_add(1)
                    }
                }
            }
            Some(PublicCrossCheck {
                consistent: report.is_consistent(),
                conflicts_total: report.conflicts().len(),
                address_conflicts,
                elem_conflicts,
                dims_conflicts,
                only_in_elf: report.only_in_elf().len(),
                only_in_a2l: report.only_in_a2l().len(),
            })
        }
        _ => None,
    };

    encode(
        CAPABILITY,
        OutputFlags::default(),
        ProbeData {
            read_only: true,
            sources,
            cross_check,
            missing_metadata: MissingMetadata {
                variables_missing_role: missing_role,
                variables_missing_semantics: missing_semantics,
                notes_total,
                info_notes,
                warning_notes,
            },
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_input() -> DescriptorProbeInput {
        DescriptorProbeInput::new(vec![
            DescriptorFile::new(
                DependencyKind::A2l,
                include_bytes!("../../../fixtures/a2l/elf-export-golden.a2l").to_vec(),
            )
            .expect("A2L fixture"),
            DescriptorFile::new(
                DependencyKind::Elf,
                include_bytes!("../../../fixtures/elf/test.elf").to_vec(),
            )
            .expect("ELF fixture"),
        ])
        .expect("fixture snapshot")
    }

    #[test]
    fn descriptor_probe_is_read_only_bounded_and_hides_paths() {
        let text = probe_descriptors(&fixture_input()).expect("probe");
        let value: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["capability"], CAPABILITY);
        assert_eq!(value["data"]["read_only"], true);
        let sources = value["data"]["sources"].as_array().expect("sources");
        assert_eq!(sources.len(), 2);
        for source in sources {
            let mut keys = source
                .as_object()
                .expect("源对象")
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>();
            keys.sort_unstable();
            assert_eq!(keys, ["bytes", "index", "kind", "notes", "variables"]);
            assert!(matches!(source["kind"].as_str(), Some("a2l" | "elf")));
            assert!(source["bytes"].is_u64());
        }
        assert_eq!(value["data"]["cross_check"]["consistent"], true);
        let conflicts = &value["data"]["cross_check"];
        assert!(conflicts.get("conflicts").is_none());
        assert!(conflicts.get("symbol").is_none());
        assert!(conflicts.get("elf").is_none());
        assert!(conflicts.get("a2l").is_none());
        assert!(value["data"]["missing_metadata"].get("notes").is_none());
        assert!(!text.contains("fixtures"));
        assert!(!text.contains("elf-export-golden"));
        assert!(!text.contains("test.elf"));
        assert!(!text.contains("obs_ptr"));
    }

    #[test]
    fn descriptor_probe_maps_parser_failures_to_fixed_codes() {
        let elf = DescriptorProbeInput::new(vec![
            DescriptorFile::new(DependencyKind::Elf, b"BADBAD".to_vec()).expect("ELF 边界"),
        ])
        .expect("ELF 快照");
        assert_eq!(
            probe_descriptors(&elf).expect_err("损坏 ELF 必须失败"),
            "descriptor_elf_failed"
        );
        let a2l = DescriptorProbeInput::new(vec![
            DescriptorFile::new(DependencyKind::A2l, vec![0xff]).expect("A2L 边界"),
        ])
        .expect("A2L 快照");
        assert_eq!(
            probe_descriptors(&a2l).expect_err("非法 A2L 必须失败"),
            "descriptor_a2l_failed"
        );
    }

    #[test]
    fn descriptor_probe_input_rejects_empty_duplicate_and_non_descriptor_sources() {
        assert!(DescriptorProbeInput::new(Vec::new()).is_err());
        let a2l =
            DescriptorFile::new(DependencyKind::A2l, b"ASAP2_VERSION 1 0\n".to_vec()).expect("A2L");
        assert!(DescriptorProbeInput::new(vec![a2l.clone(), a2l]).is_err());
        assert!(DescriptorFile::new(DependencyKind::Dbc, b"VERSION \"\"\n".to_vec()).is_err());
    }
}
