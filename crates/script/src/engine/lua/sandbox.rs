//! ABI 1 只在装载时执行源码块，随后由宿主调用 init 和 step。
//! Lua 只收到配置、候选状态和逻辑输入，返回值中的意图仍须由宿主校验。
use crate::abi::{Code, Phase};
use crate::error::ScriptError;
use mlua::{Function, Lua, LuaOptions, StdLib, Table, Value};

// Lua 默认带 base 库。仅保留 ABI 1 使用的计算环境，避免新库或宿主注入
// 的全局函数隐式获得调用权。标准输出属于工作进程协议。
const GLOBALS: &[&str] = &[
    "_G",
    "_VERSION",
    "assert",
    "error",
    "getmetatable",
    "ipairs",
    "math",
    "next",
    "pairs",
    "pcall",
    "print",
    "rawequal",
    "rawget",
    "rawlen",
    "rawset",
    "select",
    "setmetatable",
    "string",
    "table",
    "tonumber",
    "tostring",
    "type",
    "warn",
    "xpcall",
];

pub(super) fn new_vm() -> mlua::Result<Lua> {
    let lua = Lua::new_with(
        StdLib::STRING | StdLib::MATH | StdLib::TABLE,
        LuaOptions::default(),
    )?;
    restrict(&lua.globals())?;
    // 旧脚本仍能调用 print 并触发原有的字符串转换，但绝不把参数写进 IPC 或日志。
    let print = lua
        .load(
            "local count, to_text = select, tostring; return function(...) \
         for i = 1, count('#', ...) do to_text((count(i, ...))) end end",
        )
        .eval::<Function>()?;
    lua.globals().raw_set("print", print)?;
    Ok(lua)
}

fn restrict(globals: &Table) -> mlua::Result<()> {
    for pair in globals.pairs::<String, Value>() {
        let (key, _) = pair?;
        if !GLOBALS.contains(&key.as_str()) {
            globals.raw_set(key, Value::Nil)?;
        }
    }
    globals
        .raw_get::<Table>("string")?
        .raw_set("dump", Value::Nil)
}

#[derive(Clone, Copy)]
pub(super) enum Entry {
    Init,
    Step,
}

impl Entry {
    pub(super) fn resolve(self, lua: &Lua) -> Result<Function, ScriptError> {
        let (name, signature) = match self {
            Self::Init => ("init", "init(config)"),
            Self::Step => ("step", "step(state, batch)"),
        };
        // 只取脚本实际定义的函数，不通过 _G 的元方法代造入口。
        lua.globals().raw_get(name).map_err(|_| {
            ScriptError::new(
                Phase::Compile,
                Code::MissingEntry,
                format!("缺少入口函数 {name}"),
            )
            .expect(format!("全局函数 {name}(...)"), signature)
            .advice(format!(
                "脚本必须在顶层定义 `function {name}(...)`，且 step 返回 (outputs, intents)"
            ))
        })
    }
}

pub(super) fn check_entry(lua: &Lua) -> Result<(), ScriptError> {
    for entry in [Entry::Init, Entry::Step] {
        entry.resolve(lua)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unexpected_host_globals_are_removed_even_when_their_names_are_new() -> mlua::Result<()> {
        let lua = new_vm()?;
        let globals = lua.globals();
        for name in ["mcp", "device_write", "unlisted_operation"] {
            globals.raw_set(name, lua.create_function(|_, ()| Ok(true))?)?;
        }
        restrict(&globals)?;
        for name in [
            "mcp",
            "device_write",
            "unlisted_operation",
            "load",
            "dofile",
            "require",
            "io",
            "debug",
        ] {
            assert!(globals.raw_get::<Value>(name)?.is_nil(), "{name}");
        }
        assert!(
            globals
                .raw_get::<Table>("string")?
                .raw_get::<Value>("dump")?
                .is_nil()
        );
        Ok(())
    }

    #[test]
    fn missing_callbacks_cannot_be_supplied_by_a_global_metatable() -> mlua::Result<()> {
        let lua = new_vm()?;
        lua.load("function init() return {} end; setmetatable(_G, {__index=function() return function() end end})").exec()?;
        let err = check_entry(&lua).expect_err("step 必须明确声明");
        assert_eq!(err.code(), Code::MissingEntry);
        assert!(err.message().contains("step"));
        Ok(())
    }
}
