//! 工作点及标定草稿。Curve 形状为 [列]，Map 为 [行, 列]，均按行优先。
mod edit;
#[cfg(test)]
mod tests;
mod tracking;
use crate::selection::Cell;
pub use edit::{Change, Draft, Edit, Preview};
use std::sync::Arc;
pub use tracking::{Heatmap, Position, Tracker};

/// 单张表的格点上限。
pub const MAX_CELLS: usize = 65536;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
/// 工作点或草稿操作的拒绝原因。
pub enum Error {
    /// 维度或长度不匹配。
    Shape,
    /// 轴不严格递增或含非有限值。
    Axis,
    /// 格点数量或驻留计数超限。
    Limit,
    /// 数值或选区越界。
    Range,
    /// 信号绑定或有效期不合法。
    Binding,
    /// 快照不完整或信号不匹配。
    Missing,
    /// 已暂停或断流。
    Inactive,
    /// 采样已过期。
    Expired,
    /// 时间回退、超前或同一时刻数值冲突。
    Timestamp,
    /// 预览与当前草稿版本不符。
    StalePreview,
}

#[derive(Clone, Debug)]
/// 共享的不可变物理轴。
pub struct Grid {
    x: Arc<[f64]>,
    y: Option<Arc<[f64]>>,
}

impl Grid {
    /// 按标定形状检查并复制轴，只有Map提供纵轴。
    pub fn new(shape: &[u32], x: &[f64], y: Option<&[f64]>) -> Result<Self, Error> {
        let (rows, cols) = match (shape, y) {
            ([n], None) => (1, *n as usize),
            ([m, n], Some(_)) => (*m as usize, *n as usize),
            _ => return Err(Error::Shape),
        };
        if rows == 0 || cols == 0 || x.len() != cols || y.is_some_and(|axis| axis.len() != rows) {
            return Err(Error::Shape);
        }
        if rows > MAX_CELLS / cols {
            return Err(Error::Limit);
        }
        for axis in [Some(x), y].into_iter().flatten() {
            if axis.iter().any(|v| !v.is_finite()) || axis.windows(2).any(|p| p[0] >= p[1]) {
                return Err(Error::Axis);
            }
        }
        Ok(Self {
            x: x.into(),
            y: y.map(Into::into),
        })
    }
    /// 返回列轴和可选行轴。
    pub fn axes(&self) -> (&[f64], Option<&[f64]>) {
        (&self.x, self.y.as_deref())
    }
    fn rows(&self) -> usize {
        self.y.as_ref().map_or(1, |a| a.len())
    }
    fn size(&self) -> usize {
        self.x.len() * self.rows()
    }
    fn index(&self, c: Cell) -> usize {
        c.row * self.x.len() + c.col
    }
    fn contains(&self, c: Cell) -> bool {
        c.row < self.rows() && c.col < self.x.len()
    }
}

fn fraction(a: f64, b: f64, v: f64) -> f64 {
    if a == b {
        return 0.;
    }
    if (b - a).is_finite() {
        (v - a) / (b - a)
    } else {
        (v * 0.5 - a * 0.5) / (b * 0.5 - a * 0.5)
    }
}
