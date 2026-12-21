---
type: reference
status: active
summary: "M5-18 代码质量台账：历史 mutator、当前 CRAP 104 项分流和 dryer 边界"
updated: 2026-12-21
---

# 代码质量台账

本页承接 M5-18，记录历史 mutator 与 CRAP 证据、三态结论和待验证项。dryer 只记录已核对的事实边界，不把尚未逐项证成的候选写成结论。
2026-12-20 更新：M6-03 合入归档中的 12 个行为测试，全量测试通过。下方归档阶段的未执行说明只反映当时情况，未重新运行变异扫描。


## 证据口径

- 本页由 `tmp/m518` 的 M5-18 成果迁入 `ed93549` 归档。`tmp/m518` 的扫描来自 workspace 0.3.0 隔离树，`ed93549` 已是 0.4.0，包含设备锁上移、工程装载和 RH-04 服务拆分等变化；因此下列 CRAP、dryer 数值和局部 mutator 行号只是历史证据，不能冒充当前归档基线。
- 历史主线是 2026-11-08 的全仓 mutator 首扫。按任务登记为 104 个存活点，现存 EDN 能重建 103 个。少掉的 1 个在 todo 中归入 `bus-socketcan`，该 crate 在扫描后发生改造，无法还原具体站点。
- `tmp/m518` 的局部扫描日志共 167 条结果，包含 88 killed、21 survived、58 uncovered，不能替代全仓结果；定向日志虽声明 319 sites / 30 files，但只输出 5 个文件并以退出码 3 结束，也不能作为全仓完成证据。名为 `bus-replay-test` 的日志实际是 mutator 输出，不是测试通过记录。
- 历史 CRAP 基线来自 `tmp/m518` 的扫描产物，覆盖 965 个函数，严格高于阈值 10 的条目为 81 个。`openape_format_elf::integer_of` 恰为 10.0，单列说明，不计入 81 个高值项。
- 历史 dryer 基线为 1174 个候选，其中 289 个相似度恰为 1.00。已经确认的边界只有 `xcp-proto` 协议解码群和 `ui/src/generated/**` 生成代码，其余候选尚未逐项归类。
- 本轮只移植并静态核对，没有编译、运行测试或重跑全仓检查。新增测试只能记为行为钉子，不能提前记为“真缺口已杀”或已重建覆盖率。

## 三态结论

| 结论 | 判定条件 |
|---|---|
| 真缺口已杀 | 新行为测试已在统一环境执行，且对应变异在复扫中为 killed |
| 豁免 | mutator 只接受等价变异、不可达分支、环境限制三类。CRAP 的协议或 schema 真值表按 `cairn/code-quality.md` 的既有口径登记，并在每行写明触发条件 |
| 待拆 | 旧结果仍为 survived，或测试虽已补入但尚未执行与复扫，或证据不足以证明三类豁免 |

本轮新增行为测试以后必须经过复扫才能转为“真缺口已杀”。本轮没有任何条目满足该条件。

## 2026-11-08 mutator 全仓历史台账

### 按 crate 汇总

| crate | 旧全仓存活 | 等价变异 | 不可达分支 | 环境限制 | 待拆 |
|---|---:|---:|---:|---:|---:|
| `bus-socketcan` | 1 | 0 | 0 | 0 | 1 |
| `cal-core` | 21 | 2 | 0 | 0 | 19 |
| `daemon` | 2 | 0 | 0 | 0 | 2 |
| `diag` | 15 | 2 | 1 | 0 | 12 |
| `format-a2l` | 3 | 0 | 0 | 0 | 3 |
| `format-cdf` | 6 | 0 | 0 | 0 | 6 |
| `format-dbc` | 11 | 0 | 0 | 0 | 11 |
| `format-mf4` | 3 | 3 | 0 | 0 | 0 |
| `session` | 4 | 0 | 0 | 0 | 4 |
| `sim-ecu` | 29 | 9 | 4 | 1 | 15 |
| `xcp` | 9 | 0 | 0 | 1 | 8 |
| **合计** | **104** | **16** | **5** | **2** | **81** |

### 逐项台账

旧行号来自 2026-11-08 扫描时的函数范围，仅用于定位。归档合入后必须按 0.4.0 源码重新映射。

