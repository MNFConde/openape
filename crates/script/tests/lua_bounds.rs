//! ABI 数值、位置和限额。
#![allow(clippy::expect_used)]
use openape_script::{
    engine::lua::{LuaEngine, parse_lua_location},
    *,
};
fn config() -> InitConfig {
    InitConfig {
        config_digest: "cfg".into(),
        generation: 0,
        fields: 0,
        limits: Limits::default(),
    }
}
fn init(source: &str) -> Result<StateSnapshot, ScriptError> {
    let mut engine = LuaEngine::new();
    let c = engine.load(
        &format!("{source}\nfunction step() return {{}},{{}} end"),
        &LoadOptions::default(),
    )?;
    engine.init(&c, &config())
}
#[test]
fn state_limits_count_payload_bytes_and_keys() {
    assert_eq!(Limits::default().memory_bytes, 33_554_432);
    assert_eq!(StateSnapshot::empty().version, 0);
    for v in [
        "",
        "state_version=math.huge",
        "state_version=-1",
        "state_version=4294967296",
    ] {
        let s = init(&format!("{v}\nfunction init() return {{x=1.25}} end")).expect("浮点状态");
        assert_eq!(s.version, 0);
        assert_eq!(s.entries[0].value, StateValue::Float(1.25));
    }
    for (count, width, expected) in [
        (256, 192, None),
        (256, 193, Some(Code::StateTooLarge)),
        (257, 1, Some(Code::LimitsExceeded)),
    ] {
        let result = init(&format!(
            "function init() local s={{}} for i=1,{count} do s[string.format('%064d',i)]=string.rep('x',{width}) end return s end"
        ));
        if let Some(code) = expected {
            assert_eq!(result.expect_err("越界").code(), code);
        } else {
            let state = result.expect("恰好64KiB");
            assert_eq!(state.entries.len(), 256);
            assert_eq!(
                wire::decode_state(&wire::encode_state(&state).expect("编码")).expect("解码"),
                state
            );
        }
    }
    let err = init("-- comment\nfunction init() return {a=0/0} end").expect_err("非有限状态");
    assert_eq!(err.code(), Code::NonFinite);
    assert_eq!(err.location(), Some(SourceLocation::new(2, 0, 0)));
}
#[test]
fn diagnostics_preserve_real_line_without_inventing_columns() {
    for text in ["", ":", "x:12", "x:2x:", "a::b", "文:42"] {
        assert_eq!(parse_lua_location(text), None);
    }
    let at = parse_lua_location(":42: error").expect("首字符即冒号");
    assert_eq!(parse_lua_location("x::context:42: bad"), Some(at));
    assert_eq!(at, SourceLocation::new(42, 0, 0));
    assert_eq!(at.to_string(), "42");
    assert_eq!(SourceLocation::new(42, 1, 0).to_string(), "42:1");
    let mut engine = LuaEngine::new();
    let c = engine
        .load(
            "function init() return {} end\nfunction step()\n error('bad')\nend",
            &LoadOptions::default(),
        )
        .expect("编译");
    let s = engine.init(&c, &config()).expect("初始化");
    let e = engine
        .step(&c, &s, &BatchIn::empty(2, 0, 1, 1))
        .expect_err("脚本错误");
    assert_eq!(e.location(), Some(SourceLocation::new(3, 0, 0)));
    assert!(!e.message().contains("[string"));
    assert!(!e.message().contains("]:"));
}
#[test]
fn output_and_intent_limits_preserve_endpoints() {
    let mut engine = LuaEngine::new();
    let c = engine
        .load(
            r#"function init() return {} end
function step(s,b)
 local o,t={},{}
 for i=1,4096 do o[i]={key=string.format("%064d",i),physical=i} end
 for i=1,256 do t[i]={id=i,address=i-1,data=string.rep("z",64)} end
 if b.batch_no==2 then t[1].address=-1 end
 if b.batch_no==3 then t[1].data=string.rep("z",65) end
 if b.batch_no==4 then t[257]=t[1] end
 if b.batch_no==5 then o[4097]=o[1] end
 return o,t
end"#,
            &LoadOptions::default(),
        )
        .expect("编译");
    let s = engine.init(&c, &config()).expect("初始");
    let out = engine
        .step(&c, &s, &BatchIn::empty(1, 0, 0, 0))
        .expect("端点");
    assert_eq!((out.outputs.len(), out.intents.len()), (4096, 256));
    assert_eq!(
        (out.intents[0].address, out.intents[255].data.len()),
        (0, 64)
    );
    assert_eq!(
        wire::decode_out(&wire::encode_out(&out).expect("编码")).expect("解码"),
        out
    );
    for n in 2..=5 {
        let err = engine
            .step(&c, &s, &BatchIn::empty(n, 0, 0, n))
            .expect_err("拒绝");
        assert_eq!(
            err.code(),
            if n <= 3 {
                Code::OutOfRange
            } else {
                Code::LimitsExceeded
            }
        );
        assert_eq!(err.location(), Some(SourceLocation::new(2, 0, 0)));
    }
}

#[test]
fn hook_reports_first_line_and_recovers_for_next_batch() {
    let mut e = LuaEngine::new();
    let c=e.load("function step(s,b) if b.batch_no==1 then local x=0 for i=1,100000 do x=x+i end end return {},{} end\nfunction init() return {} end",&LoadOptions::default()).expect("编译");
    let mut cfg = config();
    cfg.limits.step_instructions = 8000;
    let s = e.init(&c, &cfg).expect("初始");
    let err = e
        .step(&c, &s, &BatchIn::empty(1, 0, 1, 1))
        .expect_err("中断");
    assert_eq!(
        (err.code(), err.location()),
        (Code::LimitsExceeded, Some(SourceLocation::new(1, 0, 0)))
    );
    assert!(
        e.step(&c, &s, &BatchIn::empty(2, 0, 1, 2))
            .expect("预算重置")
            .intents
            .is_empty()
    );
}

#[test]
fn empty_and_single_byte_messages_roundtrip_through_diagnostic_json() {
    for message in ["", "x", "a b\n\u{1f}"] {
        let error = ScriptError::new(Phase::Host, Code::Busy, message);
        let decoded: serde_json::Value = serde_json::from_str(&error.to_json()).expect("诊断 JSON");
        assert_eq!(decoded["message"].as_str(), Some(message));
    }
}
