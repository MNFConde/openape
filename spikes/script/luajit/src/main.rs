//! luajit 候选探针。绑定方式：输入为 Lua 字符串（跨进程小端字节流，脚本用 string.byte 解码）。

use mlua::{Function, HookTriggers, Lua, LuaOptions, StdLib, VmState};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use probe_harness::{Plan, measure};
use std::time::Instant;

const ENGINE: &str = "luajit";
const VERSION: &str = "mlua 0.12.3 + LuaJIT (vendored)";

const SCRIPT: &str = r#"
return function(buf, tick)
  local sel = tick % 4
  local n = #buf
  local sum = 0.0
  local i = 1
  while i <= n do
    local lo, hi = string.byte(buf, i, i + 1)
    local raw = lo + hi * 256
    if (raw % 256) == sel then
      sum = sum + raw * 0.5 + 3.0
    end
    i = i + 2
  end
  return sum
end
"#;

const SANDBOX: &str = r#"
local ok, ffi = pcall(require, "ffi")
return (io == nil) and (os == nil) and (package == nil) and (debug == nil) and (not ok or ffi == nil)
"#;

fn main() {
    let libs = StdLib::STRING | StdLib::MATH | StdLib::TABLE;
    let lua = Lua::new_with(libs, LuaOptions::default()).expect("建 Lua 实例失败");
    let t0 = Instant::now();
    let step: Function = lua.load(SCRIPT).eval().expect("编译失败");
    let compile_us = t0.elapsed().as_micros() as u64;

    // 可终止性探针：PROBE_HOOK=1 打开按指令计数的钩子并计数；
    // PROBE_PREEMPT=n 跑死循环，钩子在 n 次后报错终止。
    let hook_calls = Arc::new(AtomicU64::new(0));
    if let Ok(preempt) = std::env::var("PROBE_PREEMPT") {
        let budget: u64 = preempt.parse().unwrap_or(10);
        let t0 = Instant::now();
        let calls = hook_calls.clone();
        lua.set_hook(
            HookTriggers::new().every_nth_instruction(1_000_000),
            move |_, _| {
                if calls.fetch_add(1, Ordering::Relaxed) + 1 >= budget {
                    return Err(mlua::Error::runtime("超出指令预算"));
                }
                Ok(VmState::Continue)
            },
        )
        .expect("设钩子失败");
        let outcome = lua.load("while true do end").exec();
        println!(
            "{{\"preempt\":{},\"hook_calls\":{},\"elapsed_us\":{}}}",
            outcome.is_err(),
            hook_calls.load(Ordering::Relaxed),
            t0.elapsed().as_micros()
        );
        return;
    }
    let hook_enabled = std::env::var("PROBE_HOOK").is_ok();
    if hook_enabled {
        let calls = hook_calls.clone();
        lua.set_hook(
            HookTriggers::new().every_nth_instruction(1_000_000),
            move |_, _| {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(VmState::Continue)
            },
        )
        .expect("设钩子失败");
    }
    if let Ok(expr) = std::env::var("PROBE_EXPR") {
        // 64 位整数精度探针：2^53+1 是否可表示。
        let value: String = lua
            .load(&format!("return tostring({expr})"))
            .eval()
            .unwrap_or_else(|e| format!("err: {e}"));
        println!("{{\"expr\":\"{}\",\"value\":\"{}\"}}", expr, value);
        return;
    }
    let sandbox_ok = lua.load(SANDBOX).eval::<bool>().unwrap_or(false);
    let mut report = measure(
        &plan(),
        ENGINE,
        VERSION,
        &format!("字符串绑定：宿主每拍创建 Lua 字符串，脚本 string.byte 解码；沙箱={sandbox_ok}；计数钩子={hook_enabled}，触发 {} 次", hook_calls.load(Ordering::Relaxed)),
        |buf, tick| {
            let payload = lua.create_string(buf).map_err(|e| e.to_string())?;
            let sum: f64 = step
                .call((payload, tick as f64))
                .map_err(|e| e.to_string())?;
            Ok(sum)
        },
    );
    report.compile_us = compile_us;
    println!("{}", report.to_json());
}

fn plan() -> Plan {
    Plan::parse()
}
