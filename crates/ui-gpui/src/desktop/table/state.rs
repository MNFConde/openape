use super::view::ViewCache;
use std::cell::RefCell;
use std::rc::Rc;

pub(super) type SharedState = Rc<RefCell<PanelState>>;

#[derive(Default)]
pub(super) struct PanelState {
    pub(super) active_group: String,
    pub(super) unselected_collapsed: bool,
    pub(super) view: ViewCache,
}