| 编号 | 位置 | 变异 | 结论 | 依据 |
|---:|---|---|---|---|
| 1 | `crates/cal-core/src/dataset.rs::defn/new` L96-120 | `0 -> 1` | 豁免：等价变异 | 重复分支成立时 pair[0] 与 pair[1] 的符号相同，错误载荷不变 |
| 2 | `crates/cal-core/src/hex.rs::defn/encode` L7-14 | `* -> /` | 豁免：等价变异 | 只改 String 预分配量，容量不足时自动增长，输出不变 |
| 3 | `crates/cal-core/src/ir/mod.rs::defn/new` L198-203 | `> -> >=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 4 | `crates/cal-core/src/ir/mod.rs::defn/is_empty` L334-336 | `&& -> \|\|` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 5 | `crates/cal-core/src/ir/mod.rs::defn/is_empty` L334-336 | `&& -> \|\|` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 6 | `crates/cal-core/src/ir/axis.rs::defn-/fmt` L570-579 | `> -> >=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 7 | `crates/cal-core/src/ir/axis.rs::defn-/fmt` L570-579 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 8 | `crates/cal-core/src/ir/axis.rs::defn/is_empty` L143-145 | `&& -> \|\|` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 9 | `crates/cal-core/src/ir/axis.rs::defn-/resolve_values` L681-749 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 10 | `crates/cal-core/src/time.rs::defn-/civil_from_days` L57-70 | `+ -> -` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 11 | `crates/cal-core/src/time.rs::defn-/civil_from_days` L57-70 | `- -> +` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 12 | `crates/cal-core/src/value.rs::defn-/read_u32` L125-131 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 13 | `crates/cal-core/src/value.rs::defn-/read_u32` L125-131 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 14 | `crates/cal-core/src/value.rs::defn-/to_signed` L149-152 | `>= -> >` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 15 | `crates/cal-core/src/value.rs::defn-/to_signed` L149-152 | `<= -> <` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 16 | `crates/cal-core/src/value.rs::defn-/to_unsigned` L144-147 | `>= -> >` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 17 | `crates/cal-core/src/value.rs::defn-/to_unsigned` L144-147 | `<= -> <` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 18 | `crates/cal-core/src/value.rs::defn/decode` L13-38 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 19 | `crates/cal-core/src/value.rs::defn/decode` L13-38 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 20 | `crates/cal-core/src/value.rs::defn/encode` L42-90 | `! -> ` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 21 | `crates/cal-core/src/value.rs::defn/from_physical` L107-123 | `\|\| -> &&` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 22 | `crates/daemon/src/boot.rs::defn/open_udp_session` L233-269 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 23 | `crates/daemon/src/service.rs::defn-/now_us` L790-795 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 24 | `crates/diag/src/blackbox.rs::defn-/hex` L179-188 | `* -> /` | 豁免：等价变异 | 只改 String 预分配量，不改变十六进制输出 |
| 25 | `crates/diag/src/blackbox.rs::defn-/unix_ms` L172-177 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 26 | `crates/diag/src/fault.rs::defn/new` L61-66 | `> -> >=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 27 | `crates/diag/src/metrics.rs::defn-/add` L155-165 | `== -> !=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 28 | `crates/diag/src/metrics.rs::defn-/add` L155-165 | `== -> !=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 29 | `crates/diag/src/metrics.rs::defn-/rate` L168-182 | `< -> <=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 30 | `crates/diag/src/metrics.rs::defn-/rate` L168-182 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 31 | `crates/diag/src/metrics.rs::defn-/rate` L168-182 | `/ -> *` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 32 | `crates/diag/src/metrics.rs::defn/record_daq_frames` L53-60 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 33 | `crates/diag/src/metrics.rs::defn/record_dropped_frames` L63-67 | `> -> >=` | 豁免：等价变异 | 0 走 fetch_add(0)，计数不变且无其他可观察副作用 |
| 34 | `crates/diag/src/metrics.rs::defn/record_dropped_frames` L63-67 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 35 | `crates/diag/src/metrics.rs::defn-/percentile` L186-192 | `1 -> 0` | 豁免：不可达分支 | 唯一调用方只传 50、99、100，且空切片已提前返回，rank 不会为 0 |
| 36 | `crates/diag/src/metrics.rs::defn-/rust_resident_bytes` L203-219 | `* -> /` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 37 | `crates/diag/src/metrics.rs::defn-/rust_resident_bytes` L203-219 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 38 | `crates/diag/src/metrics.rs::defn-/unix_secs` L194-199 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 39 | `crates/format-a2l/src/convert.rs::defn-/axis_of_descr` L304-342 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 40 | `crates/format-a2l/src/convert.rs::defn-/axis_of_descr` L304-342 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 41 | `crates/format-a2l/src/writer.rs::defn-/needs_compu_method` L304-307 | `&& -> \|\|` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 42 | `crates/format-cdf/src/assign.rs::defn/is_complete` L34-36 | `&& -> \|\|` | 待拆 | 行为测试已补入，已通过测试，尚未复扫，不能记已杀 |
| 43 | `crates/format-cdf/src/parse.rs::defn-/line` L127-129 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 44 | `crates/format-cdf/src/parse.rs::defn-/value_cont` L322-375 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 45 | `crates/format-cdf/src/parse.rs::defn-/variant_value_cont` L288-318 | `> -> >=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 46 | `crates/format-cdf/src/parse.rs::defn-/variant_value_cont` L288-318 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 47 | `crates/format-cdf/src/parse.rs::defn-/variant_value_cont` L288-318 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 48 | `crates/format-dbc/src/parse.rs::defn-/raw_intel` L194-206 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 49 | `crates/format-dbc/src/parse.rs::defn-/raw_intel` L194-206 | `>= -> >` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 50 | `crates/format-dbc/src/parse.rs::defn-/raw_motorola` L208-230 | `< -> <=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 51 | `crates/format-dbc/src/parse.rs::defn-/sign_extend` L232-241 | `\|\| -> &&` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 52 | `crates/format-dbc/src/parse.rs::defn-/sign_extend` L232-241 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 53 | `crates/format-dbc/src/parse.rs::defn-/sign_extend` L232-241 | `\|\| -> &&` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 54 | `crates/format-dbc/src/parse.rs::defn-/sign_extend` L232-241 | `>= -> >` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 55 | `crates/format-dbc/src/parse.rs::defn-/sign_extend` L232-241 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 56 | `crates/format-dbc/src/parse.rs::defn/encode` L165-176 | `< -> <=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 57 | `crates/format-dbc/src/parse.rs::defn/encode` L165-176 | `/ -> *` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 58 | `crates/format-dbc/src/parse.rs::defn-/note_skipped` L276-290 | `\|\| -> &&` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 59 | `crates/format-mf4/src/lib.rs::defn/finish` L187-194 | `false -> true` | 豁免：等价变异 | 赋值后 open 不再被读取，Writer 随后被消费并 finalize |
| 60 | `crates/format-mf4/src/lib.rs::defn/write_row` L162-179 | `+ -> -` | 豁免：等价变异 | 旧实现只改 Vec 预分配量，容量不足时自动增长 |
| 61 | `crates/format-mf4/src/lib.rs::defn/write_row` L162-179 | `1 -> 0` | 豁免：等价变异 | 旧实现只改 Vec 预分配量，容量不足时自动增长 |
| 62 | `crates/session/src/recorder.rs::defn-/format_value` L288-294 | `== -> !=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 63 | `crates/session/src/recorder.rs::defn-/format_value` L288-294 | `&& -> \|\|` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 64 | `crates/session/src/recorder.rs::defn-/format_value` L288-294 | `< -> <=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 65 | `crates/session/src/recorder.rs::defn-/run` L256-285 | `/ -> *` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 66 | `crates/sim-ecu/src/lib.rs::defn-/new` L633-635 | `1 -> 0` | 豁免：不可达分支 | 沿用 2026-11-05 M2 判定，seed\|1 只影响伪随机序列，不产生错误结果 |
| 67 | `crates/sim-ecu/src/lib.rs::defn-/dispatch` L184-377 | `>= -> >` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 68 | `crates/sim-ecu/src/lib.rs::defn-/dispatch` L184-377 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 69 | `crates/sim-ecu/src/lib.rs::defn-/dispatch` L184-377 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 70 | `crates/sim-ecu/src/lib.rs::defn-/dispatch` L184-377 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 71 | `crates/sim-ecu/src/lib.rs::defn-/dto_of` L157-172 | `1 -> 0` | 豁免：等价变异 | 沿用 M2 判定，只改 Vec 预分配量，slice 内容不变 |
| 72 | `crates/sim-ecu/src/lib.rs::defn-/dto_of` L157-172 | `* -> /` | 豁免：等价变异 | 沿用 M2 判定，只改 Vec 预分配量，slice 内容不变 |
| 73 | `crates/sim-ecu/src/lib.rs::defn-/dto_of` L157-172 | `< -> <=` | 豁免：等价变异 | 长度恰为 8 时 resize(8) 为空操作，触发与不触发结果相同 |
| 74 | `crates/sim-ecu/src/lib.rs::defn-/get_seed` L388-405 | `> -> >=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 75 | `crates/sim-ecu/src/lib.rs::defn-/get_seed` L388-405 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 76 | `crates/sim-ecu/src/lib.rs::defn-/get_seed` L388-405 | `\|\| -> &&` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 77 | `crates/sim-ecu/src/lib.rs::defn-/get_seed` L388-405 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 78 | `crates/sim-ecu/src/lib.rs::defn/new` L86-101 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 79 | `crates/sim-ecu/src/lib.rs::defn/on_tick` L143-155 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 80 | `crates/sim-ecu/src/daq.rs::defn/set_mode` L148-153 | `1 -> 0` | 豁免：等价变异 | prescaler 为 0 和 1 都在首 tick 出帧并清零，每分钟率相同 |
| 81 | `crates/sim-ecu/src/lib.rs::defn-/emit_daq` L595-610 | `> -> >=` | 豁免：等价变异 | 沿用 M2 判定，额外调用会由 record_dropped_frames 的零值守卫收回 |
| 82 | `crates/sim-ecu/src/lib.rs::defn-/emit_daq` L595-610 | `1 -> 0` | 豁免：等价变异 | 沿用 M2 判定，record_daq_frames(0) 在入口直接返回 |
| 83 | `crates/sim-ecu/src/lib.rs::defn-/next_delay` L613-627 | `0 -> 1` | 豁免：不可达分支 | 且仅当 as_nanos 超过 u64 纳秒最大值的极端输入触发 |
| 84 | `crates/sim-ecu/src/lib.rs::defn-/next_delay` L613-627 | `0 -> 1` | 豁免：不可达分支 | span 由 2 倍计算得到，只可能是偶数，不会等于 1 |
| 85 | `crates/sim-ecu/src/lib.rs::defn-/next_delay` L613-627 | `0 -> 1` | 豁免：不可达分支 | 所在 span==0 分支在当前夹具和可用配置范围内不可达 |
| 86 | `crates/sim-ecu/src/lib.rs::defn-/next_delay` L613-627 | `+ -> -` | 豁免：等价变异 | 沿用 M2 判定，抖动区间只差 1 纳秒，不改变采样的有效性与可重复构造 |
| 87 | `crates/sim-ecu/src/lib.rs::defn-/next_delay` L613-627 | `1 -> 0` | 豁免：等价变异 | 沿用 M2 判定，取模上界差 1 纳秒，不改变配置范围与出帧纪律 |
| 88 | `crates/sim-ecu/src/lib.rs::defn/serve_udp` L531-586 | `+ -> -` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 89 | `crates/sim-ecu/src/lib.rs::defn/serve_udp` L531-586 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 90 | `crates/sim-ecu/src/lib.rs::defn/serve_udp` L531-586 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 91 | `crates/sim-ecu/src/lib.rs::defn/serve_udp` L531-586 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 92 | `crates/sim-ecu/src/lib.rs::defn/serve_udp` L531-586 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 93 | `crates/sim-ecu/src/lib.rs::defn/serve_udp` L531-586 | `1 -> 0` | 豁免：等价变异 | record_daq_frames(0) 在入口直接返回，统计不变 |
| 94 | `crates/sim-ecu/src/lib.rs::defn/serve_with_metrics` L481-519 | `+ -> -` | 豁免：环境限制 | 沿用 M2 判定，覆盖路径依赖 vcan 端到端夹具，变异环境无法稳定取得设备 |
| 95 | `crates/xcp/src/can.rs::defn-/download_capacity` L512-523 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 96 | `crates/xcp/src/can.rs::defn-/start_and_map` L636-688 | `1 -> 0` | 豁免：环境限制 | 待改点位于 XCPlite 0x27 的 SELECT+SYNCH 回退路径，外部依赖不作为常驻测试环境 |
| 97 | `crates/xcp/src/can.rs::defn-/upload_name_cap` L487-493 | `1 -> 0` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 98 | `crates/xcp/src/can.rs::defn-/verify` L527-557 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 99 | `crates/xcp/src/can.rs::defn-/verify` L527-557 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 100 | `crates/xcp/src/can.rs::defn-/write_entries` L585-625 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 101 | `crates/xcp/src/can.rs::defn-/parse_connect_info` L794-827 | `< -> <=` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 102 | `crates/xcp/src/can.rs::defn-/parse_event_summary` L770-785 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 103 | `crates/xcp/src/can.rs::defn-/parse_event_summary` L770-785 | `0 -> 1` | 待拆 | 旧全仓仍存活，尚无经执行验证的三类豁免证据 |
| 104 | `crates/bus-socketcan/src/testing.rs` 或同 crate 其他源文件，站点缺失 | 无法还原 | 待拆 | todo 汇总记 1 条，现存 2026-11-08 EDN 已无对应函数。该文件在扫描后发生改造，无法还原站点。 |

