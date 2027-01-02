//! 两个入口共用固定输入校验，兼容旧客户端的拒绝回执。
use super::{ArgumentError, AssistedAction};

pub(super) fn validate(action: &AssistedAction) -> Result<(), ArgumentError> {
    match action {
        AssistedAction::CalibrationWrite {
            symbol,
            expected,
            value,
        } if symbol.is_empty()
            || symbol.len() > 64
            || !symbol
                .chars()
                .all(|c| c.is_alphanumeric() || "_.".contains(c))
            || !expected.is_finite()
            || !value.is_finite() =>
        {
            Err(ArgumentError::Scalar)
        }
        AssistedAction::MemoryRead { address, len } => super::validate_memory_read(address, *len),
        _ => Ok(()),
    }
}

/// 选量命令仅可操作当前工作台的两个通道。旧客户端先接收请求，再返回拒绝回执。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnsupportedChannel;

impl From<UnsupportedChannel> for String {
    fn from(_: UnsupportedChannel) -> Self {
        "MCP_ARGUMENT: channel 只接受 A 或 B".to_owned()
    }
}

/// 在工具发出前和桌面载入选量前核对同一条件。
pub fn validate_selection_channel(channel: &str) -> Result<(), UnsupportedChannel> {
    match channel {
        "A" | "B" => Ok(()),
        _ => Err(UnsupportedChannel),
    }
}

#[cfg(test)]
mod tests {
    use crate::*;
    #[test]
    fn both_entry_points_reject_invalid_scalar_or_channel_before_approval() {
        for symbol in ["", "path/secret", "secret name", "secret:write"] {
            let action = AssistedAction::CalibrationWrite {
                symbol: symbol.into(),
                expected: 1.5,
                value: 2.5,
            };
            let error = validate_view_action(&action).expect_err("无效符号");
            assert!(!error.contains("secret"));
        }
        for (expected, value) in [(f64::NAN, 0.), (1., f64::INFINITY), (f64::NEG_INFINITY, 1.)] {
            assert!(
                validate_view_action(&AssistedAction::CalibrationWrite {
                    symbol: "cal_kp".into(),
                    expected,
                    value
                })
                .is_err()
            );
        }
        for channel in ["A", "B", "C", "a", "A ", ""] {
            assert_eq!(
                validate_selection_channel(channel).is_ok(),
                matches!(channel, "A" | "B")
            );
        }
    }
    #[test]
    fn memory_read_action_limits_address_and_len_without_echo() {
        assert_eq!(parse_memory_read_address("0x0"), Some(0));
        assert_eq!(parse_memory_read_address("0XFFFFFFFF"), Some(u32::MAX));
        assert_eq!(parse_memory_read_address("1000"), None);
        assert_eq!(parse_memory_read_address("0x100000000"), None);

        for (address, len) in [
            ("0x0", 1),
            ("0XFFFFFFFF", 1),
            ("0xFFFFFF00", MEMORY_READ_MAX_BYTES),
            ("0xFFFFFF01", 255),
        ] {
            let valid = AssistedAction::MemoryRead {
                address: address.into(),
                len,
            };
            assert!(validate_view_action(&valid).is_ok());
        }

        let zero = validate_view_action(&AssistedAction::MemoryRead {
            address: "0x00001000".into(),
            len: 0,
        })
        .expect_err("零长度必须拒绝");
        assert_eq!(zero, "MCP_ARGUMENT: memory_read.len 须在 1～256 字节内");

        let oversized = AssistedAction::MemoryRead {
            address: "0x00001000".into(),
            len: MEMORY_READ_MAX_BYTES + 1,
        };
        assert_eq!(
            validate_view_action(&oversized),
            Err("MCP_ARGUMENT: memory_read.len 须在 1～256 字节内".into())
        );

        for (address, len) in [("0xFFFFFFFF", 2), ("0xFFFFFF01", 256)] {
            let overflow = AssistedAction::MemoryRead {
                address: address.into(),
                len,
            };
            assert_eq!(
                validate_view_action(&overflow),
                Err("MCP_ARGUMENT: memory_read 地址范围超出 32 位地址空间".into())
            );
        }

        let private = "/private/memory-secret";
        let bad_address = AssistedAction::MemoryRead {
            address: private.into(),
            len: 4,
        };
        let error = validate_view_action(&bad_address).expect_err("路径不得作为地址");
        assert!(!error.contains(private));
        for address in ["1000", "0x100000000"] {
            let action = AssistedAction::MemoryRead {
                address: address.into(),
                len: 4,
            };
            let error = validate_view_action(&action).expect_err("非法地址");
            assert!(!error.contains(address));
        }
    }
}
