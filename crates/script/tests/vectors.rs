//! 共用适配向量、改错实现识别与线格式负例（M9-03.03 / 03.05）。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

use openape_cal_core::ByteOrder;
use openape_cal_core::adapter::fields::FieldSpecInput;
use openape_script::engine::lua::LuaEngine;
use openape_script::host::{HostConfig, IntentGate, StepOutcome};
use openape_script::rustref::RustMapping;
use openape_script::{
    BatchIn, Code, Engine, Limits, LoadOptions, ScriptError, ScriptHost, StateSnapshot, StateValue,
    TxIntent, vectors, wire,
};

fn run_vectors(script: &str) -> Vec<(String, Vec<StepOutcome>)> {
    let mut host = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig::default(),
        openape_script::host::vector_gate(),
    );
    host.load(script, &LoadOptions::default())
        .expect("编译失败");
    host.init("cfg-digest", 0, 0).expect("初始化失败");
    let mut results = Vec::new();
    for (index, case) in vectors::cases().into_iter().enumerate() {
        let batch = vectors::batch_of(&case, index as u64 + 1, 0, 1);
        host.submit(batch).expect("入队失败");
        results.push((case.name.to_owned(), host.service()));
    }
    results
}

fn output_map(out: &openape_script::BatchOut) -> Vec<(String, f64)> {
    let mut map: Vec<(String, f64)> = out
        .outputs
        .iter()
        .map(|signal| (signal.key.clone(), signal.physical))
        .collect();
    map.sort_by(|a, b| a.0.cmp(&b.0));
    map
}

fn state_value(state: &StateSnapshot, key: &str) -> Option<f64> {
    state
        .entries
        .iter()
        .find(|entry| entry.key == key)
        .map(|entry| match &entry.value {
            StateValue::Int(value) => *value as f64,
            StateValue::Float(value) => *value,
            StateValue::Text(_) => f64::NAN,
        })
}

#[test]
fn lua_engine_matches_shared_vectors() {
    let mut host = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig::default(),
        openape_script::host::vector_gate(),
    );
    host.load(vectors::VECTOR_SCRIPT, &LoadOptions::default())
        .expect("编译失败");
    host.init("cfg-digest", 0, 0).expect("初始化失败");
    for (index, case) in vectors::cases().into_iter().enumerate() {
        let batch = vectors::batch_of(&case, index as u64 + 1, 0, 1);
        let before = host.state().clone();
        host.submit(batch).expect("入队失败");
        let outcomes = host.service();
        match (&case.expect_error, outcomes.as_slice()) {
            (Some(fragment), [StepOutcome::Rejected { error, .. }]) => {
                assert!(
                    error.message().contains(fragment),
                    "{} 的错误文案缺少 {fragment}：{error}",
                    case.name
                );
                assert_eq!(error.code(), Code::RuntimeError, "{}", case.name);
                assert_eq!(
                    host.state(),
                    &before,
                    "{} 失败后不得提交候选状态",
                    case.name
                );
            }
            (None, [StepOutcome::Committed { out, .. }]) => {
                let mut expected: Vec<(String, f64)> = case
                    .expected_outputs
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), *value))
                    .collect();
                expected.sort_by(|a, b| a.0.cmp(&b.0));
                let actual = output_map(out);
                assert_eq!(
                    actual.len(),
                    expected.len(),
                    "{} 输出条数不符：{actual:?}",
                    case.name
                );
                for ((key_a, value_a), (key_e, value_e)) in actual.iter().zip(expected.iter()) {
                    assert_eq!(key_a, key_e, "{} 输出键不符", case.name);
                    assert!(
                        (value_a - value_e).abs() < 1e-9,
                        "{} 输出 {key_a} 期望 {value_e} 实测 {value_a}",
                        case.name
                    );
                }
                for (key, value) in &case.expected_state {
                    let actual = state_value(host.state(), key).unwrap_or(f64::NAN);
                    assert!(
                        (actual - value).abs() < 1e-9,
                        "{} 状态 {key} 期望 {value} 实测 {actual}",
                        case.name
                    );
                }
                let intents = host.take_intents();
                assert_eq!(
                    intents.len(),
                    case.expected_intents,
                    "{} 意图条数不符",
                    case.name
                );
            }
            (_, other) => panic!("{} 结果不符预期：{other:?}", case.name),
        }
    }
    assert!(
        host.counters().balanced(),
        "计数未对平：{:?}",
        host.counters()
    );
}

