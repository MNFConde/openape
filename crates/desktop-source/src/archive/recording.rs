//! 发布与重开共用的 MF4 摘要计算和差异诊断。
use super::{ArchiveKind, BoxResult, RecordingSummary};
use openape_format_mf4::Reader;
use std::path::Path;

pub(super) fn summarize_mf4(
    path: &Path,
    logical_path: &str,
    kind: ArchiveKind,
) -> BoxResult<RecordingSummary> {
    let reader =
        Reader::open(path).map_err(|error| format!("无法重开 MF4 {}：{error}", path.display()))?;
    let mut channels = Vec::new();
    let mut units = Vec::new();
    for name in reader.channel_names() {
        channels.push(name.clone());
        let unit = reader
            .unit(name)
            .map_err(|error| format!("读取 MF4 通道单位失败 {}：{error}", path.display()))?;
        units.push(unit);
    }
    let rows = reader
        .rows()
        .map_err(|error| format!("读取 MF4 数据失败 {}：{error}", path.display()))?;
    if rows
        .windows(2)
        .any(|pair| pair[1].timestamp_us < pair[0].timestamp_us)
    {
        return Err(format!("MF4 时间倒退：{}", path.display()));
    }
    if rows.iter().any(|row| {
        row.values.iter().any(|value| {
            // 只有离线报告按缺测统计 NaN。完整试验必须仍可逐点复现。
            value.is_infinite() || (value.is_nan() && kind != ArchiveKind::ReplayReport)
        })
    }) {
        return Err(format!("MF4 含非有限值：{}", path.display()));
    }
    Ok(RecordingSummary {
        path: logical_path.to_owned(),
        channels,
        units,
        rows: rows.len() as u64,
        first_time_us: rows.first().map(|row| row.timestamp_us),
        last_time_us: rows.last().map(|row| row.timestamp_us),
    })
}

pub(super) fn recording_mismatch(expected: &RecordingSummary, actual: &RecordingSummary) -> String {
    if expected.rows != actual.rows {
        return format!(
            "MF4 重开结果与清单不符：行数清单 {}，实测 {}",
            expected.rows, actual.rows
        );
    }
    if expected.channels != actual.channels {
        return format!(
            "MF4 重开结果与清单不符：通道清单 {:?}，实测 {:?}",
            expected.channels, actual.channels
        );
    }
    if expected.units != actual.units {
        return format!(
            "MF4 重开结果与清单不符：单位清单 {:?}，实测 {:?}",
            expected.units, actual.units
        );
    }
    if expected.first_time_us != actual.first_time_us
        || expected.last_time_us != actual.last_time_us
    {
        return format!(
            "MF4 重开结果与清单不符：时间范围清单 {:?}..{:?}，实测 {:?}..{:?}",
            expected.first_time_us,
            expected.last_time_us,
            actual.first_time_us,
            actual.last_time_us
        );
    }
    "MF4 重开结果与清单不符".into()
}
