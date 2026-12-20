//! A2L 工程语义抽取：把项目列表需要的字段从 A2L 对象里单独取出。
//!
//! 这里不重做 `cal-core` IR，只补充 IR 不保留、工程列表又需要的字段：显示别名、
//! 换算名、单位、长描述、轴名与枚举文本。源文件没声明的字段保持 `None` 或空
//! 列表，不拿对象名、单位 `1` 或 `IDENTICAL` 之类的默认值冒充元数据。

use std::collections::HashMap;

use a2lfile::{A2lObjectName, AxisDescrAttribute, Characteristic, Module};
use openape_cal_core::{ElemType, Notice, Role, VariableTree};

use crate::convert::symbol_name;

/// 一条 A2L 工程变量。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    /// 规范名称，取 `SYMBOL_LINK`，没有时为 A2L 对象名。
    pub name: String,
    /// 显示别名。优先 `DISPLAY_IDENTIFIER`，其次与规范名不同的对象名。
    pub alias: Option<String>,
    /// 首地址。
    pub address: u32,
    /// 归一化后的元素类型。
    pub data_type: ElemType,
    /// `COMPU_METHOD` 名。没有换算时为 `None`。
    pub conversion: Option<String>,
    /// 物理单位。来源依次为 `PHYS_UNIT`、`COMPU_METHOD` 内联单位、`REF_UNIT`。
    pub unit: Option<String>,
    /// 对象的长描述（A2L `long_identifier`）。空串按缺失处理。
    pub meaning: Option<String>,
    /// 轴名，顺序与 [`Self::shape`] 对齐；内嵌轴没有名字时保留 `None` 占位。
    pub axis_names: Vec<Option<String>>,
    /// 维度，慢速维在前，与 `cal-core` IR 一致。
    pub shape: Vec<u32>,
    /// 是否由 A2L 声明为可标定对象（`CHARACTERISTIC` / `AXIS_PTS`）。
    pub calibratable: bool,
    /// `COMPU_VTAB` 提供的枚举文本。非整数原始值不进入这里。
    pub values: Vec<EnumValue>,
}

/// 枚举项的原始整数值与显示文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumValue {
    /// 原始整数值。
    pub raw: i64,
    /// 显示文本。
    pub label: String,
}

struct Metadata {
    alias: Option<String>,
    conversion: Option<String>,
    unit: Option<String>,
    meaning: Option<String>,
    axis_names: Vec<Option<String>>,
    values: Vec<EnumValue>,
}

pub(crate) fn extract(
    module: &Module,
    tree: &VariableTree,
    notes: &mut Vec<Notice>,
) -> Vec<Variable> {
    let mut metadata = HashMap::new();

    for declared in module.axis_pts.iter() {
        let object_name = declared.get_name();
        let symbol = symbol_name(object_name, declared.symbol_link.as_ref());
        metadata.insert(
            symbol.clone(),
            object_metadata(
                module,
                object_name,
                &symbol,
                declared
                    .display_identifier
                    .as_ref()
                    .map(|item| item.display_name.as_str()),
                &declared.long_identifier,
                &declared.conversion,
                declared.phys_unit.as_ref().map(|item| item.unit.as_str()),
                Vec::new(),
                notes,
            ),
        );
    }

    for declared in module.characteristic.iter() {
        let object_name = declared.get_name();
        let symbol = symbol_name(object_name, declared.symbol_link.as_ref());
        metadata.insert(
            symbol.clone(),
            object_metadata(
                module,
                object_name,
                &symbol,
                declared
                    .display_identifier
                    .as_ref()
                    .map(|item| item.display_name.as_str()),
                &declared.long_identifier,
                &declared.conversion,
                declared.phys_unit.as_ref().map(|item| item.unit.as_str()),
                characteristic_axis_names(declared),
                notes,
            ),
        );
    }

    for declared in module.measurement.iter() {
        let object_name = declared.get_name();
        let symbol = symbol_name(object_name, declared.symbol_link.as_ref());
        metadata.insert(
            symbol.clone(),
            object_metadata(
                module,
                object_name,
                &symbol,
                declared
                    .display_identifier
                    .as_ref()
                    .map(|item| item.display_name.as_str()),
                &declared.long_identifier,
                &declared.conversion,
                declared.phys_unit.as_ref().map(|item| item.unit.as_str()),
                Vec::new(),
                notes,
            ),
        );
    }

    tree.iter()
        .filter_map(|variable| {
            let item = metadata.get(variable.symbol().as_str())?;
            Some(Variable {
                name: variable.symbol().as_str().to_owned(),
                alias: item.alias.clone(),
                address: variable.address().get(),
                data_type: variable.elem(),
                conversion: item.conversion.clone(),
                unit: item.unit.clone(),
                meaning: item.meaning.clone(),
                axis_names: item.axis_names.clone(),
                shape: variable.dims().to_vec(),
                calibratable: variable.role() == Some(Role::Characteristic),
                values: item.values.clone(),
            })
        })
        .collect()
}

