//! 桌面标定编辑客户端。界面只提交符号文本，协议类型与写权元数据在此终止。

mod failure;
pub use failure::EditorError;

use crate::recording::{TimelineEvent, TimelineOutcome, TimelineSource};
use openape_diag::ExecutionState;
use openape_proto::{
    self as p, calibration_client::CalibrationClient,
    calibration_view_client::CalibrationViewClient, catalog_client::CatalogClient,
    write_lease_client::WriteLeaseClient,
};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use tonic::{
    Request,
    metadata::MetadataValue,
    transport::{Channel, Endpoint},
};

const LEASE_HEADER: &str = "x-openape-lease";
const ASCII_HEADER: &str = "x-openape-ascii";
const RAW_HEX_HEADER: &str = "x-openape-raw-hex";
const MIN_HEADER: &str = "x-openape-min";
const MAX_HEADER: &str = "x-openape-max";
const ACTOR_NAME: &str = "desktop";
const MCP_ACTOR_KIND: &str = "ai";
const MCP_ACTOR_NAME: &str = "mcp";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
const LEASE_RECOVERY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BATCH_ITEMS: usize = 256;
const MAX_PREVIEW_BYTES: usize = 16 * 1024;
const MAX_RAW_METADATA_BYTES: usize = 4096;

/// 标定量读取附带的展示与校验元数据。
///
/// 字段来自 `CalibrationView.ReadValues` 的响应头：`x-openape-ascii=1`、
/// `x-openape-raw-hex`（仅小项）以及可选的 `x-openape-min` / `x-openape-max`。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CalibrationMetadata {
    ascii: bool,
    unit: String,
    raw: Option<Vec<u8>>,
    min: Option<f64>,
    max: Option<f64>,
}

impl CalibrationMetadata {
    /// 构造元数据；非有限量程会被丢弃。
    pub fn new(ascii: bool, raw: Option<Vec<u8>>, min: Option<f64>, max: Option<f64>) -> Self {
        Self {
            ascii,
            unit: String::new(),
            raw,
            min: min.filter(|value| value.is_finite()),
            max: max.filter(|value| value.is_finite()),
        }
    }

    /// 从此次读回取得的物理单位，未声明时为空。
    pub fn unit(&self) -> &str {
        &self.unit
    }

    /// 是否为 ASCII 标定量。
    pub fn ascii(&self) -> bool {
        self.ascii
    }

    /// 响应头携带的小项原始字节。
    pub fn raw(&self) -> Option<&[u8]> {
        self.raw.as_deref()
    }

    /// 有效的可选量程界限；上下限颠倒时视为未声明量程。
    pub fn bounds(&self) -> (Option<f64>, Option<f64>) {
        match (self.min, self.max) {
            (Some(min), Some(max)) if min > max => (None, None),
            bounds => bounds,
        }
    }

    /// 同时具备有效上下限时返回闭区间量程。
    pub fn range(&self) -> Option<(f64, f64)> {
        match self.bounds() {
            (Some(min), Some(max)) => Some((min, max)),
            _ => None,
        }
    }

    /// 供界面展示的量程文本。
    pub fn range_label(&self) -> String {
        match self.bounds() {
            (Some(min), Some(max)) => format!("[{min}, {max}]"),
            (Some(min), None) => format!("≥ {min}"),
            (None, Some(max)) => format!("≤ {max}"),
            (None, None) => "-".to_owned(),
        }
    }

    /// 小项原始字节的小写空格分隔十六进制文本。
    pub fn raw_hex(&self) -> Option<String> {
        self.raw.as_ref().map(|bytes| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
    }

    /// 写入提交后清除已过期的原始字节展示，直至重新读取。
    pub fn clear_raw(&mut self) {
        self.raw = None;
    }
}

/// ASCII 转换或校验失败的位置与原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsciiError {
    /// 出错的 0 起始值索引或字符索引。
    pub index: usize,
    /// 可直接展示的原因。
    pub reason: String,
}

impl std::fmt::Display for AsciiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "第 {} 项：{}", self.index + 1, self.reason)
    }
}

impl std::error::Error for AsciiError {}

/// 校验一个物理值是否是可打印 ASCII 字节或尾零，并返回对应字节。
pub fn ascii_byte(value: f64) -> Result<u8, String> {
    if !value.is_finite() || value.fract() != 0.0 || !(0.0..=255.0).contains(&value) {
        return Err(format!("不是 0..=255 的整数字节：{value}"));
    }
    let byte = value as u8;
    if byte != 0 && !(0x20..=0x7E).contains(&byte) {
        return Err(format!("0x{byte:02X} 不是可打印 ASCII（0x20..0x7E）"));
    }
    Ok(byte)
}

/// 校验完整 ASCII 字节序列并返回原始字节。
///
/// 合法内容为可打印 ASCII（0x20..=0x7E）前缀，后接任意个尾零；尾零后不得再出现非零字节。
pub fn ascii_bytes_from_values(values: &[f64]) -> Result<Vec<u8>, AsciiError> {
    let mut bytes = Vec::with_capacity(values.len());
    let mut terminated = false;
    for (index, &value) in values.iter().enumerate() {
        let byte = ascii_byte(value).map_err(|reason| AsciiError { index, reason })?;
        if byte == 0 {
            terminated = true;
        } else if terminated {
            return Err(AsciiError {
                index,
                reason: format!("0x{byte:02X} 位于尾零之后"),
            });
        }
        bytes.push(byte);
    }
    Ok(bytes)
}

/// 校验并解码 ASCII 物理值为文本预览。
pub fn ascii_text_from_values(values: &[f64]) -> Result<String, AsciiError> {
    let bytes = ascii_bytes_from_values(values)?;
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    Ok(bytes[..end].iter().map(|&byte| char::from(byte)).collect())
}

/// 把可打印 ASCII 字符串转为定长物理值数组，不足部分补尾零。
///
/// 字符串超过选区长度时拒绝，不静默截断。
pub fn ascii_values_from_text(text: &str, cells: usize) -> Result<Vec<f64>, AsciiError> {
    let mut bytes = Vec::with_capacity(text.len());
    for (index, character) in text.chars().enumerate() {
        if character != ' ' && !character.is_ascii_graphic() {
            return Err(AsciiError {
                index,
                reason: format!("字符 {character:?} 不是可打印 ASCII（0x20..0x7E）"),
            });
        }
        bytes.push(character as u8);
    }
    if bytes.is_empty() {
        return Err(AsciiError {
            index: 0,
            reason: "ASCII 字符串为空".to_owned(),
        });
    }
    if bytes.len() > cells {
        return Err(AsciiError {
            index: cells,
            reason: format!("字符串长度 {} 超过选区 {cells} 格，不能截断", bytes.len()),
        });
    }
    bytes.resize(cells, 0);
    Ok(bytes.into_iter().map(f64::from).collect())
}

/// 标定窗发起的单项动作。
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// 查询写权持有人和工程标定量列表。
    Inspect,
    /// 以已配置的 actor 身份申请写权，不执行接管；重新申请保留本地草稿。
    Acquire,
    /// 释放当前写权。
    Release,
    /// 按空白分隔的符号列表逐个读取物理值。
    Read(String),
    /// 提交由读取结果编辑得到的多行文本。
    Commit(String),
}

/// 标定编辑状态。持有本机端口、写权令牌、首次读取的原始形状与值，以及有序暂存修改。
pub struct Editor {
    pending_correlation: Option<String>,
    commits: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    timed_commits: Option<tokio::sync::mpsc::UnboundedSender<(Option<u64>, String)>>,
    non_success_events: Option<tokio::sync::mpsc::UnboundedSender<TimelineEvent>>,
    port: u16,
    actor_kind: &'static str,
    actor_name: &'static str,
    token: Option<String>,
    lease_seen: Option<(String, u64, std::time::Instant)>,
    drafts: HashMap<String, p::CalibrationValues>,
    metadata: HashMap<String, CalibrationMetadata>,
    staged: Vec<p::CalibrationValues>,
}

/// 对仍持有 daemon 写权的 [`Editor`] 做所有权保护。
///
/// 调用方显式通过 [`Self::into_editor`] 取回编辑器时解除保护；通道关闭、
/// 接收端丢弃或任务取消时，拥有者在该对象析构时异步尝试释放写权。
pub struct EditorLease(Option<Editor>, tokio::runtime::Handle);

impl EditorLease {
    pub(crate) fn new(editor: Editor) -> Self {
        Self(Some(editor), tokio::runtime::Handle::current())
    }

    pub(crate) fn editor_mut(&mut self) -> Option<&mut Editor> {
        self.0.as_mut()
    }

    /// 归还编辑器所有权，不再在析构时自动释放写权。
    pub fn into_editor(mut self) -> Option<Editor> {
        self.0.take()
    }
}

impl Drop for EditorLease {
    fn drop(&mut self) {
        let Some(mut editor) = self.0.take() else {
            return;
        };
        if !editor.has_lease() {
            return;
        }
        // GPUI 接收端可能在 Tokio 上下文之外关闭，使用借出时的运行时。
        self.1.spawn(async move {
            let _ = editor.run_detailed(Action::Release).await;
        });
    }
}

/// 标定编辑器在某一时刻的只读快照。
///
/// 快照只复制当前授权对象、元数据与暂存批次，不包含连接地址、写权令牌或
/// 界面自由文本。人工批准后用于核对状态未变并执行只读试算。
#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationSnapshot {
    pub(crate) drafts: HashMap<String, p::CalibrationValues>,
    pub(crate) metadata: HashMap<String, CalibrationMetadata>,
    pub(crate) staged: Vec<p::CalibrationValues>,
}

impl CalibrationSnapshot {
    /// 指定符号是否已有读取基线。
    #[must_use]
    pub fn contains_draft(&self, symbol: &str) -> bool {
        self.drafts.contains_key(symbol)
    }

    /// 当前暂存批次按首次暂存顺序排列的符号。
    #[must_use]
    pub fn staged_symbols(&self) -> Vec<String> {
        self.staged
            .iter()
            .map(|value| value.symbol.clone())
            .collect()
    }