### 2026-12-20 隔离树局部扫描新发现

下列 13 个存活点来自 `tmp/m518` 的 0.3.0 局部扫描，不在 2026-11-08 的 104 条汇总内。局部扫描不能替代全仓扫描；其中 I6～I12 所在实现已在 0.4.0 归档变化，行号与站点必须在当前树复扫后重新定位。

| 编号 | 位置 | 变异 | 结论 | 依据 |
|---:|---|---|---|---|
| I1 | `crates/bus-replay/src/asc.rs` 第 32 行 words[0] | `0 -> 1` | 待拆 | 补了坏时间戳用例，已通过测试，尚未复扫 |
| I2 | `crates/bus-replay/src/blf.rs` 第 55 行扩展 ID 错误分支 line: 0 | `0 -> 1` | 豁免：不可达分支 | id & 0x1FFF_FFFF 的结果必在 CanId::extended 合法范围内 |
| I3 | `crates/bus-replay/src/blf.rs` 第 60 行标准 ID 的 u16 转换错误分支 line: 0 | `0 -> 1` | 待拆 | 补了 16 位以上标准 ID 用例，已通过测试，尚未复扫 |
| I4 | `crates/bus-replay/src/blf.rs` 第 64 行标准 ID 的 11 位校验错误分支 line: 0 | `0 -> 1` | 待拆 | 补了 11 位以上标准 ID 用例，已通过测试，尚未复扫 |
| I5 | `crates/bus-replay/src/blf.rs` 第 69 行帧长错误分支 line: 0 | `0 -> 1` | 待拆 | 补了 65 字节数据用例，已通过测试，尚未复扫 |
| I6 | `crates/bus-socketcan/src/testing.rs` 第 70 行 | `0 -> 1` | 待拆 | 0.3.0 局部扫描存活，当前归档未复扫 |
| I7 | `crates/bus-socketcan/src/testing.rs` 第 76 行 | `true -> false` | 待拆 | 0.3.0 局部扫描存活，当前归档未复扫 |
| I8 | `crates/bus-socketcan/src/testing.rs` 第 91 行 | `delete !` | 待拆 | 0.3.0 局部扫描存活，当前归档未复扫 |
| I9 | `crates/bus-socketcand/src/lib.rs` 第 149 行 | `> -> >=` | 待拆 | 0.3.0 局部扫描存活，当前归档未复扫 |
| I10 | `crates/bus-socketcand/src/lib.rs` 第 154 行 | `/ -> *` | 待拆 | 0.3.0 局部扫描存活，当前归档未复扫 |
| I11 | `crates/bus-socketcand/src/lib.rs` 第 171 行 | `> -> >=` | 待拆 | 0.3.0 局部扫描存活，当前归档未复扫 |
| I12 | `crates/bus-zlg/src/lib.rs` 第 61 行 | `0 -> 1` | 待拆 | 0.3.0 局部扫描存活，当前归档未复扫 |
| I13 | `crates/ui-tauri/src/page.rs` 第 40 行保留字符判断 | `\|\| -> &&` | 待拆 | 补了 RFC 3986 非保留字符集合用例，已通过测试，尚未复扫 |