#[expect(clippy::too_many_arguments, reason = "A2L 对象元数据字段需一起提取")]
fn object_metadata(
    module: &Module,
    object_name: &str,
    symbol: &str,
    display_identifier: Option<&str>,
    long_identifier: &str,
    raw_conversion: &str,
    phys_unit: Option<&str>,
    axis_names: Vec<Option<String>>,
    notes: &mut Vec<Notice>,
) -> Metadata {
    let conversion = conversion_name(raw_conversion).map(str::to_owned);
    Metadata {
        alias: alias_of(display_identifier, object_name, symbol),
        conversion,
        unit: unit_of(module, phys_unit, conversion_name(raw_conversion)),
        meaning: (!long_identifier.is_empty()).then(|| long_identifier.to_owned()),
        axis_names,
        values: enum_values(module, conversion_name(raw_conversion), object_name, notes),
    }
}

fn alias_of(display_identifier: Option<&str>, object_name: &str, symbol: &str) -> Option<String> {
    if let Some(alias) = display_identifier.filter(|alias| !alias.is_empty()) {
        return Some(alias.to_owned());
    }
    (object_name != symbol && !object_name.is_empty()).then(|| object_name.to_owned())
}

fn conversion_name(raw: &str) -> Option<&str> {
    (!raw.is_empty() && raw != "NO_COMPU_METHOD").then_some(raw)
}

fn unit_of(module: &Module, phys_unit: Option<&str>, conversion: Option<&str>) -> Option<String> {
    if let Some(unit) = phys_unit.filter(|unit| !unit.is_empty()) {
        return Some(unit.to_owned());
    }
    let method = module.compu_method.get(conversion?)?;
    if !method.unit.is_empty() {
        return Some(method.unit.clone());
    }
    let reference = method.ref_unit.as_ref()?;
    if let Some(unit) = module.unit.get(&reference.unit)
        && !unit.display.is_empty()
    {
        return Some(unit.display.clone());
    }
    (!reference.unit.is_empty()).then(|| reference.unit.clone())
}

fn characteristic_axis_names(declared: &Characteristic) -> Vec<Option<String>> {
    declared
        .axis_descr
        .iter()
        .rev()
        .map(|axis| match axis.attribute {
            AxisDescrAttribute::ComAxis | AxisDescrAttribute::ResAxis => axis
                .axis_pts_ref
                .as_ref()
                .map(|reference| reference.axis_points.clone())
                .filter(|name| !name.is_empty()),
            _ => None,
        })
        .collect()
}

fn enum_values(
    module: &Module,
    conversion: Option<&str>,
    subject: &str,
    notes: &mut Vec<Notice>,
) -> Vec<EnumValue> {
    let Some(method) = conversion.and_then(|name| module.compu_method.get(name)) else {
        return Vec::new();
    };
    let Some(reference) = method.status_string_ref.as_ref() else {
        return Vec::new();
    };
    let Some(table) = module.compu_vtab.get(&reference.conversion_table) else {
        if module
            .compu_vtab_range
            .contains_key(&reference.conversion_table)
        {
            notes.push(Notice::warning(
                subject,
                format!(
                    "{} 是 COMPU_VTAB_RANGE，无法表示成单点枚举，values 留空",
                    reference.conversion_table
                ),
            ));
        } else {
            notes.push(Notice::warning(
                subject,
                format!(
                    "STATUS_STRING_REF 指向的 COMPU_VTAB {} 不存在，values 留空",
                    reference.conversion_table
                ),
            ));
        }
        return Vec::new();
    };

    let mut values = Vec::with_capacity(table.value_pairs.len());
    for pair in &table.value_pairs {
        if let Some(raw) = integral_i64(pair.in_val) {
            values.push(EnumValue {
                raw,
                label: pair.out_val.clone(),
            });
        } else {
            notes.push(Notice::warning(
                subject,
                format!(
                    "COMPU_VTAB {} 的原始值 {} 不是 i64，已跳过该枚举项",
                    table.get_name(),
                    pair.in_val
                ),
            ));
        }
    }
    values
}

fn integral_i64(value: f64) -> Option<i64> {
    if !value.is_finite() || value.fract() != 0.0 {
        return None;
    }
    let lower = i64::MIN as f64;
    let upper = -(i64::MIN as f64);
    if !(lower..upper).contains(&value) {
        return None;
    }
    Some(value as i64)
}
