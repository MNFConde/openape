#[derive(Clone, Default)]
pub(super) struct Pages {
    pub task: String,
    pub before: u64,
    newer: Vec<u64>,
}
impl Pages {
    pub fn latest(task: String) -> Self {
        Self {
            task,
            ..Self::default()
        }
    }
    pub fn older(&self, last: u64) -> Option<Self> {
        if last == 0 || (self.before != 0 && last >= self.before) {
            return None;
        }
        let mut next = self.clone();
        next.newer.push(self.before);
        next.before = last;
        Some(next)
    }
    pub fn newer(&self) -> Option<Self> {
        let mut next = self.clone();
        next.before = next.newer.pop()?;
        Some(next)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paging_keeps_task_and_uses_exclusive_sequence_even_across_gaps() {
        let latest = Pages::latest("batch-7".into());
        let second = latest.older(103).unwrap();
        assert_eq!(second.before, 103);
        assert_eq!(second.task, "batch-7");
        let third = second.older(42).unwrap();
        assert_eq!(third.newer().unwrap().before, 103);
        assert_eq!(second.newer().unwrap().before, 0);
        assert!(latest.newer().is_none());
        assert!(third.older(42).is_none());
        assert!(third.older(0).is_none());
    }
    #[test]
    fn changing_filter_starts_at_latest_and_discards_other_task_cursors() {
        let older = Pages::latest("a".into()).older(8).unwrap();
        let reset = Pages::latest(String::new());
        assert_ne!(older.task, reset.task);
        assert_eq!(reset.before, 0);
        assert!(reset.newer().is_none());
    }
}
