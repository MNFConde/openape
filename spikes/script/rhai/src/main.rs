//! Rhai 候选探针。绑定方式：输入为 i64 数组（引擎自然的数组映射）。

use probe_harness::{Plan, measure};
use rhai::Array;
use std::time::Instant;

const VERSION: &str = "1.27.0";

const SCRIPT: &str = r#"
fn step(tick, vals) {
    let sel = tick & 3;
    let i = 0;
    let n = vals.len();
    let sum = 0.0;
    while i < n {
        let raw = vals[i];
        if (raw & 0xff) == sel {
            sum += raw * 0.5 + 3.0;
        }
        i += 1;
    }
    sum
}
"#;

fn main() {
    let plan = Plan::parse();
    let mut engine = rhai::Engine::new();
    engine.set_max_operations(50_000_000);
    let t0 = Instant::now();
    let ast = engine.compile(SCRIPT).expect("编译失败");
    let compile_us = t0.elapsed().as_micros() as u64;
    let mut report = measure(
        &plan,
        "rhai",
        VERSION,
        "数组绑定：宿主把两字节小端解成 i64 数组传入",
        |buf, tick| {
            let vals: Array = buf
                .chunks_exact(2)
                .map(|c| rhai::Dynamic::from(u16::from_le_bytes([c[0], c[1]]) as i64))
                .collect();
            let mut scope = rhai::Scope::new();
            let sum: f64 = engine
                .call_fn(&mut scope, &ast, "step", (tick as i64, vals))
                .map_err(|e| e.to_string())?;
            Ok(sum)
        },
    );
    report.compile_us = compile_us;
    println!("{}", report.to_json());
}