局部扫描的其余文件没有被这份记录覆盖。没有输出不等于零存活。

## 本轮行为测试

下表只说明测试源码已落在归档中，不说明它们已经通过或已经杀死变异。

| 路径 | 行为钉子 | 对台账的作用 |
|---|---|---|
| `crates/session/src/write.rs` | 4 条会话测试覆盖单点写、错误长度提前拒绝、跨档回滚拒绝和同档回滚审计 | 为 `write_one` 与 `restore_snapshot` 补行为前置，待统一编译后重建 CRAP |
| `crates/bus-replay/src/asc.rs` | 非数字时间戳必须报告首列原文与行号 | 对应局部存活点 I1 |
| `crates/bus-replay/src/blf.rs` | 标准 ID 超过 11 位、超过 16 位以及 65 字节数据都必须报告 frame 0 | 对应局部存活点 I3、I4、I5；I2 仍按静态不可达处理 |
| `crates/ui-tauri/src/page.rs` | 精确区分 RFC 3986 非保留字符与需转义字符 | 对应局部存活点 I13 |
| `crates/format-cdf/src/assign.rs` | CDF 单边缺失与名称单边缺失都不完整 | 对应历史全仓条目 42 |
| `crates/format-cdf/src/lib.rs` | 16 个 CDF 类别的中文显示名逐项固定 | 为 `Category::label` 补行为测试，并固定 schema 真值表 |

这 12 条测试中，5 条测试源码覆盖隔离树新增的可达存活点 I1、I3、I4、I5、I13；另有 2 条测试补历史条目 42。其余 5 条用于 session 写入路径和 `Category::label` 的后续 CRAP 重建。以上 6 个 mutator 站点都要等实际复扫为 killed 后才能改判“真缺口已杀”。

`crates/bus-replay/src/blf.rs` 的扩展 ID 错误分支在 I2。ID 先与 `0x1FFF_FFFF` 清理，结果不可能超出 29 位，因此 `CanId::extended` 的失败返回不可达。该结论只依赖当前函数结构，不需要通过测试触发。

## 历史 CRAP 台账

下表保留 `tmp/m518` 的 0.3.0 CRAP 基线中严格高于 10 的 81 个函数。它们用于定位历史高值项，不代表 `ed93549` 的当前复杂度和覆盖率。除明确登记为协议或 schema 真值表者外，其余都保持待拆；合入后必须按当前树重建后再决定是否拆函数。

