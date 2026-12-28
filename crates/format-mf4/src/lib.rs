//! MF4 写出端（M5-02）：把采集样本流落盘成 ASAM MDF 4.1，供离线重开读回。
//!
//! 分工与取舍：
//!
//! - **只写不读**。解析不在本 crate 的职责里——读回交给 `mf4-rs` 的解析器
//!   （验收工具）与 M5-05 的离线重开。写出端自己再实现一份解析器，两份代码
//!   共享的只有格式定义，互测不出对方的错。
//! - **块布局不手写**。MDF4 的块链接、对齐、补零交给 `mf4-rs` 的 writer；
//!   本 crate 管语义层：时间主通道、通道顺序、行边界校验、收尾落盘。
//!   "自己写自己读"不构成互证，第三方互测由 `script/verify-mf4.py` 用
//!   asammdf 读同一批文件承担。
//! - **物理值直存**。样本按 f64 落盘，不做换算与量程裁剪——换算是
//!   [`openape-cal-core`] 的职责，录制端改写数值就是把两处换算链埋进格式层。
//!
//! 时间主通道的物理单位按 MDF 约定是秒（`sync_type = 1`）；调用方把
//! 微秒时间戳除以 1e6 再进来。非空单位用 `##TX` 块挂到各自的通道。

mod encode;
mod event;

use std::path::{Path, PathBuf};

use mf4_rs::Mdf;
use mf4_rs::blocks::common::DataType;
use mf4_rs::error::MdfError;
use mf4_rs::writer::mdf_writer::MdfWriter;
use thiserror::Error;

pub use event::{
    EVENT_CAUSE_ERROR, EVENT_CAUSE_OTHER, EVENT_CAUSE_SCRIPT, EVENT_CAUSE_TOOL, EVENT_CAUSE_USER,
    EVENT_TYPE_ACQUISITION_INTERRUPT, EVENT_TYPE_MARKER, EVENT_TYPE_RECORDING,
    EVENT_TYPE_RECORDING_INTERRUPT, EVENT_TYPE_START_RECORDING_TRIGGER,
    EVENT_TYPE_STOP_RECORDING_TRIGGER, EVENT_TYPE_TRIGGER, Event,
};

/// 一条待录通道：只带名字，值在行里按同一顺序给。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelSpec {
    /// 通道名。读回方按这个名字取列（`mf4-rs`、asammdf 皆然）。
    pub name: String,
}

impl ChannelSpec {
    /// 一条通道。
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
        }
    }
}

/// 写出错误。
#[derive(Debug, Error)]
pub enum Error {
    /// 路径不是合法 UTF-8（`mf4-rs` 的 writer 按 `&str` 开文件）。
    #[error("路径不是合法 UTF-8：{0:?}")]
    BadPath(std::path::PathBuf),

