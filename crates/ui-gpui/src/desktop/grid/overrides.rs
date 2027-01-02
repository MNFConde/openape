use super::Sheet;
impl Sheet {
    pub(super) fn set_override(&self, index: usize, value: String) {
        if index < self.cell_count && self.current_text(index) != value {
            self.edit_revision
                .set(self.edit_revision.get().wrapping_add(1));
        }
        self.store_override(index, value);
    }

    // 可见输入由 Change 事件更新代次，滚动时只转存，避免使待审预览失效。
    pub(super) fn store_override(&self, index: usize, value: String) {
        if index >= self.cell_count {
            return;
        }
        let original = self.original.borrow()[index].to_string();
        if value == original {
            self.edits.borrow_mut().remove(&index);
        } else {
            self.edits.borrow_mut().insert(index, value);
        }
    }
}