| 编号 | 函数 | CC | 覆盖率 | CRAP | 结论 | 依据 |
|---:|---|---:|---:|---:|---|---|
| 1 | `openape_cli::commands::doctor` | 23 | 0.0000% | 552.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 2 | `openape_format_cdf::Category::label` | 17 | 0.0000% | 306.0000 | 豁免 | CDF 2.0.0 固定 16 类显示名，本轮补了逐项断言但未运行。触发重审条件为确认 CDF 2.1.0 差异、类别枚举或 UI 显示契约变化 |
| 3 | `openape_ui_tauri::desktop::supervise` | 14 | 0.0000% | 210.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 4 | `openape_cli::calibration::resolve` | 20 | 29.8507% | 158.0798 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 5 | `openape_bus_socketcand::SocketcandBus::open` | 12 | 0.0000% | 156.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 6 | `openape_session::write::Session::write_one` | 10 | 0.0000% | 110.0000 | 待拆 | 历史基线未覆盖；本轮补了行为测试但未执行或重建 CRAP，不能改判 |
| 7 | `openape_bus_socketcand::SocketcandBus::recv` | 9 | 0.0000% | 90.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 8 | `openape_xcp::can::CanXcpMaster::daq_events` | 9 | 0.0000% | 90.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 9 | `openape_cli::calibration::dataset_restore` | 8 | 0.0000% | 72.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 10 | `openape_session::pages::Session::copy_to_working_page` | 8 | 0.0000% | 72.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 11 | `openape_session::write::Session::restore_snapshot` | 8 | 0.0000% | 72.0000 | 待拆 | 历史基线未覆盖；本轮补了行为测试但未执行或重建 CRAP，不能改判 |
| 12 | `openape_cal_core::value::encode` | 26 | 59.5238% | 70.8276 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 13 | `openape_xcp::can::CanXcpMaster::unlock` | 10 | 15.3846% | 70.5826 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 14 | `openape_bus_socketcand::read_message` | 7 | 0.0000% | 56.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 15 | `openape_cli::calibration::page_get` | 7 | 0.0000% | 56.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 16 | `openape_ui_tauri::desktop::resolve` | 7 | 0.0000% | 56.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 17 | `openape_sim_ecu::SimEcu::dispatch` | 46 | 87.0968% | 50.5458 | 豁免 | XCP 命令处理分派，分支数由外部命令表决定。触发重审条件为从站支持的命令集合或 XCP 命令表版本变化 |
| 18 | `openape_xcp_proto::command::Command::decode_command` | 49 | 100.0000% | 49.0000 | 豁免 | XCP 命令表编码，已登记协议分派例外。触发重审条件为 XCP 命令表版本变化，或项目改为按协议版本生成编解码 |
| 19 | `openape_daemon::boot::build_state` | 15 | 50.0000% | 43.1250 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 20 | `openape_daemon::service::OpenApeService::diff_pages` | 6 | 0.0000% | 42.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 21 | `openape_session::pages::Session::page_dataset` | 6 | 0.0000% | 42.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 22 | `openape_xcp_proto::examples::craft-a-cro::main` | 6 | 0.0000% | 42.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 23 | `openape_daemon::service::resolve_target` | 13 | 47.6190% | 37.2889 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 24 | `openape_xcp_proto::command::Command::encode_max` | 32 | 100.0000% | 32.0000 | 豁免 | XCP 命令表编码，已登记协议分派例外。触发重审条件为 XCP 命令表版本变化，或项目改为按协议版本生成编解码 |
| 25 | `openape_daemon::service::OpenApeService::write_memory` | 10 | 40.0000% | 31.6000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 26 | `openape_assembly::descriptors::load_a2l_tree` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 27 | `openape_assembly::descriptors::load_elf_tree` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 28 | `openape_assembly::descriptors::load_variables` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 29 | `openape_bus_zlg::win::to_frame` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 30 | `openape_bus_zlg::win::Device::recv` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 31 | `openape_bus_zlg::win::Device::send` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 32 | `openape_cal_core::examples::read-calibration-config::main` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 33 | `openape_cli::metrics` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 34 | `openape_daemon::service::OpenApeService::set_cal_page` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 35 | `openape_proto::examples::report-to-json::main` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 36 | `openape_sim_ecu::examples::perf_udp::main` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 37 | `openape_ui_tauri::desktop::navigate` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 38 | `openape_xcp::can::CanXcpMaster::upload_event_name` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 39 | `openape_xcp_proto::dto_profile::ProfileError::fmt` | 5 | 0.0000% | 30.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 40 | `openape_xcp_proto::command::CommandCode::from_u8` | 29 | 100.0000% | 29.0000 | 豁免 | XCP 命令码双向真值表。触发重审条件为 XCP 命令码表版本变化，或出现表驱动无法表达的新语义 |
| 41 | `openape_xcp_proto::command::Command::code` | 28 | 100.0000% | 28.0000 | 豁免 | XCP 命令表编码，已登记协议分派例外。触发重审条件为 XCP 命令表版本变化，或项目改为按协议版本生成编解码 |
| 42 | `openape_daemon::boot::open_socketcand_session` | 9 | 47.0588% | 21.0189 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 43 | `openape_xcp_proto::ErrorCode::from_u8` | 21 | 100.0000% | 21.0000 | 豁免 | XCP 错误码真值表。触发重审条件为 XCP 错误码表版本变化，或已登记与未知错误的映射契约变化 |
| 44 | `openape_session::capture::pump` | 20 | 87.9310% | 20.7032 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 45 | `openape_format_cdf::parse::Walker::instance` | 19 | 83.3333% | 20.6713 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 46 | `openape_bus_replay::blf::frames` | 4 | 0.0000% | 20.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 47 | `openape_bus_socketcan::testing::link_exists` | 4 | 0.0000% | 20.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 48 | `openape_bus_zlg::win::Device::open` | 4 | 0.0000% | 20.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 49 | `openape_cal_core::value::decode` | 16 | 75.0000% | 20.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 50 | `openape_cli::calibration::write_via_daemon` | 4 | 0.0000% | 20.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 51 | `openape_format_cdf::Category::parse` | 18 | 100.0000% | 18.0000 | 豁免 | CDF 2.0.0 固定 16 类解析真值表。触发重审条件为确认 CDF 2.1.0 差异或类别枚举变化 |
| 52 | `openape_bus_socketcan::SocketCanBus::recv` | 7 | 40.0000% | 17.5840 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 53 | `openape_bus_socketcand::parse_frame_message` | 17 | 100.0000% | 17.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 54 | `openape_format_cdf::Category::as_str` | 17 | 100.0000% | 17.0000 | 豁免 | CDF 2.0.0 固定 16 类规范化真值表。触发重审条件为确认 CDF 2.1.0 差异或类别枚举变化 |
| 55 | `openape_xcp::can::CanXcpMaster::start_and_map` | 11 | 64.4444% | 16.4389 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 56 | `openape_bus_replay::asc::parse` | 15 | 97.8723% | 15.0022 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 57 | `openape_cli::calibration::page_set` | 8 | 53.5714% | 14.4053 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 58 | `openape_cli::calibration::page_diff` | 8 | 55.0000% | 13.8320 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 59 | `openape_bus_socketcan::testing::VcanGuard::create_with_mtu` | 10 | 66.6667% | 13.7037 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 60 | `openape_xcp::eth::UdpXcpBus::recv` | 7 | 50.0000% | 13.1250 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 61 | `openape_format_cdf::parse::Walker::values` | 12 | 80.4878% | 13.0697 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 62 | `openape_xcp_proto::dto_profile::split` | 13 | 97.8723% | 13.0016 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 63 | `openape_format_cdf::parse::Walker::value_cont` | 11 | 79.1667% | 12.0941 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 64 | `openape_format_a2l::writer::datatype` | 12 | 92.8571% | 12.0525 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 65 | `openape_cli::doctor` | 3 | 0.0000% | 12.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 66 | `openape_daemon::service::raw_variable` | 3 | 0.0000% | 12.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 67 | `openape_daemon::service::OpenApeService::get_cal_page` | 3 | 0.0000% | 12.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 68 | `openape_daemon::service::OpenApeService::unlock` | 3 | 0.0000% | 12.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 69 | `openape_format_a2l::layout::elem_of_datatype` | 12 | 100.0000% | 12.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 70 | `openape_format_mf4::Writer::create` | 12 | 100.0000% | 12.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 71 | `openape_session::pages::Session::diff_pages` | 3 | 0.0000% | 12.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 72 | `openape_session::write::WriteContext::open` | 3 | 0.0000% | 12.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 73 | `openape_ui_tauri::desktop::log` | 3 | 0.0000% | 12.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 74 | `openape_ui_tauri::desktop::run` | 3 | 0.0000% | 12.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 75 | `openape_ui_tauri::desktop::Handshake::cancel` | 3 | 0.0000% | 12.0000 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 76 | `openape_daemon::boot::run` | 7 | 53.3333% | 11.9799 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 77 | `openape_xcp::can::slave_error` | 8 | 66.6667% | 10.3704 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 78 | `openape_daemon::service::OpenApeService::open_recording` | 10 | 87.8788% | 10.1781 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 79 | `openape_session::recorder::Recorder::start` | 10 | 92.0000% | 10.0512 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 80 | `openape_ui_tauri::supervisor::Supervisor::tick` | 10 | 96.2963% | 10.0051 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |
| 81 | `openape_daemon::boot::open_udp_session` | 10 | 97.4359% | 10.0017 | 待拆 | 历史基线无行为测试与覆盖重建证据，暂不裸拆 |

`openape_format_elf::integer_of` 的历史 CRAP 恰为 10.0，CC 10、覆盖率 100%。它是 DWARF 八个整数变体到元素类型的真值表，沿用 `cairn/code-quality.md` 的既有豁免。触发重审的条件是出现第三种整数族，或门禁改为按 CC 绝对值判定。

## dryer 边界

- `ui/src/generated/**` 的重复来自生成代码，不能作为手写代码的结构重复缺口。
- `xcp-proto` 的 `decode_*` 群已经按协议分派登记为保留项，触发修改条件是结构抽象后仍保持逐字段语义，或 dryer 正式进入 CI。
- 其余候选尚未逐项定性。本轮没有把“尚未分类”写成“已豁免”，且历史候选数不代表当前归档。

## 统一编译后的核对顺序

1. 执行本轮新增 12 条测试，确认行为断言通过并核对新增用例数。
2. 清理旧 `.metrics` 快照后，在 0.4.0 归档合入树重建 CRAP；把新结果与历史 81 项对照，不能直接沿用本页数值。
3. 在相同树上重建 mutator，先核对历史 104 项及局部 I1～I13 的现存与归因，再复扫本轮涉及的 6 个站点；`blf` 扩展 ID 分支继续按静态不可达结论核对，不把没有触发路径写成已杀。
4. 将实际 killed 结果回填为“真缺口已杀”。没有执行证据的条目继续保留“待拆”。
5. 按新基线同步 `todo.todo` 的 M5-18 汇总和状态；任何无法在 0.4.0 复现的旧站点都要注明失效或因由，不静默删除历史统计。

