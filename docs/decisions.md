---
type: adr
status: accepted
summary: "OpenAPE 决策记录（D-xx 单文件形态）；含 D-36 统一适配模型、D-37 配置驱动接入与变更守卫、D-38 现场脚本采用内嵌 Lua 5.4"
updated: 2027-01-01
---

# 决策记录

单文件形态（约 10 条以内）；超过 10 条拆 `adr/` 一篇一文件。需求"做什么"见 [requirements.md](requirements.md)，本文只记"为什么这么选"。

> 现状（2026-12-20）：已 33 条（含 D-28 草案），超阈值。拆分需迁移全部 `#d-xx` 锚点与外部引用，风险高于收益，故并入 M1 文档工作一并处理，此处登记为技术债，不静默破例。

## D-01 协议与范围

- 状态：已决策
- 日期：2026-11-04
- 规范位置：[requirements.md](requirements.md)
- 背景：标定协议可选 XCP on CAN / CCP / XCP on Ethernet / 私有协议；标定量存在只读与可写两档。
- 决策：XCP-on-CAN 先行，传输层留 trait，Ethernet 后补；范围 = DAQ 采集 + 标定写入 + 页切换，flash 刷写不进任何近期里程碑；CCP 不支持。
- 依据：XCP 是 ASAM 现行标准、生态主流；以太网硬件门槛高会拖慢落地；刷写工作量数倍于采集标定且风险高。
- 影响：`xcp` crate 以 CAN 传输为主形态；BUS trait 必须先行于协议层。

## D-02 信息源三能力