    /// 底层 MDF 读写失败（解析、写块、收尾、事件块结构损坏）。
    #[error(transparent)]
    Mdf(#[from] MdfError),

    /// 行写进了已收尾的数据块。类型系统把 `finish` 后再用挡死（消费
    /// self），这条只给显式收尾前后的异常路径留闸。
    #[error("数据块已收尾，不能再写行")]
    AlreadyFinished,

    /// 一行的值数与建文件时的通道数不符。
    #[error("行值数与通道数不符：要 {expected} 个，来 {actual} 个")]
    ColumnMismatch {
        /// 建文件时的通道数。
        expected: usize,
        /// 本行实到的值数。
        actual: usize,
    },

    /// 文件打不开（不存在、不是 MDF、结构损坏）。
    #[error("打不开 {path}：{source}")]
    Open {
        /// 想打开的路径。
        path: std::path::PathBuf,
        /// 底层解析错误。
        #[source]
        source: MdfError,
    },

    /// 按名取列时通道不存在；错误信息点名可用通道。
    #[error("通道 {requested} 不存在；可用：{}", available.join("、"))]
    MissingChannel {
        /// 想取的通道名。
        requested: String,
        /// 文件里实际有的通道名（含时间主通道）。
        available: Vec<String>,
    },

    /// 列长不一致（第三方文件）：以时间列为准，别的列对不齐就报。
    #[error("列长不一致：时间列 {expected} 行，通道 {channel} 有 {actual} 行")]
    RaggedColumns {
        /// 时间列行数。
        expected: usize,
        /// 对不齐的通道。
        channel: String,
        /// 该通道实有行数。
        actual: usize,
    },
}

/// 一份在写的 MF4 文件。
///
/// 用法：[`Writer::create`] 给通道名 → 逐行 [`Writer::write_row`]（时间在
/// 前、值按通道顺序在后）→ [`Writer::finish`] 消费收尾。收尾之后本类型
/// 就没了，写过的句柄不可能再被用。
pub struct Writer {
    inner: MdfWriter,
    cg_id: String,
    channels: usize,
    open: bool,
    events: Vec<Event>,
}

impl Writer {
    /// 建一份新文件，时间主通道 + 每通道一条 `f64` 列。
    ///
    /// 起始时间记 0（纳秒）：录制端没有墙钟锚点语义，离线重开关心的是
    /// 相对时间轴；带真实墙钟会让 golden 比对无谓地抖动。
    pub fn create(path: &Path, channels: &[ChannelSpec]) -> Result<Self, Error> {
        Self::create_inner(path, channels, None)
    }

    /// 按通道顺序写入物理单位，空字符串表示未知。单位列表不包括时间列。
    pub fn create_with_units(
        path: &Path,
        channels: &[ChannelSpec],
        units: &[&str],
    ) -> Result<Self, Error> {
        if units.len() != channels.len() {
            return Err(Error::ColumnMismatch {
                expected: channels.len(),
                actual: units.len(),
            });
        }
        if units.iter().any(|unit| unit.contains('\0')) {
            return Err(MdfError::InvalidArgument("单位不能包含 NUL".into()).into());
        }
        Self::create_inner(path, channels, Some(units))
    }

    fn create_inner(
        path: &Path,
        channels: &[ChannelSpec],
        units: Option<&[&str]>,
    ) -> Result<Self, Error> {
        let as_str = path
            .to_str()
            .ok_or_else(|| Error::BadPath(path.to_path_buf()))?;
        let mut inner = MdfWriter::new(as_str)?;
        inner.init_mdf_file()?;
        inner.set_start_time_with(0, 0, 0, 0, 0)?;
        let cg_id = inner.add_channel_group_with(None, |_| {})?;

        // 通道顺序即记录布局顺序：时间主通道占第一个槽，随后各通道按
        // 传入顺序落列，读回按 `byte_offset` 切，与行内值的顺序一致。
        let time_spec = ChannelSpec::new("time");
        let mut last_cn: Option<String> = None;
        for (index, channel) in std::iter::once(&time_spec)
            .chain(channels.iter())
            .enumerate()
        {
            let unit_addr = match units.and_then(|u| index.checked_sub(1).and_then(|i| u.get(i))) {
                Some(unit) if !unit.is_empty() => {
                    let tx = mf4_rs::blocks::text_block::TextBlock::new(unit);
                    inner.write_block(&tx.to_bytes()?)?
                }
                _ => 0,
            };
            let cn_id = inner.add_channel_with(&cg_id, last_cn.as_deref(), |cn| {
                cn.unit_addr = unit_addr;
                cn.name = Some(channel.name.clone());
                cn.data_type = DataType::FloatLE;
                cn.bit_count = 64;
                if index == 0 {
                    // 主通道的位型由 set_time_channel 落定，这里只声明
                    // 同步语义：物理单位是秒。
                    cn.sync_type = 1;
                }
            })?;
            if index == 0 {
                inner.set_time_channel(&cn_id)?;
            }
            last_cn = Some(cn_id);
        }
        // 记录布局到此落定，随即开数据块：后续 write_row 全部进这一个
        // DT 块，finish_data_block 收口并补长度。sorted 记录，无 record id。
        inner.start_data_block_for_cg(&cg_id, 0)?;

        Ok(Self {
            inner,
            cg_id,
            channels: channels.len(),
            open: true,
            events: Vec::new(),
        })
    }