/// 拿一份脚本跑全部用例，返回与期望对不上的用例名。
fn divergences(script: &str) -> Vec<String> {
    let mut diffs = Vec::new();
    for (name, outcomes) in run_vectors(script) {
        let case = vectors::cases()
            .into_iter()
            .find(|case| case.name == name)
            .expect("用例存在");
        match (&case.expect_error, outcomes.first()) {
            (Some(fragment), Some(StepOutcome::Rejected { error, .. })) => {
                if !error.message().contains(fragment) {
                    diffs.push(name);
                }
            }
            (None, Some(StepOutcome::Committed { out, .. })) => {
                let mut expected: Vec<(String, f64)> = case
                    .expected_outputs
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), *value))
                    .collect();
                expected.sort_by(|a, b| a.0.cmp(&b.0));
                let actual = output_map(out);
                let mismatch = actual.len() != expected.len()
                    || actual.iter().zip(expected.iter()).any(
                        |((key_a, value_a), (key_e, value_e))| {
                            key_a != key_e || (value_a - value_e).abs() > 1e-9
                        },
                    );
                if mismatch {
                    diffs.push(name);
                }
            }
            _ => diffs.push(name),
        }
    }
    diffs
}

#[test]
fn real_script_has_no_divergences() {
    assert!(divergences(vectors::VECTOR_SCRIPT).is_empty());
}

#[test]
fn deliberately_wrong_endian_is_detected() {
    let diffs = divergences(&vectors::script_with_mutation("endian"));
    assert!(
        diffs.iter().any(|name| name.starts_with("big_16bit")),
        "改错端序必须在大端用例上暴露：{diffs:?}"
    );
}

#[test]
fn deliberately_wrong_mux_is_detected() {
    let diffs = divergences(&vectors::script_with_mutation("mux"));
    assert!(
        diffs.iter().any(|name| name == "mux_hit"),
        "改错复用条件必须在命中用例上暴露：{diffs:?}"
    );
    assert!(
        diffs.iter().any(|name| name.starts_with("mux_miss")),
        "改错复用条件必须在未命中用例上暴露：{diffs:?}"
    );
}

#[test]
fn mux_emitting_without_selector_is_detected() {
    // 验证者报的覆盖空洞：把"选择器缺失时也出值"写错，旧向量抓不到。
    let diffs = divergences(&vectors::script_with_mutation("mux_missing"));
    assert!(
        diffs
            .iter()
            .any(|name| name == "mux_selector_missing_no_output"),
        "选择器缺失仍出值必须在缺失用例上暴露：{diffs:?}"
    );
}

#[test]
fn mux_comparing_physical_value_is_detected() {
    // 选择器带非 1 缩放/偏置后，"拿物理值比选择器"的错法必须被打出来。
    let diffs = divergences(&vectors::script_with_mutation("mux_physical"));
    assert!(
        diffs
            .iter()
            .any(|name| name == "mux_selector_raw_not_physical"),
        "按物理值比选择器必须在原值命中用例上暴露：{diffs:?}"
    );
    assert!(
        diffs
            .iter()
            .any(|name| name == "mux_selector_physical_collision"),
        "按物理值比选择器必须在物理值撞车用例上暴露：{diffs:?}"
    );
}

