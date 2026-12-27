//! 桌面标定编辑客户端。界面只提交符号文本，协议类型与写权元数据在此终止。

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
const ACTOR_NAME: &str = "desktop";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BATCH_ITEMS: usize = 256;
const MAX_PREVIEW_BYTES: usize = 16 * 1024;

/// 标定窗发起的单项动作。
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// 查询写权持有人和工程标定量列表。
    Inspect,
    /// 以 `human` 身份申请写权，不执行接管。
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
    port: u16,
    token: Option<String>,
    drafts: HashMap<String, p::CalibrationValues>,
    staged: Vec<p::CalibrationValues>,
}

impl Editor {
    /// 创建指向本机 daemon 的编辑器。
    pub fn new(port: u16) -> Self {
        Self {
            port,
            token: None,
            drafts: HashMap::new(),
            staged: Vec::new(),
        }
    }

    /// 最近成功读取的维度与物理值。已暂存项与设备不一致时拒绝整批重读。
    pub fn draft(&self, symbol: &str) -> Option<(&[u32], &[f64])> {
        self.drafts
            .get(symbol)
            .map(|v| (v.shape.as_slice(), v.values.as_slice()))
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
        let edits = parse_edits(input, &self.drafts)?;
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
            return Err(format!("一次最多暂存 {MAX_BATCH_ITEMS} 项"));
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
        let values = parse_commit(input, &self.drafts)?;
        Ok(render_preview(&values, &self.drafts))
    }

    /// 执行一个动作；动作、RPC 与连接均受限时，不自动重试。
    pub async fn run(&mut self, action: Action) -> Result<String, String> {
        let commit = matches!(&action, Action::Commit(_));
        match tokio::time::timeout(ACTION_TIMEOUT, self.execute(action)).await {
            Ok(result) => result,
            Err(_) if commit => {
                self.clear_edits();
                Err(
                    "写入结果未知：批次可能已下发，旧草稿已作废；禁止直接重试，请重新读取并核对设备状态与审计"
                        .to_owned(),
                )
            }
            Err(_) => Err("daemon 操作超时，请核对状态后再决定是否重试".to_owned()),
        }
    }

    async fn execute(&mut self, action: Action) -> Result<String, String> {
        match action {
            Action::Inspect => self.inspect().await,
            Action::Acquire => self.acquire().await,
            Action::Release => self.release().await,
            Action::Read(input) => self.read(input).await,
            Action::Commit(input) => self.commit(input).await,
        }
    }

    async fn inspect(&mut self) -> Result<String, String> {
        let channel = self.channel().await?;
        let mut lease = WriteLeaseClient::new(channel.clone());
        let holder = lease
            .get_holder(Request::new(p::Empty {}))
            .await
            .map_err(|error| error.to_string())?
            .into_inner();
        let mut catalog = CatalogClient::new(channel);
        let items = catalog
            .list_characteristics(Request::new(p::Empty {}))
            .await
            .map_err(|error| error.to_string())?
            .into_inner();
        Ok(render_inspect(&holder, &items))
    }

    async fn acquire(&mut self) -> Result<String, String> {
        let channel = self.channel().await?;
        let mut client = WriteLeaseClient::new(channel);
        let grant = client
            .acquire(Request::new(p::ActorRequest {
                kind: "human".to_owned(),
                name: ACTOR_NAME.to_owned(),
            }))
            .await
            .map_err(|error| error.to_string())?
            .into_inner();
        if grant.token.is_empty() {
            return Err("daemon 返回了空写权令牌".to_owned());
        }
        self.token = Some(grant.token);
        self.clear_edits();
        Ok(match grant.holder {
            Some(holder) => format!("已取得写权: {}", render_holder(&holder)),
            None => "已取得写权".to_owned(),
        })
    }

    async fn release(&mut self) -> Result<String, String> {
        let token = self.require_lease()?;
        let channel = self.channel().await?;
        let mut client = WriteLeaseClient::new(channel);
        client
            .release(signed(p::Empty {}, &token)?)
            .await
            .map_err(|error| error.to_string())?;
        self.token = None;
        self.clear_edits();
        Ok("已释放写权".to_owned())
    }

    async fn read(&mut self, input: String) -> Result<String, String> {
        let token = self.require_lease()?;
        let symbols = parse_symbols(&input)?;
        if symbols.len() > MAX_BATCH_ITEMS {
            return Err("一次最多读取 256 项".into());
        }
        let channel = self.channel().await?;
        let mut client = CalibrationViewClient::new(channel);
        let mut values = Vec::with_capacity(symbols.len());
        for symbol in symbols {
            let request = signed(
                p::CalibrationSymbol {
                    symbol: symbol.clone(),
                },
                &token,
            )?;
            let response = client
                .read_values(request)
                .await
                .map_err(|error| error.to_string())?
                .into_inner();
            if response.symbol != symbol {
                return Err(format!(
                    "读取响应符号 {:?} 与请求 {symbol:?} 不一致",
                    response.symbol
                ));
            }
            validate_calibration_values(&response)?;
            values.push(response);
        }
        let mut lines = Vec::with_capacity(values.len());
        let mut next_drafts = HashMap::with_capacity(values.len());
        for value in values {
            lines.push(render_values(
                self.staged
                    .iter()
                    .find(|item| item.symbol == value.symbol)
                    .unwrap_or(&value),
            ));
            if next_drafts.insert(value.symbol.clone(), value).is_some() {
                return Err("读取响应包含重复符号，已保留原草稿".into());
            }
        }
        for staged in &self.staged {
            if let Some(value) = next_drafts.get(&staged.symbol)
                && self.drafts.get(&staged.symbol) != Some(value)
            {
                return Err(format!(
                    "{} 的设备值或定义已改变，请清除暂存后重读",
                    staged.symbol
                ));
            }
        }
        for (symbol, value) in next_drafts {
            self.drafts.insert(symbol, value);
        }
        Ok(lines.join("\n"))
    }

