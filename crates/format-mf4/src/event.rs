//! 标准 MDF4 EVBLOCK（`##EV`）的写出与读回。
//!
//! `mf4-rs` 5.2.0 尚未提供事件块 API，本模块只补时间事件这一层：
//! 固定点事件与秒同步（`ev_sync_type = 1`），每个事件可带名称和注释
//! 两个 `##TX` 文本块。时间以微秒传入，落盘为
//! `ev_sync_base = timestamp_us`、`ev_sync_factor = 1e-6`，与 asammdf
//! 的 EventBlock 口径一致。读回按标准参数区解析事件自身字段，作用域、
//! 附件与范围链接不进入 [`Event`] 模型。

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use mf4_rs::blocks::common::BlockHeader;
use mf4_rs::blocks::text_block::TextBlock;
use mf4_rs::error::MdfError;
use mf4_rs::writer::mdf_writer::MdfWriter;

use crate::Error;

/// MDF4 事件类型：录制开始。
pub const EVENT_TYPE_RECORDING: u8 = 0;
/// MDF4 事件类型：录制中断。
pub const EVENT_TYPE_RECORDING_INTERRUPT: u8 = 1;
/// MDF4 事件类型：采集中断。
pub const EVENT_TYPE_ACQUISITION_INTERRUPT: u8 = 2;
/// MDF4 事件类型：开始录制触发。
pub const EVENT_TYPE_START_RECORDING_TRIGGER: u8 = 3;
/// MDF4 事件类型：停止录制触发。
pub const EVENT_TYPE_STOP_RECORDING_TRIGGER: u8 = 4;
/// MDF4 事件类型：触发。
pub const EVENT_TYPE_TRIGGER: u8 = 5;
/// MDF4 事件类型：时间标记（Bookmark）。
pub const EVENT_TYPE_MARKER: u8 = 6;

/// MDF4 事件原因：其他。
pub const EVENT_CAUSE_OTHER: u8 = 0;
/// MDF4 事件原因：错误。
pub const EVENT_CAUSE_ERROR: u8 = 1;
/// MDF4 事件原因：工具。
pub const EVENT_CAUSE_TOOL: u8 = 2;
/// MDF4 事件原因：脚本。
pub const EVENT_CAUSE_SCRIPT: u8 = 3;
/// MDF4 事件原因：用户。
pub const EVENT_CAUSE_USER: u8 = 4;

const SYNC_TYPE_SECONDS: u8 = 1;
const RANGE_TYPE_POINT: u8 = 0;
const FLAG_EVENT_GROUP_NAME: u8 = 1 << 1;
const MICROSECOND_FACTOR_S: f64 = 1e-6;
const EVENT_FIXED_LINKS: usize = 5;
const EVENT_PARAMS_LEN: usize = 32;
const HD_START: u64 = 64;
const HD_BLOCK_LEN: usize = 104;
const HD_FIRST_EVENT_LINK: u64 = 56;

/// 一条标准 MDF4 时间事件（`##EV` 块）。
///
/// 写出固定为点事件、秒同步，时间由 [`Event::timestamp_us`] 转成
/// `ev_sync_base`/`ev_sync_factor`；`event_type` 取 [`EVENT_TYPE_MARKER`]
/// 时表示时间标记，`cause` 区分手动、脚本、错误等来源。读回还原时间、
/// 类型、原因、名称与注释，不展开作用域、附件或范围关系。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// 相对采集起点的微秒时间。
    pub timestamp_us: u64,
    /// MDF4 `ev_event_type`，默认时间标记 [`EVENT_TYPE_MARKER`]。
    pub event_type: u8,
    /// MDF4 `ev_cause`，默认工具 [`EVENT_CAUSE_TOOL`]。
    pub cause: u8,
    /// 事件名（写入名称 `##TX` 块；空串不写）。
    pub name: String,
    /// 事件注释（写入注释 `##TX` 块；空串不写）。
    pub comment: String,
}

impl Event {
    /// 建一条标准时间标记（`event_type = 6`、原因默认为工具）。
    pub fn marker(timestamp_us: u64, name: impl Into<String>) -> Self {
        Self {
            timestamp_us,
            event_type: EVENT_TYPE_MARKER,
            cause: EVENT_CAUSE_TOOL,
            name: name.into(),
            comment: String::new(),
        }
    }

    /// 设置事件注释。
    pub fn with_comment(mut self, comment: impl Into<String>) -> Self {
        self.comment = comment.into();
        self
    }

    /// 设置事件原因（[`EVENT_CAUSE_USER`]、[`EVENT_CAUSE_SCRIPT`] 等）。
    pub fn with_cause(mut self, cause: u8) -> Self {
        self.cause = cause;
        self
    }

