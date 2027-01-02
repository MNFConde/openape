//! 内联 dataset 到原始字节批写的人工核对预检。
//!
//! 本模块只校验并转换调用方提供的两份内联 dataset，不访问文件、设备或网络。
//! 真实写权、基线重读与 RPC 由桌面协作入口负责。

use openape_proto as p;
use std::collections::HashMap;

const MAX_RAW_BYTES: usize = 32;

const ERR_CORRESPONDENCE: &str = "MCP_ARGUMENT: 前后 dataset 须按唯一符号和地址一一对应";
const ERR_ADDRESS: &str = "MCP_ARGUMENT: 对应标定项的地址不一致";
const ERR_MALFORMED: &str = "MCP_ARGUMENT: 内联 dataset 的符号、地址或原始字节无效";
const ERR_LENGTH: &str = "MCP_ARGUMENT: 对应标定项的前后字节长度必须相同";
const ERR_UNCHANGED: &str = "MCP_ARGUMENT: 原始字节批写不得包含未变化项";
const ERR_OVERLAP: &str = "MCP_ARGUMENT: 原始字节批写地址范围不得重叠";
const ERR_OVERFLOW: &str = "MCP_ARGUMENT: 原始字节批写地址范围超出 32 位地址空间";

struct ValidatedBatch {
    mode: p::CalibrationDatasetMode,
    changes: Vec<ValidatedChange>,
}

struct ValidatedChange {
    symbol: String,
    address: u32,
    before: Vec<u8>,
    after: Vec<u8>,
}

/// 校验前后 dataset 并生成待执行的原始字节批写请求。
///
/// 两份 dataset 必须模式一致、按符号和地址一一对应，每项字节长度为 1～32
/// 且前后相同；任一项不变、地址范围重叠或越过 32 位地址空间都会被拒绝。
pub fn prepare(
    expected: &p::CalibrationDatasetInput,
    target: &p::CalibrationDatasetInput,
) -> Result<p::BatchWriteRequest, String> {
    let validated = validate(expected, target)?;
    let mut writes = Vec::with_capacity(validated.changes.len());
    for change in validated.changes {
        let len = u32::try_from(change.after.len()).map_err(|_| ERR_OVERFLOW.to_owned())?;
        writes.push(p::WriteRequest {
            address: format!("0x{:08x}", change.address),
            len,
            data_hex: openape_cal_core::hex::encode(&change.after),
            symbol: change.symbol,
            actor: String::new(),
            value: None,
        });
    }
    Ok(p::BatchWriteRequest { writes })
}

/// 校验前后 dataset 并生成供人工核对的完整前后字节文本。
///
/// 文本不截断任何条目或字节，每个字节以两位小写十六进制并用空格分隔。
pub fn describe(
    expected: &p::CalibrationDatasetInput,
    target: &p::CalibrationDatasetInput,
) -> Result<String, String> {
    let validated = validate(expected, target)?;
    let mut lines = Vec::with_capacity(validated.changes.len().saturating_mul(3).saturating_add(1));
    lines.push(format!(
        "待人工核对 · 原始字节批写 · {} · {} 项",
        mode_label(validated.mode),
        validated.changes.len()
    ));
    for (index, change) in validated.changes.iter().enumerate() {
        lines.push(format!(
            "{}. {} @ 0x{:08x} · {} 字节",
            index + 1,
            change.symbol,
            change.address,
            change.after.len()
        ));
        lines.push(format!("   前字节 {}", spaced_hex(&change.before)));
        lines.push(format!("   后字节 {}", spaced_hex(&change.after)));
    }
    Ok(lines.join("\n"))
}

