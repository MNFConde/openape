use super::{Cell, Error, History, Operation, Result, Snapshot, text};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// 分支变更来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// 只有左侧改变。
    Left,
    /// 只有右侧改变。
    Right,
    /// 两侧改成完全相同的值。
    Both,
    /// 同一单元改成不同的值，必须人工选择。
    Conflict,
}

/// 可用于人工界面和 MCP 的逐单元对照。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Change {
    /// 参数名。
    pub symbol: String,
    /// 零基平铺下标。
    pub index: usize,
    /// 基线值。
    pub before: Cell,
    /// 左侧值。
    pub left: Cell,
    /// 右侧值。
    pub right: Cell,
    /// 修改来源。
    pub source: Source,
}

/// 不含执行权限的合并预览。用版本号在历史中查作者与理由。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Preview {
    /// 最近共同祖先。
    pub base: usize,
    /// 左版本号。
    pub left: usize,
    /// 右版本号。
    pub right: usize,
    /// 只包含有变更的单元。
    pub changes: Vec<Change>,
}

/// 人工选择保留的分支。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// 保留左值。
    Left,
    /// 保留右值。
    Right,
}

/// 单元冲突的明确人工选择。不可由 MCP 自动填入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    /// 参数名。
    pub symbol: String,
    /// 零基平铺下标。
    pub index: usize,
    /// 保留一侧。
    pub side: Side,
    /// 必填裁决依据。
    pub reason: String,
}

impl Decision {
    /// 从人工交互建立单元裁决，提交时完整验证。
    pub fn new(symbol: &str, index: usize, side: Side, reason: &str) -> Self {
        Self {
            symbol: symbol.into(),
            index,
            side,
            reason: reason.into(),
        }
    }
}

impl Operation {
    fn parents(&self) -> Vec<usize> {
        match *self {
            Self::Baseline => vec![],
            Self::Branch { parent } | Self::Restore { parent, .. } => vec![parent],
            Self::Merge { left, right, .. } => vec![left, right],
        }
    }
}

