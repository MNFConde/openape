//! 压测用的真实 MF4 流式录制夹具：逐行写盘，重开核对全部行与值。
//!
//! 不在内存里保留样本历史：每行 700 个值，长时录制若留全量历史会随行数
//! 无界增长。这里只记行数、时间列摘要与逐通道值摘要，收尾后重开文件逐列
//! 复核。

#![allow(clippy::expect_used)]

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::path::{Path, PathBuf};

use openape_format_mf4::{ChannelSpec, Reader, Writer};

/// 每行通道数。
pub const CHANNELS: usize = 700;

const TIME_CHANNEL: &str = "time";

fn channel_name(index: usize) -> String {
    format!("sig_{index:03}")
}

/// 一份在写的 MF4 流式录制。
///
/// 用法：[`Recording::new`] → 逐行 [`Recording::push`] → [`Recording::finish`]。
/// `finish` 消费句柄，收尾后重开文件核对行数与全部值。
pub struct Recording {
    path: PathBuf,
    writer: Writer,
    rows: u64,
    time_digest: DefaultHasher,
    value_digests: Vec<DefaultHasher>,
}

impl Recording {
    /// 在 `path` 建一份 700 通道的 MF4 录制。
    pub fn new(path: &Path) -> Self {
        let specs: Vec<ChannelSpec> = (0..CHANNELS)
            .map(|index| ChannelSpec::new(&channel_name(index)))
            .collect();
        let writer =
            Writer::create(path, &specs).unwrap_or_else(|err| panic!("创建 MF4 失败：{err}"));
        Self {
            path: path.to_path_buf(),
            writer,
            rows: 0,
            time_digest: DefaultHasher::new(),
            value_digests: (0..CHANNELS).map(|_| DefaultHasher::new()).collect(),
        }
    }

    /// 追加一行：时间戳为微秒，`values` 必须正好 700 个。
    pub fn push(&mut self, time_us: u64, values: &[f64]) {
        assert_eq!(
            values.len(),
            CHANNELS,
            "每行必须正好 {CHANNELS} 个值，实到 {}",
            values.len()
        );
        let seconds = time_us as f64 / 1_000_000.0;
        self.writer
            .write_row(seconds, values)
            .expect("写入 MF4 行失败");
        self.rows += 1;
        self.time_digest.write_u64(seconds.to_bits());
        for (digest, value) in self.value_digests.iter_mut().zip(values) {
            digest.write_u64(value.to_bits());
        }
    }

    /// 收尾落盘并重开文件，核对计数与全部通道值。
    pub fn finish(self) {
        self.seal()();
    }
    pub fn seal(self) -> impl FnOnce() + Send + 'static {
        let Self {
            path,
            writer,
            rows,
            time_digest,
            value_digests,
        } = self;
        writer.finish().expect("MF4 收尾失败");
        let expected_time = time_digest.finish();
        let expected_values: Vec<u64> = value_digests
            .into_iter()
            .map(|digest| digest.finish())
            .collect();

        move || {
            let reader = Reader::open(&path)
                .unwrap_or_else(|err| panic!("重开 {} 失败：{err}", path.display()));
            let names: Vec<String> = (0..CHANNELS).map(channel_name).collect();
            assert_eq!(
                reader.channel_names(),
                names.as_slice(),
                "重开后通道布局不符"
            );

            let time_column = reader.column(TIME_CHANNEL).expect("重开时间列失败");
            assert_eq!(
                time_column.len() as u64,
                rows,
                "重开后时间列行数不符：期望 {rows}，实到 {}",
                time_column.len()
            );
            let mut actual_time = DefaultHasher::new();
            for seconds in &time_column {
                actual_time.write_u64(seconds.to_bits());
            }
            assert_eq!(
                actual_time.finish(),
                expected_time,
                "重开后时间列取值不符，共 {rows} 行"
            );

            for (index, (name, expected)) in names.iter().zip(expected_values).enumerate() {
                let column = reader
                    .column(name)
                    .unwrap_or_else(|err| panic!("重开通道 {name} 失败：{err}"));
                assert_eq!(
                    column.len() as u64,
                    rows,
                    "通道 {name} 行数不符：期望 {rows}，实到 {}",
                    column.len()
                );
                let mut actual = DefaultHasher::new();
                for value in &column {
                    actual.write_u64(value.to_bits());
                }
                assert_eq!(
                    actual.finish(),
                    expected,
                    "通道 {name}（第 {index} 列）取值不符，共 {rows} 行"
                );
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn probe() -> PathBuf {
        std::env::temp_dir().join(format!(
            "openape-record-{}-{}.mf4",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("时钟")
                .as_nanos()
        ))
    }

    #[test]
    fn streams_700_channel_rows_and_verifies_after_reopen() {
        let path = probe();
        let mut recording = Recording::new(&path);
        for row in 0..3u64 {
            let values: Vec<f64> = (0..CHANNELS)
                .map(|index| index as f64 * 0.25 + row as f64)
                .collect();
            recording.push(row * 1_000_000, &values);
        }
        recording.finish();

        let reader = Reader::open(&path).expect("重开 MF4");
        assert_eq!(reader.channel_names().len(), CHANNELS);
        let rows = reader.rows().expect("读回全部行");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].timestamp_us, 2_000_000);
        assert_eq!(rows[2].values[CHANNELS - 1], 176.75);

        let _ = std::fs::remove_file(&path);
    }
}
