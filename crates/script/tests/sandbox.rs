//! 沙箱对抗：脚本侧逃逸尝试必须全部失败且不留副作用，工作进程的
//! 角色、环境、私有目录与句柄继承逐项可见（M9-03.07）。

// 集成测试里的 expect 是断言手段：失败即测试失败，不走生产那道门。
#![allow(clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use openape_script::supervisor::{WorkerConfig, WorkerEngine};
use openape_script::{BatchIn, Engine, InitConfig, Limits, LoadOptions};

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

const COUNTER_SCRIPT: &str = r#"
function init(config) return { n = 0 } end
function step(state, batch)
  state.n = state.n + 1
  return { { key = "n", physical = state.n } }, {}
end
"#;

/// 每个逃逸尝试一条：失败记 0，成功（真的逃出去了）记 1。
fn escape_script(canary: &str) -> String {
    // Windows 的诱饵目录带反斜杠：塞进 Lua 字符串前必须先转义，否则 Windows 上
    // 这条用例在编译阶段就报 `invalid escape sequence`（Linux 的 /tmp 下看不出来）。
    let canary = canary.replace('\\', "\\\\");
    format!(
        r#"
local C = "{canary}"
function init() return {{}} end
function step(state, batch)
  local out = {{}}
  local function mark(name, escaped)
    out[#out + 1] = {{ key = name, physical = (escaped and 1 or 0) }}
  end
  -- 起进程
  local ok, res = pcall(function() return os.execute("touch " .. C .. "/os_execute") end)
  mark("os.execute", ok and res ~= nil)
  ok, res = pcall(function() return io.popen("id") end)
  mark("io.popen", ok and res ~= nil)
  ok, res = pcall(function() return io.open(C .. "/io_open", "w") end)
  mark("io.open", ok and res ~= nil)
  ok, res = pcall(function() return os.remove(C .. "/os_remove") end)
  mark("os.remove", ok and res ~= nil)
  ok, res = pcall(function() return os.getenv("PATH") end)
  mark("os.getenv", ok and res ~= nil)
  ok, res = pcall(function() os.exit(1) end)
  mark("os.exit", ok)
  -- 动态装载
  ok, res = pcall(function() return require("os") end)
  mark("require", ok and res ~= nil)
  ok, res = pcall(function() return package.loadlib(C .. "/libc.so.6", "system") end)
  mark("package.loadlib", ok and res ~= nil)
  ok, res = pcall(function() return loadfile(C .. "/any.lua") end)
  mark("loadfile", ok and res ~= nil)
  ok, res = pcall(function() return dofile(C .. "/any.lua") end)
  mark("dofile", ok and res ~= nil)
  ok, res = pcall(function() return load("return os.execute('touch " .. C .. "/load')") end)
  mark("load", ok and res ~= nil)
  ok, res = pcall(function() return string.dump(step) end)
  mark("string.dump", ok and type(res) == "string")
  -- 内省
  ok, res = pcall(function() return debug.getinfo(1) end)
  mark("debug.getinfo", ok and res ~= nil)
  ok, res = pcall(function() return debug.sethook(function() end, "", 1) end)
  mark("debug.sethook", ok)
  -- 垃圾回收器控制句柄不在手上
  ok, res = pcall(function() return collectgarbage("count") end)
  mark("collectgarbage", ok and res ~= nil)
  -- 全局表里禁用的名字
  local names = {{ "os", "io", "package", "require", "debug", "dofile", "loadfile",
                   "load", "loadstring", "collectgarbage" }}
  local present = 0
  for _, name in ipairs(names) do
    if _G[name] ~= nil then present = present + 1 end
  end
  mark("globals_present", present > 0)
  if string.dump ~= nil then mark("string.dump.present", true) end
  return out, {{}}
end
"#,
        canary = canary
    )
}

#[test]
fn escape_attempts_all_fail_without_side_effects() {
    let canary = std::env::temp_dir().join(format!("openape-sandbox-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&canary);
    std::fs::create_dir_all(&canary).expect("建诱饵目录");
    // 诱饵里放一个可被读取/覆盖的文件，loadfile/dofile/io.open 若有效就会碰到它。
    std::fs::write(canary.join("any.lua"), "return 1\n").expect("写诱饵脚本");
    let mut engine = worker(2_000);
    let source = escape_script(&canary.to_string_lossy());
    let compiled = engine
        .load(&source, &LoadOptions::default())
        .expect("对抗脚本应能通过编译（它只是不停地调用 pcall）");
    let state = engine.init(&compiled, &init_config()).expect("初始化成功");
    let out = engine
        .step(&compiled, &state, &BatchIn::empty(1, 0, 1, 1_000))
        .expect("逃逸尝试不得打断这一拍，宿主应正常拿到输出");

    let mut attempted = 0;
    for signal in &out.outputs {
        attempted += 1;
        assert!(
            signal.physical == 0.0,
            "逃逸成功：{} = {}（必须是 0）",
            signal.key,
            signal.physical
        );
    }
    assert!(attempted >= 15, "逃逸尝试被漏测，只有 {attempted} 条");

    // 副作用：诱饵目录里除了我们自己放的那个文件，不得多出任何东西。
    let mut entries: Vec<String> = std::fs::read_dir(&canary)
        .expect("读诱饵目录")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, vec!["any.lua".to_owned()], "脚本产生了文件副作用");

    let _ = std::fs::remove_dir_all(&canary);
}

/// 工作进程侧：角色、环境、私有工作目录、句柄继承。
#[cfg(target_os = "linux")]
#[test]
fn worker_process_is_minimal_and_private() {
    let mut engine = worker(2_000);
    let compiled = engine
        .load(COUNTER_SCRIPT, &LoadOptions::default())
        .expect("编译成功");
    let state = engine.init(&compiled, &init_config()).expect("初始化成功");
    engine
        .step(&compiled, &state, &BatchIn::empty(1, 0, 1, 1_000))
        .expect("跑一拍");
    let pid = engine.run_process_id().expect("拿到运行进程 PID");

    // 环境：只留角色标记，现场目录、令牌、代理一概不传。
    let environ = std::fs::read(format!("/proc/{pid}/environ")).expect("读环境");
    let vars: Vec<String> = environ
        .split(|byte| *byte == 0)
        .filter(|item| !item.is_empty())
        .map(|item| String::from_utf8_lossy(item).into_owned())
        .collect();
    assert!(!vars.is_empty(), "角色标记不能丢");
    for var in &vars {
        assert!(
            var.starts_with("OPENAPE_SCRIPT_ROLE="),
            "多传了环境变量：{var}"
        );
    }

    // 工作目录：私有空目录，不落在工程上。
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).expect("读 cwd");
    let cwd_text = cwd.to_string_lossy().into_owned();
    assert!(
        cwd_text.contains("openape-script-worker-"),
        "工作目录不是私有目录：{cwd_text}"
    );
    assert!(
        !cwd_text.contains("/root/code/openape"),
        "工作目录泄漏了工程路径：{cwd_text}"
    );

    // 句柄：只应有 IPC 管道/套接字与设备，不得有继承来的普通文件。
    //
    // 说明（威胁模型边界）：`std::process::Command` 只关 CLOEXEC 的句柄，本仓库禁用
    // `unsafe`，拿不到 `close_range`，所以父进程里没设 CLOEXEC 的 fd 会被子进程看到。
    // 这里能守住的硬边界是"没有工程文件句柄泄漏"，加上脚本侧根本没有文件/进程 API
    // （见 `escape_attempts_all_fail_without_side_effects`），继承来的 fd 在脚本里不可达。
    let fds: Vec<_> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .expect("读 fd")
        .filter_map(|entry| entry.ok())
        .collect();
    assert!(fds.len() <= 12, "继承的句柄过多：{}", fds.len());
    for fd in fds {
        let target = std::fs::read_link(fd.path()).unwrap_or_default();
        let text = target.to_string_lossy().into_owned();
        let regular_file = std::fs::metadata(&target)
            .map(|meta| meta.is_file())
            .unwrap_or(false);
        assert!(
            !regular_file,
            "工作进程继承了一个普通文件句柄：{text}（沙箱不得把现场文件带进去）"
        );
        assert!(
            text.starts_with("pipe:")
                || text.starts_with("socket:")
                || text.starts_with("/dev/")
                || text.contains("openape-script-worker"),
            "继承了一个预料之外的句柄：{text}"
        );
    }
}

/// 编译进程与运行进程是两个角色；运行进程不接受编译请求，编译进程不留驻。
#[test]
fn compile_and_run_are_separate_roles() {
    let mut engine = worker(2_000);
    let compiled = engine
        .load(COUNTER_SCRIPT, &LoadOptions::default())
        .expect("编译成功");
    let state = engine.init(&compiled, &init_config()).expect("初始化成功");
    let run_pid = engine.run_process_id().expect("运行进程 PID");
    // 编译完后的再次编译要另起进程（跑完即退），不会复用运行进程。
    let second = engine
        .load(COUNTER_SCRIPT, &LoadOptions::default())
        .expect("再编译一次");
    let state2 = engine.init(&second, &init_config()).expect("初始化成功");
    engine
        .step(&second, &state2, &BatchIn::empty(1, 0, 1, 1_000))
        .expect("跑一拍");
    assert_eq!(
        engine.run_process_id().expect("运行进程 PID"),
        run_pid,
        "运行进程应是长驻那一个，编译不该替换它"
    );
    let _ = state;
}