fn validate(
    expected: &p::CalibrationDatasetInput,
    target: &p::CalibrationDatasetInput,
) -> Result<ValidatedBatch, String> {
    p::validate_view_action(&p::AssistedAction::CalibrationDatasetDiff {
        left: expected.clone(),
        right: target.clone(),
    })?;
    if expected.entries.len() != target.entries.len() {
        return Err(ERR_CORRESPONDENCE.to_owned());
    }

    let mut target_by_symbol = HashMap::with_capacity(target.entries.len());
    for entry in &target.entries {
        if target_by_symbol
            .insert(entry.symbol.as_str(), entry)
            .is_some()
        {
            return Err(ERR_CORRESPONDENCE.to_owned());
        }
    }

    let mut changes = Vec::with_capacity(expected.entries.len());
    let mut ranges = Vec::with_capacity(expected.entries.len());
    for entry in &expected.entries {
        let target_entry = target_by_symbol
            .remove(entry.symbol.as_str())
            .ok_or_else(|| ERR_CORRESPONDENCE.to_owned())?;
        let expected_address = parse_address(&entry.address)?;
        let target_address = parse_address(&target_entry.address)?;
        if expected_address != target_address {
            return Err(ERR_ADDRESS.to_owned());
        }

        let before = openape_cal_core::hex::decode(&entry.raw_hex)
            .ok_or_else(|| ERR_MALFORMED.to_owned())?;
        let after = openape_cal_core::hex::decode(&target_entry.raw_hex)
            .ok_or_else(|| ERR_MALFORMED.to_owned())?;
        if !(1..=MAX_RAW_BYTES).contains(&before.len())
            || !(1..=MAX_RAW_BYTES).contains(&after.len())
        {
            return Err(ERR_MALFORMED.to_owned());
        }
        if before.len() != after.len() {
            return Err(ERR_LENGTH.to_owned());
        }
        if before == after {
            return Err(ERR_UNCHANGED.to_owned());
        }

        let last_offset = u32::try_from(before.len() - 1).map_err(|_| ERR_OVERFLOW.to_owned())?;
        if expected_address.checked_add(last_offset).is_none() {
            return Err(ERR_OVERFLOW.to_owned());
        }
        let start = u64::from(expected_address);
        let len = u64::try_from(before.len()).map_err(|_| ERR_OVERFLOW.to_owned())?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| ERR_OVERFLOW.to_owned())?;
        ranges.push((start, end));

        changes.push(ValidatedChange {
            symbol: entry.symbol.clone(),
            address: expected_address,
            before,
            after,
        });
    }
    if !target_by_symbol.is_empty() {
        return Err(ERR_CORRESPONDENCE.to_owned());
    }

    ranges.sort_unstable();
    if ranges.windows(2).any(|pair| pair[1].0 < pair[0].1) {
        return Err(ERR_OVERLAP.to_owned());
    }

    Ok(ValidatedBatch {
        mode: expected.mode,
        changes,
    })
}

fn parse_address(address: &str) -> Result<u32, String> {
    p::parse_memory_read_address(address).ok_or_else(|| ERR_MALFORMED.to_owned())
}

fn mode_label(mode: p::CalibrationDatasetMode) -> &'static str {
    match mode {
        p::CalibrationDatasetMode::ElfOnly => "elf_only",
        p::CalibrationDatasetMode::WithA2l => "with_a2l",
    }
}

