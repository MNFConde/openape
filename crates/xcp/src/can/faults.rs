//! 从站、帧和总线错误到共享诊断的转换。
use super::{BusError, Fault, Severity, connection, seq};
use openape_xcp_proto::{DecodeError, ErrorCode};

pub(super) fn decode_fault(err: DecodeError) -> Fault {
    let message = err.to_string();
    connection::fault(seq::CODEC, Severity::Error, message)
        .with_hint("检查两侧 maxCto 是否一致：响应是 PID 加数据，不回显命令码")
}

pub(super) fn slave_error(code: u8) -> Fault {
    let kind = ErrorCode::from_u8(code);
    let text = match kind {
        Some(known) => format!("从站返回错误 {code:#04x}（{known:?}）"),
        None => format!("从站返回未登记的错误码 {code:#04x}"),
    };
    let fault = connection::fault(seq::SLAVE_ERROR, Severity::Error, text);
    match kind {
        Some(ErrorCode::AccessLocked) => {
            fault.with_hint("该资源被种子密钥保护：先用 unlock 解锁，或确认密钥算法与该 ECU 匹配")
        }
        Some(ErrorCode::PageNotValid) => {
            fault.with_hint("页号不被接受：合法页号见 GET_CAL_PAGE 的读回与 A2L 的页表")
        }
        Some(ErrorCode::AccessDenied) => fault.with_hint("该地址不可访问：确认地址落在标定段内"),
        Some(ErrorCode::Sequence) => fault.with_hint("命令顺序不对：先取种子再交密钥"),
        _ => fault.with_hint("查看命令参数是否越界、目标段是否可写"),
    }
}

pub(super) fn bus_fault(err: &BusError) -> Fault {
    let message = err.to_string();
    connection::fault(seq::BUS, Severity::Error, message).with_hint("先跑 `probe bus` 确认通道可用")
}
