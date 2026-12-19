//! 写入器与微基准共用的行编码，时间列始终排在通道之前。
use mf4_rs::parsing::decoder::DecodedValue;

pub(crate) fn encode_row(time_s: f64, values: &[f64]) -> Vec<DecodedValue> {
    let mut record = Vec::with_capacity(values.len() + 1);
    record.push(DecodedValue::Float(time_s));
    record.extend(values.iter().map(|value| DecodedValue::Float(*value)));
    record
}