## 2026-12-21 当前 CRAP 104 项分流

本节追加于 2026-12-21，此前 81 项历史 CRAP 与 mutator 104 项均保留。输入为 `tmp/cont-crap.log` 与 `tmp/current-crap.md`：日志可解析 1426 条函数结果，按严格 `CRAP > 10.0` 命中 104 条，另有 5 条恰好为 10.0；104 项的函数、命名空间、CC、覆盖和 CRAP 与日志逐项一致。这里的 104 项是当前 CRAP 高值函数，与 2026-11-08 的 104 个 mutator 存活点无关。

扫描边界为 Linux 工作树。只有具有明确系统专属证据的条目在本轮登记为平台限制：

- **E1**：`crates/ui-gpui` 的 `desktop`、`host` 及运行依赖受 Windows 配置约束，Linux 扫描无法编译覆盖；涉及 20 项。
- **E2**：`crates/ui-tauri` 的桌面壳及 Tauri 依赖受 Windows 配置约束，Linux 扫描无法编译覆盖；涉及 6 项。
- **E3**：`crates/bus-zlg/src/win.rs` 直接绑定 Win32 API 与 `zlgcan.dll`，Linux 扫描无法编译覆盖；涉及 1 项。

合计 **27 项平台限制豁免、77 项待拆**。平台豁免不等于覆盖率达标，仍须在 Windows 环境复扫。上方历史台账中的协议与 schema 豁免证据及其重审条件继续保留；本轮日志没有自动沿用这些豁免，当前表仍按清单记为待拆，待按当前结构复核后再改判。

