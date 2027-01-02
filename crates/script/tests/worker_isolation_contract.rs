//! 真实脚本工作进程的角色、切换、限额和意图发布约束。
#![allow(clippy::expect_used)]

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use openape_script::abi::limits;
use openape_script::host::{HostConfig, IntentGate, StepOutcome, SwapOutcome, WarmupPlan};
use openape_script::protocol::{Request, Response, decode_response, encode_request};
use openape_script::supervisor::{WorkerConfig, WorkerEngine, probe_roundtrip};
use openape_script::{
    ABI_VERSION, BatchIn, Code, Engine, InitConfig, Limits, LoadOptions, Phase, ScriptHost,
    SignalIn, SourceLocation, StateEntry, StateValue, wire,
};

fn worker_program() -> PathBuf {
    std::env::var_os("OPENAPE_TEST_WORKER")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_openape-script-worker")))
}

fn worker(watchdog_ms: u64) -> WorkerEngine {
    WorkerEngine::new(
        WorkerConfig::new(worker_program()).with_watchdog(Duration::from_millis(watchdog_ms)),
    )
}

fn init_config() -> InitConfig {
    InitConfig {
        config_digest: "cfg".to_owned(),
        generation: 0,
        fields: 0,
        limits: Limits::default(),
    }
}

fn host(stateful: bool) -> ScriptHost {
    ScriptHost::new(
        Box::new(worker(5000)),
        HostConfig {
            stateful,
            max_intents: 1,
            period_us: 0,
            ..HostConfig::default()
        },
        IntentGate::new(vec![(0, 1)]),
    )
}

fn counter(entries: &[StateEntry]) -> i64 {
    entries
        .iter()
        .find(|entry| entry.key == "n")
        .map(|entry| match &entry.value {
            StateValue::Int(value) => *value,
            _ => -1,
        })
        .unwrap_or(-1)
}

fn next_response(bytes: &mut Vec<u8>) -> Response {
    let payload = wire::take_frame(bytes).expect("取帧").expect("缺少回复");
    decode_response(&payload).expect("解码回复")
}

const COUNTER_SCRIPT: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "n", physical = state.n } }, {}
end
"#;

const ACTIONS: &str = r#"state_version=1
function init(c) return {n=0} end
function step(s,b)
 s.n=s.n+1
 local first={id=1,address=0,data="a"}
 if b.batch_no==1 then return {},{first,{id=2,address=1,data="x"}} end
 if b.batch_no==2 then return {},{{id=3,address=0,data="xx"}} end
 return {{key="n",physical=s.n}},{first}
end"#;

#[test]
fn probe_roundtrip_reports_initial_generation() {
    let out = probe_roundtrip(&worker_program()).expect("自检往返");
    assert!(
        out.state
            .iter()
            .any(|entry| entry.key == "generation" && entry.value == StateValue::Int(0))
    );
}

