# AGENTS.md

OpenAPE —— Rust 开发的开放汽车标定工具：headless daemon 加 Windows 桌面（GPUI + GPUI Kit，保留 Tauri 壳对照）与独立网页端，XCP-on-CAN 采集与标定写入，ELF / A2L / DBC 解析，桌面与网页共享 daemon 协议；远程访问与认证由前置网关承担，见 [13-deployment](docs/13-deployment.md)。当前状态：M4 已完成（17/17）。原 M5 已完成 15/35，含录制回放、模拟 ECU、UDP 与 XCPlite 互通、Linux CI。RH-01 已完成，workspace 0.5.0（尚未发布，M5-30 打通协议第二接缝，M9-01 完成统一适配模型与版本化观测，M9-02 完成配置驱动接入与变更守卫，M9-03 完成 Lua 5.4 脚本宿主、隔离与转接开发辅助）。此前分层设计见 [11-architecture-layers](docs/11-architecture-layers.md)，进度以 todo.todo 为准。
2026-12-20 排期更正：首版目标 v0.4.0，旧任务编号保留，按 todo.todo 所在阶段归属。M5 工程基础（M5-30 已完成协议第二接缝与无 Bus 假设备回归，M5-18 分类归档完成，历史六项变异均已杀，4b58946 全仓含补跑共 1345 点，789 已杀、270 存活、286 未覆盖，M5-19 本机基线与性能门已落地，远端复测和夜间启用待验；RH-07 Linux 和本机 Windows GNU 跨进程验收通过，M5-28 与 M5-31 完成，M5-29 已区分不支持枚举和空列表，ZLG 自动发现仍受 SDK 限制，M5-20 与 M5-34 已通过 Windows MSVC 启动及门禁接入验收，M5-35 本机 Windows 适配层通过，M5-37 78a9edf 本机两端 1202 项通过且无跳过，10e0b7c 暴露的 vcan 快照夹具冲突已隔离，本机并行 20 轮通过，3e66d7b 托管双端 1205 项通过且无跳过，1603e84 本机双端 1210 项通过且无跳过），M6 核心能力（M6-01 场景与 RH-03 独占事务已接入，RH-06 已统一 XCP 与 CAN 观测量 ID，D-25 回放时间原点已统一，M5-21 工程装载与 M5-32 配置读写已接入，M5-33 支持只读 ECU 差异档案，M5-22 已接入运行时连接与采集重配，M5-27 已接入写权租约与审计，M5-23 支持 --demo，M5-24 支持 DBC 与 XCP 同流观测，M6-02、M6-03 Linux 与 Windows GNU 原生运行通过，批量写支持逆序恢复与未恢复项报告），M7 工作台与桌面，M8 候选包，M9 现场扩展与 AI 适配，M10 集中人工验收。M5～M9 采用自动化验收，优先通过 GitHub Actions 验证 Ubuntu 与 Windows。CI 已配置 Ubuntu 与 Windows。Windows GNU 目标全工作区（排除 Linux 专属 SocketCAN）交叉 Clippy 通过，Windows MSVC CI 已链接 daemon 和工作台。0381fd6 的 Ubuntu 回归和 Windows 健康检查已通过，Windows 格式回归因 CRLF 失败，夹具换行固定后 3e66d7b 复跑通过，M8-04 与 M8-05 已验。ZLG 真机待验证，Windows 本机真 sidecar 已验证冲突避让、重启与退出。M7-03 决策完成（D-35 更正为 GPUI + GPUI Kit，RH-05 已拆出纯 std 工作台、tonic 数据源与 Windows 面板，M5-25 已接入 DAQ 解码投影和混合选量，连接配置面板已接入），Windows 桌面优先，Web 独立保留、低优先级维护。WEB-01 本机 Chrome 连续三轮通过写权、取消、单次审计与曲线测试。桌面可配置 DAQ 并显示 CAN 和 DAQ，M5-13 与 M5-26 已通过本机演示验收，M7-01 本机通过空工程、混合曲线、F4 及 F6 单路窗口录制重开，M7-02 待隔离桌面，M5-25 已验证主题切换与空闲负载，M8 已在 Linux 和 Windows GNU 验证演示与回放包、100 次重连及录制写满故障。M8-02 两端已通过真实进程强杀恢复与已完成 MF4 重开，便携包已验外部配置和数据保留。双端 120 秒录制重开和资源试测通过，本机双端 release 便携包、窗口重开和准入负例已验，1603e84 本机双端 8 小时长测与百次重连通过，b0600d0 托管 CI 1210 项与独立 Web 回归通过，托管双端 release 原包在本机复跑 8 小时与 MSVC 桌面回归均通过，M8-01、03 已验。仓库自托管 runner 为 0，M7-02 和 M8-06 缺 candidate-desktop 与 endurance 两项专用作业，尚未完成候选准入。CDF 按 2.0.0 实现，2.1.0 差异未验、轴引用未支持。真机检查 M5-08 归 M10，M5-30 并入 M9，RH-02 暂缓。
2026-12-23 排期更正：现场扩展与 AI 适配提升为首版前置 M9，包含统一适配模型、配置驱动接入、内置高性能脚本、工具配置 skill 与独占会话、实时链路、诊断套件和厂商试点；M9 全部完成、M9-06 诊断证据齐全并按最终提交重跑 M8-06 后，才进入 M10 初版产品集中人工验收。M10 保持为最后一个待办；不进入 M9 的待触发候选列在其前但不阻塞 M10。
2026-12-26 更正：按 todo.todo 新口径，M5～M9 软件验收允许 WSL、Windows 宿主机及模拟 ECU，专用 runner 可由本机等价证据替代，保留现有 CI。双设备现场试点移到 M10-HW，交付前须真机核验。M9-02/03 已勾选，集成审查问题仍待收口。
2026-12-26 补充：M5-29 软件检查通过。M9-04 已接入独占交互、CLI 指南与桌面接管，M9-05 已接入有界订阅和曲线降采样，均待完整验收。候选支持本机双端核验，尚未准入。
2026-12-26 更正（d8b975d，CI 51879808286 通过）：M7 完成，M7-02 经受控 Windows 桌面原包验证（tmp/rc26a/desktop.json）；双端 release 原包安装与演示/回放/卸载保留通过（tmp/rc26a/installation-{linux,windows}.json）；双端真实 UDP 各 5 轮脚本新增丢失与事件空洞均为 0 但上游未发满（tmp/{linux26b,win26b}/summary.json）。M8-06 未完，双端 8 小时长测在跑，不得标过；M9-04~07 部分，均未勾选，M9-05 重连连续性与分档性能待验。
2026-12-26 补记：f932068 已补接管防竞态、回执去重、双模拟链路写回与恢复。有状态脚本遇广播缺口暂停，双端固定节拍各五轮独立复测无脚本新增损失，跨拍与压力失败见 docs/17-script.md。候选准入增加逐平台诊断与随包指南回执校验，完整准入待验。
固定工具链 Rust 1.100.1，依赖更新见 D-33，内部裁剪包沿用工作区 Rust 下限。MF4 已迁到 mf4-rs 5.2.0。
开发环境：WSL2 Ubuntu-24.04（OpenBitFun WSL 工作区），Windows 侧保留 ZLG 真机验证。