#[test]
fn rust_reference_agrees_with_hand_vectors() {
    // 独立对照：cal-core 的位提取必须给出同一组手算值。
    let mapping = RustMapping::new(vec![
        FieldSpecInput {
            id: "rpm".into(),
            can_id: 0x123,
            extended: false,
            frame_len: 2,
            start_bit: 0,
            width: 16,
            endian: ByteOrder::Little,
            signed: false,
            scale: Some(0.5),
            offset: Some(3.0),
            mux_id: None,
            mux_value: None,
        },
        FieldSpecInput {
            id: "rpm_be".into(),
            can_id: 0x124,
            extended: false,
            frame_len: 2,
            start_bit: 7,
            width: 16,
            endian: ByteOrder::Big,
            signed: false,
            scale: Some(0.5),
            offset: Some(3.0),
            mux_id: None,
            mux_value: None,
        },
        FieldSpecInput {
            id: "torque_raw".into(),
            can_id: 0x125,
            extended: false,
            frame_len: 2,
            start_bit: 0,
            width: 16,
            endian: ByteOrder::Little,
            signed: true,
            scale: Some(1.0),
            offset: Some(0.0),
            mux_id: None,
            mux_value: None,
        },
        FieldSpecInput {
            id: "unaligned".into(),
            can_id: 0x126,
            extended: false,
            frame_len: 2,
            start_bit: 4,
            width: 12,
            endian: ByteOrder::Little,
            signed: false,
            scale: Some(1.0),
            offset: Some(0.0),
            mux_id: None,
            mux_value: None,
        },
    ])
    .expect("映射校验失败");
    let rpm = mapping.decode(0x123, false, &[0x34, 0x12]).expect("解帧");
    assert!((rpm[0].1 - 2333.0).abs() < 1e-9);
    let rpm_be = mapping.decode(0x124, false, &[0x12, 0x34]).expect("解帧");
    assert!((rpm_be[0].1 - 2333.0).abs() < 1e-9);
    let torque = mapping.decode(0x125, false, &[0xFE, 0xFF]).expect("解帧");
    assert!((torque[0].1 + 2.0).abs() < 1e-9);
    let unaligned = mapping.decode(0x126, false, &[0xA0, 0xCD]).expect("解帧");
    assert!((unaligned[0].1 - 3290.0).abs() < 1e-9);
}

#[test]
fn escalation_intent_is_rejected_without_commit() {
    let mut host = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig::default(),
        IntentGate::new(vectors::allowed_intents()),
    );
    host.load(vectors::ESCALATION_SCRIPT, &LoadOptions::default())
        .expect("编译失败");
    host.init("cfg", 0, 0).expect("初始化失败");
    let before = host.state().clone();
    host.submit(BatchIn::empty(1, 0, 1, 1_000))
        .expect("入队失败");
    let outcomes = host.service();
    match &outcomes[0] {
        StepOutcome::Rejected { error, .. } => {
            assert_eq!(error.code(), Code::UnauthorizedIntent);
            assert!(error.next_step().contains("可写"));
        }
        other => panic!("越权意图必须被拒：{other:?}"),
    }
    assert_eq!(host.pending_intents(), 0, "被拒的意图不得入队");
    assert_eq!(host.state(), &before, "被拒时不得提交状态");
}

#[test]
fn batch_order_and_generation_are_enforced() {
    let mut host = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig::default(),
        openape_script::host::vector_gate(),
    );
    host.load(vectors::VECTOR_SCRIPT, &LoadOptions::default())
        .expect("编译失败");
    host.init("cfg", 7, 0).expect("初始化失败");
    // 代次不符：整批拒收。
    let error = host
        .submit(BatchIn::empty(1, 6, 1, 1_000))
        .expect_err("代次不符必须拒收");
    assert_eq!(error.code(), Code::StaleGeneration);
    // 正常一批。
    host.submit(BatchIn::empty(1, 7, 1, 1_000)).expect("入队");
    let _ = host.service();
    // 重放同一批号：拒收，禁止重放。
    let error = host
        .submit(BatchIn::empty(1, 7, 1, 1_000))
        .expect_err("重放必须拒收");
    assert_eq!(error.code(), Code::BadBatchNo);
    // 建链代次回退：拒收。
    let mut stale = BatchIn::empty(2, 7, 1, 2_000);
    host.set_epoch(2);
    stale.epoch = 1;
    let error = host.submit(stale).expect_err("建链代次回退必须拒收");
    assert_eq!(error.code(), Code::StaleGeneration);
}

