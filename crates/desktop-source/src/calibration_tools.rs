//! 标定协作工具组的共享边界。
//!
//! 这里复用手工标定编辑器的读取、预检与暂存规则，以及现有 dataset 比较模型，
//! 只把固定字段和有限条目送往 MCP。调用方必须在逐次人工确认后传入桌面端口与
//! 审批时的对象快照；数据集地址仅用于内存比较，不接受路径、URL 或写权令牌。设备
//! 读取与预检优先沿用桌面已持写权，否则临时取得并按次释放；页比较在返回前
//! 恢复进入时的页，恢复未确认即闭锁。

use crate::editor::{Action, CalibrationSnapshot, Editor, PageDiffFailure};
use openape_cal_core::{Address, Dataset, Entry, SourceMode, Symbol, Timestamp, diff};
use openape_proto::{self as p, AssistedAction};
use serde::Serialize;
use std::{collections::HashSet, future::Future, time::Duration};
use tokio::{
    sync::{oneshot, watch},
    time::{Instant, timeout_at},
};

const SCHEMA_VERSION: u32 = 1;
const MAX_RESULT_BYTES: usize = 480 * 1024;
const MAX_READ_SYMBOLS: usize = 16;
const MAX_READ_VALUES_PER_ITEM: usize = 32;
const MAX_READ_TOTAL_VALUES: usize = 128;
const MAX_PREPARE_VALUES: usize = 4096;
const MAX_OUTPUT_ITEMS: usize = 32;
const MAX_STAGE_CHANGES: usize = 32;
const MAX_SHAPE_DIMS: usize = 8;
const MAX_DATASET_ENTRIES: usize = 64;
const MAX_DATASET_RAW_BYTES: usize = 32;
const TOOL_TIMEOUT: Duration = Duration::from_secs(10);

const ERR_ARGUMENT: &str = "MCP_ARGUMENT: 标定只读工具参数不符合固定上限";
const ERR_READ_ARGUMENT: &str = "MCP_READ_ARGUMENT: 主通道端口或只读条件无效";
const ERR_READ_REJECTED: &str = "MCP_READ_REJECTED: 当前只读条件未获准或对象已改变";
const ERR_READ_TOO_LARGE: &str = "MCP_READ_TOO_LARGE: 当前只读结果超过固定上限";
const ERR_READ_FAILED: &str = "MCP_READ_FAILED: 当前只读操作未完成";
const ERR_RELEASE: &str = "MCP_UNKNOWN: 只读操作后的写权释放未确认，请人工核对桌面写权";
const ERR_PAGE_RESTORE: &str = "MCP_UNKNOWN: 页比较后的原标定页恢复未确认，请人工核对 ECU 标定页";
const ERR_PAGE_AND_LEASE: &str =
    "MCP_UNKNOWN: 原标定页恢复与写权释放均未确认，请人工核对 ECU 标定页与桌面写权";
const ERR_SELECTION: &str = "MCP_STOP: 请求对象不在当前标定选量中，需重新审批";
const ERR_SNAPSHOT: &str = "MCP_STOP: 当前标定编辑器状态不可用，需重新审批";
const ERR_STOPPED: &str = "MCP_STOP: 已接管、连接代次变化或授权已停止，标定只读工具未继续";
const ERR_TIMEOUT: &str = "MCP_READ_FAILED: 标定只读工具在固定时限内未完成，未继续";
const ERR_ACQUIRE_UNKNOWN: &str = "MCP_UNKNOWN: 临时写权申请结果未确认，请人工核对桌面写权";
const ERR_APPROVAL: &str = "MCP_STOP: 标定工具审批绑定已失效，需重新审批";

#[derive(Clone, Copy, Default)]
struct Flags {
    truncated: bool,
    redacted: bool,
}

#[derive(Serialize)]
struct Envelope<T> {
    schema_version: u32,
    kind: &'static str,
    read_only: bool,
    device_access: bool,
    truncated: bool,
    redacted: bool,
    data: T,
}

/// 人工确认后生成并只能由执行器消费一次的标定工具批准。
pub struct CalibrationApproval {
    action: AssistedAction,
    snapshot: Option<CalibrationSnapshot>,
    selected: Vec<String>,
    port: u16,
    restart: watch::Receiver<()>,
}

type ApprovedParts = (
    Option<CalibrationSnapshot>,
    Vec<String>,
    watch::Receiver<()>,
);

impl CalibrationApproval {
    pub(crate) fn approve(
        action: AssistedAction,
        snapshot: Option<CalibrationSnapshot>,
        selected: Vec<String>,
        port: u16,
        restart: watch::Receiver<()>,
    ) -> Result<Self, String> {
        let _ = describe(&action, snapshot.as_ref(), &selected)?;
        Ok(Self {
            action,
            snapshot,
            selected,
            port,
            restart,
        })
    }

    pub(crate) fn into_parts(
        self,
        action: &AssistedAction,
        port: u16,
    ) -> Result<ApprovedParts, String> {
        if &self.action != action || self.port != port {
            return Err(ERR_APPROVAL.to_owned());
        }
        Ok((self.snapshot, self.selected, self.restart))
    }
}

