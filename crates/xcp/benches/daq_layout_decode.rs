//! L2 微基准：`DaqLayout::decode` 按 ODT 切片表切分 DTO 载荷。
//!
//! 只量纯内存路径，输入固定为经典 CAN 的 7 字节载荷与 CAN-FD 的 63 字节载荷。

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use openape_cal_core::ByteLen;
use openape_xcp::daq::DaqLayout;

const CLASSIC_PAYLOAD: [u8; 7] = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77];
const CAN_FD_PAYLOAD: [u8; 63] = [0xA5; 63];

fn bench_decode(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("daq_layout_decode");

    let mut classic = DaqLayout::default();
    classic.insert_odt(0, &[ByteLen::TWO, ByteLen::TWO, ByteLen::TWO, ByteLen::ONE]);
    assert_eq!(
        classic.decode(0, &CLASSIC_PAYLOAD).map(|v| v.len()),
        Some(4)
    );
    group.throughput(Throughput::Bytes(CLASSIC_PAYLOAD.len() as u64));
    group.bench_function("classic_4_signals_7B", |bencher| {
        bencher.iter(|| classic.decode(black_box(0), black_box(&CLASSIC_PAYLOAD)));
    });

    let mut can_fd = DaqLayout::default();
    can_fd.insert_odt(
        0xFB,
        &[
            ByteLen::EIGHT,
            ByteLen::EIGHT,
            ByteLen::EIGHT,
            ByteLen::EIGHT,
            ByteLen::EIGHT,
            ByteLen::EIGHT,
            ByteLen::EIGHT,
            ByteLen::FOUR,
            ByteLen::TWO,
            ByteLen::ONE,
        ],
    );
    assert_eq!(
        can_fd.decode(0xFB, &CAN_FD_PAYLOAD).map(|v| v.len()),
        Some(10)
    );
    group.throughput(Throughput::Bytes(CAN_FD_PAYLOAD.len() as u64));
    group.bench_function("can_fd_10_signals_63B", |bencher| {
        bencher.iter(|| can_fd.decode(black_box(0xFB), black_box(&CAN_FD_PAYLOAD)));
    });

    group.finish();
}

criterion_group!(benches, bench_decode);
criterion_main!(benches);
