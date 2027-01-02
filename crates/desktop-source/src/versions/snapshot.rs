use super::{Error, Result, SourceMode, text};
use crate::editor::{CalibrationSnapshot, ascii_bytes_from_values};
use openape_cal_core::{Address, Dataset, Entry, Symbol, Timestamp};
use openape_proto::CalibrationValues;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// 使用十进制往返文本，避免 JSON 解析器在相邻浮点值之间舍入。
mod exact {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(value: &f64, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(value)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        String::deserialize(d)?.parse().map_err(D::Error::custom)
    }
}

mod points {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(values: &[f64], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(values.iter().map(ToString::to_string))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<f64>, D::Error> {
        Vec::<String>::deserialize(d)?
            .into_iter()
            .map(|v| v.parse().map_err(D::Error::custom))
            .collect()
    }
}

/// 一维物理轴，顺序与快照形状一致。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Axis {
    /// 轴标识。
    pub name: String,
    /// 大小写敏感的轴单位。
    pub unit: String,
    /// 有限、严格单调的轴点。
    #[serde(with = "points")]
    pub points: Vec<f64>,
}

/// 按原有平铺顺序比较；原始字节与物理值不可混用。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cell {
    /// 完整原始单元，保留端序。
    Raw(Vec<u8>),
    /// 有限物理量，落盘采用可往返的十进制文本。
    Physical(#[serde(with = "exact")] f64),
}

/// 单个参数及其布局。没有物理轴时仅按原始索引对齐。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    /// 仅原始数据集携带地址。
    pub address: Option<u32>,
    /// 物理单位。
    pub unit: String,
    /// 平铺前各维长度。标量可为空。
    pub shape: Vec<u32>,
    /// 显式轴；如提供则每维一条。
    pub axes: Vec<Axis>,
    /// 是否按 ASCII 字段解释。
    pub ascii: bool,
    /// 依原有顺序排列的完整单元。
    pub cells: Vec<Cell>,
}

fn dimensions(shape: &[u32]) -> Result<usize> {
    if shape.len() > 5 || shape.contains(&0) {
        return Err(Error::Invalid);
    }
    shape.iter().try_fold(1usize, |a, &b| {
        a.checked_mul(b as usize).ok_or(Error::Limit)
    })
}

fn valid_axis(axis: &Axis, size: u32) -> bool {
    let points = &axis.points;
    text(&axis.name)
        && (axis.unit.is_empty() || text(&axis.unit))
        && points.len() == size as usize
        && points.iter().all(|v| v.is_finite())
        && (points.windows(2).all(|v| v[0] < v[1]) || points.windows(2).all(|v| v[0] > v[1]))
}

impl Item {
    fn validate(&self) -> Result<()> {
        if dimensions(&self.shape)? != self.cells.len()
            || (!self.unit.is_empty() && !text(&self.unit))
        {
            return Err(Error::Invalid);
        }
        if !self.axes.is_empty()
            && (self.axes.len() != self.shape.len()
                || !self
                    .axes
                    .iter()
                    .zip(&self.shape)
                    .all(|(a, &n)| valid_axis(a, n)))
        {
            return Err(Error::Invalid);
        }
        match self.address {
            Some(address) => {
                let bytes = self.raw_bytes()?;
                let last = u32::try_from(bytes.len() - 1).map_err(|_| Error::Limit)?;
                if self.ascii || address.checked_add(last).is_none() {
                    return Err(Error::Invalid);
                }
            }
            None => {
                let values = self.values()?;
                if self.ascii {
                    ascii_bytes_from_values(&values).map_err(|_| Error::Invalid)?;
                }
            }
        }
        Ok(())
    }

    fn raw_bytes(&self) -> Result<Vec<u8>> {
        let Some(Cell::Raw(first)) = self.cells.first() else {
            return Err(Error::Invalid);
        };
        if first.is_empty() {
            return Err(Error::Invalid);
        }
        let mut result = Vec::new();
        for cell in &self.cells {
            let Cell::Raw(bytes) = cell else {
                return Err(Error::Invalid);
            };
            if bytes.len() != first.len() {
                return Err(Error::Invalid);
            }
            result.extend_from_slice(bytes);
        }
        Ok(result)
    }

    /// 提取物理值，拒绝对原始字节猜测换算。
    pub fn values(&self) -> Result<Vec<f64>> {
        self.cells
            .iter()
            .map(|cell| match cell {
                Cell::Physical(v) if v.is_finite() => Ok(*v),
                _ => Err(Error::Invalid),
            })
            .collect()
    }

    fn same_layout(&self, other: &Self) -> bool {
        let width = |item: &Self| match item.cells.first() {
            Some(Cell::Raw(b)) => Some(b.len()),
            _ => None,
        };
        self.address == other.address
            && self.shape == other.shape
            && self.unit == other.unit
            && self.ascii == other.ascii
            && self.axes == other.axes
            && width(self) == width(other)
    }
}

/// 从编辑器或核心数据集投影的离线值。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    /// 原始来源模式。
    pub mode: SourceMode,
    /// 按稳定符号名组织。
    pub items: BTreeMap<String, Item>,
}