    /// 当前暂存批次是否为空。
    #[must_use]
    pub fn staged_is_empty(&self) -> bool {
        self.staged.is_empty()
    }

    pub(crate) fn staged_batch(&self) -> Result<Vec<p::CalibrationValues>, String> {
        if self.staged.is_empty() {
            return Err("当前没有暂存修改".into());
        }
        Ok(self.staged.clone())
    }

    pub(crate) fn staged_preview(
        &self,
        edits: &[p::CalibrationEdit],
    ) -> Result<StagedPreview, EditorError> {
        let mut seen = HashSet::new();
        let mut projected = self.staged.len();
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
            let exists = self
                .staged
                .iter()
                .any(|staged| staged.symbol == edit.symbol);
            match (exists, retains_change) {
                (true, false) => projected -= 1,
                (false, true) => projected += 1,
                _ => {}
            }
            if projected > MAX_BATCH_ITEMS {
                return Err(format!("一次最多暂存 {MAX_BATCH_ITEMS} 项").into());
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
        Ok(StagedPreview {
            projected_items: projected,
            items,
        })
    }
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

fn comparison_report(json: String) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_str(&json).map_err(|_| "差异回执无法解析")?;
    let data = &value["data"];
    let items = data["items"].as_array().ok_or("差异回执缺少条目")?;
    let mut result = format!(
        "共 {} 项差异，显示 {} 项",
        data["total_differences"],
        items.len()
    );
    for item in items {
        let label = if item["in_reference"] == false || item["in_left"] == false {
            "仅右侧"
        } else if item["in_working"] == false || item["in_right"] == false {
            "仅左侧"
        } else {
            "内容不同"
        };
        result.push_str(&format!(
            "\n{} · {label}",
            item["symbol"].as_str().ok_or("回执缺少标定量")?
        ));
    }
    Ok(result)
}

impl Editor {
    /// 对比两份内联数据集，不接受文件路径或设备连接参数。
    pub fn compare_datasets(left: &str, right: &str) -> Result<String, String> {
        if left.len() + right.len() > openape_proto::ASSIST_LINE_LIMIT {
            return Err("数据集过大".into());
        }
        let action = p::AssistedAction::CalibrationDatasetDiff {
            left: serde_json::from_str(left).map_err(|_| "左侧数据集 JSON 格式错误")?,
            right: serde_json::from_str(right).map_err(|_| "右侧数据集 JSON 格式错误")?,
        };
        openape_proto::validate_view_action(&action)?;
        let p::AssistedAction::CalibrationDatasetDiff { left, right } = action else {
            return Err("数据集参数无效".into());
        };
        comparison_report(crate::calibration_tools::dataset_diff(&left, &right)?)
    }

    /// 仅使用本机已持有的写权。daemon 在同一独占操作内切页、恢复并读回。
    pub async fn compare_pages(&mut self, reference: u8, working: u8) -> Result<String, String> {
        if !self.has_lease() {
            return Err("请先申请本通道写权".into());
        }
        let result =
            crate::calibration_tools::page_diff_with_editor(self, reference, working).await?;
        comparison_report(result).map(|text| format!("已恢复原标定页 · {text}"))
    }

    /// 为成功的整次写入发送一条变更通知。失败、预检和单纯读取不会触发。
    pub fn with_commits(mut self, commits: tokio::sync::mpsc::UnboundedSender<String>) -> Self {
        self.commits = Some(commits);
        self
    }

    /// 为成功的整次写入发送一条带回读采集时间的变更通知；旧服务时间为 None。
    pub fn with_timed_commits(
        mut self,
        commits: tokio::sync::mpsc::UnboundedSender<(Option<u64>, String)>,
    ) -> Self {
        self.timed_commits = Some(commits);
        self
    }

    /// 绑定失败及回滚事件接收端，不改变成功提交的元组通知。
    pub fn with_non_success_events(
        mut self,
        events: tokio::sync::mpsc::UnboundedSender<TimelineEvent>,
    ) -> Self {
        self.non_success_events = Some(events);
        self
    }

    /// 创建指向本机 daemon 的编辑器。
    pub fn new(port: u16) -> Self {
        Self {
            port,
            commits: None,
            timed_commits: None,
            non_success_events: None,
            pending_correlation: None,
            actor_kind: "human",
            actor_name: ACTOR_NAME,
            token: None,
            lease_seen: None,
            drafts: HashMap::new(),
            metadata: HashMap::new(),
            staged: Vec::new(),
        }
    }

    /// 创建以 AI 身份申请写权的编辑器，供 MCP 调用并与人工审计区分。
    pub fn for_mcp(port: u16) -> Self {
        Self {
            actor_kind: MCP_ACTOR_KIND,
            actor_name: MCP_ACTOR_NAME,
            ..Self::new(port)
        }
    }

    /// 为临时标定工具申请写权。申请期限覆盖 daemon 默认 30 秒租约，
    /// 允许调用方取消等待后在后台接管并立即释放迟到授出的写权。
    pub(crate) async fn acquire_for_mcp(port: u16) -> Result<Self, EditorError> {
        if port == 0 {
            return Err(EditorError::plain("主通道端口无效"));
        }
        let mut editor = Self::for_mcp(port);
        let channel = editor.channel_with_timeout(LEASE_RECOVERY_TIMEOUT).await?;
        editor.request_lease(&channel).await?;
        Ok(editor)
    }

    /// 捕获当前已授权对象、读取基线、元数据与暂存批次，供人工审批后核对。
    #[must_use]
    pub fn snapshot(&self) -> CalibrationSnapshot {
        CalibrationSnapshot {
            drafts: self.drafts.clone(),
            metadata: self.metadata.clone(),
            staged: self.staged.clone(),
        }
    }

    /// 最近成功读取的维度与物理值。已暂存项与设备不一致时拒绝整批重读。
    pub fn draft(&self, symbol: &str) -> Option<(&[u32], &[f64])> {
        self.drafts
            .get(symbol)
            .map(|v| (v.shape.as_slice(), v.values.as_slice()))
    }

    /// 最近成功读取的附加元数据；未携带响应头时返回空元数据。
    pub fn metadata(&self, symbol: &str) -> Option<&CalibrationMetadata> {
        self.metadata.get(symbol)
    }

    /// 读取已暂存的编辑值，供重开网格时叠加在设备基线上。
    pub fn staged_values(&self, symbol: &str) -> Option<&[f64]> {
        self.staged
            .iter()
            .find(|value| value.symbol == symbol)
            .map(|value| value.values.as_slice())
    }

    /// 原子校验并暂存输入中的修改，返回暂存后的总项数。
    ///
    /// 暂存按符号首次进入的顺序排列；重复符号原位更新。输入中恢复为原始值的符号会撤销暂存。
    pub fn stage(&mut self, input: &str) -> Result<usize, String> {
        self.stage_detailed(input).map_err(EditorError::into_text)
    }