fn encode<T: Serialize>(
    kind: &'static str,
    device_access: bool,
    flags: Flags,
    data: T,
) -> Result<String, String> {
    let text = serde_json::to_string(&Envelope {
        schema_version: SCHEMA_VERSION,
        kind,
        read_only: kind != "calibration_page_diff",
        device_access,
        truncated: flags.truncated,
        redacted: flags.redacted,
        data,
    })
    .map_err(|_| ERR_READ_FAILED.to_owned())?;
    if text.len() > MAX_RESULT_BYTES {
        return Err(ERR_READ_TOO_LARGE.to_owned());
    }
    Ok(text)
}

/// 人工确认页面与执行端共用的一次性校验与摘要。
pub(crate) fn describe(
    action: &AssistedAction,
    snapshot: Option<&CalibrationSnapshot>,
    selected: &[String],
) -> Result<(String, Vec<(String, String)>), String> {
    match action {
        AssistedAction::CalibrationReadValues { symbols } => {
            let _snapshot = snapshot.ok_or_else(|| ERR_SNAPSHOT.to_owned())?;
            bounded_symbols(symbols)?;
            ensure_selected(symbols.iter().map(String::as_str), selected)?;
            let list = symbols.join(" ");
            Ok((
                format!(
                    "逐次批准 · 只读重读当前已授权标定值 · {} 项 · {}（不写入设备）",
                    symbols.len(),
                    list
                ),
                vec![("symbols".into(), list)],
            ))
        }
        AssistedAction::CalibrationPrepare {} => {
            let snapshot = snapshot.ok_or_else(|| ERR_SNAPSHOT.to_owned())?;
            let batch = snapshot
                .staged_batch()
                .map_err(|_| "MCP_STOP: 当前没有可预检的暂存批次".to_owned())?;
            let values = prepare_value_count(&batch)?;
            let list = snapshot
                .staged_symbols()
                .iter()
                .map(|symbol| public_symbol(symbol).0)
                .collect::<Vec<_>>()
                .join(" ");
            Ok((
                format!(
                    "逐次批准 · 只读预检当前暂存批次 · {} 项 / {} 个值 · {}（不写入设备）",
                    batch.len(),
                    values,
                    list
                ),
                vec![
                    ("symbols".into(), list),
                    ("values".into(), values.to_string()),
                ],
            ))
        }
        AssistedAction::CalibrationStagePreview { edits } => {
            let snapshot = snapshot.ok_or_else(|| ERR_SNAPSHOT.to_owned())?;
            bounded_stage_edits(edits)?;
            ensure_selected(edits.iter().map(|edit| edit.symbol.as_str()), selected)?;
            snapshot
                .staged_preview(edits)
                .map_err(|_| "MCP_STOP: 当前读取基线无法生成暂存预览".to_owned())?;
            let list = edits
                .iter()
                .map(|edit| edit.symbol.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let values = edits
                .iter()
                .map(|edit| {
                    format!(
                        "{}={}",
                        edit.symbol,
                        edit.values
                            .iter()
                            .map(|value| value.to_string())
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            Ok((
                format!(
                    "逐次批准 · 只读试算暂存预览 · {} 项（不修改暂存、不写设备）· {}",
                    edits.len(),
                    values
                ),
                vec![("symbols".into(), list), ("values".into(), values)],
            ))
        }
        AssistedAction::CalibrationPageDiff { reference, working } => Ok((
            format!(
                "逐次批准 · 比较 ECU 标定页 {reference} 与 {working}，完成后恢复原页（不写入标定值）"
            ),
            vec![
                ("reference_page".into(), reference.to_string()),
                ("working_page".into(), working.to_string()),
            ],
        )),
        AssistedAction::CalibrationDatasetDiff { left, right } => {
            let _ = build_datasets(left, right)?;
            let left_symbols = left
                .entries
                .iter()
                .map(|entry| entry.symbol.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let right_symbols = right
                .entries
                .iter()
                .map(|entry| entry.symbol.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let mode = dataset_mode_label(left.mode);
            Ok((
                format!(
                    "逐次批准 · 比较内联数据集 · {mode} · 左 {} 项 [{}] · 右 {} 项 [{}]（不读文件、不访问设备）",
                    left.entries.len(),
                    left_symbols,
                    right.entries.len(),
                    right_symbols
                ),
                vec![
                    ("mode".into(), mode.into()),
                    (
                        "left".into(),
                        format!("{}: {left_symbols}", left.entries.len()),
                    ),
                    (
                        "right".into(),
                        format!("{}: {right_symbols}", right.entries.len()),
                    ),
                ],
            ))
        }
        _ => Err(ERR_ARGUMENT.to_owned()),
    }
}

struct ApprovalStops<'a> {
    stop: &'a mut oneshot::Receiver<()>,
    peer: &'a mut oneshot::Receiver<()>,
}

impl ApprovalStops<'_> {
    fn requested(&mut self) -> bool {
        let Self { stop, peer } = self;
        stop_requested(stop) || stop_requested(peer)
    }

    async fn wait(&mut self) {
        let Self { stop, peer } = self;
        tokio::select! {
            _ = &mut **stop => {}
            _ = &mut **peer => {}
        }
    }
}

/// 在已通过人工确认的执行路径中产生有界结果。
pub(crate) async fn apply(
    port: u16,
    action: &AssistedAction,
    snapshot: Option<CalibrationSnapshot>,
    selected: Vec<String>,
    desktop_editor: Option<&mut Editor>,
    (stop, peer_stop): (&mut oneshot::Receiver<()>, &mut oneshot::Receiver<()>),
    restart: &mut watch::Receiver<()>,
) -> Result<String, String> {
    let mut stops = ApprovalStops {
        stop,
        peer: peer_stop,
    };
    let stop = &mut stops;
    let _ = describe(action, snapshot.as_ref(), &selected)?;
    let deadline = Instant::now() + TOOL_TIMEOUT;
    control_ready(deadline, stop, restart)?;
    match action {
        AssistedAction::CalibrationReadValues { symbols } => {
            if let Some(editor) = desktop_editor
                && editor.has_lease()
            {
                read_values_with_editor(editor, symbols, deadline, stop, restart).await
            } else {
                read_values(port, symbols, deadline, stop, restart).await
            }
        }
        AssistedAction::CalibrationPrepare {} => {
            let snapshot = snapshot.ok_or_else(|| ERR_SNAPSHOT.to_owned())?;
            if let Some(editor) = desktop_editor
                && editor.has_lease()
            {
                prepare_with_editor(&snapshot, editor, deadline, stop, restart).await
            } else {
                prepare(port, &snapshot, deadline, stop, restart).await
            }
        }
        AssistedAction::CalibrationStagePreview { edits } => {
            let snapshot = snapshot.ok_or_else(|| ERR_SNAPSHOT.to_owned())?;
            let output = render_stage(
                &snapshot
                    .staged_preview(edits)
                    .map_err(|_| "MCP_STOP: 当前读取基线无法生成暂存预览".to_owned())?,
            )?;
            control_ready(deadline, stop, restart)?;
            Ok(output)
        }
        AssistedAction::CalibrationPageDiff { reference, working } => {
            let mut temporary;
            let editor = if let Some(editor) = desktop_editor.filter(|e| e.has_lease()) {
                temporary = None;
                editor
            } else {
                temporary = Some(acquire_temporary(port, deadline, stop, restart).await?);
                temporary.as_mut().ok_or(ERR_READ_FAILED)?.editor_mut()?
            };
            let result = bounded(
                deadline,
                stop,
                restart,
                page_diff_with_editor(editor, *reference, *working),
            )
            .await;
            let result = match result {
                Err(error) if error == ERR_STOPPED || error == ERR_TIMEOUT => {
                    Err(ERR_PAGE_RESTORE.to_owned())
                }
                other => other,
            };
            match temporary {
                Some(lease) => lease.finish(result).await,
                None => result,
            }
        }
        AssistedAction::CalibrationDatasetDiff { left, right } => {
            let output = dataset_diff(left, right)?;
            control_ready(deadline, stop, restart)?;
            Ok(output)
        }
        _ => Err(ERR_ARGUMENT.to_owned()),
    }
}

fn stop_requested(stop: &mut oneshot::Receiver<()>) -> bool {
    !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty))
}

fn restart_changed(restart: &mut watch::Receiver<()>) -> bool {
    !matches!(restart.has_changed(), Ok(false))
}

fn control_ready(
    deadline: Instant,
    stop: &mut ApprovalStops<'_>,
    restart: &mut watch::Receiver<()>,
) -> Result<(), String> {
    if stop.requested() || restart_changed(restart) {
        return Err(ERR_STOPPED.to_owned());
    }
    if Instant::now() >= deadline {
        return Err(ERR_TIMEOUT.to_owned());
    }
    Ok(())
}

async fn wait_control(stop: &mut ApprovalStops<'_>, restart: &mut watch::Receiver<()>) {
    tokio::select! {
        _ = stop.wait() => {}
        _ = restart.changed() => {}
    }
}

async fn bounded<T, F>(
    deadline: Instant,
    stop: &mut ApprovalStops<'_>,
    restart: &mut watch::Receiver<()>,
    future: F,
) -> Result<T, String>
where
    F: Future<Output = Result<T, String>>,
{
    control_ready(deadline, stop, restart)?;
    tokio::select! {
        biased;
        _ = wait_control(stop, restart) => Err(ERR_STOPPED.to_owned()),
        result = timeout_at(deadline, future) => match result {
            Ok(result) => result,
            Err(_) => Err(ERR_TIMEOUT.to_owned()),
        },
    }
}

struct TemporaryLease {
    editor: Option<Editor>,
}

impl TemporaryLease {
    fn new(editor: Editor) -> Self {
        Self {
            editor: Some(editor),
        }
    }

    fn editor(&self) -> Result<&Editor, String> {
        self.editor
            .as_ref()
            .ok_or_else(|| ERR_READ_FAILED.to_owned())
    }

    fn editor_mut(&mut self) -> Result<&mut Editor, String> {
        self.editor
            .as_mut()
            .ok_or_else(|| ERR_READ_FAILED.to_owned())
    }

    async fn finish(mut self, result: Result<String, String>) -> Result<String, String> {
        let released = match self.editor.as_mut() {
            Some(editor) => editor.run_detailed(Action::Release).await.is_ok(),
            None => true,
        };
        if !released {
            return Err(
                if matches!(&result, Err(error) if error == ERR_PAGE_RESTORE) {
                    ERR_PAGE_AND_LEASE
                } else {
                    ERR_RELEASE
                }
                .to_owned(),
            );
        }
        self.editor = None;
        result
    }
}

impl Drop for TemporaryLease {
    fn drop(&mut self) {
        let Some(mut editor) = self.editor.take() else {
            return;
        };
        if !editor.has_lease() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            let _ = editor.run_detailed(Action::Release).await;
        });
    }
}