fn spaced_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        symbol: &str,
        address: &str,
        raw_hex: impl Into<String>,
    ) -> p::CalibrationDatasetEntry {
        p::CalibrationDatasetEntry {
            symbol: symbol.to_owned(),
            address: address.to_owned(),
            raw_hex: raw_hex.into(),
        }
    }

    fn dataset(
        mode: p::CalibrationDatasetMode,
        entries: Vec<p::CalibrationDatasetEntry>,
    ) -> p::CalibrationDatasetInput {
        p::CalibrationDatasetInput { mode, entries }
    }

    fn rejected(
        expected: &p::CalibrationDatasetInput,
        target: &p::CalibrationDatasetInput,
    ) -> String {
        let prepare_error = prepare(expected, target).expect_err("prepare 应拒绝");
        let describe_error = describe(expected, target).expect_err("describe 应拒绝");
        assert_eq!(prepare_error, describe_error);
        prepare_error
    }

    #[test]
    fn prepare_and_describe_cover_full_changed_ranges() {
        let before_alpha: String = (0..32_u8).map(|byte| format!("{byte:02x}")).collect();
        let after_alpha: String = (0..32_u8)
            .map(|byte| format!("{:02x}", byte ^ 0xff))
            .collect();
        let expected = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![
                entry("alpha", "0X1000", before_alpha),
                entry("beta", "0x00001020", "aabb"),
            ],
        );
        let target = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![
                entry("beta", "0x1020", "ccdd"),
                entry("alpha", "0x00001000", after_alpha.clone()),
            ],
        );

        let batch = prepare(&expected, &target).expect("合法批写");
        assert_eq!(batch.writes.len(), 2);
        assert_eq!(batch.writes[0].symbol, "alpha");
        assert_eq!(batch.writes[0].address, "0x00001000");
        assert_eq!(batch.writes[0].len, 32);
        assert_eq!(batch.writes[0].data_hex, after_alpha);
        assert!(batch.writes[0].actor.is_empty());
        assert_eq!(batch.writes[0].value, None);
        assert_eq!(batch.writes[1].symbol, "beta");
        assert_eq!(batch.writes[1].address, "0x00001020");
        assert_eq!(batch.writes[1].len, 2);
        assert_eq!(batch.writes[1].data_hex, "ccdd");

        let before_alpha_display = (0..32_u8)
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        let after_alpha_display = (0..32_u8)
            .map(|byte| format!("{:02x}", byte ^ 0xff))
            .collect::<Vec<_>>()
            .join(" ");
        let description = describe(&expected, &target).expect("完整描述");
        assert!(description.contains("with_a2l · 2 项"));
        assert!(description.contains("1. alpha @ 0x00001000 · 32 字节"));
        assert!(description.contains(&format!("前字节 {before_alpha_display}")));
        assert!(description.contains(&format!("后字节 {after_alpha_display}")));
        assert!(description.contains("2. beta @ 0x00001020 · 2 字节"));
        assert!(description.contains("前字节 aa bb"));
        assert!(description.contains("后字节 cc dd"));
    }

    #[test]
    fn reuses_protocol_dataset_bounds_and_validation() {
        let valid_entry = entry("alpha", "0x1000", "0102");
        let valid = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![valid_entry.clone()],
        );

        let empty = dataset(p::CalibrationDatasetMode::WithA2l, Vec::new());
        let error = rejected(&empty, &valid);
        assert!(error.contains("1～64"));

        let other_mode = dataset(
            p::CalibrationDatasetMode::ElfOnly,
            vec![valid_entry.clone()],
        );
        let error = rejected(&valid, &other_mode);
        assert!(error.contains("模式"));

        let duplicate = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![valid_entry.clone(), entry("alpha", "0x1002", "0304")],
        );
        let error = rejected(&duplicate, &duplicate);
        assert!(error.contains("符号"));

        let bad_address = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("alpha", "1000", "0102")],
        );
        let error = rejected(&bad_address, &valid);
        assert!(error.contains("地址"));

        let malformed_raw = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("alpha", "0x1000", "0g")],
        );
        let error = rejected(&malformed_raw, &valid);
        assert!(error.contains("raw_hex"));

        let too_wide = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("alpha", "0x1000", "00".repeat(33))],
        );
        let error = rejected(&too_wide, &valid);
        assert!(error.contains("raw_hex"));
    }

    #[test]
    fn accepts_sixty_four_non_overlapping_entries() {
        let expected_entries = (0..64_u32)
            .map(|index| {
                entry(
                    &format!("symbol_{index}"),
                    &format!("0x{:x}", 0x1000 + index * 2),
                    "00",
                )
            })
            .collect::<Vec<_>>();
        let target_entries = (0..64_u32)
            .map(|index| {
                entry(
                    &format!("symbol_{index}"),
                    &format!("0x{:x}", 0x1000 + index * 2),
                    "01",
                )
            })
            .collect::<Vec<_>>();
        let expected = dataset(p::CalibrationDatasetMode::ElfOnly, expected_entries);
        let target = dataset(p::CalibrationDatasetMode::ElfOnly, target_entries);

        assert_eq!(prepare(&expected, &target).expect("64 项").writes.len(), 64);

        let too_many = (0..65_u32)
            .map(|index| {
                entry(
                    &format!("symbol_{index}"),
                    &format!("0x{:x}", 0x1000 + index * 2),
                    "00",
                )
            })
            .collect::<Vec<_>>();
        let too_many = dataset(p::CalibrationDatasetMode::ElfOnly, too_many);
        let error = rejected(&too_many, &too_many);
        assert!(error.contains("1～64"));
    }

    #[test]
    fn rejects_non_corresponding_address_length_and_unchanged_items() {
        let expected = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("alpha", "0x1000", "0102")],
        );

        let missing = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("beta", "0x1000", "0304")],
        );
        assert!(rejected(&expected, &missing).contains("一一对应"));

        let extra = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![
                entry("alpha", "0x1000", "0304"),
                entry("beta", "0x1002", "0506"),
            ],
        );
        assert!(rejected(&expected, &extra).contains("一一对应"));

        let wrong_address = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("alpha", "0x1002", "0304")],
        );
        assert!(rejected(&expected, &wrong_address).contains("地址不一致"));

        let wrong_length = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("alpha", "0x1000", "03")],
        );
        assert!(rejected(&expected, &wrong_length).contains("长度"));

        let unchanged_expected = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("alpha", "0x1000", "ab")],
        );
        let unchanged_target = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("alpha", "0x1000", "AB")],
        );
        assert!(rejected(&unchanged_expected, &unchanged_target).contains("未变化"));
    }

    #[test]
    fn rejects_overlapping_ranges_and_address_overflow() {
        let expected = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![
                entry("alpha", "0x1000", "01020304"),
                entry("beta", "0x1002", "0506"),
            ],
        );
        let target = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![
                entry("alpha", "0x1000", "11121314"),
                entry("beta", "0x1002", "1516"),
            ],
        );
        assert!(rejected(&expected, &target).contains("重叠"));

        let overflow_expected = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("edge", "0xFFFFFFFF", "0001")],
        );
        let overflow_target = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("edge", "0xFFFFFFFF", "0203")],
        );
        assert!(rejected(&overflow_expected, &overflow_target).contains("32 位地址空间"));

        let edge_expected = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("edge", "0xFFFFFFE0", "00".repeat(32))],
        );
        let edge_target = dataset(
            p::CalibrationDatasetMode::WithA2l,
            vec![entry("edge", "0xFFFFFFE0", "ff".repeat(32))],
        );
        assert!(prepare(&edge_expected, &edge_target).is_ok());
    }
}