#[test]
fn whole_batch_denial_and_busy_preserve_the_last_approved_queue() {
    let mut host = host(false);
    host.load(ACTIONS, &LoadOptions::default()).expect("编译");
    host.init("cfg", 7, 0).expect("初始化");

    for expected in 1..=2 {
        host.submit(BatchIn::empty(expected, 7, 0, expected))
            .expect("提交");
        let outcomes = host.service();
        let [StepOutcome::Rejected { batch_no, error }] = outcomes.as_slice() else {
            panic!("越权应先于容量被拒：{outcomes:?}");
        };
        assert_eq!(*batch_no, expected);
        assert_eq!(
            (error.phase(), error.code(), error.batch_no()),
            (Phase::Host, Code::UnauthorizedIntent, Some(expected),)
        );
        assert_eq!(error.location(), Some(SourceLocation::new(3, 0, 0)));
        assert_eq!(
            (host.pending_intents(), counter(&host.state().entries)),
            (0, 0)
        );
        assert_eq!(
            (host.counters().rejected, host.counters().failed),
            (expected, expected)
        );
    }

    host.submit(BatchIn::empty(3, 7, 0, 3)).expect("提交");
    assert!(matches!(
        host.service().as_slice(),
        [StepOutcome::Committed { .. }]
    ));
    host.submit(BatchIn::empty(4, 7, 0, 4)).expect("提交");
    assert!(matches!(
        host.service().as_slice(),
        [StepOutcome::Busy { .. }]
    ));
    assert_eq!(
        (
            host.counters().rejected,
            host.counters().failed,
            host.counters().intents
        ),
        (3, 3, 1)
    );
    assert_eq!(counter(&host.state().entries), 1);

    let pending = host.take_intents();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        (
            pending[0].0,
            pending[0].1.address,
            pending[0].1.data.as_slice()
        ),
        (3, 0, &b"a"[..])
    );

    host.submit(BatchIn::empty(5, 7, 0, 5)).expect("提交");
    assert!(matches!(
        host.service().as_slice(),
        [StepOutcome::Committed { .. }]
    ));
    assert_eq!(counter(&host.state().entries), 2);
    assert_eq!(host.pending_intents(), 1);
    assert_eq!(
        (
            host.counters().rejected,
            host.counters().failed,
            host.counters().intents,
            host.counters().completed
        ),
        (3, 3, 2, 2)
    );
    assert_eq!(host.cross_ticks(), 2);
    assert!((host.cross_tick_ratio() - 1.0).abs() < f64::EPSILON);
    assert!(host.counters().balanced());
}

#[test]
fn warmup_uses_sixteen_local_batch_numbers_without_publication() {
    let mut host = host(true);
    host.load(COUNTER_SCRIPT, &LoadOptions::default())
        .expect("旧版");
    host.init("cfg", 0, 0).expect("旧版初始化");
    let candidate = host
        .compile(
            r#"function init() return {n=0} end
function step(s,b)
 s.n=s.n+1
 if b.batch_no~=s.n then error("unexpected batch") end
 return {},{{id=1,address=0,data="a"}}
end"#,
            &LoadOptions::default(),
        )
        .expect("候选");
    let plan = WarmupPlan {
        samples: vec![BatchIn::empty(90, 77, 0, 9); 16],
        max_step_us: None,
    };

    assert!(matches!(
        host.swap_with_warmup(candidate, "next", 0, true, &plan),
        SwapOutcome::Switched { generation: 1, .. }
    ));
    assert_eq!(host.warmup_step_us().len(), 16);
    assert_eq!(
        (
            host.pending_intents(),
            host.counters().intents,
            counter(&host.state().entries)
        ),
        (0, 0, 0)
    );
}

#[test]
fn real_worker_accepts_exact_source_limit_and_rejects_next_byte() {
    let mut engine = worker(5000);
    let mut source =
        String::from("function init() return {} end\nfunction step(s,b) return {{}},{{}} end\n");
    assert!(source.len() < limits::SOURCE_BYTES);
    source.push_str(&" ".repeat(limits::SOURCE_BYTES - source.len()));
    assert_eq!(source.len(), limits::SOURCE_BYTES);

    let compiled = engine
        .load(&source, &LoadOptions::default())
        .expect("恰好满额");
    assert_eq!(compiled.meta.abi, ABI_VERSION);

    source.push(' ');
    let error = engine
        .load(&source, &LoadOptions::default())
        .expect_err("超一字节");
    assert_eq!(
        (error.phase(), error.code()),
        (Phase::Load, Code::SourceTooLarge)
    );
}

#[test]
fn real_worker_preserves_one_based_signal_order_and_values() {
    let mut engine = worker(5000);
    let compiled = engine
        .load(
            r#"function init() return {} end
function step(s,b)
 return {{key=b.signals[1].key,physical=b.signals[2].physical+b.signals[1].raw}},{}
end
"#,
            &LoadOptions::default(),
        )
        .expect("编译");
    let state = engine.init(&compiled, &init_config()).expect("初始化");
    let mut batch = BatchIn::empty(1, 0, 0, 1);
    batch.signals = vec![
        SignalIn {
            key: "first".into(),
            raw: -2,
            physical: 21.,
        },
        SignalIn {
            key: "last".into(),
            raw: 8,
            physical: 3.5,
        },
    ];

    let out = engine.step(&compiled, &state, &batch).expect("信号");
    assert_eq!(out.outputs.len(), 1);
    assert_eq!(out.outputs[0].key, "first");
    assert!((out.outputs[0].physical - 1.5).abs() < f64::EPSILON);
}