    /// 设置标准事件类型。
    pub fn with_event_type(mut self, event_type: u8) -> Self {
        self.event_type = event_type;
        self
    }
}

/// 校验一条事件能否按本模块的秒同步编码落盘。
pub(crate) fn validate(event: &Event) -> Result<(), Error> {
    if event.name.contains('\0') {
        return Err(MdfError::InvalidArgument("事件名不能包含 NUL".into()).into());
    }
    if event.comment.contains('\0') {
        return Err(MdfError::InvalidArgument("事件注释不能包含 NUL".into()).into());
    }
    if i64::try_from(event.timestamp_us).is_err() {
        return Err(MdfError::InvalidArgument(format!(
            "事件时间 {} us 超出 MDF4 时间基范围",
            event.timestamp_us
        ))
        .into());
    }
    Ok(())
}

/// 把事件链写到文件末尾，并链接到 `##HD` 的首事件链接。
pub(crate) fn write_all(inner: &mut MdfWriter, events: &[Event]) -> Result<(), Error> {
    if events.is_empty() {
        return Ok(());
    }
    let hd_pos = inner
        .get_block_position("hd_block")
        .ok_or_else(|| MdfError::BlockLinkError("##HD 块不存在，无法链接事件链".into()))?;
    let mut positions = Vec::with_capacity(events.len());
    for event in events {
        validate(event)?;
        let name_addr = write_text(inner, &event.name)?;
        let comment_addr = write_text(inner, &event.comment)?;
        let sync_base = i64::try_from(event.timestamp_us).map_err(|_| {
            MdfError::InvalidArgument(format!(
                "事件时间 {} us 超出 MDF4 时间基范围",
                event.timestamp_us
            ))
        })?;
        let block = encode_event_block(event, sync_base, name_addr, comment_addr)?;
        positions.push(inner.write_block(&block)?);
    }
    for pair in positions.windows(2) {
        inner.update_link(pair[0] + 24, pair[1])?;
    }
    inner.update_link(hd_pos + HD_FIRST_EVENT_LINK, positions[0])?;
    Ok(())
}

fn write_text(inner: &mut MdfWriter, text: &str) -> Result<u64, Error> {
    if text.is_empty() {
        return Ok(0);
    }
    let block = TextBlock::new(text);
    Ok(inner.write_block(&block.to_bytes()?)?)
}

fn encode_event_block(
    event: &Event,
    sync_base: i64,
    name_addr: u64,
    comment_addr: u64,
) -> Result<Vec<u8>, Error> {
    let links_nr = EVENT_FIXED_LINKS as u64;
    let block_len = 24 + links_nr * 8 + EVENT_PARAMS_LEN as u64;
    let header = BlockHeader {
        id: "##EV".to_owned(),
        reserved0: 0,
        block_len,
        links_nr,
    };
    let mut bytes = header.to_bytes()?;
    for link in [0u64, 0, 0, name_addr, comment_addr] {
        bytes.extend_from_slice(&link.to_le_bytes());
    }
    bytes.push(event.event_type);
    bytes.push(SYNC_TYPE_SECONDS);
    bytes.push(RANGE_TYPE_POINT);
    bytes.push(event.cause);
    bytes.push(0);
    bytes.extend_from_slice(&[0u8; 3]);
    let scope_count = 0u32;
    let attachment_count = 0u16;
    let creator_index = 0u16;
    bytes.extend_from_slice(&scope_count.to_le_bytes());
    bytes.extend_from_slice(&attachment_count.to_le_bytes());
    bytes.extend_from_slice(&creator_index.to_le_bytes());
    bytes.extend_from_slice(&sync_base.to_le_bytes());
    bytes.extend_from_slice(&MICROSECOND_FACTOR_S.to_le_bytes());
    debug_assert_eq!(bytes.len(), 96);
    Ok(bytes)
}