| # | 函数 | 命名空间 | CC | 覆盖 | CRAP | 结论 |
|---:|---|---|---:|---:|---:|---|
| 1 | `start` | `openape_ui_gpui::host::Host` | 23 | 0.0% | 552.0 | 豁免：平台限制（E1，Windows 专属） |
| 2 | `cell_label` | `openape_ui_gpui::desktop::table::MeasurementTable` | 14 | 0.0% | 210.0 | 豁免：平台限制（E1，Windows 专属） |
| 3 | `supervise` | `openape_ui_tauri::desktop` | 14 | 0.0% | 210.0 | 豁免：平台限制（E2，Windows 专属） |
| 4 | `resolve` | `openape_cli::calibration` | 20 | 25.8% | 183.7 | 待拆 |
| 5 | `to_fault` | `openape_session::lease::LeaseError` | 11 | 0.0% | 132.0 | 待拆 |
| 6 | `curve_color` | `openape_ui_gpui::desktop::curve` | 9 | 0.0% | 90.0 | 豁免：平台限制（E1，Windows 专属） |
| 7 | `run` | `openape_ui_gpui::desktop::editor::Form` | 9 | 0.0% | 90.0 | 豁免：平台限制（E1，Windows 专属） |
| 8 | `submit` | `openape_ui_gpui::desktop::editor::Form` | 9 | 0.0% | 90.0 | 豁免：平台限制（E1，Windows 专属） |
| 9 | `from_read` | `openape_ui_gpui::desktop::grid::Grid` | 9 | 0.0% | 90.0 | 豁免：平台限制（E1，Windows 专属） |
| 10 | `column` | `openape_ui_gpui::desktop::table::MeasurementTable` | 9 | 0.0% | 90.0 | 豁免：平台限制（E1，Windows 专属） |
| 11 | `daq_events` | `openape_xcp::can::CanXcpMaster` | 9 | 0.0% | 90.0 | 待拆 |
| 12 | `unlock` | `openape_xcp::can::CanXcpMaster` | 10 | 10.0% | 82.9 | 待拆 |
| 13 | `dataset_restore` | `openape_cli::calibration` | 8 | 0.0% | 72.0 | 待拆 |
| 14 | `page_get` | `openape_cli::calibration` | 7 | 0.0% | 56.0 | 待拆 |
| 15 | `subscribe` | `openape_ui_gpui::desktop::WorkspaceModel` | 7 | 0.0% | 56.0 | 豁免：平台限制（E1，Windows 专属） |
| 16 | `resolve` | `openape_ui_tauri::desktop` | 7 | 0.0% | 56.0 | 豁免：平台限制（E2，Windows 专属） |
| 17 | `dispatch` | `openape_sim_ecu::SimEcu` | 46 | 88.1% | 49.6 | 待拆 |
| 18 | `decode_command` | `openape_xcp_proto::command::Command` | 49 | 100.0% | 49.0 | 待拆 |
| 19 | `from_table` | `openape_daemon::config::BootConfig` | 47 | 100.0% | 47.0 | 待拆 |
| 20 | `encode` | `openape_cal_core::value` | 26 | 70.6% | 43.2 | 待拆 |
| 21 | `main` | `openape_daemon::examples::gui_capture` | 6 | 0.0% | 42.0 | 待拆 |
| 22 | `main` | `openape_xcp_proto::examples::craft-a-cro` | 6 | 0.0% | 42.0 | 待拆 |
| 23 | `open_socketcand_session_with` | `openape_daemon::boot` | 10 | 39.5% | 32.1 | 待拆 |
| 24 | `encode_max` | `openape_xcp_proto::command::Command` | 32 | 100.0% | 32.0 | 待拆 |
| 25 | `pump` | `openape_session::capture` | 31 | 90.6% | 31.8 | 待拆 |
| 26 | `main` | `openape_cal_core::examples::read-calibration-config` | 5 | 0.0% | 30.0 | 待拆 |
| 27 | `metrics` | `openape_cli` | 5 | 0.0% | 30.0 | 待拆 |
| 28 | `main` | `openape_proto::examples::report-to-json` | 5 | 0.0% | 30.0 | 待拆 |
| 29 | `hint` | `openape_session::lease::LeaseNextAction` | 5 | 0.0% | 30.0 | 待拆 |
| 30 | `main` | `openape_sim_ecu::examples::perf_udp` | 5 | 0.0% | 30.0 | 待拆 |
| 31 | `status_text` | `openape_ui_gpui::desktop::WorkspaceModel` | 5 | 0.0% | 30.0 | 豁免：平台限制（E1，Windows 专属） |
| 32 | `send` | `openape_ui_gpui::desktop::settings::Settings` | 5 | 0.0% | 30.0 | 豁免：平台限制（E1，Windows 专属） |
| 33 | `render_td` | `openape_ui_gpui::desktop::table::MeasurementTable` | 5 | 0.0% | 30.0 | 豁免：平台限制（E1，Windows 专属） |
| 34 | `navigate` | `openape_ui_tauri::desktop` | 5 | 0.0% | 30.0 | 豁免：平台限制（E2，Windows 专属） |
| 35 | `run` | `openape_ui_tauri::desktop` | 5 | 0.0% | 30.0 | 豁免：平台限制（E2，Windows 专属） |
| 36 | `upload_event_name` | `openape_xcp::can::CanXcpMaster` | 5 | 0.0% | 30.0 | 待拆 |
| 37 | `fmt` | `openape_xcp_proto::dto_profile::ProfileError` | 5 | 0.0% | 30.0 | 待拆 |
| 38 | `from_u8` | `openape_xcp_proto::command::CommandCode` | 29 | 100.0% | 29.0 | 待拆 |
| 39 | `code` | `openape_xcp_proto::command::Command` | 28 | 100.0% | 28.0 | 待拆 |
| 40 | `doctor` | `openape_cli::commands` | 23 | 80.0% | 27.2 | 待拆 |
| 41 | `diff_pages` | `openape_daemon::service::OpenApeService` | 9 | 40.0% | 26.5 | 待拆 |
| 42 | `with_overrides` | `openape_daemon::config::BootConfig` | 26 | 98.4% | 26.0 | 待拆 |
| 43 | `write_batch` | `openape_daemon::service::OpenApeService` | 23 | 88.9% | 23.7 | 待拆 |
| 44 | `write_batch` | `openape_session::write::Session` | 23 | 98.6% | 23.0 | 待拆 |
| 45 | `run` | `openape_desktop_source::settings` | 22 | 100.0% | 22.0 | 待拆 |
| 46 | `value_kind` | `openape_daemon::config` | 8 | 40.0% | 21.8 | 待拆 |
| 47 | `from_u8` | `openape_xcp_proto::ErrorCode` | 21 | 100.0% | 21.0 | 待拆 |
| 48 | `instance` | `openape_format_cdf::parse::Walker` | 19 | 84.6% | 20.3 | 待拆 |
| 49 | `open_link` | `openape_daemon::boot` | 17 | 77.5% | 20.3 | 待拆 |
| 50 | `frames` | `openape_bus_replay::blf` | 4 | 0.0% | 20.0 | 待拆 |
| 51 | `link_exists` | `openape_bus_socketcan::testing` | 4 | 0.0% | 20.0 | 待拆 |
| 52 | `init_channel` | `openape_bus_zlg::win::DllApi` | 4 | 0.0% | 20.0 | 豁免：平台限制（E3，Win32 专属） |
| 53 | `main` | `openape_ui_gpui` | 4 | 0.0% | 20.0 | 豁免：平台限制（E1，Windows 专属） |
| 54 | `format_number` | `openape_ui_gpui::desktop` | 4 | 0.0% | 20.0 | 豁免：平台限制（E1，Windows 专属） |
| 55 | `render` | `openape_ui_gpui::desktop::curve::CurvePanel` | 4 | 0.0% | 20.0 | 豁免：平台限制（E1，Windows 专属） |
| 56 | `render` | `openape_ui_gpui::desktop::editor::Form` | 4 | 0.0% | 20.0 | 豁免：平台限制（E1，Windows 专属） |
| 57 | `text` | `openape_ui_gpui::desktop::grid::Grid` | 4 | 0.0% | 20.0 | 豁免：平台限制（E1，Windows 专属） |
| 58 | `view` | `openape_ui_gpui::desktop::grid::Grid` | 4 | 0.0% | 20.0 | 豁免：平台限制（E1，Windows 专属） |
| 59 | `start_and_map` | `openape_xcp::can::CanXcpMaster` | 11 | 58.3% | 19.8 | 待拆 |
| 60 | `resolve_target` | `openape_daemon::service` | 13 | 66.7% | 19.3 | 待拆 |
| 61 | `parse` | `openape_format_cdf::Category` | 18 | 100.0% | 18.0 | 待拆 |
| 62 | `run` | `openape_daemon::boot` | 9 | 52.6% | 17.6 | 待拆 |
| 63 | `recv` | `openape_bus_socketcan::SocketCanBus` | 7 | 40.0% | 17.6 | 待拆 |
| 64 | `partial_write` | `openape_sim_ecu::SimEcu` | 8 | 47.4% | 17.3 | 待拆 |
| 65 | `as_str` | `openape_session::lease::LeaseErrorCode` | 10 | 58.3% | 17.2 | 待拆 |
| 66 | `build_state_with_config` | `openape_daemon::boot` | 17 | 92.0% | 17.1 | 待拆 |
| 67 | `parse_frame_message` | `openape_bus_socketcand` | 17 | 95.8% | 17.0 | 待拆 |
| 68 | `as_str` | `openape_format_cdf::Category` | 17 | 100.0% | 17.0 | 待拆 |
| 69 | `label` | `openape_format_cdf::Category` | 17 | 100.0% | 17.0 | 待拆 |
| 70 | `decode` | `openape_cal_core::value` | 16 | 87.5% | 16.5 | 待拆 |
| 71 | `plan_daq` | `openape_xcp::can::CanXcpMaster` | 11 | 66.7% | 15.5 | 待拆 |
| 72 | `parse` | `openape_bus_replay::asc` | 15 | 91.3% | 15.1 | 待拆 |
| 73 | `set_capture` | `openape_daemon::control::OpenApeService` | 15 | 94.6% | 15.0 | 待拆 |
| 74 | `parse_commit` | `openape_desktop_source::editor` | 15 | 96.7% | 15.0 | 待拆 |
| 75 | `create_with_mtu` | `openape_bus_socketcan::testing::VcanGuard` | 10 | 66.7% | 13.7 | 待拆 |
| 76 | `recv` | `openape_xcp::eth::UdpXcpBus` | 7 | 50.0% | 13.1 | 待拆 |
| 77 | `values` | `openape_format_cdf::parse::Walker` | 12 | 80.6% | 13.1 | 待拆 |
| 78 | `write_checked` | `openape_session::write::Session` | 13 | 94.3% | 13.0 | 待拆 |
| 79 | `split` | `openape_xcp_proto::dto_profile` | 13 | 97.6% | 13.0 | 待拆 |
| 80 | `pump` | `openape_desktop_source` | 13 | 100.0% | 13.0 | 待拆 |
| 81 | `value_cont` | `openape_format_cdf::parse::Walker` | 11 | 79.2% | 12.1 | 待拆 |
| 82 | `datatype` | `openape_format_a2l::writer` | 12 | 92.9% | 12.1 | 待拆 |
| 83 | `open` | `openape_bus_socketcand::SocketcandBus` | 12 | 93.3% | 12.0 | 待拆 |
| 84 | `create` | `openape_format_mf4::Writer` | 12 | 97.0% | 12.0 | 待拆 |
| 85 | `display_name` | `openape_cal_core::ir::measurement::MeasurementKey` | 3 | 0.0% | 12.0 | 待拆 |
| 86 | `doctor` | `openape_cli` | 3 | 0.0% | 12.0 | 待拆 |
| 87 | `target` | `openape_daemon::editor` | 12 | 100.0% | 12.0 | 待拆 |
| 88 | `elem_of_datatype` | `openape_format_a2l::layout` | 12 | 100.0% | 12.0 | 待拆 |
| 89 | `new` | `openape_ui_gpui::desktop::Workspace` | 3 | 0.0% | 12.0 | 豁免：平台限制（E1，Windows 专属） |
| 90 | `curve_lane` | `openape_ui_gpui::desktop::curve` | 3 | 0.0% | 12.0 | 豁免：平台限制（E1，Windows 专属） |
| 91 | `value_range` | `openape_ui_gpui::desktop::curve` | 3 | 0.0% | 12.0 | 豁免：平台限制（E1，Windows 专属） |
| 92 | `log` | `openape_ui_tauri::desktop` | 3 | 0.0% | 12.0 | 豁免：平台限制（E2，Windows 专属） |
| 93 | `cancel` | `openape_ui_tauri::desktop::Handshake` | 3 | 0.0% | 12.0 | 豁免：平台限制（E2，Windows 专属） |
| 94 | `healthz_once` | `openape_desktop_shell::supervisor` | 11 | 81.8% | 11.7 | 待拆 |
| 95 | `system` | `openape_format_cdf::parse::Walker` | 9 | 70.6% | 11.1 | 待拆 |
| 96 | `open_udp_session_with` | `openape_daemon::boot` | 11 | 93.6% | 11.0 | 待拆 |
| 97 | `assemble_sources` | `openape_assembly::project` | 11 | 95.9% | 11.0 | 待拆 |
| 98 | `set_config` | `openape_daemon::configuration::OpenApeService` | 11 | 100.0% | 11.0 | 待拆 |
| 99 | `prepare` | `openape_daemon::editor` | 11 | 100.0% | 11.0 | 待拆 |
| 100 | `semantics_of` | `openape_format_a2l::convert` | 9 | 71.4% | 10.9 | 待拆 |
| 101 | `open_recording` | `openape_daemon::service::OpenApeService` | 10 | 82.9% | 10.5 | 待拆 |
| 102 | `start` | `openape_session::recorder::Recorder` | 10 | 85.7% | 10.3 | 待拆 |
| 103 | `read_values` | `openape_daemon::editor::OpenApeService` | 9 | 75.0% | 10.3 | 待拆 |
| 104 | `read` | `openape_desktop_source::editor::Editor` | 10 | 87.9% | 10.2 | 待拆 |