    async fn commit(&mut self, input: String) -> Result<String, String> {
        let token = self.require_lease()?;
        let values = parse_commit(&input, &self.drafts)?;
        self.validate_staged_commit(&values)?;
        let channel = self.channel().await?;

        let mut view = CalibrationViewClient::new(channel.clone());
        let mut writes = Vec::with_capacity(values.len());
        for value in values {
            let symbol = value.symbol.clone();
            let write = view
                .prepare(signed(value, &token)?)
                .await
                .map_err(|error| error.to_string())?
                .into_inner();
            if write.symbol != symbol {
                return Err("预检返回了其它符号，取消提交".into());
            }
            writes.push(write);
        }
        let batch = signed(p::BatchWriteRequest { writes }, &token)?;
        // 批次一旦发出，结果可能未知或已部分写入，不能再复用这批旧草稿。
        self.clear_edits();
        let result = CalibrationClient::new(channel)
            .write_batch(batch)
            .await
            .map_err(|error| {
                format!("批量写入结果未知，禁止直接重试；请重新读取并核对设备状态与审计：{error}")
            })?
            .into_inner();
        render_commit(result)
    }

    fn clear_edits(&mut self) {
        self.drafts.clear();
        self.staged.clear();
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

    async fn channel(&self) -> Result<Channel, String> {
        let endpoint = Endpoint::from_shared(format!("http://127.0.0.1:{}", self.port))
            .map_err(|error| format!("本机端口无效: {error}"))?
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(ACTION_TIMEOUT);
        endpoint
            .connect()
            .await
            .map_err(|error| format!("无法连接本机 daemon 127.0.0.1:{}：{error}", self.port))
    }
}

fn signed<T>(message: T, token: &str) -> Result<Request<T>, String> {
    let mut value =
        MetadataValue::try_from(token).map_err(|_| "写权令牌不是合法的 gRPC 元数据".to_owned())?;
    value.set_sensitive(true);
    let mut request = Request::new(message);
    request.metadata_mut().insert(LEASE_HEADER, value);
    Ok(request)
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
) -> Result<Vec<ParsedEdit>, String> {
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
            return Err(format!("第 {number} 行存在多个 =，无法确定数值"));
        }
        let symbol = raw_symbol.trim();
        if symbol.is_empty() || symbol.chars().any(char::is_whitespace) {
            return Err(format!("第 {number} 行的符号有歧义"));
        }
        if !seen.insert(symbol.to_owned()) {
            return Err(format!("提交内容重复符号: {symbol}"));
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
            ));
        }
        let changed = edited != original.values;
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
) -> Result<Vec<p::CalibrationValues>, String> {
    let values = parse_edits(input, drafts)?
        .into_iter()
        .filter_map(|edit| edit.changed.then_some(edit.values))
        .collect::<Vec<_>>();
    if values.is_empty() {
        return Err("没有已修改的标定值".to_owned());
    }
    if values.len() > MAX_BATCH_ITEMS {
        return Err(format!("一次最多提交 {MAX_BATCH_ITEMS} 项"));
    }
    Ok(values)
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

fn render_commit(result: p::BatchWriteResult) -> Result<String, String> {
    let committed = result.committed;
    let mut lines = vec![if committed {
        "批量提交成功".to_owned()
    } else {
        "批量提交失败".to_owned()
    }];
    let failure = if result.failure.trim().is_empty() {
        if committed { "无" } else { "未说明" }
    } else {
        result.failure.as_str()
    };
    lines.push(format!("失败: {failure}"));
    let unrestored = if result.unrestored.is_empty() {
        "无".to_owned()
    } else {
        result.unrestored.join(", ")
    };
    lines.push(format!("未恢复: {unrestored}"));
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
    if committed { Ok(text) } else { Err(text) }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert!(error.contains("暂存批次不一致"), "{error}");
            assert_eq!(editor.staged_text(), "a = 5 6\nb = 7 8");
            assert_eq!(editor.draft("a").expect("基线保留").1, [1.0, 2.0]);
        }
    }

    #[test]
    fn staged_commit_accepts_only_the_complete_batch() {
        let editor = staged_editor();
        let exact = parse_commit("a = 5 6\nb = 7 8", &editor.drafts).expect("解析完整批次");
        assert!(editor.validate_staged_commit(&exact).is_ok());
        let partial = parse_commit("a = 5 6", &editor.drafts).expect("解析子集");
        assert!(editor.validate_staged_commit(&partial).is_err());
    }

    #[test]
    fn direct_commit_without_staging_remains_allowed() {
        let mut editor = Editor::new(0);
        editor
            .drafts
            .insert("a".to_owned(), values("a", vec![1.0, 2.0]));
        let direct = parse_commit("a = 5 6", &editor.drafts).expect("解析直接提交");
        assert!(editor.validate_staged_commit(&direct).is_ok());
    }
}
