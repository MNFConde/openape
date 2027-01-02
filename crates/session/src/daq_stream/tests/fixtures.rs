use super::*;
pub(super) fn sample_payload(n: usize) -> Vec<u8> {
    (n as u64).to_le_bytes().to_vec()
}

pub(super) fn sample_number(sample: &DaqSample) -> usize {
    usize::try_from(u64::from_le_bytes(
        sample
            .payload
            .as_slice()
            .try_into()
            .expect("测试载荷固定为 8 字节"),
    ))
    .expect("测试序号在 usize 内")
}

pub(super) fn effective_capacity(configured: usize) -> usize {
    if configured == 0 {
        DEFAULT_CAPACITY
    } else {
        configured
    }
}
