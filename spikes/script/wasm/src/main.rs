//! Wasm（Core Wasm + Wasmtime Cranelift AOT）候选探针。
//!
//! 绑定方式：宿主把跨进程小端字节流写进线性内存，调用导出 `step(ptr, len, tick)`。
//! 同时测「从文本编译」与「载入预编译制品（AOT）」两条冷启动路径。

use probe_harness::{Plan, measure};
use std::time::Instant;
use wasmtime::{Config, Engine, Instance, Memory, Module, OptLevel, Store, TypedFunc};

const VERSION: &str = "wasmtime 52.0.1 + cranelift";

const WAT: &str = r#"
(module
  (memory (export "memory") 8)
  (func (export "step") (param $ptr i32) (param $len i32) (param $tick i32) (result f64)
    (local $i i32) (local $sum f64) (local $raw i32) (local $p f64) (local $sel i32)
    (local.set $sel (i32.and (local.get $tick) (i32.const 3)))
    (block $done
      (loop $loop
        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
        (local.set $raw (i32.load16_u (i32.add (local.get $ptr) (local.get $i))))
        (local.set $p
          (f64.add (f64.mul (f64.convert_i32_u (local.get $raw)) (f64.const 0.5)) (f64.const 3.0)))
        (if (i32.eq (i32.and (local.get $raw) (i32.const 255)) (local.get $sel))
          (then (local.set $sum (f64.add (local.get $sum) (local.get $p)))))
        (local.set $i (i32.add (local.get $i) (i32.const 2)))
        (br $loop)
      )
    )
    (local.get $sum)
  )
)
"#;

fn main() {
    let plan = Plan::parse();
    let mut config = Config::new();
    config.cranelift_opt_level(OptLevel::Speed);
    let engine = Engine::new(&config).expect("建引擎失败");
    let t0 = Instant::now();
    let module = Module::new(&engine, WAT).expect("编译 WAT 失败");
    let compile_us = t0.elapsed().as_micros() as u64;
    let serialized = module.serialize().expect("序列化 AOT 制品失败");
    let t1 = Instant::now();
    // 预编译制品来自本进程刚由文本生成的模块，非外来字节码。
    let cached = unsafe { Module::deserialize(&engine, &serialized) }.expect("载入 AOT 失败");
    let aot_load_us = t1.elapsed().as_micros() as u64;
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &cached, &[]).expect("实例化失败");
    let memory: Memory = instance.get_memory(&mut store, "memory").expect("内存导出");
    let step: TypedFunc<(i32, i32, i32), f64> =
        instance.get_typed_func(&mut store, "step").expect("step 导出");
    let mut report = measure(
        &plan,
        "wasm",
        VERSION,
        &format!("线性内存绑定；AOT 制品 {} 字节；AOT 载入 {aot_load_us} 微秒", serialized.len()),
        |buf, tick| {
            memory.write(&mut store, 0, buf).map_err(|e| e.to_string())?;
            step.call(&mut store, (0, buf.len() as i32, tick as i32))
                .map_err(|e| e.to_string())
        },
    );
    report.compile_us = compile_us;
    println!("{}", report.to_json());
}