    /// 与 [`Self::stage`] 相同，同时返回本机量程预检生成的共享诊断。
    pub fn stage_detailed(&mut self, input: &str) -> Result<usize, EditorError> {
        let edits = parse_edits(input, &self.drafts, &self.metadata)?;
        let mut projected = self.staged.len();
        for edit in &edits {
            let exists = self
                .staged
                .iter()
                .any(|staged| staged.symbol == edit.symbol);
            match (exists, edit.changed) {
                (true, false) => projected -= 1,
                (false, true) => projected += 1,
                _ => {}
            }
        }
        if projected > MAX_BATCH_ITEMS {
            return Err(format!("一次最多暂存 {MAX_BATCH_ITEMS} 项").into());
        }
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

    /// 按首次暂存顺序渲染全部暂存修改，供预览、二次确认和既有提交入口使用。
    pub fn staged_text(&self) -> String {
        self.staged
            .iter()
            .map(render_values)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 移除指定符号的暂存修改；原先存在时返回 `true`。
    pub fn unstage(&mut self, symbol: &str) -> bool {
        let Some(index) = self
            .staged
            .iter()
            .position(|staged| staged.symbol == symbol)
        else {
            return false;
        };
        self.staged.remove(index);
        true
    }

    /// 丢弃全部暂存修改，不影响首次读取基线。
    pub fn clear_staged(&mut self) {
        self.staged.clear();
    }

    /// 在本机生成确认清单，不发送请求。未改动的整项不进入批次；超长时给出逐项差分摘要。
    pub fn preview(&self, input: &str) -> Result<String, String> {
        self.preview_detailed(input).map_err(EditorError::into_text)
    }

    /// 与 [`Self::preview`] 相同，同时返回本机量程预检生成的共享诊断。
    pub fn preview_detailed(&self, input: &str) -> Result<String, EditorError> {
        let values = parse_commit(input, &self.drafts, &self.metadata)?;
        Ok(render_preview(&values, &self.drafts))
    }

    /// 执行一个动作；动作、RPC 与连接均受限时，不自动重试。
    pub async fn run(&mut self, action: Action) -> Result<String, String> {
        self.run_detailed(action)
            .await
            .map_err(EditorError::into_text)
    }

    /// 与 [`Self::run`] 相同，保留可跨入口传输的共享诊断。
    ///
    /// 批次已经发出后若在时限内没有回执，会标记为结果未知并作废旧草稿；写批
    /// 尚未发出的提交前超时不会作废草稿，也不会误报为结果未知。
    pub async fn run_detailed(&mut self, action: Action) -> Result<String, EditorError> {
        let commit = matches!(&action, Action::Commit(_));
        self.pending_correlation = None;
        match tokio::time::timeout(ACTION_TIMEOUT, self.execute(action)).await {
            Ok(result) => result,
            Err(_) if commit => Err(self.take_timeout_error()),
            Err(_) => Err(failure::operation_timeout_error()),
        }
    }

    /// 在外部取消 [`Self::run_detailed`] 或写批详细接口后，消费本次提交状态并生成超时错误。
    ///
    /// 若核查码已经生成，表示写批请求可能已发出：清除旧草稿、标为结果未知并禁止
    /// 自动重试。否则只保留草稿并返回明确的提交前超时。
    pub fn take_timeout_error(&mut self) -> EditorError {
        match self.pending_correlation.take() {
            Some(reference) => {
                self.clear_edits();
                failure::unknown_write_error(&reference)
            }
            None => failure::before_send_timeout_error(),
        }
    }

    async fn execute(&mut self, action: Action) -> Result<String, EditorError> {
        match action {
            Action::Inspect => self.inspect().await,
            Action::Acquire => self.acquire().await,
            Action::Release => self.release().await,
            Action::Read(input) => self.read(input).await,
            Action::Commit(input) => self.commit(input).await,
        }
    }

    async fn inspect(&mut self) -> Result<String, EditorError> {
        let channel = self.channel().await?;
        let mut lease = WriteLeaseClient::new(channel.clone());
        let started = std::time::Instant::now();
        let holder = lease
            .get_holder(Request::new(p::Empty {}))
            .await
            .map_err(classify_status)?
            .into_inner();
        self.observe_holder(Some(&holder), started);
        let mut catalog = CatalogClient::new(channel);
        let items = catalog
            .list_characteristics(Request::new(p::Empty {}))
            .await
            .map_err(classify_status)?
            .into_inner();
        Ok(render_inspect(&holder, &items))
    }

    async fn acquire(&mut self) -> Result<String, EditorError> {
        let channel = self.channel().await?;
        let grant = self.request_lease(&channel).await?;
        Ok(match grant.holder {
            Some(holder) => format!("已取得写权: {}", render_holder(&holder)),
            None => "已取得写权".to_owned(),
        })
    }

    async fn request_lease(&mut self, channel: &Channel) -> Result<p::LeaseGrant, EditorError> {
        let mut client = WriteLeaseClient::new(channel.clone());
        let started = std::time::Instant::now();
        let grant = client
            .acquire(Request::new(p::ActorRequest {
                kind: self.actor_kind.to_owned(),
                name: self.actor_name.to_owned(),
            }))
            .await
            .map_err(classify_status)?
            .into_inner();
        if grant.token.is_empty() {
            return Err("daemon 返回了空写权令牌".into());
        }
        self.observe_holder(grant.holder.as_ref(), started);
        self.token = Some(grant.token.clone());
        Ok(grant)
    }

    async fn release(&mut self) -> Result<String, EditorError> {
        let token = self.require_lease()?;
        let channel = self.channel().await?;
        let mut client = WriteLeaseClient::new(channel);
        client
            .release(signed(p::Empty {}, &token)?)
            .await
            .map_err(classify_status)?;
        self.token = None;
        self.lease_seen = None;
        self.clear_edits();
        Ok("已释放写权".to_owned())
    }

    async fn read(&mut self, input: String) -> Result<String, EditorError> {
        let token = self.require_lease()?;
        let symbols = parse_symbols(&input)?;
        if symbols.len() > MAX_BATCH_ITEMS {
            return Err("一次最多读取 256 项".into());
        }
        let channel = self.channel().await?;
        match self.read_responses(&channel, &symbols, &token).await {
            Ok(responses) => Ok(self.apply_read(responses)?),
            Err(RpcError::LeaseExpired(error)) => {
                let (detail, diagnostic) = error.into_parts();
                Err(EditorError::new(
                    format!("写权已过期，未读取；本地草稿已保留，请重新申请写权后再读取。{detail}"),
                    diagnostic,
                ))
            }
            Err(RpcError::Other(error)) => Err(error),
        }
    }

    async fn read_responses(
        &self,
        channel: &Channel,
        symbols: &[String],
        token: &str,
    ) -> Result<Vec<(p::CalibrationValues, CalibrationMetadata)>, RpcError> {
        let mut client = CalibrationViewClient::new(channel.clone());
        let mut responses = Vec::with_capacity(symbols.len());
        for symbol in symbols {
            let request = signed(
                p::CalibrationSymbol {
                    symbol: symbol.clone(),
                },
                token,
            )
            .map_err(RpcError::other)?;
            let response = client.read_values(request).await.map_err(classify_status)?;
            let metadata = response_metadata(&response);
            let response = response.into_inner();
            if response.symbol != *symbol {
                return Err(RpcError::other(format!(
                    "读取响应符号 {:?} 与请求 {symbol:?} 不一致",
                    response.symbol
                )));
            }
            validate_calibration_values(&response).map_err(RpcError::other)?;
            responses.push((response, metadata));
        }
        Ok(responses)
    }

    fn apply_read(
        &mut self,
        responses: Vec<(p::CalibrationValues, CalibrationMetadata)>,
    ) -> Result<String, String> {
        let mut lines = Vec::with_capacity(responses.len());
        let mut next_drafts = HashMap::with_capacity(responses.len());
        let mut next_metadata = HashMap::with_capacity(responses.len());
        for (value, metadata) in responses {
            if next_drafts.contains_key(&value.symbol) {
                return Err("读取响应包含重复符号，已保留原草稿".into());
            }
            lines.push(render_values(
                self.staged
                    .iter()
                    .find(|item| item.symbol == value.symbol)
                    .unwrap_or(&value),
            ));
            next_metadata.insert(value.symbol.clone(), metadata);
            next_drafts.insert(value.symbol.clone(), value);
        }
        for staged in &self.staged {
            let Some(value) = next_drafts.get(&staged.symbol) else {
                continue;
            };
            if self.drafts.get(&staged.symbol) != Some(value) {
                return Err(format!(
                    "{} 的设备值或定义已改变，请清除暂存后重读",
                    staged.symbol
                ));
            }
            let baseline = self
                .metadata
                .get(&staged.symbol)
                .cloned()
                .unwrap_or_default();
            if next_metadata.get(&staged.symbol) != Some(&baseline) {
                return Err(format!(
                    "{} 的设备值或定义已改变，请清除暂存后重读",
                    staged.symbol
                ));
            }
        }
        for (symbol, value) in next_drafts {
            self.drafts.insert(symbol, value);
        }
        for (symbol, metadata) in next_metadata {
            self.metadata.insert(symbol, metadata);
        }
        Ok(lines.join("\n"))
    }

    async fn commit(&mut self, input: String) -> Result<String, EditorError> {
        self.commit_checked_detailed(input, std::future::ready(Ok(())))
            .await
    }

    pub(crate) async fn commit_checked_detailed(
        &mut self,
        input: String,
        before_send: impl std::future::Future<Output = Result<(), String>>,
    ) -> Result<String, EditorError> {
        self.require_lease()?;
        let values = parse_commit(&input, &self.drafts, &self.metadata)?;
        self.validate_staged_commit(&values)?;
        let channel = self.channel().await?;

        let (writes, token) = self.preflight_commit(&channel, &values).await?;
        let mut batch = signed(p::BatchWriteRequest { writes }, &token)?;
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let reference = format!("{:x}-{stamp:x}-{serial:x}", std::process::id());
        batch.metadata_mut().insert(
            p::CORRELATION_HEADER,
            reference.parse().map_err(|_| "批次核查码无效")?,
        );
        // 最后一个异步预检结束后再确认授权。在途写入必须等待回执。
        before_send.await?;
        self.pending_correlation = Some(reference.clone());
        let outcome = CalibrationClient::new(channel).write_batch(batch).await;
        // 正常返回或正常 RPC 错误都说明本 future 未被取消；外部超时取消时该赋值
        // 不会执行，待调用方用 `take_timeout_error` 保留结果未知边界。
        self.pending_correlation = None;
        match outcome {
            Ok(result) => {
                let (metadata, result, _) = result.into_parts();
                self.notify_commit(&metadata, &result, &values);
                self.clear_edits();
                render_commit(result, &metadata, &values)
            }
            Err(status) => {
                if let Some(events) = &self.non_success_events {
                    let _ = events.send(TimelineEvent {
                        time_us: None,
                        source: TimelineSource::Fault,
                        outcome: TimelineOutcome::Failure,
                        detail: format!("标定 RPC 返回 {}", status.code()),
                    });
                }
                let (lease_expired, error) = parse_status(&status);
                if lease_expired {
                    let (detail, diagnostic) = error.into_parts();
                    return Err(EditorError::new(
                        format!(
                            "写权已过期，批次未写入；本地草稿已保留，请重新申请写权并核对后重试：{detail}"
                        ),
                        diagnostic,
                    ));
                }
                if error
                    .diagnostic()
                    .is_some_and(|diagnostic| diagnostic.execution() == ExecutionState::Rejected)
                {
                    let (detail, diagnostic) = error.into_parts();
                    return Err(EditorError::new(
                        format!(
                            "批量写入被拒绝，本地草稿已保留；请按共享诊断修正后重新提交。{detail}"
                        ),
                        diagnostic,
                    ));
                }
                // 写批可能已执行或部分执行，旧草稿不得复用。若服务端没有提供可判定
                // 状态的结构化诊断，就按结果未知收敛，而不是从 RPC 文本猜测。
                self.clear_edits();
                let (detail, diagnostic) = error.into_parts();
                let diagnostic =
                    diagnostic.unwrap_or_else(|| failure::unknown_write_diagnostic(&reference));
                let prefix = if diagnostic.execution() == ExecutionState::Unknown {
                    "批量写入结果未知，禁止直接重试；请重新读取并核对设备状态与审计"
                } else {
                    "批量写入未确认成功，禁止直接重试；请重新读取并核对设备状态与审计"
                };
                Err(EditorError::new(
                    format!("{prefix}。核查码：{reference}。{detail}"),
                    Some(diagnostic),
                ))
            }
        }
    }

    async fn preflight_commit(
        &mut self,
        channel: &Channel,
        values: &[p::CalibrationValues],
    ) -> Result<(Vec<p::WriteRequest>, String), EditorError> {
        let token = self.require_lease()?;
        match self.verify_commit_baseline(channel, values, &token).await {
            Ok(()) => {}
            Err(RpcError::LeaseExpired(error)) => {
                return Err(blocked_lease_error(error));
            }
            Err(RpcError::Other(error)) => return Err(error),
        }
        match self.prepare_writes(channel, values, &token).await {
            Ok(writes) => Ok((writes, token)),
            Err(RpcError::LeaseExpired(error)) => Err(blocked_lease_error(error)),
            Err(RpcError::Other(error)) => Err(error),
        }
    }

    async fn verify_commit_baseline(
        &self,
        channel: &Channel,
        values: &[p::CalibrationValues],
        token: &str,
    ) -> Result<(), RpcError> {
        let mut client = CalibrationViewClient::new(channel.clone());
        for value in values {
            let symbol = value.symbol.clone();
            let request = signed(
                p::CalibrationSymbol {
                    symbol: symbol.clone(),
                },
                token,
            )
            .map_err(RpcError::other)?;
            let response = client.read_values(request).await.map_err(classify_status)?;
            let metadata = response_metadata(&response);
            let current = response.into_inner();
            if current.symbol != symbol {
                return Err(RpcError::other(format!(
                    "提交前重读响应符号 {:?} 与请求 {symbol:?} 不一致，已阻止写入",
                    current.symbol
                )));
            }
            validate_calibration_values(&current)
                .map_err(|error| RpcError::other(format!("提交前重读失败，已阻止写入：{error}")))?;
            let Some(baseline) = self.drafts.get(&symbol) else {
                return Err(RpcError::other(format!(
                    "缺少 {symbol} 的读取基线，已阻止写入；请重新读取后再提交"
                )));
            };
            if current.shape != baseline.shape || current.values != baseline.values {
                return Err(RpcError::other(format!(
                    "{symbol} 的设备值已在本地编辑期间被外部修改，存在冲突，已阻止覆盖；请重新读取并核对后再提交"
                )));
            }
            let baseline_metadata = self.metadata.get(&symbol).cloned().unwrap_or_default();
            if metadata != baseline_metadata {
                return Err(RpcError::other(format!(
                    "{symbol} 的定义或元数据已在本地编辑期间改变，存在冲突，已阻止覆盖；请重新读取并核对后再提交"
                )));
            }
        }
        Ok(())
    }

    /// 在已持有写权时调用服务端预检。只返回应答条数，不写设备且不向协作端
    /// 暴露地址或编码后的原始字节。
    pub(crate) async fn prepare_batch_detailed(
        &mut self,
        values: &[p::CalibrationValues],
    ) -> Result<usize, EditorError> {
        let token = self.require_lease()?;
        if values.is_empty() || values.len() > MAX_BATCH_ITEMS {
            return Err("暂存批次为空或超过固定上限".into());
        }
        let channel = self.channel().await?;
        let writes = self
            .prepare_writes(&channel, values, &token)
            .await
            .map_err(EditorError::from)?;
        Ok(writes.len())
    }

    /// 借用桌面当前写权执行一次只读重读。返回的临时编辑器不携带桌面草稿，
    /// 也不得释放共享租约。
    pub(crate) async fn read_with_shared_lease(&self, input: String) -> Result<Self, EditorError> {
        let mut handle = self
            .shared_lease_handle()
            .ok_or_else(|| EditorError::plain("尚未持有写权，请先申请"))?;
        handle.read(input).await?;
        Ok(handle)
    }

    /// 在已持有写权时比较两个 ECU 标定页，并在返回前恢复进入时的标定页。
    /// 原始地址与字节由调用方裁剪，不直接越过 MCP 边界。
    pub(crate) async fn diff_pages_detailed(
        &mut self,
        reference: u8,
        working: u8,
    ) -> Result<p::PageDiffResponse, PageDiffFailure> {
        let token = self
            .require_lease()
            .map_err(|_| PageDiffFailure::Rejected)?;
        let channel = self
            .channel()
            .await
            .map_err(|_| PageDiffFailure::Rejected)?;
        let mut client =
            p::write_client::WriteClient::new(channel).max_decoding_message_size(2 * 1024 * 1024);
        let check = client
            .get_cal_page(Request::new(p::Empty {}))
            .await
            .map_err(|_| PageDiffFailure::Rejected)?;
        if !check
            .metadata()
            .get("x-openape-page-restore")
            .is_some_and(|v| v == "verified-v1")
        {
            return Err(PageDiffFailure::Rejected);
        }
        let request = signed(
            p::PageDiffRequest {
                reference_page: u32::from(reference),
                working_page: u32::from(working),
            },
            &token,
        )
        .map_err(|_| PageDiffFailure::Rejected)?;
        // 切页与恢复必须在同一个 daemon 独占区中完成，客户端不能再次写回旧页。
        let response = client
            .diff_pages(request)
            .await
            .map_err(|status| match status.code() {
                tonic::Code::InvalidArgument
                | tonic::Code::PermissionDenied
                | tonic::Code::FailedPrecondition
                | tonic::Code::Unauthenticated => PageDiffFailure::Rejected,
                _ => PageDiffFailure::RestoreUnknown,
            })?
            .into_inner();
        if response.reference_page != u32::from(reference)
            || response.working_page != u32::from(working)
        {
            return Err(PageDiffFailure::RestoreUnknown);
        }
        Ok(response)
    }

    /// 借用桌面当前写权完成比较与原页恢复，不排他释放桌面写权。
    pub(crate) async fn diff_pages_with_shared_lease(
        &mut self,
        reference: u8,
        working: u8,
    ) -> Result<p::PageDiffResponse, PageDiffFailure> {
        let mut handle = self
            .shared_lease_handle()
            .ok_or(PageDiffFailure::Rejected)?;
        handle.diff_pages_detailed(reference, working).await
    }

    async fn prepare_writes(
        &self,
        channel: &Channel,
        values: &[p::CalibrationValues],
        token: &str,
    ) -> Result<Vec<p::WriteRequest>, RpcError> {
        let mut view = CalibrationViewClient::new(channel.clone());
        let mut writes = Vec::with_capacity(values.len());
        for value in values {
            let symbol = value.symbol.clone();
            let request = signed(value.clone(), token).map_err(RpcError::other)?;
            let write = view
                .prepare(request)
                .await
                .map_err(classify_status)?
                .into_inner();
            let bytes = prepared_hex_bytes(&write.data_hex);
            if write.symbol != symbol
                || write.address.is_empty()
                || write.len == 0
                || usize::try_from(write.len).ok() != bytes
            {
                return Err(RpcError::other("预检返回内容与提交不一致，取消提交"));
            }
            writes.push(write);
        }
        Ok(writes)
    }

    fn clear_edits(&mut self) {
        self.drafts.clear();
        self.metadata.clear();
        self.staged.clear();
    }

    fn notify_commit(
        &self,
        metadata: &tonic::metadata::MetadataMap,
        result: &p::BatchWriteResult,
        values: &[p::CalibrationValues],
    ) {
        if !result.committed
            && let Some(events) = &self.non_success_events
        {
            let source = if self.actor_kind == MCP_ACTOR_KIND {
                TimelineSource::Mcp
            } else {
                TimelineSource::Manual
            };
            let time_us = readback_us(metadata);
            let _ = events.send(TimelineEvent {
                time_us,
                source,
                outcome: TimelineOutcome::Failure,
                detail: format!("{} · 批量标定未提交", self.actor_name),
            });
            let restored = metadata
                .get_bin(p::RECOVERY_HEADER)
                .and_then(|v| v.to_bytes().ok())
                .filter(|bytes| valid_recovery(bytes, values.len()))
                .map_or(0, |bytes| {
                    bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .filter(|pair| pair[1] == 1)
                        .count()
                });
            if restored > 0 || !result.unrestored.is_empty() {
                let _ = events.send(TimelineEvent {
                    time_us,
                    source,
                    outcome: TimelineOutcome::Rollback,
                    detail: format!(
                        "{} · 已回写核对 {restored} 项 · 未恢复 {} 项",
                        self.actor_name,
                        result.unrestored.len()
                    ),
                });
            }
        }
        if !result.committed
            || result.written.len() != values.len()
            || (self.commits.is_none() && self.timed_commits.is_none())
        {
            return;
        }
        let Some(last) = result.written.last() else {
            return;
        };
        use std::fmt::Write as _;
        let mut detail = format!(
            "{} · {} · {} 项",
            self.actor_name,
            last.audited_at,
            values.len()
        );
        let mut count = 0;
        for value in values {
            if let Some(original) = self.drafts.get(&value.symbol) {
                for (index, (old, new)) in original.values.iter().zip(&value.values).enumerate() {
                    if old != new {
                        count += 1;
                        if count <= 32 {
                            let _ =
                                write!(detail, "\n{}[{}]  {} → {}", value.symbol, index, old, new);
                        }
                    }
                }
            }
        }
        if count > 32 {
            let _ = write!(detail, "\n另有 {} 处变更，详见写入审计", count - 32);
        }
        match (&self.commits, &self.timed_commits) {
            (Some(plain), Some(timed)) => {
                let _ = plain.send(detail.clone());
                let _ = timed.send((readback_us(metadata), detail));
            }
            (Some(plain), None) => {
                let _ = plain.send(detail);
            }
            (None, Some(timed)) => {
                let _ = timed.send((readback_us(metadata), detail));
            }
            (None, None) => {}
        }
    }

    fn validate_staged_commit(&self, values: &[p::CalibrationValues]) -> Result<(), String> {
        if self.staged.is_empty() || self.staged.as_slice() == values {
            Ok(())
        } else {
            Err("提交内容与当前暂存批次不一致，请重新核对完整批次后再确认".to_owned())
        }
    }

    fn require_lease(&self) -> Result<String, String> {
        self.token
            .clone()
            .ok_or_else(|| "尚未持有写权，请先申请".to_owned())
    }

    pub(crate) fn has_lease(&self) -> bool {
        self.token.is_some()
    }

    /// 最近确认的持有人与保守估算的剩余毫秒。仅供展示，授权仍由服务端逐次验证。
    pub fn lease_observation(&self) -> Option<(&str, u64)> {
        let (actor, remaining, started) = self.lease_seen.as_ref()?;
        let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Some((actor, remaining.saturating_sub(elapsed)))
    }

    fn observe_holder(&mut self, holder: Option<&p::LeaseHolder>, started: std::time::Instant) {
        self.lease_seen = holder
            .filter(|h| !h.actor.is_empty())
            .map(|h| (h.actor.clone(), h.remaining_ms, started));
    }

    fn shared_lease_handle(&self) -> Option<Self> {
        self.token.as_ref()?;
        Some(Self {
            pending_correlation: None,
            commits: None,
            timed_commits: None,
            non_success_events: None,
            port: self.port,
            actor_kind: self.actor_kind,
            actor_name: self.actor_name,
            token: self.token.clone(),
            lease_seen: self.lease_seen.clone(),
            drafts: HashMap::new(),
            metadata: HashMap::new(),
            staged: Vec::new(),
        })
    }

    async fn channel(&self) -> Result<Channel, EditorError> {
        self.channel_with_timeout(ACTION_TIMEOUT).await
    }

    async fn channel_with_timeout(&self, limit: Duration) -> Result<Channel, EditorError> {
        let endpoint = Endpoint::from_shared(format!("http://127.0.0.1:{}", self.port))
            .map_err(|error| EditorError::plain(format!("本机端口无效: {error}")))?
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(limit);
        endpoint.connect().await.map_err(|error| {
            EditorError::plain(format!(
                "无法连接本机 daemon 127.0.0.1:{}：{error}",
                self.port
            ))
        })
    }
}

fn prepared_hex_bytes(text: &str) -> Option<usize> {
    let mut nibbles = 0usize;
    for byte in text.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if !byte.is_ascii_hexdigit() {
            return None;
        }
        nibbles = nibbles.checked_add(1)?;
    }
    (nibbles > 0 && nibbles.is_multiple_of(2)).then_some(nibbles / 2)
}

fn signed<T>(message: T, token: &str) -> Result<Request<T>, String> {
    let mut value =
        MetadataValue::try_from(token).map_err(|_| "写权令牌不是合法的 gRPC 元数据".to_owned())?;
    value.set_sensitive(true);
    let mut request = Request::new(message);
    request.metadata_mut().insert(LEASE_HEADER, value);
    Ok(request)
}

enum RpcError {
    LeaseExpired(EditorError),
    Other(EditorError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageDiffFailure {
    Rejected,
    RestoreUnknown,
}

impl RpcError {
    fn other(error: impl Into<EditorError>) -> Self {
        Self::Other(error.into())
    }
}

impl From<RpcError> for EditorError {
    fn from(error: RpcError) -> Self {
        match error {
            RpcError::LeaseExpired(error) | RpcError::Other(error) => error,
        }
    }
}

fn parse_status(status: &tonic::Status) -> (bool, EditorError) {
    let diagnostic = failure::decode_status_diagnostic(status);
    let lease_expired = failure::is_lease_expired(status, diagnostic.as_ref());
    let error = EditorError::from_status(status, diagnostic, lease_expired);
    (lease_expired, error)
}

fn classify_status(status: tonic::Status) -> RpcError {
    let (lease_expired, error) = parse_status(&status);
    if lease_expired {
        RpcError::LeaseExpired(error)
    } else {
        RpcError::Other(error)
    }
}

fn blocked_lease_error(error: EditorError) -> EditorError {
    let (detail, diagnostic) = error.into_parts();
    EditorError::new(
        format!(
            "写权已过期，已阻止写入；本地草稿已保留，请重新申请写权并重新读取核对后再提交。{detail}"
        ),
        diagnostic,
    )
}

fn readback_us(metadata: &tonic::metadata::MetadataMap) -> Option<u64> {
    metadata
        .get(p::READBACK_US_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}

fn response_metadata<T>(response: &tonic::Response<T>) -> CalibrationMetadata {
    let metadata = response.metadata();
    let mut details = CalibrationMetadata::new(
        metadata
            .get(ASCII_HEADER)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.trim() == "1"),
        metadata
            .get(RAW_HEX_HEADER)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_hex_bytes),
        metadata
            .get(MIN_HEADER)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_metadata_number),
        metadata
            .get(MAX_HEADER)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_metadata_number),
    );
    if let Some(bytes) = metadata
        .get_bin("x-openape-unit-bin")
        .and_then(|v| v.to_bytes().ok())
        && bytes.len() <= 256
        && let Ok(unit) = std::str::from_utf8(&bytes)
        && !unit.chars().any(char::is_control)
    {
        details.unit = unit.to_owned();
    }
    details
}

fn parse_metadata_number(text: &str) -> Option<f64> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

fn parse_hex_bytes(text: &str) -> Option<Vec<u8>> {
    let compact: Vec<u8> = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if compact.is_empty()
        || !compact.len().is_multiple_of(2)
        || compact.len() / 2 > MAX_RAW_METADATA_BYTES
    {
        return None;
    }
    compact
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let high = char::from(pair[0]).to_digit(16)?;
            let low = char::from(pair[1]).to_digit(16)?;
            u8::try_from(high * 16 + low).ok()
        })
        .collect()
}

