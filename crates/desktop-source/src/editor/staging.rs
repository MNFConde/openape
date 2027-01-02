//! 共享暂存容量校验。预览只读，编辑器在整批校验完成后再更新草稿。
use super::*;

impl CalibrationSnapshot {
    pub(crate) fn staged_preview(
        &self,
        edits: &[p::CalibrationEdit],
    ) -> Result<StagedPreview, EditorError> {
        let mut seen = HashSet::new();
        let mut items = Vec::with_capacity(edits.len());
        for edit in edits {
            if !seen.insert(edit.symbol.as_str()) {
                return Err("暂存预览包含重复符号".into());
            }
            let original = self.drafts.get(&edit.symbol).ok_or_else(|| {
                EditorError::plain(format!("尚未读取符号，不能预览: {}", edit.symbol))
            })?;
            if edit.values.len() != original.values.len() {
                return Err(format!(
                    "{} 需要 {} 个值，实际给了 {} 个",
                    edit.symbol,
                    original.values.len(),
                    edit.values.len()
                )
                .into());
            }
            let retains_change = edit.values.as_slice() != original.values.as_slice();
            if retains_change && let Some(meta) = self.metadata.get(&edit.symbol) {
                validate_metadata_values(&edit.symbol, &edit.values, meta)?;
            }
            let changes = original
                .values
                .iter()
                .zip(&edit.values)
                .enumerate()
                .filter_map(|(index, (before, after))| {
                    (before != after).then_some((index, *before, *after))
                })
                .collect();
            items.push(StagedPreviewItem {
                symbol: edit.symbol.clone(),
                shape: original.shape.clone(),
                value_count: original.values.len(),
                retains_change,
                changes,
            });
        }
        let projected_items = projected_size(
            &self.staged,
            items
                .iter()
                .map(|item| (item.symbol.as_str(), item.retains_change)),
        )?;
        Ok(StagedPreview {
            projected_items,
            items,
        })
    }
}

// 预览和暂存都以整批修改后的符号集合为准，新增和撤销的顺序不影响容量。
fn projected_size<'a>(
    staged: &'a [p::CalibrationValues],
    edits: impl Iterator<Item = (&'a str, bool)>,
) -> Result<usize, EditorError> {
    let mut symbols: HashSet<_> = staged.iter().map(|item| item.symbol.as_str()).collect();
    for (symbol, changed) in edits {
        if changed {
            symbols.insert(symbol);
        } else {
            symbols.remove(symbol);
        }
    }
    if symbols.len() > MAX_BATCH_ITEMS {
        return Err(format!("一次最多暂存 {MAX_BATCH_ITEMS} 项").into());
    }
    Ok(symbols.len())
}

pub(crate) struct StagedPreview {
    pub(crate) projected_items: usize,
    pub(crate) items: Vec<StagedPreviewItem>,
}

pub(crate) struct StagedPreviewItem {
    pub(crate) symbol: String,
    pub(crate) shape: Vec<u32>,
    pub(crate) value_count: usize,
    pub(crate) retains_change: bool,
    pub(crate) changes: Vec<(usize, f64, f64)>,
}

impl Editor {
    /// 与 [`Self::stage`] 相同，同时返回本机量程预检生成的共享诊断。
    pub fn stage_detailed(&mut self, input: &str) -> Result<usize, EditorError> {
        let edits = parse_edits(input, &self.drafts, &self.metadata)?;
        projected_size(
            &self.staged,
            edits
                .iter()
                .map(|edit| (edit.symbol.as_str(), edit.changed)),
        )?;
        for edit in edits {
            if let Some(index) = self
                .staged
                .iter()
                .position(|staged| staged.symbol == edit.symbol)
            {
                if edit.changed {
                    self.staged[index] = edit.values;
                } else {
                    self.staged.remove(index);
                }
            } else if edit.changed {
                self.staged.push(edit.values);
            }
        }
        Ok(self.staged.len())
    }
}