#[test]
fn real_worker_accounts_restart_and_clears_process_on_shutdown() {
    let mut engine = worker(5000);
    assert_eq!((engine.crashes(), engine.restarts()), (0, 0));
    let compiled = engine
        .load(COUNTER_SCRIPT, &LoadOptions::default())
        .expect("编译");
    let state = engine.init(&compiled, &init_config()).expect("初始化");
    engine
        .step(&compiled, &state, &BatchIn::empty(1, 0, 0, 1))
        .expect("首拍");

    engine.kill_run_process();
    assert_eq!((engine.crashes(), engine.restarts()), (1, 0));
    engine
        .step(&compiled, &state, &BatchIn::empty(2, 0, 0, 2))
        .expect("重启后继续");
    assert_eq!((engine.crashes(), engine.restarts()), (1, 1));
    assert!(engine.run_process_id().is_some());

    engine.shutdown();
    assert_eq!(engine.run_process_id(), None);
}

#[test]
fn real_worker_reloads_switched_artifacts_on_step() {
    let mut engine = worker(5000);
    let a = engine
        .load(
            r#"function init() return {n=0} end
function step(s,b)
 s.n=s.n+1
 return {{key="a",physical=s.n}},{}
end
"#,
            &LoadOptions::default(),
        )
        .expect("A");
    let b = engine
        .load(
            r#"function init() return {n=0} end
function step(s,b)
 s.n=s.n+10
 return {{key="b",physical=s.n}},{}
end
"#,
            &LoadOptions::default(),
        )
        .expect("B");
    let state_a = engine.init(&a, &init_config()).expect("A 初始化");
    let state_b = engine.init(&b, &init_config()).expect("B 初始化");

    let out = engine
        .step(&b, &state_b, &BatchIn::empty(1, 0, 0, 1))
        .expect("B");
    assert_eq!(out.outputs[0].key, "b");
    assert_eq!(counter(&out.state), 10);

    let out = engine
        .step(&a, &state_a, &BatchIn::empty(2, 0, 0, 2))
        .expect("A");
    assert_eq!(out.outputs[0].key, "a");
    assert_eq!(counter(&out.state), 1);

    let out = engine
        .step(&b, &state_b, &BatchIn::empty(3, 0, 0, 3))
        .expect("B");
    assert_eq!(out.outputs[0].key, "b");
    assert_eq!(counter(&out.state), 10);
}

#[test]
fn real_worker_bytecode_only_errors_do_not_invent_source_locations() {
    let mut engine = worker(5000);
    let compiled = engine
        .load(
            "function init() return {n=0/0} end\nfunction step() return {},{} end",
            &LoadOptions::default(),
        )
        .expect("编译 init 非有限");
    let error = engine
        .init(&compiled, &init_config())
        .expect_err("拒绝 init 非有限值");
    assert_eq!((error.code(), error.location()), (Code::NonFinite, None));

    let compiled = engine
        .load(
            "function init() return {} end\nfunction step() return {{key='n',physical=0/0}},{{}} end",
            &LoadOptions::default(),
        )
        .expect("编译输出非有限");
    let state = engine.init(&compiled, &init_config()).expect("初始化");
    let error = engine
        .step(&compiled, &state, &BatchIn::empty(1, 0, 0, 1))
        .expect_err("拒绝输出非有限值");
    assert_eq!((error.code(), error.location()), (Code::NonFinite, None));
}