fn parse_symbols(input: &str) -> Result<Vec<String>, String> {
    let mut seen = HashSet::new();
    let mut symbols = Vec::new();
    for symbol in input.split_whitespace() {
        if symbol.contains('=') {
            return Err(format!("符号 {symbol:?} 含有歧义字符 ="));
        }
        if !seen.insert(symbol) {
            return Err(format!("读取列表重复符号: {symbol}"));
        }
        symbols.push(symbol.to_owned());
    }
    if symbols.is_empty() {
        return Err("请给出要读取的标定量符号".to_owned());
    }
    Ok(symbols)
}

struct ParsedEdit {
    symbol: String,
    values: p::CalibrationValues,
    changed: bool,
}

fn parse_edits(
    input: &str,
    drafts: &HashMap<String, p::CalibrationValues>,
    metadata: &HashMap<String, CalibrationMetadata>,
) -> Result<Vec<ParsedEdit>, EditorError> {
    let mut seen = HashSet::new();
    let mut edits = Vec::new();
    for (index, line) in input.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let number = index + 1;
        let (raw_symbol, rhs) = line
            .split_once('=')
            .ok_or_else(|| format!("第 {number} 行缺少 =，无法确定符号与数值"))?;
        if rhs.contains('=') {
            return Err(format!("第 {number} 行存在多个 =，无法确定数值").into());
        }
        let symbol = raw_symbol.trim();
        if symbol.is_empty() || symbol.chars().any(char::is_whitespace) {
            return Err(format!("第 {number} 行的符号有歧义").into());
        }
        if !seen.insert(symbol.to_owned()) {
            return Err(format!("提交内容重复符号: {symbol}").into());
        }
        let original = drafts
            .get(symbol)
            .ok_or_else(|| format!("尚未读取符号，不能提交: {symbol}"))?;
        let edited = rhs
            .split_whitespace()
            .map(|token| {
                let value = token
                    .parse::<f64>()
                    .map_err(|_| format!("第 {number} 行数值无效: {token:?}"))?;
                if !value.is_finite() {
                    return Err(format!("第 {number} 行数值必须有限: {token:?}"));
                }
                Ok(value)
            })
            .collect::<Result<Vec<_>, String>>()?;
        if edited.len() != original.values.len() {
            return Err(format!(
                "{symbol} 需要 {} 个值，实际给了 {} 个",
                original.values.len(),
                edited.len()
            )
            .into());
        }
        let changed = edited != original.values;
        if changed && let Some(meta) = metadata.get(symbol) {
            validate_metadata_values(symbol, &edited, meta)?;
        }
        edits.push(ParsedEdit {
            symbol: symbol.to_owned(),
            values: p::CalibrationValues {
                symbol: symbol.to_owned(),
                shape: original.shape.clone(),
                values: edited,
            },
            changed,
        });
    }
    Ok(edits)
}

