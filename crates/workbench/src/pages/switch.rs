use super::Workbench;
impl Workbench {
    /// 切换可见信号集，不改变订阅。
    pub fn show_page(&mut self, index: usize) -> bool {
        if index >= self.pages.len() {
            return false;
        }
        if self.active != index {
            self.active = index;
            // 往返切页也必须使原页的工作点和冻结审批失效，不改撤销栈。
            self.page_history.bump();
        }
        true
    }
}
#[cfg(test)]
#[test]
fn page_roundtrip_invalidates_old_source_without_adding_history() {
    let mut w = Workbench::new(8.try_into().unwrap());
    assert!(w.add_page("另页"));
    let original = w.page_group_revision();
    assert!(w.show_page(1));
    assert!(!w.show_page(2));
    assert_eq!(w.page_group_revision(), original);
    assert!(w.show_page(0));
    assert!(w.show_page(1));
    assert_ne!(w.page_group_revision(), original);
    assert!(w.undo_page_edit());
    assert_eq!(w.page_names().len(), 1);
    assert!(w.can_redo_page_edit());
}