/// 从文件读取标准时间事件链，按链顺序返回。
pub(crate) fn read_events(path: &Path) -> Result<Vec<Event>, Error> {
    let mut file = File::open(path).map_err(io)?;
    let file_len = file.metadata().map_err(io)?.len();
    if file_len < HD_START + HD_BLOCK_LEN as u64 {
        return Err(invalid(0, "文件短于 MDF4 标识与头块"));
    }
    let header = read_exact_at(&mut file, file_len, 0, HD_START as usize + HD_BLOCK_LEN)?;
    if &header[HD_START as usize..HD_START as usize + 4] != b"##HD" {
        return Err(invalid(HD_START, "文件头缺少 ##HD 块"));
    }
    let mut address = read_u64(
        &header,
        HD_START as usize + HD_FIRST_EVENT_LINK as usize,
        HD_START,
    )?;
    if address == 0 {
        return Ok(Vec::new());
    }

    let mut events = Vec::new();
    let mut visited = HashSet::new();
    let mut text_bytes = 0usize;
    while address != 0 {
        if visited.len() >= 1_000_000 {
            return Err(invalid(address, "单文件事件数量超过安全上限"));
        }
        if !visited.insert(address) {
            return Err(invalid(address, "事件链出现循环"));
        }
        let (event, next) = read_event_block(&mut file, file_len, address)?;
        text_bytes = text_bytes
            .saturating_add(event.name.len())
            .saturating_add(event.comment.len());
        if text_bytes > 64 * 1024 * 1024 {
            return Err(invalid(address, "事件文本总量超过 64 MiB"));
        }
        events.push(event);
        address = next;
    }
    Ok(events)
}

fn read_event_block(file: &mut File, file_len: u64, address: u64) -> Result<(Event, u64), Error> {
    let header = read_exact_at(file, file_len, address, 24)?;
    if &header[0..4] != b"##EV" {
        let found = String::from_utf8_lossy(&header[0..4]);
        return Err(invalid(address, format!("期望 ##EV，实际 {found}")));
    }
    let block_len = read_u64(&header, 8, address)?;
    let links_nr = read_u64(&header, 16, address)?;
    if links_nr < EVENT_FIXED_LINKS as u64 {
        return Err(invalid(
            address,
            format!("links_nr={links_nr} 少于固定 {EVENT_FIXED_LINKS} 个链接"),
        ));
    }
    let links_bytes = links_nr
        .checked_mul(8)
        .ok_or_else(|| invalid(address, "links_nr 乘法溢出"))?;
    let expected_len = 24u64
        .checked_add(links_bytes)
        .and_then(|value| value.checked_add(EVENT_PARAMS_LEN as u64))
        .ok_or_else(|| invalid(address, "事件块长度溢出"))?;
    if block_len < expected_len {
        return Err(invalid(
            address,
            format!("block_len={block_len} 小于所需 {expected_len}"),
        ));
    }
    let block_len_usize =
        usize::try_from(block_len).map_err(|_| invalid(address, "block_len 无法转换"))?;
    let block = read_exact_at(file, file_len, address, block_len_usize)?;
    let links_nr_usize =
        usize::try_from(links_nr).map_err(|_| invalid(address, "links_nr 无法转换"))?;
    let params_offset = 24usize
        .checked_add(
            links_nr_usize
                .checked_mul(8)
                .ok_or_else(|| invalid(address, "links_nr 偏移溢出"))?,
        )
        .ok_or_else(|| invalid(address, "参数偏移溢出"))?;
    let params = block
        .get(params_offset..params_offset + EVENT_PARAMS_LEN)
        .ok_or_else(|| invalid(address, "事件参数区被截断"))?;

    let event_type = params[0];
    let sync_type = params[1];
    if sync_type != SYNC_TYPE_SECONDS {
        return Err(invalid(
            address,
            format!("同步类型 {sync_type} 不是秒，无法还原为微秒时间"),
        ));
    }
    let cause = params[3];
    let flags = params[4];
    let scope_count = usize::try_from(u32::from_le_bytes([
        params[8], params[9], params[10], params[11],
    ]))
    .map_err(|_| invalid(address, "事件作用域计数无法转换"))?;
    let attachment_count = usize::from(u16::from_le_bytes([params[12], params[13]]));
    let sync_base = i64::from_le_bytes(
        params[16..24]
            .try_into()
            .map_err(|_| invalid(address, "事件时间基字段不完整"))?,
    );
    let sync_factor = f64::from_le_bytes(
        params[24..32]
            .try_into()
            .map_err(|_| invalid(address, "事件时间因子字段不完整"))?,
    );

    let mut required_links = EVENT_FIXED_LINKS
        .checked_add(scope_count)
        .and_then(|value| value.checked_add(attachment_count))
        .ok_or_else(|| invalid(address, "作用域/附件链接数溢出"))?;
    if flags & FLAG_EVENT_GROUP_NAME != 0 {
        required_links = required_links
            .checked_add(1)
            .ok_or_else(|| invalid(address, "组名链接数溢出"))?;
    }
    if links_nr_usize < required_links {
        return Err(invalid(
            address,
            format!("links_nr={links_nr_usize} 不足，字段要求至少 {required_links}"),
        ));
    }

    let next = read_u64(&block, 24, address)?;
    let name_addr = read_u64(&block, 24 + 3 * 8, address)?;
    let comment_addr = read_u64(&block, 24 + 4 * 8, address)?;
    let timestamp_us = decode_timestamp(address, sync_base, sync_factor)?;
    let name = read_text(file, file_len, name_addr, address)?;
    let comment = read_text(file, file_len, comment_addr, address)?;

    Ok((
        Event {
            timestamp_us,
            event_type,
            cause,
            name,
            comment,
        },
        next,
    ))
}