fn parse_commit(
    input: &str,
    drafts: &HashMap<String, p::CalibrationValues>,
    metadata: &HashMap<String, CalibrationMetadata>,
) -> Result<Vec<p::CalibrationValues>, EditorError> {
    let values = parse_edits(input, drafts, metadata)?
        .into_iter()
        .filter_map(|edit| edit.changed.then_some(edit.values))
        .collect::<Vec<_>>();
    if values.is_empty() {
        return Err("没有已修改的标定值".into());
    }
    if values.len() > MAX_BATCH_ITEMS {
        return Err(format!("一次最多提交 {MAX_BATCH_ITEMS} 项").into());
    }
    Ok(values)
}

fn validate_metadata_values(
    symbol: &str,
    values: &[f64],
    metadata: &CalibrationMetadata,
) -> Result<(), EditorError> {
    if metadata.ascii() {
        ascii_bytes_from_values(values).map_err(|error| format!("{symbol} {error}"))?;
    }
    let (min, max) = metadata.bounds();
    let range = metadata.range_label();
    for (index, &value) in values.iter().enumerate() {
        if min.is_some_and(|min| value < min) || max.is_some_and(|max| value > max) {
            let message = format!("{symbol} 第 {} 个值 {value} 超出量程 {range}", index + 1);
            let diagnostic =
                failure::local_range_diagnostic(symbol, index, value, min, max, &range);
            return Err(EditorError::from_diagnostic(message, diagnostic));
        }
    }
    Ok(())
}

fn validate_calibration_values(values: &p::CalibrationValues) -> Result<(), String> {
    for (index, value) in values.values.iter().enumerate() {
        if !value.is_finite() {
            return Err(format!(
                "{} 第 {} 个读取值不是有限数，已保留原草稿",
                values.symbol,
                index + 1
            ));
        }
    }
    Ok(())
}

fn render_preview(
    values: &[p::CalibrationValues],
    drafts: &HashMap<String, p::CalibrationValues>,
) -> String {
    render_exact_preview(values).unwrap_or_else(|| render_diff_summary(values, drafts))
}

