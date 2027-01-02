---
type: architecture
status: active
summary: "M9-03 现场脚本扩展：六候选实测选型、宿主接口 v1、受限工作进程隔离、制品缓存与原子热替换、转接开发辅助工具与三档基准证据"
updated: 2027-01-01
---

# 现场脚本扩展

本文是 M9-03 的**证据与实现说明**：为什么选这个后端、宿主接口长什么样、隔离与
热替换怎么落地、三档基准的原始数据。决策本身记在 [decisions.md](decisions.md#d-38-现场脚本采用内嵌-lua-542026-12-26)（D-38），
需求与边界见 [requirements.md](requirements.md)。本文不复述 `session` / `config_tx`
（M9-02）与统一适配模型（M9-01）的内容，链接回指。

## 一、候选实测（M9-03.06 / 03.16）

六项按同一口径逐项核：版本、许可与分发、Rust 嵌入、双端离线构建运行、禁用宿主
逃逸接口、可终止性。**每个通过硬门的候选都做了同一 ABI 的最小样例**（源码在
`spikes/script/`，各自独立 target 目录，因为 `mlua-sys` 一次只允许开一种引擎
feature）。

测量环境：WSL2 Ubuntu 24.04，Linux 6.18.33.2-microsoft-standard-WSL2，
AMD Ryzen 5 9600X（4 个逻辑处理器），rustc 1.100.1，`--release`。

### 版本与硬门

| 候选 | 版本 | 许可 | 宿主逃逸接口 | 可终止性 | 64 位整数全幅 | 硬门结论 |
|---|---|---|---|---|---|---|
| LuaJIT | mlua 0.12.3 + luajit-src 210.7.5+63c8f1a | MIT | FFI 库随 LuaJIT 存在，需在沙箱里挡掉 | 计数钩子可抢占（实测 10 次钩子内中断 `while true do end`） | **否**（数字只有 double） | 淘汰（64 位） |
| Luau | mlua 0.12.3 + luau0-src 0.24.1+luau748 | MIT | 无 FFI；`lua_callbacks.interrupt` 可抢 | 中断回调"最终必被调用"，另有 `InterruptHandle` 可跨线程武装 | **否** | 淘汰（64 位） |
| Lua + Pallene | 无 Rust 嵌入（crates.io 检索 `pallene` 零命中）；脚本须经 `pallene` + C 编译器现场编译 | MIT（pallene-lang/pallene） | 产物是本地机器码，无引擎级沙箱 | **不行**（原生码不受指令计数钩子约束） | 是（Lua 5.4） | **硬门淘汰**（工具链代价，见下） |
| Wasm Component + AI 前端 | wasmtime 52.0.1 + cranelift | Apache-2.0 WITH LLVM-exception | 线性内存边界，进程内沙箱最强 | fuel / epoch 均可 | 是 | 通过（但见下） |
| 自建 DSL + Core Wasm AOT | 同 Wasm | — | 同 Wasm | 同 Wasm | 是 | 通过（但见下） |
| Rhai | 1.27.0 | MIT / Apache-2.0 | 纯 Rust，无外部接口 | `set_max_operations` 精确界步 | 是（i64） | 通过 |
| **Lua 5.4** | **mlua 0.12.3 + lua-src 551.1.1** | **MIT** | 只装 `STRING\|MATH\|TABLE`，`load/loadfile/dofile/string.dump` 置空 | 每 N 条指令一次计数钩子，到顶报错 | **是** | **选定** |

淘汰依据都是可复现的最小样例：

- **Pallene（2026-12-26 补量化实测，不再只说"包里没工具链"）**：本机 `pallene` /
  `luarocks` / `clang` / `tcc` 全部不在路径上（`command -v` 皆空），crates.io 检索
  `pallene` 得 **0 个 crate**（没有 Rust 嵌入绑定，要接就得自己写 FFI 或进程桥）。
  若改成"把 C 工具链随包固化"，代价实测如下：
  - Linux（Ubuntu 24.04 / x86_64）`gcc` 依赖闭包 = **39 包 / 178 MiB**
    （`apt-cache depends --recurse --no-recommends --no-suggests --no-conflicts
    gcc` 取包集，再逐包求和 `dpkg-query -W -f='${Installed-Size}'`）；
  - Windows 侧 `gcc-mingw-w64-x86-64` 同法 = **20 包 / 581 MiB**（MSVC Build Tools
    更大，本机没装，不写没测过的数字）；
  - 冷编译地板：5 行 C 文件 `gcc -O2 -shared -fPIC` 冷编译 5 次 = **183.5 / 187.4 /
    188.7 / 189.5 / 215.9 ms**（Ryzen 5 9600X），Pallene 的"C 编译"阶段最少这么多，
    而且必须在现场机上跑（每次加载脚本都要）；
  - 沙箱损失：Pallene 产物是本地共享库，Lua VM 的**指令计数钩子**与**分配器内存
    上限**都作用不到它——03.07 靠这两条拿到的"每拍可终止 + 内存封顶"直接失效，
    只剩进程级看门狗；本仓沙箱把 `package.loadlib` 置空，正是为了堵这条路；
  - 体量对照：现发布包的 `openaped` 14.0 MB、`openaped.exe` 24.3 MB；为一个候选固化
    178–581 MiB 工具链等于把包体放大 10–25 倍，还要每个目标架构各带一份。
  三条叠加（必须随包背工具链、终止性退回进程级、包体涨一个量级）与 M9-03
  "随包内置编译/运行、不依赖现场工具链、可终止性"硬门直接冲突，故淘汰，
  不进入同一 ABI 最小样例。
- **LuaJIT 与 Luau**：实测 `9007199254740993 % 2 == 1` 一行在两者都返回 `false`
  （64 位原值在 double 里丢精度），Lua 5.4 返回 `true`。宿主接口 v1 要求 `raw`
  保留 64 位全幅（`cal-core` 的 `RawBits` 就是这么定的），这两个候选过不了正确性
  硬门——转字符串或拆高低字都要每拍多一次编解码，属于"为凑合改语义"。
- **Wasm 与自建 DSL**：性能最强（见下表），但要**自己造前端**并随包分发；候选
  4 还要求"AI 不手写 WASM"，也就是必须自建一门语言。这是把"选引擎"变成"写编译
  器"，正确性风险换来的收益是实测吞吐的第 30–150 倍，而目标负载只用到 1/40。
  另外 wasmtime 的 AOT 制品载入走 `Module::deserialize`（`unsafe`，跳过校验），
  与本仓 `forbid(unsafe_code)` 以及 03.17"禁止复用不可信缓存"冲突：要满足两条
  只能每次从源码重编，AOT 收益归零。留作**备选**（见决策点一节）。

### 同一 ABI 最小样例的实测

逻辑负载：每拍 N 个两字节小端信号，`raw * 0.5 + 3.0` 换算并按
`raw & 0xFF == tick & 3` 做复用选择，求和校验。预热 500 ms、2000 拍、逐拍核
校验和（全部 `checksum_ok=true`）。绑定方式按引擎自然写法：Lua 系与 wasm 走
跨进程小端字节流（`string.byte` / 线性内存），Rhai 走 i64 数组（它没有字节串）。

每拍 96 个信号（基准档规模）：

| 候选 | 吞吐（拍/秒） | p50 µs | p99 µs | 峰值 RSS KB | 冷编译 µs | 可执行文件字节 |
|---|---:|---:|---:|---:|---:|---:|
| Lua 5.4 | 319,174 | 2 | 4 | 3,072 | 46 | 1,134,216 |
| Luau | 195,027 | 4 | 6 | 6,412 | 47 | 2,729,896 |
| LuaJIT | 463,976 | 1 | 4 | 3,360 | 72 | 1,427,400 |
| Rhai | 40,997 | 23 | 36 | 5,644 | 102 | 5,764,544 |
| Wasm（core + cranelift AOT） | 7,182,412 | <1 | <1 | 10,688 | 1,048 | 15,311,032 |

每拍 650 个信号（现实档 / 压力档规模）：

| 候选 | 吞吐（拍/秒） | p50 µs | p99 µs | 峰值 RSS KB |
|---|---:|---:|---:|---:|
| Lua 5.4 | 49,264 | 19 | 38 | 3,108 |
| Luau | 29,711 | 32 | 43 | 6,424 |
| LuaJIT | 76,690 | 12 | 20 | 3,368 |
| Rhai | 6,052 | 161 | 198 | 5,588 |
| Wasm | 1,609,545 | <1 | <1 | 10,568 |

可终止性的代价（650 信号，打开每 N 条指令一次的计数钩子）：

| 引擎 | 无钩子 | 有钩子 | 钩子能否中断死循环 |
|---|---:|---:|---|
| Lua 5.4 | 49,264 | 32,463（−34%） | 能（`PROBE_PREEMPT=10`：10 次钩子内报错返回） |
| LuaJIT | 76,690 | 58,280（−24%） | 能（8.2 ms 内中断） |

包增量（同一台机器、同一 Rust 版本、`--release`）：Lua 5.4 1.13 MB、LuaJIT
1.43 MB、Luau 2.73 MB、Rhai 5.76 MB、Wasm 15.31 MB；本仓工作进程二进制
1.31 MB（含 Lua 5.4，Linux x86_64），Windows x86_64 交叉产物 3.91 MB。

### 为什么是 Lua 5.4 而不是更快的那些

按 03.16 的次序：先过硬门（正确性、隔离、离线部署、资源、目标负载），同档再比
可复现构建、源级诊断、自动回归、包增量与冷加载。

- 过完硬门剩下的只有 Lua 5.4、Rhai、Wasm/DSL 三类。
- 目标负载上三者都过（现实档 100 拍/秒、压力档 1000 拍/秒），**不是同档的只有
  余量数值本身**；此时余量差距（Lua 5.4 在压力档 30 倍，Wasm 上千倍）对目标负载
  没有现实收益，而包增量（1.13 MB 对 15.31 MB）、需自建前端、AOT 缓存要 `unsafe`
  三项是实打实的成本。
- Rhai 在压力档余量降到 5 倍（700 信号 × 1000 拍），且热路径要经过 `Dynamic`
  数组装箱，实测比 Lua 5.4 慢 8 倍、比 Wasm 慢 265 倍，没有换来任何它档位没有
  的能力（它的诊断优势是纯 Rust 的 `Position`，Lua 侧我们用行号 + 稳定码补上了）。
- Lua 5.4 保留 64 位整数（LuaJIT/Luau 丢精度），计数钩子有实测可抢占证据，
  只剩 `lua-src`/`mlua` 两个 MIT 依赖，vendored 源码随包编译、现场零工具链，
  Linux 与 Windows 交叉/原生构建都已经跑通。

### 决策点（未消解，留待后续）

1. **自建 DSL + Core Wasm 仍作备选**。若 M9-06 的不变量证据需要**静态**证明
   （而不是"运行时守卫 + 样例测试"），或压力档目标速率提高一个量级，应回到
   Wasm 路线；届时先解决 AOT 缓存的可信载入（要么放开 `unsafe` 并加校验封装，
   要么放弃 AOT 收益）。
2. **逐帧经工作进程在 1 ms 周期下余量为负**（见下表 `bench/frame/worker`）。这是
   进程边界成本，不是引擎成本：进程内逐帧仍有余量 3.6 倍。产品主路径因此定在
   **每拍批处理**；逐帧只允许进程内或低频场景。

## 二、宿主接口 v1（M9-03.02 / 03.03）

冻结在 `crates/script/src/abi.rs`：

```rust
load(源码, LoadOptions{abi, entry, limits}) -> ArtifactMeta    // 只读制品
init(制品, InitConfig{config_digest, generation, fields, limits}) -> StateSnapshot
step(输入批, 旧状态, 逻辑时间) -> BatchOut{outputs, state, intents}
```

- 所有输入带长度、代次与批号；结构里没有指针、设备句柄、令牌或宿主时钟。
- 逻辑字段统一为 `SignalIn{key, raw: i64, physical: f64}`（`raw` 保留 64 位），
  `RawFrameIn{id, extended, data}`，`DtoIn{odt, data}`（绝对 ODT 号）。
- 错误统一为 `ScriptError{phase, code, location, batch_no, message, expected,
  actual, next_step}`，稳定码见 `abi::Code`（`abi_unknown`、`limits_exceeded`、
  `syntax_error`、`missing_entry`、`runtime_error`、`type_error`、`bad_batch_no`、
  `stale_generation`、`non_finite`、`state_too_large`、`duplicate_key`、
  `out_of_range`、`malformed_frame`、`unauthorized_intent`、`timeout`、
  `worker_crash`、`worker_unavailable`、`cache_corrupt`、`deadline_missed`、
  `not_compiled`、`busy`）。
- 跨进程字节流见 `crates/script/src/wire.rs`：小端定宽整数、有限浮点、长度前缀
  UTF-8；**先验长度再分配**（长度前缀先与上限比，再 `Vec` 分配），未知 ABI、
  重复键、越界、超长状态与错批号一律整批拒绝。
- 不强制引擎内部序列化：Lua 侧按表绑定，线格式只在 IPC 边界出现。

## 三、权限与事务意图（M9-03.04）

- 脚本只能产出**输出信号 + 候选状态 + 事务意图**三类东西；意图只带 `id`、
  `address`、`data`，没有任何执行能力。
- 宿主的门（`host::IntentGate`）先按"声明过的可写地址 + 长度"过滤，越权整批
  不提交、意图不入队（`unauthorized_intent`）。权限、代次、审计由宿主上层再复核，
  设备执行复用既有事务入口（`session::write` / `CommitGate`），脚本侧不新开路径。
- 失败路径（超时、取消、解析失败、脚本报错、意图越权）都不提交候选状态、不执行
  意图：`ScriptHost::service` 只在三处都过了之后才写 `self.state`。
- 设备已执行而应答不明按未确认处理，不因脚本重启重放：机器重启后状态从上一份
  已提交快照继续，意图队列由宿主清点（`take_intents` / `pending_intents`）。

**daemon 侧接线（2026-12-26 落地）**：`crates/daemon/src/script.rs` 把宿主挂进采样
循环（`--script` / `--script-report` / `--script-worker` / `--script-tick-us` /
`--script-stateful` / `--script-lease` / `--script-actor`），按 `Link::events()` 的事件流
每拍成批（上限 1200 单元/批），把意图交给 `OpenApeService::execute_script_intent`。
该入口是**第二、三道门**，与前一道门（`host::IntentGate`）串成一条链：

1. **代次**：`generation_of()` 与蓝图摘要比，不符即拒（`stale_generation`）；
2. **权限**：`authorize(lease)` 复核写权租约，没租约不写；
3. **工程/地址范围**：目标要在工程里且 `role != Measurement`——脚本落不到测量量上
   （`writable_ranges_skip_measurements` 单测钉住）；
4. **设备执行复用既有入口**：`tx::Exclusive` + `Session::write_one`，不新开写路径；
   审计走既有事务审计。
5. **结果分类**（`classify_intent_fault`）：`snapshot` / `write_len` / `range` 判
   **已拒绝**（不重放）；其余（管道超时、连接断等）判**未确认**——设备可能已执行，
   脚本重启也不重放。

集成用例 `crates/daemon/tests/script_intent.rs`（3 项通过）：拒绝路径（代次/租约/
测量量三种）**零设备调用**（用 sim-ecu 的指令计数器证明）且零写入；成功路径真的走
写并留下审计；未知结果标未确认且不再下发。M9-04 的交互租约加在这一入口上，
不另起权限系统。

## 四、隔离与看门狗（M9-03.07）

`crates/script/src/supervisor.rs` + `worker.rs`，进程角色由 `OPENAPE_SCRIPT_ROLE`
在拉起时指定：

| 角色 | 允许 | 拒绝 |
|---|---|---|
| `compile` | `Hello` / `Load` / `Shutdown` | `Init` / `Step`（报 `busy`） |
| `run` | `Hello` / `Init` / `Step` / `Shutdown` | `Load`（报 `busy`） |

- 编译用完即弃：一次 `load` 一个进程，编译完立刻退出并回收。执行进程不继承编译
  权限，也不接收任何现场路径（`env_clear`，只给角色与 Windows 必需的 `SystemRoot`）。
- 每条请求都有看门狗期限；超时或子进程退出时**只杀该子进程并 `wait` 回收句柄**
  （`child.kill()` + `wait()`），宿主继续服务：下一次调用自动拉起新进程。
  **不调外部 `kill`、也不调 `taskkill`**——理由见下面那条经验。工作进程里没有
  启动子进程的 API（对抗用例证明），不存在"杀父留子"的窗口。
- 状态由宿主逐批传进传出，子进程里没有"活着的状态"，所以重启子进程不丢已提交
  状态（`state_and_engine_survive_a_worker_kill` 实测：旧 PID 消失、新 PID 接上、
  状态计数继续递增）。
- 沙箱：只装 `STRING|MATH|TABLE`；`io`/`os`/`package`/`debug`/`coroutine` 不装；
  `load`/`loadstring`/`loadfile`/`dofile`/`collectgarbage`/`string.dump` 置空。
  脚本不能自造字节码要求 VM 执行。
- 隔离用例（`crates/script/tests/isolation.rs`，9 项，真实子进程）：死循环（看门狗
  300 ms 内掐掉，稳定码 `timeout`）、吃满内存（`limits_exceeded`）、**内存上限跨
  重建仍生效**（`memory_limit_survives_reinstantiation`）、语法错误（`syntax_error`
  + 行号）、子进程被杀（自动重启并沿用宿主状态）、**被杀后重放批被拒**
  （`replayed_batch_after_worker_kill_is_rejected`）、角色越界（`busy`）、进程往返。
- **经验：外部负号 `kill` 把整个 WSL 打崩（2026-12-26）**。原实现按进程组杀
  （`kill -KILL -<pgid>`）。本机 procps-ng 4.0.4 上这条命令**返回 0 但并没有杀到
  进程组**，而实机表现是 WSL 发行版整个消失（`Wsl/Service/E_UNEXPECTED`）：对照组
  ——`cargo test -p openape-script --test isolation -- --exact
  state_and_engine_survive_a_worker_kill --test-threads=1` 必崩，而单独跑
  `supervisor_roundtrip_through_real_process` 正常。改成只用 `child.kill()` 后同一
  用例 0.01 s 通过、`kill_tree` 相关的四项全绿。
  顺带记一个自己引入又修掉的坑：`kill_tree` 的幂等键**不能**用 `dead`——`request()`
  的超时/断开路径会先置 `dead = true` 再调 `kill_tree`，拿 `dead` 当守卫就把真正
  的杀进程整段跳过，留下自旋的孤儿 worker，宿主卡在 reader 线程等 EOF（当时表现是
  用例挂住而不是失败）。现在用独立的 `reaped` 标志做幂等键。
- **沙箱对抗用例**（`crates/script/tests/sandbox.rs`，真实 worker 子进程；Linux 3 项、
  Windows 2 项——第三项读 `/proc` 取证只在 Linux 跑）：`os.execute` / `io.popen` /
  `io.open` / `os.remove` / `os.getenv` / `os.exit` / `require` / `package.loadlib` /
  `loadfile` / `dofile` / `load` / `string.dump` / `debug.getinfo` / `debug.sethook` /
  `collectgarbage` 等 17 条逃逸尝试**全部返回 0**，诱饵目录里只余夹具自己放的文件
  （**零文件副作用**），`_G` 里被禁的名字全为 nil。同一份用例读 `/proc/<pid>` 取证：
  `environ` 只有 `OPENAPE_SCRIPT_ROLE=`（不传现场目录、令牌、代理），`cwd` 是
  `openape-script-worker-<pid>-<nanos>` 私有空目录（不落在工程上，退出即删），fd 里
  **没有普通文件句柄**（本机唯一非管道 fd 是宿主继承来的 `/dev/ptmx`，不是我们
  打开的）。编译与运行是两个角色、两个进程（`compile_and_run_are_separate_roles`）。
- **威胁模型（如实说，不吹）**：做到的是**引擎沙箱 + 进程边界**——只装
  `STRING|MATH|TABLE`、逃逸接口全置空、最小环境、私有工作目录、无普通文件句柄、
  两个角色分进程。这满足 03.07 逐条要求：不可信编译与执行都在 daemon 外；编译只用
  随包工具与私有目录；运行脚本不继承编译权限、无 FFI、无文件/网络/进程 API；
  挂死/越界/内存耗尽/崩溃/编译失败都可终止、回收句柄、daemon 继续服务。
  **没有**做 OS 级约束（seccomp / AppContainer / 只读挂载 / 能力集）：本仓
  `forbid(unsafe_code)` 拿不到 `close_range` 与系统调用，双端也没有零依赖的通用
  手段；`std::process::Command` 只关 CLOEXEC 句柄，父进程里没设 CLOEXEC 的 fd 仍会
  被继承（所以断言写的是"没有普通文件句柄"，而不是"没有任何 fd"）。因此威胁模型
  是"与 daemon 同用户的不可信脚本"，不是"对抗本地恶意代码"。

## 五、资源与看门狗标定（M9-03.08 / 03.09）

**场景登记（03.08）**：

| 项 | 值 | 来源 |
|---|---|---|
| 目标平台 | WSL2 Ubuntu 24.04（Linux x64）+ Windows 宿主机（x86_64-pc-windows-gnu 原生执行） | 用户确认 |
| 可用资源 | 4 逻辑核 / 7 GiB（WSL2），测量期间未跑其他构建 | 本机实测 |
| 基准档 | 96 信号/拍，逻辑周期 1 ms，10000 拍，约 1.92 MB 净载荷 | todo M9-03.10 |
| 现实档 | 650 信号/拍，逻辑周期 10 ms，10000 拍，约 1.3 KB/拍，偶发 20 条批量写事务 | 同上 |
| 压力档 | 650 信号/拍，逻辑周期 1 ms，叠加两倍突发 | 同上 |
| 正式截止期 D | **缺**（部署侧未给设备规格） | 本步登记为缺项 |

**缺项与口径**：正式部署截止期 D 未给出，因此三档只按各自目标周期统计**跨拍
比例**，不作硬超时判定，也不声称实时放行（与 03.13 一致）。并发数、录制保留量
与部署机资源扣减需部署/设备负责人确认（本步标为缺项，允许继续基准）。

**看门狗与加载期限**：`WorkerConfig` 默认单条请求 2 s；看门狗期限取"目标周期的
20 倍且 ≥300 ms"。用例以 300 ms（隔离用例）与 400 ms（标定的 `limit` 模式）两档
验证死循环在期限内被终止。

**空进程 / 冷编译 / 加载预热 / 稳态 / 新旧实例并存各 5 次独立标定（2026-12-26）**：
`crates/script/examples/script_calibrate.rs` + `script/script_calibrate.py`，一轮一个进程，
`empty`/`cold`/`warm`/`steady`/`coexist` 各 5 轮，`limit` 单跑一次（Linux 26 轮、
Windows 26 轮，全部 `ok=true`）。

复现命令：

```bash
cargo build --release --locked -p openape-script --example script_calibrate --bin openape-script-worker
python3 script/script_calibrate.py run --exe target/release/examples/script_calibrate \
    --worker target/release/openape-script-worker --out tmp/script-calib/linux \
    --warmup-ms 2000 --ticks 500 --clean-cache
```

| 模式 | 量什么 | Linux 装载耗时 | Linux 进程树峰值 RSS | Windows 装载耗时 | Windows 进程树峰值 RSS |
|---|---|---|---:|---|---:|
| `empty` | 起工作进程 + 最小脚本走一拍 | 2.9–3.1 ms | 6,448–6,548 KB | 10.7–12.3 ms | 11,508–11,520 KB |
| `cold` | 空缓存冷编译（编译角色 + 运行角色两个进程） | 12.3–13.4 ms | 6,960–7,048 KB | 14.9–17.2 ms | 12,656–12,760 KB |
| `warm` | 缓存命中 + `init` + 2 s 预热 | 1.49–1.82 ms | 6,964–7,084 KB | 5.92–7.11 ms | 12,480–12,516 KB |
| `steady` | 预热后 500 拍稳态 | 1.49–1.57 ms | 6,984–7,068 KB | 5.93–6.46 ms | 12,504–12,608 KB |
| `coexist` | 新旧实例并存（两个运行进程 + 换版） | —（`coexist_ready` 4.0 s） | **10,456–10,544 KB** | —（4.0 s） | **18,608–18,820 KB** |

- 稳态单拍（96 信号/拍，500 拍/轮）：Linux p50 196–199 µs、p99 319–369 µs、最大
  384–444 µs；Windows p50 138–140 µs、p99 258–317 µs。
- **进程树峰值 RSS 取法**：Linux 扫 `/proc` 取本进程整棵子树、累加各进程 `VmHWM`
  （每进程独立峰值之和，保守上界，`rss_source=linux-proc-vmhwm`）；Windows 父子
  关系走 `Win32_Process`、内存数走 `.NET Process.PeakWorkingSet64`
  （`rss_source=windows-dotnet-peakworkingset64`），并把为测量而起的
  powershell / conhost 自己抠掉——不抠会凭空多出 60–90 MB。踩过的坑：本机
  PowerShell 5.1 的 `Win32_Process.PeakWorkingSetSize` 与同一类里的
  `WorkingSetSize` **不是同一套单位**（前者报 81,728、后者报 83,689,472），
  `Measure-Object -Sum` 还会给出荒唐值（`tree_peak_rss_kb=89`），所以峰值只认
  `.NET` 的 `PeakWorkingSet64`。
- **预留依据**：稳态 7.0 MB/进程（Linux）、12.5 MB/进程（Windows）；并存按
  ≤11 MB（Linux）/ ≤19 MB（Windows）计；再乘 1.5 的安全系数给运行时与离线诊断
  留余量 → 单 daemon 脚本侧内存预留登记为 **Linux 16 MB / Windows 28 MB**。
  对照部署机（WSL2 7.9 GiB / Windows 15.1 GiB）属噪声级别，可按"每实例固定预留"
  登记；**不拿长测 RSS 增量当绝对限额**（03.09 明令禁止）。
- **资源硬上限**（`Limits` 默认值）：`step_instructions` 2,000,000 条/批、
  `memory_bytes` 64 MiB、请求级看门狗 2 s。`limit` 模式实测（两端一致）：预算超限
  → `limits_exceeded`（147–169 µs 返回，宿主不受伤）；无限循环 → 看门狗 `timeout`
  （400 ms 期限下 Linux 400,485 µs / Windows 411,845 µs 返回）；被杀 worker 的 PID
  **确实消失**（`pid_reclaimed=true`，Linux 查 `/proc/<pid>`、Windows 查 `tasklist`）；
  随后同一引擎加载正常脚本继续服务（`resumed_after_kill=true`）。这一格即 03.09
  要求的"独立复跑限内成功、超限拒绝及回收"。
- 原始数据：`tmp/script-calib/linux/{raw.jsonl,summary.json,machine.json}`、
  `tmp/script-calib/windows/{raw.jsonl,summary.json,machine.json}`。机器：AMD Ryzen 5
  9600X（WSL2 4 逻辑核 / 7.9 GiB；Windows 宿主机 15.1 GiB），rustc 1.100.1，
  release 构建，日期 2026-12-26。

## 六、三档确定性基准（M9-03.10 / 03.11）

口径（`crates/script/examples/script_bench.rs` + `script/script_bench.py`）：
预生成 10000 拍、逻辑时间按批号推进（不等墙钟）、每批核全量输入/输出/末状态、
排空后对账（`StageCounters::balanced`）；预热 2 秒后独立 5 轮（一轮一个进程）；
吞吐 = 拍数 /（首批提交到末批收齐的墙钟秒数）；余量 = 实测吞吐 / 目标输入速率 − 1；
分位数按升序第 `ceil(p×N)` 项，样本不删慢拍；主判据是每拍批处理。

复现命令：

```bash
cargo build --release --locked -p openape-script --example script_bench --bin openape-script-worker
python3 script/script_bench.py run --exe target/release/examples/script_bench \
    --worker target/release/openape-script-worker --out tmp/script-bench/linux
```

Linux（2026-12-26，WSL2 Ubuntu 24.04，Ryzen 5 9600X 4 线程，rustc 1.100.1，release）：

| 档 | 模式 | 引擎 | 轮数 | 中位吞吐（拍/秒） | 最差余量 | p50 µs | 最差 p99 µs | 跨拍比例 | 错漏 | 排空 |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---|
| bench | batch | inproc | 5 | 25,677 | 24.30 | 37 | 82 | 0.0000 | 0 | 是 |
| bench | batch | worker | 5 | 6,260 | 5.23 | 152 | 284 | 0.0000 | 0 | 是 |
| bench | frame | inproc | 5 | 4,645 | 3.63 | 205 | 347 | 0.0000 | 0 | 是 |
| bench | frame | worker | 5 | 93 | **−0.91** | 10,811 | 11,337 | 1.0000 | 0 | 是 |
| real | batch | inproc | 5 | 4,112 | 39.66 | 241 | 390 | 0.0000 | 0 | 是 |
| real | batch | worker | 5 | 2,579 | 24.43 | 377 | 690 | 0.0000 | 0 | 是 |
| pressure | batch | inproc | 5 | 1,802 | 0.62 | 552 | 1,153 | 0.1003 | 0 | 是 |
| pressure | batch | worker | 5 | 1,398 | 0.26 | 695 | 1,554 | **0.1241** | 0 | 是 |

压力档自 2026-12-26 起**真叠加两倍突发**（`script_bench.rs`：每 200 拍里有 20 拍
按 2000 拍/秒到达，10000 拍 → 11000 批，目标到达率 `scheduled_tps=1100`，余量按
它算；下面两行是重跑后的新数，旧的 4,154 / 2,596 是把 1000 拍/秒跑满、**没有**
突发的数，已作废不再并列）。突发拍自身明细：inproc p50 1,082–1,103 µs、p99
1,413–1,422 µs、最大 1,704–1,858 µs；worker p50 1,373–1,396 µs、p99 1,929–1,998 µs、
最大 2,188–2,234 µs。突发拍的 tick 天然吃掉两批（>1 ms），所以 `burst.cross_ticks`
等于全部突发拍；**跨拍比例因此从 0.0000 升到 0.10–0.12**，这是"两倍突发 + 1 ms
周期"的必然结果，不是回归——正式实时放行仍需部署给 D（03.13），本表只按目标周期
统计跨拍比例。

资源与包增量（Linux）：宿主侧峰值 RSS 3.6–4.2 MB（逐帧模式 11.4 MB，含输出缓冲），
CPU 按单核满载 100% 计、每进程 25%–100%（`worker` 模式宿主只占 25%，其余在子进程）；
`script_bench` 可执行文件 1,618,296 字节，`openape-script-worker` 1,313,440 字节。
Rust 对照基线（同拍输入直接算）约 0.10–0.13 µs/拍，仅作量级参考：脚本路径含宿主
往返（编码、复制、表/字节流转换、执行与解码），两者不是同一口径。

现实档批量写事务单列（20 次 × 25 个标定量意图，不并入每拍吞吐）：

| 引擎 | 轮数 | p50 µs | 最差 p99 µs | 最大值 | 失败 | 重试 |
|---|---:|---:|---:|---:|---:|---:|
| inproc | 5 | 7–8 | 21 | 21 | 0 | 0 |
| worker | 5 | 见 `tmp/script-bench/linux/raw.jsonl` | — | — | 0 | 0 |

（`worker` 侧的批量写单列值在同一份 `raw.jsonl` 的 `batch_write` 字段里；本表只
摘录已核对的 inproc 五轮，未核对的不编数字。）

冷启动与缓存命中分开测（`--cache-dir`）：首次 `compile` 走完整编译，命中路径只做
清单校验 + 字节复核（`crates/script/tests/lifecycle.rs` 断言同键并发只编译一次、
损坏/错平台/版本/映射变化都重编）。

Windows（2026-12-26，Windows 宿主机原生执行，`x86_64-pc-windows-gnu` release 交叉
产物，先复制到 Windows 本机目录 `C:\openape-bench\` 再跑，避免跨
`\\wsl.localhost` 的 UNC 路径偶发启动失败）：

| 档 | 模式 | 引擎 | 轮数 | 中位吞吐（拍/秒） | 最差余量 | p50 µs | 最差 p99 µs | 跨拍比例 | 错漏 | 排空 |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---|
| bench | batch | inproc | 5 | 24,304 | 22.90 | 40 | 70 | 0.0000 | 0 | 是 |
| bench | batch | worker | 5 | 11,869 | 10.75 | 77 | 200 | 0.0000 | 0 | 是 |
| bench | frame | inproc | 3 | 3,827 | 2.80 | 256 | 439 | 0.0000 | 0 | 是 |
| bench | frame | worker | 3 | 309 | **−0.69** | 3,154 | 4,674 | 1.0000 | 0 | 是 |
| real | batch | inproc | 3 | 3,960 | 37.39 | 254 | 450 | 0.0000 | 0 | 是 |
| real | batch | worker | 3 | 2,847 | 27.43 | 335 | 722 | 0.0000 | 0 | 是 |
| pressure | batch | inproc | 5 | 1,491 | 0.332 | 666 | 1,406 | 0.1089 | 0 | 是 |
| pressure | batch | worker | 5 | 2,870 | 1.569 | 333 | 887 | 0.0067 | 0 | 是 |

Windows 侧说明（不粉饰）：

- `bench/batch` 与两个 `pressure` 格是 **5 轮**；`bench/frame` 与 `real` 四格是
  **3 轮**——首轮用驱动脚本跑 5 轮矩阵时在 `bench/frame` 格卡住（WSL 侧
  `powershell.exe` 桩不退出、Windows 侧已无对应进程、该轮无输出）。重跑 Windows
  压力档时 worker 第 2 轮又出现过一次同样的挂起，**终止后重跑该 5 轮全部正常**
  （本表压力档两格即重跑后的干净数据）。两次都是 WSL interop 层的偶发，不是基准
  逻辑问题，也没有复现到可修的根因，登记为环境风险。
- 冷启动：进程内编译 0.19–0.24 ms；经工作进程编译 165 ms（含 Windows 首次创建进程
  与 DLL 加载，Linux 同口径为 3.6–4.1 ms）。
- 峰值工作集：6.6–14.0 MB（逐帧与 650 信号档更高）。**CPU 现已真测**（
  `cpu_seconds()` 在 Windows 改走 `.NET Process.TotalProcessorTime`，不再恒为 0）：
  压力档 inproc 中位 99.7%（吃满一核），worker 中位 22.7%（只算宿主父进程，剩下
  在子进程里——与 Linux 侧"worker 模式宿主只占 25%"同一现象）。
- 批量写事务（20 次 × 25 条意图）在现实档各轮：p50 8–9 µs、p99 24–45 µs、失败 0、
  重试 0。
- 可执行文件：`script_bench.exe` 3,960,356 字节，`openape-script-worker.exe`
  3,906,700 字节（Windows GNU 交叉产物，未做 strip）。
- 逐帧经工作进程在 Windows 同样为负余量（−0.69），与 Linux（−0.91）一致：**结论
  跨平台成立**——主路径为每拍批处理。

### 真实链路 UDP（M9-03.12，2026-12-26）

沿用 [docs/14-performance.md](14-performance.md) 的 UDP 场景：`crates/sim-ecu` 的
`perf_udp` 真实发 UDP，`openaped` 真实收、真实进脚本宿主（`--script`），预热 2 s、
采样 10 s、共 5 轮，**原生与脚本交替**，固定 release 构建、固定机器、录制关闭。
驱动 `script/script_link.py`，进程守护 `tmp/link-guard.sh` 同时采样内存。

```bash
cargo build --release --locked -p openape-daemon -p openape-cli --bin openaped --bin openape \
    -p openape-sim-ecu --example perf_udp -p openape-script --bin openape-script-worker
python3 script/script_link.py --openaped target/release/openaped --openape target/release/openape \
    --sim target/release/examples/perf_udp --worker target/release/openape-script-worker \
    --rounds 5 --duration 10 --warmup 2 --out tmp/script-link/release
```

| 轮 | 模式 | sim 实发帧 | daemon 侧 | 上游未发齐 | 内核丢失 | 脚本新增丢失 | 事件空洞 | p50 µs | p99 µs | 跨拍比例 |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | script | 142,944 | 287,840 事件 / 3,983 批 | 0 | 0 | **0** | 0 | 189 | 655 | 0 |
| 2 | script | 143,456 | 289,216 / 3,700 | 0 | 0 | **0** | 0 | 192 | 619 | 0 |
| 3 | script | 142,240 | 286,080 / 4,121 | 0 | 0 | **0** | 0 | 197 | 559 | 0 |
| 4 | script | 142,112 | 286,272 / 4,074 | 0 | 0 | **0** | 0 | 195 | 583 | 0 |
| 5 | script | 142,560 | 286,848 / 3,827 | 0 | 0 | **0** | 0 | 197 | 570 | 0 |

- 五轮均 `units_in == units_committed`（即 `script_added_loss = 0`）、
  `events_gap = 0`、`consistent = true`：按批号对账并排空后，**脚本这一层没有新增
  丢失**（正常负载下脚本新增丢失为零）。
- 原生 5 轮：sim 实发 138,112–142,400；`daemon_received` 与实发同量级；内核丢失 0；
  上游未发齐只有第 1 轮 1,888 帧（首轮上游未跑满），其余 0——**上游未发齐、内核
  丢失、脚本新增丢失三类分开记**，不混成一个数。
- 每拍 14 帧（`frames_per_tick`，由 sim 的 DAQ 布局与实测速率反推，约 1.43 万帧/秒）。
  内存：守护采样到单进程峰值 RSS 10,124 KB、进程合计 13,540 KB，10 秒全程无增长。
- **如实标注**：这是 WSL 上的真实往返（真实套接字、真实进程边界、真实录制关闭），
  数据在 `tmp/script-link/release/{raw.jsonl,summary.json,report-*.json}`；
  **Windows 宿主机没跑这条链路**（`script_link.py` 依赖 Linux 的进程守护与
  `/proc` 采样），Windows 侧只有确定性基准与资源标定——不拿 Linux 数字冒充双端。
- 输入不足不证明满载能力（03.12 原文口径）：sim 侧上游本身没跑到满速率，所以这
  5 轮证明的是"脚本这一层在真实链路上零新增丢失 + 延迟量级"，不是"链路已满载"。

## 七、热替换与批间策略（M9-03.13 / 03.14 / 03.18）

`crates/script/src/host.rs`：

- **批号与代次门**：`batch_no` 回退或重放、`generation` 不符、`epoch` 回退都整批拒收。
- **无状态路径**：只保留最新待处理批，被替换的批记进 `dropped` 并记下被替换区间
  （`replaced_from`）。
- **有状态路径**：缺批即暂停（`Paused{gap}`），状态不前移；只能用
  `resume_at_safe_point` 在安全重连点显式重建，禁止跳批沿用旧状态。
- **截止期**：入队、开工、提交三处都查剩余时间；过期不启动，迟到结果丢弃且不提交
  状态；没有正式 D 时改用目标周期统计跨拍比例（`cross_tick_ratio`）。
- **意图不丢旧换新**：意图队列满返回 `Busy`，旧意图留在队列里。
- **原子热替换**（`ScriptHost::swap`）：停接旧批 → 排空 → 复核代次（并发换版只有
  一个成功，其余 `StaleGeneration`）→ 有未决意图则有状态路径拒绝 → 试初始化新制品
  （失败则装回旧版继续服务）→ 无状态直接切；有状态只在状态版本一致、快照往返一致、
  无未决事务时移交 → 否则保留旧版。切换后回退只在无未决意图且能重新初始化旧版时
  允许，否则 `Disabled` 待核查。
- 用例见 `crates/script/tests/lifecycle.rs`（13 项）：并发换版、状态迁移失败、迟到
  输出、回退失败（有未决意图）、无状态只留最新批、有状态缺批暂停与安全重建。

**可控时钟压力夹具（03.14 的可执行入口）**：`crates/script/examples/script_stress.rs`
——逻辑时钟由夹具推进、服务时机由夹具决定，慢批用真实算力（运行时标定到约 4 ms）
烧掉而不是 `sleep`。两端实跑（`tmp/script-stress/{linux,windows}.jsonl`）5 场景全过：

| 场景 | 注入 | 判据与实测 |
|---|---|---|
| `slow_batch` | 单拍真实 3,971 µs，提交截止期 1,500 µs | 结果 `dropped`、`late=1`、状态不前移、意图 0 |
| `queue_full` | 无状态连投 5 批且不服务 | 只留最新批，`peak_pending=1`、`dropped=4` |
| `burst_2x` | 200 拍里每 10 拍到两批（共 220 批） | 提交 220 / 提交成功 200 / 被换下 20 / 积压恒为 1 |
| `stateful_gap` | 有状态缺批 3 直接送第 4 批 | 暂停（gap=1）、状态冻结、暂停期再送仍不跑；`resume_at_safe_point` 后继续，重建后状态为 1（**没有把暂停前的 2 写回**） |
| `intents` | `max_intents=4`、每批 2 条意图 | 第 3 批返回忙、旧意图按 `(1,1)(1,2)(2,3)(2,4)` 原序保留；排空后新批正常接纳 |

复现：`cargo build --release -p openape-script --example script_stress` 后
`./target/release/examples/script_stress`（全过时退出码 0；Windows 侧
`C:\openape-calib\script_stress.exe`）。

## 八、制品缓存（M9-03.17）

`crates/script/src/cache.rs`。缓存键 = 源码摘要 + 编译选项摘要（含 ABI 与限额）+
前端与引擎版本 + 目标架构 + 映射摘要，键摘要（SHA-256）作目录名。

- 只用本机受控目录的生成物，绝不读脚本目录或外来字节码；
- 临时写完复核摘要 → `fsync` → `rename` 原子发布；
- 同键并发用 `create_dir` 原子闸，抢到后再查一次缓存，做到"同键只编译一次"
  （并发用例断言 `loads == 1`）；
- 清单任何一项与请求键不符（版本、平台、映射、源码）或字节摘要不符一律重编；
  摘要不符的制品字节不交给引擎。

## 九、转接开发辅助（M9-03.15）

工具面（一份实现、三个出口，判定逻辑都在 `openape-script`）：

| 出口 | 能力 |
|---|---|
| `openape script capabilities` | 后端、版本、ABI、资源上限、被禁用的逃逸接口 |
| `openape script check <file>` | 编译 + 初始化 + 一拍合成输入；失败给阶段/稳定码/行号/期望-实测/下一步 |
| `openape script verify <file>` | 放到共用向量（13 个用例）上跑，偏差按用例名 + 期望/实测给出；失败时下一步直接指向 SKILL.md 对应小节 |
| `openape script samples` | 端序/缩放、复用、私有 DTO、超时的样例与完整参考脚本 |
| `openape script probe <file>` | 打包能力 + 限额 + 校验结论（配置 dry-run/probe 用） |
| `openape mcp`（stdio JSON-RPC） | `initialize` / `tools/list` / `tools/call` / `ping`；工具：`script_capabilities`、`script_check`、`script_verify`、`script_samples`、`adapter_vector_cases` |
| `crates/script/SKILL.md`（本地发现入口 `.agents/skills/openape-script/SKILL.md`） | 给用户自己的 AI 的可发现 skill：接口、沙箱、写法与诊断读法。`.agents/skills/` 被 `.git/info/exclude` 排除、不入版本库，因此正文以 crate 内那份为唯一副本 |

固定任务集（`fixtures/script-tasks/tasks.json` + `script/script_tasks.py`）：

- `verify` 只跑**工具本身**：10 条任务（语法、缺入口、运行期、死循环、状态类型、
  越权意图、非有限输出、端序改错、复用改错、参考实现）覆盖 `check` 与 `verify`
  两条路径，工具判定与登记一致 **10/10**（`python3 script/script_tasks.py verify
  --openape target/debug/openape`）。
- `cost` 读生成成本台账（`model` / `task` / `rounds` / `milliseconds` / `calls` /
  `success`），按 03.15 只衡量工具的可靠性与完备性，**不绑定任何模型、不参与引擎
  选型**；样本不足（未覆盖全部任务）只打印样本数，不下结论。
- **独立验证（2026-12-26，已完成）**：主会话另派独立子代理，只看 skill + CLI、不看
  实现，按 10 条任务自己写脚本并调工具，台账 `tmp/script-tasks/ledger.json`、产物
  `tmp/script-tasks/verifier/`。`python3 script/script_tasks.py cost --ledger
  tmp/script-tasks/ledger.json` 结果：**声明成功率 10/10 = 100.0%，轮次 11、耗时
  93,417 ms、工具调用 28 次，模型 `openbitfun-subagent-verify`**。样本覆盖 10/10。
  按 03.15 的口径，这只是**工具的可靠性与完备性**指标，不参与引擎选型、也不绑定
  任何模型。
- **验证者如实反馈的三处问题与修正（提交前已改完）**：
  1. **向量覆盖空洞**——把"复用选择器缺失时也出值"写错后 `verify` 仍 10/10。已补
     一组"选择器与复用字段分居两帧、选择器带 scale=2/offset=1"的布局与 3 个用例
     （选择器缺失不出值、原值命中而物理值不命中、物理值撞车而原值不命中），并加
     `mux_missing` / `mux_physical` 两个变异钩子与测试断言它们**必须**被抓到；
     现在改错会报 `mux_selector_missing_no_output` / `mux_selector_raw_not_physical`
     / `mux_selector_physical_collision`。
  2. **`verify` 失败的下一步是误导**——原来走通用用法故障（"用 `openape <命令>
     --help` 查看参数"），参数没错、是脚本语义错。已单开 `verify_fault`：点名到
     偏差用例，按用例名指向 SKILL.md 的「字段映射与端序/缩放」「字段映射与复用」
     「状态与超时」小节，并说明完整报告已在标准输出。
  3. **诊断缺上下文**——`unauthorized_intent` 现在给"允许的可写地址清单"作期望值、
     越权地址作实测值（`expected: 0x2000/2 字节`、`actual: 0x9999/2 字节`）；步内
     校验类错误（`type_error` / `non_finite` / 状态类型 / 越权意图）附 `function
     step(` 的定义行（列号记 0，**不编造行号**）；`limits_exceeded` 取 Lua 调试钩子
     的真实当前行（实测 `infinite-loop` 报第 7 行，正是那个 `while` 所在行）。
- **已知限制（验证者提出 + 我们自查）**：`openape script samples` 会吐出整份参考
  脚本，等于把向量里的字段布局提前给出去——所以 10/10 说明"工具可用、诊断可读"，
  **不代表**"从零写一份新布局也一样顺"；部分宿主校验只有入口定义行、没有精确列号
  （Lua 侧没报错，宿主读返回值时才发现）；03.15 也不测 AI 自身的推理质量。

## 十、正确性向量（M9-03.05）

`crates/script/src/vectors.rs`：13 个用例共享给所有后端，期望值来自手算与
`cal-core` 的独立对照（`rustref::RustMapping`）：

| 用例 | 期望 |
|---|---|
| 小端 16 位起始 0 + 比例 0.5/偏置 3 | `rpm = 2333.0`（`34 12` → 4660） |
| 大端 16 位起始 7（锯齿序）+ 同比例 | `rpm_be = 2333.0`（`12 34` → 4660） |
| 有符号 16 位（`FE FF` 小端） | `torque_raw = −2.0` |
| 跨字节非对齐（小端起始 4 宽 12，`A0 CD`） | `unaligned = 3290.0`（0xCDA） |
| 复用命中 / 未命中（选择器 scale=1） | 命中出 `mode=2` 与 `torque=4660`；未命中只出选择器 |
| 选择器缺失（只来复用字段那一帧） | 复用字段**不出值**，只出 `timeout` |
| 选择器原值命中而物理值不命中 | `sel` 原值 3（物理 7.0）出 `muxed=4660`——按**原值**匹配 |
| 选择器物理值撞车而原值不命中 | `sel` 物理 3.0（原值 1）**不**出 `muxed` |
| 多 ODT + 私有布局（odt 3/5/9） | `ohm = 10.0`、`temp = −2.0`、`private = 300.0` |
| 有限状态超时 | 跨 50 ms 缺拍出 `timeout=1`、`timed_out=1`，下一拍清 0 |
| 畸形包（短帧） | 报错含 `malformed`，候选状态不提交 |

- 每个通过硬门的候选都跑同一组向量；本仓后端（Lua 5.4）向量全过。
- **改错识别**：`MUTATION` 钩子产出四份故意改错的脚本，测试断言它们**必须**被向量
  拦住：端序改错（`deliberately_wrong_endian_is_detected`，大端用例暴露）、复用条件
  反了（`deliberately_wrong_mux_is_detected`，命中/未命中都暴露）、**选择器缺失仍
  出值**（`mux_emitting_without_selector_is_detected`）、**拿物理值比选择器**
  （`mux_comparing_physical_value_is_detected`，两个新用例分别暴露）。后两条是独立
  验证者发现的覆盖空洞，补齐后再改错就会被 `verify` 点名。
- Rust 对照同时做性能基线（`rustref::baseline_step`）。

## 十一、验收命令与结果（2026-12-26）

| 命令 | 结果 |
|---|---|
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过（`CARGO_BUILD_JOBS=1` 单 job） |
| `cargo test --workspace -- --test-threads=1` | **1,008 通过、0 失败、3 既有忽略**（脚本侧新增 39 项：vectors 14、lifecycle 13、isolation 9、sandbox 3） |
| `cargo test -p openape-daemon --test script_intent` | 3 通过（拒绝路径零设备调用 / 成功留审计 / 未知结果不重放） |
| `cargo audit` | 无漏洞，6 条既存停维警告 |
| `cargo semver-checks check-release --baseline-rev origin/main --exclude openape-script` | 全仓 `no semver update required`；`--exclude` 已**同时**写进 `.agents/rules/commit.md` 的门禁流水线与 `.github/workflows/ci.yml` 的 action `exclude` 入参（先核过 action 的 `action.yml` 确有该输入） |
| `python3 script/check-links.py` / `check-frontmatter.py` / `check-markers.py` | 三道文档检查通过（87 条锚点、15 份 frontmatter、marker 一致） |
| `python3 script/script_tasks.py verify --openape target/debug/openape` | 工具判定一致 10/10（向量扩到 13 个用例后复跑仍 10/10） |
| `python3 script/script_tasks.py cost --ledger tmp/script-tasks/ledger.json` | 独立验证 10/10、11 轮、93,417 ms、28 次调用（模型 `openbitfun-subagent-verify`） |
| `python3 script/script_bench.py run … --only pressure --rounds 5` | Linux、Windows 各 5 轮（含两倍突发）通过，错漏 0、排空 |
| `python3 script/script_calibrate.py run …`（两端） | Linux 26 轮、Windows 26 轮全部 `ok=true` |
| `python3 script/script_link.py …`（Linux） | 5 轮交替对账通过，脚本新增丢失 0 |
| Windows 原生跑脚本 crate 测试（`cargo test --target x86_64-pc-windows-gnu -p openape-script --no-run`，把 exe 复制到 `C:\root\code\openape\…` 后在 Windows 上执行） | **36 通过、0 失败**：vectors 12、lifecycle 13、isolation 9、sandbox 2（第三项读 `/proc`，按 `cfg(target_os = "linux")` 只在 Linux 跑） |

构建期新增一条依赖：编译 vendored Lua 5.4 需要 C 编译器（交叉到
`x86_64-pc-windows-gnu` 要装 `gcc-mingw-w64-x86-64`）；**运行期不需要任何工具链**，
现场拿到的就是两个 exe。

## 十二、未完成与残留风险（如实登记）

1. ~~M9-03.15 的独立验证~~ **已完成**（第九节：10/10、11 轮、93,417 ms、28 次调用），
   验证者反馈的三处问题（复用向量覆盖空洞、`verify` 失败的误导性下一步、诊断缺
   上下文）已在提交前修掉并补测试。残留的是**口径限制**而非缺陷：`samples` 会
   给出整份参考脚本（等于公开向量布局），所以 10/10 只说明工具可用与诊断可读。
2. **OS 级沙箱没做——是威胁模型边界，不是隐瞒**：实现的是引擎沙箱 + 进程边界 +
   最小环境 + 私有工作目录 + 无普通文件句柄（第四节有对抗用例与 `/proc` 取证）。
   **没有** seccomp / AppContainer / 命名空间隔离：本仓 `forbid(unsafe_code)` 拿不到
   系统调用与 `close_range`，双端也没有零依赖通用方案。当前威胁模型 = "与 daemon
   同用户的不可信脚本"，不是"对抗本地恶意代码"。要升级须引入 unsafe 或平台专有
   依赖，另开决策。
3. **Windows 侧真实链路 UDP（03.12）未跑**：`script_link.py` 依赖 Linux 的进程守护与
   `/proc` 采样。Windows 有确定性基准（压力档含两倍突发 5 轮）与 26 轮资源标定，
   但没有真实 UDP 链路数据，**不拿 Linux 数字冒充双端**。
4. **WSL interop 偶发挂起（未根治，已遇两次）**：一在矩阵化跑 Windows `bench/frame`
   时，二在重跑 Windows 压力档的 worker 第 2 轮。症状一致：WSL 侧 `powershell.exe`
   桩不退出、Windows 侧已无对应进程、该轮无输出。终止后重跑全部正常（本报告的
   Windows 压力档数据即重跑后的结果）。怀疑是 WSL interop 的管道/句柄继承，
   没定位到可修的根因，登记为环境风险，不影响被测代码。
5. **批量写事务的 `worker` 侧单列值没摘进表**：`real` 档的 `batch_write`
   （失败 0、重试 0）在 `raw.jsonl` 里，表里只摘了已核对的 inproc 5 轮——不编没核对
   的数字。
6. **`docs/14-performance.md` 的 UDP 场景本身没改**：03.12 只是在它上面加了脚本
   这一层与对账口径，场景参数（帧率、录制开关）沿用原文档。
7. **部分诊断只有入口定义行、没有精确列号**：步内校验类错误（`type_error` /
   `non_finite` / 状态类型 / 越权意图）是宿主读返回值或复核意图时发现的，Lua 侧没
   报错，位置只能给到 `function step(` 的定义行（列号 0）。真正有精确行列的是编译
   错误与 Lua 运行期错误，`limits_exceeded` 用的是调试钩子的真实当前行。

## 十三 测量口径更正

2026-12-26 更正第十一节历史记录。固定夹具的 MAX_DTO 为 8，扣掉 PID 每帧容纳三个两字节信号，96 个信号每拍应发 32 帧。旧表按峰值反推的 14 帧及由此计算的上游差额作废。两档接收帧数均取 daemon 的 DAQ 计数。原始帧及 DTO 可各产生一个事件，脚本事件数单列。模拟器、daemon 与脚本报告采样窗未严格对齐，不能用三者直接相减判断丢包。Windows 内核丢失无可用计数，保留空值。

脚本对账要求两档有流量，脚本有输入和提交、批次连续、无新增损失、无失败和事件空洞。预热后计数与全程延迟分布分列。上游未满载时只能证明实测负载下的结果。

按更正口径复测的两端各 5 轮脚本档，新增损失与事件空洞均为零。每轮预热 2 秒后采样 10 秒。Linux 实发 139648～143456 帧，批处理 p99 为 550～2039 µs。Windows 实发 20384～20928 帧，p99 为 552～681 µs。两端均低于 10 秒 320000 帧的目标，不能据此放行满载实时性。报告文件由独立任务串行替换，慢盘合并尚未写出的诊断快照。

### 2026-12-26 固定节拍复测

96 个双字节信号、每帧 3 个信号、每毫秒 32 帧。模拟器可选按计划时刻追赶，落后超过 32 拍就重新计时。首轮 Windows 五轮通过，Linux 第五轮与编译重叠，记录内核丢包 19588、事件空洞 23，脚本自身新增损失为零。这里不能推断编译是唯一原因。

避开并行构建后，沿用预热 2 秒、采样 10 秒，分别交替运行五轮原生档和脚本档。脚本档结果如下。

| 平台 | 每轮实发帧数 | 批处理 p99（µs） | 跨拍比例 | 脚本新增损失 / 事件空洞 |
| --- | --- | --- | --- | --- |
| WSL Linux | 319995～320000 | 704～1032 | 0.12%～1.23% | 0 / 0 |
| Windows GNU | 323552～324896 | 1234～1289 | 5.75%～6.86% | 0 / 0 |

Linux 原生档首轮内核计数增加 1，脚本档均为 0。Windows 无内核计数。各端快照窗口不同，不能直接相减推算端到端损失。上述数据仅支持实测负载下的脚本对账，无法保证每批在 1 毫秒内完成。

2026-12-26 缓存并发更正。条目旁的同键文件锁由系统随句柄释放，锁文件本身保留。缓存损坏时只读查询返回未命中，持锁重查后才重新编译并发布。不要通过删除锁文件解除占用。同键并发测试已纳入候选诊断。

## 2026-12-30 生产装载和回退补验

启动 daemon 时，若指定了可信私有的 `--state-dir`，脚本会在该目录的 `script-cache` 下复用制品。该目录应位于支持文件锁的本机卷。未指定时直接编译源码。不要把缓存作为工程依赖分发，也不要指向其他用户可写的目录。摘要校验只能发现不一致，无法验证制品作者。

宿主换版遇未确认意图、暂停或陈旧代次会拒绝。候选初始化或状态迁移失败时，须先确认旧 VM 能恢复。恢复失败则停用等待核查。显式回退采用新代次，拒绝越过待处理批、停用或暂停，有状态脚本保留可兼容的状态快照。生产控制入口另验。

使用真实 worker、回环 UDP 模拟 ECU 和 daemon 写入口，在 Linux、Windows 各连续五轮验证受限脚本异常隔离、无权拒写、持权写入与读回审计、有状态缺口暂停。见 tmp/linux72.log 与 tmp/loop72c.log。更正早期测试假设，覆盖发生的批号取决于调度，改为观测实际广播覆盖，暂停后继续接收至少三批且提交数不增长，设备指令、写入意图和审计均为零。

### 宿主显式换版（2026-12-30）

ScriptHandle 在批间激活候选，只保留一个上一版回退点。配置或连接变更会清除旧回退点。脚本报告的 generation 用于跟踪脚本版本，config_generation 用于核对设备配置，unconfirmed_review 表示存在未确认写入。接口仅用于宿主内受控调用，尚未向外部 RPC、桌面或 MCP 开放换版。候选的样例、预热和性能准入仍需另验。

Linux 与 Windows 回环 UDP 的真实 worker 实测，旧版写入 AABB，修改文件不触发执行，显式换版后写入 CCDD，显式回退后再次写入 AABB，三次分别核对审计。无效候选不产生设备指令，交互独占、待核查接管均拒绝换版。见 tmp/t74.log 与 tmp/w74b.log。补充更正，缺口测试改为 24 路、每正常批执行六百万次 Lua 循环，降低原先 160 路下读回超时的干扰，仍以真实覆盖、暂停后停止提交和零设备命令判定。

## 2026-12-31 脚本运行态控制面更正

追加更正前文“接口仅用于宿主内受控调用，尚未向外部 RPC、桌面或 MCP 开放换版”的旧状态。daemon 现注册 `/openape.v1.ScriptRuntime`，本机 `openape mcp` 的 assisted 工具以 `script_host_runtime` 接入同一控制面，网关对新增服务的默认拒绝和逐方法授权见 [13-deployment.md](13-deployment.md#2026-12-31-脚本运行态网关更正)。这些入口只操作无写权脚本运行态，不向 Lua 增加写入能力。

`ScriptRuntime/Inspect` 只对已挂载、已启动且有编译制品的脚本宿主返回 `ScriptVersion`，并拒绝配置了 `--script-lease` 的宿主。版本绑定脚本实例、脚本代次、配置版本、连接 epoch 以及源、制品和映射摘要。`ScriptRuntime/Change` 沿用相同无写权前提，另要求有效 `x-openape-lease`、经过 daemon 交互独占门，并核对请求 `expected` 与当前版本完全一致。`trial` 和 `deploy` 只接收非空有界的内联 Lua 源码，不接受路径，assisted 入口的 `inspect` 与 `rollback` 要求 `source` 为空。请求所带的写租约只服务此次控制 RPC 的验权，不会改写成脚本宿主写权，也不会暴露给 Lua 或 worker。

`trial` 在独立真实 worker 中以空输入批运行一拍，回执只给出 `trial_outputs` 和 `trial_intents`。脚本输出中的意图仍是预览，不进入正式意图队列，不执行设备写入，不产生设备写审计，活动 `ScriptVersion` 保持不变，控制 RPC 成功不能视为已部署。`deploy` 通过身份、配置与映射代次、交互接管、未确认意图、候选预热和状态迁移检查后，在批间激活候选。成功时脚本代次递增并只保留一个上一成功版本回退点，候选失败时恢复旧版继续服务，旧版无法恢复时停用待核查。配置或连接变化会清除回退点。`rollback` 校验当次 `expected`，无回退点、暂停、停用、配置未对齐或存在未确认意图时拒绝，必要时停用待核查，成功回退同样递增代次且只执行一次。

`script_host_runtime` 按逐次人工审批执行。审批前由 `Inspect` 冻结脚本实例、代次、配置版本、epoch 和摘要，审批后身份变化即冲突。`inspect` 仅复核身份未变，`trial`、`deploy`、`rollback` 临时取得并释放写租约，再调用 `Change` 并核对回执中的实例、代次和部署源摘要。超时、断连、回执不符或其他结果不明场景按未知处理，先核对 `Inspect`、运行报告与审计，禁止自动重发。该工具只面向本机主通道，只收内联源码，不新增文件部署路径。OS 级隔离缺口仍见[第十二节](#十二未完成与残留风险如实登记)，本节只记录控制面与安全边界，不构成验收结论。

补充更正（2026-12-31）。单拍仅产生一条意图时，控制回执另含 `trial_intent_digest`。独立授权的 `CheckedCalibration/WriteBatch` 可内嵌此次试运行，要求唯一意图的地址和字节与批准的单项完全匹配，再核查实例、配置、连接、工程模式、原值与写权，走正式批写、回读、失败恢复及审计。直接调用 `ScriptRuntime/Change` 的试运行不会触发设备写入。空输入批不能证明真实采集流下的时序或性能。

MCP 可读取 `openape://definitions/tools` 核对当前输入契约，以及 `openape://logs/session` 核对本进程最近 64 条请求结果。后者不记录参数、原始输出、路径或未登记工具名。常用提示 `script_trial`、`script_deploy`、`script_rollback` 只生成流程说明。实际操作使用 `script_host_runtime`，例如 `{"operation":"inspect","source":""}`。核查、试运行、部署和回退分次审批，回退时源码同样为空。

### 2027-01-01 换版预算与隔离样例

挂载前在显式状态目录放置纯文本文件 `script-deploy-max-step-us`。内容为正整数微秒，须小于 2 秒工作进程看门狗。非演示环境缺失、非法值、符号链接或文件超过 32 字节时拒绝换版，修正后重新挂载。演示仅在缺少配置时使用 100000 微秒。换版过程中修改文件不会改变本次挂载的预算。

文件和内联换版均先对候选执行两批混合 CAN、DTO 和信号样例，分别为 96 和 700 个信号。调用者可追加最多 14 个样例或收紧上限。单步计时涵盖引擎调用、输出编解码、意图门和状态校验，向上取整至微秒，输出与意图不提交。任一失败保留旧版。运行报告的 `deploy_max_step_us`、`deploy_budget_error` 和 `warmup_step_us` 分别表示预算、配置错误和当前候选预热耗时。试运行、换版准入和真实链路性能分开核对，见 [D-42](decisions.md)。

### 2027-01-01 双端原包脚本复测

cdef142 的两端便携包均经安装、指南与附件复核。每端独立运行 40 轮基准、26 轮资源标定。基准以 96 信号、现实与压力以 650 信号测量，压力档含 1000 个突发批次。每端每种批处理五轮，均排空且无错配。现实档每轮 20 次批写意图无失败或重试。批写意图夹具不代表设备写延迟。

| 独立 worker | 基准档最小余量 | 现实档最小余量 | 压力档最小余量 | 压力档最差 p99 |
| --- | ---: | ---: | ---: | ---: |
| Linux | 326.42% | 1226.06% | 24.46% | 1522 µs |
| Windows GNU | 581.38% | 1127.68% | 11.57% | 2022 µs |

真实 UDP 按平台分时，原生与脚本交替各五轮。脚本档 Linux 实发 320000～320018 帧，p99 为 748～990 µs。Windows 实发 325248～325632 帧，p99 为 1094～1134 µs。各轮脚本新增丢失与事件缺口均为零，批次连续且计数一致。模拟器丢弃均为零。Linux 内核 UDP 丢弃为零，Windows 没有对应内核计数。按模拟器快照的实时间隔折算，Linux 脚本档三轮少 32、14、32 帧，Windows 一轮少 32 帧。计数与时钟并非原子读取，无法区分边界偏差和上游缺拍。不能认定满载零丢失。无部署截止 D，仅报告跨拍，不能宣布实时放行。

固定任务两端各 10/10，成本复核使用已有台账。见 `tmp/p10jan/matrix-cdef1426e-45iaa390`、`tmp/p10jan/link-cdef1426e`。Windows 首次进程启动遇 WSL 通信超时，重试在宿主本地卷校验输入摘要后完整执行。未拼接轮次。

### ABI 1 宿主入口补充

2027-01-01。编译进程只处理制品装载，运行进程只处理初始化和批次执行。两种角色共用握手与关闭。脚本在顶层显式定义 init 和 step，宿主不通过全局表元方法取得回调。计算环境仅保留已登记的基础函数、字符串、表和数学库。旧脚本可调用 print 和 warn。print 保留参数转字符串的行为，不向工作进程标准输出或业务日志写入参数。脚本不能调用本机 MCP 工具、加载外部模块、直接访问设备或复用人的审批。写意图仍经原有宿主门控、服务端独立写权与审计。

### 2027-01-01 脚本限额与重启语义更正

当前默认加载和单步指令预算各为 50,000,000，Lua 内存限额为 32 MiB。状态最多 256 项，净载荷上限为 64 KiB，宿主可进一步收紧。净额按键的 UTF-8 字节数加值的字节数计算，整数和浮点数各占 8 字节。超限候选不提交状态和写入意图。

状态快照的版本和条目数共占 8 字节，每项还有类型和长度等编码开销，完整快照最多 67,848 字节。ABI v1 的字段与顺序不变。旧进程对编码后的长度仍按 64 KiB 截止，部署时须配套更新宿主与工作进程。

首次显式初始化只执行一次。执行进程重启后，首次处理批次前重新初始化制品，沿用宿主已提交的状态。初始化失败的候选不会替换上一次成功的恢复配置。入队后换版、重连或重新初始化的旧批不能进入新上下文。

### 2027-01-01 脚本宿主边界更正

更正第七节与第十二节第 7 项。Lua 的编译和运行期错误文本只提供行号时，列号为 0，界面只显示行。入口定义行按独立函数名识别，`initializer` 与 `step_size` 不作为入口。初始化返回值或初始化预算失败记录为 `Init`，执行阶段保留 `Step`。

批号回退和重放检查包含同一上下文已排队的批次。显式安全点指定 0 时，有状态脚本必须从 0 开始，末批提交后须重建才能再次接收。开工和发布前都按入队时间检查同一个截止期，计入候选校验耗时。恰好到限可提交，迟到时不推进状态、不发布意图。跨拍统计仍只取引擎耗时。双向管道共用分帧读写，读入前检查长度，允许恰好 16 MiB。
