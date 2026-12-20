//! 工程语义装配：合并 A2L 语义与 ELF 结构事实，输出给 daemon/proto 的变量表。
//!
//! 结构字段（地址、类型、形状）优先取 ELF；A2L 的语义字段（别名、换算、单位、
//! 长描述、轴名、枚举文本）覆盖在同一条记录上。两份文件有冲突时沿用现有交叉
//! 校验并写入 `notes`，不阻断清单输出。
//!
//! 缺失字段在本轮 schema 里分别用空串、空数组、`0` 表示：`alias` / `conversion` /
//! `unit` / `meaning` 不拿名称或默认值填充，`default_period_us == 0` 表示未声明，
//! `calibratable == false` 在仅 ELF 档表示角色未声明而不是判定为观测量。

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use openape_cal_core::ElemType;
use openape_format_a2l::A2lSource;
use openape_format_elf::ElfSource;

/// 一次工程装配的输出。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Project {
    /// 变量表，按名称排序。
    pub variables: Vec<Variable>,
    /// 解析提示、跳过的变量与 A2L/ELF 交叉校验冲突。
    pub notes: Vec<String>,
}

/// 面向前端的工程变量。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Variable {
    /// 规范名称。
    pub name: String,
    /// 显示别名。空串表示没有别名元数据。
    pub alias: String,
    /// 十六进制地址字符串。
    pub address: String,
    /// 归一化后的元素类型，如 `u16`、`f32`。
    pub data_type: String,
    /// `COMPU_METHOD` 名；空串表示没有换算元数据。
    pub conversion: String,
    /// 物理单位；空串表示没有单位元数据。
    pub unit: String,
    /// 长描述或值含义说明；空串表示没有元数据。
    pub meaning: String,
    /// 轴名，顺序与 [`Self::shape`] 对齐；空串占位表示该轴没有声明名称。
    pub axis_names: Vec<String>,
    /// 维度，慢速维在前；空数组表示标量。
    pub shape: Vec<u32>,
    /// 默认采集周期（微秒）。`0` 表示当前没有来源声明该字段。
    pub default_period_us: u32,
    /// 是否声明为可标定量。仅 A2L 能给出；仅 ELF 档的 `false` 表示未声明。
    pub calibratable: bool,
    /// 枚举原始值到显示文本的映射。
    pub values: Vec<EnumValue>,
}

/// 一项枚举文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumValue {
    /// 原始整数值。
    pub raw: i64,
    /// 显示文本。
    pub label: String,
}

/// 从文件装载工程。
///
/// 两个路径都不给时返回 `None`，与 [`crate::load_variables`] 的"未加载"口径一致。
pub fn load_project(elf_path: Option<&Path>, a2l_path: Option<&Path>) -> Option<Project> {
    if elf_path.is_none() && a2l_path.is_none() {
        return None;
    }

    let mut notes = Vec::new();
    let elf_source = elf_path.and_then(|path| load_elf(path, &mut notes));
    let a2l_source = a2l_path.and_then(|path| load_a2l(path, &mut notes));
    Some(assemble_sources(
        elf_source.as_ref(),
        a2l_source.as_ref(),
        notes,
    ))
}

/// 用已经解析好的信息源装配工程，便于调用方复用同一次解析结果。
///
/// 两个信息源都没有时返回 `None`。
pub fn from_sources(elf: Option<&ElfSource>, a2l: Option<&A2lSource>) -> Option<Project> {
    if elf.is_none() && a2l.is_none() {
        return None;
    }
    Some(assemble_sources(elf, a2l, Vec::new()))
}

fn load_elf(path: &Path, notes: &mut Vec<String>) -> Option<ElfSource> {
    match openape_format_elf::load(path) {
        Ok(source) => Some(source),
        Err(err) => {
            notes.push(format!("读 ELF 失败：{err}"));
            None
        }
    }
}

fn load_a2l(path: &Path, notes: &mut Vec<String>) -> Option<A2lSource> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            notes.push(format!("读不了 {}：{err}", path.display()));
            return None;
        }
    };
    match openape_format_a2l::load_str(&text, None) {
        Ok(source) => Some(source),
        Err(err) => {
            notes.push(format!("读 A2L 失败：{err}"));
            None
        }
    }
}

