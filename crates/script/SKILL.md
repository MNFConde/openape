---
name: openape-script
description: 为 OpenAPE 编写现场转接脚本（Lua 5.4，ABI 1）：宿主接口、沙箱边界、字段映射与端序/缩放/复用写法、诊断怎么读、可以调用哪些工具自检。
---

# OpenAPE 现场转接脚本

## 什么时候用

用户要写或改一份**转接脚本**（把 CAN 帧 / XCP DTO 解成逻辑信号、按超时维护状态、
需要时发出标定写意图），或者要把一份已有脚本放进 OpenAPE 跑。复杂采集逻辑与
临时字段映射走脚本，长期有效的连接与映射走 `[adapter]` TOML（M9-02），不要在脚本
里重造配置。

## 先查工具，再写脚本

```bash
openape script capabilities          # 后端、版本、ABI、资源上限、被禁用的逃逸接口
openape script samples               # 端序/缩放、复用、私有 DTO、超时样例
openape script check <file>          # 快速校验：编译 + 初始化 + 跑一拍，出错给分阶段诊断
openape script check --raw-json <f>  # 同上，机读
openape script verify <file>         # 放到共用向量上跑：端序/缩放、复用、DTO/ODT、超时、畸形包
openape mcp                          # 以 MCP 服务方式暴露上面这些工具（stdio）
```

`openape script verify` 用的是 `fixtures/script-tasks/adapter-reference.lua` 同一组
向量（`crates/script/src/vectors.rs`），偏差按用例名 + 期望/实测给出。

## 宿主接口（ABI 1，冻结）

三段式：`load(源码, 选项, ABI) → 只读制品`、`init(配置摘要) → 初始状态`、
`step(state, batch) → 输出批 + 候选状态 + 事务意图`。

脚本必须定义两个全局函数。首次初始化只执行一次 `init`。工作进程重启时会重新执行 `init` 装载制品，下一批仍使用宿主已提交的状态。

```lua
state_version = 1                     -- 可选：状态版本，迁移前宿主先比它

function init(config)                 -- config: { config_digest, generation, fields }
  return { last_us = 0 }              -- 状态表：只能放整数、浮点、文本
end

function step(state, batch)           -- 原地改 state，返回 (outputs, intents)
  return { { key = "rpm", physical = 1.0 } },
         { { id = 1, address = 0x2000, data = "\x01\x02" } }
end
```

`batch` 的字段：

| 字段 | 含义 |
|---|---|
| `batch_no` / `seq` | 批号与输入端序号，宿主单调递增；跳号、回退、重放整批拒收 |
| `generation` | 配置代次；不符即拒收 |
| `epoch` | 建链代次 |
| `time_us` | 逻辑时间（微秒），**不是**宿主墙钟 |
| `frames` | `{ id, extended, data }`，`data` 是字符串，用 `string.byte` 取字节 |
| `dtos` | `{ odt, data }`，`odt` 是绝对 ODT 号（私有布局自己定） |
| `signals` | `{ key, raw, physical }`，`raw` 是 64 位整数（无符号按位解释，别转浮点） |

输出：`{ key = "...", physical = <有限浮点> }` 的数组；状态只准标量；意图是
`{ id, address, data }`，只有映射里声明可写的地址能过，越权整批不提交。

## 沙箱边界（写之前先知道）

- 只有 `string` / `math` / `table` 与基础库；**没有** `io`、`os`、`package`、
  `debug`、`coroutine`、FFI；`load` / `loadfile` / `dofile` / `string.dump` 被置空。
- 单次 `step` 有指令预算，到顶即以 `limits_exceeded` 中断；堆内存有硬上限。
- 宿主把编译与执行放在 daemon 之外的受限工作进程里；脚本崩溃、挂死、吃满内存
  只打掉这个进程，宿主继续服务，状态从上一份已提交快照继续。
- 失败路径不提交候选状态、不执行意图；设备已执行但应答不明按未确认处理，不重放。

## 字段映射怎么写对

1. **位编号**：小端起始位是最低位、往高位连续；大端起始位是最高位，按锯齿序
   （字节内 7→0 递减，跨字节回到 7）。两种都按 `cal-core` 逐位校验越界。
2. **顺序**：先取原始位 → 符号扩展 → 乘比例加偏置。顺序颠倒会得到"看起来对"的错值。
3. **64 位**：`raw` 保持整数全幅，不要转 `float`（2^53 以上会丢精度的引擎已被淘汰）。
4. **复用**：选择器无条件解（可以与复用字段同帧，也可以分居两帧）；按**未缩放
   原值**比对 `mux_value`——选择器自己带 `scale`/`offset` 时也不是拿物理值去比；
   选择器**缺失**或未命中时，复用字段都不出值，选择器本身照出。这两条最容易写错，
   向量里各有用例盯着（`mux_selector_missing_no_output` /
   `mux_selector_raw_not_physical` / `mux_selector_physical_collision`）。
5. **超时**：用 `batch.time_us` 做差，不要用墙钟；状态放 `state` 表。

## 诊断怎么读

`openape script check` 的输出按固定四段：**阶段**（load/compile/init/step/host）、
**稳定码**（`syntax_error`、`missing_entry`、`runtime_error`、`limits_exceeded`、
`unauthorized_intent`、`non_finite` 等）、**源位置**、**期望/实测与下一步**。

源位置分三档，**不会编行号**：编译错误与 Lua 运行期错误给精确的 `行:列`；
`limits_exceeded` 给调试钩子看到的真实当前行（只有行、没有列）；宿主读返回值或
复核意图时才发现的问题（`type_error`、`non_finite`、状态类型、越权意图）Lua 那边
没报错，位置只能给到 `function step(` 的定义行（列号记 0）——这种就按稳定码去定位
"哪个返回值 / 哪条意图"。

常见码的修法：

| 码 | 含义 | 修法 |
|---|---|---|
| `syntax_error` | 语法不过 | 按行号修；缺 `end` 会在文件末尾报 |
| `missing_entry` | 缺 `init` 或 `step` | 两个全局函数都要有 |
| `runtime_error` | 运行期出错 | 看行号那行的取值为空/越界 |
| `limits_exceeded` | 指令或内存超限 | 缩小循环或减少每拍工作量 |
| `type_error` | 状态或输出类型不符 | 状态只放整数/浮点/文本；输出要有 `key` 与 `physical` |
| `non_finite` | 出现 NaN/无穷 | 检查除以零与无效换算；位置是 `function step(` 的定义行 |
| `unauthorized_intent` | 意图地址越权 | 期望值就是允许清单（如 `0x2000/2 字节`），实测是你的越权地址；只写清单里的地址 |
| `state_too_large` | 状态超长 | 最多 256 项，键和值合计不超过 64 KiB。宿主可设更低上限 |

## 自检回路

改完脚本按这个顺序跑：`check` → `verify` → 有偏差时按 `verify` 给出的用例名
（如 `big_16bit_start7_scaled`）回去看对应的提取分支；`verify` 失败时它的下一步会
按用例名指到本文的「字段映射与端序/缩放」「字段映射与复用」「状态与超时」小节
（**不要**去查命令行参数，参数没错）。`fixtures/script-tasks/`
里有一组带缺陷的样例脚本（语法、入口、运行期、死循环、状态类型、越权意图、非
有限输出、端序改错、复用改错），可以直接对照练习诊断。