#[test]
fn real_worker_enforces_configured_budget_and_recovers_for_next_batch() {
    let mut engine = worker(5000);
    let compiled = engine
        .load(
            r#"function init() return {} end
function step(state, batch)
  local i = 0
  while batch.batch_no == 1 and i < 100000 do i = i + 1 end
  return {}, {}
end
"#,
            &LoadOptions::default(),
        )
        .expect("编译");
    let config = InitConfig {
        limits: Limits {
            step_instructions: 8_000,
            ..Limits::default()
        },
        ..init_config()
    };
    let state = engine.init(&compiled, &config).expect("初始化");
    let pid = engine.run_process_id().expect("运行进程");

    let error = engine
        .step(&compiled, &state, &BatchIn::empty(1, 0, 0, 1))
        .expect_err("有限循环必须在完成前耗尽预算");
    assert_eq!(
        (error.phase(), error.code(), error.batch_no()),
        (Phase::Step, Code::LimitsExceeded, Some(1))
    );
    let at = error.location().expect("预算耗尽的真实行");
    assert!((3..=4).contains(&at.line), "{error}");
    assert_eq!((at.column, at.length), (0, 0));

    let out = engine
        .step(&compiled, &state, &BatchIn::empty(2, 0, 0, 2))
        .expect("预算错误后继续服务");
    assert!(out.outputs.is_empty());
    assert_eq!(engine.run_process_id(), Some(pid));
}

#[test]
fn real_worker_roles_reject_out_of_role_requests_and_keep_the_pipe_synchronized() {
    for role in ["compile", "run", "unspecified"] {
        let denied = if role == "compile" {
            Request::Step {
                state: vec![],
                batch: vec![],
            }
        } else {
            Request::Load {
                options: vec![],
                source: String::new(),
            }
        };
        let mut requests = vec![
            Request::Hello {
                abi: ABI_VERSION + 1,
                engine: String::new(),
            },
            denied,
            Request::Hello {
                abi: ABI_VERSION,
                engine: String::new(),
            },
            Request::Shutdown,
        ];
        if role == "compile" {
            requests.insert(
                2,
                Request::Init {
                    meta: vec![],
                    bytecode: vec![],
                    config_digest: "cfg".into(),
                    generation: 1,
                    fields: 0,
                    limits: Limits::default(),
                },
            );
        }
        let mut input = Vec::new();
        for request in &requests {
            let payload = encode_request(request).expect("编码请求");
            input.extend_from_slice(&wire::frame(&payload));
        }

        let program = worker_program().canonicalize().expect("工作进程路径");
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("OPENAPE_SCRIPT_ROLE", role)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        let mut child = command.spawn().expect("启动工作进程");
        let mut stdin = child.stdin.take().expect("工作进程输入");
        stdin.write_all(&input).expect("写入请求");
        drop(stdin);
        let output = child.wait_with_output().expect("回收工作进程");
        assert!(
            output.status.success(),
            "角色 {role} 退出失败：{}",
            String::from_utf8_lossy(&output.stderr)
        );

        let mut bytes = output.stdout;
        assert!(matches!(
            next_response(&mut bytes),
            Response::Error(error)
                if error.phase() == Phase::Load && error.code() == Code::AbiUnknown
        ));
        if role == "compile" {
            assert!(matches!(
                next_response(&mut bytes),
                Response::Error(error)
                    if error.phase() == Phase::Step && error.code() == Code::NotCompiled
            ));
            assert!(matches!(
                next_response(&mut bytes),
                Response::Error(error)
                    if error.phase() == Phase::Init && error.code() == Code::Busy
            ));
        } else {
            assert!(matches!(
                next_response(&mut bytes),
                Response::Error(error)
                    if error.phase() == Phase::Load && error.code() == Code::Busy
            ));
        }
        assert!(matches!(
            next_response(&mut bytes),
            Response::Welcome { abi, .. } if abi == ABI_VERSION
        ));
        assert!(matches!(next_response(&mut bytes), Response::Bye));
        assert!(bytes.is_empty(), "角色 {role} 多出回复");
    }
}