#[test]
fn wire_roundtrip_and_rejections() {
    let batch = vectors::batch_of(&vectors::cases()[6], 3, 1, 2);
    let encoded = wire::encode_batch(&batch).expect("编码");
    let decoded = wire::decode_batch(&encoded).expect("解码");
    assert_eq!(batch, decoded);

    let out = openape_script::BatchOut {
        outputs: vec![openape_script::SignalOut {
            key: "rpm".into(),
            physical: 1.5,
        }],
        state: vec![openape_script::StateEntry {
            key: "n".into(),
            value: StateValue::Int(7),
        }],
        intents: vec![TxIntent {
            id: 1,
            address: 0x2000,
            data: vec![1, 2],
        }],
    };
    let bytes = wire::encode_out(&out).expect("编码输出");
    assert_eq!(wire::decode_out(&bytes).expect("解码输出"), out);

    // 非有限浮点：编码阶段即拒。
    let bad = openape_script::SignalOut {
        key: "rpm".into(),
        physical: f64::NAN,
    };
    let error = wire::encode_out(&openape_script::BatchOut {
        outputs: vec![bad],
        state: vec![],
        intents: vec![],
    })
    .expect_err("NaN 必须拒收");
    assert_eq!(error.code(), Code::OutOfRange);

    // 尾随字节：整条拒收。
    let mut trailing = bytes.clone();
    trailing.push(0);
    let error = wire::decode_out(&trailing).expect_err("尾随字节必须拒收");
    assert_eq!(error.code(), Code::OutOfRange);

    // 长度前缀超过上限：先验长度再分配，不按声明值分配。
    let mut overlong = Vec::new();
    overlong.extend_from_slice(&(u32::MAX).to_le_bytes());
    overlong.extend_from_slice(&[0u8; 4]);
    let error = wire::take_frame(&mut overlong).expect_err("超长帧必须拒收");
    assert_eq!(error.code(), Code::OutOfRange);

    // 重复输出键：整批拒绝。
    let mut duplicate = wire::Writer::new();
    duplicate.u32(2);
    duplicate.text("rpm", 64).expect("key");
    duplicate.f64(1.0).expect("value");
    duplicate.text("rpm", 64).expect("key");
    duplicate.f64(2.0).expect("value");
    duplicate.u32(0);
    duplicate.u32(0);
    let error = wire::decode_out(&duplicate.into_vec()).expect_err("重复键必须拒收");
    assert_eq!(error.code(), Code::DuplicateKey);

    // 未知 ABI：整批拒绝。
    let mut engine = LuaEngine::new();
    let error = engine
        .load(
            "function init() return {} end\nfunction step() return {}, {} end",
            &LoadOptions {
                abi: 99,
                ..LoadOptions::default()
            },
        )
        .expect_err("未知 ABI 必须拒收");
    assert_eq!(error.code(), Code::AbiUnknown);
    assert_eq!(error.phase(), openape_script::Phase::Load);
}

#[test]
fn compile_error_carries_phase_code_and_location() {
    let mut engine = LuaEngine::new();
    let error = engine
        .load(
            "function init()\n  return {\nend\n",
            &LoadOptions::default(),
        )
        .expect_err("语法错误必须报错");
    assert_eq!(error.phase(), openape_script::Phase::Compile);
    assert_eq!(error.code(), Code::SyntaxError);
    assert!(error.location().is_some(), "必须给出源位置：{error}");
    assert!(error.next_step().contains("location"));
    // 诊断转故障仍可读。
    let fault = error.fault();
    assert_eq!(fault.context("script_code"), Some("syntax_error"));
}

#[test]
fn missing_entry_is_reported_at_compile_time() {
    let mut engine = LuaEngine::new();
    let error = engine
        .load("function init() return {} end\n", &LoadOptions::default())
        .expect_err("缺 step 入口");
    assert_eq!(error.code(), Code::MissingEntry);
    assert!(error.message().contains("step"));
}

