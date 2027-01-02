//! L2 微基准：MF4 单样本写出前的 `DecodedValue` 编码。

#[path = "../src/encode.rs"]
mod encode;

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};

const SAMPLE_TIME_S: f64 = 12.345;
const CHANNEL_VALUES: [f64; 8] = [-3.25, 0.0, 1.5, 12.75, 45.0, 99.5, 128.0, 250.25];

fn bench_encode_row(criterion: &mut Criterion) {
    assert_eq!(encode::encode_row(SAMPLE_TIME_S, &CHANNEL_VALUES).len(), 9);
    let mut group = criterion.benchmark_group("mf4_encode_row");
    group.throughput(Throughput::Elements(1));
    group.bench_function("8_channels", |bencher| {
        bencher.iter(|| encode::encode_row(black_box(SAMPLE_TIME_S), black_box(&CHANNEL_VALUES)));
    });
    group.finish();
}

criterion_group!(benches, bench_encode_row);
criterion_main!(benches);