仓库存在 cairn/ 时先读其规则文件（cairn/RULES.md），否则跳过；知识/教训沉淀唯一走 cairn，未安装时由各规则文件的「经验与坑」节就地承担。

## 阅读顺序

1. 先读本文件。
2. 目录级专属约束见 `docs/AGENTS.md` 与 `script/AGENTS.md`，读取对应目录下文件时自动生效。
3. 按需阅读 `docs/` 文档（地图 docs/README.md）：需求基线 requirements → 总纲 00-overview → 选型 decisions。

## 文档协作规则

- 改动前判断用户要「讨论/建议」还是「直接改文档」；说「先看看/先评估」时先给分析，别直接重写正式文档。
- 纠正过往判断时追加更正说明，不静默覆盖。
- 未经确认的判断不写成既成事实。

## 协作约定

- 与用户交流一律使用中文
- 所有下载的文件和临时的脚本，都放入项目根目录的 tmp 下，tmp 不入 git 追踪
- 指令若与仓库文档或既有约定不符，先指出冲突点、说明取舍，再执行
- 项目状态发生变化时，同步更新本文件状态段，避免误导后续会话
- 提交格式规范见 `.agents/rules/commit.md`，仅在准备 commit 时读取；提交相关教训须登记于该文件「经验与坑」节
- 门禁命令与脚本触发方式的单一源分别在 `.agents/rules/commit.md` 与 `script/scripts.md`，他处一律指针回指

## 仲裁（skill 冲突裁决）

- 优先级：**项目内实际约定 > 项目级 skill > 全局 skill > 通用规范集**
- Rust 语言规范以 rust-* 系列 skill 为准（rust-best-practices / rust-async-patterns / rust-testing）；与项目约定冲突时按上行优先级裁决
- 知识/教训沉淀唯一走 cairn；各 skill 的沉淀机制不并行使用

## 质量门禁（提交前）

- 门禁命令单一源见 `.agents/rules/commit.md` 门禁流水线节（cargo fmt/clippy/test/audit + 文档三检查 + commit-msg 钩子）
- 依赖版本只钉 workspace 根 Cargo.toml 一处；升级后必须跑全量测试 + `cargo audit`，勿随手升级