fn assemble_sources(
    elf: Option<&ElfSource>,
    a2l: Option<&A2lSource>,
    mut notes: Vec<String>,
) -> Project {
    let mut elf_vars: &[openape_format_elf::project::Variable] = &[];

    if let Some(source) = a2l {
        notes.extend(source.notes().iter().map(ToString::to_string));
    }

    if let Some(source) = elf {
        notes.extend(source.notes().iter().map(ToString::to_string));
        elf_vars = source.project_variables();
        match source.to_ir() {
            Ok((tree, source_notes)) => {
                notes.extend(source_notes.iter().map(ToString::to_string));
                if let Some(a2l) = a2l {
                    notes.extend(
                        crate::cross_check(&tree, a2l.tree())
                            .conflicts()
                            .iter()
                            .map(ToString::to_string),
                    );
                }
            }
            Err(err) => notes.push(format!("ELF 进 IR 失败：{err}")),
        }
    }

    if a2l.is_none() {
        notes.push("仅 ELF：角色元数据缺失，calibratable 未声明".to_owned());
    }

    let a2l_vars = a2l.map(A2lSource::project_variables).unwrap_or(&[]);
    let elf_by_name: HashMap<&str, &openape_format_elf::project::Variable> = elf_vars
        .iter()
        .map(|variable| (variable.name.as_str(), variable))
        .collect();

    let mut by_name = BTreeMap::new();
    for variable in a2l_vars {
        let elf_variable = elf_by_name.get(variable.name.as_str()).copied();
        let merged = merge_a2l(variable, elf_variable);
        if by_name.insert(merged.name.clone(), merged).is_some() {
            notes.push(format!("A2L 变量 {} 重复，后者覆盖前者", variable.name));
        }
    }
    for variable in elf_vars {
        if by_name.contains_key(&variable.name) {
            continue;
        }
        let merged = from_elf(variable);
        by_name.insert(merged.name.clone(), merged);
    }

    Project {
        variables: by_name.into_values().collect(),
        notes,
    }
}

fn merge_a2l(
    variable: &openape_format_a2l::project::Variable,
    elf: Option<&openape_format_elf::project::Variable>,
) -> Variable {
    let alias = variable.alias.clone().unwrap_or_default();
    let address = elf.map_or(variable.address, |item| item.address);
    let data_type = elf.map_or(variable.data_type, |item| item.data_type);
    let shape = elf.map_or_else(|| variable.shape.clone(), |item| item.shape.clone());
    let values = if variable.values.is_empty() {
        elf.map(elf_values).unwrap_or_default()
    } else {
        variable.values.iter().map(a2l_value).collect()
    };

    Variable {
        name: variable.name.clone(),
        alias,
        address: address_text(address),
        data_type: data_type_text(data_type),
        conversion: variable.conversion.clone().unwrap_or_default(),
        unit: variable.unit.clone().unwrap_or_default(),
        meaning: variable.meaning.clone().unwrap_or_default(),
        axis_names: variable
            .axis_names
            .iter()
            .map(|name| name.clone().unwrap_or_default())
            .collect(),
        shape,
        default_period_us: 0,
        calibratable: variable.calibratable,
        values,
    }
}

fn from_elf(variable: &openape_format_elf::project::Variable) -> Variable {
    Variable {
        name: variable.name.clone(),
        alias: String::new(),
        address: address_text(variable.address),
        data_type: data_type_text(variable.data_type),
        conversion: String::new(),
        unit: String::new(),
        meaning: String::new(),
        axis_names: Vec::new(),
        shape: variable.shape.clone(),
        default_period_us: 0,
        calibratable: false,
        values: elf_values(variable),
    }
}

fn a2l_value(value: &openape_format_a2l::project::EnumValue) -> EnumValue {
    EnumValue {
        raw: value.raw,
        label: value.label.clone(),
    }
}

fn elf_values(variable: &openape_format_elf::project::Variable) -> Vec<EnumValue> {
    variable
        .values
        .iter()
        .map(|value| EnumValue {
            raw: value.raw,
            label: value.label.clone(),
        })
        .collect()
}

fn address_text(address: u32) -> String {
    format!("0x{address:08x}")
}

fn data_type_text(elem: ElemType) -> String {
    format!("{elem:?}").to_ascii_lowercase()
}