fn decode_timestamp(address: u64, sync_base: i64, sync_factor: f64) -> Result<u64, Error> {
    if sync_base < 0 {
        return Err(invalid(address, format!("时间基为负：{sync_base}")));
    }
    if !sync_factor.is_finite() || sync_factor <= 0.0 {
        return Err(invalid(address, format!("时间因子无效：{sync_factor}")));
    }
    let seconds = sync_base as f64 * sync_factor;
    if !seconds.is_finite() {
        return Err(invalid(
            address,
            format!("时间无效：base={sync_base}，factor={sync_factor}"),
        ));
    }
    let micros = (seconds * 1_000_000.0).round();
    if !micros.is_finite() || micros >= u64::MAX as f64 {
        return Err(invalid(address, "时间超出 u64 微秒范围"));
    }
    Ok(micros as u64)
}

fn read_text(
    file: &mut File,
    file_len: u64,
    address: u64,
    event_addr: u64,
) -> Result<String, Error> {
    if address == 0 {
        return Ok(String::new());
    }
    let header = read_exact_at(file, file_len, address, 24)?;
    let id = &header[0..4];
    if id != b"##TX" && id != b"##MD" {
        return Err(invalid(
            address,
            format!(
                "事件 {event_addr:#x} 的文本链接指向未知块 {}",
                String::from_utf8_lossy(id)
            ),
        ));
    }
    let block_len = read_u64(&header, 8, address)?;
    if block_len < 24 {
        return Err(invalid(address, format!("文本块长度 {block_len} 小于 24")));
    }
    let block_len_usize =
        usize::try_from(block_len).map_err(|_| invalid(address, "文本块长度无法转换"))?;
    let block = read_exact_at(file, file_len, address, block_len_usize)?;
    let data = &block[24..];
    let end = data
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(data.len());
    Ok(String::from_utf8_lossy(&data[..end]).into_owned())
}

fn read_exact_at(
    file: &mut File,
    file_len: u64,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>, Error> {
    let len_u64 = u64::try_from(len).map_err(|_| invalid(offset, "读取长度无法转换"))?;
    let end = offset
        .checked_add(len_u64)
        .ok_or_else(|| invalid(offset, "块地址加法溢出"))?;
    if end > file_len {
        return Err(invalid(
            offset,
            format!("块越过文件末尾：{end:#x} > {file_len:#x}"),
        ));
    }
    if len > 8 * 1024 * 1024 {
        return Err(invalid(offset, "单个事件或文本块超过 8 MiB"));
    }
    file.seek(SeekFrom::Start(offset)).map_err(io)?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf).map_err(io)?;
    Ok(buf)
}

fn read_u64(bytes: &[u8], offset: usize, block: u64) -> Result<u64, Error> {
    let raw = bytes
        .get(offset..offset + 8)
        .ok_or_else(|| invalid(block, "读取 u64 字段时数据不足"))?;
    Ok(u64::from_le_bytes(
        raw.try_into()
            .map_err(|_| invalid(block, "u64 字段长度不匹配"))?,
    ))
}

fn invalid(offset: u64, reason: impl Into<String>) -> Error {
    Error::Mdf(MdfError::BlockSerializationError(format!(
        "事件块 {offset:#x} 无效：{}",
        reason.into()
    )))
}

fn io(source: std::io::Error) -> Error {
    Error::Mdf(MdfError::IOError(source))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_exact_at_accepts_exactly_the_block_limit() {
        const LIMIT: usize = 8 * 1024 * 1024;
        let path = std::env::temp_dir().join(format!(
            "openape-mf4-read-limit-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("独立事件块夹具");
        file.set_len(LIMIT as u64 + 1).expect("独立事件块夹具");
        let data = read_exact_at(&mut file, LIMIT as u64 + 1, 0, LIMIT).expect("独立事件块夹具");
        assert_eq!(data.len(), LIMIT);
        assert!(data.iter().all(|byte| *byte == 0));
        assert!(read_exact_at(&mut file, LIMIT as u64 + 1, 0, LIMIT + 1).is_err());
        drop(file);
        std::fs::remove_file(path).expect("独立事件块夹具");
    }
}
