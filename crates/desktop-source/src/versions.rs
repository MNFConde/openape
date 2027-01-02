//! 离线标定版本树。只接受已读回的值或文件，不持有连接、写权或执行器。
//! 版本号只在同一份历史内有效。调用方应将审批绑定到具体文件摘要和版本号。
//!
//! 1. 用 [Snapshot::from_editor] 分别取得已读值和暂存值，或用
//!    [Snapshot::from_dataset] 导入原始快照。物理轴由调用方用 [Snapshot::with_layout]
//!    明确提供，缺少坐标时只能按索引比对。
//! 2. [History::new] 创建版本 0，[History::branch] 从同一基线追加多个分支。
//! 3. 用 [History::common_ancestor]、[History::preview]、[History::origins] 展示差异。
//!    普通入口只调用 [History::merge]。冲突须由人工逐项选择，调用方负责核验身份。
//! 4. 在副本上生成新版本，[History::save] 成功后才替换调用方的当前历史。
//!    [History::restore] 仅追加本地版本，不会修改工作台暂存区或设备。
pub mod command;
mod merge;
mod snapshot;
mod store;
#[cfg(test)]
mod tests;

pub use merge::{Change, Decision, Preview, Side, Source};
pub use openape_cal_core::SourceMode;
use serde::{Deserialize, Serialize};
pub use snapshot::{Axis, Cell, Item, Snapshot};

/// 可区分不兼容、缺少人工裁决及持久化失败的本地错误。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 快照、形状、地址或取值不合法。
    Invalid,
    /// 版本号不在当前历史内。
    Missing,
    /// 模式、单位、地址、类型或轴不一致。
    Incompatible,
    /// 基线不是唯一最近共同祖先。
    Ancestor,
    /// 尚有未人工裁决的单元。
    Conflict,
    /// 重复裁决或裁决了无冲突单元。
    Decision,
    /// 缺少来源、理由或内容过长。
    Attribution,
    /// 文件格式、摘要或历史重放失败。
    Corrupt,
    /// 存储文件读写失败。
    Storage,
    /// 文件已有其他分支的更新或正被保存。
    Stale,
    /// 版本、单元或文件超过上限。
    Limit,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "标定快照无效",
            Self::Missing => "找不到指定标定版本",
            Self::Incompatible => "模式、地址、单位、类型或轴不兼容",
            Self::Ancestor => "需要唯一最近共同祖先",
            Self::Conflict => "仍有单元需要人工裁决",
            Self::Decision => "存在重复或无关裁决",
            Self::Attribution => "请填写有效来源和理由",
            Self::Corrupt => "标定版本文件损坏或格式不支持",
            Self::Storage => "标定版本文件读写失败",
            Self::Stale => "版本文件已变化或正在保存，请重新打开",
            Self::Limit => "标定版本超出容量限制",
        })
    }
}
impl std::error::Error for Error {}

type Result<T> = std::result::Result<T, Error>;

fn text(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control)
}

/// 版本来源。还原仅复制目标快照，不修改或删除既有版本。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum Operation {
    /// 初始只读快照。
    Baseline,
    /// 从指定父版本派生。
    Branch {
        /// 父版本。
        parent: usize,
    },
    /// 合并的两个父版本和逐单元裁决。
    Merge {
        /// 唯一最近共同祖先。
        base: usize,
        /// 左侧版本。
        left: usize,
        /// 右侧版本。
        right: usize,
        /// 人工裁决。
        decisions: Vec<Decision>,
    },
    /// 还原点。
    Restore {
        /// 还原前的版本。
        parent: usize,
        /// 复制值的版本。
        target: usize,
    },
}

/// 已发布的本地版本。通过 History 仅暴露共享引用。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    /// 从零开始，追加后不复用。
    pub id: usize,
    /// 操作和父版本。
    pub operation: Operation,
    /// 记录来源或人工裁决人。
    pub author: String,
    /// 变更理由。
    pub reason: String,
    /// 该版本的完整只读数据。
    pub snapshot: Snapshot,
}
impl Revision {
    /// 合并时的逐单元理由。
    pub fn decisions(&self) -> &[Decision] {
        match &self.operation {
            Operation::Merge { decisions, .. } => decisions,
            _ => &[],
        }
    }
}

/// 只追加的本地版本历史。版本 0 始终是不可变基线。
#[derive(Clone, Debug, PartialEq)]
pub struct History {
    revisions: Vec<Revision>,
    encoded_size: usize,
}

impl History {
    /// 建立不可变基线。
    pub fn new(snapshot: Snapshot, author: &str, reason: &str) -> Result<Self> {
        let mut history = Self {
            revisions: Vec::new(),
            encoded_size: store::EMPTY_SIZE,
        };
        history.append(snapshot, Operation::Baseline, author, reason)?;
        Ok(history)
    }

    /// 全部版本，按创建顺序排列。
    pub fn revisions(&self) -> &[Revision] {
        &self.revisions
    }

    /// 取得指定版本，不改变当前历史。
    pub fn get(&self, id: usize) -> Result<&Revision> {
        self.revisions.get(id).ok_or(Error::Missing)
    }

    /// 从任一版本派生同布局分支。不同模式或布局应分别建立基线。
    pub fn branch(
        &mut self,
        parent: usize,
        snapshot: Snapshot,
        author: &str,
        reason: &str,
    ) -> Result<usize> {
        self.get(parent)?.snapshot.compatible(&snapshot)?;
        self.append(snapshot, Operation::Branch { parent }, author, reason)
    }

    /// 在 parent 之后追加还原版本，原有分支仍可读取。
    pub fn restore(
        &mut self,
        parent: usize,
        target: usize,
        author: &str,
        reason: &str,
    ) -> Result<usize> {
        self.get(parent)?;
        let snapshot = self.get(target)?.snapshot.clone();
        self.append(
            snapshot,
            Operation::Restore { parent, target },
            author,
            reason,
        )
    }

    fn append(
        &mut self,
        snapshot: Snapshot,
        operation: Operation,
        author: &str,
        reason: &str,
    ) -> Result<usize> {
        let id = self.revisions.len();
        if id >= 1024 {
            return Err(Error::Limit);
        }
        if !text(author) || !text(reason) {
            return Err(Error::Attribution);
        }
        snapshot.validate()?;
        let revision = Revision {
            id,
            operation,
            author: author.into(),
            reason: reason.into(),
            snapshot,
        };
        self.encoded_size = store::appended_size(self.encoded_size, &revision)?;
        self.revisions.push(revision);
        Ok(id)
    }
}
