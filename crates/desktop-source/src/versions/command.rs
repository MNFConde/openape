//! 主通道离线版本命令。审批入口只能发起合并，人工裁决没有对应的网络请求类型。
mod input;
mod output;
pub use output::display_value;
#[cfg(test)]
mod tests;

use super::{Decision, Error, History, Operation, Preview, Side, Snapshot, Source};
use crate::version_request::{Reason, Request};
pub use input::Inputs;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

/// 版本和变化单元的单页上限。
pub const PAGE: usize = 16;

/// 命令失败均使用固定的脱敏诊断。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// 参数错误。
    Argument,
    /// 尚未选择标定模式。
    Mode,
    /// 编辑器没有读回值。
    Empty,
    /// 操作依赖发生变化。
    Changed,
    /// 已有基线。
    Exists,
    /// 未保存的版本不能直接丢弃。
    Dirty,
    /// 尚有人工裁决。
    Reviewing,
    /// 本机未明确指定有效目录。
    Folder,
    /// 标定编辑器正忙。
    Busy,
    /// 本机审计不可用。
    Audit,
    /// 结果已发布但未能确认审计。
    Unknown,
    /// 版本模型拒绝。
    Model(Error),
}
impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::Model(e)
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::Argument => return f.write_str("MCP_ARGUMENT: 请输入有效的版本和分页参数"),
            Self::Mode => "请先在版本面板选择仅 ELF 或带 A2L",
            Self::Empty => "请先返回主通道标定编辑器读取参数",
            Self::Changed => "依赖已变化，请重新预览并批准",
            Self::Exists => "基线不可覆盖，请从已有版本派生",
            Self::Dirty => "请先保存当前历史",
            Self::Reviewing => "请人工完成或取消待裁决的合并",
            Self::Folder => "请在本机指定已有的本地绝对目录",
            Self::Busy => "编辑器忙或有未确认写入",
            Self::Audit => "无法建立本地操作记录",
            Self::Unknown => return f.write_str("MCP_UNKNOWN: 请人工核对版本历史，禁止自动重试"),
            Self::Model(e) => return write!(f, "MCP_STOP: {e}"),
        };
        write!(f, "MCP_STOP: {message}")
    }
}
impl std::error::Error for Failure {}

type Result<T> = std::result::Result<T, Failure>;

struct Review {
    plan: Preview,
    conflicts: Vec<usize>,
    choices: BTreeMap<usize, Decision>,
    context: String,
}

/// 单窗口版本会话，历史与冲突选择均不持有写入设备的能力。
#[derive(Default)]
pub struct Desk {
    history: Option<History>,
    published: Option<(std::path::PathBuf, usize)>,
    dirty: bool,
    review: Option<Review>,
    serial: u64,
    rows: Vec<String>,
}

impl Desk {
    /// 当前只读历史。
    pub fn history(&self) -> Option<&History> {
        self.history.as_ref()
    }
    /// 是否有未保存的版本。
    pub fn dirty(&self) -> bool {
        self.dirty
    }
    /// 供人工本机查看，不用于 MCP 回执。
    pub fn rows(&self) -> &[String] {
        &self.rows
    }
    /// 本次合并待审的变化单元及已选择项。序号取自 changes。
    pub fn review(&self) -> Option<(&Preview, &BTreeMap<usize, Decision>)> {
        self.review.as_ref().map(|r| (&r.plan, &r.choices))
    }
    /// 冻结编辑器、上下文、文件状态、版本历史和交互代次。
    pub fn fingerprint(&self, input: &Inputs) -> Result<String> {
        let history = self
            .history
            .as_ref()
            .map(History::fingerprint)
            .transpose()?;
        Ok(input::digest(&(
            self.serial,
            history,
            self.dirty,
            input.context(),
            &input.file_hash,
        )))
    }

    /// 仅在外层已展示、批准并重新核对请求与冻结指纹之后调用。没有裁决入口。
    pub fn approved(
        &mut self,
        request: Request,
        inputs: &Inputs,
        expected: &str,
    ) -> Result<String> {
        if self.fingerprint(inputs)? != expected {
            return Err(Failure::Changed);
        }
        self.execute(request, inputs, "approved-mcp")
    }

    /// 人工按钮的本机操作入口，与批准后的 MCP 共用执行逻辑。
    pub fn manual(
        &mut self,
        request: Request,
        inputs: &Inputs,
        history_dir: &Path,
    ) -> Result<String> {
        crate::assist::manual::local(
            history_dir,
            openape_proto::AssistedAction::CalibrationVersions { request },
            Failure::Audit,
            Failure::Unknown,
            || self.execute(request, inputs, "desktop"),
        )
    }

    fn execute(&mut self, request: Request, inputs: &Inputs, author: &str) -> Result<String> {
        request.validate().map_err(|_| Failure::Argument)?;
        if self.review.is_some()
            && !matches!(request, Request::History { .. } | Request::Preview { .. })
        {
            return Err(Failure::Reviewing);
        }
        if matches!(request, Request::Baseline {} | Request::Branch { .. })
            && inputs.editor.drafts.is_empty()
        {
            return Err(Failure::Empty);
        }
        let result = match request {
            Request::Baseline {} => self.baseline(inputs, author),
            Request::Branch { parent, reason } => self.branch(inputs, parent, reason, author),
            Request::Restore { parent, target } => self.restore(parent, target, author),
            Request::History { offset } => self.list(offset.into()),
            Request::Preview {
                base,
                left,
                right,
                offset,
            } => {
                let plan = self.plan(base, left, right)?;
                self.show_plan(&plan, offset as usize, false)
            }
            Request::Merge { base, left, right } => {
                let plan = self.plan(base, left, right)?;
                self.begin_merge(plan, inputs, author)
            }
            Request::Save {} => self.save(inputs),
            Request::Open {} => self.open(inputs),
        }?;
        self.serial = self.serial.wrapping_add(1);
        Ok(result.to_string())
    }

