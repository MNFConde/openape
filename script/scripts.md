# 脚本台账

统一触发：`python3 script/{name}.py`（unix）；Windows 下 `python` 或 `uv run --no-project python`，`.githooks/commit-msg` 薄壳按 python3 / python / py -3 / uv run 四级自动探测。主开发环境 WSL2 Ubuntu-24.04，python3 直接可用；Windows 侧 python 为商店占位 stub 时走 `uv run --no-project python script/{name}.py`。脚本保持零依赖档（纯标准库，禁引第三方包）。

| 脚本 | 用途 | 门禁挂点 |
|---|---|---|
| [p10_guard.py](p10_guard.py) | `python3 -B script/p10_guard.py --base HEAD` 比较工作树（含未跟踪 Rust 源）和基准。CI 使用 PR 基线、推送前 SHA 或手动运行的父提交，保存 JSON。[负例](test_p10_guard.py) 含内存 SQLite 的真实建表、乱序与分页测试。双端 regression 的 cli-daemon 验具名成功回执。desktop-smoke 的 VerifyEditor 留存正常和缩小窗口的 PNG、DPI 与 UIA 矩形，VerifyAssist 补接管，自动调用 `--layout 文件.json`，依次尝试非商店 Python、离线 uv、py -3。 | P10.19 独立 CI 与手动实窗 |
| [mutation.py](mutation.py) | 单包增量变异调度，读取覆盖计划或原始 ID，默认仅规划。执行、公开分片、断点核验和预算说明见 [回归指南](../docs/19-regression.md)。[调度测试](test_mutation.py) 使用隔离夹具。 | 显式触发，离线负例随增量门禁 |
| [mutation_worker.py](mutation_worker.py) | 在隔离源码副本上复核 Cargo 对照组、执行精确字节替换、记录逐点回执。首次采集测试名单时按 Cargo 元数据判断是否存在示例目标。[执行器测试](test_mutation_worker.py) 覆盖控制组和预算退出。 | 本地调度和 Actions 分片共用 |
| [mutation_route.py](mutation_route.py) | 读取 pool2 格式的原始 mutation ID，只生成 JSON 分流/分片计划，不启动变异评价。差异运行显式传 `--base <commit> --head <commit>`；两者先解析为提交 SHA，`--base` 未给 `--head` 时仅允许干净工作区并使用 HEAD。默认 30 分钟预算，可用 `--minutes`、`--startup-seconds`、`--durations` 调整估时；输出含 executor=`local`/`actions`、保守路由和耗时均衡分片。示例：`python3 script/mutation_route.py tmp/pool2.ids --base <base> --head <head> --minutes 30 --output tmp/p10cloud/route/plan.json`。 | P10.22b 增量变异规划；非评价执行器 |
| [test_mutation_route.py](test_mutation_route.py) | 纯 Python 离线单测，覆盖 ID 格式、真实临时 Git revision/脏树负例、分流与估时、checkpoint 绑定/恢复及原子输出。运行：`PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest -v script/test_mutation_route.py`。 | P10.22b 路由脚本回归 |
| [mutation_download.py](mutation_download.py) | 分片附件下载与校验，检查归档大小、路径、摘要和重复接收。[离线测试](test_mutation_download.py) 覆盖非法归档。 | 接收端调用 |
| [mutation_receive.py](mutation_receive.py) | 下载指定 Actions run 的 `p10-mutation-<run sha>-shard-N` artifact，并校验下载 marker、worker-v1 全树或 legacy-v2 crate 摘要、源码/变异字节、control、point 回执与失败证据；缺片、预算部分回执和未决状态保留在 pending。`--offline` 只验本地 artifact；可导入 `verify_local_receipts(directory, repo=None)` 供预算转云端时复用。 | P10.22b 云端变异回执核验 |
| [test_mutation_receive.py](test_mutation_receive.py) | 纯 Python 离线回归，使用自建临时 Git 仓库覆盖旧版/worker-v1、预算缺点、超时不计检出、marker 篡改、续跑和并发重入。运行：`PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest -v script/test_mutation_receive.py`。 | P10.22b 回执归并回归 |
| [perf_capture.py](perf_capture.py) | 固定 Windows 主机的双版四档采集，使用 [矩阵](perf_fixed/matrix.py)、[ETW 进程](perf_fixed/timing.py)、[驻留计时](perf_fixed/switch.c) 和 [录制客户端源码](../crates/daemon/examples/rec26.rs)。完成后自动调用 perf_etw.py，详见下节。 | P10.19 固定机手动复测 |
| [diagnostic_process.py](diagnostic_process.py) | 诊断执行器内部使用，Linux 独立会话及 Windows Job Object 监护子进程、超时清理、检查残留。 | M9-06 |
| [test_diagnostic_process.py](test_diagnostic_process.py) | 验证进程监护与输出、失效和超时清理，检查不干扰无关进程。 | Python 单测入口 |
| [diagnostics.py](diagnostics.py) | 通过 qualify.py diagnostics 在 release prepare 和打包后按 [独立预期清单](diagnostics_manifest.json) 校验夹具、注入点、禁止副作用和清理条件并执行软件诊断，gate 逐平台复算测试程序和原包清单摘要、用例和日志。 | M9-06 软件子集，非硬件证明 |
| [test_diagnostics.py](test_diagnostics.py) | `diagnostics.py` 纯标准库单测：随包指南回执脱敏、版本恢复与失败分支 | 同下方 Python 单测入口 |
| [stress_report.py](stress_report.py) | 输入同一期望 SHA 的 Linux、Windows 四小时压测解压产物目录、两个不同的 GitHub run ID，以及各自 GitHub API 导出的 run 元数据文件；核验 `conclusion=success`、`status=completed`、`head_sha`、平台工作流路径（含名称时一并核对）和 `workflow_dispatch` 手动事件。独立复算 240 个分钟窗口加终态行、时长与频率、累计行数、240 轮突发/恢复/6720 条审计、丢失、采样计数与文件摘要；CPU 比例、绝对 RSS/增长、P99、最大延迟和积压仅输出原值与非产品指标提示，不作硬门槛。短测、缺字段、物理矛盾或计数错误拒绝；始终输出 JSON，退出码 0/1，可用 `--output` 保存。仅标准库。[单测](test_stress_report.py) | P4.05 四小时压测独立验收报告 |
| [qualify.py](qualify.py) | 同一 --root 和 --commit 下，prepare 固定测试程序，soak 执行资源与重连测试，desktop 验 Windows 包，gate 汇总工作流前置任务和实测证据。gate --local-dual 以本机双端原包实测替代缺席或跳过的两项专用作业，--commit 须为完整 SHA，RESULTS 仍须提供同提交其余 CI 结果。正式包用 prepare --release，短测用 soak --seconds 30。[单测](test_qualify.py) | M8-01、03、06 |
| [stability.py](stability.py) | 给定 --test-bin 指向 runtime_e2e 和 --seconds、--interval、--output，默认仅试测。--max-rss-growth-mb 与 --max-handle-growth 同时给出才执行资源门。[单测](test_stability.py) | M8-01 |
| [candidate_gate.py](candidate_gate.py) | --manifest 读取候选清单，--expected-commit 及 --output 绑定提交并保存结果。[单测](test_candidate_gate.py) 检查跨提交、缺项、指标和包校验。 | M8-06 |
| [check_golden.py](check_golden.py) | CI 用 --commit 绑定完整提交号。固定 10 个 golden、MF4 和 ELF 文件的路径与 SHA-256。可用 `--report tmp/golden.json` 新建差异报告，目录须已存在，拒绝覆盖和向夹具目录写入。[单测](test_check_golden.py) 覆盖缺失、变更、额外文件和输出保护。 | M8-04，CI golden 保存按提交区分的报告 |
| [package_release.py](package_release.py) | 本机 release 构建可用 --installation-report 保存安装及卸载证据。Python ≥3.11，`--bin-dir target/debug --out tmp/openape` 打包，`--verify tmp/openape` 核验可信包并在本平台分别启动演示与 ASC 回放，通过包内 CLI 校验工程、DAQ 帧数和丢帧计数。删除隔离副本后核对外部 v1 配置和用户文件。Linux 另比对首页与包内文件。跨平台指定 `--platform windows` 仅核验文件。[单测](test_package_release.py) 随 Python 单测运行。 | M8-03 双平台回归测试包 |
| [desktop-smoke.ps1](desktop-smoke.ps1) | Windows 图形会话运行 `powershell.exe -NoProfile -ExecutionPolicy Bypass -File script/desktop-smoke.ps1 -BinDir tmp/openape -OutputDirectory tmp/desktop-smoke -VerifyEditor -VerifyWorkspace`，可用 `-VerifyAssistScript` 在宿主机本地输出目录追加无写权 Lua 试运行、拒绝、部署与回退核验，需同目录 worker。另可单独使用 `-VerifyTimeline` 验证配置脱敏、切页恢复、内存读取、混合批写、窗口消息悬停、暂停录制与时间轴导航。单独使用 `-VerifyArchive` 验证试验归档发布、重开、审批后变更拒绝及 MCP 回执脱敏。原组合验证错误配置定位与取消、F2 工况改名、端口占用、自启 UI/侧车 PID 与路径归属、真侧车强杀重启、关闭后无残留和端口保持。`-VerifyEditor` 隐含 `-VerifyWorkspace`，要求隔离的 1650×1025 客户区：核对标定页/混合页/观测页签、图表显隐与分组对话框，并在 F4 编辑器读取并修改 `cal_kp` 物理草稿 1.5→1.6，确认前无审计、确认后恰有一条 `0000c03f`→`cdcccc3f` 审计并留存截图，最后打开 cal_axis_x 网格再关闭，校验 UI 退出码为零；`-VerifyWorkspace` 另验空工程、CAN+DAQ 混合回放与 F6 窗口 MF4 保存/重开/回实时。`-VerifyAssist` 须使用独立演示会话，不可与 `-VerifyEditor`/`-VerifyWorkspace`/`-VerifyAdvanced` 同用，验证人工允许一次请求、接管、紧急停止、暂停与恢复审批、手工和 MCP `calibration_selection` 同通道跨页去重、本机 MCP `calibration_write` 拒绝与写入、`session_status` 查询、`workbench_group` 建组并在分组对话框核对目标组，以及仅写入产生一条 AI 审计。CI main 手动勾选 desktop，使用标签 openape-desktop 的 Windows x64 交互 runner 和 Python ≥3.11。 | M5-13 本机，M7-02 待隔离 runner 协作急停步骤须等待审控件稳定并复核位置，移动或重叠时停止。 |
| [check-ui-boundary.py](check-ui-boundary.py) | 检查工作区本地依赖图，核心、CLI 和 daemon 不得依赖工作台、桌面数据源、进程壳或界面，工作台与进程壳只用 std。[单测](test_ui_boundary.py) 使用 `python3 -B script/test_ui_boundary.py`。 | CI lint，RH-05 |
| [verify-mf4.py](verify-mf4.py) | M5-02 第三方互测：`uv run --no-project --with asammdf python script/verify-mf4.py` 用 asammdf 读 `fixtures/mf4/golden.minimal.mf4`，核对 MDF 版本、通道、时间轴与 5 条样本。 | M5-02，手动/互通复验 |
| MF4 标准事件专项 | [format-mf4 events](../crates/format-mf4/tests/events.rs) 以 `--features asammdf-interop` 经 uv 调用 asammdf 8.8.32 双向验证标准 EVBLOCK（asammdf 读本仓事件，本仓 Reader 读 asammdf 写出的 marker/trigger），并核对 EVBLOCK 字节布局与 mf4-rs 读回；[live_recording](../crates/desktop-source/tests/live_recording.rs) 设 `OPENAPE_ASAMMDF_INTEROP=1` 时由 asammdf 读带暂停事件的录制，核对通道单位、样本、时间戳与暂停事件；golden/readback 另核对字节稳定与 mf4-rs 读回。 | CI lint，命令见 .agents/rules/commit.md 第五节 |
| [check-capabilities.py](check-capabilities.py) | 将 [能力清单](capabilities.json)、Rust 静态登记、[独立入口与权限基线](capability-baseline.json) 及实际 MCP 工具逐项对照。核验协议类型、输入约束、脱敏、按钮、审批与纯视觉豁免。使用 `--require-complete-events` 执行具名审批、查询、本地工具、路由与两侧字节输入回归，禁止以离线清单替代执行。支持 `--openape`、`--tools-json` 和 `--capabilities`。 | CI lint，P10.05c 与 P10.21a |
| [test_check_capabilities.py](test_check_capabilities.py) | `check-capabilities.py` 纯标准库单测：正例覆盖当前协议、注册表、能力清单与实际工具契约，负例覆盖缺工具、额外工具、协议与注册表漂移、未分发或多余分支、任意字符串诱饵、契约破坏、桌面权限或入口缺失、缺测试属性、事件缺口、未说明豁免、重复 ID 与仓库外路径。 | CI lint，P10.05c 静态门禁；`python3 -m unittest discover -s script -p 'test_*.py'` |
| [script_bench.rs](../crates/script/examples/script_bench.rs) | `cargo run --release -p openape-script --example script_bench -- --tier bench --engine inproc --ticks 10000 --warmup-ms 2000` 单跑一轮，输出一行 JSON | M9-03 基准（由 script_bench.py 驱动） |
| [gui_capture.rs](../crates/daemon/examples/gui_capture.rs) | 仓库根目录用 Bash 执行 `cargo run --locked -p openape-daemon --example gui_capture -- --demo --state-dir tmp/gui-state > tmp/capture.txt` 复采，固定对比使用仓库已存输入。 | M7-03 演示采集 |
| [gui_spike.py](gui_spike.py) | Windows Python ≥3.11，`python script/gui_spike.py egui show`。候选 egui、cpui、gpui、nsh。可加 `--release`，动作 check、test、build、show、frames（300 个间隔）、bench（2 秒预热，10 秒采样）、summary（汇总仓内 Rust 1.100.1 三轮原始记录）。交叉构建附加 `--target x86_64-pc-windows-gnu`。输出位于 tmp/gui-build 和 tmp/gui-target。 | M7-03，Windows CI 对四个候选分别运行 test |
| [Invoke-Mixed.ps1](gui_bench/Invoke-Mixed.ps1) | Windows 串行跑 egui 与 GPUI 五个混合场景，默认三轮。见下方 GUI 复测。 | D-34 补测 |
| [gui_mixed.py](gui_mixed.py) | 校验每批序号、过滤、DTO、轮询对数、读回数，输出逐轮 CSV 与中位数。 | D-34 补测 |
| [Invoke-GuiBench.ps1](gui_bench/Invoke-GuiBench.ps1) | bench 调用的 Windows 计数器探针。可附加 `--presentmon 路径` 与 `--power-csv 路径`（外部功率计持续记录 timestamp、watts）。[自测](gui_bench/Test-GuiBench.ps1) 用 `powershell.exe -NoProfile -ExecutionPolicy Bypass -File script/gui_bench/Test-GuiBench.ps1`。 | CI 自测，M10 复测 |
| [regression.py](regression.py) | `list --json` 列出矩阵（含两客户端事务回归），`run` 执行本机必跑项，`aggregate --platform linux --platform windows --report-dir tmp/regression` 汇总同一提交。Linux 需 vcan、建链权限和下表的 socketcand，先在 ui 执行 npm ci。默认矩阵先构建前端再运行 vcan；单选 vcan 时需自行先构建 ui/dist。 | M5-36/37 双平台 |
| [test_regression.py](test_regression.py) | `python3 -B -m unittest discover -s script -p 'test_*.py'` 覆盖缺失、跳过、零执行、失败和提交不一致 | 回归入口自测 |
| [daemon-smoke.py](daemon-smoke.py) | 构建 debug daemon 后运行，分配回环端口、检查健康响应、回收进程。Windows 重定向输出时与 CI 一样设置 `PYTHONIOENCODING=utf-8`，回归报告同样适用 | Windows 启动检查 |
| [script_bench.py](script_bench.py) | M9-03.10/11 三档脚本基准驱动：一轮一个进程、默认 5 轮，三档 × 批处理/逐帧 × 进程内/工作进程矩阵，收原始 JSON 与最差轮余量。先 `cargo build --release --locked -p openape-script --example script_bench --bin openape-script-worker` 再 `python3 script/script_bench.py run --exe target/release/examples/script_bench --worker target/release/openape-script-worker --out tmp/script-bench/linux`。Windows 侧把两个 exe 复制到 Windows 本机目录（跨 `\\wsl.localhost` 的 UNC 路径会偶发启动失败）后用同一命令跑。 | M9-03 三档基准 |
| [script_calibrate.py](script_calibrate.py) | M9-03.09 资源标定驱动：`empty`/`cold`/`warm`/`steady`/`coexist` 各 5 轮 + `limit` 单跑，一轮一个进程，收原始 JSON、汇总与机器信息（`.NET Process.TotalProcessorTime`，不再恒 0）。先 `cargo build --release --locked -p openape-script --example script_calibrate --bin openape-script-worker` 再 `python3 script/script_calibrate.py run --exe target/release/examples/script_calibrate --worker target/release/openape-script-worker --out tmp/script-calib/linux --warmup-ms 2000 --ticks 500 --clean-cache` | M9-03.09 资源标定 |
| [test_script_link.py](test_script_link.py) | 校验固定节拍 UDP 单调时间、窗口边界和上游帧计数。 | 脚本短回归 |
| [script_link.py](script_link.py) | M9-03.12 真实链路 UDP 驱动：真实 `perf_udp` 发帧、真实 `openaped` 收帧进脚本宿主，预热 2 s / 采样 10 s / 5 轮、原生与脚本交替，按批号对账并排空，单列上游未发齐、内核丢失与脚本新增丢失。复现：`python3 script/script_link.py --openaped target/release/openaped --openape target/release/openape --sim target/release/examples/perf_udp --worker target/release/openape-script-worker --rounds 5 --duration 10 --warmup 2 --out tmp/script-link/release` | M9-03.12 真实链路 |
| [script_tasks.py](script_tasks.py) | M9-03.15 固定任务集：`verify` 把 `fixtures/script-tasks/` 的脚本喂给 `openape script check --raw-json` 与 `openape script verify`，核对工具判定与登记一致（当前 10/10）；`cost` 读独立验证者的生成成本台账，样本不足不下结论 | M9-03.15 工具验收 |
| [check-links.py](check-links.py) | 校验 docs/（+cairn/）全部 Markdown：跨文件链接目标存在、站内/跨文件锚点与 GitHub slug 一致；递归含子域、跳过 archive_docs_v* | 提交门禁（命令单一源 `.agents/rules/commit.md` 门禁流水线节） |
| [check-frontmatter.py](check-frontmatter.py) | 校验 docs/ 每篇 frontmatter 必填 4 项（type/status/summary/updated）与 status 枚举 | 提交门禁（同上） |
| [check-markers.py](check-markers.py) | 校验方案状态标记两格式（行内简记=链接、块记=小标题+callout）结构 | 提交门禁（同上） |
| [check-commit-msg.py](check-commit-msg.py) | 校验提交信息 Conventional Commits（结构/宽度/行数/footer/豁免清单） | 由 [.githooks/commit-msg](../.githooks/commit-msg) 钩子调用 |
| [../.githooks/commit-msg](../.githooks/commit-msg) | 钩子薄壳：定位仓库根 → 四级探测 python → 调用 check-commit-msg；全不命中时告警放行——该输出 = 门失效须修环境 | git commit 自动 |
| [fetch-cdf-xsd.sh](fetch-cdf-xsd.sh) | 取 ASAM CDF 2.0.0 规范 XSD 到 `tmp/cdf/`，按固定 sha256 校验后安装；XSD 不入库的理由见 [D-26](../docs/decisions.md#d-26-cdf-规范-xsd-随夹具入库) 更正段 | 手动（复核实现依据、搭环境时） |
| [vendor-a2ltool.sh](vendor-a2ltool.sh) | 从上游 `DanielT/a2ltool`（默认 tag v3.4.2）重新生成 `vendor/a2ltool-dwarf`：只复制 `src/debuginfo/`、`src/symbol.rs` 与双 LICENSE，复制后打印 diff 核对口径 | 手动（升级上游时） |
| [xcplite-interop.sh](xcplite-interop.sh) | M5-12 互通验收：构建 XCPlite（MIT，`tmp/XCPlite`，缺则提示 clone `github.com/vectorgrp/XCPlite`）→ 起 `hello_xcp` 从站（UDP 5555，CTR 头）→ 算 `global_counter` 符号偏移 → 跑 `#[ignore]` 互通测试。依赖 cmake/gcc | 手动（互通复验时） |
| [perf-loopback.py](perf-loopback.py) | Linux UDP 基线。先运行 `cargo build --locked -p openape-daemon -p openape-cli` 和 `cargo build --locked -p openape-sim-ecu --example perf_udp`，再运行 `python3 script/perf-loopback.py`，输出 `tmp/perf-loopback/report.json` | M5-19 本机复测 |
| [perf_etw.py](perf_etw.py) | Windows 固定核四档 CPU 离线复算。用 `python3 -B script/perf_etw.py 证据目录 --seconds 10` 读取 inputs.json、done.json 与 raw-10.jsonl（另支持 30 秒）。校验五轮配对、时间与丢失，输出含分档增量和逐项判定的 JSON。无效、噪声、需复测或回退均非零退出。[单测](test_perf_etw.py) | M9-05.10 本机复核，独立于 Criterion |
| [perf-gate.py](perf-gate.py) | M5-19 L3 Criterion 门：同机同配置分别跑固定基准提交与当前提交的 `daq_layout_decode` / `header_mode_unwrap_all` / `encode_row`；严格校验三项数据与基准集一致，缺数据判红；夜间连续超容差失败、噪声返回复测码，PR 只做冒烟报告 | `ci.yml` 的 `perf-smoke`（PR）；[nightly-perf.yml](../.github/workflows/nightly-perf.yml)（夜间/手动，固定 runner 标签 `openape-perf`） |
| [test_gui_spike.py](test_gui_spike.py) | GUI 回调分位数、重复样本和 GPU 缺测处理 | 同下方 Python 单测入口 |
| [test_perf_gate.py](test_perf_gate.py) | `perf-gate.py` 纯标准库单测：Criterion 解析、连续越界、噪声复测、缺数据判红、符号链接与非有限值防护 | `python3 -m unittest discover -s script -p 'test_*.py'`；`perf-smoke` 与夜间探测先跑 |
| [test_perf_loopback.py](test_perf_loopback.py) | 构造 UDP 接收队列溢出，并验证缺少或存在多个套接字时拒绝给出读数 | 同上，限 Linux |
| [verify-all.sh](verify-all.sh) | 一键门禁：check-links / check-frontmatter / check-markers + 钩子活性双探针（坏信息必拒、好信息必过）；固化自 M0 迁移期探针 | 手动（全量门禁、环境或钩子变更后） |

本机完整采样使用 `cargo bench --locked --bench daq_layout_decode --bench header_mode_unwrap_all --bench encode_row -- --noplot`。夜间基线单一配置点为 [nightly-perf.yml](../.github/workflows/nightly-perf.yml) 的 `OPENAPE_PERF_BASELINE`（完整固定提交 SHA，必须含三项 bench）；判定规则见[性能基线](../docs/14-performance.md)。PR 只运行 `python3 script/perf-gate.py smoke`，无需基准分支已有 bench。

## 外部构建件台账

> 集成测试依赖的外部构建产物：构建方式记一行，产物默认放 `tmp/`（不入 git）。

| 构件 | 构建方式 | 消费方 |
|---|---|---|
| socketcand 0.6.1（测试用，不入分发） | `git clone https://github.com/linux-can/socketcand.git tmp/socketcand` → `git -C tmp/socketcand checkout --detach 6dd5d33d4645ab221e8cd265c08607366e21ddf1` → 安装 Meson 和 Ninja → `meson setup --buildtype=release tmp/socketcand/build tmp/socketcand` → `meson compile -C tmp/socketcand/build socketcand`；产物 `build/src/socketcand` | `crates/bus-socketcand/tests/vcan.rs`（默认路径，或 `SOCKETCAND_BIN` 覆盖）；测试自带 vcan 缺席时跳过 |
| XCPlite（MIT） | 见 [xcplite-interop.sh](xcplite-interop.sh) | 同上 |
| ASAM CDF 2.0.0 规范 XSD（版权属 ASAM，不入分发） | 见 [fetch-cdf-xsd.sh](fetch-cdf-xsd.sh)：`--from <本地件>` 或 `--url <地址>` → `tmp/cdf/cdf_v2.0.0.sl.xsd`，按 sha256 校验 | `crates/format-cdf` 的实现依据；代码与测试不读它，缺席不影响构建 |

## GUI 复测

优先在 Windows 开发环境装 Windows SDK 的 fxc.exe，分别运行 `python script/gui_spike.py gpui frames` 和 `python script/gui_spike.py gpui bench`。替换候选名可测其余三项。用 `python script/gui_spike.py gpui summary` 复核归档数据。

WSL 交叉 build 两种 D3D11 后端时，分别将 GPUI_SHADERS_DIR 指向相同版本原生构建 OUT_DIR 内 16 个非空 cso 所在目录。也可在 Windows 用 D3DCompile 按对应 build.rs 的 8 组入口生成 vs_4_1 与 ps_4_1。官方 GPUI 输入为 shaders.hlsl，NSH 使用 GPUI Fast 构建脚本生成的 rounded_clip_shaders.hlsl。先用 check 生成后者。交叉 test 需要对应 target runner，测试本身不启动 D3D11 窗口。

### 混合负载

在 Windows 工作区根目录，依次对 egui 和 gpui 执行 `python script/gui_spike.py egui test --release`、`python script/gui_spike.py egui build --release`，将候选名替换为 gpui 即可构建另一套。交叉构建时两者都追加 `--target x86_64-pc-windows-gnu`，按上节准备着色器。原生 Windows 构建在 PowerShell 中执行 `& ./script/gui_bench/Invoke-Mixed.ps1 -Target ''`，Windows GNU 交叉产物则省略 -Target。默认输出 tmp/gui-mixed，不覆盖已有回调记录，另跑请传 -OutputDirectory。保持窗口可见、前台不操作，最后运行 `python script/gui_mixed.py tmp/gui-mixed`。短验可用 -Rounds 1 和 --rounds 1。

## 临时探针台账
- 2027-01-02：P10.22b 固定版分片交接专用，`python3 -B tmp/p10cloud/workflow/download.py --dir tmp/p10cloud/control/transfer1` 按作业与摘要下载，缺片返回 3。再用 `python3 -B tmp/p10cloud/control/merge.py transfer1` 复核已收回执并按原 ID 去重，输出剩余点和待审项，不产生正式评分。保留原分区和 `tmp/p10cloud/`，仅限本次固定计划。
- 2027-01-01：`tmp/p10clock/` 下的 switch.c、timing.py 和 paired.py 用于 Windows ETW 调度驻留时间与进程记账同步采样，control.c 和 control.py 独立验证周期负载。原始窗口的离线复核已固化为 perf_etw.py。
- 2026-12-26：tmp/collect26.py 校验指定 CI run、下载双端回归产物并生成 RESULTS 可用的 jobs.json；tmp/candidate26.sh 编排候选 prepare、golden、diagnostics 与双端 soak；tmp/cases26.py 补 diagnostics 用例与模拟类型；tmp/release26c.sh、tmp/quiet26.sh 与 tmp/fixed26.sh 跑双端 script_link 链路复测，tmp/fixed26win.sh 封装 Windows 侧调用。
- 2026-12-26：tmp/session26latest.py、tmp/session26windows.py 分别使用 Linux 和 Windows 候选包复验双 CLI 独占、强退与心跳。
- 2026-12-26：tmp/portprobe26/run.sh 配合 Windows 首次退出替身和真实 GPUI，验证就绪前换端口。
- 2026-12-26：tmp/oldintent26/repro.py 复现 8d74027 的 Windows 审计目录碰撞，对照并行与串行；tmp/matrix26.py 与 tmp/rec26/ 的 Recorder 客户端用于对比四档采集负载。
- 2026-12-26：tmp/session26probe.py 独立空目录运行 Linux 原包双 CLI，核互斥、释放、强退到期和心跳，脱敏结果见 tmp/session26probe.json。
- 2026-12-26：tmp/rc26.sh、tmp/long26.sh、tmp/release26.sh 编排双端候选与链路复测，tmp/save26.sh 预扫提交消息，tmp/gate26.sh 复跑本地检查。
- 2026-12-26：tmp/experience.py 按随包指南驱动真实 CLI，tmp/run-m9-win-link.sh 与 tmp/runlink26.sh 调用双端 script_link.py，tmp/check26.sh 编排本机门禁。

> 单/双次使用的诊断代码记一行（日期/内容/用途/次数）；跨会话累计 3 次的探针升级固化进本目录。写探针前先查本表。

- 2026-11-04 `m0-probe.sh`：迁移期门禁+钩子双探针（多次使用）→ 2026-11-08 固化进 `script/verify-all.sh`，原件留 `tmp/`。


- 2026-12-20 D-33 一次性探针：tmp/up-fxc.c 用 Windows D3DCompile 编译两组着色器，tmp/up-debug.ps1 定位启动失败。常规复跑和数据汇总见 GUI 复测。

## P10.19 增量与固定机复测

源检查遍历 crates 下各包 src 的 Rust 文件。新文件超过 800 行或旧超限文件再增长会失败。同名父模块拆出更小文件时，至少九成非空行须在父模块同步移除。按函数名对比分支记号数（条件、循环、逻辑运算、匹配臂、问号），从 20 起拒绝新增或增长。仅整函数为单层无守卫枚举映射且每臂只返回字面量或 ReadKind 静态变体的 capability() 时按表处理，穷尽性与 ID 仍由编译和能力门核验。连续 24 个含代码的归一化行重复次数增加、Result 字符串错误签名增加也会失败。这些是词法预警，可能受宏、同名函数或搬迁影响。完整行为依赖具名 Rust 回归。手动实窗须在目标缩放下分别运行，缩窗后恢复原尺寸，不能从一次截图推断跨屏通过。

在受信的六物理核、每核两个逻辑处理器的 Windows x64 固定机，使用可启动 ETW 的 Python 3.11+，不要使用 -O。预先在 tmp/tools 放入受信的 release perf_udp.exe、rec26.exe 和 switch.exe。perf_udp 来自 sim-ecu 同名 example。录制端与模拟器随工作区构建，用 `cargo build --locked --release --target x86_64-pc-windows-gnu -p openape-daemon --example rec26 -p openape-sim-ecu --example perf_udp` 获取两个 examples 可执行文件。MinGW 可用 `gcc -O2 -municode script/perf_fixed/switch.c -ladvapi32 -lole32 -o tmp/tools/switch.exe`。两版须提供不同提交的原包与 SHA256SUMS。退出其他测量和编译进程后执行 `python -B script/perf_capture.py --base tmp/base/windows --current tmp/current/windows --tools tmp/tools --seconds 10 --out tmp/paired`，输出目录必须不存在。模拟 ECU 建链时可用同物理核两个逻辑线程，收到首帧后即绑回原单逻辑核，核验后才预热和测量。采集端使用宿主本地临时卷，保留输入摘要、绑核、启动失败和所有窗口。必要时用新目录复测 30 秒。按 perf_etw.py 原规则判定，CI 的负例与 Linux Criterion 不能替代本次固定机结果。

## WSL 在有限空间内运行构建

`python3 -B script/wsl_budget.py --host-drive D --build-root /mnt/openape-build --check` 仅检查。盘符填 Ubuntu 虚拟磁盘实际所在卷，路径填已有的独立 Linux 构建卷挂载点，示例路径需替换。脚本不创建卷，不改发行版设置。构建卷应在仓库外可见，避免脚本沙箱工作目录暴露仓库路径。去掉 `--check` 并追加 `--` 和待执行的命令及参数即可受保护运行。自测用 `python3 -B script/test_wsl_budget.py`。

构建卷容量上限 56 GiB，保留 6 GiB。WSL 根卷保留 40 GiB，宿主发行版盘和 C 盘分别默认保留 80 和 24 GiB，同盘取大。每 5 秒复核挂载和空间，检查失败终止作业进程组。Cargo 产物和临时目录指向构建卷，默认关闭增量与开发、测试调试符号。主动脱离进程组、自行指定输出目录，以及其他进程在检查间隔内的写入不受此工具限制。受限卷只能限定写入卷内的文件。仓库外工具、下载缓存和 Windows 临时目录仍要监测所在盘。