    /// 写一行样本：相对时间（秒）+ 各通道物理值，顺序同 [`Writer::create`]。
    pub fn write_row(&mut self, time_s: f64, values: &[f64]) -> Result<(), Error> {
        if values.len() != self.channels {
            return Err(Error::ColumnMismatch {
                expected: self.channels,
                actual: values.len(),
            });
        }
        if !self.open {
            // 类型系统已把"finish 后再写"挡住（finish 消费 self），这里
            // 只是给同一次借用里的显式收尾路径留个闸。正常流程到不了。
            return Err(Error::AlreadyFinished);
        }
        let record = encode::encode_row(time_s, values);
        self.inner.write_record(&self.cg_id, &record)?;
        Ok(())
    }

    /// 记录一条时间事件，收尾时按调用顺序写成标准 `##EV` 链。
    ///
    /// 事件名为空或注释为空时省略对应 `##TX` 块；时间不能超过 `i64::MAX`
    /// 微秒，名称和注释不能包含 NUL。事件链只在 [`Self::finish`] 落盘，
    /// 中途失败留下的半成品与现有收尾失败口径一致。
    pub fn write_event(&mut self, event: Event) -> Result<(), Error> {
        if !self.open {
            return Err(Error::AlreadyFinished);
        }
        event::validate(&event)?;
        self.events.push(event);
        Ok(())
    }

    /// 收尾落盘：关数据块、补块大小与链接、刷缓冲。消费本类型。
    ///
    /// 不走 `finish` 直接丢弃（错误路径半途而废）会留下没有补全链接的
    /// 残件：`mf4-rs` 的 ID 块缺省就是"已收尾"标志，读方不会被明确拒绝，
    /// 只是读到坏数据。所以丢弃残件是调用方的责任——M5-03 的录制器在
    /// 写失败时删掉半成品重开，不在残件上续写。
    pub fn finish(mut self) -> Result<(), Error> {
        if self.open {
            self.inner.finish_data_block(&self.cg_id)?;
            self.open = false;
        }
        event::write_all(&mut self.inner, &self.events)?;
        self.inner.finalize()?;
        Ok(())
    }
}

/// 一行读回的样本：微秒时间戳 + 各通道物理值（顺序同 [`Writer::create`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// 相对采集起点的微秒时间戳（时间列乘 1e6 取整，写出端除法的无损逆）。
    pub timestamp_us: u64,
    /// 各通道物理值。
    pub values: Vec<f64>,
}

