use super::{Desk, Error, Failure, Operation, PAGE, Preview, Result, Source, Value, json};
use crate::versions::{Cell, Change, History};
use std::collections::BTreeMap;

/// 人工查看的单元值，原始数据最多显示前 16 字节。
pub fn display_value(cell: &Cell) -> String {
    match cell {
        Cell::Physical(v) => v.to_string(),
        Cell::Raw(bytes) => format!(
            "{:02X?} ({} 字节)",
            &bytes[..bytes.len().min(16)],
            bytes.len()
        ),
    }
}

fn raw_difference(left: &Cell, right: &Cell) -> String {
    let (Cell::Raw(a), Cell::Raw(b)) = (left, right) else {
        return String::new();
    };
    let Some(index) = a.iter().zip(b).position(|(x, y)| x != y) else {
        return String::new();
    };
    if index < 16 {
        return String::new();
    }
    format!(
        " · 左右首个差异字节 [{index}] {:02X} / {:02X}",
        a[index], b[index]
    )
}

fn describe(history: &History, plan: &Preview, change: &Change) -> Result<String> {
    let origins = |id| -> Result<String> {
        let ids = history.origins(id, &change.symbol, change.index)?;
        let mut labels = Vec::new();
        for origin in ids.into_iter().rev().take(4) {
            let revision = history.get(origin)?;
            let reason = revision
                .decisions()
                .iter()
                .find(|d| d.symbol == change.symbol && d.index == change.index)
                .map_or(revision.reason.as_str(), |d| d.reason.as_str());
            labels.push(format!("#{origin} {} {}", revision.author, reason));
        }
        Ok(labels.join("、"))
    };
    let source = match change.source {
        Source::Left => "左改",
        Source::Right => "右改",
        Source::Both => "同改",
        Source::Conflict => "冲突",
    };
    let unit = &history.get(plan.base)?.snapshot.items[&change.symbol].unit;
    Ok(format!(
        "{source} · {}[{}] {unit} · 基线 {} → 左 {} ({}) / 右 {} ({}){}",
        change.symbol,
        change.index,
        display_value(&change.before),
        display_value(&change.left),
        origins(plan.left)?,
        display_value(&change.right),
        origins(plan.right)?,
        raw_difference(&change.left, &change.right)
    ))
}

impl Desk {
    /// 本机逐项裁决卡片。冲突位置与变化序号可能不同。
    pub fn conflict(&self, cursor: usize) -> Option<(usize, usize, String)> {
        let review = self.review.as_ref()?;
        let row = *review.conflicts.get(cursor)?;
        let change = review.plan.changes.get(row)?;
        let detail = describe(self.history.as_ref()?, &review.plan, change).ok()?;
        Some((row, review.conflicts.len(), detail))
    }

    pub(super) fn list(&mut self, offset: usize) -> Result<Value> {
        let revisions = self.history.as_ref().map_or(&[][..], |h| h.revisions());
        if offset > revisions.len() {
            return Err(Failure::Argument);
        }
        let mut rows = Vec::new();
        let mut items = Vec::new();
        for r in revisions.iter().skip(offset).take(PAGE) {
            let (kind, parents) = match r.operation {
                Operation::Baseline => ("baseline", vec![]),
                Operation::Branch { parent } => ("branch", vec![parent]),
                Operation::Merge {
                    base, left, right, ..
                } => ("merge", vec![base, left, right]),
                Operation::Restore { parent, target } => ("restore", vec![parent, target]),
            };
            rows.push(format!(
                "#{} · {} · {} · {} · 来源 {:?} · {:?} · {} 项 · {} 个裁决",
                r.id,
                kind,
                r.author,
                r.reason,
                parents,
                r.snapshot.mode,
                r.snapshot.items.len(),
                r.decisions().len()
            ));
            items.push(
                json!({"version":r.id,"kind":kind,"refs":parents,"decisions":r.decisions().len()}),
            );
        }
        self.rows = rows;
        Ok(
            json!({"status":"ok","offset":offset,"total":revisions.len(),"items":items,"dirty":self.dirty}),
        )
    }

    pub(super) fn show_plan(
        &mut self,
        plan: &Preview,
        offset: usize,
        pending: bool,
    ) -> Result<Value> {
        if offset > plan.changes.len() {
            return Err(Failure::Argument);
        }
        let history = self.history.as_ref().ok_or(Error::Missing)?;
        let names: BTreeMap<_, _> = history
            .get(plan.base)?
            .snapshot
            .items
            .keys()
            .enumerate()
            .map(|(i, n)| (n, i))
            .collect();
        let mut rows = Vec::new();
        let mut items = Vec::new();
        for change in plan.changes.iter().skip(offset).take(PAGE) {
            rows.push(describe(history, plan, change)?);
            items.push(
                json!({"item":names[&change.symbol],"index":change.index,"source":change.source}),
            );
        }
        self.rows = rows;
        let conflicts = plan
            .changes
            .iter()
            .filter(|c| c.source == Source::Conflict)
            .count();
        Ok(
            json!({"status":if pending{"needs_review"}else{"ok"},"base":plan.base,
            "left":plan.left,"right":plan.right,"offset":offset,"total":plan.changes.len(),
            "conflicts":conflicts,"items":items}),
        )
    }
}
