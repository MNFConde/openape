//! L2 微基准：`HeaderMode::unwrap_all` 从单个 CTR 头包内连续分帧。
//!
//! 输入固定为 16 条 8 字节消息，覆盖一条 UDP 包承载多帧的热路径。

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use openape_xcp_proto::{HeaderMode, ethernet::CTR_HEADER_LEN};

const MESSAGE_COUNT: usize = 16;
const MESSAGE_LEN: usize = 8;

fn packet() -> Vec<u8> {
    let mode = HeaderMode::Headered;
    let mut packet = Vec::with_capacity(MESSAGE_COUNT * (CTR_HEADER_LEN + MESSAGE_LEN));
    for index in 0..MESSAGE_COUNT {
        let message = [0x00, 0xAA, 0x00, 0x00, 0x11, 0x22, 0x33, 0x44];
        let counter = u16::try_from(index).unwrap_or(0);
        packet.extend_from_slice(&mode.wrap(&message, counter));
    }
    packet
}

fn bench_unwrap_all(criterion: &mut Criterion) {
    let packet = packet();
    assert_eq!(
        HeaderMode::Headered.unwrap_all(&packet).map(|v| v.len()),
        Ok(MESSAGE_COUNT)
    );
    let mut group = criterion.benchmark_group("header_mode_unwrap_all");
    group.throughput(Throughput::Bytes(packet.len() as u64));
    group.bench_function("headered_16_messages", |bencher| {
        bencher.iter(|| HeaderMode::Headered.unwrap_all(black_box(&packet)));
    });
    group.finish();
}

criterion_group!(benches, bench_unwrap_all);
criterion_main!(benches);