impl Snapshot {
    /// 导入已读基线。staged 为真时仅以暂存项覆盖对应基线。
    pub fn from_editor(
        source: &CalibrationSnapshot,
        mode: SourceMode,
        staged: bool,
    ) -> Result<Self> {
        let mut items = BTreeMap::new();
        for (name, value) in &source.drafts {
            if name != &value.symbol {
                return Err(Error::Invalid);
            }
            let meta = source.metadata.get(name);
            items.insert(
                name.clone(),
                Item {
                    address: None,
                    unit: meta.map_or("", |v| v.unit()).to_owned(),
                    shape: value.shape.clone(),
                    axes: Vec::new(),
                    ascii: meta.is_some_and(|m| m.ascii()),
                    cells: value.values.iter().copied().map(Cell::Physical).collect(),
                },
            );
        }
        let mut result = Self { mode, items };
        result.validate()?;
        if staged {
            result.overlay(&source.staged)?;
        }
        Ok(result)
    }

    fn overlay(&mut self, staged: &[CalibrationValues]) -> Result<()> {
        let mut seen = std::collections::BTreeSet::new();
        for value in staged {
            let item = self.items.get_mut(&value.symbol).ok_or(Error::Missing)?;
            if item.shape != value.shape || !seen.insert(&value.symbol) {
                return Err(Error::Incompatible);
            }
            item.cells = value.values.iter().copied().map(Cell::Physical).collect();
        }
        self.validate()
    }

    /// 原始数据集没有元素宽度，每个符号默认视作一个不可拆分的单元。
    pub fn from_dataset(dataset: &Dataset) -> Result<Self> {
        let items = dataset
            .entries()
            .iter()
            .map(|entry| {
                (
                    entry.symbol().to_string(),
                    Item {
                        address: Some(entry.address().get()),
                        unit: String::new(),
                        shape: vec![],
                        axes: vec![],
                        ascii: false,
                        cells: vec![Cell::Raw(entry.raw().to_vec())],
                    },
                )
            })
            .collect();
        let result = Self {
            mode: dataset.mode(),
            items,
        };
        result.validate()?;
        Ok(result)
    }

    /// 按已知物理轴补充单位和布局。原始字节必须可按轴点个数等宽切分。
    pub fn with_layout(mut self, symbol: &str, unit: &str, axes: Vec<Axis>) -> Result<Self> {
        let item = self.items.get_mut(symbol).ok_or(Error::Missing)?;
        if (!item.unit.is_empty() && item.unit != unit)
            || (!item.axes.is_empty() && item.axes != axes)
        {
            return Err(Error::Incompatible);
        }
        if !axes.is_empty() && item.address.is_some() {
            item.shape = axes
                .iter()
                .map(|a| u32::try_from(a.points.len()).map_err(|_| Error::Limit))
                .collect::<Result<_>>()?;
            let n = dimensions(&item.shape)?;
            let bytes = item.raw_bytes()?;
            if !bytes.len().is_multiple_of(n) {
                return Err(Error::Incompatible);
            }
            item.cells = bytes
                .chunks_exact(bytes.len() / n)
                .map(|b| Cell::Raw(b.to_vec()))
                .collect();
        }
        item.unit = unit.into();
        item.axes = axes;
        self.validate()?;
        Ok(self)
    }

    /// 以调用方给出的新快照时刻导出原始数据集，不执行写入。
    pub fn to_dataset(&self, taken_at: Timestamp) -> Result<Dataset> {
        self.validate()?;
        let mut entries = Vec::new();
        for (name, item) in &self.items {
            let address = Address::new(item.address.ok_or(Error::Incompatible)?);
            let symbol = Symbol::new(name.as_str()).ok_or(Error::Invalid)?;
            entries.push(Entry::new(symbol, address, item.raw_bytes()?).ok_or(Error::Invalid)?);
        }
        Dataset::new(self.mode, taken_at, entries).map_err(|_| Error::Invalid)
    }

    pub(super) fn validate(&self) -> Result<()> {
        if self.items.is_empty() {
            return Err(Error::Invalid);
        }
        let mut cells = 0usize;
        let mut raw = None;
        let mut spans = Vec::new();
        for (name, item) in &self.items {
            if !text(name)
                || name.trim() != name
                || raw.is_some_and(|r| r != item.address.is_some())
            {
                return Err(Error::Invalid);
            }
            raw = Some(item.address.is_some());
            cells = cells.checked_add(item.cells.len()).ok_or(Error::Limit)?;
            if cells > 1_048_576 {
                return Err(Error::Limit);
            }
            item.validate()?;
            if let Some(address) = item.address
                && let Cell::Raw(first) = &item.cells[0]
            {
                let start = u64::from(address);
                spans.push((start, start + (first.len() * item.cells.len()) as u64));
            }
        }
        spans.sort_unstable();
        if spans.windows(2).any(|pair| pair[0].1 > pair[1].0) {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    pub(super) fn compatible(&self, other: &Self) -> Result<()> {
        other.validate()?;
        if self.mode != other.mode
            || self.items.len() != other.items.len()
            || !self
                .items
                .iter()
                .all(|(k, v)| other.items.get(k).is_some_and(|w| v.same_layout(w)))
        {
            return Err(Error::Incompatible);
        }
        Ok(())
    }
}
