//! Lua 诊断的阶段与源位置契约。
#![allow(clippy::expect_used)]

use openape_script::{
    engine::lua::{LuaEngine, parse_lua_location},
    *,
};

fn config(load_instructions: u64) -> InitConfig {
    InitConfig {
        config_digest: "cfg".into(),
        generation: 0,
        fields: 0,
        limits: Limits {
            load_instructions,
            ..Limits::default()
        },
    }
}

fn load(engine: &mut LuaEngine, source: &str) -> Compiled {
    engine.load(source, &LoadOptions::default()).expect("编译")
}

#[test]
fn lua_locations_keep_line_only_messages_columnless() {
    let at = parse_lua_location(":42: error").expect("行号");
    assert_eq!(at, SourceLocation::new(42, 0, 0));
    assert_eq!(parse_lua_location("x::context:42: bad"), Some(at));
    assert_eq!(at.to_string(), "42");
    assert_eq!(SourceLocation::new(42, 7, 0).to_string(), "42:7");

    let mut compile_engine = LuaEngine::new();
    let compile_error = compile_engine
        .load(
            "function init()\n  return {\nend\n",
            &LoadOptions::default(),
        )
        .expect_err("语法错误");
    let compile_location = compile_error.location().expect("编译错误行号");
    assert!(compile_location.line > 0);
    assert_eq!((compile_location.column, compile_location.length), (0, 0));

    let mut runtime_engine = LuaEngine::new();
    let compiled = load(
        &mut runtime_engine,
        "function init() return {} end\nfunction step()\n  error('bad')\nend",
    );
    let state = runtime_engine
        .init(&compiled, &config(Limits::default().load_instructions))
        .expect("初始化");
    let runtime_error = runtime_engine
        .step(&compiled, &state, &BatchIn::empty(1, 0, 0, 0))
        .expect_err("运行期错误");
    assert_eq!(
        (
            runtime_error.phase(),
            runtime_error.code(),
            runtime_error.location()
        ),
        (
            Phase::Step,
            Code::RuntimeError,
            Some(SourceLocation::new(3, 0, 0))
        )
    );
}

#[test]
fn init_state_table_errors_use_init_phase_and_entry_location() {
    for (source, code, line) in [
        (
            "-- comment\nfunction init() return {a=0/0} end\nfunction step() return {},{} end",
            Code::NonFinite,
            2,
        ),
        (
            "function init() local s={} for i=1,256 do s[string.format('%064d',i)]=string.rep('x',193) end return s end\nfunction step() return {},{} end",
            Code::StateTooLarge,
            1,
        ),
        (
            "function init() local s={} for i=1,257 do s[string.format('%064d',i)]=i end return s end\nfunction step() return {},{} end",
            Code::LimitsExceeded,
            1,
        ),
        (
            "function init() return {[1]=2} end\nfunction step() return {},{} end",
            Code::TypeError,
            1,
        ),
    ] {
        let mut engine = LuaEngine::new();
        let compiled = load(&mut engine, source);
        let error = engine
            .init(&compiled, &config(Limits::default().load_instructions))
            .expect_err("初始化状态校验");
        assert_eq!(
            (error.phase(), error.code(), error.location()),
            (Phase::Init, code, Some(SourceLocation::new(line, 0, 0))),
            "{source}"
        );
    }
}

#[test]
fn init_budget_exhaustion_uses_init_phase_and_hook_line() {
    let mut engine = LuaEngine::new();
    let compiled = load(
        &mut engine,
        "function init() local x=0 for i=1,100000 do x=x+i end return {} end\nfunction step() return {},{} end",
    );
    let error = engine
        .init(&compiled, &config(8_000))
        .expect_err("初始化预算");
    assert_eq!(
        (error.phase(), error.code(), error.location()),
        (
            Phase::Init,
            Code::LimitsExceeded,
            Some(SourceLocation::new(1, 0, 0))
        )
    );
}