- 状态：已决策
- 日期：2026-11-04
- 规范位置：[00-overview.md](00-overview.md)
- 背景：变量信息获取方式有运行时直读 ELF、生成 A2L 统一通道、旁车清单三种路线。
- 决策：三能力全要——ELF+DWARF 前端、A2L 前端、ELF→A2L 导出；标记约定 = 自定义 section + DWARF struct 轴关联 + 旁车 YAML（单位/量程等展示属性）。
- 依据：统一 IR 后 A2L 逻辑全复用且可导出给 CANape/INCA 互操作；section+DWARF+旁车是商业 ELF 转 A2L 工具的成熟路数；纯命名前缀表达不了 Curve/Map 轴点与单位。
- 影响：`format-elf` 需设计 section 名与旁车 schema；轴点注记语法是最大设计风险，开工前出 RFC 与 golden 样例（todo M0-5）。
- 更正说明（2026-11-05）：**旁车 YAML 不再作为语义来源**——单位/量程等展示属性只在带 A2L 时提供，仅 ELF 档一律显示 raw；标记约定只保留自定义 section + DWARF struct 轴关联，用户手动轴值绑定归本软件工程配置。取舍理由与替代口径见 [D-13](#d-13-信息源两档输入与写入安全)。
- 更正说明（2026-11-05，M3 开工前）：**自定义 section 标记与用户显示属性一并撤销**，ELF 档只做基本功能，完整语义必须由 A2L 提供。理由：D-13 已把角色判定交给用户、把语义层收归 A2L 档，section 标记失去承载对象，只剩「来源注记」用途，用 `MOD_PAR` 的 `COMMENT` 即可，不必发明新关键字（自定义 block 在 `a2lfile` 严格模式下要么被拒要么静默丢失）；用户显示属性是被否掉的旁车 YAML 的显示子集，维护成本同 A2L 却想省掉 A2L，且与 A2L 的 `COMPU_METHOD` 形成双源。随之澄清第三项：**DWARF 只给维度（事实），轴归属是猜测**——`float cal_map[4][3]` 的 4×3 可信，哪维用哪个符号当轴不可信，故轴归属一律由工程配置给出（10 号 RFC）。
- 验证结论（2026-11-05，M0-4 spike）：**ELF 前端不自研 DWARF 解析，复用 a2ltool 的 `debuginfo` 逻辑**。上游该模块全为 `pub(crate)`（lib 目标存在但只导出 `fuzz`），fork 后把 `debuginfo`/`symbol` 提为 `pub`、模块内 `pub(crate)` 改 `pub` 即可当库用——4 文件 52 行、纯可见性调整、无逻辑变更。实测能取到名/地址/大小、数组维度与 stride、结构体成员偏移、位域、枚举值与成员自动展开，同名 static 以 `is_unique=false` 标出。A2L 侧同样可行：`a2lfile` 走"模板 → 改 → 写 → 读回"，`AXIS_DESCR COM_AXIS` + `AXIS_PTS_REF` 的轴归属写读回完整保留，新增对象用 clone 模板条目 + `set_name` 即可（构造函数多为 `pub(crate)`）。注意三点：迭代器给叶子级（需自行分层顶层与成员）、`-O2` 折叠掉的变量静默缺失、无 `.debug_info` 时的报错文案可直接复用为加载体检提示。细节见 `tmp/spike-m0-4/REPORT.md`。

## D-03 平台与硬件

- 状态：已决策
- 日期：2026-11-04
- 规范位置：[00-overview.md](00-overview.md)
- 背景：CAN 硬件生态 Linux SocketCAN 零成本，Windows 商业驱动闭源收费；用户手头目标硬件为周立功 CAN-FD 卡。
- 决策：async Bus trait 统一抽象；起步后端 = socketcan-rs 4.0、socketcand 客户端（自研）、BLF/ASC 日志回放、ZLG 官方库 FFI（Windows/Linux 双端）；Vector/PEAK 后补。
- 依据：零商业依赖起步对开源项目 CI 与贡献者友好；ZLG 是实际在手硬件，FFI 成本可控。
- 影响：`bus` trait 从第一天带 FD 帧类型位与硬件时间戳；ZLG 后端 MVP 内交付（M5 实作）。

## D-04 UI 单套

- 状态：已决策
- 日期：2026-11-04
- 规范位置：[requirements.md](requirements.md)
- 背景：本地 GUI、本地网页、远程网页三种形态组合多。
- 决策：只做 headless daemon + Web UI：daemon 同时监听 localhost 与 LAN，本地打开即本地页，换 IP 即远程页；native GUI 不做。
- 依据：一套代码天然覆盖本地/远程双需求，避免双客户端维护。
- 影响：UI 技术栈为 TypeScript + uPlot，daemon 静态托管前端产物。
- 更正（2026-11-05）："native GUI 不做"已逆转，见 [D-21](#d-21-native-gui-决策逆转)；"daemon 同时监听 localhost 与 LAN"改为默认仅回环，见 [D-22](#d-22-远程接入由前置网关承担)。

## D-05 API 形态

- 状态：已决策
- 日期：2026-11-04
- 规范位置：[00-overview.md](00-overview.md)
- 背景：REST+WebSocket 与 gRPC+grpc-web 两案，权衡在调试门槛与强类型契约。
- 决策：gRPC（tonic）+ grpc-web 先行，proto 即契约；若流式调试难度不可接受，降级为 REST + WebSocket（DAQ 流走 msgpack/二进制帧）。
- 依据：强类型 IDL 对前后端一致性与未来多语言自动化控制端价值大；grpc-web 流式存在已知坑，降级预案前置到 M0-3 spike 验证。
- 影响：M0-3 spike 是 go/no-go 闸门；降级触发即改本文标记并同步 decisions。
- 验证结论（2026-11-05，M0-3 spike）：**主案成立，不降级**。Chrome headless 实测 tonic + `GrpcWebLayer` 的 server-streaming 20 帧全收、`grpc-status:0`、连跑 3 次一致，客户端 abort 后服务端 task 正确退出。三条实现约束并入 M2 约定：（1）tonic 0.14 用 `GrpcWebLayer` 替代已移除的 `tonic_web::enable()`，服务端须 `accept_http1(true)`；（2）**daemon 必须单端口同时提供静态页面与 grpc-web**——跨端口时 `CorsLayer` 覆盖不到 OPTIONS 预检（tonic 在路由前返回 400），浏览器侧必挂；做法是 axum 包 tonic service，注意请求体 `axum::body::Body → tonic::body::Body`、响应体反向转换；（3）长流靠 `mpsc::Sender::send` 返回 `Err` 判定客户端断开，需留 task 退出路径。细节见 `tmp/spike-m0-3/REPORT.md`。

## D-06 模拟器与怪癖机制

- 状态：已决策
- 日期：2026-11-04
- 规范位置：[requirements.md](requirements.md)
- 背景：开发期无真 ECU 依赖不可自动化；现成开源中没有完整的"多怪癖 ECU 模拟器"；ECU 怪癖种类繁多。
- 决策：`sim-ecu` = xcp-lite 内核（Vector 官方，Apache/MIT）+ 虚拟内存 + vcan + 怪癖注入配置；本项目怪癖兼容统一走外部声明式配置（TOML/JSON）填 trait 扩展点；诊断等未来协议同样走 trait 插件位，动态插件（WASM）后置。
- 依据：xcp-lite 是现成最专业的 slave 实现；配置式兼容满足"改配置不改代码"的开闭要求。
- 影响：sim-ecu 是 CI 全链路测试的依赖（M1 落地）；`cal-core` 扩展点设计优先级提高。
- 更正（2026-11-05，M0-2 spike）：内核假设不成立——xcp-lite 只有 XCP-on-Ethernet 传输层（Rust 侧传输层枚举仅 UDP/TCP，上游 C++ XCPlite 588 个文件同样无 CAN 传输层），不能充当 CAN 从站；sim-ecu 内核改为自研，见 [D-12](#d-12-xcp-on-can-从站自研)。本决策其余部分（虚拟内存、怪癖注入配置、vcan）不受影响。

## D-07 XCP master 复用

- 状态：已决策
- 日期：2026-11-04
- 规范位置：[00-overview.md](00-overview.md#复用与自研边界)
- 背景：XCP 无独立成熟 Rust crate；automotive（MIT，活跃）已实现 XCP master 与多 CAN 后端。
- 决策：`xcp` crate 基于 automotive 二次封装；其 adapter trait 若不能挂自研 ZLG 后端则 fork 抽层（M0-1 spike 裁决）。
- 依据：省掉最磨人的 DAQ 配置/页切换协议逻辑；协议行为另以 pyXCP 与 ASAM 标准对照。
- 影响：上游为单人维护，接口面收在 `xcp` crate 内部，不外漏；M0-1 裁决已出——**可外挂、无需 fork**，见 D-11。
- 更正说明（2026-11-05）：本决策的"基于 automotive 二次封装"已被 [D-16](#d-16-xcp-master-自研) 推翻——`xcp` 改为自研 master，automotive 降为**行为参考**，不再作为依赖。D-07 保留原判断以留决策轨迹。

## D-08 数据集格式

- 状态：已决策
- 日期：2026-11-04
- 规范位置：[requirements.md](requirements.md)
- 背景：标定 dataset 需要存储、对比、与既有标定资产互通。
- 决策：内部 dataset 文件用 JSON（diff/版本化友好）；MVP 加 DCM 只读导入（解析器自研）；DCM 双向后补。
- 依据：JSON 对 git diff 与工具链最友好；DCM 是 INCA/WinOLS 事实标准，只读导入已可打通存量资产。
- 影响：`format-dcm` 范围锁定为只读；dataset schema 需版本字段。
- 更正说明（2026-11-07）：**对外互通格式由 DCM 改判为 CDF**，见 [D-24](#d-24-数据集对接格式改判-cdf)。"内部用 JSON + 只读导入 + schema 带版本字段"三条不变；改的只是"读哪种外来文件"。D-08 原文保留以留决策轨迹。

## D-09 仓库形态

- 状态：已决策
- 日期：2026-11-04
- 规范位置：[00-overview.md](00-overview.md#workspace-拓扑规划)
- 背景：单 crate 与 workspace 之争；许可影响商业集成意愿。
- 决策：Cargo workspace 按 00 总纲拓扑分 crate；Apache-2.0 OR MIT 双许可；README 中英双语。
- 依据：crate 边界即依赖隔离边界（呼应 D-07）；双许可最大化采用面且与全部选定上游兼容。
- 影响：新 crate 必须登记进 00 总纲拓扑表。

## D-10 沉淀层治理

- 状态：已决策
- 日期：2026-11-04
- 规范位置：[../AGENTS.md](../AGENTS.md)
- 背景：接入 project-cairn 沉淀项目知识；其 init 默认 `git_policy=ignore` 的忽略块会把根 AGENTS.md 一并拖出 git，且默认无"沉淀层自建仓库"机制。
- 决策：`cairn/` 与 `.cairn/` 不入本项目 git（忽略块收窄到这两个目录，**不含 AGENTS.md**）；`cairn/` 内部自建独立 git 仓库跟踪知识历史；根 AGENTS.md 保持 tracked，cairn 规则正文下沉 `cairn/RULES.md`（untracked 侧），根文件只留一行条件声明；CLAUDE.md 桩不建。
- 依据：AGENTS.md 共享面协议——它是项目资产，任何 skill 不得将其拖出 git；知识历史与代码历史关注点不同，独立仓库互不干扰。
- 影响：毕业 provider 暂缓对接（首次毕业时配置）；各规则文件坑登记的详情指针从"就地展开"切换为"另存 cairn/ 知识专题文档"。

## D-11 automotive 后端外挂裁决

- 状态：已决策
- 日期：2026-11-04
- 规范位置：[00-overview.md](00-overview.md#复用与自研边界)
- 背景：D-07 留待 M0-1 spike 裁决——automotive 的 adapter 机制能否挂自研 ZLG 后端，不能则 fork 抽层。
- 决策：**无需 fork**。`CanAdapter` 为公开阻塞式 trait（send/recv 必需，其余带默认实现），外部 crate 直接实现；`AsyncCanAdapter::new<T: CanAdapter + Send + 'static>` 泛型收值起 worker 线程，`XCPOnCAN::new(Arc<AsyncCanAdapter>, XCPCanConfig)` 消费，`fd: true` 构造成功（spike 编译运行实测，SPIKE-GREEN）。
- 依据：源码裁决（automotive @ 2026-11-04 master，默认 `features = []` 核心零后端可编译）+ 编译运行实测；ZLG 后端只需在 `bus-zlg` 填三个 FFI 面——`ZCAN_OpenDevice`（构造）、`ZCAN_Transmit`（send）、`ZCAN_Receive`（recv），BRS 由通道时序配置出 `default_brs`。
- 影响：M5 ZLG 后端按外挂实现；CAN 标准帧 ID 上限 0x7FF，超限用 `Identifier::extended`；生产依赖取 crates.io 版本（spike 用源码路径 dep）；automotive 上游变更风险仍收在 `xcp` crate 内部。
- 更正说明（2026-11-05）：裁决事实（`CanAdapter` 可外挂）仍成立，但**采用路径作废**——[D-16](#d-16-xcp-master-自研) 决定 `xcp` 自研后不再存在"把自研后端挂到 automotive 上"的需求。ZLG 与 Vector 等后端改在 [D-03](#d-03-平台与硬件) 的 `Bus` 抽象下实现，与 XCP 层解耦。

## D-12 XCP-on-CAN 从站自研

- 状态：已决策
- 日期：2026-11-05
- 规范位置：[00-overview.md](00-overview.md#workspace-拓扑规划)
- 背景：M0-2 spike 要在 vcan 上跑通 XCP-on-CAN 最小环，需要一个可控的 CAN 从站；实测 [D-06](#d-06-模拟器与怪癖机制) 假定的 xcp-lite 内核没有 CAN 传输层，不可用。
- 决策：sim-ecu 的 XCP-on-CAN 从站自研——CAN 传输层与会话层自己实现；spike 版以 Python raw socket 跑通协议（`tmp/spike-m0-2/xcp_can_slave.py`），产品化为 Rust 实现；不采用 xcp-lite，也不为 XCPlite 补 CAN 传输层再维护 fork。
- 依据：（1）上游无 CAN 传输层，补层即自研加维护 fork，成本高于自己写；（2）怪癖注入本就需要掌握协议层细节，自研不额外增加知识负担；（3）spike 用第三方 master（pyXCP）对照，CONNECT / 内存读写 / 页切换 / 静态 DAQ 共 13 项断言连跑 3 次全过，最小环已通；（4）CAN 帧对齐填充、DAQ 绝对 ODT 编号、命令码等细节已在 spike 落地，可直接复用。
- 影响：sim-ecu 增加自研传输层工作量（收在 M1 内）；xcp-lite 退出 sim-ecu 依赖，仅留作以太网 XCP 的对照参考（可选）；pyXCP 的两处非标准行为（GET_CAL_PAGE 响应补齐、WRITE_DAQ 指针自增）待与 ASAM 标准复核，M2 实现完整 DAQ 前完成。

- 复核结论（2026-11-05，M2-15）：前述"两处非标准行为"的表述**不成立**，二者都是标准行为，项目实现无需改动。
  - **GET_CAL_PAGE 响应三字节**：正响应载荷是 `reserved_1`、`reserved_2`、`logical_data_page_number` 各一字节。依据是两份互不相关的实现——scapy 的 `CalPagePositiveResponse(reserved_1, reserved_2, logical_data_page_number)`（`scapy.contrib.automotive.xcp.cto_commands_slave`），以及 pyXCP 的 `getCalPage` 取 `response[2]` 配其测试帧 `FF 00 00 55`。sim-ecu 现返回 `[0x00, 0x00, page]`，位置与之一致。
  - **WRITE_DAQ 后条目指针自增**：XCP 规定写条目后 ODT 条目指针自增，master 连续写同一 ODT 的多个条目时只发一次 `SET_DAQ_PTR`。pyXCP 的 `writeDaq` 每次调用只发一条 `WRITE_DAQ`（命令码 `0xE1` + 7 字节参数），不自带重设指针，正是依赖这条自增；我们的 master 同样只在每个 ODT 起始处发一次指针命令。
  - 口径说明：ASAM 标准正文为付费文档，未能取得条款原文，因此结论建立在两份独立开源实现与自研从站的互通实测上，而非标准引用。若日后取得条款原文，应回填到本段。

## D-13 信息源两档输入与写入安全

- 状态：已决策
- 日期：2026-11-05
- 规范位置：[requirements.md](requirements.md)
- 背景：M0-5 讨论发现，[D-02](#d-02-信息源三能力) 的"三件套注记"若做成"仅 ELF 也全语义"，等于把 A2L 的人工成本搬去旁车 YAML；而实测 ELF/DWARF 能可靠给出变量名、类型、地址、长度、结构布局、enum，却完全没有单位、量程、物理换算、轴归属、标定/观测角色，任何启发式推断都会误判。
- 决策：
  - **两档输入**。仅 ELF：提供名/类型/地址/长度/布局/enum + 用户自选轴值绑定；不提供语义层。ELF + A2L：全语义。
  - **旁车 YAML 不做语义来源**（[D-02](#d-02-信息源三能力) 已追加更正）；仅 ELF 档的语义缺失字段一律显示 raw 并标注 `[raw]`，不以默认值填充。
  - **轴值绑定归本软件工程配置**：只装绑定关系，轴是独立实体、支持 N:1 共享轴；格式带版本字段并容忍未知字段，为将来扩展留位；轴长与值维度不匹配即拒绝绑定。
  - **不做角色判定**：仅 ELF 档不推断标定量/观测量，由用户指定；写入按不安全操作对待——单点写入、写前读回、写后校验、禁批量整表。
  - **构建前提转为加载体检**：ELF 须带 `-g` 且未 strip；不满足时只警告不阻断，逐条给可操作提示；`static` 同名跨编译单元自动加 CU 前缀。
- 依据：（1）DWARF 无角色/单位/轴归属字段，启发式误判的代价是写坏 ECU 内存；（2）XCP `DOWNLOAD` 按地址直写、从站不校验语义，角色不明时必须收紧写路径；（3）旁车的维护成本与 A2L 同级，违背"仅 ELF 更省事"的初衷；（4）轴长度可由 DWARF 或符号大小硬校验，绑定本身可信。
- 影响：M0-5 的 RFC 范围收窄为"轴为独立实体 + 引用 + 绑定 + 工程配置格式"，单位与换算移出（归 A2L 档）；IR 语义字段统一 `Option`；录制文件与 dataset schema 需带模式标记（仅 ELF / 带 A2L），避免两档数值被混比。

## D-16 XCP master 自研

- 状态：已决策
- 日期：2026-11-05
- 规范位置：[11-architecture-layers.md](11-architecture-layers.md#三道屏蔽墙)、[credits.md](credits.md#行为参考)
- 背景：[D-07](#d-07-xcp-master-复用) 决策"基于 automotive 二次封装"、[D-11](#d-11-automotive-后端外挂裁决) 裁决"其 adapter 可外挂自研后端"。但 automotive 把 XCP 会话逻辑（DAQ 配置、页切换、上下载）与 CAN 传输实现焊在同一个类型上：一旦需要以太网等其它传输，其上层逻辑无法复用；同时 IP 直接依赖会让单人维护的上游接口变动持续穿透到本项目。
- 决策：`xcp` crate **自研 XCP master**；automotive 降为**行为参考**——阅读其命令序列与处理顺序，代码自写，在 [credits.md](credits.md) 登记并致谢。D-07 与 D-11 的"复用 automotive"部分随之失效。协议帧编解码抽为 L1 的 `xcp-proto`，由 master（`xcp`）与从站（`sim-ecu`）共享。
- 依据：（1）M0-2 已自研从站协议层，命令码、帧对齐填充、ODT 编号等细节已掌握；（2）主从共享编解码，从结构上消除两侧协议理解漂移；（3）自主实现让 CAN 与以太网在同一抽象下平等，符合 [D-01](#d-01-协议与范围) 留传输层的口径；（4）D-11 的实测已证明其上层逻辑不可分离，所谓薄封装名不副实。
- 影响：`xcp` 增加 DAQ 配置逻辑的自研工作量（评估 2–3k 行，M2 内消化）；automotive 退出依赖表；ZLG 与 Vector 后端统一走 `Bus` 抽象，D-11 的"外挂 automotive 后端"路径作废；协议行为另以 pyXCP 与 ASAM 标准对照。

## D-17 crate 分档与依赖方向

- 状态：已决策
- 日期：2026-11-05
- 规范位置：[11-architecture-layers.md](11-architecture-layers.md#crate-分档与依赖方向)
- 背景：外部差异（硬件、传输介质、信息源格式）会在多个 crate 同时出现；若只靠 crate 边界而不定依赖方向，半年后必然出现"上层判别后端名"和环形依赖。
- 决策：crate 分六档——L0 `diag` / L1 契约（`cal-core`、`xcp-proto`、`proto`）/ L2 实现（`bus`、`bus-*`、`format-*`、`xcp`）/ L3 编排（`session`、`sim-ecu`）/ L4 装配（`assembly`）/ L5 外壳（`daemon`、`cli`、`ui`）。依赖只准向下、同档不互赖；跨 crate 类型只在 L1 定义；跨边界一律对象安全 trait。**三道墙**为 `Bus`、`XcpConnection`、`CalibrationSource`，另加 `BusCapabilities` 供上层按能力降级——禁止按后端名分支。只有装配层可指名具体后端 crate。
- 依据：（1）"加 Vector 只改装配一行"这一诉求只能靠依赖倒置满足，trait 本身不够；（2）`diag` 被全层依赖，必须自身零业务依赖才不成环；（3）类型单一源与统一错误转换是接口一致性的最低成本手段；（4）**依赖方向由 Cargo 依赖图强制**——crate 只能 `use` 自己声明过的依赖，反向引用在编译期即失败，无需检查脚本或评审纪律；真正会错的是切分本身，故把切分判据与后置项写成文档规则（[11-architecture-layers.md](11-architecture-layers.md#切分判据与后置项)）。
- 影响：新增硬件 = 新建 `bus-*` crate 并在装配处加一个分支，`xcp` 与 `session` 不动；`00-overview.md` 拓扑表按本分档重排并登记新 crate；M1 只建九 crate，`proto` 与独立 `assembly` 按触发条件后置。

## D-18 双前端共享引擎

- 2026-12-20 更正（M5-28）：硬件选择和设备锁上移装配层。采集泵持有独立总线引用，锁随最后一个总线引用释放，详见 [分层文档](11-architecture-layers.md)。

- 2026-12-20 更正（RH-07）：同一临时目录下按后端和规范通道的 UTF-8 字节分别编码，使用标准库文件排他锁。持有到句柄关闭，文件常驻。为避免截断临时目录中的既有文件，不写 PID，也不按其判断存活。仅锁冲突报占用，其他错误报 I/O。升级须先停止旧版 CLI 和 daemon。

- 状态：已决策
- 日期：2026-11-05
- 规范位置：[11-architecture-layers.md](11-architecture-layers.md#双前端共享引擎)
- 背景：项目需要两种形态——常驻作业（daemon 加 UI，本地或远程）与单次探测（一条命令看现象，供脚本与 AI 代理编排快速测试环境）。若各自实现，行为必然分叉。
- 决策：编排逻辑（设备装配、DAQ 环形缓冲、录制、状态机、设备锁）落在 L3 的 `session` 纯库；`daemon` 与 `cli` 是其两个外壳，前者常驻、后者进程即退。CLI 遵守四条纪律：一条命令即一次自足事务、分阶段可组合（`probe bus` / `probe xcp` / `probe source` / `probe ecu`）、输出双模（人类可读与 `--json`，结构源同 `proto`，退出码按故障类别分段）、超时内建。设备独占由 `session` 按（后端、通道）加进程级锁，另有 `--via-daemon` 经本地 gRPC 复用正在运行的会话。
- 依据：（1）一套实现天然保证两种形态行为一致；（2）结构化输出让外部脚本与 AI 代理不必解析散文，探测循环可自动化；（3）CAN 硬件通常不允许两进程同开，锁与转发路径必须前置，否则 CLI 与 daemon 会互相打死。
- 影响：`daemon` 退化为薄外壳（`session` 加 gRPC 与静态托管）；`proto` 必须同时服务 UI 与 CLI 输出；`cli` 的探测子命令与 `doctor` 自检共用判定实现。

## D-19 可观测层合并

- 状态：已决策
- 日期：2026-11-05
- 规范位置：[11-architecture-layers.md](11-architecture-layers.md#可观测层)
- 背景：维测日志、故障上报、性能监测三项都是横切关注点，共用会话与 ECU 上下文；分散成多个 crate 会产生多份初始化、多次依赖声明与不一致的上下文字段。
- 决策：三者合并为 L0 的 `diag` crate（内部 `log` / `fault` / `metrics` 三模块）。日志分三层：常规运行日志、维测帧级记录（运行时开关）、黑匣子环形缓冲（故障触发时落盘）。故障用单一 `Fault` 结构（稳定编号、严重度、上下文、可操作建议、错误链），编号按域分段并与 CLI 退出码对齐；`FaultClassifier` 是**唯一**允许判别后端差异的位置；上报走 `FaultSink` 多实现，外部上报默认关闭。一等指标五项：DAQ 帧率、丢帧数、命令延迟分位、背压排队深度、进程内存。
- 依据：（1）共用上下文与单次初始化即可覆盖三件事；（2）黑匣子针对现场偶发问题，事后追加日志开关无效；（3）错误归一化集中在唯一位置，才能让上层全用 `?` 而不写后端判别；（4）丢帧是高频采集最先崩的地方，必须是一等指标。
- 影响：所有 crate 依赖 `diag`，其零业务依赖成为硬约束（见 [D-17](#d-17-crate-分档与依赖方向)）；UI 侧只做一个统一故障面板；`diag` 本身是 M1 首批落地内容。

## D-20 公开面分层承诺

- 状态：已决策
- 日期：2026-11-05
- 规范位置：[11-architecture-layers.md](11-architecture-layers.md#公开面策略)
- 背景：既要让别人能基于本项目继续开发（不能因抽象不合理或函数不公开而用不起来），又不能把所有函数都公开——后者等于给内部实现永久承诺 semver。
- 决策：按层承诺——L1 契约全公开且 semver 严格；L2 实现只公开 trait 实现与少量构造器，内部模块 `pub(crate)`；L3 编排对外一个 facade 加配置与事件枚举、字段全私有；L5 外壳不对外。四条机制：facade 手势（私有字段、构造走 `new`/Builder）、扩展点必须在 trait 且可 `dyn` 取出、半成品放 `pub mod unstable` 并声明不保证兼容、每个契约 crate 至少一个只用公开 API 的 `examples/` 流程作为抽象验收。反向规则：不为"将来可能有用"而公开，先 `pub(crate)`，放开是兼容变更、收紧是破坏性变更。
- 依据：（1）example 写不出来即抽象不足，这是最廉价也最真实的可用性检验；（2）扩展点落在 trait 上而非函数上，外部才能在不改本项目的前提下接入新硬件与新信息源；（3）私有字段让内部结构调整不构成破坏性变更。
- 影响：`examples/` 成为契约 crate 的完成标准之一；公开面变更由 `cargo semver-checks` 把守（见 [D-17](#d-17-crate-分档与依赖方向)）。

## D-21 native GUI 决策逆转

- 状态：已决策
- 日期：2026-11-05
- 规范位置：[requirements.md](requirements.md) 需求 6、[13-deployment.md](13-deployment.md)
- 背景：[D-04](#d-04-ui-单套) 以"一套代码覆盖本地与远程"为由排除 native GUI。但此类工具（Canape、INCA、CANoe）的主流形态是本地桌面应用，工程师习惯双击启动；纯浏览器形态在单机场景要求用户先开终端起 daemon，不符合使用习惯。
- 决策：做 Tauri 桌面应用，**仅 Windows 打包**；界面复用 Web UI 的同一份产物，不写第二套 UI；daemon 作为 sidecar 由应用拉起；其它平台仍走浏览器。
- 依据：（1）Tauri 的界面就是网页，前端零改动，代价只是壳与打包链；（2）Windows 的 WebView2 是三平台中最成熟的，Linux 的 WebKitGTK 才是真坑，只做 Windows 正好绕开；（3）GPUI 一类原生框架要重写界面并放弃 web 图表生态，收益集中在"上万行表格 + 高频刷新"这类本阶段不存在的场景。
- 影响：形态不再对称——Windows 有两个入口（桌面、网页），其它平台只有网页；新增打包、签名与 sidecar 生命周期工作，不并入 M2；MVP 完成定义改为"桌面或 Web UI 均可"。
- 落地（2026-11-09，M5-13，细节见 [13-deployment](13-deployment.md#桌面形态windows)）：**壳不内嵌前端，而是把窗口导航到 daemon 自己发的页面**——这样 `location.origin` 就是 daemon，同源天然成立，D-05 的单端口约束与"地址一律相对"的纪律一条都不用改，也省掉了 `tauri://` 协议下必须造的那套 CORS/基址注入。sidecar 用 `std::process::Command` 直接起（不引 tauri-plugin-shell）：崩溃重起与"关窗必须收尸"本来就要自己写，插件只剩多一层依赖。生命周期逻辑放在与 Tauri 无关的 `supervisor` 里（起停、退避重起预算、`/healthz` 探测），因此 Linux CI 也能测；Tauri 依赖按 `cfg(windows)` 挂，Linux 上这个 crate 只编那层纯逻辑。两条补充决策：**已有 daemon 就复用**（用户可能在终端里开着采集，再起一个只会撞设备锁），**端口被占就顺延**（`OPENAPE_PORT` 可改，顺延 8 个）。

## D-22 远程接入由前置网关承担

- 状态：已决策
- 日期：2026-11-05
- 规范位置：[13-deployment.md](13-deployment.md)
- 背景：[D-04](#d-04-ui-单套) 曾设想 daemon 同时监听 localhost 与 LAN，一步覆盖本地与远程。但本工具能写入 ECU 标定量，LAN 上任何机器连上即可改参数；而认证、多用户、TLS 属于成熟基础设施，自行实现是重造轮子。
- 决策：daemon 默认只绑 `127.0.0.1`，靠 `--listen` 显式开放；daemon 内不做认证、不做 TLS，只承诺 [13-deployment.md](13-deployment.md#daemon-对外契约) 的四条对外契约；远程接入、认证、方法级 ACL 全部由前置网关（nginx / Caddy / 自研）承担；未部署网关即无远程能力。
- 依据：（1）能力按部署组合、代码零分叉，M2 因此不需要任何认证代码；（2）gRPC 方法名就在 URL 路径里，方法级 ACL 用网关的路径规则即可，无需在 daemon 预留权限接口；（3）安全模型一句话说得清——能连上 daemon 即有全部权限，所以永不直接暴露。
- 影响：D-04 的"同时监听 localhost 与 LAN"作废；WSL2 等转发场景不再需要按源 IP 判断"是否本地"；自研精简网关的触发条件见 [13-deployment.md](13-deployment.md#自研精简网关的触发条件)。

## D-23 真机抽验排期

- 状态：已决策
- 日期：2026-11-07
- 规范位置：[requirements.md](requirements.md) 验收口径、[11-architecture-layers.md](11-architecture-layers.md#后置项)
- 背景：档三把真机抽验定为里程碑合入前的闸门（M1 起建清单），其前置条件写的是周立功 CAN-FD 卡加目标 ECU；而 `bus-zlg` 原排在 M5。两者直接冲突——M4 是 MVP 最后一站，没有 Windows 侧后端，档三永远绿不了，而 MVP 完成定义又要求档三已执行。
- 决策：`bus-zlg` 提前到 M4 末尾（`todo.todo` 的 M4-16），验收分两层：**代码面**（能力位如实、帧路径与 socketcan 行为对等、装配按配置选后端，不需要硬件即验）与**真机面**（12 号清单 H-01–H-17 加写入类检查点，记录表填实）。硬件或驱动不在场时，M4 可勾但记录表整段标「未验」，真机复验落 M5-08，不阻塞 MVP。
- 依据：（1）MVP 边界本就把周立功 CAN-FD 卡算在内（见 requirements 的"预留不做"段），把它排到 M5 是排期与边界的错位，不是取舍；（2）`Bus` trait 已把硬件差异关在 L2，装配层加一个配置分支即可，`xcp` 与 `session` 不动，改动面可控；（3）ZLG 的 FFI 面只有开设备、发、收三个（[D-11](#d-11-automotive-后端外挂裁决) 已核实），风险集中在 Windows 构建链与驱动，不在协议；（4）把"硬件是否在场"与"代码是否完成"拆成两层验收，避免把 MVP 完成绑在不可控的外部条件上。
- 影响：M4 需补 Windows 侧构建链与 `zlgcan` 库路径的环境记录（[90-env.md](90-env.md)）；`bus-zlg` 是全仓第一个必须放开 `unsafe` 的位置——现有 15 个 crate 一律 `#![forbid(unsafe_code)]`，该项只在 FFI 模块内局部放开并注明理由；M5 增加一项真机复验（M5-08）。
## D-24 数据集对接格式改判 CDF

- 状态：已决策
- 日期：2026-11-07
- 规范位置：[requirements.md](requirements.md) 能力清单与验收口径、[11-architecture-layers.md](11-architecture-layers.md#切分判据与后置项)、[credits.md](credits.md#格式与规范)
- 背景：[D-08](#d-08-数据集格式) 把 DCM 只读导入定为 MVP 的对外互通入口。M4 动工时这条路走不通：ASAM MCD-1 DCM 已不在现行标准目录（`asam.net/standards/detail/mcd-1-dcm/` 返回 404，现行页只有 MCD-1 CCP / MCD-1 XCP / MCD-2 MC / CDF / MCD-2 CERP），规范正文只剩退役文档渠道；公开样本与现成解析实现同样找不到。按记忆写解析器等于发明格式，与"未经确认的判断不写成既成事实"冲突——M4-06/M4-07 因此停在未动工状态。
- 决策：MVP 的 dataset 对外互通格式由 DCM 改为 **ASAM CDF**（当前 2.x，Base Standard，XML + schema）；crate 名随之改为 `format-cdf`，范围仍是只读导入，内部 dataset 仍是 JSON（[D-08](#d-08-数据集格式) 的其余三条不变）。M4-06/M4-07 按 CDF 重写，仍未落地。
- 依据：（1）CDF 是在册、在维护的 ASAM 标准，规范与配套文档可从官网取得，不像退役的 DCM 那样只剩购买渠道；（2）CDF 是 XML + XSD，能接上档一（权威校验器）与档二（golden 字节基线），DCM 的文本格式给不了这个条件；（3）CDF 覆盖标量、字符串、数组、曲线、map 与结构体，并带单位与质量/版次元信息，正对上我们的标定量模型；（4）工具链支持真实存在（MathWorks 与主流 MC 工具链都读写 CDF），属"事实可用"而非纸面标准。
- 影响：`format-dcm` 不在本期建 crate；requirements 的"MVP 完成定义"与档二 golden 口径一并改为 CDF；[credits.md](credits.md#格式与规范) 的规范表随之替换。DCM 只保留"拿到真实样本后再议"的可能，不写进任何里程碑。**未验证项**：CDF 规范正文与 XSD 的下载方式与许可尚未实测（本会话只确认标准在册与其公开定位），动工前需先取到规范与 schema，并入库一份真实 `.cdf` 样本作 fixtures。

- 复核结论（2026-11-07，M4-06 动工前实测，取上段"未验证项"）：
  - **下载方式**：官网现行版本 2.1.0 的下载按钮走登录弹窗、标注 "Free of charge for members"，需 ASAM 账号；免登录只给 Release Presentation、两份 TOC 与 LOKI 四个 PDF。按常见命名探 `/fileadmin/Standards/CDF/` 的 zip 均 404；历史版本页的 2.0.0 同样标注会员。
  - **XSD 可得性**：公开可得的是 **CDF 2.0.0** 的 XSD/DTD（第三方仓库 `christoph2/asamint` 内，与 pyXCP 同作者），文件头写 "Copyright 2006 ASAM e.V / All rights reserved"。
  - **许可结论**：XSD 属 ASAM 版权物，不随本仓入库（本项目 MIT OR Apache-2.0），也不拷入 fixtures；"越出 schema 即拒绝"改由 `format-cdf` 自带的元素集校验承担（只校验元素、属性一律忽略）。样本不入第三方数据，改为自造并入库（`fixtures/cdf/minimal.cdf`，golden 三件套见 `fixtures/README.md`）。
  - **口径落定**：M4-06 按 2.0.0 实现；2.0.0 与 2.1.0 的差异**未验证**。日后取得 2.1.0 规范正文与其 XSD，再按条款补差并回填本段。
  - **按真实 `.cdfx` 复核（2026-11-07，M4 收尾后）**：拿一份公开的 `.cdfx`（`asamint` 仓库的 CDF20demo，仓库为 GPL-2，**未入库**，只作本地诊断）跑现有解析，四处会挡：① 文件编码是 ISO-8859-1，按 UTF-8 读整份失败；② 取值放在 `SW-INSTANCE-PROPS-VARIANTS/SW-INSTANCE-PROPS-VARIANT/SW-VALUE-CONT`，只认直属 `SW-VALUE-CONT` 时读出 0 条；③ `<VG><LABEL>` 被自家元素集误拒（白名单含 `LABEL`、匹配分支漏了）；④ `CATEGORY` 写成 `DEPEDNDENT_VALUE` 之类的笔误。处理口径随之细化：**元素结构仍严格**（越出即拒），但 ① 编码做 UTF-8→ISO-8859-1 回退、② 变体取值纳入解析（多变体只取第一个并明说）、④ 类别越界改为"留空 + 警告点名原文"而非拒整份文件——拒掉会让用户拿不到其余几百条取值。`SW-AXIS-CONTS` 的**轴引用未实现**（记录在 todo 的未排期项）。样本未入库的原因不变：许可不干净，回归用自造样本（`fixtures/cdf/`）。

## D-25 回放样本的时间戳语义

- 状态：已决策
- 日期：2026-11-08
- 规范位置：[requirements.md](requirements.md)（回放属 M5-10 离线重开面）
- 背景：M5-10 落地回放解析与 `ReplayBus` 后，daemon 接线要把日志里的 DTO 帧喂进 `DaqStream`。`DaqSample::timestamp_us` 现由采集泵按墙钟打（相对采集起点的单调值），实时曲线、录制 MF4、触发窗口共用这一语义；回放喂入时"保留日志时间戳"还是"重打墙钟"未定，卡住了接线。
- 决策：回放喂入**保留日志中录制的时间戳**——时间戳取最接近真实的那个值。`DaqStream` 的喂入侧放开"自带时间戳"入口，同时禁止混源：同一条流里不允许墙钟样本与日志时间样本并存；离线重开走独立会话/流。
- 依据：回放的意义是把真实发生过的数据再看一遍，时间轴是它的一部分——重打墙钟会把离线曲线的时间轴变成"回放发生的那几分钟"，与 MF4/CSV 及触发窗口（M5-04 刚立的时间轴逐行可比判据）全部对不上；保留日志值则四份文件（MF4、CSV、触发窗口、曲线）共享同一条时间轴。
- 影响：`DaqStream` 增加"喂入侧自带时间戳"的入口与混源拒绝；触发窗口/录制逻辑不变（它们只消费时间戳值，不关心来源）；daemon 的 `--replay` 接线按本决策实现。


### 2026-12-21 更正回放时间原点

Windows GNU 在 5e1ece3 实测日志 300000 微秒的 DTO 被投影到 278917 微秒。原实现分别在回放总线构造和采集流初始化时起表，两者间的调度与初始化开销被扣到了日志偏移中，间隔断言无法发现整体平移。

总线现在可通过 `Bus::timestamp_origin` 提供固定原点，装配层透传。回放从构造时起表，帧调度、DAQ 和 CAN 使用同一原点。实时后端默认返回 `None`，继续使用采集开始时刻。无需在 UI 补偿时间差。回归直接断言日志中的绝对偏移，同时保留双路间隔检查。

## D-26 CDF 规范 XSD 随夹具入库

- 状态：已决策
- 日期：2026-11-08
- 规范位置：[../fixtures/README.md](../fixtures/README.md)
- 背景：D-24 判断"ASAM CDF 2.0.0 XSD 版权属 ASAM、不能进本仓"，故 fixtures/cdf 只放手写样本。实现 CDF 解析需要对照规范 XSD 的元素集，长期放 tmp（不入库）会让实现依据不可追溯。
- 决策：`fixtures/cdf/cdf_v2.0.0.sl.xsd` 随夹具入库作实现参考（覆盖 D-24 的原判断）；同批纳入 `fixtures/mf4/ref.mf4`（M5-02/03 期外部参考样本，交叉验证用）。
- 依据：XSD 系 ASAM 公开提供，随仓携带仅作实现参考与测试输入；本仓首次对外分发前须复核 ASAM 条款对再分发的限制，必要时改为下载脚本 + 校验和。
- 影响：fixtures README 的 cdf 段已加更正说明；对外开源发布前须对 ASAM XSD 做一次许可复核（风险已登记于此）。
- 更正说明（2026-11-08，建公开仓库前查历史时执行复核）：**本决策改判，XSD 不入库**。复核结论——ASAM 官网 CDF 页现行 2.1.0 与历史 2.0.0 都标注会员下载，免登录只有四个 PDF；公开可得的 2.0.0 XSD 出自第三方仓库（`christoph2/asamint`，GPL-2）的副本，文件头 "All rights reserved" 没有任何再分发授权措辞。本仓许可为 MIT OR Apache-2.0，把它放进公开仓库等于替 ASAM 做再分发判断，与"未经确认的判断不写成既成事实"冲突。故按本决策「依据」段预留的备选方案执行：**下载脚本 + 校验和**，脚本 `script/fetch-cdf-xsd.sh` 装到 `tmp/cdf/`（不入 git），sha256 锚定 `715f16e4…920169`；不钉直链的原因写在该脚本头部（官方无公开直链、第三方副本地址会漂移）。代码与测试不读这份 XSD，元素集校验仍在 `format-cdf` 内，故取件缺席不影响构建与门禁。
- 同批处置（2026-11-08）：`fixtures/mf4/ref.mf4` 一并删除——它被本决策记为"外部参考样本"属误记，实际是 M5-02 摸底时用 asammdf 8.8.32 现写的（`tmp/mf4-probe/ref.mf4` 字节完全相同、组注释 `openape probe`），且全仓无任何代码或测试引用它，属死夹具。两件都只在同一条提交内进过历史，未推送任何远程，故以改写该提交的方式处置，历史中不留痕。

## D-27 对端私有 DTO 布局的适配层次：标准 > 描述式配置 > 脚本

- 状态：已决策（适配层次定稿；profile 落点见「遗留待定」）
- 日期：2026-11-08
- 规范位置：[../crates/xcp/src/daq.rs](../crates/xcp/src/daq.rs)（`DaqLayout` / `DaqListSpec`）、[../crates/session/src/capture.rs](../crates/session/src/capture.rs)（`pump` 的 DTO 解码）
- 背景：M5-12 与 XCPlite（vectorgrp 参考实现）互通时发现其 DTO 头是私有布局 `[相对 ODT][0xAA][DAQ list u16 LE][32 位时间戳 LE][数据]`，而生产解码（`capture` 的 `split_first`）假定标准 `[PID][数据]`、首字节即绝对 ODT 号。同一族「载荷之外的元数据形状」假设还有三处：`DaqListSpec.timestamp` 只设 `SET_DAQ_LIST_MODE` 的位、回来的从站时间戳从不解析（sim-ecu 未实现该位，故回环测试永远不可见）；地址扩展 0 是标定段相对还是绝对随 ECU 定；CRO 是否补齐到 8 字节靠对端宽容。每接一台新从站都可能各私有一次，故需要定层次而非逐个打补丁。
- 决策：
  1. **默认口径是标准 `[PID][数据]`**——不写任何配置也成立，这是与规范对得上的唯一形态。
  2. **对端差异用描述式配置承接**：头字段表（跳过 N 字节 / 取 `pid` / 取 `daq list` / 取 `timestamp`）、PID 语义（绝对或 list 内相对）、时间戳有无与位宽。配置放**对端 profile**，不从属于单条 DAQ list——这是从站的属性，不是 list 的属性。出向的对话参数（地址扩展、CRO 补齐）同放该 profile。
  3. **脚本不作为实现路径**。仅在描述式表达不了时（位压缩载荷、跨帧状态）再开，且须先把脚本 API 定成受管公开面、配 golden 回归。
- 依据：字节排布可以数据化，语义种类不能——「这段字节是什么」必须先被代码认识，故解释器要有一小撮固定原语（`skip` / `pid` / `list` / `timestamp`），布局靠它们拼。描述式在原生代码里切分，无跨界开销、不引入新依赖与安全面。脚本只覆盖**解码类**，覆盖不了**对话类**（地址扩展要改出向 CRO、甚至先探测段信息）与**传输类**（socketcand 分帧、CRO 补齐）；且逻辑一旦外置就是一条新公开面契约，要 semver 与 golden 回归同管。逐帧调用的跨界成本（参数编组 + 栈帧）编译不掉，只有 Rust cdylib 与 WASM AOT 能把边界压到纳秒级；解释器方案是性价比最差的一档。
- 影响：`DaqLayout`（或对端 profile）新增头布局字段属公开面变化，按 0.x 走 minor；XCPlite 互通从「测试内剥头」升为「生产可配」；**从站时间戳进 `DaqSample::timestamp_us` 是另一个决策**（D-25 禁混源：日志时间、采集起点墙钟，第三源要不要引入本文不代答）；将来若开脚本口，优先 Rust cdylib（信任作者、零跨界）或 WASM AOT（不信任、强沙箱），不选解释器。
- 遗留待定（不阻塞本决策）：profile 落点是 daemon flag（如 `--dto-header`）还是 TOML 文件；是否与 [D-06](#d-06-模拟器与怪癖机制) 的 quirk 配置合并成同一份对端档案。
- 落地进展（2026-11-08）：骨架已落 `crates/xcp-proto/src/dto_profile.rs`——字段表（`Field` / `DtoProfile`）、唯一解释器（`split`）、两份内置档案（`STANDARD` / `XCPLITE`）与黄金样本同处一文件，`dto_profiles!` 一次生成常量与逐档案测试（证据与布局绑定，加档案不会漏配测试），拒绝型用例另置 `mod rejects`（截断、缺项、PID 写在载荷之后、时间戳位宽超 u32 一律报错）。**尚未接进采集泵**（`capture::pump` 仍走 `split_first`），`xcplite_dto_payload` 也仍在互通测试里，待接线那次一并降级成档案。
- 接线进展（2026-11-08，同日下一步）：采集泵已接档案——`capture::CaptureConfig` 带 `dto: &'static DtoProfile`（默认 `STANDARD`，`with_dto` 换档案），`pump` 先用 `dto_profile::split` 剥头再把载荷交给 `DaqLayout::decode`；档案不符或帧不够头长一律跳过，不补零也不猜头长（猜错比丢一帧糟：头字节混进载荷会让曲线看着有数、实际全错）。互通测试里手写的 `xcplite_dto_payload` 已删除，改走 `XCPLITE` 档案——同一条布局不再有两份实现。**仍缺两件**：daemon 没有「选哪个档案」的入口（`--xcp-udp` 一侧尚未接线），所以私有头从站在生产路径上仍接不进；档案不符的帧现在只是跳过、没有计数，"配错档案"会表现成"曲线没数"而不是报错，下一轮补计数。
- 入口与可见性（2026-11-08，同日再下一步）：`--dto-header standard|xcplite`（clap 值枚举，`requires = "xcp_udp"`，默认 `standard`）成为 daemon 选档案的**唯一入口**——`DtoHeader::profile()` 一处把名字映到常量，泵与总线都不再分支。同时把"配错档案"从静默改成可见：`DaqStats` 新增 `rejected`（到了总线但按当前档案解不成 DTO 的帧数），采集泵在第一次解不出时打一条 `warn`（只喊一次——这是确定性配错，不是持续故障）。证据：`a_wrong_dto_header_yields_no_samples_but_grows_the_reject_counter` 端到端跑 sim-ecu 从站 + 故意选 `xcplite`，断言样本为零而 `rejected` 在涨。仍留白：`rejected` 目前只在 `DaqCapture::stats()` 里，未进 `Metrics`/`proto` 契约（性能面板看不到），补它要动三个 crate 且要定"这算不算一等指标"，故不在本轮。
- 相对号映射落地（2026-11-08，覆盖上文「同批未做项」第 4 条）：`DaqLayout` 加 `list_first`（list 号 → 首个绝对 ODT 编号），由 `configure_daq` 的 `start_and_map` 在同一处登记（编号本来就是它算的，不另起一份账）；`absolute_pid(daq_list, relative)` 负责还原，list 未登记或算出来越过 `PID_DAQ_MAX`（0xFC 起是命令与响应区间）一律返回 `None`——不猜、不截断。采集泵按档案的 `PidKind` 决定走哪条：`Absolute` 直接用帧里的号，`RelativeToDaqList` 必须先有 `daq_list` 与 list 首号，缺一个就跳过并计入 `rejected`（拿相对号当绝对号用能解出数，但解的是别的信号，比报错难查得多）。证据：`relative_pids_resolve_through_the_list_first_odt`、`relative_pids_that_would_leave_the_daq_range_are_refused`、`a_relative_pid_becomes_the_absolute_odt_number`、`a_relative_pid_with_no_known_list_is_rejected_not_guessed`，外加 CAN 主站侧一处断言证明 `configure_daq` 真的登记了首号。**M5-12 仍未勾**：私有头从站的端到端复验要外部件（`script/xcplite-interop.sh`），本机跑不了。
- 端到端复验（2026-11-08，M5-12 收口）：用真外部件跑通了两层。协议层：`script/xcplite-interop.sh` 构建 vectorgrp/XCPlite（MIT）的 `hello_xcp` 从站，`#[ignore]` 互通测试绿，DTO 每 1ms 一拍、`global_counter` 逐帧递增，剥头走的就是本决策的 `XCPLITE` 档案。生产层：daemon `--xcp-udp 127.0.0.1:5555 --xcp-udp-headered --dto-header xcplite --daq-event 1 --address-extension 0x01 --daq-timestamp --sample <counter 符号偏移>:4`，`openape metrics` 读到「采集 4613 帧 · 约 930 fps · 丢帧 0」——私有头被正确剥掉、相对号经 `list_first`/`absolute_pid` 还原、样本真的进了流。**复验揪出两个真缺口**（都不属「档案」范畴，属装配参数）：daemon 原先把事件号与地址扩展硬编码成 0，XCPlite 上先撞 `0x24 AccessDenied`（事件 0 是 calc_power 从不触发、地址扩展 0 是标定段相对）；缺 SET_DAQ_LIST_MODE 的时间戳位时它直接拒配（`0x21`）。故补三个参数 `--daq-event` / `--address-extension` / `--daq-timestamp`，由 `DaqOptions` 一处拼成 `DaqListSpec`（预分频仍固定 1）。这三项都是「随 ECU 而定」的装配输入，按本决策的理由仍不进 profile——profile 只说"这串字节怎么切"。
- 同批未做项与补充时点（2026-11-08，先说清为什么留白，避免下次当成遗漏）：
  1. **从站时间戳进样本时间轴**：只做到"提取"（`Decoded::timestamp`）。不做的理由——D-25 已把 `DaqSample::timestamp_us` 的来源限定为采集起点墙钟与日志偏移且禁混源，引入第三源要连带定录制 MF4 时间轴、触发窗口、回放重开的可比性口径，属另一条决策而非本决策的实现细节。补充时点——等参考从站或真机上确认需要 ECU 时间戳对齐时，先给 D-25 追加更正说明，再动代码。
  2. **地址扩展语义（0 是相对还是绝对）**：未建字段。不做的理由——它是出向的对话参数，真值要么靠 ECU 探测、要么从 A2L 的 IF_DATA 取，两者都没落地，先加字段就是没有消费方的半成品公开面。补充时点——M5-08 真机抽验按目标 ECU 的实际约定定，或 A2L 侧解析出 XCP 段信息时。
  3. **CRO 补齐（`cro_padding`）可配化**：仍走能力位分支。不做的理由——UDP / socketcand / 回放都按声明长度收发，改可配目前没有验证对象，属猜测性开关。补充时点——真机抽验或出现严格按包长解析的下一个对端时。
  4. **相对号 → 绝对 ODT 号映射**：`PidKind::RelativeToDaqList` 只声明语义，映射未写。不做的理由——映射需要该 list 的首个绝对编号，那是 DAQ 配置（`OdtIds` 分配）一侧的账，档案只管"这串字节怎么切"。补充时点——接采集泵那次一并做。

## D-28 运行时配置面与 GUI/daemon 权责边界

- 状态：草案（待复核）
- 日期：2026-11-09
- 规范位置：[requirements.md](requirements.md) 需求 6、[13-deployment.md](13-deployment.md)
- 背景：daemon 现在把采集与会话的一切都写在启动命令行上——`--elf/--a2l` 只在 boot 读一次、`--sample` 决定观测集、`--daq-event`/`--daq-timestamp` 决定 DAQ 装配、`--channel`/`--xcp-udp` 决定连接。这跟标定工具的实际操作顺序（装工程 → 选观测量与标定量 → 连接台架 → 调周期看曲线 → 改标定）不匹配：换一个观测集就得重启进程，断链且曲线归零。同时现有界面只是"M2 的渲染通路验证"形态，把启动参数原样摊成一页长文档，不能当交付形态用。
- 决策：四条。
  1. **运行时可变状态是唯一实现，启动参数退化为预置。** 工程装载、变量选择、采集配置（事件通道与周期）、连接/断开一律是 daemon 的运行时能力（gRPC 面）；CLI 参数只负责"启动时顺手把这些设好"。理由：一份实现两处入口，否则 GUI 与 CLI 各自长一套。
  2. **语义模型先行，解码只在 daemon。** 装载工程产出的是"变量语义表"而不是地址表：名称、别名、地址、类型（位宽/有符号/浮点）、换算（`COMPU_METHOD`）、单位、值含义（枚举文本）、形状（标量 / CURVE / MAP 及维度，取自 `MATRIX_DIM` 与 `AXIS_DESCR`）、默认周期。字节→物理值的解码只有 daemon 一处实现，前端拿物理值与格式化提示。理由同 [D-20](#d-20-公开面分层承诺)：两个前端各算一次换算，迟早算成两套结果。
  3. **权责边界（可检验的规则）**：daemon 拥有全部状态与"改变设备或留痕"的动作——工程、连接、采集配置、解码、写标定、标定页切换、审计、故障；GUI 只发意图、订阅结果、做呈现（排版、别名显示、格式化）。**GUI 里不允许出现字节偏移与地址运算。**
  4. **人和 AI 是同一种驱动者，差别只在 actor 与权限。** 任何"改变设备或留痕"的动作都必须带 actor 归属（`human` / `ai` / `cli` 加会话标识），审计按 actor 落账；写权是独占资源，靠**显式接管/让位**转移，不靠"谁先连上算谁的"；失败一律回结构化原因（稳定的 code + 人话 + 机器可读的下一步建议），不允许只有一句自由文本。
- 依据：（1）设备锁与总线只有 daemon 持有，能力若不长在这一侧，浏览器与 CLI 天然缺一半；（2）在线改采集集是标定日常动作，重启进程让曲线归零不只是体验问题，是会让人误判数据的操作；（3）"GUI 不许算地址"是唯一能用一句话讲清、也能在 code review 里一眼判定的边界——模糊的边界半年后一定变成两套换算；（4）"人看界面、AI 调接口"不是远程控制的花哨用法，而是这个工具的日常（人在台架旁看曲线、AI 跑标定扫描），所以 actor 与写权必须是一等概念：动作没有归属，审计就答不出"这个值是谁改的"；写权不显式转移，人和 AI 会互相覆盖，那是数据正确性问题而不是并发性能问题；（5）机器可读的失败原因是自动化的前提——AI 不能靠解析中文字句来决定重试、等人还是放弃。
- 影响：proto 长出工程/变量语义/连接/采集配置/批量写这五组面（M5-21、M5-22）；session 要支持"运行时重建 DAQ 列表且不断链"，这是本轮风险最高的一块；CLI 变成 daemon 的薄客户端（`--sample` 等保留为预置快捷方式）；审计面从"单条写"扩到"批量写算一次事务"，并要带上 actor 与会话标识（M5-27）；写权成为可查询、可转移的资源，界面要能显示"当前写权在谁手里"（M5-27、M5-25）；`ui` 从渲染验证改造为工作台（M5-25、M5-26）；打包必须把 daemon 与前端一起带（M5-20）。
- 遗留待定（复核时要回答）：
  1. **周期调整的粒度**：按观测量、按 DAQ list，还是按"事件通道 + 每个 list 的预分频"？前两种对用户友好、第三种才对得上协议现状。
  2. **批量写的原子性口径**：多选修改在审计里算一条还是多条？写到一半失败怎么表述、是否自动回滚？
  3. **CAN 信号与 XCP 观测量是否共用一个 ID 空间**（M5-24）：共用则列表能直接混排，代价是两侧的解码路径要在同一处汇合。
  4. **演示环境的可信度边界**（M5-23）：它只用于观察软件行为，不承诺复现真 ECU 的怪癖——怪癖归 sim-ecu 的 quirk 注入那套，两者不要混着说。
  5. **接管与让位的形态**（第 4 条的落地）：显式租约（带超时）还是简单令牌？人长时间不看界面时租约要不要自动过期？过期会不会造成"AI 以为还握着写权"这类静默错位？
  6. **actor 的身份强度**：自称（`actor=ai`）够不够，还是要与前置网关的认证身份绑定？单机回环下两者差别不大，一旦部署网关就不同——这条与 [D-22](#d-22-远程接入由前置网关承担) 的边界要一起定。
  7. **机器可读失败原因的覆盖面**：现有 `Fault` 的 code 是否足以让客户端判断"可重试 / 需人介入 / 放弃"三档？要不要给每个 code 定 `retryable` 属性与建议动作，而不是让调用方按键面文本猜？
  8. **AI 是否默认只读**：给"看数据、跑扫描"的 AI 一个只读档、写操作显式开权，还是与人的权限完全等同？
- 遗留待定第 3 条已由 [D-29](#d-29-观测量-id-空间归属) 定案（2026-12-20，RH-06）：XCP 观测量与 CAN 信号共用 ID 空间，身份按来源区分。

### M5-21 工程装载约束（2026-12-20）

- 启动时用 `openaped --a2l fixtures/a2l/elf-export-golden.a2l` 指定可信文件，可选 `--elf`。客户端通过 `openape project --reload --json` 重新读取同一组文件并查询两类变量。省略 `--reload` 只查当前快照。远程请求不能指定服务器文件路径。
- 共享同一次解析的 ELF 结构与 A2L 语义。仅 ELF 时标注角色未知，作为原始观测候选。未声明的单位、含义与周期分别留空或置零。枚举保留原值与文本。
- 校验失败保留上次快照并登记来源故障。连接期间拒绝切换到不同工程，避免采集沿用旧地址。写入与页比较持有当前快照读锁，避免在事务中途切换。装载与只读目录独立授权，见 [部署规则](13-deployment.md)。

## D-29 观测量 ID 空间归属

- 状态：已决策
- 日期：2026-12-20
- 规范位置：[11-architecture-layers.md](11-architecture-layers.md#接口一致性)、[measurement.rs](../crates/cal-core/src/ir/measurement.rs)
- 背景：D-28 遗留待定第 3 条需要明确 XCP 观测量与 CAN 信号是否共用 ID 空间。代码侧 XCP 观测量来自变量树，CAN 信号由 `session` 的 DBC 观测器解出，两侧没有共同身份；M5-21 的工程语义列表与 M5-24 的混合曲线都要先有稳定键，否则会在 proto 与界面各自临时编一套。
- 决策：
  1. **共用一套 ID 空间，来源是身份的一部分。** XCP 观测量与 CAN 信号同属 `cal-core` 的观测量目录，可同列混排并一起出曲线。XCP 身份由变量符号定位，CAN 身份由报文 ID 与报文内信号名定位；编码分别为 `xcp:<symbol>` 与 `can:<8 位十六进制报文 id>:<signal>`。报文编号沿用 DBC 位 31 扩展帧标志，避免同号标准帧和扩展帧碰撞。编码是稳定约定，客户端必须把 ID 当不透明字符串，不得解析后自行重组。
  2. **ID 只由 `cal-core` 发。** `MeasurementKey` 规范化来源与定位信息，`MeasurementId` 由键确定性生成，`MeasurementCatalog` 负责唯一性校验；不随机、不按登记序号发号。`session` 只消费 ID，`proto` 只转述字符串（M5-21/M5-24 新增字段时也不得自行编号）。
  3. **跨重启稳定，且不因无关增删漂移。** 同一来源与定位信息无论进程重启、加载顺序变化，还是增删其他观测量，都得到同一个 ID；不依赖会随排序变化的稠密编号，也不依赖进程内计数器。
  4. **撞名不合并。** A2L 变量与 DBC 信号同名时仍是两个不同 ID，列表须用来源标识或限定名区分，禁止静默覆盖或合并；同一来源内同一键重复登记返回错误。不同 DBC 报文里的同名信号也因报文 ID 不同而各自独立。
  5. **身份层独立于 `Variable`。** CAN 信号没有 ECU 地址与变量树维度，不塞进 `Variable` 造成假字段；`cal-core::ir::measurement` 新开来源无关的身份层，`Variable` 只在 `Role::Measurement` 时暴露其测量身份。
- 依据：（1）混合曲线与同列列表必须用同一键关联选择项、样本与录制，临时编号会在两个特性之间产生第二套规则；（2）字节/位宽/地址语义本就不同，硬塞进 `Variable` 会让 CAN 信号携带无意义的地址与维度；（3）源内名字不等于全局身份——不同 DBC 报文可有同名信号，A2L 与 DBC 也可能同名，带来源和定位信息的身份才能既不误合并也不误拒绝；（4）确定性文本 ID 没有哈希碰撞与 JavaScript 53 位整数精度问题，重启后天然可复现，代价只是字符串略长。
- 影响：`cal-core` 公开 `MeasurementSource` / `MeasurementKey` / `MeasurementId` / `MeasurementCatalog`；`session` 的 DBC 解码结果携带 ID；M5-21/M5-24 在 proto 中以 `string` 透传该 ID 并复用同一目录，界面只做显示别名，不重新发号。
- 落地（2026-12-20，RH-06）：`crates/cal-core/src/ir/measurement.rs` 落地身份与目录，证据为 `same_name_from_xcp_and_can_stays_two_measurements`、`same_signal_name_in_different_messages_gets_distinct_ids`、`ids_do_not_depend_on_registration_order_or_unrelated_entries`、`duplicate_key_is_rejected_without_overwriting`、`only_measurement_role_variables_enter_the_id_space`；`session` 侧由 `can_signals_and_xcp_measurements_use_one_id_space_without_merging_names` 与 `same_signal_name_in_different_messages_gets_distinct_ids` 验证 DBC 解码直接消费同一套 ID。



## D-30 真机怪癖档案的归属与只读供给

- 状态：已决策
- 日期：2026-12-20
- 规范位置：[cal-core quirk](../crates/cal-core/src/quirk.rs)、[daemon quirk](../crates/daemon/src/quirk.rs)、[daemon boot](../crates/daemon/src/boot.rs)、[requirements.md](requirements.md)（怪癖兼容）
- 背景：[D-06](#d-06-模拟器与怪癖机制) 把类 ECU 差异定为外部声明式配置，但 M5-06/07 只在 `sim-ecu` 消费；真机 ECU 的档案由谁写、放哪、怎么标「还是猜的」、以什么形式进 daemon 都没有裁决，daemon 也没有加载入口。没有这层边界，猜测性配置容易被当成已验证事实，或反过来把某台 ECU 的私有差异硬编码进核心。
- 决策：
  1. **归属**：真机 ECU 的 quirk 档案由目标 ECU 或台架的负责人（标定、集成工程师）提供并维护。OpenAPE 核心仓只维护声明形状、trait 与消费代码，不内置具体 ECU 的猜测。档案随对应工程或配置仓保存（例如 `quirks/<ecu-id>.toml`），不塞进 A2L/ELF，也不编进 daemon。
  2. **形式与入口**：每台目标 ECU 一份独立 TOML 档案（`QuirkProfile`），沿用 `QuirkConfig` 的差异字段，只写与规范不同的项；可另带 `status` 与 `source`。daemon 通过 `--quirk-file <path>` 在启动、连接硬件之前只读加载，不写回、不自动推断、不做热更新。文件不可读、字段拼错或状态非法时启动直接失败并给操作提示；不传开关则走规范默认。
  3. **「猜的」标记**：`status` 取值 `guessed | observed | verified`，缺省为 `guessed`。`guessed` 表示推断或试出来的，只能用于排查；`observed` 表示在目标或参考从站上看到过；`verified` 表示已在目标 ECU 上复现，且 `source` 能指回台架记录、日志或工单。状态按整份档案取保守值，混合证据不得把整份抬成 `verified`，需要时拆文件。daemon 启动日志必须原样转述状态，并对 `guessed` 单独告警。
  4. **与配置面的边界**：本档案只承接 `cal-core::Quirks` 的行为差异，不与 [D-27](#d-27-对端私有-dto-布局的适配层次标准-描述式配置-脚本) 的 DTO 头档案合并。将来 [D-28](#d-28-运行时配置面与-guidaemon-权责边界) 的统一配置面只保存该档案的路径或引用，不复制内容、不提供写回接口。
- 依据：（1）只有目标 ECU 负责人能观察真实差异并为证据负责，核心仓替用户「猜」会把私有知识写死；（2）独立文件可 diff、可版本化、可随工程带走，也不会因升级 daemon 被覆盖；（3）`status` 让「尚未验证」成为机器可读事实，日志与后续界面才能如实提示，避免猜测升级成默认行为；（4）启动时只读校验并一次性注入，坏配置在碰设备前失败，运行期也不会出现半套怪癖。
- 影响：`cal-core` 新增 `QuirkStatus` 与 `QuirkProfile`；`daemon` 新增 `--quirk-file` 只读加载入口，并在连接前把 `Arc<dyn Quirks>` 经 `session` 传到 `CanXcpMaster`。当前 master 实际消费 `page_echo`（短回显从响应第 1 字节读页号），`pad_dtos` / `dto_padding` 属从站出帧行为，字段保留在同一 trait 内供从站与未来消费者使用。自动验用 `sim-ecu` 已知差异样本，真机复核仍归 M10 的 M5-08。



### 补充 D-28 的运行时决定（M5-22，2026-12-20）

周期以每条 DAQ list 的事件号和预分频表达，预分频范围 1～255，实际周期取决于 ECU 事件。观测量按稳定 ID 选取，拒绝重复、空表和越界输入。没有初始采样项时，连接后先让接收泵等待配置。重配先校验，再由独占事务下发，在同一泵里替换布局。时间原点、原订阅和累计计数保持不变。设备重建列表期间可能暂停出帧，不能把时间轴连续解读为硬件无间隙采样。

- 控制接口为 `Control/ConnectEcu`、`Disconnect`、`SetCapture`。Rust 的 tonic 客户端已有名为 `connect` 的传输构造函数，因此将原计划的 Connect 改为 ConnectEcu。
- 设备命令在连接读锁内执行，断开取写锁、等待停泵、释放会话。重连使用新的流，旧读者只排空已入队样本。RPC 取消不打断已经开始的设备切换。配置失败时重放旧表，无法恢复时停止采集并关闭订阅，GetSession 据泵状态报告。
- 更正 RH-03 之前的回放处理：EOF 时先让订阅者读完队列尾帧，不能直接丢弃。M5-33 的真机档案决策号为 D-30，D-29 保留给观测量 ID。

## D-31 租约内的批量标定（2026-12-20）

更正 D-13 单点限制，落实 D-28 的批量写接口。单点接口保留，批次用独立 Calibration 服务，便于网关分权。每批 1 到 256 项，拒绝地址交叠、溢出、已知只读目标及非法长度和量程。原始地址缺少工程语义，仍需受信任的写权限。

同一批固定连接、工程、独占会话和写权主体。每项写前读值，同时作为落盘快照和回滚依据，同毫秒同名快照排他创建。按项读回和审计，更正原先一批一条审计的设想。失败时从可能部分写入的当前项逆序恢复，恢复写也要读回与审计。断电、断链或持久化错误可能使恢复无法确认，协议明确列出这些项。该机制不保证 ECU 侧原子可见。

## D-32 Windows 桌面采用 egui（2026-12-20）

更正 D-04 与 D-21 的单套前端和 Tauri 主壳选择。Windows 主客户端采用 egui、eframe 和 egui_dock，初始渲染后端为 glow。保留 daemon 进程边界，桌面用 tonic 经回环 gRPC 访问，复用现有进程监管逻辑。Web 独立低优先级维护，沿用 gRPC-Web 与网关，保留现有读写的权限、兼容性和安全修复，不要求新增桌面功能同步交付。

选型依据是固定工具链下的可构建性、停靠与编辑能力、Windows 采样。CPUI 保留为低内存备选。实现尚未迁移，旧壳仍用于对照。详见[原型与实测](16-gui.md)。

## D-33 分批更新 Rust 依赖（2026-12-20）

先在原编译器下验证兼容更新，便于区分库行为与工具链变化。原始离线预览的 141 项包括降级，刷新索引后预览为 162 项，不能作为升级数量。Cargo 解析器按工作区最低 Rust 版本回退，导致 tonic 预降到 0.14.5。内部裁剪的 a2ltool-dwarf 不发布，改为继承工作区的 Rust 1.99 下限，避免其原来的 1.85 约束拖低整棵依赖树。

首批保持直接依赖的版本范围，锁定 a2lfile 3.6.0、tokio 1.54.2、tonic 0.14.11 和 Tauri 2.13.1 等。覆盖率逐批按覆盖数与总数的精确比值比较，工具链切换时同步更新隔离副本。升级前区域 32055/37639、函数 2439/2896、行 20412/23845。
首批全工作区测试与审计通过，1 条允许警告。区域、函数不变，行增至 20413/23845。

第二批固定 Rust 1.100.1，工作区 rust-version 仍为 1.99。新 Cargo 检出两条未使用的工作区依赖声明，删除 openape-cli 和 openape-format-cdf 的冗余路径条目，保留两个成员及全部测试。Windows GNU 标准库和覆盖率工具与编译器同步。
切换后区域总数从 37639 变为 26901，初测三项比例均下降。新增 socketcand 回环握手拒绝、收发与断线，以及 CLI 自检、真实演示服务读回测试。复测区域 23034/27027、函数 2488/2932、行 20603/23874，均超过第一批。

第三批完成 7 项跨版本迁移。mf4-rs 5.2.0 使用 Mdf 和显式组参数，沿用单组写出。can-dbc 10.0.0 的对照测试保留全部字段断言，显式处理三类数值。另更新 cpp_demangle 0.6.0、object 0.41.1、pdb2 0.11.0、getrandom 0.4.4 与 tower-http 0.7.1。36 项外部直接依赖统一由根清单管理，按本次注册表核对的稳定版本锁定。移除实际未用依赖，bus 的 tokio 只用于测试。

MF4 样本从 1072 增至 1328 字节，新增历史与元数据块。原件保留为 legacy-3.8.mf4，逐列验证旧文件。新 golden 仅将历史创建时间的 8 字节归零，测试先断言其处于写入期间，再全文件比对。asammdf 独立读回 MDF 4.10 的 1 组 5 条样本一致。Linux 全量门禁和 Windows GNU 交叉 Clippy 通过，区域 23039/27032、函数 2488/2932、行 20606/23876。审计无漏洞，chrono 停维警告保留。mf4-rs 经 meval 引入的 nom 1.2.4 仍有未来兼容性警告。

## D-34 桌面框架复评（2026-12-20）

D-33 升级后撤销 GPUI Kit 与 NSH 在旧工具链下的编译阻塞判断。依据[三轮复测](16-gui.md)，维持 D-32 的 egui + eframe + egui_dock 与 glow 后端。egui 主窗回调稳定，现有原型已验证停靠布局和编辑数据保持。NSH 的低 CPU 值值得在 M10 用呈现与整机功率复核。Windows 优先，Web 独立低优先级维护。此次止于决策，未启动 RH-05 和桌面迁移。

D-34 补测更正：以[混合采集 Release 结果](16-gui.md)为准，开发构建的回调差距没有复现。GPUI Kit 工作集更小，egui 进程 CPU 更低，维持桌面决策。选定量数量与总线帧数分开预算，CAN 先统计全量输入，DAQ 按打包后的 DTO 计算，轮询和标定各自计入请求与应答。

## D-35 Windows 桌面采用 GPUI+GPUI Kit（2026-12-20）

- 状态：已决策
- 日期：2026-12-20
- 规范位置：[16-gui.md](16-gui.md)（复评与桌面边界）
- 背景：D-32 与 D-34 曾选择 egui + eframe + egui_dock。此后对 NSH 0.10.1 与 GPUI Kit 1.0.0 做了同机混合负载复评。GPUI Kit 的消费延迟低于 NSH，并提供成套组件。NSH 虽 CPU 更低，但其后端是 GPUI Fast，且 16 ms 定时器与自绘 Canvas 使它不能与官方 GPUI 路径直接等同。分层约束独立于渲染框架，换用其他工具包也应遵守。
- 决策：
  1. **桌面主选改为 GPUI 0.3.0 + GPUI Kit 1.0.0。** 启用 `gpui-pre`，使用官方 GPUI 0.3.0，不沿用 NSH 的 GPUI Fast 后端。保留 D-32 的 daemon 进程边界、回环 gRPC、Windows 优先、Web 独立低优先级维护和旧 Tauri 壳的迁移对照地位，只更正桌面框架及其内部架构。
  2. **独立工作台模型。** 模型保存前端可观察状态、选择、面板布局与命令意图，并向面板提供只读投影和状态变化。它不依赖 GPUI、GPUI Kit、tonic 或生成的 proto 类型。设备、工程、连接、采集、写权与审计的权威状态仍在 daemon（见 [D-28](#d-28-运行时配置面与-guidaemon-权责边界)）。
  3. **tonic 适配层。** 桌面端的 tonic 适配独占 proto 类型、RPC、服务流及取消和重连处理，把 daemon 快照与流转换为工作台模型事件，并实现模型定义的命令端口。面板不直接持有 tonic 客户端或解释传输错误。
  4. **GPUI 面板。** 面板只依赖工作台模型和 GPUI/GPUI Kit 类型，负责布局、绘制与用户输入，并向模型发送意图。地址运算、设备操作、状态归并和协议转换都不得下沉到面板。
  5. **核心保持无 UI。** 协议、会话、设备、诊断与 daemon 核心不从桌面壳反向依赖 GPUI 或其渲染类型。GPUI 和 GPUI Kit 只存在于最外层桌面实现中。
- 依据：（1）[NSH 与 GPUI Kit 复评](16-gui.md#nsh-与-gpui-kit-复评2026-12-20)中，GPUI Kit 五档的消费延迟 P95 为 15.993～16.350 ms，低于 NSH 的 22.009～23.204 ms，回调 P95 也更稳定。NSH 的 1.438%～1.782% 低 CPU 是在另一后端、另一绘图实现和 16 ms 定时器口径下取得，不能按同等屏幕刷新解释。（2）GPUI Kit 提供停靠、表格和图表等带样式的组件，减少自行搭建基础控件的工作。（3）现有 Release 对照中 GPUI Kit 的工作集比 egui 少约 26 MiB，回调与消费延迟相近，代价是进程 CPU 较高。本次讨论接受该折中，以换取官方 GPUI 后端和组件覆盖。（4）工作台模型、tonic 适配与面板分开后，核心不携带工具包依赖，模型与适配层可脱离窗口测试，将来调整 UI 技术也不会穿过协议与核心。
- 影响：实现从桌面三层边界开始，不再把新工作台继续堆入现有 Tauri 壳。迁移期间旧壳保留作功能对照。GPUI 0.3.0 仍处于 1.0 之前，`gpui-pre` 与 GPUI Kit 的升级必须限制在桌面最外层并复跑窗口验收。本记录只更正主选与边界，不构成迁移验收。
- 限制与待验：现有数据均为 Windows GNU Release 的短时进程内测试，未包含真实 CAN 仲裁、daemon 传输、PresentMon 屏幕呈现、长时运行、人工编辑延迟、手工多窗拖动或停靠验收。测试只覆盖八条可见曲线和虚拟表可见区域。GPUI 仍有字体回退，图表当前逐点生成标签，需在实现中优化。这些项目分别转入桌面迁移验收和 M10，不得据本次采样宣称已经达标。

## D-36 统一适配模型（2026-12-23）

- 状态：已决策
- 日期：2026-12-23
- 规范位置：[11-architecture-layers.md](11-architecture-layers.md)（能力表与事件模型落地位置）；M9-01 子项见 `todo.todo`
- 背景：原始 CAN 帧、XCP DTO 与已解析信号此前分走三条出口（`DaqStream`、`CanSignalStream`、`DbcBinding`），各自的样本形状、时间口径与"谁是谁"的信息都不一致。上层要分支处理三种形状，且分不出"同一份配置重启后的两段流""重连前后的两段流""两个来源"。现场扩展要求厂商适配器可替换、调用方不按后端或厂商分支。
- 决策：
  1. **能力表优先，未声明即拒绝。** 来源能力（枚举、原始收/发、XCP 命令、DTO、解析值、写入）在装配层单点登记（`assembly::capabilities`），硬件后端的能力由其工厂与 `supports_enumeration()` 推出。上层按 `cal_core::adapter::Capability` 分支，不按后端名分支；没声明的能力拒绝调用。枚举的三种结果——不支持、成功（含空列表）、失败——在类型上分开（`EnumerationOutcome`），线上也各有标签，不合并成空列表。
  2. **跨 crate 形状归 L1，运行时组合归 session，proto 只做线格式。** `cal_core::adapter` 放标识、标签与载荷的数据形状（不引 Bus/SDK/tonic/异步运行时）；`session::event` 组合运行时事件与采样那一刻的不可变布局引用、发放身份与时间；`proto` 只翻译线格式。原始中继仍走 `Bus`，原生协议仍走 `XcpConnection`。
  3. **事件身份四样。** daemon 实例（进程启动新建，放流元数据）、`source_id`、`connection_epoch`、`seq`，另带 `timestamp_us` 与 `config_revision`。实例内每次建链递增代次，源内序号从 0 在扇出前分配；有效配置代次启动为 0、成功变更加一、不因重连重置，重配不重置序号。计数不落盘也不回绕，到顶拒绝继续并报错。旧单源以固定 `default` 投影，作用域限当前工程，重复拒绝，改名视为换源。
  4. **时间只有两个原点。** 实时取采集起点相对的单调微秒，回放沿用 D-25 的原点（总线给出固定原点即视为回放），设备原始时间另附来源与单位（从站时间戳只提取不解释，单位记 `raw`，不假设是微秒），不拿远端墙钟重算，重连不重起表。同一时间按序号排序。时间倒退只**标记**异常、不改数值；缺口事件取已见的最后一个时间，避免给随后的日志时间帧制造假倒退。
  5. **载荷四类。** `RawCan`（标准/扩展标识与实到字节）、`XcpDto`（绝对 ODT 号与剥头后的载荷）、`Signal`（`MeasurementKey` 发放的观测量 ID、可缺的原值、物理值与单位）、`Gap`（原因与缺了几份）。`bus::CanFrame` 没有独立 FD 位，帧格式只在字节数超出经典 CAN 上限时记为 FD，其余记未知——通道能力说的是通道不是帧，不拿来猜。
  6. **命令请求与回应不上观测面。** 响应标识符上的字节要等 DTO 剥头与布局确认之后才广播；剥不成 DTO 的响应帧只留一条 `RejectedInput` 缺口事件。命令事务期间采集泵已让出接收权，种子与密钥不进事件流。
  7. **新旧并存，协商与回退都显式。** 旧 `Observation`（daq=1、can=2）与 `Recording` 流原样保留；新增 `Adapter` service 提供服务端能力查询与带版本订阅。版本取两端交集的最高项，请求的能力必须是声明能力的子集，未知标签、空选择、缺能力、陈旧代次各给明确诊断。旧服务回 `Unimplemented` 时只允许两类明确等价的只读投影（`Recording/StreamSamples` 与 `Observation/StreamMixed`），且调用方要事件身份时直接拒绝——不静默丢字段；缺控制、写入或原始帧能力直接拒绝。
- 依据：（1）能力描述比 trait 更容易被绕过，把"能做什么"写成数据并由装配层单点登记，才可能在 review 里判定"有没有按后端分支"；（2）三种样本形状各自带着互不相容的时间与身份口径，合并成一个包络比多次适配便宜；（3）回放与非回放的时间差在 M5-10 就出过一次整体平移，事件模型必须把原点写在数据上而不是靠调用方推断；（4）现场脚本与 AI 适配要能一眼看出"这一条来自哪个来源、哪一代配置、第几条"，顺序与去重才有判据。
- 影响：`cal-core` 新增 `adapter` 模块（公开面，加法）；`session` 新增 `event` 模块与 `Session::start_capture_events`/`DaqCapture::events`；`assembly` 新增 `capabilities` 与 `Backend::enumerate_outcome`；`proto` 新增 `Adapter` service 与五个消息；daemon 新增 `adapter` 服务实现，启动路径改为带身份发放器起泵，重连沿用同一登记表（代次递增、实例不变）。旧 RPC 与旧样本形状不变，M9-01 的公开面改动全部是加法，`cargo semver-checks check-release --baseline-rev origin/main` 无需升版。
- 限制与待验：`GapReason::SlowConsumer` 只体现在流统计里，事件流里不补造序号（序号只能在扇出前分配，读者自造会让两条流对不上）。事件流是广播语义，只送订阅之后的事件，订阅晚于采集结束就拿不到历史——这一点与旧样本流一致，历史要靠录制文件。`config_revision` 目前只有计数器与线字段，真正的配置提交与回滚在 M9-02 接入。

## D-37 配置驱动接入与变更守卫（2026-12-25）

- 状态：已决策
- 日期：2026-12-25
- 规范位置：[11-architecture-layers.md](11-architecture-layers.md)（配置驱动接入节）、[13-deployment.md](13-deployment.md)（权限与落点）；M9-02 子项见 `todo.todo`
- 背景：daemon 的启动配置（`daemon::config`）只在 boot 解析一次，运行期换一份字段映射要么重启进程、要么断链，曲线归零；多数从站差异（字段位置、字节序、缩放、复用）只能靠改代码或写一份 DBC 再走 DBC 旁路，现场没法就地适配。同时 M9-01 留下的 `config_revision` 只有计数器与线字段，没有真正的提交、校验与回滚。
- 决策：
  1. **配置是带版本的一等对象。** v2 在 v1 的连接与 XCP 参数之上加 `[adapter]`（来源标识、超时、重连）与 `[[adapter.fields]]`（字段映射）。新表**严格拒绝未知键**，旧表与顶层继续容忍；缺版本与未来版本拒绝；v1 文件带 `[adapter]` 在打开设备前拒绝并提示升级。工具输出一律写 `schema_version = 2`——旧程序按"高版本拒绝"挡住，而"旧程序启动成功"不能证明手写的 v1 新键生效。
  2. **位编号与换算口径沿用既有实现，不另立一套。** 字段位编号逐位沿用 `format-dbc`（`little` 起始位是最低位、`big` 是最高位按锯齿序），先提取、再符号扩展、最后乘比例加偏置；非有限系数或结果报错；64 位无符号原值保留全幅，**禁止截断大数以适配旧的 `sint64`**。越界按锯齿序逐位校验，不按线性终点算。
  3. **提交守卫是唯一入口。** 输入是操作、主体、实例标识、预期连接与配置代次，输出是许可或带稳定码、人话与下一步的拒绝。同值不递增（判据是规范化摘要而非口头声明），陈旧请求拒绝，并发同基线不同值只成功一个。权限与模式限制沿用 `configuration` 已有那几条。`Apply`、`Rollback` 与旧 `SetConfig` 共用这条路径，旧入口额外保留"任何变更都要求先断开"并禁止用 v1 文档清空 v2 专有字段。M9-04 的交互租约在同一入口扩展。
  4. **先落盘再下发，软件侧与设备侧分开报告。** 快照原子写入并同步、再追加意图，任一步失败零下发；一次发布落地配置、映射、摘要与新代次；设备侧单独报未下发、已确认、已恢复或未知——未知一律不发布并要求重新建链，**不把旧快照当成设备已恢复的证明**。映射切换不发设备命令（按样本边界切换），在线 DAQ 仍走 `SetCapture` 与 `Exclusive::reconfigure_daq`。
  5. **回滚只在当次运行有效，快照仅供核查。** 快照与账本落在受限状态目录（`config-snapshots/` 与 `config-tx.jsonl`，与标定写入审计分开记账），存变更前后的完整规范化有效配置、来源、实例与代次、关联设备标识与可跨重启解析并校验摘要的 DAQ 布局引用，**不存令牌与凭据**。重启仍按文件加命令行生成新实例，绝不自动套用旧快照或接受旧代次。历史不明的配置事务只允许核查、停机与授权恢复，不重放。
- 依据：（1）现场适配的价值在于"改一行配置就能对上从站"，若换个映射要重启断链，等于把断链成本转嫁给每次试错；（2）配置写错键名的失败模式是"静默不生效"，只有解析期严格拒绝才可能被 review 判定；（3）多主体（人、AI、CLI）同时改配置时，没有代次基线与摘要判定的"最新一次赢"会把别人的改动无声覆盖；（4）软件侧发布与设备侧确认是两件事，混成一个"成功"会在设备侧未知时把旧数据说成新映射的；（5）位编号、符号扩展、缩放顺序在 DBC 侧已有实现与回归，现场要靠两份实现互相核对，另立一套等于让人对不上账。
- 影响：`cal-core::adapter` 新增 `fields` 模块（公开面，加法；`adapter.rs` 改为 `adapter/mod.rs` 保持模块路径不变）；`session` 新增 `config_tx` 模块；`daemon` 新增 `adapter_config` 服务编排与 `AdapterConfig` service（新服务，不改旧 `Configuration` 的签名）；`proto` 新增六个消息；`xcp` 新增 `DaqLayout::odts()`；`diag::Fault` 新增 `context()` 读取方法。旧的 `GetConfig` / `SetConfig` 形状与行为限制保持不变，`cargo semver-checks check-release --baseline-rev origin/main` 全仓 no semver update required。`session` 新增一个直接依赖 `sha2`（传递依赖树里已有，tauri/wry 引入，不新增下载面）：配置摘要与快照完整性要抗篡改的散列，FNV 一类不能承担这一条。
- 限制与待验：字段映射的解码契约与手算向量在 `cal-core`，把它接进采集泵出 `Signal` 事件归 M9-05（先建流再集成 02～04）。硬强退的各落盘点以"预置未闭合意图 + 启动扫描"等价覆盖（进程内无法在 fsync 与 rename 之间注入挂起点），真实进程强杀纳入 M9-06 的证据矩阵。`reconnect_attempts` 目前只用于 `ConnectEcu` 的只读重建重试；断流后的自动重连策略仍属后续步骤。

## D-38 现场脚本采用内嵌 Lua 5.4（2026-12-26）

- 状态：已决策
- 日期：2026-12-26
- 规范位置：[17-script.md](17-script.md)（证据：六候选实测、接口、隔离、缓存、热替换与三档基准）；M9-03 子项见 `todo.todo`
- 背景：M9 需要现场可写的转接脚本（报文解析、信号映射、DTO 事务与有限状态机），且必须随包内置编译与运行能力、不依赖现场工具链，可隔离、可热替换、可回退。候选池有六个方向：LuaJIT、Luau、Lua + Pallene、Wasm Component 与 AI 前端、自建形式化 DSL + Core Wasm AOT、Rhai。没有预设胜者。
- 决策：
  1. **主方案取内嵌 Lua 5.4（`mlua` 0.12.3 + vendored `lua-src` 551.1.1），两个都是 MIT，随包编译。** 沙箱只装 `STRING|MATH|TABLE`，`io`/`os`/`package`/`debug`/FFI 不装，`load`/`loadfile`/`dofile`/`string.dump` 在实例建好后显式置空。
  2. **正确性硬门先砍掉两个"更快"的：** LuaJIT 与 Luau 的数字模型只有 double，64 位原值在 `2^53` 以上丢精度（实测 `9007199254740993 % 2 == 1` 在两者返回 `false`，Lua 5.4 返回 `true`），而宿主接口 v1 的 `raw` 必须保留 64 位全幅；Pallene 的脚本编译要现场 C 工具链，直接违反"不依赖现场工具链"硬约束，出货包里也没有编译器。
  3. **可终止性落在按指令计数的钩子上：** 每 N 条指令一次钩子，到顶报 `limits_exceeded`；实测能中断 `while true do end`，代价是吞吐 −34%（650 信号：49,264 → 32,463 拍/秒）。Wasm 的 fuel/epoch 更好，但换不到目标负载需要的量级。
  4. **执行与编译分两个受限工作进程，状态由宿主逐批传进传出。** 一条请求一个看门狗期限，超时或崩溃就杀整棵受控进程树并回收句柄；因为状态是显式数据，重启子进程不丢已提交状态，也不会重放写命令。
  5. **不选自建 DSL + Core Wasm，但留为备选。** 它实测吞吐高 30–150 倍、有线性内存与 fuel 的形式化强项，代价是必须自建并随包分发前端（"AI 不手写 WASM"这条要求把选引擎变成写编译器）、包增量 15.31 MB 对 1.13 MB，而且 wasmtime 的 AOT 制品载入走 `unsafe` 的 `Module::deserialize`（跳过校验），与本仓 `forbid(unsafe_code)` 和"禁止复用不可信缓存"同时冲突。若 M9-06 的不变量证据要求静态证明、或压力档目标速率再提一个量级，回到该备选。
  6. **产品主路径定在每拍批处理，不用逐帧。** 逐帧经工作进程在基准档 1 ms 周期下最差余量为负（−0.91），这是进程边界成本而非引擎能力：进程内逐帧仍有余量 3.63。逐帧只允许进程内或低频场景。
  7. **转接开发辅助不绑定模型、不参与选型。** 交付 `openape script capabilities|check|verify|samples|probe`、`openape mcp`（stdio MCP）与 `.agents/skills/openape-script`，并用固定任务集（10 条，工具判定一致 10/10）记录用户 AI 的生成成本与声明成功率；样本不足不下结论。
- 依据：（1）宿主接口要求 64 位原值不截断，这条在 D-37 的字段映射里已经定死，脚本侧不能另立一套精度语义；（2）目标负载（现实档 100 拍/秒、压力档 1000 拍/秒 × 650 信号）在实测余量 3–30 倍区间内已经满足，余量再高不产生功能差别，却要付包增量、自建前端与 `unsafe` 三笔成本；（3）现场出问题最先问的是"哪一行、什么错、怎么修"，Lua 的行号 + 稳定码 + 期望/实测 + 下一步四段式诊断比堆栈更可靠；（4）编译与执行分进程能让"运行脚本不继承编译权限"落到进程边界而不是靠调用方自觉。
- 影响：新增 `openape-script`（L2，公开面：`abi`/`wire`/`engine`/`host`/`cache`/`supervisor`/`vectors`/`rustref` 与一个 bin `openape-script-worker`），`cli` 新增 `script` 子命令组与 `mcp`；新增两个第三方依赖面：`mlua =0.12.3`（MIT，vendored 编译 Lua 5.4，现场零工具链）与它的传递树（`lua-src`、`mlua-sys`、`rustc-hash`、`either`、`maybe-dangling` 等，均 MIT 或 MIT/Apache-2.0），版本只钉在 workspace 根 `Cargo.toml`。构建期需要 C 编译器（`cc`）编译 vendored Lua，交叉到 `x86_64-pc-windows-gnu` 需要 mingw-w64；**运行时不需要任何工具链**。`cal-core` 的公开面未改，`cargo semver-checks check-release --baseline-rev origin/main` 期望仍是 no semver update required。
- 限制与待验：脚本宿主尚未挂进 daemon 的采样路径，M9-03.12 的真实链路 UDP 证据**没有**（所有性能数据都是进程内或工作进程的确定性夹具，不能声称实时放行）；03.09 的新旧实例并存与进程树峰值 RSS 标定未做；压力档未额外注入两倍突发；OS 级文件/网络沙箱未做（当前威胁模型是同用户不可信脚本，不是对抗本地恶意代码）。这些在 [17-script.md](17-script.md) 第十一节逐条登记。

## D-39 软件验收与现场交付分阶段（2026-12-26）

- 更正此前要求专用 runner 和双设备试点先于 M10 的安排。按用户授权，本轮可选实现由主会话按推荐方案决定，记录关键取舍。软件证据由 WSL Ubuntu、Windows 宿主机、虚拟 Bus 和模拟 ECU 产生，原有 CI 保留。双端同一提交的候选原包、摘要校验、长测时长、重连次数和失败判据保持不变。本机报告明确标注来源，不能冒充托管作业。
- M9-07 检查模拟链路，M10-HW 集中核两台独立设备。真机、现场网络、真实工程和干净机器未验仍阻塞交付。详见 [真机清单](12-hardware-checklist.md)。
- 补正 D-38 的进度记录。按 [脚本实测](17-script.md)，daemon 已接入脚本，Linux UDP 有五轮记录，Windows UDP 仍待测。继续采用 Lua 5.4 每拍批处理，按事件携带的配置和连接代次切批，避免积压期间把旧输入归到新配置。字段表与代次同时发布，原始帧与派生量共用同一份快照。

## D-40 本机双端准入与会话隔离

2026-12-26 按用户授权自动选择以下方案，补充 D-39。

- 保留可信主分支的候选作业。开发分支显式选择本机双端模式时，只替代缺席或跳过的桌面及长测作业，失败不可覆盖。仍要核同一提交的安装、桌面、两端原包和完整长测。Windows GNU 是本机证据，MSVC 由现有 CI 独立验证。
- 独占交互权与 ECU 写权分开，心跳只续交互权。接管先登记来源与在途操作，再等待排空。未闭合时重启不自动接设备，保留只读检查。远程身份由前置网关核实，见 [部署](13-deployment.md)。
- 版本化流给每个订阅者独立额度，显示侧按时间桶保留首尾和极值。慢端可丢旧数据并报告空洞，不能拖住采集。随包交付脚本工作进程及 CLI 与脚本指南。
- 更正 D-39 的链路测量口径。以固定布局计算目标，分别记录帧、事件与脚本提交单元。Windows 旧构建在积压时曾提交 384 条 DTO，超过 256 条上限。改为总量或单类上限先到即切批。对账通过也不能证明达到了目标吞吐量。

## D-41 诊断用例与操作凭据

2026-12-26 按本轮授权自动选择以下实现。

- 将既有 DemoBus 和独立回环 UDP 模拟 ECU 分列。前者用演示工程的标定量，后者对照模拟器收到的下载命令。两个环境都不代表真实厂商设备，避免在生产后端表中注册虚假硬件。现场复验仍见 [真机清单](12-hardware-checklist.md)。
- 采用固定的 Rust 测试名与独立候选包验证。测试目标从同一提交构建。汇总按内置清单匹配平台、执行层、程序及包清单摘要，重读附件并核验指定用例唯一通过。集成测试、调用原包的进程测试和现场报告分列。摘要只能发现不一致，仍须从受信作业或本机隔离运行目录取得附件。
- 交互会话绑定服务端署名，持有交互令牌不能改用其他身份领取写权。人工接管时桌面回传第一次确认的公开会话 ID，持有者已变更则拒绝。交互审计记录 RPC 结果，设备写入是否生效须另核逐项审计与设备读回。
- 不同配置代次的慢端缺口分开上报。每订阅在 4 MiB 预算内给缺口摘要保留 16 KiB，摘要饱和终止该订阅并提示重订。上游广播覆盖数是筛选前计数。显示端按曲线颜色标识已选信号，提升暗色主题辨识度。
- 固定节拍只在性能夹具显式启用，默认模拟行为保持不变。通过广播读者统计跨批覆盖，有状态脚本遇到缺口暂停，避免把本地批号连续当成上游完整。原生档、脚本档和内核丢包分列，保留[压力失败与独立复测](17-script.md)。
- 交互方申请写权时复用服务端核验的公开会话 ID，有效期取两者较早者，两个秘密令牌各自生成。RPC 的 grpc-timeout 与租约时限取小，从受理开始按单调时钟计算。已登记的接管若未完成，保留隔离状态，迟到完成不得自行解禁。
- 版本化订阅在最后一个端点退出时输出一次对账。慢端驱逐、超限拒绝和提前退出时未送达的样本分列，缺口通知不计入数据条数。交付指服务端流交出数据，不保证对端应用已处理。
- Windows 脚本意图测试使用原子创建的私有目录，并等待模拟从站退出。旧版 100 轮并行有 46 轮目录碰撞，21 轮出现未确认写入读到成功审计，全部发生在碰撞轮。保留并行和原断言。诊断中的隔离及沙箱测试显式使用同平台候选包内的 worker。
- Windows 同键编译遇到锁目录删除期间拒绝访问，缓存改用键目录旁的持久文件和操作系统独占锁，句柄关闭即释放。等待超时不删锁，不抢其他进程的写权。只读查询不清理坏条目，由持锁写方原子替换。每个使用过的键保留一个空锁文件。
- CLI 与桌面联动通过真实 CLI 子进程、生产 daemon 路由和 desktop-source 接管接口验证。旧 CLI 操作显示人工接管提示并保留失败退出状态。该项只覆盖桌面数据源，窗口操作另验。
- 2026-12-26 更正：ebc11f0 把桌面联动测试放在 CLI 包，CI 检出测试依赖反向跨越 UI 边界。改由 desktop-source 承载测试，经子进程调用 CLI。候选作业指定包内可执行文件，普通测试从 Cargo 构建消息解析路径，保留原依赖检查。
- Windows 工作台在首次健康前遇到子进程退出时，按原重启次数、退避和总时限换用尚未尝试的回环端口。首次就绪后继续在同一端口重启。76dcff0 首轮四次绑定 51634 被 Windows 拒绝，换端口复跑同包通过，缺失败时系统占用快照，具体拒绝原因未定。
- 模拟写回报告分别以固定字节串核对原值、写后独立读回、恢复值与两条审计。UDP 另核下载次数和重连代次。汇总重读测试输出，替换附件和报告并同步更新摘要仍须符合预期。每个诊断子进程分配独立临时目录。
- 949fe8d 在 Windows 通过 WSL 共享路径创建诊断缓存时，同键锁返回系统错误 1。改用执行端默认临时目录隔离测试状态，保留原包、计划和结果附件的位置与摘要，未关闭文件锁。Windows 本机同包重测 61 项通过。部署脚本缓存须使用支持操作系统文件锁的本机目录。

## D-42 工作台分阶段交付与组合操作（2026-12-27）

采用 [工作台设计](18-workbench.md) 的接口与验收矩阵。P1 固化设计，P2 建立通道、来源和信号联合身份及事件切换，P3 准备模拟标定事务，P4 启动双端手动压测。锁定被测提交后，P5～P10 依次推进便携配置、分页、标定、图表、录制回放和现场扩展。P11 汇总回归、操作体验与缺陷复测，全部开发冻结后 P12 才执行 8～24 小时长测及候选准入。M10 最后集中人工验收。

- 分页只保存有序引用，历史归数据源所有。显示名允许重复，跨页共享订阅。图表和预览暂停只改变展示，录制暂停只改变持久化。配置导入仅接受空工程，避免隐式合并通道和写入目标。
- 高级编辑操作展开为选择、暂存与校验，用户确认后复用现有租约、写入、逐项读回、恢复和审计。扩展不得持有设备写接口。跨设备分别报告事务结果，不能承诺跨设备原子性。
- Linux、Windows 各设一个仅手动触发的四小时作业。余量优先提高频率，保持信号集合与标定突发可比。编译在计时前完成。结果绑定源码版本，后续影响负载的修改须复测。中途不再重复八小时长测。

### 模拟事件与便携工程容器

使用基础周期和五倍周期两个模拟事件，便于在同一时钟下独立验证预分频、切换和无关列表连续性。64×64 U16 Map 单独占用 8192 字节，避免整表突发覆盖 24 项批写夹具。

便携工程 v1 用固定魔数、清单长度、JSON 清单与顺序原始载荷。首版不压缩，限制文件数和总字节数，逐文件核对 SHA-256。摘要用于发现损坏，不能证明来源。先校验再在目标旁暂存，导入只接受空工程。容器层不解释配置中的设备写入意图。

### P3～P4 并发采集与压测口径（2026-12-27）

- 同一链路保持一个接收者。独占命令等待响应时，把非响应帧按序交给原采集泵，用有界队列限制积压。事务取消或结束后释放发送端。重配 DAQ 时不把代次不明的数据送入旧布局。
- 模拟 ECU 每拍发一个带 XCP 以太网头的 UDP 包，含 600 个单字节量对应的全部 DTO，序号和时刻占前 16 字节。另在进程内为 13 帧、100 个 CAN 信号生成输入，走 DBC 解码。每行 700 个值交给 Lua 与 MF4。该档验证 UDP、gRPC 与进程内 CAN 解码，不代表物理 CAN 带宽或 700 路独立硬件输入。
- 每分钟执行一次 8192 字节整表、跨行局部写、24 项混合批写及故障回滚。按分钟轮转 MF4，后台逐列重开核对摘要，限制磁盘占用。程序报告端到端延迟、采集队列采样值、审计与恢复，作业另记进程累计 CPU 时间和常驻内存。余量档用 130 Hz，突发段每分钟头十秒 200 Hz。
- 更正：早期命令接管时会消耗 DTO。修复后单 DTO 单 UDP 包仍曾出现帧号 43 跳到 49，尚未归因。合包测量与单包极限复测分别记录，不能相互替代。

### 2026-12-27 交接更正

事件切换单独使用 DaqEvents 查询与切换服务，保留原 SetCapture 整表语义。切换前核对连接、列表快照、事件编号和名称。分页仅记录有序引用，重连清理旧样本。便携包提取与打开分成两个显式操作，打开工程用独立窗口及侧车，避免隐式替换现有连接。

本次默认分支未注册两个压力工作流，手动触发均返回 404。没有合并 main，改为本机同提交双端执行。因用户调整系统设置，本轮已中断，重跑须从头计时。完整证据边界和下一步见 [工作台续接检查点](18-workbench.md)。

### 2026-12-27 恢复开发与停止边界

按本轮授权调整交接顺序。开发分支通过本机门禁和托管 CI 后，将已验证提交快进到 main 注册手动作业。双端 P4 固定同一提交并行运行，保留分平台报告。P11 完成后停止，P12 和 M10 均须后续单独启动。本机 Rust 构建最多两个并发任务，复用现有构建目录，结束后清理本轮不再需要的缓存。

独占守卫持续到释放为止。重配成功只替换布局，回滚成功继续使用原布局，两条路径均恢复 DTO 转交。UDP 接收缓冲请求 2 MiB 以容纳突发，实际大小由操作系统决定。单 DTO 单包保留独立复测入口，严格检查 PID 顺序。WSL 镜像网络与隔离回环分开记录，不能根据单次跳号断言应用丢包，也不能假定所有设备的 CTR 跨消息类型连续。

异步采样的多路录制按原始时间戳分别保存 MF4，以有序清单组织同一次录制，避免为了对齐采样时刻伪造值。

### 2026-12-27 压测启动、阶段证据与分工更正

- `65d6788` 的托管 CI 52070314706 通过后快进 `main`；GitHub 手动四小时 Linux 52071428582 与 Windows 52071432231 已启动，截至记录结果未确认。压测提交固定 `65d6788`，启动状态不等于 P4 通过；禁止自动启动 P12，开发分支继续推进 P2～P11。
- Windows 125%、1650×1025 下工具栏合行并修正脚本坐标后，`tmp/gptest27b.log` 通过原 `VerifyEditor` 与 `VerifyWorkspace`；`tmp/ex27/round.log` 的双向便携包摘要相同，双端连续录制四项故障与重开测试通过。这些均为阶段性工作区证据，不替代阶段完整验收，后续共轴改动须复跑相关窗口与录制项。
- DAQ 取消时预留停泵槽并清除未知布局、大 Map 12×8 分块、复制撤销与共轴选择持久化均在集成，尚未形成完整阶段验收证据，不勾选对应待办。
- 自动决策及用户要求的剩余非核心工作均交 Bailian DeepSeek Flash；主会话继续负责核心设计、集成、复核和证据收口。该分工不改变 P1～P12 的验收门槛或禁止自动启动 P12 的停止边界。

### 2026-12-27 双端口隔离与跨读暂存（工作区，未验收）

- `aef9529` 集成逐项跨页操作、标定分块编辑、批量撤销与重配取消保护；提交前本机门禁 `tmp/gates27d.log` 1120 项通过、0 失败、3 项忽略，`tmp/gptest27d.log` 通过 Windows 125%、1650×1025 下的 `VerifyEditor` 与 `VerifyWorkspace`。托管 CI 52073570285 已通过，不据此勾选阶段。
- 采用显式双端口隔离：各端口只有一个订阅，A/B 以 `A/`、`B/` 区分数据身份，标定租约与写命令不跨端口，只有只读投影汇入共享工作台；第二端口只由 `OPENAPE_SECONDARY_PORT` 显式启用，无效或与主端口相同则禁用 B，不自动启动或重定向到 A。选中信号所属通道无写权时禁止录制，重连只清理对应来源历史。该实现仍在工作区，`tmp/dual27.log` 只证明编译通过，`tmp/reset27.log` 覆盖来源清理单测，真实双端口端到端与窗口验收待补。
- 采用跨读统一暂存：编辑器保留首次读取基线，跨批暂存按符号首次进入顺序、重复项原位更新、恢复原值即撤销；暂存前原子校验 256 项上限；后续读取若发现已暂存符号的设备值或定义变化，拒绝覆盖并要求清除后重读；预览、二次确认和提交统一使用暂存文本，取得或释放写权、提交及结果未知时清除暂存。`tmp/stage27.log` 的 3 项暂存测试通过；真实窗口跨读、批量写回与失败恢复待验，不勾选 P7。
- 上述两项尚无完整托管 CI 与双端阶段验收，P2、P7 等保持未勾选；后续共轴、录制或编辑器改动须重跑受影响测试与窗口项。

### D-42 补记 · 2026-12-27 压测复核与交接

双端手动作业成功后下载同一 SHA 的原始附件复核。末段只有一个样本，Linux 最大值 8272 µs 对应 P99 桶上界 8300 µs，Windows 为 12220 µs 与 12300 µs。按采样器的 100 µs 分桶和饱和桶规则检查，超过合法桶界仍拒绝。保留原始数据，未重跑或拼接。P4 结论仅绑定 65d6788。

按用户最新要求完成当前批次后暂停，保留未验事项。标定选量按页和通道持久化，暂存值、写权及连接端口不随布局导入。录制目录默认仅载入最新已完成分段，其他分段按需打开以限制内存。

### 2026-12-27 续接更正 · 单 DTO 与工作台

恢复推进至 P11，保留 P12 手动冻结门。默认收包保持原兼容策略。只有明确确认命令响应与 DTO 共用逐消息递增的 16 位计数器时，才在带头 UDP 工程中启用 `xcp_udp_global_ctr = true`。按接收超时与最多 128 条提前消息限制乱序缓存，允许回绕，重复、越窗或缺口超时后拒绝继续收发，重新建链。此选项参与配置摘要和重连分类，命令行覆盖到其他地址时清除。公开 Args 增加字段会破坏现有构造调用，故使用私有配置状态。单 DTO 的显式重排和原始接收分别计证，合包口径不变。

桌面提取工程保持相对依赖，打开时校验工程边界并给侧车绝对路径。批次提交要求与暂存顺序及内容一致。回放图共用一套刻度，读数保留实际样本时间，不套用实时端同名信号的单位。演示转速与标志量错相，便于肉眼辨识。对未知 ODT 拒收计数，错误 CAN ID 仍在采集入口过滤。

### D-42 补记 · 2026-12-28 标定布局与录制单位

ASCII 只接受可证明连续的 DIRECT U8 整表，拒绝控制字节与零填充后再出现内容。高维标定按明确的矩阵尺寸与轴读取，最多五维，布局不明确时拒绝。高维 A2L 导出仍未覆盖。编辑器把量程与原始字节当作本次读取的快照，提交后清除过期字节。

录制从选中信号获取单位，按列用 MF4 原生 TX 块关联到 CN，未知单位保持空。旧调用保持原布局。创建文件前校验列数和内嵌 NUL，避免输入错误截断现有文件。按轨保存单位，外部回放不从实时同名信号猜测。

### D-42 补记 · 2026-12-28 Windows 依赖与订阅预算

本轮审计新增 RUSTSEC-2026-0724。原 GPUI Kit 的 gpui-pre 和可选 GPUI Fast 平台路径均把 Linux 桌面 D-Bus 依赖带进锁文件，旧版 5.x 无可用修复版本。工作台本来就只在 Windows 编译，在 vendor/gpui-kit 保留 1.0.0 的界面入口、宏、窗口根和初始化逻辑，直接构造 0.3.0 的 WindowsPlatform，沿用 Apache-2.0 许可。移除未使用的跨平台选择与驱动功能。gpui-base 升到 1.1.0，剩余 zbus 升到 6.9.0。未增加审计豁免。以后若上游能独立选择后端，优先撤销本地裁剪。Linux daemon、独立网页与原型工程维持各自入口。

取消订阅时，发送方仍可能持有队列，名额须随缓冲区释放或正常排空归还。慢端缺口摘要空间耗尽时保留无法报告的原事件，排空后返回资源耗尽。连续慢端缺口以 delivery_seq 和 skipped 表示闭区间，末项为起点加数量减一，过滤前上游损失不按这个公式推断交付序号。

### D-42 补记 · 2026-12-28 诊断预期与单位显示

预期清单独立于诊断执行结果，固定平台、用例、夹具摘要、注入点、期望、禁止副作用和清理条件。文本以 UTF-8 读取并统一 CRLF 到 LF，二进制逐字节核对。变更夹具时同步审查对应清单，不能从新一次通过结果反推期望。真实硬件仍由 M10-HW 单列。

编辑器读取物理值时一并取得单位。用 gRPC 二进制元数据传输 UTF-8 单位以保留 °C 等符号，不更改分页或写入结构。限制为 256 字节，拒绝控制字符。64 位整数仍在原始字节路径读写，避免 f64 精度丢失。

### D-42 补记 · 2026-12-28 解码与工况编辑

CAN FD 十信号路径按已登记的 ODT 条目数一次分配切片表，保留逐段边界检查和短包整帧拒绝。基准输入、比较提交和判定阈值保持不变。四档 CPU 波动单列。

工况页撤销和重做只恢复页面成员、顺序、共轴选择和当前页，不复制采样历史，不回滚 ECU 写入。历史限最近 64 步，成功装载工程后清空。删除空页前同时检查观测量、CAN 以及 A、B 两路标定量，点击时再次核对。

MF4 回放从文件读取单位，缺省留空。指针与 A/B 游标共用一次周期估算，重绘时均匀抽取最多 128 个相邻间隔，以限制长录制的开销。稳定间隔不足时只展示末次样本和时间，不推断采样周期。该判断用于辅助阅读，不能替代录制器的暂停记录或丢帧计数。内部未发布的 desktop-source 回放结构新增 unit 字段，工作区调用方同步更新。

### D-42 补记 · 2026-12-28 复测判定

b93fe43 在相同工具链、固定核心和原始比较提交上通过三轮配对复测。四档 UDP 复测将每轮采样由 10 秒增加至 30 秒，模拟器和 daemon 分核，客户端独立绑核。五轮全量保留，不剔除高低值。四档 CPU 波动仍超过 1.10，不能据此判定回退或放行。仓库自托管 runner 查询为零。下一次应使用 CPU 稳定的独占固定机，保持相同输入、统计与阈值。此前通过的 P4 和本次短段不代替该项，不自动重跑 P4 或开启 P12。

### D-42 补记 · 2026-12-28 共轴单位比较

共轴时只去除单位首尾空白，保留 SI 前缀的大小写。旧工程中转速缩写 rpm 和 RPM 仍视为同一单位。此前统一忽略 ASCII 大小写会漏报 mV 和 MV 的冲突，Windows 回归用例已复现。冲突时提示用户，不换算物理值，不改变手动分组。实窗验收分开记录修复前原包和修复后构建，避免沿用先前版本的结论。

### D-42 补记 · 2026-12-28 回归隔离

Windows 强退测试创建临时目录报拒绝访问。并行用例存在复用刚删除目录名的窗口，改为进程级原子序号分配，保留已存在目录的避让，不吞掉权限错误。工程互导夹具采用 v2 并要求 daemon 解析。五项快速写入和超过租约期限的人工节奏分开判定，不延长写权，不自动重试写入。

### D-42 补记 · 2026-12-28 健康检查模拟服务

托管 Linux 健康检查用例的 500 响应没有得到布尔判定。模拟服务应按 HTTP 请求头结束符响应，不能依赖一次 TCP 读取恰好收到完整请求。补分段发送回归，不用重试掩盖异常，不改变客户端超时与健康判定。

### D-42 补记 · 2026-12-29 工作台与导出范围

先统一诊断，再让独立页、混合页和浮窗共享组件与会话。待布局、标定和事件模型稳定后补齐导出、离线分析与归档，最后由 MCP 复用同一操作接口，避免另建一套写入和错误处理逻辑。新增范围列入 P11 冻结前验收，详见 todo.todo P10.06～14、P11.06。

换机需还原个人环境，共享只需复用选量。两者分别生成包，默认选择仅信号配置并预览内容。共享包以逻辑通道区分同名对象，由接收方显式绑定本地依赖。完整包也不移交凭据和权限。沿用空工程导入限制，试验数据另走归档。

### D-42 补记 · 2026-12-29 MCP 能力同步与可见操作

将 MCP 基础框架、界面观察与接管、覆盖门禁提前到 P10.05a～c，避免各业务完成后再补另一套接口。P10.14 负责存量补齐与整体验收。以业务能力为单位核对人工与 AI 入口，纯视觉手势允许有理由的豁免。人工可见性覆盖查询、脚本和写入。默认要求 ECU 写入人工确认，观察界面断连时暂停 AI 新动作，此约束仅针对 MCP 业务操作，保留独立 daemon 的采集和录制。具体边界见 [架构分层](11-architecture-layers.md) 与 [工作台](18-workbench.md)。

### D-42 补记 · 2026-12-29 分开记录实现与验收

更正上条执行顺序。MCP 基础门禁后先收口 P2、P3 的底层证据，再推进诊断与工作台。跨页引用计数和事务中断分别共用底层夹具，界面仍要独立核验状态、提示和接管。P5～P9 原验收条件随对应增强项一起验证，避免重复验收将被替换的界面。历史专项通过不自动勾选阶段。执行顺序及各项缺口统一维护在 todo.todo 的 513cc7f 盘点。

### D-42 补记 · 2026-12-29 首批 MCP 桌面协作

首批只在本机开启单次协作，CLI 通过回环向桌面传递强类型意图。桌面和 CLI 共用协议，CLI 不依赖桌面包。桌面持有 daemon 地址、写权和批准动作，不接受工具参数传入身份、批准、设备地址或原始字节。首批查询也需人工确认，先验证操作可见性。写入限制为主通道一个标量，显式提供原物理值，核对失败不写。审批限时 30 秒，写入下发前再次检查停止信号，已下发的操作等待回执，结果未知不得重试。写权过期保留本地草稿，显式重新申请后重读核对，禁止接管后自动重获授权。

回环连接只适用于受信任的单用户本机演练，端口本身无法认证调用方。暂不提供无人值守或远程写入。长期会话、来源认证、事件序号及历史回查按 P10.05b 继续验收。没有固定 runner 时接受同版 WSL、Windows 实窗和模拟 ECU 的软件证据，物理总线、厂商驱动与实际设备行为留 M10-HW。

#### D-42 补充（2026-12-29）工程发布与事件时间

默认共享信号白名单，完整迁移显式选择并预览依赖。协作发布绑定桌面已预览目标，报告绑定当前回放，禁止远端指定任意文件路径。成功批次只生成一个标准 MF4 事件，采样时间与审计时间分开保存，避免把宿主机时间直接当作设备时钟。归档校验只保证已登记文件的一致性，原始文件的隐私仍需单独检查。

#### D-42 补充（2026-12-29）分组交换与审批

分组引用按工况页保存，复用页成员的通道限定标识。完整工程保留活动页，信号共享从第一页开始。分组操作在桌面确认时绑定页名、选量、分组、共轴和图表显隐快照，期间发生变化须重新审批。工程和报告的文件系统错误只在桌面展示详细路径。

#### D-42 补充（2026-12-29）视图迁移与停止审批

完整迁移保存启动视图和图表显隐。共享信号包去掉这两项和活动页，保留信号顺序、分组与共轴。旧工程缺省打开观测页并显示图表。暂停审批时隐藏确认入口，恢复后仍须人工确认且不延长原请求有效期。紧急停止撤销排队审批并要求重新授权。在途操作等待实际回执，结果未知时仍需核对。

#### D-42 补充（2026-12-29）报告脱敏与通道时间

归档脱敏先验证报告格式。文本、JSON、CSV 按内容处理；二进制、标记语言、畸形与未知格式无法可靠清除嵌入信息，拒绝生成脱敏副本。原始 MF4、CDFX 和工程依赖仍需要人工检查。标定事件在预览与录制使用同一个来源通道采样时间，避免另一路最新值改变事件位置。没有来源时间时提示操作者，暂不推算精确回读时刻。

#### D-42 补充（2026-12-29）跨页选量与断连检查

汇总选量不自动读取设备，显式刷新仍读取真实值。每通道上限沿用批量读取的 256 项，越限保留原输入。AI 汇总须核对人工确认时的页布局、输入与审批状态。发送前直接探测非阻塞 TCP 连接，避免运行时事件尚未分发时误判半关闭连接。审批不得跨请求复用。配置窗口只在控制请求成功后清理事件目录，失败保留原状态。

#### D-42 补充（2026-12-29）批次回执兼容

直接扩充生成的公开 Rust 消息会使下游结构体字面量无法编译，首次兼容性检查已验证该风险。保留原消息，写事务启用时通过可选 gRPC 元数据 x-openape-transaction 返回流水号。ListAudit 接受相同筛选并回显，调用端须核对回显，避免把旧服务返回的全部审计当作单批结果。编号去重缓存同时保存回执。恢复过程不调用外部回调，结束后才向桌面报告，设备结果未知时仍禁止自动重试。

#### D-42 补充（2026-12-29）末引用释放与失联核查

工况编辑时按各页选量重算引用数，数据到达时不遍历分页。隐藏图表、切换页和暂停没有删除引用。最后一次移除后释放该信号的长历史，实时表格与暂停快照各保留末点，撤销页面操作不会找回已释放的历史。通道全量订阅仍服务于表格、录制与其他信号。标定暂存属于独立编辑会话，删除布局不能无提示丢弃草稿。

桌面发送批次前生成核查码，daemon 将其作为独立事务号的后缀。断链后按核查码检索写事务账本并核对设备值。核查码不授予权限，也不保证去重。旧服务可能没有该后缀，不能因查不到记录推断写入未发生。结果落盘失败按未知结果处理，禁止自动重发。

#### D-42 补充（2026-12-29）协作写前确认与回读时标

更正早期断链检查结论。即使非阻塞 peek 还未收到 FIN，客户端也可能已经关闭发送端。仅凭本地套接字状态无法批准写入。人工批准且异步预检结束后，桌面在原连接发出一次带随机标识的 OPENAPE-CHECK，CLI 只对当前标量写操作原样应答一次。两秒内未正确应答、接管或过期均停止下发。旧版 CLI 无法应答时写入被拒绝，需配套更新。往返只用于确认连接仍可用，不替代人工批准或写权。已发送的请求仍须核对结果。

取最后一项实际读回比对成功的单调时刻，使用同一采集流起点换算微秒，经 x-openape-readback-us 返回并与原回执一起缓存。该时刻在审计落盘之前取得，仅完整成功后发布。旧服务缺少时间时显式标记为最近采样估算。缺失采样且无时间时不虚构标点。

#### D-42 补充（2026-12-29）网格关闭及可访问性

Windows 实窗读回和释放写权后，保留网格直接关闭可触发 GPUI 订阅表重复借用。搜索回调改用弱引用，避免在取消自身订阅时连带析构单元格订阅。工作台以可访问标签提供标定结果、表头元数据、活动单元格、提示与差异信息。桌面验收须在网格仍打开时关闭窗口并核对退出码，仅进程消失无法区分正常退出与崩溃。

#### D-42 补充（2026-12-29）接管期间的批写核查

人工接管先阻止新下发，再等待已登记的操作退出。批写在设备下发前绑定事务号，独立任务持有准入许可直到结果落盘。客户端停止等待不能提前释放许可。接管记录保留操作号与事务号，便于对照写回执和逐项审计。

批次结果未知、有未恢复项、登记内容变化或审计失败时保留隔离。换代前按原期限取得回执锁，换代至闭合登记之间不设置异步取消点。交互审计失败撤回新授权，只有必要审计成功且待核查文件删除成功才解除隔离。重启沿用停服核查流程，禁止自动重放。

#### D-42 补充（2026-12-29）排队操作与随包演练

人工接管期间，等锁中的旧操作不得凭入队时的权限继续下发。写权申请与写入授权在取得各自的锁后再次检查隔离状态。连接重试、设备读取、DAQ 重配与工程发布也在等待后复核。配置事务在设备尚未下发时可以中止，已在设备生效的变更继续收尾，避免发布状态与设备脱节。

随包诊断在原有九步和重新申请之外，另启独立的模拟 ECU。必须核对独占时拒绝写入且不产生快照或写审计、归还交互权后两次申请写权、独立读回及恢复。摘要新增 demo_restored，缺失或为假均拒绝验收。旧回执保留原适用版本。

#### D-42 补充（2026-12-29）失败回执与迟到接管

批次结果无法同步时立即隔离来源，并独占创建待核查登记。已有接管时保留原文，依靠仍在途的操作记录核查结果。写入失败与登记失败同时出现时只能保证进程内隔离，重启前必须先核对账本。

长会话在释放成功后才答复退出成功。超过本地重试窗口的变更不得重新发送，明确建议先查审计并读回。服务端给出下一步建议时优先传给调用人。断连取消建链要先于等待连接写锁，否则无法唤醒持锁的建链任务。取得连接和租约锁后仍要复核隔离再断开设备。

#### D-42 补充（2026-12-29）独占权限、审计与隔离恢复验收

工作台统一划分本地查看、设备操作和人工接管。未知或其他会话持锁时保留本地查看，接管只在已知持有者时开放。按钮与快捷键共用规则，F6 根据实际选中的通道判断，停止现有录制和退出回放仍可用。交互过期的审计由到期任务与重新申请路径在同一权属锁内核销一次。

软件验收采用真实 daemon 子进程和 UDP 模拟 ECU。接管中途停止旧进程，先在隔离重启下核对审计，再由台架独立只读探针逐项比对，核清后模拟操作员在停服状态留档并重新申请。测试探针无生产入口。UDP 不使用本地硬件锁，设备锁的强停释放和重取另用 assembly 跨进程测试验证。真机上的授权、读回和恢复仍归 M10-HW。

#### D-42 补充（2026-12-30）控制超时、订阅计费与脚本退出

采集泵入队和确认共用一个截止时间。独占请求未入队、已入队但未取得租约均未发送设备命令。下发后没有响应时，只有明确无副作用的状态查询允许按配置重发。CONNECT、写入、可能改变传输地址的读命令和 DAQ 配置均按结果未确认处理。CAN 与 UDP 共用该规则。

订阅按序列化长度计入最后一次交给传输层的事件，下一次拉取才释放。每份 4 MiB 内预留 16 KiB 给缺口，HTTP/2 缓冲、任务和分配器开销另测。过滤前覆盖保留原始计数，源序号未知填 0，不推算匹配样本数。慢端缺口的交付范围由 delivery_seq 起算，末端为起点加 skipped 减一，仅合并相邻且同来源、建链代次、配置和原因的范围。

退出时允许取消只读响应任务。脚本在批次和意图边界检查停止信号，等待已启动的设备写入结束，再写最后一份报告。重复关闭保留等待能力。强停进程仍走原有恢复流程。

#### D-42 补充（2026-12-30）重连和分段边界

重连恢复只读采集列表须满足有效配置未变化且离线期间未重载工程。任一条件不满足，按当前配置建链，不向可能已变化的设备重发旧地址。能力查询从当前连接取来源。暂停、分段和分页不增加设备端订阅。

预览采用请求头协商的分段通知，旧客户端不收空批。CAN 与 DAQ 各自记录本读者的覆盖数。因过滤前覆盖无法推断具体信号，按对应通道整体断线绘制。协议与部署下调规则见 [部署](13-deployment.md)。

#### D-42 补充（2026-12-30）订阅归属、性能判定和脚本恢复

版本化订阅在建链时固定实例和代次。迟到包及其附带的过滤前覆盖数单列，只计服务端原始数量。不得给新流分配交付序号或推测匹配数。收帧复用业务单调时间，五个原子秒桶只算近期速率。四档固定核心短测仍有噪声，保留 1.10 门限和固定机复核，不自动追加长测。

只有显式指定可信私有状态目录才复用脚本制品。默认临时目录只从源码编译，指定的状态目录及缓存目录拒绝符号链接。清单与字节摘要用于识别损坏，不能证明来源，缓存不得从共享工程导入。脚本暂停、待处理批或未决副作用限制回退。有状态回退须验证快照兼容，切换失败且旧 VM 无法恢复时停用等待核查。

#### D-42 补充（2026-12-30）脚本切换、同步与诊断

脚本换版由宿主显式发起，文件变更不自动触发。候选读盘、编译和缓存操作放在阻塞线程，同一宿主同时只允许一个换版或回退。编译前检查独占，切换前重新取得许可并复核连接、配置和脚本版本。脚本代次与设备配置代次分开，设备意图继续使用实际配置代次和原写权。出现未确认写入后，本批剩余和后续批次都停止下发，先人工核查，不通过换版清除。

本机单次协作保留操作与审计原件，不复制整份历史，不给不存在的远程流填水位。曾接收观察流、发现缺口或仍有未核对操作时，禁止本机初始化代替恢复。人工点击开放才可授权。

MCP 保留文本回执，同时给失败结果增加 structuredContent。只按稳定错误标识和脚本错误枚举映射，不从自然语言猜测执行状态。未知错误或回执中断不得自动重试。服务端复用租约故障号，例如过期为 4021，保留旧原因头和动作头。跨桌面代理尚不能取得原始诊断时按未知处理。

#### D-42 补充（2026-12-30）审计与原型锁文件

6335c7e 后本机更新审计库，cargo audit 报告 RUSTSEC-2026-0740。按审计列出的修复版本更新根锁文件与涉及 zbus 的 gpui、nsh、cpui 原型独立锁文件，分别使用 6.10.0 和 5.19.2。保留审计门，不增加豁免。原型按 Windows GNU 目标复查锁定依赖，Windows 原生功能回归按常规 CI 执行。

#### D-42 补充（2026-12-30）标记定位与短诊断

标记编号可能随录制重置。桌面按编号与微秒时刻唯一匹配，同时核对回放文件、详情及布局。人工批准后复用写入前的限时往返，避免 TCP 半关闭尚未可见时移动视图。桌面线程执行前再核对接管、重启和当前目标。定位仅改变预览，保留缩放与双游标。

短诊断分别记录测试实际输出、进程回执与隔离目录清理结果。历史记录不补填新字段。目录清理成功只能证明该目录已清理，子进程、端口和锁仍需独立证据。

#### D-42 更正（2026-12-30）往返确认适用范围

自 8995423 起，本机协作 CLI 对标量写入和标记定位均只回显一次当前请求的 `OPENAPE-CHECK` 探测。无应答不得执行。标记失效与人工拒绝分开报告，失效返回 `MCP_STOP`，拒绝返回 `MCP_DENIED`。图表数据范围在请求审批及实际定位时分别核对，避免让操作者批准已经无法执行的操作。

#### D-42 补充（2026-12-31）回读定位和验收次序

单次写入与批写共用桌面回执。提交成功、写入条数与非空请求一致且服务返回有效回读时间时，回执展示末项回读微秒值。人工和 MCP 共用这个时间，禁止从审计墙钟反推。定位仍须独立批准，同时核对图表内标记编号和时标。

按本轮授权更正此前停止点。P10 全项确认后执行 P11 自动验收，冻结后才可在 WSL 与宿主机继续 P12 无人值守长测。保留人工与真机验收边界。性能测试和编译分时执行，四档固定节拍各五轮，采样延长到 30 秒用于复核短窗口波动，沿用原噪声门限，不能替代固定基线配对。

#### D-42 补充（2026-12-31）审批断连与离线证据

人工审批期间，桌面只检查当前代的非阻塞连接。对端半关闭、断开或追加意外数据时撤销待审批操作，断开授权，下一次邀请须由人工触发。检查只在审批窗口内运行，和写前往返确认各自独立。

离线统计保持三种分母。序列覆盖率以全部采样数为分母，XY 以两条序列的全部采样数为分母，每对贡献两个有效点，工况覆盖率以全部网格数为分母。事件前的负时间不能截成零。归档重开分别报告文件完整性与轴引用支持情况，未支持的轴不能据此宣称可完整复现。归档校验清单用于核对目录内部一致性，不提供来源认证。

归档轴引用复用工作区 roxmltree，限制单份 XML 为 200 万节点，并按清单字节预算约束去重后的引用。解析失败或超限时不推断为零引用。能力门禁同时检查协作动作枚举、工具注册和分发分支、运行时列表及能力清单，静态检查不能替代实窗联验。

P10.06 的摘要与完整诊断比对放在 openape-diag，通过字节和字段读取函数接收数据。CLI 与桌面仅适配 tonic，协议包保持不依赖项目内其他 crate。完整诊断与摘要不一致时不混合两份状态，优先保留可独立解释的摘要，结果未知时禁止自动重试。

#### D-42 补充（2026-12-31）候选脚本预热

宿主显式换版可附加最多 16 批隔离样例。带耗时门限时必须有样例，计时覆盖 worker 调用、输出往返与意图校验。样例使用迁移后的状态副本，重写配置代次和批号、保留建链代次。预热结果不提交，激活前重新初始化，恢复旧版失败则停用待核查。普通换版保留原入口，不代替候选性能准入。

P10.04 按 180 秒测试进程超时和 1 秒收尾余量核对普通用例，随包指南复合场景单列 600 秒。仅凭父进程退出或临时目录删除无法证明子进程端口和文件锁已释放，不据此生成成功字段。

### 2026-12-31 D-42 补充，协作记录与归档分级

桌面保留会话内翻页。operation_history 每次单独审批，收到请求时固定最近 32 条，只共享序号、时间、任务和枚举状态。审批期间产生的事件留给下次请求。静态资源和提示模板离线提供，不附带会话授权。

轻量回放报告继续兼容 v1。完整试验归档使用 v2 并单独验证必需件，缺少复现材料时不得以轻量报告通过验收。列表缓存按结构代次和行数失效，采集值刷新不重新扫描全表。

按本轮用户授权更正此前停止点。P10 全部通过后执行 P11，冻结后才执行 P12 双端无人长测。性能复测与编译、其他负载串行，保留 1.10 门限，资源有竞争的轮次仅用于排查。

#### D-42 只读协作与独立标定窗口

五项只读协作沿用显式单次审批，主通道端口由工作台提供，协议不接收地址、路径和租约。执行前进行同连接往返，响应前再次核对连接与接管。只读回执采用字段白名单、数量限制和脱敏，桌面只显示完成摘要。故障自由文本可能包含多词授权头，脱敏测试必须包含带冒号的 Bearer 形式。

独立窗口复用主工作台的标定实体，拆出时主窗口停止挂载它。按实际窗口 ID 核对关闭事件，并通过工作台弱引用恢复，避免依赖窗口根节点的包装层。显示器不可用时回退并钳制到可见范围，单屏实窗不能证明物理跨屏。

工况、选量与双游标工具共享协议参数校验。审批前冻结工况结构和游标，不复制高频采样。批准后在工作台线程同步核对结构与接管，快照过期时拒绝，游标取数限当前页选中信号。回放期间拒绝实时视图工具，避免把回放时轴与实时样本混用。

能力门禁查出三项查询的桌面入口缺失，补充始终可见的本机诊断入口。人工发起与 MCP 共享 read、字段约束和事件状态机，人工查询不授予 AI 权限。查询期间不再开放并发邀请，连接变化丢弃旧查询结果。

#### D-42 布局重开与录制对比

布局优先用启动参数指定的状态目录，未指定时用当前用户的 LocalAppData/OpenAPE。仅从桌面进程启动参数取路径，不从导入的工程参数取值。使用独占创建的同目录临时文件和重命名替换。版本或字段不兼容时保留原件，当前进程使用默认布局。只保存显示状态，重开不开放邀请、不申请写权。

对齐录制的二维分箱计数可生成样本密度、等高线和三维曲面。仅对同通道同单位的两段录制按首点对齐计算分箱均值差，缺测保留为空。未绑定标定事务时标为录制均值对比，不能直接宣称标定因果关系。

#### D-42 探测期限和资源复核

2026-12-31 同机交替采样完成，见 docs/14-performance.md。保留原噪声门限，P10.02 继续待验，不依赖超长验收绕过准入。

同步驱动调用不保证让出执行权，原探测的异步超时不能中断打开操作。每个 daemon 状态仅允许一个探测线程。超时返回 busy，驱动实际返回前保留探测槽，不宣称设备锁已释放。配置探测请求取消后不再投递迟到结果，已进入的驱动调用自行收尾。

短诊断在 Linux 使用独立会话，在 Windows 使用 Job Object，先完成进程归属绑定再启动目标。进程残留、超时清理或无法确认退出均判失败。临时设备锁检查限本例实际留下的锁文件，重获成功才清目录。随包指南两次服务退出后分别确认监听已拒绝连接。WSL 转发偶尔短暂保留旧监听，允许五秒内复核，超时不算通过。其余测试内部动态端口没有逐端口观测，不把进程退出写成端口证据。

#### D-42 试验归档与设备读页审批

2026-12-31 试验归档以材料目录下的 selection.json 为身份、实际时间窗和版本的唯一输入。禁止用工作台启动时刻、端口或当前页代填历史试验信息。预览绑定清单字节、材料摘要和最终载荷摘要。桌面显示并持有目标目录，MCP 无路径入参，仅能申请发布已有预览。确认时比较预览代次、摘要和目标，材料重验后再往返确认对端。确认后开始的文件发布应完成原子提交和重开核验，回执丢失须人工核查，不自动重试。

更正标定页查询权限说明。核对 daemon 的 get_cal_page 和 CLI 的 page_get，两者均不申请写权。读取会占用独占链路并向 ECU 发出命令，须检查交互归属。桌面协作在批准前说明该设备动作。

短诊断同一次清单核对中，同路径同格式只读一次，逐项比较实测摘要。跨清单、跨包和最终复核均重新读取。双端短诊断通过不替代系统故障注入和性能验收。

2026-12-31 实窗纠正。工程目录的 address 是设备内存位置，原文本过滤器会保留十六进制地址。13 项人工查询通过后，MCP 实窗在 project_catalog 检出了 18 个地址。保留字段类型，非空地址统一输出 [redacted] 并设置 redacted 标志，原始设备接口不变。审核结果仅统计命中字段，不在文档保存原始地址。

2026-12-31 P10.06 更正。写入失败时保留首次业务诊断。释放写权未确认作为附加原因，要求人工核查，不能覆盖拒绝或恢复失败。提交后超时按结果未知处理，禁止自动重试。交互回执按已授权会话与审计主体隔离，重复命中单列审计，只缓存白名单诊断头和载荷，并计入字节预算。协作仅返回批准范围的实测值，路径、凭据和私有说明不进入公开回执。越界拒绝后仍需人工核对才能重新邀请。

2026-12-31 P10.05b。沿用 operation_history，不带参数时仍冻结审批前的 32 条摘要。显式 follow_seconds 为 1～60 秒，由桌面展示期限、人工逐次确认。原回环连接升级为只读订阅，桌面只保留一份待发送的快照，接收端检查水位、缺口和结束帧。MCP 调用带 progressToken 时逐帧通知，最终结果限制为 512 KiB 帧数据。撤回或断连即停止，不重连、不复用授权。当前同步 MCP 连接在订阅期间不能并发发起其他请求。

P10.02 预检更正。观察器的 reserve-cpus 同时检查空闲逻辑核和整颗物理核。本机四个逻辑核分属两个物理核，工作集合 0、1 时预留一个物理核。首轮误填两个，纠正后 WSL 仍出现读入峰值，cgroup 节流计数不完整。两轮均不作性能结论，保留原 1.10 门限。

2026-12-31 P10.11～14。普通导入保留原引用并逐项报告本地绑定状态，显式重映射须在落盘前确认全部绑定成功，防止只改通道就留下失效对象。对象以稳定 ID 匹配，不按显示名自动替代。重映射作用于包内工作台引用，保留原设备连接配置，不激活硬件。只读分析复用报告模型，按序号隐藏轨迹名称，不返回路径、单位和事件备注。仅同信号同单位生成录制比较，异名样例不强行配对。离线脚本探测复用合成一拍校验，本地自检只允许默认枚举及固定说明，不接受设备连接参数。

2026-12-31 P10 协作补充。页比较需要暂时切换 ECU 标定页，按设备变更审批。仅连接声明支持原页恢复核验的 daemon，由其持有独占链路与写权直至恢复并回读。请求取消不打断收尾，恢复未确认则隔离并要求人工核查。绑定预览只输出序号、类别与状态，确认前后复核工程包及目录。协作单行上限统一为 128 KiB，通道与对象映射各限 16 KiB。

混合曲线实窗使用独立 ASC 副本。回放以首帧为原点，保留起始 Tx，后六帧整体延后 9.5 秒，给新订阅留出准备时间。保留帧内容、采样间隔、双曲线与丢帧判据。此项不证明原包短回放的冷启动能收齐首帧。

接管与页恢复故障可能同时登记。daemon 独立保存首次隔离原因，排空在途操作后再次核对，阻止接管误清闭锁。编辑器交还界面前由租约守卫持有，接收端关闭时使用原运行时释放写权。执行期间只窥读原审批连接，断连和额外数据均停止，未确认的设备结果不自动重试。

配置预检 adapter_config_check 复用主通道 Check，只接受最多 64 KiB 内联 TOML。解析错误可能包含完整输入行，MCP 仅返回有效性、固定变更类别、规范摘要、来源与提示数量，人工可通过 CLI 核查详细原因。

2026-12-31 P10.10 与 P10.14。memory_read 只接受主通道 32 位十六进制地址和 1～256 字节长度，末字节也须在地址空间内。每次审批展示地址与长度，回执复核地址、长度和字节格式。描述探测只使用人工从工程目录和配置草稿生成的 ELF/A2L 快照。审批绑定同一份内存数据，MCP 不接收路径，输出限于固定分类、计数和大小。图表选量、事件预览和采样行通过 AccessKit 暴露与画面一致的内容，以实际事件时刻核验导航。

P10.02 静默预检补充。70edecc 本机门禁结束后，WSL 35 秒窗口内 I/O PSI 峰值 2.39，pgpgin 峰值约 37 MiB/s，cgroup 节流数据不全，宿主四次采样最低可用 1257 MiB。保留 tmp/p10dec31/round9/preflight.json 与 host.csv，不放行性能基准或长测，不判产品性能回退。

2026-12-31 停止点更正。按用户最新要求，当前批次修改与短回归完成后停止。本轮不继续下一批 P10 开发，不进入 P11 冻结，不自动启动 P12、8 小时长测或现场验收。既有未验项保持未完成。

本批 calibration_batch_write 逐项审批符号、形状、原值与目标值。限制 1～256 个不同对象、每项最多五维、合计不超过 1024 个物理值。拒绝空变更、非有限数值、形状和原值不符。复用人工事务预检、写前回环确认、单批读回与逆序恢复，未知结果不得重试。布局导出预览只分享已批准的计数和固定类别，目标由人工选择，实际发布仍走原确认流程。

时间轴窗口使用已核验窗口的 WM_MOUSEMOVE 消息，避免移动宿主全局指针。只作为窗口消息悬停证据。暂停录制时，最后有效样本的时效以暂停起点核对，暂停期间事件必须严格位于缺口内，恢复边界与首个实际样本一致。

#### D-42 补充 2026-12-31 受控配置与录制

按用户最新要求继续推进 P10，保留不自动启动八小时长测的限制。构建、Windows 实窗与性能采样错开，构建并行度最多为二。清理前确认无 Rust 构建并锁定调试目录，只回收同包同目标保留最近两版后超过一天的单链接旧产物，保留发布包与验收证据。四档 CPU 波动仍用原阈值，单屏不替代跨屏验收。

工程导入和 daemon 统一使用 assembly 的 BootConfig 解析，避免导入时遗漏运行配置约束。配置提交使用独占交互租约，使空闲 daemon 可以配置。审批绑定实例、配置和建链代次，提交前确认回环对端，单次发送后复读有效配置，结果或释放状态未知时禁止自动重试。

协作流限时一秒、至多八帧，按帧限制物理值数量。录制请求绑定人工选量、录制实例与回放代次。路径由本机选择，描述文件按审批快照解析，导出 A2L 需显式指定全部变量角色并提示符号和地址披露。ASAP2 1.71 观测数组按快维在前写完整 MATRIX_DIM，保留旧格式读取。

### D-42 补记（2026-12-31，P10 批写与协作验收）

核对式批写先在独占区核查整批原值，再把人工批准的原始字节交给会话层逐项比对写前读。若后续目标发生变化，只逆序恢复此前已尝试的项，保留冲突项的外部修改。XCP 读写分离，不能据此保证设备自身在最后一次读取与下载之间不会改值。脚本控制和设备写入分开授权，隔离单拍只允许一条与已批准地址及字节完全匹配的意图进入核对式批写。禁止自动重发结果未知的请求。

桌面展示最近一次 RPC 确认的持有人，按请求发起时刻保守扣减期限。展示值不参与授权，不自动续租。人工、MCP、脚本及故障标记分别用 MF4 的 USER、TOOL、SCRIPT 和 ERROR 原因，重开保留未知值。能力门禁限制新增未豁免缺口及增加视觉豁免，允许部分事件链升级为完整覆盖。共享 UI 调用检查排除测试模块，避免测试代码掩盖生产路径回退。

为控制 Rust 产物占用，除已记录的普通调试产物外，允许在无构建且锁定目标目录时按目标及同名增量缓存保留最近两版，仅回收全目录超过六小时未更新、无符号链接的更旧缓存。短测和回收错开，发布包及证据保留。

### D-42 补记（2026-12-31，工作台显示和报告）

Windows GNU 调试版主线程在打开标定网格后发生栈溢出，原 PE 栈预留为 2 MiB。仅给 Windows 工作台可执行文件预留 8 MiB，按需提交，其他工具和 worker 不变。Map 三维预览采用固定视角网格，复用热力图采样，缺测断边。切换只影响视图，沿用视口视觉豁免。绘制和降采样只在界面线程累计计数，不在采集链路逐帧计时或输出日志。

回放报告把 NaN 解释为缺测，保留原始 MF4 和缺测比例，正负无穷仍拒绝。可复现实验归档继续拒绝所有非有限值。录制均值图的 PDF、PNG 和 SVG 一律按录制均值标注。MCP 资源中的工具定义取自实际登记的输入契约，会话日志只存最近 64 条方法、已登记工具名和结果分类，不读取宿主日志，不用于替代设备审计。

### D-42 补记（2026-12-31，批写失败和界面验收）

批写保留首次故障的类型和公开上下文。无写入尝试时标记拒绝，已执行恢复且全部核对时返回恢复完成，回滚失败保留独立诊断。失败重放复用原回执。协作端仅投影获批符号、允许的字段、数值和状态，不外发地址、任意错误正文或核查码。以上修改沿用诊断元数据，不改变已有响应结构。

观测页的仅图表模式是临时视口选择，复用已有曲线和数据源，切回原工作台不重建订阅。窗口验收优先用可访问名称定位变动的按钮，保留像素重叠、分离、暂停和采集进度的结果断言。

### D-42 更正（2026-12-31，配置兼容性）

把共享配置直接从 assembly 重新导出后，相对 origin/main 的兼容检查报 daemon 原有模块、枚举、结构体和常量移除。改为在 daemon 原模块路径编译 assembly 的同一份配置源码，两处名义类型独立，边界传递 TOML 文本。daemon 单包复查通过，见 `tmp/p10r12/compat2.log`。Windows 工作台调试验证使用 GNU，MSVC 采用对应的链接选项，须按构建结果分别记录。

### D-42 补记（2027-01-01，P10 软件证据）

以 `1c084b3` 绑定本轮原包与短诊断。复核端从 Git 读取该提交的打包和诊断代码，先核对脚本内容，再核对清单、夹具、两端安装回执与附件。额外 CLI、vcan、审批夹具、固定任务和 UDP 实测单列，不从通过结果反推预期清单。Windows 共享目录启动超时保留原记录，改用宿主本地临时卷时先核对各输入摘要，整组重测，禁止拼接成功轮次。双端性能测量与构建、清理错开。

继续沿用原 CPU 稳定门和软件验收边界。单屏布局用例不能代替物理跨屏。未给出正式脚本截止预算时只统计跨拍，不能把 2 秒进程看门狗或默认 1 毫秒采集窗口当作部署性能门。按用户最后明确的长测限制，不自动启动八小时长测。

### D-42 更正（2027-01-01，P10 验收与资源隔离）

按用户接受的变通方案，P10.07 用 Windows 上的 GPUI 逻辑工作区模拟左右副屏、100% 至 150% 缩放、重枚举与拔屏，结合宿主单屏实窗跨进程恢复。宿主只有一台显示器，不安装系统显示驱动。物理跨屏及系统 DPI 切换转 M10。性能验收仍按原门限，固定 CPU、构建与测量错开、两平台分时运行，保留所有轮次。固定节拍的预计发送量按模拟器两次 STATS 的单调时钟间隔计算，不能用另一进程的测量时长代替。CPU 超过 1.10 的组仍作未定。

文件和内联换版共用两档混合输入，挂载时冻结候选单步预算。未配置预算时禁止非演示换版，允许原版继续运行及显式回退。演示默认 100 毫秒，仅限候选验证。正式实时截止期由部署方按任务另定。脚本缓存锁和持锁回归放在宿主本地临时卷，核对证据后回收。

持续观察传输遇缺口即报告缺失范围并结束。后续事件只能从新批准的快照获取。工作台关闭旧授权，人工重新邀请后记录重同步。原始字节差异仍在审批面板逐项展示，操作摘要仅取标题，差异绑定到写入目标，避免换行导致整项无法审批。

能力事件门禁以运行回执核对。桌面工具逐项比对人工拒绝与 MCP 错误，检查来源、顺序、禁止自批、接管使旧确认失效。只读查询另核对真实 RPC 和返回值，本地工具另核对 CLI 与脱敏会话日志。逐工具拒绝测试不代表逐项成功执行，设备写入、回读、恢复和权限另用模拟 ECU 专项证明。预录 tools/list、忽略、零匹配或测试映射缺失均不能通过严格检查。

#### D-42 补记（2027-01-01，跨平台协作回归）

持续会话测试只向 Tokio 注册一次监听器，每次接收新连接后核对两端回环地址，沿用生产审批解码。生产单次邀请仍在接收后关闭监听。接管测试持有在途许可，在五秒期限内等到隔离标志再检查拒绝与排空，取消依赖调度速度的固定让出次数。两项调整均不变更业务超时或授权。

#### D-42 补记（2027-01-01，原包复核和配对噪声）

P10.02 和 P10.05 继续执行 1.10 的 CPU 稳定门。固定单核、错开构建与测试后，两版各五轮均超限。保留所有原始数据，后续需稳定的独占机器或等价环境。不得按吞吐稳定、平均 CPU 较低或选取部分轮次放行。

短诊断的进程树退出、端口采样、同址重绑和文件锁重获各自记录。采样空表不能证明未用过端口。短命的接管服务直接核对活动和隔离端点，配置变更用独立回环从站核对命令及流代次。恢复超时的未确认项不能记成功回滚，测试读取模拟端最终值也不解除业务上的未确认状态。原包证据只归属各自提交，补充的分层索引不能回填冻结清单。

混合查询以 8 个样本为上限。原夹具的一个 CAN 帧会解码四个值，两帧足以占满短订阅。改为每帧只含 EngineSpeed，CAN 和 DTO 相隔 25 毫秒，逐项核对标识及转速，仍要求两类样本都到达。生产订阅预算、解码及调度保持不变。

2027-01-01 更正。P10.04 依 D-41 以 e780ae7 本机隔离原包和受信提交的校验代码复核，另对新旧版本的双端 CLI、daemon 和脚本 worker 逐文件比较。仅在文件一致且测量驱动、夹具不变时引用旧测量，注明原始提交。不把本机软件验证替代为候选构建来源证明。仓库自托管 runner 查询为零，P10.02、05 保留未完成，等待可稳定复测的独占环境。

#### D-42 补记（2027-01-01，宿主机绑核复测）

按用户确认，在 Windows 宿主机原生复测，先 10 秒再 30 秒。单核发生订阅首帧超时后，重新固定到两个不同物理核，完整重跑两版。进程优先级及亲和性只对本次测试进程设置。用同一只读 RPC 直接取指标，保留全部启动失败和零增量窗口。Windows 进程时间与周期计数差异较大，每帧周期数仅用于诊断，维持 CPU 时间比 1.10 门限。M9-05.10、P10.02 和 P10.05 继续未定，见[性能记录](14-performance.md)。

#### D-42 补记（2027-01-01，Windows 周期负载计时）

独立占空比对照复现 Windows 进程时间对起始相位敏感的问题。M9-05.10 本机四档运行时采用同一固定宿主的 ETW 调度驻留时间，保留原进程时间和周期数作对照。此口径包含线程被调度期间的中断等开销，仅用于同机同条件比较。保留所有窗口、1.10 稳定上限和 15% 回退规则，不用去极值或周期数替代时间。另拒绝发帧率或收发计数偏离超过 1% 的窗口，防止两版同时欠载。计数差只作负载检查，不能证明内核零丢包。

按[性能复核](14-performance.md)完成 e780ae7 的 M9-05.10 及 P10 软件验收。此决策不变更受信 main 的 Linux Criterion 固定 runner 规则，不给 WSL 旧波动定因，不代替 P11 冻结、P12 长测或 M10 人工及真机验收。当前止于 P10。

#### D-42 补记（2027-01-01，集中软件验收前的工程治理）

按用户确认，在 P11 前新增 P10.15～19，保留原 P10 和 M9 的验收证据。任务历史采用追加式事件记录，跨重启还原执行过程，禁止由日志自动重发设备写入。范围和验收条件以 [todo.todo](../todo.todo) 为准。本次只调整排期。

### 2027-01-01 P10 新增项实施口径

- D-42 续。按职责拆分服务、协作和工作台模块。对共享工作台指令只做一次参数解码，保留既有 RPC 和文案兼容性。恢复中断时保留未恢复项，重新核对前不得推断成功。
- 采用独立 openape-history 库，内置 SQLite，无需现场安装数据库。设备写入仍以原事务、快照、写审计、黑匣子为准。历史库不持有设备句柄，不提供写入 RPC 或重放功能。仅在同一台机器、同一状态目录内合并桌面与服务端的记录。复用外部 daemon 时，若目录不同，桌面协作事件留在本机，服务端查询只覆盖其自身目录。
- 仅追加脱敏控制事件，按任务及步骤约束顺序，各进程使用容量 256 的队列和独立写入线程。出现存储或队列错误时，报告缺失并保留独立审计。采集样本、健康检查和周期轮询不逐帧入库。客户端来源和关联号仅作检索，不能授予权限。
- 规模、分支和重复增量检查作为日常预警，纯常量映射交给穷尽性及清单校验。全量评价单独保留覆盖、重复和逐点变异证据，明确区分编译无效、缺覆盖、存活、被测试发现。固定机测量与构建串行。保留原性能门，禁止自动进入 P11、P12 或现场验收。
- 接管后若仍需对账或回滚，工作台以安全状态机离开在途状态为闭合点。恢复成功只说明已撤回，原写任务仍按失败展示。配置与批写按业务回执判断终态，同号重试保留原批次号且不重复记执行。客户端自报父编号仅在已有本机审批记录时保留，跨进程乱序可能导致早期步骤缺父编号。
- 历史库遇到拒收或队列丢步，在状态目录保留告警文件。查询仍交付已提交页，独立标志提示历史曾丢步。底层卷完全不可写时，告警也可能无法落盘，须查进程日志和独立审计。
- 固定机复测时，模拟 ECU 从启动即限单逻辑核曾连续不出帧，旧版同样复现。仅在建链阶段允许使用同物理核的两个逻辑线程，首帧到达后立即切回原单线程掩码并核验，再预热和采样。两版同法，保留全部窗口、1.10 稳定性与 15% 回退判据。测量与编译、实窗及全量质量评价串行。
- WSL 中断后，未写完的门禁与采样不计入通过。质量评价在独立快照中执行，按源文件、工具和覆盖产物摘要复核断点。限制作业内存并保留 40 GiB 磁盘余量，编译失败、超时和不稳定测试均不得算作检出。
- 桌面壳显式区分初始、运行、退避、预算耗尽和停止。首次启动失败也按预算处理，预算为零时退出即报告放弃。拒绝重复启动及停止后再启动，避免遗失旧进程句柄。健康轮询按已用时间扣除预算，保留首次探测并避免极大时限溢出。
- 协作实窗按界面状态推进。关闭分组后须看到面板消失和新增分组，再切到标定页，核对写权控件可见才截图选量。保留首次失败截图和重复执行记录。
- 2027-01-01 本机审计库更新后，cargo audit 对 GPUI 经 ashpd 间接引入的 zbus 6.10.0 报 RUSTSEC-2026-0752。仅在 Cargo.lock 更新至 6.12.0 及其必需的宏和工具依赖，移除不再需要的 zocket，不新增直接依赖或审计豁免。更新后重新执行全套提交门禁。
- WSL 恢复更正。虚拟根卷剩余空间不能代表 Windows 宿主卷余量。本次使用独立 56 GiB 稀疏构建卷，监控发行版所在 D 盘、宿主临时文件所在 C 盘、WSL 根卷和构建卷，最低可用量依次为 80、24、40 和 6 GiB。关普通构建增量及开发、测试调试符号，变异测试仅保留当前包增量。构建与评价分阶段回收。不更改发行版分区、系统配置或用户其他项目。此约束只覆盖纳入该作业的目录。
- 2027-01-01 全仓质量评价首轮。将重复报告按同一规则、同形异义、测试与第三方区分，保留全部候选。先收拢 CLI 和桌面共用的有界 JSON 分帧、便携工程与归档的路径和发布、脚本状态编码与示例参数。只将收帧逻辑的纯字节处理放入协议层，连接、审批、超时仍由各端负责。事务账本分别解析意图与结果，任一项损坏即拒绝整条。未评完的候选及平台缺口不计为完成。
- 便携包路径逐级检查祖先，避免按序比较时遗漏被同前缀文件隔开的冲突。发布目录在改名前再核对，不覆盖期间新出现或已有内容的目录。此措施不能消除复查与改名之间的并发竞争，也无法识别被另一个空目录替换的空目录。目录应由操作者独占。
- 变异测试按包单写，检出须由基线已通过的同名测试重复失败确认。工具外层超时不得超出系统等待上限，单点超时和编译无效独立列示。缺少 LCOV 的条件编译模块、测试声明与例程须逐文件保留依据，不向 Windows 原生路径推算覆盖率。

2027-01-01 D-42 补充。Windows 写权测试在监听任务停止后仍可能有已接受的连接持有 SQLite 文件。真实路由夹具共用有时限的优雅关停，先结束客户端和订阅，再等待服务退出，最后检查目录清理或重启结果。辅助源码计入相关诊断夹具摘要。保持生产服务、权限和审计语义不变。

全量评价固定提交与逐文件摘要。修订版在不同工作树和构建目录中验证，编译仅在包间串行执行。示例没有进入工作区测试的覆盖导出时，另存示例行覆盖、变异偏移与两次失败证据，保留主报告缺口。超时与编译无效均不折算成有效检出。

2027-01-01 D-42 补充。对会改变测试夹具本身的变异，要求先确认基线可运行。SocketCAN 夹具变异若引起显式跳过，保留输出并恢复源码复测。原版恢复正常时该点单列为不稳定，恢复对照失败则停止评价。示例纳入覆盖与对应包的测试。任一不稳定或超时点均暂缓给出总分。

BLF 位 31 标记扩展帧，掩码取自 CanId 的 29 位上限。对已掩码的扩展标识符直接构造，去除不可能到达的二次越界分支。标准帧仍分别检查截断及 11 位上限。配置与枚举测试按来源、默认值、上界和空列表语义划分。

2027-01-01 D-42 补充。Windows 对活动 SQLite 文件的字节范围锁也可能阻止普通文件读取。批写脱敏测试在服务运行期间核对交互回执和审计，释放客户端并等待关停后，再逐文件检查持久态，最后删除目录。检查须确认历史库存在，任何文件读取错误都失败。该检查覆盖正常关停后保留的内容，不能证明运行期间已删除的临时文件从未包含敏感信息。

2027-01-01 D-42 补充。socketcand 帧数据按经典 CAN 的八字节上限解析，只接受偶数个 ASCII 十六进制字符。非法载荷统一报传输错误，避免对多字节字符按字节下标切片。通道名继续按既有协议限制检查。

socketcand 和 ZLG 收包用已耗时抵扣请求预算，避免极大时限与当前时刻相加溢出。ZLG 每次调用厂商接收接口最多请求 5 毫秒，驱动提前空返时，在锁外补足至多 1 毫秒的轮询间隔，受剩余预算限制。零时限仍试取一次。目的在于避免长时间独占驱动锁，同时限制空转。驱动本身不按时返回、锁竞争和系统唤醒迟延仍可能超时。软件范围以可控时钟和模拟驱动验收，实际硬件时序由现场复核。

2027-01-01 D-42 补充。标定编码对 64 位整数按精确的二次幂做排他上界，避免最大整数转为浮点数后向上取整，拒绝饱和写入。位字段使用移位做符号扩展，解复用前检查选择器自身的声明帧长。数据集符号按全体条目查重，保留原地址排序。XCP 线格式 ID 复用符号的首尾空白规则。CAN 名称仍按 DBC 原文保留，空名称在读回时拒绝。公开的 MeasurementKey::can 仍可由外部调用者传入空名，改变其返回类型需要单独处理兼容性。

Windows CI 53092807970 中，探测回执与驱动就绪通知可能同时可读。测试以可控时钟先等模拟驱动持锁，再推进到设定期限，并复核超时后的重复请求拒绝和解锁。仅测试启用 Tokio 时钟控制。生产探测超时与写权策略保持原值。

2027-01-01 D-42 补充。协作续传采用调用方已成功接收的序号。解析快照可以提前去重和检查顺序，遇到停止请求时只汇总已经交付的帧。缺口只推进至缺口末尾，心跳不推进水位。收到同水位的快照且没有新事件时允许正常结束，保留截断提示。首次收到的就是结束帧、或结束水位不匹配仍是协议错误。每次新连接仍需人工批准。

切换标定页分开记录页号解析、写权、可选基线核验、下发、底层返回与 RPC 再次回读。只有底层调用成功才写入 applied。复核断链后保留该步骤，不推断设备已回到原页，不重发。基线只记录是否一致。脚本以数值意图号关联请求，仍由随机任务号区分不同执行。独立采集脚本没有上游审批时不生成虚构父任务。

2027-01-01 D-42 补充。页比较子任务只继承跟踪上下文，由原请求负责终态，恢复判断及接管逻辑保持不变。历史序号检查只能识别丢步或重号，另以真实控制流程回执核对必要阶段，避免代码漏记某一步却仍连续编号。跨入口测试使用独立演示状态目录，比较设备回读、错误语义、事务号与审计，不比较独立任务生成的随机编号。
