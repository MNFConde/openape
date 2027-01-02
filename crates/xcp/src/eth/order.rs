//! 仅用于已确认所有消息共享连续 CTR 的对端。缺口不允许静默跨越。
use openape_bus::BusError;
use std::collections::{HashMap, VecDeque};

#[derive(Default)]
pub(super) struct ReceiveQueue {
    pub ready: VecDeque<Vec<u8>>,
    next: Option<u16>,
    early: HashMap<u16, Vec<u8>>,
    failed: bool,
}

impl ReceiveQueue {
    pub fn check(&self) -> Result<(), BusError> {
        if self.failed {
            return Err(BusError::Transport("全局 CTR 不连续，请重新建链".into()));
        }
        Ok(())
    }

    pub fn timeout(&mut self) -> Result<(), BusError> {
        if !self.early.is_empty() {
            self.failed = true;
        }
        self.check()
    }

    pub fn push(&mut self, ctr: u16, data: &[u8]) -> Result<(), BusError> {
        let next = self.next.unwrap_or(ctr);
        let delta = ctr.wrapping_sub(next);
        // 至多暂存 128 条提前到达的消息，覆盖一拍 86 条 DTO。
        if delta > 128 || self.early.contains_key(&ctr) {
            self.failed = true;
            return Err(BusError::Transport(format!(
                "全局 CTR 期望 {next}，收到重复或越窗值 {ctr}"
            )));
        }
        if delta != 0 {
            self.early.insert(ctr, data.to_vec());
            return Ok(());
        }
        self.ready.push_back(data.to_vec());
        let mut next = next.wrapping_add(1);
        while let Some(data) = self.early.remove(&next) {
            self.ready.push_back(data);
            next = next.wrapping_add(1);
        }
        self.next = Some(next);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reorder_across_wrap() {
        let mut q = ReceiveQueue::default();
        for (ctr, b) in [(65534, 1), (1, 4), (0, 3), (65535, 2)] {
            q.push(ctr, &[b]).unwrap();
        }
        assert_eq!(
            q.ready.into_iter().flatten().collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
    }
    #[test]
    fn gaps_and_duplicates_fail_closed() {
        for invalid in [10, 140, 12] {
            let mut q = ReceiveQueue::default();
            q.push(10, &[1]).unwrap();
            q.push(12, &[2]).unwrap();
            assert!(q.push(invalid, &[3]).is_err());
            assert!(q.check().is_err());
        }
        let mut q = ReceiveQueue::default();
        q.push(10, &[1]).unwrap();
        q.push(12, &[2]).unwrap();
        assert!(q.timeout().is_err());
        assert!(q.check().is_err());
    }
}
