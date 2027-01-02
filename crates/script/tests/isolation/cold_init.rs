use super::worker;
use openape_script::{
    BatchIn, Code, Engine, InitConfig, Limits, LoadOptions, StateEntry, StateValue,
};

fn config(digest: &str, generation: u64) -> InitConfig {
    InitConfig {
        config_digest: digest.to_owned(),
        generation,
        fields: 0,
        limits: Limits::default(),
    }
}

fn calls(entries: &[StateEntry]) -> i64 {
    entries
        .iter()
        .find_map(|entry| match (&entry.key, &entry.value) {
            (key, StateValue::Int(value)) if key == "calls" => Some(*value),
            _ => None,
        })
        .expect("calls 状态")
}

#[test]
fn cold_init_has_exactly_one_visible_effect() {
    let mut engine = worker(5000);
    let artifact = engine
        .load(
            "local calls=0\nfunction init() calls=calls+1 return {calls=calls} end\nfunction step() return {},{} end",
            &LoadOptions::default(),
        )
        .expect("编译");
    let state = engine
        .init(&artifact, &config("cfg", 1))
        .expect("首次初始化");
    assert_eq!(calls(&state.entries), 1);
    engine.kill_run_process();
    let state = engine
        .init(&artifact, &config("cfg", 1))
        .expect("重启后初始化");
    assert_eq!(calls(&state.entries), 1);
}

#[test]
fn failed_candidate_init_keeps_last_successful_recovery_config() {
    let mut engine = worker(5000);
    let active = engine
        .load(
            r#"local calls=0
function init(config)
  assert(config.config_digest == "good" and config.generation == 7)
  calls=calls+1
  return {calls=calls}
end
function step(state,batch)
  state.calls=state.calls+1
  return {{key="calls",physical=state.calls}},{}
end"#,
            &LoadOptions::default(),
        )
        .expect("编译当前版");
    let state = engine
        .init(&active, &config("good", 7))
        .expect("初始化当前版");
    assert_eq!(calls(&state.entries), 1);
    let candidate = engine
        .load(
            "function init() error('candidate failed') end\nfunction step() return {},{} end",
            &LoadOptions::default(),
        )
        .expect("编译候选");
    let error = engine
        .init(&candidate, &config("bad", 8))
        .expect_err("候选初始化必须失败");
    assert_eq!(error.code(), Code::RuntimeError);
    engine.kill_run_process();
    let output = engine
        .step(&active, &state, &BatchIn::empty(1, 7, 1, 1))
        .expect("重启后必须按上次成功配置恢复");
    assert_eq!(calls(&output.state), 2);
}
