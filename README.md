# OpenAPE

**Open** Automotive **P**arameter **E**ditor —— an open automotive calibration tool in Rust.

Rust 开发的开放汽车标定工具：XCP-on-CAN 观测量采集与标定量读写、ELF / A2L / DBC 解析、headless daemon + Web UI（本地与远程同一套页面）。设计取向与选型依据见 [docs/](docs/README.md)（中文）。

[![CI](https://github.com/MNFConde/openape/actions/workflows/ci.yml/badge.svg)](https://github.com/MNFConde/openape/actions/workflows/ci.yml)

> 状态：M4（MVP 面）已完成，M5 收尾中——XCP-on-CAN 采集与标定写入、ELF/A2L/DBC/CDF/MF4 解析、录制与离线重开、回放后端都在 vcan 与夹具上验过；真机抽验（周立功 CAN-FD 卡 + 目标 ECU）与桌面壳未做，进度见 [todo.todo](todo.todo)。License：Apache-2.0 OR MIT（双许可）。

> 状态更正（2026-12-21）。上句保留为早期阶段记录，旧句中的“桌面壳未做”已由后续实现取代。当前仓库已有 GPUI + GPUI Kit Windows 工作台、Linux Web 包，以及带 `VERSION`、`COMMIT` 和 `SHA256SUMS` 的便携调试包。便携包支持无硬件演示和示例 ASC 回放，Windows MSVC 调试包已于 3e66d7b 通过托管验证，真实 ZLG 卡与目标 ECU 留到 M10 验收，阶段状态以 [todo.todo](todo.todo) 为准。

## 便携包

[script/package_release.py](script/package_release.py) 把已构建产物与示例夹具整理成可移动目录，不负责编译。原生平台构建和核验时会运行冒烟，异平台跳过目标二进制启动，仍核对目录结构、清单与文件哈希。下面的示例同时作为 M8-05 的便携包演示与回放入口。

| 平台 | 可执行文件 | 界面 | 共用内容 |
|---|---|---|---|
| Windows | `openape-ui-gpui.exe`、`openaped.exe`、`openape.exe` | 原生 GPUI 工作台 | `demo/`、`LICENSE`、`VERSION`、`COMMIT`、`SHA256SUMS` |
| Linux | `openaped`、`openape` | `ui/` 静态 Web 页面 | `demo/`、`LICENSE`、`VERSION`、`COMMIT`、`SHA256SUMS` |

`demo/` 固定包含 `desktop-demo.asc`、`typical.dbc`、`test.elf`、`elf-export-golden.a2l`。请保持包内相对位置，并把 `--state-dir` 指向包外目录，避免运行产生的审计和快照破坏 `SHA256SUMS`。夹具用途见 [fixtures/README.md](fixtures/README.md#回放夹具与便携包示例)。

生成和核验命令可用以下形式。

```bash
python3 script/package_release.py --bin-dir target/debug --out tmp/openape --platform linux
python3 script/package_release.py --verify tmp/openape --platform linux
```

脚本复制包到临时目录后运行冒烟，核对 `openape --version`、`/healthz`、Linux 首页字节、工程观测量和指标。演示模式要求见 `xcp:obs_rpm` 与 `xcp:obs_flags`，回放模式要求见 `can:00000100:EngineSpeed` 与 `xcp:obs_flags`，两种模式都要求收到至少三条 DAQ 样本且丢帧为零。回放夹具只有三帧 XCP 数据，计数超过三也会判失败。

### 无硬件演示

Windows 直接在解包目录运行桌面演示。工作台会启动并监护同目录的 `openaped.exe --demo`，关窗时回收该子进程。

```powershell
.\openape-ui-gpui.exe --demo
```

需要命令行核对时，在一个终端启动 daemon，在另一个终端查询工程和指标。

```powershell
$state = Join-Path $env:TEMP 'openape-demo-state'
.\openaped.exe --demo --listen 127.0.0.1:47711 --state-dir $state
```

```powershell
.\openape.exe --json --via-daemon=http://127.0.0.1:47711 project
.\openape.exe --json --via-daemon=http://127.0.0.1:47711 metrics
```

Linux 便携包提供 Web 工作台。启动后用浏览器打开 `http://127.0.0.1:47711/`，CLI 使用相同地址查询。

```bash
state="$(mktemp -d)"
./openaped --demo --listen 127.0.0.1:47711 --state-dir "$state" --static-dir ui

./openape --json --via-daemon=http://127.0.0.1:47711 project
./openape --json --via-daemon=http://127.0.0.1:47711 metrics
```

演示模式在进程内启动模拟 ECU 和 UDP 回环，自动装载示例 ELF、A2L，并采集 `obs_flags` 与 `obs_rpm`。它不需要硬件、vcan 或 root，用于检查软件链路，不模拟真实 ECU 怪癖。`cal_kp` 初值为 `1.5`，可用于验证写权、快照、审计和读回。若 `47711` 已占用，可换一个空闲回环端口并同步替换 `--listen` 与 `--via-daemon`。

### 回放示例

先停止占用同一端口的演示服务，再启动回放。自动验收还会用包外的版本 1 配置显式指定默认收发 ID，删除测试副本后核对配置和用户文件未变。以下回放命令把随包 ASC、DBC 和 A2L 接回同一条采集通路。`desktop-demo.asc` 含三帧 `0x100` CAN 数据与三帧 `0x601` XCP DTO 数据，`--sample 0x403c:2` 把 PID 0 的两个数据字节声明为 `obs_flags`。

Windows 在一个终端启动回放 daemon，在另一个终端连接 GPUI 工作台或查询 CLI。工作台无参数启动时会探测并复用 `OPENAPE_PORT` 指向的健康 daemon，默认端口为 `47711`。

```powershell
$state = Join-Path $env:TEMP 'openape-replay-state'
.\openaped.exe --replay demo\desktop-demo.asc --dbc demo\typical.dbc --a2l demo\elf-export-golden.a2l --sample 0x403c:2 --listen 127.0.0.1:47711 --state-dir $state
```

```powershell
$env:OPENAPE_PORT = '47711'
.\openape-ui-gpui.exe
.\openape.exe --json --via-daemon=http://127.0.0.1:47711 project
```

Linux 在解包目录启动 daemon，再用浏览器打开同一地址。以下各组命令中的 CLI 查询均在另一终端运行。

```bash
state="$(mktemp -d)"
./openaped --replay demo/desktop-demo.asc --dbc demo/typical.dbc --a2l demo/elf-export-golden.a2l --sample 0x403c:2 --listen 127.0.0.1:47711 --state-dir "$state" --static-dir ui

./openape --json --via-daemon=http://127.0.0.1:47711 project
```

回放工程应同时出现 `can:00000100:EngineSpeed` 与 `xcp:obs_flags`。三帧结束后 `metrics` 的 `daq_frames_total` 为 3，`dropped_frames_total` 为 0。回放是单向离线观察，不连接 ECU、不占设备锁，也不能作为标定写入目标。底层回放后端支持 ASC 和 BLF，本便携包冒烟只验证随包 ASC；真实硬件支持边界见 [docs/13-deployment.md](docs/13-deployment.md) 与 [docs/16-gui.md](docs/16-gui.md)。

## 开发者须知

- 项目规则入口：[AGENTS.md](AGENTS.md)（中文，AI 协作与质量门禁的单一起点）
- 提交前门禁与钩子安装见 `.agents/rules/commit.md`（一次性：`git config core.hooksPath .githooks`）
- Contributor guidelines: read `AGENTS.md` first; commit messages follow Conventional Commits and are hook-enforced.

### Web 自动回归

浏览器测试独立放在 [ui/e2e](ui/e2e/smoke.mjs)。Linux 下用 Node 22 和 Chrome，指定 OPENAPE_WEB_PACKAGE 为含 openaped 和 ui 的便携包目录，默认使用 tmp/openape。测试只连接自己启动的回环演示服务，核对实时曲线、写权拒绝、取消、确认后恰好一次标定审计和释放写权。失败截图保存在 tmp/web-check-* 目录。

```bash
npm ci --prefix ui/e2e --ignore-scripts
CHROME_BIN="$(command -v google-chrome)" npm --prefix ui/e2e test
```