#[test]
fn snapshot_and_options_roundtrip() {
    let snapshot = StateSnapshot {
        version: 3,
        entries: vec![
            openape_script::StateEntry {
                key: "a".into(),
                value: StateValue::Int(-5),
            },
            openape_script::StateEntry {
                key: "b".into(),
                value: StateValue::Float(0.5),
            },
            openape_script::StateEntry {
                key: "c".into(),
                value: StateValue::Text("x".into()),
            },
        ],
    };
    let bytes = wire::encode_state(&snapshot).expect("编码状态");
    assert_eq!(wire::decode_state(&bytes).expect("解码状态"), snapshot);
    // 固定协议字节，避免编解码同时改动时往返测试漏报。
    let entries = b"\x03\0\0\0\x01\0\0\0a\x01\xfb\xff\xff\xff\xff\xff\xff\xff\
                    \x01\0\0\0b\x02\0\0\0\0\0\0\xe0\x3f\
                    \x01\0\0\0c\x03\x01\0\0\0x";
    assert_eq!(bytes, [3u32.to_le_bytes().as_slice(), entries].concat());
    let out = openape_script::BatchOut::with_state(snapshot.entries);
    let zero = [0u8; 4];
    assert_eq!(
        wire::encode_out(&out).expect("编码候选状态"),
        [zero.as_slice(), entries, &zero].concat()
    );
    let options = LoadOptions {
        abi: 1,
        entry: "main".into(),
        limits: Limits::default(),
    };
    let encoded = wire::encode_options(&options).expect("编码选项");
    assert_eq!(wire::decode_options(&encoded).expect("解码选项"), options);
    // 超过状态字节上限：整条拒收。
    let huge = StateSnapshot {
        version: 1,
        entries: (0..300)
            .map(|i| openape_script::StateEntry {
                key: format!("k{i}"),
                value: StateValue::Text("x".repeat(250)),
            })
            .collect(),
    };
    let error = wire::encode_state(&huge).expect_err("超长状态必须拒收");
    assert_eq!(error.code(), Code::StateTooLarge);
    let _ = openape_script::InitConfig {
        config_digest: "d".into(),
        generation: 0,
        fields: 0,
        limits: Limits::default(),
    };
}

#[test]
fn busy_error_uses_stable_code_and_default_advice() {
    let busy = ScriptError::new(openape_script::Phase::Host, Code::Busy, "忙");
    assert_eq!(busy.code().as_str(), "busy");
    assert_eq!(busy.next_step(), "等未决事务收尾后再切换");
}

#[test]
fn fixture_reference_script_matches_vectors() {
    // 夹具里的参考脚本与 vectors.rs 的向量脚本必须逐字一致，否则任务集与
    // 向量库会各说各话。
    let fixture = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/script-tasks/adapter-reference.lua"),
    )
    .expect("读夹具");
    assert_eq!(fixture.trim(), vectors::VECTOR_SCRIPT.trim());
}

#[test]
fn state_budget_counts_key_and_utf8_bytes_in_both_encoders() {
    use openape_script::abi::limits;
    use openape_script::{BatchOut, Phase, StateEntry};

    // 256 项，每项 3 字节键和 253 字节值。再加 1 字节仍符合单项限制。
    let mut state = StateSnapshot {
        version: 1,
        entries: (0..limits::STATE_ENTRIES)
            .map(|i| StateEntry {
                key: format!("{i:03}"),
                value: StateValue::Text("测".repeat(84) + "x"),
            })
            .collect(),
    };
    let mut bytes = wire::encode_state(&state).expect("恰好 64 KiB");
    assert_eq!(wire::decode_state(&bytes).expect("解码满额状态"), state);
    // 版本、条目数之后是首键的长度前缀。拉长首键，保留合法的后续字段。
    bytes[8..12].copy_from_slice(&4u32.to_le_bytes());
    bytes.insert(12, b'x');
    let error = wire::decode_state(&bytes).expect_err("解码时也要拒绝超预算状态");
    assert_eq!(
        (error.phase(), error.code()),
        (Phase::Step, Code::StateTooLarge)
    );

    let out = BatchOut::with_state(state.entries.clone());
    let bytes = wire::encode_out(&out).expect("满额候选状态");
    assert_eq!(wire::decode_out(&bytes).expect("解码满额输出"), out);

    state.entries[0].key.push('x');
    for result in [
        wire::encode_state(&state),
        wire::encode_out(&BatchOut::with_state(state.entries)),
    ] {
        let error = result.expect_err("超过总预算 1 字节");
        assert_eq!(
            (error.phase(), error.code()),
            (Phase::Step, Code::StateTooLarge)
        );
    }
}