async fn acquire_temporary(
    port: u16,
    deadline: Instant,
    stop: &mut ApprovalStops<'_>,
    restart: &mut watch::Receiver<()>,
) -> Result<TemporaryLease, String> {
    if port == 0 {
        return Err(ERR_READ_ARGUMENT.to_owned());
    }
    control_ready(deadline, stop, restart)?;
    let (tx, mut rx) = oneshot::channel();
    tokio::spawn(async move {
        if tx.is_closed() {
            return;
        }
        // 发送前就把租约装入清理守卫，防止发送成功、接收端尚未取走即取消。
        let _ = tx.send(Editor::acquire_for_mcp(port).await.map(TemporaryLease::new));
    });
    tokio::select! {
        biased;
        _ = wait_control(stop, restart) => Err(ERR_ACQUIRE_UNKNOWN.to_owned()),
        result = timeout_at(deadline, &mut rx) => match result {
            Ok(Ok(Ok(lease))) => Ok(lease),
            Ok(Ok(Err(_))) => Err(ERR_READ_REJECTED.to_owned()),
            Ok(Err(_)) | Err(_) => Err(ERR_ACQUIRE_UNKNOWN.to_owned()),
        },
    }
}

fn bounded_symbols(symbols: &[String]) -> Result<(), String> {
    if symbols.is_empty() || symbols.len() > MAX_READ_SYMBOLS {
        return Err(ERR_ARGUMENT.to_owned());
    }
    for (index, symbol) in symbols.iter().enumerate() {
        if !valid_symbol(symbol) || symbols[..index].iter().any(|seen| seen == symbol) {
            return Err(ERR_ARGUMENT.to_owned());
        }
    }
    Ok(())
}