fn render_exact_preview(values: &[p::CalibrationValues]) -> Option<String> {
    let mut preview = String::new();
    for (index, values) in values.iter().enumerate() {
        if index > 0 {
            push_preview_part(&mut preview, "\n")?;
        }
        push_preview_part(&mut preview, &values.symbol)?;
        push_preview_part(&mut preview, " =")?;
        for value in &values.values {
            push_preview_part(&mut preview, " ")?;
            push_preview_part(&mut preview, &value.to_string())?;
        }
    }
    Some(preview)
}

fn push_preview_part(preview: &mut String, part: &str) -> Option<()> {
    if preview.len().saturating_add(part.len()) > MAX_PREVIEW_BYTES {
        return None;
    }
    preview.push_str(part);
    Some(())
}

fn render_diff_summary(
    values: &[p::CalibrationValues],
    drafts: &HashMap<String, p::CalibrationValues>,
) -> String {
    let mut lines = vec![format!(
        "完整预览超过 {MAX_PREVIEW_BYTES} 字节，以下为逐项差分摘要；完整文本仍用于二次确认和整批提交"
    )];
    for item in values {
        let mut changed = 0usize;
        let mut first = None;
        let mut last = None;
        if let Some(original) = drafts.get(&item.symbol) {
            for (index, (before, after)) in original.values.iter().zip(&item.values).enumerate() {
                if before != after {
                    changed += 1;
                    let position = index + 1;
                    if first.is_none() {
                        first = Some((position, *before, *after));
                    }
                    last = Some((position, *before, *after));
                }
            }
        }
        let shown = match (first, last) {
            (Some((first_position, ..)), Some((last_position, ..))) => {
                if first_position == last_position {
                    1
                } else {
                    2
                }
            }
            _ => 0,
        };
        let omitted = changed.saturating_sub(shown);
        let mut line = format!(
            "{}：总数 {}，修改 {}",
            item.symbol,
            item.values.len(),
            changed
        );
        if let (
            Some((first_position, before, after)),
            Some((last_position, tail_before, tail_after)),
        ) = (first, last)
        {
            line.push_str(&format!(
                "；首变 #{first_position}: {before} -> {after}；尾变 #{last_position}: {tail_before} -> {tail_after}"
            ));
        }
        line.push_str(&format!("；省略 {omitted} 个中间变化"));
        lines.push(line);
    }
    lines.join("\n")
}

fn render_holder(holder: &p::LeaseHolder) -> String {
    if holder.actor.trim().is_empty() {
        "空闲".to_owned()
    } else {
        format!("{}（剩余 {} ms）", holder.actor, holder.remaining_ms)
    }
}

fn render_inspect(holder: &p::LeaseHolder, items: &p::ProjectItems) -> String {
    let mut lines = vec![
        format!("写权: {}", render_holder(holder)),
        format!("标定量: {}", items.items.len()),
    ];
    for item in &items.items {
        let alias = if item.alias.is_empty() {
            "-"
        } else {
            item.alias.as_str()
        };
        let shape = if item.shape.is_empty() {
            "-".to_owned()
        } else {
            item.shape
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join("x")
        };
        let unit = if item.unit.is_empty() {
            "-"
        } else {
            item.unit.as_str()
        };
        lines.push(format!(
            "- {} | name={} | alias={} | shape={} | unit={}",
            item.id, item.name, alias, shape, unit
        ));
    }
    lines.join("\n")
}