/// 读端（M5-05）：离线重开的语义层。
///
/// 解析不自己写——走 `mf4-rs` 的读端，本类型只立约定：时间主通道名为
/// `time`、数据列为 f64、按写序还原行。第三方工具写的文件只要守同一
/// 约定就能读；不守的（时间通道另有其名、列长不齐）在取用时明确报错，
/// 不猜。
pub struct Reader {
    mdf: Mdf,
    names: Vec<String>,
    path: PathBuf,
}

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reader")
            .field("channels", &self.names)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Reader {
    /// 打开一份 MF4 并列举数据通道名（时间主通道不计入）。
    pub fn open(path: &Path) -> Result<Self, Error> {
        let as_str = path
            .to_str()
            .ok_or_else(|| Error::BadPath(path.to_path_buf()))?;
        let mdf = Mdf::from_file(as_str).map_err(|source| Error::Open {
            path: path.to_path_buf(),
            source,
        })?;
        let mut names = Vec::new();
        for group in mdf.channel_groups() {
            for channel in group.channels() {
                if let Some(name) = channel.name()?
                    && name != TIME_CHANNEL
                {
                    names.push(name);
                }
            }
        }
        Ok(Self {
            mdf,
            names,
            path: path.to_path_buf(),
        })
    }

    /// 数据通道名，按文件里的写序。
    pub fn channel_names(&self) -> &[String] {
        &self.names
    }

    /// 按名取一列物理值。通道不存在时报错并点名可用通道。
    pub fn column(&self, name: &str) -> Result<Vec<f64>, Error> {
        let channel = self
            .mdf
            .find_channel(name, None)?
            .ok_or_else(|| Error::MissingChannel {
                requested: name.to_owned(),
                available: self.all_channel_names(),
            })?;
        Ok(channel.values()?)
    }

    /// 按名取通道的物理单位。文件未声明单位时返回空字符串；通道不存在时报错。
    pub fn unit(&self, name: &str) -> Result<String, Error> {
        let channel = self
            .mdf
            .find_channel(name, None)?
            .ok_or_else(|| Error::MissingChannel {
                requested: name.to_owned(),
                available: self.all_channel_names(),
            })?;
        Ok(channel.unit()?.unwrap_or_default())
    }

    /// 按文件链顺序读回标准 MDF4 时间事件（`##EV`）。
    ///
    /// 只支持秒同步（`ev_sync_type = 1`）的事件；非秒同步、损坏链接、
    /// 循环链、越界文本块或无效时间基/因子返回 [`Error::Mdf`]，错误信息
    /// 带出问题的事件块偏移与原因。没有事件的文件返回空列表。
    pub fn events(&self) -> Result<Vec<Event>, Error> {
        event::read_events(&self.path)
    }

    /// 整份文件的行：时间列还原成微秒，各列按 [`Self::channel_names`]
    /// 顺序排齐。列长不齐（第三方文件）以时间列为准明确报错。
    pub fn rows(&self) -> Result<Vec<Row>, Error> {
        let time = self.column(TIME_CHANNEL)?;
        let columns = self
            .names
            .iter()
            .map(|name| Ok((name, self.column(name)?)))
            .collect::<Result<Vec<(&String, Vec<f64>)>, Error>>()?;
        let mut rows = Vec::with_capacity(time.len());
        for (index, seconds) in time.iter().enumerate() {
            let mut values = Vec::with_capacity(columns.len());
            for (name, column) in &columns {
                let Some(value) = column.get(index) else {
                    return Err(Error::RaggedColumns {
                        expected: time.len(),
                        channel: (*name).clone(),
                        actual: column.len(),
                    });
                };
                values.push(*value);
            }
            rows.push(Row {
                timestamp_us: (seconds * 1e6).round().max(0.0) as u64,
                values,
            });
        }
        Ok(rows)
    }

    /// 全部有名通道（含时间主通道），给报错点名用。
    fn all_channel_names(&self) -> Vec<String> {
        let mut names = vec![TIME_CHANNEL.to_owned()];
        names.extend(self.names.iter().cloned());
        names
    }
}

/// 时间主通道的固定名。写出端 [`Writer::create`] 落这个名字，读端按它取
/// 时间列；第三方文件不守这个约定时，`rows` 报错并点名可用通道。
const TIME_CHANNEL: &str = "time";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_unit_reads_channel_metadata_and_rejects_missing_channel()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir =
            std::env::temp_dir().join(format!("openape-format-mf4-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("units.mf4");
        let channels = [
            ChannelSpec::new("speed"),
            ChannelSpec::new("temp"),
            ChannelSpec::new("raw"),
        ];
        let mut writer = Writer::create_with_units(&path, &channels, &["rpm", "°C", ""])?;
        writer.write_row(0.25, &[1500.0, 23.5, 7.0])?;
        writer.finish()?;

        let reader = Reader::open(&path)?;
        assert_eq!(reader.unit("speed")?, "rpm");
        assert_eq!(reader.unit("temp")?, "°C");
        assert_eq!(reader.unit("raw")?, "");
        assert_eq!(reader.unit(TIME_CHANNEL)?, "");
        assert!(matches!(
            reader.unit("missing"),
            Err(Error::MissingChannel { .. })
        ));

        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