fn valid_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol.len() <= 64
        && symbol
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
}

fn bounded_stage_edits(edits: &[p::CalibrationEdit]) -> Result<(), String> {
    if edits.is_empty() || edits.len() > MAX_READ_SYMBOLS {
        return Err(ERR_ARGUMENT.to_owned());
    }
    let mut seen = HashSet::new();
    let mut total = 0usize;
    for edit in edits {
        if !valid_symbol(&edit.symbol)
            || !seen.insert(edit.symbol.as_str())
            || edit.values.is_empty()
            || edit.values.len() > 64
            || edit.values.iter().any(|value| !value.is_finite())
        {
            return Err(ERR_ARGUMENT.to_owned());
        }
        total = total.saturating_add(edit.values.len());
        if total > 256 {
            return Err(ERR_ARGUMENT.to_owned());
        }
    }
    Ok(())
}

fn ensure_selected<'a>(
    symbols: impl Iterator<Item = &'a str>,
    selected: &[String],
) -> Result<(), String> {
    let mut count = 0usize;
    for symbol in symbols {
        count += 1;
        if count > MAX_READ_SYMBOLS || !selected.iter().any(|item| item == symbol) {
            return Err(ERR_SELECTION.to_owned());
        }
    }
    if count == 0 {
        return Err(ERR_ARGUMENT.to_owned());
    }
    Ok(())
}

fn prepare_value_count(batch: &[p::CalibrationValues]) -> Result<usize, String> {
    if batch.is_empty() || batch.len() > 256 {
        return Err(ERR_ARGUMENT.to_owned());
    }
    let total = batch.iter().fold(0usize, |total, item| {
        total.saturating_add(item.values.len())
    });
    if total == 0 {
        return Err(ERR_ARGUMENT.to_owned());
    }
    if total > MAX_PREPARE_VALUES {
        return Err(ERR_READ_TOO_LARGE.to_owned());
    }
    Ok(total)
}

fn dataset_mode_label(mode: p::CalibrationDatasetMode) -> &'static str {
    match mode {
        p::CalibrationDatasetMode::ElfOnly => "elf_only",
        p::CalibrationDatasetMode::WithA2l => "with_a2l",
    }
}