## 2026-12-21 dryer 当前核对结论

`tmp/quality-dry/report.md` 记录的是 `4b58946` 的一份 dirty 工作树快照，包含 156 个可分析文件；参数为默认阈值 0.82、最少 4 行、最少 20 节点。直接解析 `dryer-report.txt` 可核对出 2770 个候选对，其中 871 个相似度为 1.00：

- 2709 个候选来自 `ui/src/generated/openape/v1/openape.ts` 与 `openape.client.ts` 两个生成的 TypeScript 文件，其中 829 个相似度为 1.00。这些重复属于生成产物，不计为手写代码的结构缺口。
- 其余 61 个候选均来自 Rust，分布于 38 个文件，其中 42 个相似度为 1.00；Python 为 0。候选项只表示达到阈值，不能仅凭相似度断定应重构或可以豁免。除既有 `xcp-proto` 协议分派保留口径及各自重审条件外，其余仍按待审查项处理。
- 该结果只能代表捕获时快照。复核时将清单中 156 个文件与 `4b58946` 对应 Git 对象逐字节比对，全部一致。后续工作树已有改动，启用 dryer 门禁前须在目标树重跑。

历史 1174 个候选、289 个相似度为 1.00 的记录来自旧 0.3.0 基线。本次 2770/871 是当前快照按语言拆分后的结果，不覆盖或删除历史数字，也不能据此直接比较手写代码重复趋势。


## 2026-12-21 定向变异复验

隔离副本保留 4b58946 的全仓复扫口径。另在含新测试的副本定向复验，以下结果只在所列站点有效。

- assembly 交叉核对、单一来源工程与锁文件内容保护测试杀死 8 个原存活变异，涉及 descriptors.rs 第 34、58、59、60 行，lock.rs 第 31 行和 project.rs 第 69 行。锁文件第 28 行读权限仍待拆。
- cal-core 的 value.rs 第 29、43、115、145、150 行共 16 个变异全部杀死。对整数非有限值拒绝和浮点无穷值保留分别断言，防止误拒浮点输入。该轮使用指定行且跳过覆盖率筛选，不累加到全仓分母。
- Linux 工作区区域、函数、行覆盖率由 85.7047%、85.3991%、86.8008% 升至 85.9587%、85.5617%、87.0398%。比较使用未舍入比例。

### 历史六项复验更正

下表更新上文对应站点的待拆结论。每项均有实际变异执行结果。全仓扫描未结束，以下局部结论不用于推算全仓得分。

| 编号 | 复验位置 | 结果 | 证据范围 |
|---|---|---|---|
| I1 | asc.rs 第 32 行 | 真缺口已杀 | 4b58946 全仓扫描已输出部分，错误时间戳列 |
| I3、I4、I5 | blf.rs 第 60、64、69 行 | 真缺口已杀 | 同一轮，非法标准 ID 和超长帧的错误行号 |
| 42 | assign.rs 第 35 行 | 真缺口已杀 | a8eecdf 干净归档定向复扫，单侧匹配 |
| I13 | page.rs 第 40 行 | 真缺口已杀 | 同一归档定向复扫，非保留字符集合 |

回放只读性测试覆盖拒绝写入、零偏移帧、队列结束及固定时间原点。a8eecdf 的 Linux 工作区区域、函数和行覆盖率分别为 86.0140%、85.7050%、87.0931%。

### 78a9edf 复验

Linux 工作区 838 项通过，脚本测试 52 项通过。与 a8eecdf 按未舍入比例比较，区域、函数和行覆盖率均持平。双端矩阵共 1202 项通过且无跳过，其中 Linux 572 项、Windows GNU 630 项。矩阵与工作区测试存在重叠，数量分开记录。

### 2026-12-21 全仓复扫与桌面壳补跑（4b58946）

更正上文的扫描进度。首轮退出码 2，桌面壳三个文件的基线测试失败，缺少 33 点。临时目录位于仓库内，两个负例向上找到了真实的 ui 目录。保持源码与覆盖率输入不变，加深临时目录后单独补跑桌面壳，退出码 3，仍有存活项。按文件、行号、变异内容及出现次数核对，两批结果与扫描清单完全匹配。

| 范围 | 已杀 | 存活 | 未覆盖 | 总计 |
|---|---:|---:|---:|---:|
| 首轮有效结果 | 767 | 261 | 284 | 1312 |
| 桌面壳补跑 | 22 | 9 | 2 | 33 |
| 合计 | 789 | 270 | 286 | 1345 |

已覆盖站点检出率为 789 / 1059（74.5%）。此前定向复验不重复累计。存活与未覆盖项仍需逐项分流，M5-18 保持开放。后续测试夹具按 MAX_UP 增加目录层级，新增开发态 daemon 和 UI 搜索深度边界断言后，仓库内临时目录下桌面壳 29 项单测、3 项集成测试通过。
