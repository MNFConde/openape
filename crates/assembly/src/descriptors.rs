//! 描述文件装配：把 ELF 与 A2L 读成一份变量树，并给出给界面的清单。
//!
//! 清单与树必须出自同一次解析：分开解析会让"界面显示的地址"与"实际写入的
//! 地址"有机会不一致——那是写坏 ECU 的经典路径。所以两者一起返回。
//!
//! 读不动的文件不阻断启动：记一条提示，让上层把"未加载"与"加载了但没变量"
//! 分开表达。

use std::path::Path;

use openape_cal_core::adapter::{Capability, CapabilitySet, SourceDescriptor, SourceId};
use openape_cal_core::{SourceMode, VariableTree};
use openape_proto as proto;

/// 描述文件来源标识。持久配置按它引用来源，一经发布不改名。
pub mod sources {
    /// ELF：地址、元素类型与维度（D-13 按 raw 对待）。
    pub const ELF: &str = "elf";
    /// A2L：换算、量程与观测量语义。
    pub const A2L: &str = "a2l";
}

/// 描述文件来源的能力声明。
///
/// ELF 只给地址与类型，写得了内存但没有物理值语义；A2L 另给换算与量程，
/// 所以它多一项"解析值"。两者都能写——写入的长度与元素类型都从变量树取。
pub fn sources() -> Vec<SourceDescriptor> {
    vec![
        SourceDescriptor::new(
            SourceId::constant(sources::ELF),
            "ELF 符号表",
            CapabilitySet::of([Capability::Write]),
        ),
        SourceDescriptor::new(
            SourceId::constant(sources::A2L),
            "A2L 描述文件",
            CapabilitySet::of([Capability::SignalValues, Capability::Write]),
        ),
    ]
}

/// 加载出来的描述信息。
#[derive(Debug, Clone)]
pub struct LoadedVariables {
    /// 同一份输入解析出的工程语义。
    pub project: crate::project::Project,
    /// 所有指定来源均已解析且无结构冲突，允许替换当前工程。
    pub valid: bool,
    /// 给界面的清单。
    pub list: proto::VariableList,
    /// 变量树。写入按符号查长度、量程与元素类型都靠它。
    pub tree: Option<VariableTree>,
    /// A2L 的观测量语义。双来源时 ELF 树不包含线性系数，不能用它替代。
    pub a2l_tree: Option<VariableTree>,
    /// 输入档。只有 A2L 才算带语义。
    pub mode: SourceMode,
}

/// 加载变量清单。两个文件都不给时返回 `None`——界面据此说明"未加载描述
/// 文件"，而不是显示一个空表格让人以为 ECU 没有变量。
pub fn load_variables(elf: Option<&Path>, a2l: Option<&Path>) -> Option<LoadedVariables> {
    if elf.is_none() && a2l.is_none() {
        return None;
    }
    let mut notes = Vec::new();
    let elf_source = elf.and_then(|path| {
        openape_format_elf::load(path)
            .map_err(|e| notes.push(format!("读 ELF 失败：{e}")))
            .ok()
    });
    let a2l_source = a2l.and_then(|path| load_a2l(path, &mut notes));
    let elf_tree = elf_source
        .as_ref()
        .and_then(|source| {
            source
                .to_ir()
                .map_err(|e| notes.push(format!("ELF 进 IR 失败：{e}")))
                .ok()
        })
        .map(|pair| pair.0);
    let a2l_tree = a2l_source.as_ref().map(|s| s.tree().clone());
    let mut project =
        crate::project::from_sources(elf_source.as_ref(), a2l_source.as_ref()).unwrap_or_default();
    notes.append(&mut project.notes);
    project.notes.clone_from(&notes);
    let valid = elf.is_some() == elf_tree.is_some()
        && a2l.is_some() == a2l_tree.is_some()
        && !matches!((&elf_tree, &a2l_tree), (Some(e), Some(a)) if crate::cross_check(e,a).has_conflicts());
    let primary = elf_tree.as_ref().or(a2l_tree.as_ref());
    // 只有 A2L 带语义；单独的 ELF 一律按 raw 对待（D-13）。
    let mode = if a2l_tree.is_some() {
        SourceMode::WithA2l
    } else {
        SourceMode::ElfOnly
    };
    Some(LoadedVariables {
        project,
        valid,
        list: proto::VariableList {
            variables: primary.map(entries).unwrap_or_default(),
            notes,
            loaded: primary.is_some(),
        },
        tree: primary.cloned(),
        a2l_tree,
        mode,
    })
}

fn load_a2l(path: &Path, notes: &mut Vec<String>) -> Option<openape_format_a2l::A2lSource> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            notes.push(format!("读不了 {}：{err}", path.display()));
            return None;
        }
    };
    let source = match openape_format_a2l::load_str(&text, None) {
        Ok(source) => source,
        Err(err) => {
            notes.push(format!("读 A2L 失败：{err}"));
            return None;
        }
    };
    Some(source)
}

fn entries(tree: &VariableTree) -> Vec<proto::VariableEntry> {
    tree.iter()
        .map(|variable| proto::VariableEntry {
            symbol: variable.symbol().as_str().to_owned(),
            address: variable.address().get(),
            elem: format!("{:?}", variable.elem()),
            dims: variable.dims().to_vec(),
            role: variable
                .role()
                .map(|role| format!("{role:?}"))
                .unwrap_or_default(),
            raw: variable.semantics().is_empty(),
            range: variable.semantics().range().map(|range| proto::RangeCheck {
                min: range.min(),
                max: range.max(),
                physical: 0.0,
            }),
        })
        .collect()
}