async fn read_values(
    port: u16,
    symbols: &[String],
    deadline: Instant,
    stop: &mut ApprovalStops<'_>,
    restart: &mut watch::Receiver<()>,
) -> Result<String, String> {
    let mut lease = acquire_temporary(port, deadline, stop, restart).await?;
    let read = {
        let editor = lease.editor_mut()?;
        bounded(deadline, stop, restart, async {
            editor
                .run_detailed(Action::Read(symbols.join(" ")))
                .await
                .map_err(|_| ERR_READ_REJECTED.to_owned())
        })
        .await
    };
    let result = match read {
        Ok(_) => match control_ready(deadline, stop, restart) {
            Ok(()) => match lease.editor() {
                Ok(editor) => render_read(editor, symbols),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };
    lease.finish(result).await
}

/// 使用桌面当前写权创建临时只读句柄，不修改桌面草稿，也不释放共享租约。
async fn read_values_with_editor(
    editor: &mut Editor,
    symbols: &[String],
    deadline: Instant,
    stop: &mut ApprovalStops<'_>,
    restart: &mut watch::Receiver<()>,
) -> Result<String, String> {
    let handle = bounded(deadline, stop, restart, async {
        editor
            .read_with_shared_lease(symbols.join(" "))
            .await
            .map_err(|_| ERR_READ_REJECTED.to_owned())
    })
    .await?;
    control_ready(deadline, stop, restart)?;
    render_read(&handle, symbols)
}

async fn prepare(
    port: u16,
    snapshot: &CalibrationSnapshot,
    deadline: Instant,
    stop: &mut ApprovalStops<'_>,
    restart: &mut watch::Receiver<()>,
) -> Result<String, String> {
    let batch = snapshot
        .staged_batch()
        .map_err(|_| ERR_ARGUMENT.to_owned())?;
    let total_values = prepare_value_count(&batch)?;
    let mut lease = acquire_temporary(port, deadline, stop, restart).await?;
    let prepared = {
        let editor = lease.editor_mut()?;
        bounded(deadline, stop, restart, async {
            editor
                .prepare_batch_detailed(&batch)
                .await
                .map_err(|_| ERR_READ_REJECTED.to_owned())
        })
        .await
    };
    let result = match prepared {
        Ok(prepared) => match control_ready(deadline, stop, restart) {
            Ok(()) => render_prepare(&batch, total_values, prepared),
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };
    lease.finish(result).await
}

/// 复用桌面当前已持写权，不额外申请或释放写权；只执行预检，不写入设备。
async fn prepare_with_editor(
    snapshot: &CalibrationSnapshot,
    editor: &mut Editor,
    deadline: Instant,
    stop: &mut ApprovalStops<'_>,
    restart: &mut watch::Receiver<()>,
) -> Result<String, String> {
    let batch = snapshot
        .staged_batch()
        .map_err(|_| ERR_ARGUMENT.to_owned())?;
    let total_values = prepare_value_count(&batch)?;
    let prepared = bounded(deadline, stop, restart, async {
        editor
            .prepare_batch_detailed(&batch)
            .await
            .map_err(|_| ERR_READ_REJECTED.to_owned())
    })
    .await?;
    control_ready(deadline, stop, restart)?;
    render_prepare(&batch, total_values, prepared)
}

/// 使用桌面当前写权比较，并保留桌面租约；原页恢复未确认仍返回闭锁错误。
pub(crate) async fn page_diff_with_editor(
    editor: &mut Editor,
    reference: u8,
    working: u8,
) -> Result<String, String> {
    let response = match editor
        .diff_pages_with_shared_lease(reference, working)
        .await
    {
        Ok(response) => response,
        Err(PageDiffFailure::Rejected) => return Err(ERR_READ_REJECTED.to_owned()),
        Err(PageDiffFailure::RestoreUnknown) => return Err(ERR_PAGE_RESTORE.to_owned()),
    };
    render_page_diff(reference, working, &response)
}

#[derive(Serialize)]
struct ReadData {
    requested: usize,
    total_values: usize,
    shown_values: usize,
    omitted_values: usize,
    items: Vec<ReadItem>,
}

#[derive(Serialize)]
struct ReadItem {
    index: usize,
    symbol: String,
    shape: Vec<u32>,
    shape_truncated: bool,
    value_count: usize,
    values: Vec<f64>,
    values_truncated: bool,
    ascii: bool,
    has_range: bool,
}

fn render_read(editor: &Editor, symbols: &[String]) -> Result<String, String> {
    let mut flags = Flags::default();
    let mut items = Vec::with_capacity(symbols.len());
    let mut total_values = 0usize;
    let mut shown_values = 0usize;
    let mut remaining = MAX_READ_TOTAL_VALUES;
    for (index, symbol) in symbols.iter().enumerate() {
        let (shape, values) = editor
            .draft(symbol)
            .ok_or_else(|| ERR_READ_FAILED.to_owned())?;
        if values.iter().any(|value| !value.is_finite()) {
            return Err(ERR_READ_FAILED.to_owned());
        }
        total_values = total_values.saturating_add(values.len());
        let (shape_out, shape_truncated) = if shape.len() > MAX_SHAPE_DIMS {
            flags.truncated = true;
            (shape[..MAX_SHAPE_DIMS].to_vec(), true)
        } else {
            (shape.to_vec(), false)
        };
        let take = values.len().min(MAX_READ_VALUES_PER_ITEM).min(remaining);
        remaining -= take;
        shown_values = shown_values.saturating_add(take);
        let values_truncated = take < values.len();
        flags.truncated |= values_truncated;
        let metadata = editor.metadata(symbol);
        items.push(ReadItem {
            index,
            symbol: symbol.clone(),
            shape: shape_out,
            shape_truncated,
            value_count: values.len(),
            values: values[..take].to_vec(),
            values_truncated,
            ascii: metadata.is_some_and(|meta| meta.ascii()),
            has_range: metadata.is_some_and(|meta| meta.range().is_some()),
        });
    }
    encode(
        "calibration_read_values",
        true,
        flags,
        ReadData {
            requested: symbols.len(),
            total_values,
            shown_values,
            omitted_values: total_values.saturating_sub(shown_values),
            items,
        },
    )
}

#[derive(Serialize)]
struct PrepareData {
    staged_items: usize,
    staged_values: usize,
    writes_checked: usize,
    symbols: Vec<String>,
    symbols_truncated: bool,
}

fn render_prepare(
    batch: &[p::CalibrationValues],
    total_values: usize,
    writes_checked: usize,
) -> Result<String, String> {
    if writes_checked != batch.len() {
        return Err(ERR_READ_FAILED.to_owned());
    }
    let mut flags = Flags::default();
    let symbols_truncated = batch.len() > MAX_OUTPUT_ITEMS;
    flags.truncated = symbols_truncated;
    let mut symbols = Vec::with_capacity(batch.len().min(MAX_OUTPUT_ITEMS));
    for item in batch.iter().take(MAX_OUTPUT_ITEMS) {
        let (symbol, redacted) = public_symbol(&item.symbol);
        flags.redacted |= redacted;
        symbols.push(symbol);
    }
    encode(
        "calibration_prepare",
        false,
        flags,
        PrepareData {
            staged_items: batch.len(),
            staged_values: total_values,
            writes_checked,
            symbols,
            symbols_truncated,
        },
    )
}

#[derive(Serialize)]
struct StageData {
    input_items: usize,
    projected_items: usize,
    total_changed_cells: usize,
    omitted_changes: usize,
    items: Vec<StageItem>,
}

#[derive(Serialize)]
struct StageItem {
    index: usize,
    symbol: String,
    shape: Vec<u32>,
    shape_truncated: bool,
    value_count: usize,
    retains_change: bool,
    changed_cells: usize,
    changes: Vec<StageChange>,
    changes_truncated: bool,
}

#[derive(Serialize)]
struct StageChange {
    index: usize,
    before: f64,
    after: f64,
}

fn render_stage(preview: &crate::editor::StagedPreview) -> Result<String, String> {
    let mut flags = Flags::default();
    let mut total_changed_cells = 0usize;
    let mut shown_changes = 0usize;
    let mut remaining = MAX_STAGE_CHANGES;
    let mut items = Vec::with_capacity(preview.items.len());
    for (index, item) in preview.items.iter().enumerate() {
        total_changed_cells = total_changed_cells.saturating_add(item.changes.len());
        let (shape, shape_truncated) = if item.shape.len() > MAX_SHAPE_DIMS {
            flags.truncated = true;
            (item.shape[..MAX_SHAPE_DIMS].to_vec(), true)
        } else {
            (item.shape.clone(), false)
        };
        let take = item.changes.len().min(remaining);
        remaining -= take;
        shown_changes = shown_changes.saturating_add(take);
        let changes_truncated = take < item.changes.len();
        flags.truncated |= changes_truncated;
        let changes = item
            .changes
            .iter()
            .take(take)
            .map(|&(index, before, after)| StageChange {
                index,
                before,
                after,
            })
            .collect();
        items.push(StageItem {
            index,
            symbol: item.symbol.clone(),
            shape,
            shape_truncated,
            value_count: item.value_count,
            retains_change: item.retains_change,
            changed_cells: item.changes.len(),
            changes,
            changes_truncated,
        });
    }
    encode(
        "calibration_stage_preview",
        false,
        flags,
        StageData {
            input_items: items.len(),
            projected_items: preview.projected_items,
            total_changed_cells,
            omitted_changes: total_changed_cells.saturating_sub(shown_changes),
            items,
        },
    )
}

#[derive(Serialize)]
struct PageDiffData {
    reference_page: u8,
    working_page: u8,
    total_differences: usize,
    shown: usize,
    omitted: usize,
    items: Vec<PageDiffItem>,
}

#[derive(Serialize)]
struct PageDiffItem {
    index: usize,
    symbol: String,
    in_reference: bool,
    in_working: bool,
    changed: bool,
}

fn render_page_diff(
    reference: u8,
    working: u8,
    response: &p::PageDiffResponse,
) -> Result<String, String> {
    if response.reference_page != u32::from(reference)
        || response.working_page != u32::from(working)
    {
        return Err(ERR_READ_FAILED.to_owned());
    }
    let mut flags = Flags::default();
    let total = response.differences.len();
    flags.truncated = total > MAX_OUTPUT_ITEMS;
    let mut items = Vec::with_capacity(total.min(MAX_OUTPUT_ITEMS));
    for (index, difference) in response
        .differences
        .iter()
        .enumerate()
        .take(MAX_OUTPUT_ITEMS)
    {
        let (symbol, redacted) = public_symbol(&difference.symbol);
        flags.redacted |= redacted;
        items.push(PageDiffItem {
            index,
            symbol,
            in_reference: difference.in_reference,
            in_working: difference.in_working,
            changed: difference.in_reference != difference.in_working
                || difference.reference_hex != difference.working_hex,
        });
    }
    let shown = items.len();
    encode(
        "calibration_page_diff",
        true,
        flags,
        PageDiffData {
            reference_page: reference,
            working_page: working,
            total_differences: total,
            shown,
            omitted: total.saturating_sub(shown),
            items,
        },
    )
}

#[derive(Serialize)]
struct DatasetDiffData {
    mode: &'static str,
    left_entries: usize,
    right_entries: usize,
    total_differences: usize,
    shown: usize,
    omitted: usize,
    items: Vec<DatasetDiffItem>,
}

#[derive(Serialize)]
struct DatasetDiffItem {
    index: usize,
    symbol: String,
    in_left: bool,
    in_right: bool,
    changed: bool,
}

pub(crate) fn dataset_diff(
    left: &p::CalibrationDatasetInput,
    right: &p::CalibrationDatasetInput,
) -> Result<String, String> {
    let mode = dataset_mode_label(left.mode);
    let (left, right) = build_datasets(left, right)?;
    let differences = diff(&left, &right).map_err(|_| ERR_READ_REJECTED.to_owned())?;
    let mut flags = Flags::default();
    let total = differences.len();
    flags.truncated = total > MAX_OUTPUT_ITEMS;
    let items = differences
        .iter()
        .enumerate()
        .take(MAX_OUTPUT_ITEMS)
        .map(|(index, difference)| DatasetDiffItem {
            index,
            symbol: difference.symbol().to_string(),
            in_left: difference.left().is_some(),
            in_right: difference.right().is_some(),
            changed: match (difference.left(), difference.right()) {
                (Some(left), Some(right)) => left != right,
                _ => true,
            },
        })
        .collect::<Vec<_>>();
    let shown = items.len();
    encode(
        "calibration_dataset_diff",
        false,
        flags,
        DatasetDiffData {
            mode,
            left_entries: left.entries().len(),
            right_entries: right.entries().len(),
            total_differences: total,
            shown,
            omitted: total.saturating_sub(shown),
            items,
        },
    )
}

fn build_datasets(
    left: &p::CalibrationDatasetInput,
    right: &p::CalibrationDatasetInput,
) -> Result<(Dataset, Dataset), String> {
    if left.mode != right.mode {
        return Err(ERR_ARGUMENT.to_owned());
    }
    let mode = source_mode(&left.mode);
    let left = build_dataset(left, mode)?;
    let right = build_dataset(right, mode)?;
    Ok((left, right))
}

fn source_mode(mode: &p::CalibrationDatasetMode) -> SourceMode {
    match mode {
        p::CalibrationDatasetMode::ElfOnly => SourceMode::ElfOnly,
        p::CalibrationDatasetMode::WithA2l => SourceMode::WithA2l,
    }
}

fn build_dataset(input: &p::CalibrationDatasetInput, mode: SourceMode) -> Result<Dataset, String> {
    if input.entries.is_empty() || input.entries.len() > MAX_DATASET_ENTRIES {
        return Err(ERR_ARGUMENT.to_owned());
    }
    let mut entries = Vec::with_capacity(input.entries.len());
    for entry in &input.entries {
        if !valid_symbol(&entry.symbol) {
            return Err(ERR_ARGUMENT.to_owned());
        }
        let symbol = Symbol::new(&entry.symbol).ok_or_else(|| ERR_ARGUMENT.to_owned())?;
        let address = parse_address(&entry.address).ok_or_else(|| ERR_ARGUMENT.to_owned())?;
        let raw = openape_cal_core::hex::decode(&entry.raw_hex)
            .filter(|bytes| !bytes.is_empty() && bytes.len() <= MAX_DATASET_RAW_BYTES)
            .ok_or_else(|| ERR_ARGUMENT.to_owned())?;
        entries.push(Entry::new(symbol, address, raw).ok_or_else(|| ERR_ARGUMENT.to_owned())?);
    }
    Dataset::new(mode, Timestamp::from_unix_ms(0), entries).map_err(|_| ERR_ARGUMENT.to_owned())
}

fn parse_address(text: &str) -> Option<Address> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    if digits.is_empty() || digits.len() > 8 {
        return None;
    }
    u32::from_str_radix(digits, 16).ok().map(Address::new)
}

fn public_symbol(raw: &str) -> (String, bool) {
    if valid_symbol(raw) {
        (raw.to_owned(), false)
    } else {
        ("[redacted]".to_owned(), true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::CalibrationMetadata;
    use std::collections::HashMap;

    fn dataset(mode: p::CalibrationDatasetMode) -> p::CalibrationDatasetInput {
        p::CalibrationDatasetInput {
            mode,
            entries: vec![
                p::CalibrationDatasetEntry {
                    symbol: "alpha".into(),
                    address: "0x00001000".into(),
                    raw_hex: "0102".into(),
                },
                p::CalibrationDatasetEntry {
                    symbol: "beta".into(),
                    address: "0x00001004".into(),
                    raw_hex: "0304".into(),
                },
            ],
        }
    }

    #[test]
    fn dataset_diff_hides_addresses_and_raw_bytes() {
        let left = dataset(p::CalibrationDatasetMode::WithA2l);
        let mut right = dataset(p::CalibrationDatasetMode::WithA2l);
        right.entries[0].raw_hex = "ffff".into();
        right.entries.push(p::CalibrationDatasetEntry {
            symbol: "gamma".into(),
            address: "0x00001008".into(),
            raw_hex: "deadbeef".into(),
        });
        let text = dataset_diff(&left, &right).expect("有界 dataset 比较");
        assert!(!text.contains("0x00001000"));
        assert!(!text.contains("deadbeef"));
        assert!(!text.contains("ffff"));
        let value: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(value["kind"], "calibration_dataset_diff");
        assert_eq!(value["read_only"], true);
        assert_eq!(value["data"]["items"].as_array().expect("差异").len(), 2);
        assert!(value["data"]["items"][0].get("address").is_none());
        assert!(value["data"]["items"][0].get("raw_hex").is_none());
    }

    #[test]
    fn page_diff_is_bounded_and_hides_raw_data() {
        let differences = (0..40)
            .map(|index| p::Difference {
                symbol: format!("cal_{index}"),
                address: format!("0x{:08x}", index * 4),
                reference_hex: "0102".into(),
                working_hex: "0304".into(),
                in_reference: true,
                in_working: true,
            })
            .collect();
        let response = p::PageDiffResponse {
            reference_page: 1,
            working_page: 2,
            differences,
        };
        let text = render_page_diff(1, 2, &response).expect("页差异摘要");
        let value: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(value["data"]["total_differences"], 40);
        assert_eq!(value["data"]["shown"], 32);
        assert_eq!(value["data"]["omitted"], 8);
        assert_eq!(value["truncated"], true);
        assert!(!text.contains("0x00000000"));
        assert!(!text.contains("0102"));
        assert!(!text.contains("0304"));
    }

    #[test]
    fn prepare_summary_redacts_non_symbol_text() {
        let batch = vec![
            p::CalibrationValues {
                symbol: "/private/calibration-secret".into(),
                shape: vec![1],
                values: vec![1.0],
            },
            p::CalibrationValues {
                symbol: "cal_kp".into(),
                shape: vec![1],
                values: vec![2.0],
            },
        ];
        let snapshot = CalibrationSnapshot {
            drafts: HashMap::new(),
            metadata: HashMap::new(),
            staged: batch.clone(),
        };
        let action = AssistedAction::CalibrationPrepare {};
        let (summary, parameters) = describe(&action, Some(&snapshot), &[]).expect("固定审批摘要");
        assert!(!summary.contains("/private/calibration-secret"));
        assert!(
            parameters
                .iter()
                .all(|(_, value)| !value.contains("/private/calibration-secret"))
        );

        let text = render_prepare(&batch, 2, 2).expect("有界预检摘要");
        assert!(!text.contains("/private/calibration-secret"));
        let value: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(value["redacted"], true);
        assert_eq!(value["data"]["symbols"][0], "[redacted]");
        assert_eq!(value["data"]["symbols"][1], "cal_kp");
    }

    #[test]
    fn readonly_group_requires_selected_objects_and_fixed_bounds() {
        let mut drafts = HashMap::new();
        drafts.insert(
            "cal_kp".into(),
            p::CalibrationValues {
                symbol: "cal_kp".into(),
                shape: Vec::new(),
                values: vec![1.5],
            },
        );
        let mut metadata = HashMap::new();
        metadata.insert(
            "cal_kp".into(),
            CalibrationMetadata::new(false, None, Some(1.0), Some(3.0)),
        );
        let snapshot = CalibrationSnapshot {
            drafts,
            metadata,
            staged: Vec::new(),
        };
        let read = AssistedAction::CalibrationReadValues {
            symbols: vec!["cal_kp".into()],
        };
        assert!(describe(&read, Some(&snapshot), &["cal_kp".into()]).is_ok());
        assert!(describe(&read, Some(&snapshot), &["other".into()]).is_err());
        let too_many = AssistedAction::CalibrationReadValues {
            symbols: (0..17).map(|index| format!("cal_{index}")).collect(),
        };
        assert!(describe(&too_many, Some(&snapshot), &[]).is_err());
        let unknown = AssistedAction::CalibrationStagePreview {
            edits: vec![p::CalibrationEdit {
                symbol: "missing".into(),
                values: vec![2.0],
            }],
        };
        assert!(
            describe(&unknown, Some(&snapshot), &["missing".into()]).is_err(),
            "不能预览未读取对象"
        );
    }

    #[test]
    fn approval_is_bound_to_action_and_port() {
        let action = AssistedAction::CalibrationDatasetDiff {
            left: dataset(p::CalibrationDatasetMode::ElfOnly),
            right: dataset(p::CalibrationDatasetMode::ElfOnly),
        };
        let (_tx, restart) = watch::channel(());
        let approval = CalibrationApproval::approve(action.clone(), None, Vec::new(), 7, restart)
            .expect("合法批准");
        assert!(approval.into_parts(&action, 8).is_err());

        let (_tx, restart) = watch::channel(());
        let approval = CalibrationApproval::approve(action.clone(), None, Vec::new(), 7, restart)
            .expect("合法批准");
        assert!(
            approval
                .into_parts(&AssistedAction::CalibrationPrepare {}, 7)
                .is_err()
        );
    }

    #[test]
    fn stage_preview_reuses_editor_validation_without_mutating_snapshot() {
        let mut drafts = HashMap::new();
        drafts.insert(
            "cal_kp".into(),
            p::CalibrationValues {
                symbol: "cal_kp".into(),
                shape: Vec::new(),
                values: vec![1.5],
            },
        );
        let mut metadata = HashMap::new();
        metadata.insert(
            "cal_kp".into(),
            CalibrationMetadata::new(false, None, Some(1.0), Some(3.0)),
        );
        let snapshot = CalibrationSnapshot {
            drafts,
            metadata,
            staged: Vec::new(),
        };
        let before = snapshot.clone();
        let edits = vec![p::CalibrationEdit {
            symbol: "cal_kp".into(),
            values: vec![2.5],
        }];
        let preview = snapshot.staged_preview(&edits).expect("只读试算");
        assert_eq!(snapshot, before);
        assert_eq!(preview.projected_items, 1);
        let text = render_stage(&preview).expect("有界预览");
        let value: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(value["data"]["items"][0]["retains_change"], true);
        assert_eq!(value["data"]["items"][0]["changes"][0]["before"], 1.5);
        assert_eq!(value["data"]["items"][0]["changes"][0]["after"], 2.5);
        assert!(snapshot.staged_is_empty());
    }
}