fn render_values(values: &p::CalibrationValues) -> String {
    let rendered = values
        .values
        .iter()
        .map(f64::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    if rendered.is_empty() {
        format!("{} =", values.symbol)
    } else {
        format!("{} = {rendered}", values.symbol)
    }
}

fn valid_recovery(bytes: &[u8], count: usize) -> bool {
    !bytes.is_empty()
        && bytes.len() <= count * 2
        && bytes.len().is_multiple_of(2)
        && bytes
            .as_chunks::<2>()
            .0
            .iter()
            .all(|pair| usize::from(pair[0]) < count && pair[1] <= 1)
        && bytes.iter().step_by(2).is_sorted_by(|a, b| a > b)
}

fn render_commit(
    result: p::BatchWriteResult,
    metadata: &tonic::metadata::MetadataMap,
    values: &[p::CalibrationValues],
) -> Result<String, EditorError> {
    let committed = result.committed;
    let diagnostic = if committed {
        None
    } else {
        failure::decode_metadata_diagnostic(metadata, "批量写入失败，回滚状态需核对").or_else(
            || {
                (!result.unrestored.is_empty()).then(|| {
                    failure::rollback_failure_diagnostic(metadata, values, &result.unrestored)
                })
            },
        )
    };
    let mut lines = vec![if committed {
        "批量提交成功".to_owned()
    } else {
        "批量提交失败".to_owned()
    }];
    if let Some(id) = metadata
        .get(p::TRANSACTION_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        lines.push(format!("批次: {id}"));
    }
    if committed
        && !values.is_empty()
        && result.written.len() == values.len()
        && let Some(time_us) = readback_us(metadata)
    {
        lines.push(format!("回读时间: {time_us} µs"));
    }
    let failure = if committed {
        "无"
    } else if let Some(diagnostic) = &diagnostic {
        diagnostic.message()
    } else if result.failure.trim().is_empty() {
        "未说明"
    } else {
        "旧服务端未提供脱敏失败说明"
    };
    lines.push(format!("失败: {failure}"));
    let unrestored = if committed || result.unrestored.is_empty() {
        "无".to_owned()
    } else {
        diagnostic
            .as_ref()
            .and_then(|diagnostic| diagnostic.detail("unrestored"))
            .unwrap_or("未报告可公开的未恢复项")
            .to_owned()
    };
    lines.push(format!("未恢复: {unrestored}"));
    if let Some(raw) = metadata.get_bin(p::RECOVERY_HEADER) {
        match raw.to_bytes() {
            Ok(bytes) if !committed && valid_recovery(&bytes, values.len()) => {
                for pair in bytes.as_chunks::<2>().0 {
                    let state = if pair[1] == 1 {
                        "已回写并核对"
                    } else {
                        "原值未变"
                    };
                    lines.push(format!(
                        "恢复: {} · {state}",
                        values[usize::from(pair[0])].symbol
                    ));
                }
            }
            _ => lines.push("恢复明细无效，请核对设备与审计".into()),
        }
    }
    lines.push("审计:".to_owned());
    if result.written.is_empty() {
        lines.push("  （无）".to_owned());
    }
    for written in result.written {
        let at = if written.audited_at.is_empty() {
            "-"
        } else {
            written.audited_at.as_str()
        };
        lines.push(format!(
            "  {} {}: {} -> {} @ {}",
            written.symbol, written.address, written.before_hex, written.after_hex, at
        ));
    }
    let text = lines.join("\n");
    if committed {
        Ok(text)
    } else {
        Err(EditorError::new(text, diagnostic))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_diag::Diagnostic;

    #[test]
    fn holder_observation_expires_without_granting_authority() {
        let mut editor = Editor::new(1);
        let now = std::time::Instant::now();
        let holder = p::LeaseHolder {
            actor: "other".into(),
            remaining_ms: 500,
        };
        editor.observe_holder(Some(&holder), now - Duration::from_secs(1));
        assert_eq!(editor.lease_observation(), Some(("other", 0)));
        assert!(!editor.has_lease());
        editor.observe_holder(Some(&p::LeaseHolder::default()), now);
        assert_eq!(editor.lease_observation(), None);
    }

    #[test]
    fn malformed_recovery_never_claims_a_restore() {
        let items = [values("a", vec![1.]), values("b", vec![2.])];
        for raw in [
            &[][..],
            &[0],
            &[2, 1],
            &[0, 2],
            &[0, 0, 0, 1],
            &[0, 1, 1, 0],
        ] {
            let mut metadata = tonic::metadata::MetadataMap::new();
            metadata.insert_bin(
                p::RECOVERY_HEADER,
                tonic::metadata::MetadataValue::from_bytes(raw),
            );
            let error =
                render_commit(Default::default(), &metadata, &items).expect_err("无效恢复明细");
            assert!(error.text().contains("恢复明细无效"));
            assert!(!error.text().lines().any(|line| line.starts_with("恢复: ")));
        }
    }

    #[test]
    fn receipt_exposes_only_complete_verified_commit_time() {
        let mut metadata = tonic::metadata::MetadataMap::new();
        metadata.insert(p::READBACK_US_HEADER, 123456_u64.into());
        let items = [values("a", vec![1.0])];
        for (committed, count, visible) in [(true, 1, true), (true, 0, false), (false, 1, false)] {
            let result = p::BatchWriteResult {
                committed,
                written: vec![Default::default(); count],
                ..Default::default()
            };
            let text =
                render_commit(result, &metadata, &items).unwrap_or_else(EditorError::into_text);
            assert_eq!(text.contains("回读时间: 123456 µs"), visible);
        }
    }

    #[test]
    fn local_range_detailed_error_keeps_legacy_text_and_shared_diagnostic() {
        let mut editor = Editor::new(0);
        editor
            .drafts
            .insert("gain".to_owned(), values("gain", vec![1.0]));
        editor.metadata.insert(
            "gain".to_owned(),
            CalibrationMetadata::new(false, None, Some(-40.0), Some(125.0)),
        );
        let error = editor
            .stage_detailed("gain = 126")
            .expect_err("超量程必须拒绝");
        assert_eq!(error.text(), "gain 第 1 个值 126 超出量程 [-40, 125]");
        let diagnostic = error.diagnostic().expect("本地越界应有共享诊断");
        assert_eq!(diagnostic.code().get(), 4015);
        assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
        assert_eq!(
            diagnostic.recovery(),
            openape_diag::RecoveryState::NotRequired
        );
        assert_eq!(diagnostic.retry().kind(), "after_condition");
        assert_eq!(
            diagnostic.target().map(openape_diag::Target::id),
            Some("gain")
        );
        assert_eq!(
            diagnostic.target().and_then(openape_diag::Target::field),
            Some("values[0]")
        );
        assert_eq!(
            diagnostic.expected().map(ToString::to_string).as_deref(),
            Some("-40..=125")
        );
        assert_eq!(
            diagnostic.actual().map(ToString::to_string).as_deref(),
            Some("126")
        );
    }

    #[test]
    fn status_decoder_preserves_full_shared_range_diagnostic() {
        let expected = Diagnostic::out_of_range(
            failure::SESSION_RANGE_CODE,
            openape_diag::Severity::Error,
            "写入值超出量程",
            openape_diag::Target::variable("gain").with_field("values[0]"),
            openape_diag::DiagnosticValue::range(-40.0, 125.0),
            openape_diag::DiagnosticValue::Number(126.0),
        );
        let mut status =
            tonic::Status::failed_precondition(format!("[4015] {}", expected.message()));
        let encoded = openape_diag::encode_diagnostic(&expected);
        for (key, value) in encoded.headers() {
            status
                .metadata_mut()
                .insert(key, MetadataValue::try_from(value).expect("诊断摘要头"));
        }
        if let Some(payload) = encoded.payload() {
            status.metadata_mut().insert_bin(
                openape_diag::DIAGNOSTIC_PAYLOAD_HEADER,
                MetadataValue::from_bytes(payload),
            );
        }
        let (lease_expired, error) = parse_status(&status);
        assert!(!lease_expired);
        assert_eq!(error.diagnostic(), Some(&expected));
    }

    #[test]
    fn commit_response_preserves_shared_rollback_diagnostic_without_reparsing_text() {
        let expected = Diagnostic::rollback_failed(
            failure::SESSION_RESTORE_CODE,
            openape_diag::Severity::Error,
            "批量写入失败，回滚未完成",
            Some(openape_diag::Target::session("tx-7")),
            ["gain", "limit"],
            std::iter::empty::<openape_diag::Cause>(),
        )
        .with_detail(openape_diag::DetailLevel::Summary, "batch_no", || {
            "tx-7".to_owned()
        });
        let mut metadata = tonic::metadata::MetadataMap::new();
        let encoded = openape_diag::encode_diagnostic(&expected);
        for (key, value) in encoded.headers() {
            metadata.insert(key, MetadataValue::try_from(value).expect("诊断摘要头"));
        }
        if let Some(payload) = encoded.payload() {
            metadata.insert_bin(
                openape_diag::DIAGNOSTIC_PAYLOAD_HEADER,
                MetadataValue::from_bytes(payload),
            );
        }
        let result = p::BatchWriteResult {
            committed: false,
            failure: "读取 /home/private/snapshot 失败".to_owned(),
            unrestored: vec!["gain @ 0x1000: token=private-token".to_owned()],
            ..Default::default()
        };
        let error = render_commit(result, &metadata, &[values("gain", vec![1.0])])
            .expect_err("失败批次应返回错误");
        assert!(error.text().contains("审计:"));
        assert!(error.text().contains("失败: 批量写入失败，回滚未完成"));
        assert!(error.text().contains("未恢复: gain, limit"));
        assert!(!error.text().contains("/home/private"));
        assert!(!error.text().contains("private-token"));
        assert_eq!(error.diagnostic(), Some(&expected));
    }

    #[test]
    fn rollback_fallback_requires_unrestored_evidence_and_filters_private_text() {
        let items = [values("gain", vec![1.0]), values("limit", vec![2.0])];
        let clean = render_commit(
            p::BatchWriteResult {
                committed: false,
                failure: "普通失败".to_owned(),
                ..Default::default()
            },
            &tonic::metadata::MetadataMap::new(),
            &items,
        )
        .expect_err("失败批次应返回错误");
        assert!(clean.diagnostic().is_none(), "无未恢复证据不得伪称回滚失败");
        assert!(clean.text().contains("失败: 旧服务端未提供脱敏失败说明"));
        assert!(!clean.text().contains("普通失败"));

        let mut metadata = tonic::metadata::MetadataMap::new();
        metadata.insert(p::TRANSACTION_HEADER, MetadataValue::from_static("tx-8"));
        let error = render_commit(
            p::BatchWriteResult {
                committed: false,
                failure: "读取 /home/private/snapshot 失败".to_owned(),
                unrestored: vec![
                    "gain @ 0x1000: /home/private/snapshot denied".to_owned(),
                    "limit: token=private-token".to_owned(),
                    "/home/private/arbitrary".to_owned(),
                ],
                ..Default::default()
            },
            &metadata,
            &items,
        )
        .expect_err("回滚失败应返回错误");
        let diagnostic = error.diagnostic().expect("有未恢复证据应补共享诊断");
        assert_eq!(diagnostic.code().get(), 4013);
        assert_eq!(diagnostic.execution(), ExecutionState::Partial);
        assert_eq!(diagnostic.recovery(), openape_diag::RecoveryState::Failed);
        assert_eq!(diagnostic.retry().kind(), "manual");
        assert_eq!(
            diagnostic.detail("unrestored"),
            Some("gain, limit, 未报告可公开的未恢复项")
        );
        let rendered = diagnostic.to_string();
        assert!(!rendered.contains("/home/private"));
        assert!(!rendered.contains("private-token"));
        let report = error.clone().into_report();
        assert!(report.contains("未恢复: gain, limit, 未报告可公开的未恢复项"));
        assert!(!report.contains("/home/private"));
        assert!(!report.contains("private-token"));
    }

    #[test]
    fn timeout_boundary_distinguishes_sent_batch_from_pre_send_cancellation() {
        let mut sent = staged_editor();
        sent.pending_correlation = Some("abc-7".to_owned());
        let error = sent.take_timeout_error();
        assert_eq!(sent.draft("a"), None, "结果未知必须作废旧草稿");
        let diagnostic = error.diagnostic().expect("已发出超时应携带共享诊断");
        assert_eq!(diagnostic.code().get(), 2001);
        assert_eq!(diagnostic.execution(), ExecutionState::Unknown);
        assert_eq!(diagnostic.recovery(), openape_diag::RecoveryState::Unknown);
        assert_eq!(diagnostic.retry().kind(), "after_verification");
        assert!(!diagnostic.auto_retry_allowed());

        let mut unsent = staged_editor();
        let error = unsent.take_timeout_error();
        assert_eq!(unsent.staged_text(), "a = 5 6\nb = 7 8");
        assert!(error.text().contains("批次未发出"));
        let diagnostic = error.diagnostic().expect("发出前超时也应有明确诊断");
        assert_eq!(diagnostic.execution(), ExecutionState::Rejected);
        assert_eq!(
            diagnostic.recovery(),
            openape_diag::RecoveryState::NotRequired
        );
    }

    fn values(symbol: &str, values: Vec<f64>) -> p::CalibrationValues {
        p::CalibrationValues {
            symbol: symbol.to_owned(),
            shape: vec![u32::try_from(values.len()).unwrap_or(u32::MAX)],
            values,
        }
    }

    fn staged_editor() -> Editor {
        let mut editor = Editor::new(0);
        editor.token = Some("test-lease".to_owned());
        editor
            .drafts
            .insert("a".to_owned(), values("a", vec![1.0, 2.0]));
        editor
            .drafts
            .insert("b".to_owned(), values("b", vec![3.0, 4.0]));
        editor.staged.push(values("a", vec![5.0, 6.0]));
        editor.staged.push(values("b", vec![7.0, 8.0]));
        editor
    }

    #[tokio::test]
    async fn commit_rejects_partial_reordered_or_divergent_staged_batch_before_rpc() {
        for input in ["a = 5 6", "b = 7 8\na = 5 6", "a = 5 6\nb = 7 9"] {
            let mut editor = staged_editor();
            let error = editor
                .commit(input.to_owned())
                .await
                .expect_err("与暂存批次不一致的提交应被拒绝");
            assert!(error.text().contains("暂存批次不一致"), "{error}");
            assert_eq!(editor.staged_text(), "a = 5 6\nb = 7 8");
            assert_eq!(editor.draft("a").expect("基线保留").1, [1.0, 2.0]);
        }
    }

    #[test]
    fn staged_commit_accepts_only_the_complete_batch() {
        let editor = staged_editor();
        let exact = parse_commit("a = 5 6\nb = 7 8", &editor.drafts, &editor.metadata)
            .expect("解析完整批次");
        assert!(editor.validate_staged_commit(&exact).is_ok());
        let partial = parse_commit("a = 5 6", &editor.drafts, &editor.metadata).expect("解析子集");
        assert!(editor.validate_staged_commit(&partial).is_err());
    }

    #[test]
    fn direct_commit_without_staging_remains_allowed() {
        let mut editor = Editor::new(0);
        editor
            .drafts
            .insert("a".to_owned(), values("a", vec![1.0, 2.0]));
        let direct =
            parse_commit("a = 5 6", &editor.drafts, &editor.metadata).expect("解析直接提交");
        assert!(editor.validate_staged_commit(&direct).is_ok());
    }

    #[test]
    fn response_metadata_reads_ascii_raw_hex_and_optional_range() {
        let mut response = tonic::Response::new(values("label", vec![79.0]));
        response
            .metadata_mut()
            .insert(ASCII_HEADER, MetadataValue::from_static("1"));
        response
            .metadata_mut()
            .insert(RAW_HEX_HEADER, MetadataValue::from_static("4f 50 45 00"));
        response
            .metadata_mut()
            .insert(MIN_HEADER, MetadataValue::from_static("-40"));
        response
            .metadata_mut()
            .insert(MAX_HEADER, MetadataValue::from_static("255"));
        response.metadata_mut().insert_bin(
            "x-openape-unit-bin",
            MetadataValue::from_bytes("°C".as_bytes()),
        );
        let meta = response_metadata(&response);
        assert_eq!(meta.unit(), "°C");
        assert!(meta.ascii());
        assert_eq!(meta.raw(), Some(&b"OPE\0"[..]));
        assert_eq!(meta.range(), Some((-40.0, 255.0)));
        assert_eq!(meta.range_label(), "[-40, 255]");
        assert_eq!(meta.raw_hex().as_deref(), Some("4f 50 45 00"));

        let mut compact = tonic::Response::new(values("label", vec![79.0]));
        compact
            .metadata_mut()
            .insert(RAW_HEX_HEADER, MetadataValue::from_static("4f5045"));
        assert_eq!(response_metadata(&compact).raw(), Some(&b"OPE"[..]));

        let mut malformed = tonic::Response::new(values("label", vec![79.0]));
        malformed
            .metadata_mut()
            .insert(ASCII_HEADER, MetadataValue::from_static("0"));
        malformed
            .metadata_mut()
            .insert(RAW_HEX_HEADER, MetadataValue::from_static("4f5"));
        malformed
            .metadata_mut()
            .insert(MIN_HEADER, MetadataValue::from_static("10"));
        malformed
            .metadata_mut()
            .insert(MAX_HEADER, MetadataValue::from_static("-10"));
        let meta = response_metadata(&malformed);
        assert!(!meta.ascii());
        assert!(meta.raw().is_none());
        assert!(meta.range().is_none());
        assert_eq!(meta.range_label(), "-");

        let mut invalid_hex = tonic::Response::new(values("label", vec![79.0]));
        invalid_hex
            .metadata_mut()
            .insert(RAW_HEX_HEADER, MetadataValue::from_static("zz"));
        assert!(response_metadata(&invalid_hex).raw().is_none());

        let mut upper = tonic::Response::new(values("label", vec![79.0]));
        upper
            .metadata_mut()
            .insert(RAW_HEX_HEADER, MetadataValue::from_static("4F 50 45"));
        assert_eq!(response_metadata(&upper).raw(), Some(&b"OPE"[..]));

        let boundary = "00".repeat(MAX_RAW_METADATA_BYTES);
        assert_eq!(
            parse_hex_bytes(&boundary).map(|bytes| bytes.len()),
            Some(MAX_RAW_METADATA_BYTES)
        );
        let oversized = "00".repeat(MAX_RAW_METADATA_BYTES + 1);
        assert!(parse_hex_bytes(&oversized).is_none());

        let mut max_only = tonic::Response::new(values("label", vec![79.0]));
        max_only
            .metadata_mut()
            .insert(MAX_HEADER, MetadataValue::from_static("255"));
        let meta = response_metadata(&max_only);
        assert_eq!(meta.bounds(), (None, Some(255.0)));
        assert_eq!(meta.range_label(), "≤ 255");

        let mut cleared =
            CalibrationMetadata::new(true, Some(b"OPEN\0".to_vec()), Some(0.0), Some(255.0));
        cleared.clear_raw();
        assert!(cleared.raw().is_none());
        assert!(cleared.ascii());
        assert_eq!(cleared.range(), Some((0.0, 255.0)));
    }

    #[test]
    fn read_keeps_cross_batch_baselines_and_rejects_staged_metadata_changes() {
        let mut editor = Editor::new(0);
        let first = CalibrationMetadata::new(false, Some(vec![1, 2]), Some(0.0), Some(10.0));
        editor
            .apply_read(vec![(values("a", vec![1.0, 2.0]), first.clone())])
            .expect("读取 a");
        assert_eq!(editor.metadata("a"), Some(&first));

        editor.stage("a = 3 4").expect("暂存 a");
        editor
            .apply_read(vec![(
                values("b", vec![5.0]),
                CalibrationMetadata::default(),
            )])
            .expect("跨批读取 b");
        assert_eq!(editor.draft("a").expect("保留 a 基线").1, [1.0, 2.0]);
        assert_eq!(editor.metadata("a"), Some(&first));
        assert_eq!(editor.staged_text(), "a = 3 4");

        editor
            .apply_read(vec![(values("a", vec![1.0, 2.0]), first.clone())])
            .expect("未变化的同定义重读");
        assert_eq!(editor.staged_text(), "a = 3 4");

        let changed_definition =
            CalibrationMetadata::new(true, Some(vec![1, 2]), Some(0.0), Some(10.0));
        let error = editor
            .apply_read(vec![
                (values("a", vec![1.0, 2.0]), changed_definition),
                (values("fresh", vec![9.0]), CalibrationMetadata::default()),
            ])
            .expect_err("已暂存定义变化应拒绝");
        assert!(error.contains("定义已改变"), "{error}");
        assert_eq!(editor.metadata("a"), Some(&first));
        assert_eq!(editor.staged_text(), "a = 3 4");
        assert!(editor.draft("fresh").is_none(), "拒绝不得写入同批新符号");

        let error = editor
            .apply_read(vec![
                (values("a", vec![9.0, 2.0]), first.clone()),
                (values("fresh", vec![9.0]), CalibrationMetadata::default()),
            ])
            .expect_err("已暂存符号设备值变化应拒绝");
        assert!(error.contains("设备值或定义已改变"), "{error}");
        assert_eq!(editor.draft("a").expect("保留 a 基线").1, [1.0, 2.0]);
        assert_eq!(editor.metadata("a"), Some(&first));
        assert_eq!(editor.staged_text(), "a = 3 4");
        assert!(editor.draft("fresh").is_none(), "拒绝不得写入同批新符号");

        editor.clear_staged();
        assert_eq!(editor.staged_text(), "");
        assert_eq!(editor.metadata("a"), Some(&first), "清空批次保留读取基线");
        editor.clear_edits();
        assert!(editor.metadata("a").is_none());
        assert!(editor.draft("a").is_none());

        let updated = CalibrationMetadata::new(false, None, Some(0.0), Some(2.0));
        editor
            .apply_read(vec![(
                values("x", vec![1.0]),
                CalibrationMetadata::default(),
            )])
            .expect("读取 x");
        editor
            .apply_read(vec![(values("x", vec![1.0]), updated.clone())])
            .expect("未暂存项重读可更新元数据");
        assert_eq!(editor.metadata("x"), Some(&updated));
    }

    #[test]
    fn stage_and_preview_reject_invalid_ascii_and_range_before_commit() {
        let mut editor = Editor::new(0);
        editor.drafts.insert(
            "label".to_owned(),
            p::CalibrationValues {
                symbol: "label".to_owned(),
                shape: vec![6],
                values: vec![79.0, 80.0, 69.0, 0.0, 0.0, 0.0],
            },
        );
        editor.metadata.insert(
            "label".to_owned(),
            CalibrationMetadata::new(true, None, Some(0.0), Some(255.0)),
        );
        assert_eq!(
            editor.stage("label = 79 80 69 78 0 0").expect("合法 ASCII"),
            1
        );
        let before = editor.staged_text();
        for (input, expected) in [
            ("label = 78 1 69 78 0 0", "可打印 ASCII"),
            ("label = 78 0 69 78 0 0", "尾零之后"),
            ("label = 78.5 80 69 78 0 0", "整数字节"),
        ] {
            let error = editor.stage(input).expect_err("非法 ASCII 应拒绝");
            assert!(error.contains(expected), "{error}");
            assert_eq!(editor.staged_text(), before, "拒绝不得改动暂存");
        }
        assert!(editor.preview("label = 78 1 69 78 0 0").is_err());
        assert_eq!(
            editor.preview("label = 79 80 69 78 0 0").expect("合法预览"),
            "label = 79 80 69 78 0 0"
        );

        editor
            .drafts
            .insert("gain".to_owned(), values("gain", vec![1.0]));
        editor.metadata.insert(
            "gain".to_owned(),
            CalibrationMetadata::new(false, None, Some(-40.0), Some(125.0)),
        );
        let error = editor.stage("gain = 126").expect_err("超量程应拒绝");
        assert!(error.contains("超出量程"), "{error}");
        assert_eq!(editor.stage("gain = 125").expect("端点可暂存"), 2);
    }

    #[test]
    fn ascii_text_conversion_pads_trailing_zeros_and_rejects_overflow() {
        let values = ascii_values_from_text("OPEN", 6).expect("转换");
        assert_eq!(values, [79.0, 80.0, 69.0, 78.0, 0.0, 0.0]);
        assert_eq!(ascii_text_from_values(&values).expect("预览"), "OPEN");
        assert_eq!(ascii_text_from_values(&[0.0, 0.0]).expect("空串"), "");
        assert_eq!(
            ascii_values_from_text("ABCD", 4).expect("定长填满"),
            [65.0, 66.0, 67.0, 68.0]
        );
        assert_eq!(
            ascii_values_from_text(" ~", 3).expect("边界可打印字符"),
            [32.0, 126.0, 0.0]
        );

        let error = ascii_values_from_text("OPENAPE", 4).expect_err("禁止截断");
        assert!(error.reason.contains("不能截断"), "{error}");
        assert_eq!(error.index, 4);
        assert!(ascii_values_from_text("", 4).is_err());

        for text in ["A\nB", "中文", "\u{1f}", "\u{7f}"] {
            let error = ascii_values_from_text(text, 8).expect_err("非法字符");
            assert!(error.reason.contains("可打印 ASCII"), "{error}");
        }
        let error = ascii_text_from_values(&[79.0, 0.0, 80.0]).expect_err("尾零后非零");
        assert_eq!(error.index, 2);
        assert!(error.reason.contains("尾零之后"), "{error}");
        assert!(ascii_bytes_from_values(&[65.5]).is_err());
        assert!(ascii_bytes_from_values(&[256.0]).is_err());
        for invalid in [1.0, 31.0, 127.0, 128.0, 255.0] {
            assert!(ascii_byte(invalid).is_err(), "非法字节: {invalid}");
        }
    }

    #[test]
    fn prepared_hex_requires_nonempty_even_bytes() {
        assert_eq!(prepared_hex_bytes("01 02 ff"), Some(3));
        assert_eq!(prepared_hex_bytes("0A"), Some(1));
        assert_eq!(prepared_hex_bytes(""), None);
        assert_eq!(prepared_hex_bytes("abc"), None);
        assert_eq!(prepared_hex_bytes("0g"), None);
    }

    #[tokio::test]
    async fn editor_lease_returns_owned_editor_without_releasing() {
        let mut editor = Editor::new(0);
        editor.token = Some("lease-test".into());
        let lease = EditorLease::new(editor);
        let editor = lease.into_editor().expect("未消费的租约应归还编辑器");
        assert_eq!(editor.token.as_deref(), Some("lease-test"));
    }
}