impl History {
    fn ancestors(&self, id: usize) -> Result<BTreeSet<usize>> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            if seen.insert(n) {
                stack.extend(self.get(n)?.operation.parents());
            }
        }
        Ok(seen)
    }

    /// 查找唯一最近共同祖先。交叉合并有多个不可比较的共同祖先时拒绝猜测。
    pub fn common_ancestor(&self, left: usize, right: usize) -> Result<usize> {
        let mut common = self.ancestors(left)?;
        let others = self.ancestors(right)?;
        common.retain(|n| others.contains(n));
        let mut candidates = common.clone();
        for id in common {
            for parent in self.get(id)?.operation.parents() {
                candidates.remove(&parent);
            }
        }
        if candidates.len() != 1 {
            return Err(Error::Ancestor);
        }
        candidates.pop_first().ok_or(Error::Ancestor)
    }

    /// 返回该单元最近一次实际变更的版本号。同改保留两侧来源，裁决与还原同时
    /// 保留操作版本和所选值的原始来源。按版本号调用 get 可查阅作者和理由。
    pub fn origins(&self, id: usize, symbol: &str, index: usize) -> Result<Vec<usize>> {
        let value = self
            .get(id)?
            .snapshot
            .items
            .get(symbol)
            .and_then(|item| item.cells.get(index))
            .ok_or(Error::Missing)?;
        let mut seen = BTreeSet::new();
        let mut result = BTreeSet::new();
        let mut pending = vec![id];
        while let Some(n) = pending.pop() {
            if !seen.insert(n) {
                continue;
            }
            let revision = self.get(n)?;
            if let Operation::Restore { target, .. } = revision.operation {
                result.insert(n);
                pending.push(target);
                continue;
            }
            let mut inherited = false;
            for parent in revision.operation.parents() {
                if &self.get(parent)?.snapshot.items[symbol].cells[index] == value {
                    inherited = true;
                    pending.push(parent);
                }
            }
            if !inherited
                || revision
                    .decisions()
                    .iter()
                    .any(|d| d.symbol == symbol && d.index == index)
            {
                result.insert(n);
            }
        }
        Ok(result.into_iter().collect())
    }

    /// 与共同基线逐单元比较。完全相同的共同修改只出现一次。
    pub fn preview(&self, base: usize, left: usize, right: usize) -> Result<Preview> {
        if self.common_ancestor(left, right)? != base {
            return Err(Error::Ancestor);
        }
        let changes = changes(
            &self.get(base)?.snapshot,
            &self.get(left)?.snapshot,
            &self.get(right)?.snapshot,
        )?;
        Ok(Preview {
            base,
            left,
            right,
            changes,
        })
    }

    /// 两个任意版本的离线比较，before 为旧值，right 为新值。
    pub fn diff(&self, before: usize, after: usize) -> Result<Vec<Change>> {
        let source = &self.get(before)?.snapshot;
        changes(source, source, &self.get(after)?.snapshot)
    }

    /// 仅合并无冲突的分支，发现任何冲突均不发布。
    pub fn merge(
        &mut self,
        base: usize,
        left: usize,
        right: usize,
        author: &str,
        reason: &str,
    ) -> Result<usize> {
        self.merge_reviewed(base, left, right, &[], author, reason)
    }

    /// 仅由人工审批入口调用。每个冲突必须恰好有一个带理由的裁决。
    pub fn merge_reviewed(
        &mut self,
        base: usize,
        left: usize,
        right: usize,
        decisions: &[Decision],
        author: &str,
        reason: &str,
    ) -> Result<usize> {
        if !decisions.is_empty() && author == "approved-mcp" {
            return Err(Error::Attribution);
        }
        let plan = self.preview(base, left, right)?;
        let mut snapshot = self.get(base)?.snapshot.clone();
        resolve(&mut snapshot, plan.changes, decisions)?;
        let operation = Operation::Merge {
            base,
            left,
            right,
            decisions: decisions.to_vec(),
        };
        self.append(snapshot, operation, author, reason)
    }
}

fn changes(base: &Snapshot, left: &Snapshot, right: &Snapshot) -> Result<Vec<Change>> {
    base.compatible(left)?;
    base.compatible(right)?;
    let mut changes = vec![];
    for (symbol, item) in &base.items {
        let a = &left.items[symbol].cells;
        let b = &right.items[symbol].cells;
        for (index, before) in item.cells.iter().enumerate() {
            let source = match (&a[index] == before, &b[index] == before) {
                (true, true) => continue,
                (false, true) => Source::Left,
                (true, false) => Source::Right,
                (false, false) if a[index] == b[index] => Source::Both,
                _ => Source::Conflict,
            };
            changes.push(Change {
                symbol: symbol.clone(),
                index,
                before: before.clone(),
                left: a[index].clone(),
                right: b[index].clone(),
                source,
            });
        }
    }
    Ok(changes)
}

fn resolve(snapshot: &mut Snapshot, changes: Vec<Change>, decisions: &[Decision]) -> Result<()> {
    let mut selected = BTreeMap::new();
    for d in decisions {
        if !text(&d.reason) {
            return Err(Error::Attribution);
        }
        if selected
            .insert((d.symbol.clone(), d.index), d.side)
            .is_some()
        {
            return Err(Error::Decision);
        }
    }
    for change in changes {
        let item = snapshot
            .items
            .get_mut(&change.symbol)
            .ok_or(Error::Invalid)?;
        let side = match change.source {
            Source::Left | Source::Both => Side::Left,
            Source::Right => Side::Right,
            Source::Conflict => selected
                .remove(&(change.symbol, change.index))
                .ok_or(Error::Conflict)?,
        };
        item.cells[change.index] = match side {
            Side::Left => change.left,
            Side::Right => change.right,
        };
    }
    if !selected.is_empty() {
        return Err(Error::Decision);
    }
    Ok(())
}
