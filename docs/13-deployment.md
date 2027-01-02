---
type: architecture
status: active
summary: "部署形态与网关边界：本机、独立服务、车载盒子三形态，daemon 对外四条契约、配置驱动接入的权限与落点、交互与写权租约的网关边界、前端三条纪律与 nginx/Caddy 反代示例"
updated: 2026-12-30
---

# 部署形态与网关边界

daemon 只管硬件与会话，**远程接入、认证与多用户一律交给前置网关**。部署了网关就有远程能力，没部署就只有本地——能力按部署组合，代码零分叉（[decisions.md](decisions.md#d-22-远程接入由前置网关承担)）。

## 三种形态

| 形态 | 组成 | 安全边界 | 适用 |
|---|---|---|---|
| 本机单机 | daemon + 桌面应用或浏览器 | 回环，仅本机可达 | 台架旁单人作业 |
| 独立服务 | daemon + 前置网关 | 网关做 TLS 终结、认证、方法级 ACL | 办公室多人看同一台 ECU |
| 车载盒子 | 同上，跑在随车硬件上 | 同上，证书走离线自签 | 实车路试 |

三形态用的是同一份 daemon 二进制和同一份前端产物，差别只在启动参数与前置代理。

## daemon 对外契约

daemon 承诺且仅承诺以下四条，任何反向代理只要满足这四条就能接：

1. **明文 HTTP/1.1**，不做 TLS、不做认证。能连上 daemon 就等于有全部权限，因此**永不直接暴露到非可信网络**。
2. **默认只绑 `127.0.0.1`**，靠 `--listen` 显式开放（[decisions.md](decisions.md#d-22-远程接入由前置网关承担)）。形态由这一个事实决定：绑回环即本机形态，绑 `0.0.0.0` 或内网地址即服务形态，此时必须部署网关。
3. **静态页与 gRPC 同端口同前缀**——这是 [decisions.md](decisions.md#d-05-api-形态) 的单端口约束，跨端口会让 `CorsLayer` 覆盖不到预检，浏览器侧必挂。
4. **`GET /healthz` 返回 200**，供上游探活。

## 前端三条纪律

反向代理换谁都不影响 daemon，真正会出问题的是这三条：

**一、API 地址不写死。** grpc-web client 用同源相对路径（空 baseUrl 或 `location.origin`），不硬编码 `http://localhost:8080`。写死了反代后就是跨域，而 tonic 的 CORS 预检会在路由前返回 400。

**二、只支持部署在根路径。** Vite 的 `base` 保持 `/`，不支持 `/openape/` 这类子路径挂载——那要前端所有资源路径与 gRPC 前缀同步改，是纯粹的麻烦来源。

**三、长流的刷新依赖代理配合。** server-streaming 被上游缓冲时，现象是「页面能开、gRPC 调用也成功、但曲线不动」。配置侧见下节，这是部署时最容易漏的一处。

## 网关配置示例

### nginx

nginx 默认 `proxy_buffering on`，必须显式关掉：

```nginx
server {
    listen 8443 ssl;
    server_ssl_certificate     /etc/openape/server.crt;
    server_ssl_certificate_key /etc/openape/server.key;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_buffering off;
        proxy_read_timeout 3600s;
        proxy_set_header Connection "";
    }

    location = /healthz {
        proxy_pass http://127.0.0.1:8080/healthz;
        access_log off;
    }
}
```

### Caddy

Caddy 的 `flush_interval` 默认即为 `-1`（每次写出立即刷），此处显式写出是为了表达意图——与 nginx 的默认行为正好相反：

```
:8443 {
	tls internal

	reverse_proxy 127.0.0.1:8080 {
		flush_interval -1
	}
}
```

`tls internal` 用内置 CA 自动签发与轮换，全程离线——车载盒子没有公网时这是省事的那条路。nginx 侧等价做法是手动 `openssl req` 签一张自签证书并处理客户端信任。

两者的取舍：nginx 打包更小（静态 3–10MB）、生态更熟；Caddy 是静态单文件（~40MB）、配置更短、离线 TLS 免手工。资源极紧的盒子选前者，其余选后者。

## 桌面形态（Windows）

`crates/ui-tauri` 的 `openape-desktop` 是一个壳，不是第二套界面：它**把窗口导航到 daemon 自己发的页面**。于是 `location.origin` 天然等于 daemon，上面"地址一律相对"的纪律在桌面里照旧成立，gRPC 同源、不需要 CORS，前端零改动。

- **sidecar 由壳拉起**：壳挑一个回环端口（默认 47711，被占就顺延 8 个，`OPENAPE_PORT` 可改），用 `openaped --listen … --static-dir …` 起子进程，轮询 `GET /healthz` 通了才导航。窗口先显示自带的启动页，失败时显示一页说明加 daemon 日志路径。
- **已有 daemon 就复用**：启动时先探首选端口，通了就直接用它，不再起第二个——不然会和终端里的 CLI 抢设备锁；关窗也不动它（不是壳起的，壳不收）。
- **崩了重起，关了收尸**：daemon 意外退出后按退避重起（3 次预算），成功即重新导航（旧页面上的流已经断了）；关窗时壳杀掉自己拉起的 sidecar 再退出。逻辑在 `supervisor`，与 Tauri 无关，Linux 上也能跑单测。
- **日志**：`%LOCALAPPDATA%\openape\logs\shell.log`（壳做了什么）与同目录的 `daemon.log`（daemon 的 stdout/stderr）。
- **找东西的顺序**：daemon 与前端产物都先看"和自己并排"，再按开发态上溯找 `target/{debug,release}/openaped.exe` 与 `ui/dist`；`OPENAPE_DAEMON` / `OPENAPE_UI_DIR` 可覆盖。找不到前端不算错：daemon 照常提供 API，页面显示"未构建前端"。
- **已知缺口**：daemon 目前只能在 Linux 上编（`socketcan` 是 Linux-only，`bus-zlg` 从未在 Windows 编译过），所以 Windows 上双击拉起真 daemon 还差一步，见 todo 的 M5-20。

## CLI 经 daemon 复用会话

daemon 一旦拿到设备锁，直接开总线的 CLI 就会撞锁。`--via-daemon` 让 CLI 走 gRPC：
`read` 由 daemon 代做（读之前它会让采集泵让开接收端，读完恢复），`probe` 由 daemon
回答自己已知的能力与建链信息。地址必须写成等号形式 `--via-daemon=URL`，不带值用
`http://127.0.0.1:47711`——clap 的可选值会贪婪吃掉后面的子命令名。

## 前端构建与产物

- **包管理器用 npm**，不引 pnpm/yarn：Vite 在 npm 下已够用，少一个要装、要进 CI 的工具。
- **产物不入库、也不编进二进制**。`ui/dist` 由 daemon 启动时从可配目录读取。若用 `include_dir!` 打进二进制，cargo 构建就依赖 npm 产物，`cargo test` 在干净环境必然失败。
- **静态文件缺失时降级而非失败**：API 照常提供，静态路由返回明确提示（未构建前端），不 panic、不静默 404。
- **前端检查不进提交钩子**。以独立脚本 `script/frontend-check.sh` 提供（M2-13 建，内容为 `npm ci && tsc --noEmit && vite build`），挂在 CI 上跑（`.github/workflows/ci.yml` 的 `frontend` job，M5-14）。理由是耗时长且依赖本地 node 环境，挂 pre-commit 只会逼人用 `--no-verify`，连带绕过 `commit-msg` 校验。
- **TypeScript 侧代码生成用 protobuf-ts**：纯 node，不需要 protoc 与 protoc-gen-grpc-web 插件，原生支持 grpc-web transport。

## 认证与多用户不在 daemon 内实现

2026-12-20 更正（RH-04）：旧文的 Session/Write、Session/Observe 示例并非真实路由。0.4.0 将原 OpenApe 服务拆分，旧客户端须重新生成并与网关规则同步切换。网关默认拒绝未知路径，按下列完整前缀授予权限。

| 权限 | gRPC 和 gRPC-Web 路径前缀 |
|---|---|
| 只读查询 | `/openape.v1.Session/`、`/openape.v1.Project/`、`/openape.v1.Metrics/` |
| 标定写入与审计 | `/openape.v1.Write/` |
| 采样流与录制回放 | `/openape.v1.Recording/` |

M5-21 补充：只读用户还可访问 `/openape.v1.Catalog/`。将 `/openape.v1.ProjectLoader/LoadProject` 单独授权给工程操作员。保留原 Project 服务签名，避免在现有 Rust trait 上增加必需方法。认证仍由前置网关承担。

## 自研精简网关的触发条件

反代是成熟领域，自研要重新解决分块流式转发、`Connection` 头、长连接超时、慢客户端背压、TLS 终结——这些 nginx 与 Caddy 已经踩平了十年，收益只是省几十 MB。

**触发条件**（满足其一才做）：目标盒子放不下 40MB 静态二进制；或需要深度特化，例如 ACL 直接读取本项目工程配置、内置带 ECU 语义的健康检查。届时的做法是用 workspace 已有的 axum + tower 出一个 `gateway` crate，静态链接量级 3–5MB。

## 连接配置与回读（M5-32）

`openaped --config connection.toml --daq-event 2 --sample 0x1000:2` 先装载内置默认值，再读文件，最后应用显式命令行参数。此例最终事件号为 2。连接来源互斥，未知字段保留兼容性，高于支持范围的版本拒绝。

```toml
schema_version = 1
xcp_udp = "127.0.0.1:5555"
xcp_udp_headered = true
dto_header = "xcplite"
daq_event = 1
address_extension = 0
daq_timestamp = true
```

网关按完整方法授权。只读用户可查 `/openape.v1.Configuration/GetConfig`，仅受信操作员可调用 `/openape.v1.Configuration/SetConfig`。后者接受整份 TOML 内容，沿用 CLI 覆盖，校验通过才替换内存配置，不修改启动文件、不接受新回放路径。读取返回最终配置，拒绝后保留原值。离线更新不会自动连接。连接源、帧 ID、传输头需要重连，在线采集参数调整由 M5-22 单独处理。

M5-22 将 `/openape.v1.Control/` 留给连接操作员。离线时先通过 SetConfig 指定连接，再调用 ConnectEcu、SetCapture 和 Disconnect。断开后必须重新订阅样本流。

### 配置驱动接入（M9-02）

上面那份 `schema_version = 1` 的连接配置仍然有效，v2 在它之上加两个新表：`[adapter]`（来源标识、超时、重连）与 `[[adapter.fields]]`（字段映射）。三条版本规则：

- 缺 `schema_version` 与高于本软件支持的版本一律拒绝；新表 `[adapter]` / `[[adapter.fields]]` **严格拒绝未知键**（写错键名静默不生效比报错难查得多），旧表与顶层继续容忍未知键。
- v1 文件带 `[adapter]` 会被新版拒绝并提示升级——不忽略、也不悄悄按 v1 解释。
- 工具输出适配配置一律写 `schema_version = 2`（`openaped --print-config`、`AdapterConfig/Export`）。旧程序按"高版本拒绝"挡住 v2，所以**不能拿旧程序启动成功来证明适配配置生效**：手写的 v1 加新键会被旧程序忽略。

```toml
schema_version = 2
channel = "vcan0"

[adapter]
source_id = "bench-a"
timeout_ms = 150
reconnect_attempts = 2
reconnect_delay_ms = 40

[[adapter.fields]]
id = "rpm"
can_id = 0x123
extended = false
frame_len = 8
start_bit = 0
width = 16
endian = "little"
signed = false
scale = 0.5
offset = 3.0
```

运行期入口是 `AdapterConfig` 服务。建议前置网关按完整方法授权，不对整个前缀只配一种角色：

| 方法组 | 建议授权 | 请求头处理 |
|---|---|---|
| `Effective`、`Export`、`Check`、`Transactions` | 只读用户或配置只读角色 | 不要求租约 |
| `Probe` | 连接操作员 | 原样转发 `x-openape-interaction`（如提供） |
| `Apply`、`Rollback` | 配置操作员 | 原样转发 `x-openape-interaction`（如提供） |

建议网关只做身份与方法级 ACL，不自行判定交互锁；`Probe` 与 `Apply` / `Rollback` 的 `x-openape-interaction` 请求头应保留转发，不得剥离、替换，也不得把 `x-openape-lease` 当成交互租约。旧的 `Configuration/SetConfig` 保留它原有的限制（任何变更都要求先断开），并且**不允许用 v1 文档清空当前的 v2 专有字段**。

| 方法 | 做什么 | 副作用 |
|---|---|---|
| `Check` | 运行时校验一份文档 | 不开设备、不写文件、不换代次 |
| `Apply` | 守卫复核 → 快照落盘并同步 → 意图记账 → 设备侧 → 一次发布 | 成功换代次；拒绝时零下发零发布 |
| `Rollback` | 回到**当次运行**里最近一次成功切换前的有效配置 | 成功产生新代次 |
| `Probe` | 只读探测本地通道 | 显式占设备锁，失败/取消/超时都释放；已有活动连接时拒绝抢占 |
| `Effective` | 有效配置回读：规范化值、来源、摘要与代次 | 无 |
| `Export` | 导出当前有效配置（v2 TOML） | 无 |
| `Transactions` | 配置事务账本与未闭合意图 | 无 |

`Apply` / `Rollback` 必须带操作标识、主体、实例标识与预期代次：实例或代次不符即拒绝（重启过、或者别人已经改过）。**同值不递增代次**（判据是规范化摘要，不是口头声明）。

快照与账本落在 `--state-dir` 下的受限目录：`config-snapshots/<操作标识>.json` 与 `config-tx.jsonl`（只追加，与标定写入审计分开记账）。快照存变更前后的完整规范化有效配置、来源、实例与代次、关联设备标识与 DAQ 布局引用，**不存令牌与凭据**；引用跨重启可解析并校验摘要。启动先扫描未闭合意图：纯软件变更注明重启已失效并结案，涉及设备的**冻结来源**，须比对快照与独立读回后授权核查——不按启动配置推断旧结果，也绝不重放命令或自动套用旧快照。

设备侧与软件侧分开报告（`not_dispatched` / `confirmed` / `restored` / `unknown`）：映射切换不发设备命令，按样本边界切换；未知一律不发布并要求重新建链，**不许把旧快照当成设备已恢复的证明**。

## 写权与网关（M5-27）

`WriteLease/GetHolder` 可供查询。仅给写入角色授权 `Acquire` 和 `Release`，单独限制 `/openape.v1.WriteLease/TakeOver` 为经认证的人工操作员。daemon 在本机信任边界内接受自报类别与名称，不能据此鉴别真实人类身份。网络部署必须由网关校验身份、限制接管路径，使用 TLS，并避免记录响应凭据及 `x-openape-lease`、`x-openape-interaction` 请求头。

- 更正 D-28 的租约草案：同名客户端能伪造署名，因此使用服务端随机签发的短期持有凭据。默认 30 秒，固定到期。WriteMemory、SetCalPage、DiffPages（会临时切页）、Unlock 需要凭据。持有者以 `类别:名称@公开会话号` 进写入审计，旧 WriteRequest.actor 不参与鉴权。
- 设备断开、接管、释放或到期后旧凭据失效。网络客户端意外消失只能靠到期回收，CLI 每次操作后主动释放。Web 只在内存持有，接管需明确确认。拒绝由 `x-openape-reason` 和 `x-openape-action` 给出原因与下一步。
- 写操作先取得连接与独占事务，再查租约并持锁到操作结束。已开始的写入与接管串行。网关必须允许这些元数据通过，不能把写权授予所有能查看目录的访客。

### 交互租约与写权租约的网关边界

对 `Interaction` 服务，建议前置网关按完整方法授权：

| 方法 | 建议授权 | 说明 |
|---|---|---|
| `Acquire`、`Heartbeat`、`Release` | 经认证的交互用户或交互操作角色 | 原样转发 `x-openape-interaction`；授权依据是网关认证身份，不是请求体内的 `actor` |
| `GetHolder` | 只读用户或观察者 | 仅查询持有者信息，不在响应中返回令牌 |
| `TakeOver` | 经认证的人工操作员，单独授权 | 不随普通交互角色默认放行，不授予 AI、CLI 或服务账号，也不采信请求体自报的 `human` |

`x-openape-interaction` 与 `x-openape-lease` 相互独立：前者用于交互租约，后者用于 ECU 写权。网关应分别转发、分别授权，不得用其一替代另一枚；交互令牌不授予写入，写权令牌也不授予交互。既有的 `/openape.v1.WriteLease/TakeOver` 与新增的 `/openape.v1.Interaction/TakeOver` 同样仅限人工授权，建议使用单独放行规则并记录审计。

令牌禁止写入日志：网关必须在访问日志、应用日志、调试日志、Tracing 和错误详情中省略或脱敏 `x-openape-interaction`、`x-openape-lease` 请求头，以及申请/接管响应中的令牌字段；审计只保留认证主体、方法、结果和必要的会话或持有者标识，不记录令牌原文。

## 无硬件演示（M5-23）

在源码工作区使用 `openaped --demo`，从另一终端执行 `openape project --json` 查看工程。演示模式自动装载示例 ELF 与 A2L，通过进程内 UDP 回环启动模拟 ECU，默认采集 obs_flags 和 obs_rpm。启动文件来自构建时工作区的 fixtures，移动二进制时仍需保留这些文件。演示模式与真机参数、外部配置、差异档案和自选工程互斥。断开后可用 ConnectEcu 重建演示会话，内存恢复示例初值。

写入走正常的写权、快照和审计。示例标量 cal_kp 初值 1.5，曲线 cal_axis_x 有三个浮点数。该模式用于软件回归，真实设备差异仍由 M10 验证。

## 同时观察 CAN 与 XCP（M5-24）

本机通过 `--dbc fixtures/dbc/typical.dbc` 指定 DBC，可组合 CAN、socketcand 或 ASC/BLF 回放。UDP 和演示模式不携带原始 CAN 帧。DBC 启动时只读加载，改动需重启。目录 `Catalog/ListMeasurements` 将 DBC 信号与 XCP 观测量一同返回，CAN 项没有 ECU 地址，不能作为写入目标。

采集权限可放行 `/openape.v1.Observation/StreamMixed`。一个接收泵按同一时钟分别输出原始 DAQ 样本和 CAN 信号的稳定 ID、原始位、物理值。请求的 can_ids 为空时返回全部绑定信号，非空时只返回选中项。XCP 仍由 SetCapture 配置，客户端沿用原始 PID 与 DTO 布局。两类样本按到达顺序交付，绘图按时间戳对齐。

### 批量写访问控制

网关默认拒绝 `/openape.v1.Calibration/WriteBatch`，只给获准写入的主体放行，并转发 `x-openape-lease`。请求体署名不能替代租约。RPC 成功返回仍须检查 `committed`。失败展示 `failure` 和所有 `unrestored` 项，逐址核对读回值、快照与审计。调用方断开后已启动的批次仍可继续，超时或断开后先核对结果，禁止盲目重放。

## 2026-12-21 只读遥测补充

网关需将 `/openape.v1.Telemetry/StreamValues` 纳入观测读取权限。该流含原始 DAQ 载荷与解码值，空 CAN 过滤列表会返回所有可用信号。过滤条件不能承担授权，未获全量观测权限的客户端不得直接访问。原 Observation 路由保留。

## 2026-12-21 Windows 部署更正

上文 Tauri 壳作为历史对照保留。Windows MSVC 已能构建 daemon 和 GPUI 工作台，CI 已通过健康检查。当前 Windows 调试包包含 openape-ui-gpui.exe、openaped.exe、openape.exe、demo 目录、许可、版本、提交和校验清单。解包后保持相对位置，运行 `openape-ui-gpui.exe --demo` 进入演示。Linux 包独立提供 Web。连接与操作说明见 [桌面工作台](16-gui.md)。

写入网关将 `/openape.v1.CalibrationView/` 与 Calibration、WriteLease 一起限制为标定权限。ReadValues 读取设备原值，Prepare 返回写请求但不写设备，二者都需要写权令牌。不要将其加入公共观测白名单。

## 交互操作的恢复与核查

代理须原样透传变更编号 `x-openape-request-id` 和桌面接管确认的 `x-openape-expected-session`。后者只用于比对公开会话 ID，身份和接管权限仍由网关验证。接管时若持有者已变，刷新状态后重新确认。

状态目录的 `interaction.jsonl` 记录交互归属与带编号请求的 RPC 收尾。RPC 成功仅表示服务端已返回业务结果，还要核对提交状态、未恢复项和写审计。

人工接管会阻止新操作，并在等待前独占创建并同步 `takeover.pending`。其中 `instance`、`sources`、`human`、`previous` 分别标识实例、来源、接管人和原持有者。`operations` 按操作号索引，普通操作的值为方法名，批写则记录方法 `method`、事务号 `transaction`（可能为空）和结果 `outcome`。

| 批写结果 | 含义 |
| --- | --- |
| `not_dispatched` | 尚未下发 |
| `unknown` | 已进入下发阶段，结果未核清 |
| `committed` | 已提交 |
| `failed_no_unrestored` | 失败，无未恢复项 |
| `unrestored` | 存在未恢复项 |

排空后，daemon 核对登记原文，将最终快照和 `requires_review` 追加到 `takeover.jsonl`。任一结果为 `unknown` 或 `unrestored` 时，该字段为真，拒绝接管。超时、取消、登记变化、审计失败或无法删除登记时也保持隔离。即使 `requires_review` 为假，仍须成功写入交互接管审计并删除登记才会解除隔离。

重启时若仍有 `takeover.pending`，daemon 跳过自动建链并拒绝主动操作。人工恢复须先确认旧执行单元已停止，按来源、操作号和事务号对照快照、配置事务、写审计及独立读回。未核清前禁止重发。确认安全后由操作员停服、留存并移出待核查记录，再重新启动。

#### 批写结果落盘失败

即使故障时无人接管，daemon 也会阻止新的主动操作并尝试创建 `takeover.pending`。独立的批写故障登记含 `reason=batch_journal_failure`、事务号 `transaction`、`outcome=unknown` 和 `requires_review=true`。遇到并发接管保留原登记。若状态目录整体不可写，隔离登记也可能失败。此时必须在重启前按日志中的事务号核查账本、逐项审计、快照与独立读回，禁止自动重放。

### 版本化订阅部署限额与预览分段

进程首次使用 Adapter/SubscribeVersioned 时读取以下环境变量一次，修改后需要重启。只接受不超过默认值的正整数，未配置、零、格式错误或超出范围时使用默认值。部署时应核对第一个超出名额的订阅收到 ResourceExhausted。

| 变量 | 默认值 | 含义 |
| --- | ---: | --- |
| OPENAPE_SUBSCRIPTION_SLOTS | 16 | 全进程订阅名额 |
| OPENAPE_SUBSCRIPTION_SLOT_BYTES | 4194304 | 单份序列化载荷上限，字节 |
| OPENAPE_SUBSCRIPTION_SLOT_ITEMS | 1024 | 单份排队和在途数据事件上限 |

各槽独立，降低名额不会扩大单槽。每槽通知区为 16384 字节与单槽字节数四分之一向下取整的较小值。单事件无法放入数据区或缺口摘要无法放入通知区时，排空已有内容后报告资源不足。应用队列和进程内存的实测区别见 [性能基线](14-performance.md)。

桌面向 Telemetry/StreamValues 发送元数据 `x-openape-segments: 1`。网关需透传该头。协商后，布局变更或接收端广播覆盖时，服务端在下一个实际数据批前发送一条边界消息，frame 存在、sample 为空、values 为空。桌面从下一点起另画一段，边界不产生观测值或录制行。未协商的旧客户端沿用原消息序列。

## 2026-12-31 脚本运行态网关更正

网关必须默认拒绝新增的 `/openape.v1.ScriptRuntime/` 服务，不得被前述通用反代 `location /`、只读或写入前缀及通配规则被动放行。确需开放时按完整方法单独授权，`/openape.v1.ScriptRuntime/Inspect` 只授予明确需要查看脚本运行态身份的主体，`/openape.v1.ScriptRuntime/Change` 只授予单独批准的变更主体。`Inspect` 只对已运行且未配置 `--script-lease` 的脚本宿主返回版本，`Change` 另需通过 daemon 交互独占门并携带有效 `x-openape-lease`，同时核对请求中的 `expected` 与当前版本一致。网关须原样透传 `x-openape-lease` 与请求中存在的 `x-openape-interaction`，不得替调用方申请、生成、复用或相互替代凭据，也不得记录令牌。daemon 只能校验本机签发的租约和交互门，不能证明远程身份或人工审批，这些仍由网关的认证、角色隔离和操作审计承担。

`ScriptRuntime` 仅控制无写权脚本运行态。未配置 `--script-lease` 的 Lua 宿主没有 ECU 写入能力，只产出候选取值与写意图，控制请求使用的临时写租约只用于本次 RPC 验权，不会传给 Lua 或 worker，带写权宿主的 `Inspect` 与 `Change` 都会被拒绝。`trial` 在隔离 worker 内以空输入批运行一拍，回执只包含候选输出与意图计数，不替换活动脚本，不把意图送入正式队列，不写入 ECU，也不产生设备写审计。`deploy` 只接收有界内联源码，经身份、交互接管、未确认意图、预热与状态兼容检查后在批间切换。`rollback` 的 `source` 为空，只回退一个最近成功版本，二者成功时都会产生新的脚本代次。超时、断连或回执不确定时先重新 `Inspect` 并核对运行报告与审计，禁止网关自动重试或重放。行为条件与失败边界见 [17-script.md](17-script.md#2026-12-31-脚本运行态控制面更正)。

`openape mcp` 的 assisted 工具 `script_host_runtime` 是本机主通道的逐次人工审批入口，不扩张网关信任面。它只接受 `inspect`、`trial`、`deploy`、`rollback` 与内联 `source`，审批前经 `Inspect` 冻结脚本实例、代次、配置版本、连接 epoch 与摘要，审批后身份变化即拒绝。`inspect` 仅复核身份未变，其余动作临时取得并释放写租约，调用 `Change` 后核对回执中的实例、代次和部署源摘要。版本冲突须刷新身份后重新审批，未知结果须核对运行报告与审计，禁止自动重发。该入口不接受路径，也不改变脚本 worker 的进程与 Lua 沙箱边界。本节只记录控制面与部署安全边界，不构成验收结论。

补充更正（2026-12-31）。网关默认拒绝整个 `/openape.v1.CheckedCalibration/`，仅对获独立设备批写授权的主体开放完整路径 `/openape.v1.CheckedCalibration/WriteBatch`。该方法可内嵌隔离脚本试运行，授权范围包含执行候选代码与设备写入，不能从普通脚本控制或读取权限推导。禁止自动重试或携带重放编号。透传本次写租约及适用的交互凭据，日志不采集源码、令牌或原始标定内容。此前所述单拍回执在只有一条意图时另含用于核对的地址和数据摘要。
