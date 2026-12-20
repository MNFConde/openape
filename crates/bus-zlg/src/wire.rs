//! 周立功厂商帧与 [`CanFrame`] 之间的纯逻辑转换。
//!
//! 这里不碰 FFI，也不依赖 Windows：编码、解码与边界检查都能在 Linux 上单测。

use openape_bus::{BusError, CanFrame, CanId};

use crate::wire_id;

/// 厂商 `canfd_frame.can_id` 的扩展帧标志。
pub(crate) const EXTENDED_FLAG: u32 = 0x8000_0000;

/// 29 位标识符掩码。
pub(crate) const ID_MASK: u32 = 0x1FFF_FFFF;

/// 去掉厂商结构体包装后的帧字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WireFrame {
    pub can_id: u32,
    pub len: u8,
    pub data: [u8; CanFrame::MAX_DATA_LEN],
}

/// 按周立功的位定义编码一帧。超出标识符或载荷上限时在调用驱动前拒绝。
pub(crate) fn encode(frame: &CanFrame) -> Result<WireFrame, BusError> {
    if frame.data.len() > CanFrame::MAX_DATA_LEN {
        return Err(BusError::Transport(format!(
            "帧数据 {} 字节，超过 {} 字节上限",
            frame.data.len(),
            CanFrame::MAX_DATA_LEN
        )));
    }
    let (raw_id, extended) =
        wire_id(frame.id).ok_or_else(|| BusError::Transport("标识符超出范围".to_owned()))?;
    let can_id = if extended {
        raw_id | EXTENDED_FLAG
    } else {
        raw_id
    };
    let len = u8::try_from(frame.data.len())
        .map_err(|_| BusError::Transport("帧数据长度无法写入厂商结构".to_owned()))?;
    let mut data = [0; CanFrame::MAX_DATA_LEN];
    data[..frame.data.len()].copy_from_slice(&frame.data);
    Ok(WireFrame { can_id, len, data })
}

/// 解码厂商返回的一帧。非法长度或非法标准帧标识符转成明确错误。
pub(crate) fn decode(frame: WireFrame) -> Result<CanFrame, BusError> {
    let len = usize::from(frame.len);
    if len > frame.data.len() {
        return Err(BusError::Transport(format!(
            "厂商库回了 {len} 字节的帧，超过 {} 字节上限",
            frame.data.len()
        )));
    }
    let extended = frame.can_id & EXTENDED_FLAG != 0;
    let raw = frame.can_id & ID_MASK;
    let id = if extended {
        CanId::extended(raw)
    } else {
        u16::try_from(raw).ok().and_then(CanId::standard)
    }
    .ok_or_else(|| BusError::Transport(format!("厂商库回了非法标识符 0x{:X}", frame.can_id)))?;
    CanFrame::new(id, frame.data[..len].to_vec())
        .ok_or_else(|| BusError::Transport("厂商库回了超过 64 字节的帧".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(id: CanId, data: &[u8]) -> CanFrame {
        CanFrame::new(id, data.to_vec()).expect("测试帧合法")
    }

    #[test]
    fn standard_frames_do_not_set_the_extended_flag() {
        let encoded =
            encode(&frame(CanId::standard_const(0x7FF), &[1, 2, 3])).expect("0x7FF 是合法标准帧");
        assert_eq!(encoded.can_id, 0x7FF);
        assert_eq!(encoded.len, 3);
        assert_eq!(&encoded.data[..3], &[1, 2, 3]);
        assert!(encoded.data[3..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn extended_frames_set_the_vendor_flag_and_keep_29_bits() {
        let encoded = encode(&frame(CanId::Extended(0x18DA_F110), &[0xAA])).expect("合法扩展帧");
        assert_eq!(encoded.can_id, 0x98DA_F110);
        assert_eq!(encoded.len, 1);
        assert_eq!(encoded.data[0], 0xAA);
    }

    #[test]
    fn invalid_identifiers_and_oversized_payloads_are_rejected_before_encoding() {
        let bad_standard = frame(CanId::Standard(0x800), &[]);
        assert!(matches!(encode(&bad_standard), Err(BusError::Transport(_))));

        let bad_payload = CanFrame {
            id: CanId::Standard(0x100),
            data: vec![0; CanFrame::MAX_DATA_LEN + 1],
            timestamp: None,
        };
        assert!(matches!(encode(&bad_payload), Err(BusError::Transport(_))));
    }

    #[test]
    fn decode_round_trips_standard_and_extended_frames() {
        for original in [
            frame(CanId::standard_const(0x201), &[1, 2, 3, 4]),
            frame(CanId::Extended(0x1FFF_FFFF), &[0xFF; 64]),
            frame(CanId::standard_const(0), &[]),
        ] {
            let decoded = decode(encode(&original).expect("编码成功")).expect("解码成功");
            assert_eq!(decoded, original);
        }
    }

    #[test]
    fn decode_rejects_invalid_lengths_and_standard_ids() {
        let bad_len = WireFrame {
            can_id: 0x100,
            len: 65,
            data: [0; 64],
        };
        assert!(matches!(decode(bad_len), Err(BusError::Transport(_))));

        let bad_standard = WireFrame {
            can_id: 0x800,
            len: 1,
            data: [0; 64],
        };
        assert!(matches!(decode(bad_standard), Err(BusError::Transport(_))));
    }
}