    fn baseline(&mut self, inputs: &Inputs, author: &str) -> Result<Value> {
        if self.history.is_some() {
            return Err(Failure::Exists);
        }
        let base = Snapshot::from_editor(&inputs.editor, inputs.mode, false)?;
        self.history = Some(History::new(base, author, "读取基线")?);
        Ok(self.changed(0))
    }

    fn branch(
        &mut self,
        inputs: &Inputs,
        parent: u16,
        reason: Reason,
        author: &str,
    ) -> Result<Value> {
        let snapshot = Snapshot::from_editor(&inputs.editor, inputs.mode, true)?;
        let id = self
            .edit()?
            .branch(parent.into(), snapshot, author, reason.label())?;
        Ok(self.changed(id))
    }

    fn restore(&mut self, parent: u16, target: u16, author: &str) -> Result<Value> {
        let id = self
            .edit()?
            .restore(parent.into(), target.into(), author, "本地还原")?;
        Ok(self.changed(id))
    }

    fn plan(&self, base: u16, left: u16, right: u16) -> Result<Preview> {
        let h = self.history.as_ref().ok_or(Error::Missing)?;
        Ok(h.preview(base.into(), left.into(), right.into())?)
    }

    fn edit(&mut self) -> Result<&mut History> {
        self.history.as_mut().ok_or(Error::Missing.into())
    }

    fn changed(&mut self, id: usize) -> Value {
        self.dirty = true;
        self.rows = vec![format!(
            "已追加本地版本 {id}，请保存。工作台暂存值和 ECU 未改变。"
        )];
        json!({"status":"ok","version":id,"dirty":true})
    }

    fn begin_merge(&mut self, plan: Preview, inputs: &Inputs, author: &str) -> Result<Value> {
        let conflicts: Vec<_> = plan
            .changes
            .iter()
            .enumerate()
            .filter_map(|(row, c)| (c.source == Source::Conflict).then_some(row))
            .collect();
        if !conflicts.is_empty() {
            let output = self.show_plan(&plan, 0, true)?;
            self.review = Some(Review {
                plan,
                conflicts,
                choices: BTreeMap::new(),
                context: inputs.context(),
            });
            return Ok(output);
        }
        let id = self
            .edit()?
            .merge(plan.base, plan.left, plan.right, author, "无冲突合并")?;
        Ok(self.changed(id))
    }

    /// 仅由人工左右按钮调用，不能由请求对象构造。
    pub fn choose(&mut self, row: usize, side: Side, reason: Reason) -> Result<()> {
        let review = self.review.as_mut().ok_or(Error::Missing)?;
        let change = review.plan.changes.get(row).ok_or(Error::Missing)?;
        if change.source != Source::Conflict {
            return Err(Error::Decision.into());
        }
        review.choices.insert(
            row,
            Decision::new(&change.symbol, change.index, side, reason.label()),
        );
        self.serial = self.serial.wrapping_add(1);
        Ok(())
    }

    /// 放弃本机待裁决合并，不改动版本树。
    pub fn cancel_review(&mut self) {
        self.review = None;
        self.rows.clear();
        self.serial = self.serial.wrapping_add(1);
    }

    /// 仅由人工明确提交。重新校验依赖及全部裁决后一次性追加。
    pub fn commit_review(&mut self, inputs: &Inputs, history_dir: &Path) -> Result<String> {
        let review = self.review.as_ref().ok_or(Error::Missing)?;
        if inputs.context() != review.context {
            return Err(Failure::Changed);
        }
        let (base, left, right) = (review.plan.base, review.plan.left, review.plan.right);
        let decisions: Vec<_> = review.choices.values().cloned().collect();
        let request = Request::Merge {
            base: base as u16,
            left: left as u16,
            right: right as u16,
        };
        crate::assist::manual::local(
            history_dir,
            openape_proto::AssistedAction::CalibrationVersions { request },
            Failure::Audit,
            Failure::Unknown,
            || {
                let id = self.edit()?.merge_reviewed(
                    base,
                    left,
                    right,
                    &decisions,
                    "desktop",
                    "逐单元人工裁决",
                )?;
                self.cancel_review();
                Ok(self.changed(id).to_string())
            },
        )
    }

    fn save(&mut self, inputs: &Inputs) -> Result<Value> {
        let path = inputs.path()?;
        let floor = self
            .published
            .as_ref()
            .filter(|(p, _)| p == path)
            .map_or(0, |(_, size)| *size);
        let history = self.history.as_ref().ok_or(Error::Missing)?;
        history.save_checked(path, Some(&inputs.file_hash), floor)?;
        self.published = Some((path.to_owned(), history.encoded_size));
        self.dirty = false;
        self.rows = vec!["已同步保存 openape.versions".into()];
        Ok(json!({"status":"saved","dirty":false}))
    }

    fn open(&mut self, inputs: &Inputs) -> Result<Value> {
        if self.dirty {
            return Err(Failure::Dirty);
        }
        let history = History::open(inputs.path()?)?;
        if inputs.file_hash.as_ref() != Some(&history.fingerprint()?) {
            return Err(Failure::Changed);
        }
        let path = inputs.path()?;
        if self.published.as_ref().is_some_and(|(p, _)| p == path)
            && let Some(known) = &self.history
            && !history.extends(known)?
        {
            return Err(Error::Stale.into());
        }
        self.published = Some((path.to_owned(), history.encoded_size));
        self.history = Some(history);
        self.list(0)
    }
}
