---
type: reference
status: active
summary: "M7-03 Windows 桌面框架选型、可复跑原型、采样边界和复验条件"
updated: 2026-12-20
---

# Windows 桌面框架评估

[决策 D-32](decisions.md#d-32-windows-桌面采用-egui2026-12-20) 选择 egui。目标是同时看曲线和修改标定表，能把面板拖回主窗口，也能另开原生窗口。现有 Tauri 壳保留作迁移对照，暂不删除。

## 原型与基线

| 候选 | 工具链与功能结果 | 限制 |
|---|---|---|
| [egui](../spikes/gui/egui/main.rs) / eframe 0.38.1、egui_dock 0.23.0 | Windows 运行通过。曲线和可编辑虚拟表分栏，标签可拖放，另开原生曲线窗口 | 浮动标签与原生视口是两种机制，跨原生窗口拖放、布局恢复未验 |
| [CPUI 0.4.0](../spikes/gui/cpui/main.rs) | Windows 运行通过。表格可编辑，可切换右侧、浮层和独立窗口 | 原型只实现固定位置切换，通用拖放停靠仍需开发 |
| [GPUI 0.3.0 + GPUI Kit 1.0.0](../spikes/gui/gpui/main.rs) | 选择 gpui-pre、component、assets。gpui-macros 在 trim_prefix_suffix 报 E0658 | 编译停在依赖，应用层实现未验证 |
| [NSH 0.10.1](../spikes/gui/nsh/main.rs) | 选择 nsh-platform-gpui，实际依赖 gpui-fast 0.1.23，在 drop_guard 报 E0658 | NSH 是上层方案，此后端与上一行并非同一组依赖。应用层未验证 |
| [Tauri + WebView2](../crates/ui-tauri/src/main.rs) | 既有壳支持监督进程；[现有页面](../ui/src/main.ts)使用 uPlot，最多 600 点 | 没有同负载的万行表与多窗停靠，保留功能基线，无可比性能数字 |

两个编译错误只适用于此次锁文件与 Rust 1.99.1，不据此否定框架的 Windows 支持。为避免生产工具链升级和维护依赖补丁，本轮不选这两条路径。原型各自锁定传递依赖，直接版本集中在根 Cargo.toml 的 workspace.metadata.gui，隔离于生产依赖图。工作区审计不包含试验锁文件。单独审计 egui 原型的 234 个依赖未发现漏洞，paste 1.0.15 有一条停维警告，正式接入时重新审计。

## Windows 台式机采样

2026-12-20，Ryzen 5 9600X，Radeon RX 9070 GRE 与 Radeon Graphics，高性能电源计划。WSL 交叉构建 Windows GNU dev，关闭调试符号和增量编译，在 Windows 实际运行。两者请求 1440 × 900 主窗、持续重绘，使用各自默认布局。未操作鼠标、未打开第二窗口，编辑和拖动延迟未采集。

| 原型 | 回调间隔 p50 / p95 | 进程 CPU 均值 | 平均工作集 | 进程最忙 GPU 引擎均值 |
|---|---:|---:|---:|---:|
| egui | 16.672 / 17.115 ms | 4.95% | 107.0 MiB | 1.0% |
| CPUI | 21.267 / 26.971 ms | 8.23% | 38.6 MiB | 缺测，无匹配 PID |

[共同输入](../spikes/gui/capture.txt)来自 daemon 的 [演示采集](../crates/daemon/examples/gui_capture.rs)，取 1024 个 PID 0 样本，小端 obs_flags 减 100 再除 900。[共享负载](../spikes/gui/workload.rs)用相移生成八道各 1024 点，填充 10000 × 8 表格。回放固定数据消除网络抖动，不含 RPC 开销。两组均为单轮探索，布局、绘图与刷新策略会影响结果。

- 应用回调跳过 30 次，随后取 300 个间隔，排序取第 150、285 项。原始微秒记录见 [egui](../spikes/gui/egui/frames-us.txt) 与 [CPUI](../spikes/gui/cpui/frames-us.txt)。未采集显示呈现时间。
- 单独运行计数器探针，预热 2 秒后每秒一次共 10 次，CPU 按整机逻辑处理器归一，表中为算术平均。见 [egui](../spikes/gui/egui/samples.csv) 与 [CPUI](../spikes/gui/cpui/samples.csv)。未确认实际使用哪张显卡。GPU 无匹配不能填零。
- egui 的停靠实现减少了桌面适配工作，此次间隔更稳定且进程 CPU 较低。CPUI 节省约 68 MiB 工作集。仅凭 CPU 或 GPU 占用无法推断续航。

## 复跑与验收

见[脚本台账](../script/scripts.md)。Windows CI 对两个能构建的候选运行滚动、末行编辑保持测试，并验证 egui 无窗口绘制与双面板存在。Windows GNU 本机通过三项，探针自测通过 45 个断言。远端 CI、真实窗口交互和真 sidecar 尚待验证。

M9 在同一台集显笔记本固定亮度、刷新率与电源计划，统一优化构建，按静置、八道滚动、滚动编辑、双窗拖动分别复测。用 PresentMon 取呈现间隔，探针同步采集 CPU、GPU 和外接整机功率计数据。至少重复三次，记录硬件、驱动、电源模式与掉帧；功耗或驱动兼容性无法满足出差场景时，先核对按需重绘与限帧效果，再复评 CPUI。当前整机功耗和集显笔记本数据均缺测。
