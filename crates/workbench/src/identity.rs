//! 跨视图共享数据时的身份和生命周期。持久键不含显示名和连接代次。
use std::collections::{HashMap, HashSet};

/// 工程内对象类别。
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum Kind {
    /// DBC 信号。
    Can,
    /// XCP 观测量。
    Observation,
    /// 可标定对象。
    Calibration,
    /// 标定轴。
    Axis,
}

/// 工程内持久身份。各字段来自工程配置，不使用显示名推断。
#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct DataKey {
    /// 工程身份。
    pub project: String,
    /// 数据源身份。
    pub source: String,
    /// 通道身份。
    pub channel: String,
    /// 对象类别。
    pub kind: Kind,
    /// 来源内的对象身份。
    pub object: String,
}

/// 连接代次变化后，旧事件不能再写入新历史。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Generation {
    /// 服务进程实例。
    pub instance: u64,
    /// 连接代次。
    pub epoch: u64,
    /// 已生效的配置版本。
    pub revision: u64,
}

struct Node<T> {
    generation: Generation,
    views: HashSet<u64>,
    value: T,
}

/// 视图引用共享的唯一数据节点。每次接收只需查找一次，无需遍历页面。
pub struct Registry<T>(HashMap<DataKey, Node<T>>);

impl<T> Default for Registry<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<T> Registry<T> {
    /// 第一份引用才创建订阅与历史。重复引用幂等，旧配置不能借挂新连接。
    pub fn attach(
        &mut self,
        key: DataKey,
        generation: Generation,
        view: u64,
        create: impl FnOnce() -> T,
    ) -> bool {
        let node = self.0.entry(key).or_insert_with(|| Node {
            generation,
            views: HashSet::new(),
            value: create(),
        });
        node.generation == generation && node.views.insert(view)
    }

    /// 仅最后一份引用离开时释放数据节点。
    pub fn detach(&mut self, key: &DataKey, view: u64) -> Option<T> {
        let node = self.0.get_mut(key)?;
        if !node.views.remove(&view) || !node.views.is_empty() {
            return None;
        }
        self.0.remove(key).map(|node| node.value)
    }

    /// 重连时保留页面引用并更换数据节点，拒绝过期的重连结果。
    pub fn replace(
        &mut self,
        key: &DataKey,
        old: Generation,
        new: Generation,
        create: impl FnOnce() -> T,
    ) -> bool {
        let Some(node) = self.0.get_mut(key) else {
            return false;
        };
        if node.generation != old || old == new {
            return false;
        }
        node.value = create();
        node.generation = new;
        true
    }

    /// 按当前代次投递。旧流迟到时返回空。
    pub fn receive(&mut self, key: &DataKey, generation: Generation) -> Option<&mut T> {
        self.0
            .get_mut(key)
            .filter(|n| n.generation == generation)
            .map(|n| &mut n.value)
    }

    /// 已登记的页面或图表按引用读取节点。
    pub fn get(&self, key: &DataKey, view: u64) -> Option<&T> {
        self.0
            .get(key)
            .filter(|n| n.views.contains(&view))
            .map(|n| &n.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_share_a_node_and_late_samples_cannot_cross_connections() {
        let mut r = Registry::default();
        let first = Generation {
            instance: 1,
            epoch: 1,
            revision: 1,
        };
        let next = Generation { epoch: 2, ..first };
        for kind in [Kind::Can, Kind::Observation, Kind::Calibration, Kind::Axis] {
            let a = DataKey {
                project: "p".into(),
                source: "ecu".into(),
                channel: "A".into(),
                kind,
                object: "rpm".into(),
            };
            let b = DataKey {
                channel: "B".into(),
                ..a.clone()
            };
            assert!(r.attach(a.clone(), first, 1, || vec![1]));
            assert!(r.attach(b.clone(), first, 1, || vec![2]));
            for view in 2..=50 {
                assert!(r.attach(a.clone(), first, view, || unreachable!()));
                assert!(!r.attach(a.clone(), first, view, || unreachable!()));
            }
            r.receive(&a, first).unwrap().push(3);
            assert_eq!(r.get(&a, 50), Some(&vec![1, 3]));
            assert_eq!(r.get(&b, 1), Some(&vec![2]));
            assert!(r.replace(&a, first, next, Vec::new));
            assert!(r.receive(&a, first).is_none());
            assert!(r.receive(&b, first).is_some());
            for view in 1..50 {
                assert!(r.detach(&a, view).is_none());
            }
            assert_eq!(r.detach(&a, 50), Some(vec![]));
            assert!(r.get(&a, 50).is_none());
        }
    }
}
