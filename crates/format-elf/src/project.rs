//! ELF 工程语义抽取：只填 DWARF 能证明的事实。
//!
//! ELF 提供符号、类型名、地址、形状与枚举项；单位、换算、值含义、轴归属和
//! 标定角色都不在这里编造，留给 A2L 或用户配置。

use std::collections::HashMap;

use a2ltool_dwarf::debuginfo::{DbgDataType, DebugData, TypeInfo};
use openape_cal_core::{ElemType, Symbol};

use crate::{Shape, integer_of_size, shape_of};

/// 一条 ELF 工程变量。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    /// 规范符号名。跨编译单元重名时已带单元前缀。
    pub name: String,
    /// DWARF 给出的类型名或 typedef 别名；没有名字时为 `None`。
    pub type_name: Option<String>,
    /// 首地址。
    pub address: u32,
    /// 归一化后的元素类型。
    pub data_type: ElemType,
    /// 维度，慢速维在前。
    pub shape: Vec<u32>,
    /// 枚举项；非枚举为空。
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

pub(crate) fn collect(
    debug: &DebugData,
    symbol: &str,
    address: u64,
    typeref: usize,
    out: &mut Vec<Variable>,
) {
    let Some(ty) = debug.types.get(&typeref) else {
        return;
    };
    collect_type(&debug.types, symbol, address, ty, out);
}

fn collect_type(
    types: &HashMap<usize, TypeInfo>,
    symbol: &str,
    address: u64,
    ty: &TypeInfo,
    out: &mut Vec<Variable>,
) {
    let resolved = resolve_type(types, ty);
    if let DbgDataType::Struct { members, .. } = &resolved.datatype {
        for (member_name, (member_ty, offset)) in members {
            let member_symbol = format!("{symbol}.{member_name}");
            let member_address = address.saturating_add(*offset);
            collect_type(types, &member_symbol, member_address, member_ty, out);
        }
        return;
    }

    let Ok(address) = u32::try_from(address) else {
        return;
    };
    if Symbol::new(symbol).is_none() {
        return;
    }

    let shape = shape_of(types, ty);
    let Some((data_type, shape_dims)) = project_shape(ty.get_size(), &shape) else {
        return;
    };
    let values = match &shape {
        Shape::Enum { values, .. } => values
            .iter()
            .map(|(label, raw)| EnumValue {
                raw: *raw,
                label: label.clone(),
            })
            .collect(),
        _ => Vec::new(),
    };

    out.push(Variable {
        name: symbol.to_owned(),
        type_name: ty
            .name
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
        address,
        data_type,
        shape: shape_dims,
        values,
    });
}

fn resolve_type<'a>(types: &'a HashMap<usize, TypeInfo>, mut ty: &'a TypeInfo) -> &'a TypeInfo {
    for _ in 0..64 {
        let DbgDataType::TypeRef(index, _) = &ty.datatype else {
            break;
        };
        let Some(next) = types.get(index) else {
            break;
        };
        ty = next;
    }
    ty
}

fn project_shape(size: u64, shape: &Shape) -> Option<(ElemType, Vec<u32>)> {
    match shape {
        Shape::Scalar(elem) => Some((*elem, Vec::new())),
        Shape::Array { elem, dims } => {
            if dims.contains(&0) {
                return None;
            }
            Some((*elem, dims.clone()))
        }
        Shape::Enum { signed, .. } => Some((integer_of_size(size, *signed).ok()?, Vec::new())),
        Shape::Bits { base, .. } => Some((*base, Vec::new())),
        Shape::Struct { .. } | Shape::Union { .. } | Shape::Opaque => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_type_follows_all_64_hops() {
        let mut types = HashMap::new();
        for index in 0..64 {
            types.insert(
                index,
                TypeInfo {
                    name: Some(format!("t{index}")),
                    unit_idx: 0,
                    datatype: DbgDataType::TypeRef(index + 1, 0),
                    dbginfo_offset: index,
                },
            );
        }
        types.insert(
            64,
            TypeInfo {
                name: Some("leaf".to_owned()),
                unit_idx: 0,
                datatype: DbgDataType::Uint32,
                dbginfo_offset: 64,
            },
        );
        let head = types.get(&0).expect("头类型存在");
        let resolved = resolve_type(&types, head);
        assert_eq!(resolved.name.as_deref(), Some("leaf"));
        assert!(matches!(&resolved.datatype, DbgDataType::Uint32));
    }
}
