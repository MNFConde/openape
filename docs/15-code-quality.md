---
type: reference
status: active
summary: "M5-18 代码质量台账：mutator 1345 项逐项三态归档、当前 CRAP 104 项分流和 dryer 边界"
updated: 2026-12-22
---

# 代码质量台账

本页承接 M5-18，记录历史 mutator 与 CRAP 证据、三态结论和待验证项。dryer 只记录已核对的事实边界，不把尚未逐项证成的候选写成结论。
2026-12-20 更新：M6-03 合入归档中的 12 个行为测试，全量测试通过。下方归档阶段的未执行说明只反映当时情况，未重新运行变异扫描。
2026-12-22 更新：已将 4b58946 的 1345 个 mutator 站点按扫描与执行日志逐项归档，789 项真缺口已杀、556 项保守待拆、0 项豁免。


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

<!-- M5-18 逐项三态归档开始 -->

## 2026-12-22 4b58946 mutator 逐项三态归档

本节把“全仓复扫与桌面壳补跑”的汇总数落实为逐点清单。输入仅为
`tmp/cont-scan.log`、`tmp/cont-mutate.log` 与 `tmp/shell-repeat.log`，不把旧扫描
或定向复验结果混入本次 1345 点分母。

### 计数与一致性

- `tmp/cont-scan.log` 有 **131** 个 `Scan` 文件段，其中 **109** 个文件有变异点、**22** 个为零站点；各段声明合计与明细均为 **1345** 点。
- `tmp/cont-mutate.log` 含 **1312** 个结果（767 killed、261 survived、284 uncovered），`tmp/shell-repeat.log` 的桌面壳补跑含 **33** 个结果（22 killed、9 survived、2 uncovered）。两者合计 **1345** 点。
- 109 个含站点文件均按文件内日志顺序逐项核对 `(path, line, mutation)`，集合与出现顺序完全一致，无缺失、多余或错位；同一行重复出现的相同变异因此也能逐条追溯到结果日志行号。
- 扫描清单里有 143 条预带 `uncovered` 标记，全部落在最终 286 个 `UNCOVERED` 结果中；三态结论以实际结果日志为准。

| 三态结论 | 判定规则 | 数量 |
|---|---|---:|
| 真缺口已杀 | 实际结果为 `KILLED` | 789 |
| 豁免 | 等价变异、不可达分支或环境限制之一有明确证据 | 0 |
| 待拆 | 实际结果为 `SURVIVED` 或 `UNCOVERED` | 556 |

本轮没有豁免项。三份日志只给执行状态，未提供三类豁免的逐点证成；因此所有未杀结果都保守保留“待拆”，不以历史分类代替当前证据。

### 按 crate 汇总

| crate | 文件（扫描/非零） | 站点 | KILLED | SURVIVED | UNCOVERED | 真缺口已杀 | 待拆 | 豁免 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `assembly` | 5/5 | 28 | 18 | 9 | 1 | 18 | 10 | 0 |
| `bus` | 4/3 | 5 | 4 | 0 | 1 | 4 | 1 | 0 |
| `bus-replay` | 3/3 | 22 | 16 | 1 | 5 | 16 | 6 | 0 |
| `bus-socketcan` | 2/2 | 12 | 4 | 3 | 5 | 4 | 8 | 0 |
| `bus-socketcand` | 1/1 | 25 | 17 | 5 | 3 | 17 | 8 | 0 |
| `bus-zlg` | 4/4 | 45 | 19 | 3 | 23 | 19 | 26 | 0 |
| `cal-core` | 13/11 | 156 | 118 | 20 | 18 | 118 | 38 | 0 |
| `cli` | 6/5 | 29 | 9 | 10 | 10 | 9 | 20 | 0 |
| `daemon` | 16/13 | 187 | 106 | 49 | 32 | 106 | 81 | 0 |
| `desktop-shell` | 4/3 | 33 | 22 | 9 | 2 | 22 | 11 | 0 |
| `desktop-source` | 3/2 | 19 | 15 | 4 | 0 | 15 | 4 | 0 |
| `diag` | 5/4 | 51 | 30 | 19 | 2 | 30 | 21 | 0 |
| `format-a2l` | 6/5 | 46 | 36 | 9 | 1 | 36 | 10 | 0 |
| `format-cdf` | 4/3 | 31 | 23 | 7 | 1 | 23 | 8 | 0 |
| `format-dbc` | 2/1 | 52 | 34 | 15 | 3 | 34 | 18 | 0 |
| `format-elf` | 2/2 | 15 | 10 | 5 | 0 | 10 | 5 | 0 |
| `format-mf4` | 3/3 | 20 | 15 | 4 | 1 | 15 | 5 | 0 |
| `proto` | 3/2 | 4 | 0 | 0 | 4 | 0 | 4 | 0 |
| `session` | 14/11 | 121 | 78 | 41 | 2 | 78 | 43 | 0 |
| `sim-ecu` | 4/4 | 129 | 86 | 33 | 10 | 86 | 43 | 0 |
| `ui-gpui` | 8/7 | 97 | 0 | 0 | 97 | 0 | 97 | 0 |
| `ui-tauri` | 4/2 | 15 | 1 | 0 | 14 | 1 | 14 | 0 |
| `workbench` | 1/1 | 22 | 20 | 2 | 0 | 20 | 2 | 0 |
| `xcp` | 6/4 | 110 | 53 | 15 | 42 | 53 | 57 | 0 |
| `xcp-proto` | 8/8 | 71 | 55 | 7 | 9 | 55 | 16 | 0 |
| **合计** | **131/109** | **1345** | **789** | **270** | **286** | **789** | **556** | **0** |

### 逐项明细

编号按 `tmp/cont-scan.log` 的出现顺序。位置栏照录扫描日志中的路径、行号和函数标签；扫描证据与结果证据分别给出对应日志的行号。

| 编号 | 扫描证据 | 结果证据 | 位置与函数 | 变异 | 原始结果 | 三态结论 |
|---:|---|---|---|---|---|---|
| 1 | `tmp/cont-scan.log:2` | `tmp/cont-mutate.log:1` | `crates/assembly/src/backend.rs:101 [defn/parse]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 2 | `tmp/cont-scan.log:3` | `tmp/cont-mutate.log:2` | `crates/assembly/src/backend.rs:101 [defn/parse]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 3 | `tmp/cont-scan.log:4` | `tmp/cont-mutate.log:3` | `crates/assembly/src/backend.rs:102 [defn/parse]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 4 | `tmp/cont-scan.log:5` | `tmp/cont-mutate.log:4` | `crates/assembly/src/backend.rs:108 [defn-/factory]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 5 | `tmp/cont-scan.log:6` | `tmp/cont-mutate.log:5` | `crates/assembly/src/backend.rs:108 [defn-/factory]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 6 | `tmp/cont-scan.log:7` | `tmp/cont-mutate.log:6` | `crates/assembly/src/backend.rs:110 [defn-/factory]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 7 | `tmp/cont-scan.log:9` | `tmp/cont-mutate.log:7` | `crates/assembly/src/descriptors.rs:34 [defn/load_variables]` | `&& -> \|\|` | `SURVIVED` | 待拆 |
| 8 | `tmp/cont-scan.log:10` | `tmp/cont-mutate.log:8` | `crates/assembly/src/descriptors.rs:52 [defn/load_variables]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 9 | `tmp/cont-scan.log:11` | `tmp/cont-mutate.log:9` | `crates/assembly/src/descriptors.rs:58 [defn/load_variables]` | `== -> !=` | `SURVIVED` | 待拆 |
| 10 | `tmp/cont-scan.log:12` | `tmp/cont-mutate.log:10` | `crates/assembly/src/descriptors.rs:59 [defn/load_variables]` | `&& -> \|\|` | `SURVIVED` | 待拆 |
| 11 | `tmp/cont-scan.log:13` | `tmp/cont-mutate.log:11` | `crates/assembly/src/descriptors.rs:59 [defn/load_variables]` | `== -> !=` | `SURVIVED` | 待拆 |
| 12 | `tmp/cont-scan.log:14` | `tmp/cont-mutate.log:12` | `crates/assembly/src/descriptors.rs:60 [defn/load_variables]` | `&& -> \|\|` | `SURVIVED` | 待拆 |
| 13 | `tmp/cont-scan.log:15` | `tmp/cont-mutate.log:13` | `crates/assembly/src/descriptors.rs:60 [defn/load_variables]` | `delete !` | `SURVIVED` | 待拆 |
| 14 | `tmp/cont-scan.log:17` | `tmp/cont-mutate.log:14` | `crates/assembly/src/lib.rs:118 [defn/has_conflicts]` | `delete !` | `KILLED` | 真缺口已杀 |
| 15 | `tmp/cont-scan.log:18` | `tmp/cont-mutate.log:15` | `crates/assembly/src/lib.rs:123 [defn/is_consistent]` | `delete !` | `KILLED` | 真缺口已杀 |
| 16 | `tmp/cont-scan.log:19` | `tmp/cont-mutate.log:16` | `crates/assembly/src/lib.rs:155 [defn-/compare]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 17 | `tmp/cont-scan.log:20` | `tmp/cont-mutate.log:17` | `crates/assembly/src/lib.rs:163 [defn-/compare]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 18 | `tmp/cont-scan.log:21` | `tmp/cont-mutate.log:18` | `crates/assembly/src/lib.rs:171 [defn-/compare]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 19 | `tmp/cont-scan.log:23` | `tmp/cont-mutate.log:19` | `crates/assembly/src/lock.rs:28 [defn/acquire]` | `true -> false` | `SURVIVED` | 待拆 |
| 20 | `tmp/cont-scan.log:24` | `tmp/cont-mutate.log:20` | `crates/assembly/src/lock.rs:29 [defn/acquire]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 21 | `tmp/cont-scan.log:25` | `tmp/cont-mutate.log:21` | `crates/assembly/src/lock.rs:30 [defn/acquire]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 22 | `tmp/cont-scan.log:26` | `tmp/cont-mutate.log:22` | `crates/assembly/src/lock.rs:31 [defn/acquire]` | `false -> true` | `SURVIVED` | 待拆 |
| 23 | `tmp/cont-scan.log:27` | `tmp/cont-mutate.log:23` | `crates/assembly/src/lock.rs:38 [defn/acquire]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 24 | `tmp/cont-scan.log:29` | `tmp/cont-mutate.log:24` | `crates/assembly/src/project.rs:69 [defn/load_project]` | `&& -> \|\|` | `SURVIVED` | 待拆 |
| 25 | `tmp/cont-scan.log:30` | `tmp/cont-mutate.log:25` | `crates/assembly/src/project.rs:87 [defn/from_sources]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 26 | `tmp/cont-scan.log:31` | `tmp/cont-mutate.log:26` | `crates/assembly/src/project.rs:210 [defn-/merge_a2l]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 27 | `tmp/cont-scan.log:32` | `tmp/cont-mutate.log:27` | `crates/assembly/src/project.rs:227 [defn-/from_elf]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 28 | `tmp/cont-scan.log:33` | `tmp/cont-mutate.log:28` | `crates/assembly/src/project.rs:228 [defn-/from_elf]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 29 | `tmp/cont-scan.log:35` | `tmp/cont-mutate.log:29` | `crates/bus-replay/src/asc.rs:22 [defn/parse]` | `delete !` | `KILLED` | 真缺口已杀 |
| 30 | `tmp/cont-scan.log:36` | `tmp/cont-mutate.log:30` | `crates/bus-replay/src/asc.rs:25 [defn/parse]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 31 | `tmp/cont-scan.log:37` | `tmp/cont-mutate.log:31` | `crates/bus-replay/src/asc.rs:25 [defn/parse]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 32 | `tmp/cont-scan.log:38` | `tmp/cont-mutate.log:32` | `crates/bus-replay/src/asc.rs:30 [defn/parse]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 33 | `tmp/cont-scan.log:39` | `tmp/cont-mutate.log:33` | `crates/bus-replay/src/asc.rs:32 [defn/parse]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 34 | `tmp/cont-scan.log:40` | `tmp/cont-mutate.log:34` | `crates/bus-replay/src/asc.rs:39 [defn/parse]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 35 | `tmp/cont-scan.log:41` | `tmp/cont-mutate.log:35` | `crates/bus-replay/src/asc.rs:50 [defn/parse]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 36 | `tmp/cont-scan.log:42` | `tmp/cont-mutate.log:36` | `crates/bus-replay/src/asc.rs:54 [defn/parse]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 37 | `tmp/cont-scan.log:43` | `tmp/cont-mutate.log:37` | `crates/bus-replay/src/asc.rs:63 [defn/parse]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 38 | `tmp/cont-scan.log:44` | `tmp/cont-mutate.log:38` | `crates/bus-replay/src/asc.rs:63 [defn/parse]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 39 | `tmp/cont-scan.log:46` | `tmp/cont-mutate.log:39` | `crates/bus-replay/src/blf.rs:52 [defn-/replay_frame]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 40 | `tmp/cont-scan.log:47` | `tmp/cont-mutate.log:40` | `crates/bus-replay/src/blf.rs:52 [defn-/replay_frame]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 41 | `tmp/cont-scan.log:48` | `tmp/cont-mutate.log:41` | `crates/bus-replay/src/blf.rs:55 [defn-/replay_frame]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 42 | `tmp/cont-scan.log:49` | `tmp/cont-mutate.log:42` | `crates/bus-replay/src/blf.rs:60 [defn-/replay_frame]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 43 | `tmp/cont-scan.log:50` | `tmp/cont-mutate.log:43` | `crates/bus-replay/src/blf.rs:64 [defn-/replay_frame]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 44 | `tmp/cont-scan.log:51` | `tmp/cont-mutate.log:44` | `crates/bus-replay/src/blf.rs:69 [defn-/replay_frame]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 45 | `tmp/cont-scan.log:52` | `tmp/cont-mutate.log:45` | `crates/bus-replay/src/blf.rs:73 [defn-/replay_frame]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 46 | `tmp/cont-scan.log:54` | `tmp/cont-mutate.log:46` | `crates/bus-replay/src/lib.rs:86 [defn-/recv]` | `+ -> -` | `UNCOVERED` | 待拆 |
| 47 | `tmp/cont-scan.log:55` | `tmp/cont-mutate.log:47` | `crates/bus-replay/src/lib.rs:88 [defn-/recv]` | `<= -> <` | `UNCOVERED` | 待拆 |
| 48 | `tmp/cont-scan.log:56` | `tmp/cont-mutate.log:48` | `crates/bus-replay/src/lib.rs:89 [defn-/recv]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 49 | `tmp/cont-scan.log:57` | `tmp/cont-mutate.log:49` | `crates/bus-replay/src/lib.rs:93 [defn-/recv]` | `+ -> -` | `UNCOVERED` | 待拆 |
| 50 | `tmp/cont-scan.log:58` | `tmp/cont-mutate.log:50` | `crates/bus-replay/src/lib.rs:96 [defn-/recv]` | `- -> +` | `UNCOVERED` | 待拆 |
| 51 | `tmp/cont-scan.log:60` | `tmp/cont-mutate.log:51` | `crates/bus-socketcan/src/lib.rs:68 [defn-/fd_capable]` | `>= -> >` | `KILLED` | 真缺口已杀 |
| 52 | `tmp/cont-scan.log:61` | `tmp/cont-mutate.log:52` | `crates/bus-socketcan/src/lib.rs:79 [defn-/map_open_error]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 53 | `tmp/cont-scan.log:62` | `tmp/cont-mutate.log:53` | `crates/bus-socketcan/src/lib.rs:79 [defn-/map_open_error]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 54 | `tmp/cont-scan.log:63` | `tmp/cont-mutate.log:54` | `crates/bus-socketcan/src/lib.rs:199 [defn-/send]` | `> -> >=` | `UNCOVERED` | 待拆 |
| 55 | `tmp/cont-scan.log:64` | `tmp/cont-mutate.log:55` | `crates/bus-socketcan/src/lib.rs:246 [defn/available_channels]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 56 | `tmp/cont-scan.log:66` | `tmp/cont-mutate.log:56` | `crates/bus-socketcan/src/testing.rs:26 [defn-/link_exists]` | `+ -> -` | `UNCOVERED` | 待拆 |
| 57 | `tmp/cont-scan.log:67` | `tmp/cont-mutate.log:57` | `crates/bus-socketcan/src/testing.rs:30 [defn-/link_exists]` | `true -> false` | `UNCOVERED` | 待拆 |
| 58 | `tmp/cont-scan.log:68` | `tmp/cont-mutate.log:58` | `crates/bus-socketcan/src/testing.rs:32 [defn-/link_exists]` | `>= -> >` | `UNCOVERED` | 待拆 |
| 59 | `tmp/cont-scan.log:69` | `tmp/cont-mutate.log:59` | `crates/bus-socketcan/src/testing.rs:33 [defn-/link_exists]` | `false -> true` | `UNCOVERED` | 待拆 |
| 60 | `tmp/cont-scan.log:70` | `tmp/cont-mutate.log:60` | `crates/bus-socketcan/src/testing.rs:70 [defn-/create_with_mtu]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 61 | `tmp/cont-scan.log:71` | `tmp/cont-mutate.log:61` | `crates/bus-socketcan/src/testing.rs:76 [defn-/create_with_mtu]` | `true -> false` | `SURVIVED` | 待拆 |
| 62 | `tmp/cont-scan.log:72` | `tmp/cont-mutate.log:62` | `crates/bus-socketcan/src/testing.rs:91 [defn-/create_with_mtu]` | `delete !` | `SURVIVED` | 待拆 |
| 63 | `tmp/cont-scan.log:74` | `tmp/cont-mutate.log:63` | `crates/bus-socketcand/src/lib.rs:42 [defn-/extract_message]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 64 | `tmp/cont-scan.log:75` | `tmp/cont-mutate.log:64` | `crates/bus-socketcand/src/lib.rs:42 [defn-/extract_message]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 65 | `tmp/cont-scan.log:76` | `tmp/cont-mutate.log:65` | `crates/bus-socketcand/src/lib.rs:42 [defn-/extract_message]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 66 | `tmp/cont-scan.log:77` | `tmp/cont-mutate.log:66` | `crates/bus-socketcand/src/lib.rs:64 [defn/open]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 67 | `tmp/cont-scan.log:78` | `tmp/cont-mutate.log:67` | `crates/bus-socketcand/src/lib.rs:71 [defn/open]` | `> -> >=` | `SURVIVED` | 待拆 |
| 68 | `tmp/cont-scan.log:79` | `tmp/cont-mutate.log:68` | `crates/bus-socketcand/src/lib.rs:81 [defn/open]` | `delete !` | `KILLED` | 真缺口已杀 |
| 69 | `tmp/cont-scan.log:80` | `tmp/cont-mutate.log:69` | `crates/bus-socketcand/src/lib.rs:94 [defn/open]` | `delete !` | `KILLED` | 真缺口已杀 |
| 70 | `tmp/cont-scan.log:81` | `tmp/cont-mutate.log:70` | `crates/bus-socketcand/src/lib.rs:122 [defn-/read_message]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 71 | `tmp/cont-scan.log:82` | `tmp/cont-mutate.log:71` | `crates/bus-socketcand/src/lib.rs:122 [defn-/read_message]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 72 | `tmp/cont-scan.log:83` | `tmp/cont-mutate.log:72` | `crates/bus-socketcand/src/lib.rs:141 [defn/parse_frame_message]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 73 | `tmp/cont-scan.log:84` | `tmp/cont-mutate.log:73` | `crates/bus-socketcand/src/lib.rs:149 [defn/parse_frame_message]` | `delete !` | `KILLED` | 真缺口已杀 |
| 74 | `tmp/cont-scan.log:85` | `tmp/cont-mutate.log:74` | `crates/bus-socketcand/src/lib.rs:149 [defn/parse_frame_message]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 75 | `tmp/cont-scan.log:86` | `tmp/cont-mutate.log:75` | `crates/bus-socketcand/src/lib.rs:149 [defn/parse_frame_message]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 76 | `tmp/cont-scan.log:87` | `tmp/cont-mutate.log:76` | `crates/bus-socketcand/src/lib.rs:149 [defn/parse_frame_message]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 77 | `tmp/cont-scan.log:88` | `tmp/cont-mutate.log:77` | `crates/bus-socketcand/src/lib.rs:149 [defn/parse_frame_message]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 78 | `tmp/cont-scan.log:89` | `tmp/cont-mutate.log:78` | `crates/bus-socketcand/src/lib.rs:149 [defn/parse_frame_message]` | `> -> >=` | `SURVIVED` | 待拆 |
| 79 | `tmp/cont-scan.log:90` | `tmp/cont-mutate.log:79` | `crates/bus-socketcand/src/lib.rs:154 [defn/parse_frame_message]` | `/ -> *` | `SURVIVED` | 待拆 |
| 80 | `tmp/cont-scan.log:91` | `tmp/cont-mutate.log:80` | `crates/bus-socketcand/src/lib.rs:155 [defn/parse_frame_message]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 81 | `tmp/cont-scan.log:92` | `tmp/cont-mutate.log:81` | `crates/bus-socketcand/src/lib.rs:156 [defn/parse_frame_message]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 82 | `tmp/cont-scan.log:93` | `tmp/cont-mutate.log:82` | `crates/bus-socketcand/src/lib.rs:158 [defn/parse_frame_message]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 83 | `tmp/cont-scan.log:94` | `tmp/cont-mutate.log:83` | `crates/bus-socketcand/src/lib.rs:171 [defn/encode_send_message]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 84 | `tmp/cont-scan.log:95` | `tmp/cont-mutate.log:84` | `crates/bus-socketcand/src/lib.rs:171 [defn/encode_send_message]` | `> -> >=` | `SURVIVED` | 待拆 |
| 85 | `tmp/cont-scan.log:96` | `tmp/cont-mutate.log:85` | `crates/bus-socketcand/src/lib.rs:218 [defn-/recv]` | `+ -> -` | `UNCOVERED` | 待拆 |
| 86 | `tmp/cont-scan.log:97` | `tmp/cont-mutate.log:86` | `crates/bus-socketcand/src/lib.rs:247 [defn-/recv]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 87 | `tmp/cont-scan.log:98` | `tmp/cont-mutate.log:87` | `crates/bus-socketcand/src/lib.rs:247 [defn-/recv]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 88 | `tmp/cont-scan.log:100` | `tmp/cont-mutate.log:88` | `crates/bus-zlg/src/driver.rs:53 [defn-/open]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 89 | `tmp/cont-scan.log:101` | `tmp/cont-mutate.log:89` | `crates/bus-zlg/src/driver.rs:53 [defn-/open]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 90 | `tmp/cont-scan.log:102` | `tmp/cont-mutate.log:90` | `crates/bus-zlg/src/driver.rs:64 [defn-/open]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 91 | `tmp/cont-scan.log:103` | `tmp/cont-mutate.log:91` | `crates/bus-zlg/src/driver.rs:64 [defn-/open]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 92 | `tmp/cont-scan.log:104` | `tmp/cont-mutate.log:92` | `crates/bus-zlg/src/driver.rs:75 [defn-/open]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 93 | `tmp/cont-scan.log:105` | `tmp/cont-mutate.log:93` | `crates/bus-zlg/src/driver.rs:75 [defn-/open]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 94 | `tmp/cont-scan.log:106` | `tmp/cont-mutate.log:94` | `crates/bus-zlg/src/driver.rs:97 [defn-/send]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 95 | `tmp/cont-scan.log:107` | `tmp/cont-mutate.log:95` | `crates/bus-zlg/src/driver.rs:97 [defn-/send]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 96 | `tmp/cont-scan.log:108` | `tmp/cont-mutate.log:96` | `crates/bus-zlg/src/driver.rs:107 [defn-/recv]` | `+ -> -` | `SURVIVED` | 待拆 |
| 97 | `tmp/cont-scan.log:109` | `tmp/cont-mutate.log:97` | `crates/bus-zlg/src/driver.rs:116 [defn-/recv]` | `>= -> >` | `SURVIVED` | 待拆 |
| 98 | `tmp/cont-scan.log:111` | `tmp/cont-mutate.log:98` | `crates/bus-zlg/src/lib.rs:69 [defn/default_for]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 99 | `tmp/cont-scan.log:112` | `tmp/cont-mutate.log:99` | `crates/bus-zlg/src/lib.rs:78 [defn/can_fd]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 100 | `tmp/cont-scan.log:113` | `tmp/cont-mutate.log:100` | `crates/bus-zlg/src/lib.rs:168 [defn-/backend_capabilities]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 101 | `tmp/cont-scan.log:114` | `tmp/cont-mutate.log:101` | `crates/bus-zlg/src/lib.rs:169 [defn-/backend_capabilities]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 102 | `tmp/cont-scan.log:115` | `tmp/cont-mutate.log:102` | `crates/bus-zlg/src/lib.rs:194 [defn/wire_id]` | `<= -> <` | `KILLED` | 真缺口已杀 |
| 103 | `tmp/cont-scan.log:116` | `tmp/cont-mutate.log:103` | `crates/bus-zlg/src/lib.rs:194 [defn/wire_id]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 104 | `tmp/cont-scan.log:117` | `tmp/cont-mutate.log:104` | `crates/bus-zlg/src/lib.rs:195 [defn/wire_id]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 105 | `tmp/cont-scan.log:119` | `tmp/cont-mutate.log:106` | `crates/bus-zlg/src/win.rs:67 [defn-/default]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 106 | `tmp/cont-scan.log:120` | `tmp/cont-mutate.log:107` | `crates/bus-zlg/src/win.rs:68 [defn-/default]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 107 | `tmp/cont-scan.log:121` | `tmp/cont-mutate.log:108` | `crates/bus-zlg/src/win.rs:69 [defn-/default]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 108 | `tmp/cont-scan.log:122` | `tmp/cont-mutate.log:109` | `crates/bus-zlg/src/win.rs:70 [defn-/default]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 109 | `tmp/cont-scan.log:123` | `tmp/cont-mutate.log:110` | `crates/bus-zlg/src/win.rs:71 [defn-/default]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 110 | `tmp/cont-scan.log:124` | `tmp/cont-mutate.log:111` | `crates/bus-zlg/src/win.rs:72 [defn-/default]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 111 | `tmp/cont-scan.log:125` | `tmp/cont-mutate.log:112` | `crates/bus-zlg/src/win.rs:82 [defn-/from]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 112 | `tmp/cont-scan.log:126` | `tmp/cont-mutate.log:113` | `crates/bus-zlg/src/win.rs:83 [defn-/from]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 113 | `tmp/cont-scan.log:127` | `tmp/cont-mutate.log:114` | `crates/bus-zlg/src/win.rs:84 [defn-/from]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 114 | `tmp/cont-scan.log:128` | `tmp/cont-mutate.log:115` | `crates/bus-zlg/src/win.rs:166 [defn-/load_from]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 115 | `tmp/cont-scan.log:129` | `tmp/cont-mutate.log:116` | `crates/bus-zlg/src/win.rs:214 [defn-/open_device]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 116 | `tmp/cont-scan.log:130` | `tmp/cont-mutate.log:117` | `crates/bus-zlg/src/win.rs:225 [defn-/init_channel]` | `delete !` | `UNCOVERED` | 待拆 |
| 117 | `tmp/cont-scan.log:131` | `tmp/cont-mutate.log:118` | `crates/bus-zlg/src/win.rs:226 [defn-/init_channel]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 118 | `tmp/cont-scan.log:132` | `tmp/cont-mutate.log:119` | `crates/bus-zlg/src/win.rs:235 [defn-/init_channel]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 119 | `tmp/cont-scan.log:133` | `tmp/cont-mutate.log:120` | `crates/bus-zlg/src/win.rs:235 [defn-/init_channel]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 120 | `tmp/cont-scan.log:134` | `tmp/cont-mutate.log:121` | `crates/bus-zlg/src/win.rs:237 [defn-/init_channel]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 121 | `tmp/cont-scan.log:135` | `tmp/cont-mutate.log:122` | `crates/bus-zlg/src/win.rs:241 [defn-/init_channel]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 122 | `tmp/cont-scan.log:136` | `tmp/cont-mutate.log:123` | `crates/bus-zlg/src/win.rs:259 [defn-/transmit]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 123 | `tmp/cont-scan.log:137` | `tmp/cont-mutate.log:124` | `crates/bus-zlg/src/win.rs:263 [defn-/transmit]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 124 | `tmp/cont-scan.log:138` | `tmp/cont-mutate.log:125` | `crates/bus-zlg/src/win.rs:269 [defn-/receive]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 125 | `tmp/cont-scan.log:139` | `tmp/cont-mutate.log:126` | `crates/bus-zlg/src/win.rs:273 [defn-/receive]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 126 | `tmp/cont-scan.log:140` | `tmp/cont-mutate.log:127` | `crates/bus-zlg/src/win.rs:274 [defn-/receive]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 127 | `tmp/cont-scan.log:141` | `tmp/cont-mutate.log:128` | `crates/bus-zlg/src/win.rs:274 [defn-/receive]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 128 | `tmp/cont-scan.log:143` | `tmp/cont-mutate.log:129` | `crates/bus-zlg/src/wire.rs:25 [defn-/encode]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 129 | `tmp/cont-scan.log:144` | `tmp/cont-mutate.log:130` | `crates/bus-zlg/src/wire.rs:41 [defn-/encode]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 130 | `tmp/cont-scan.log:145` | `tmp/cont-mutate.log:131` | `crates/bus-zlg/src/wire.rs:49 [defn-/decode]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 131 | `tmp/cont-scan.log:146` | `tmp/cont-mutate.log:132` | `crates/bus-zlg/src/wire.rs:55 [defn-/decode]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 132 | `tmp/cont-scan.log:147` | `tmp/cont-mutate.log:133` | `crates/bus-zlg/src/wire.rs:55 [defn-/decode]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 133 | `tmp/cont-scan.log:150` | `tmp/cont-mutate.log:134` | `crates/bus/src/error.rs:40 [defn-/seq]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 134 | `tmp/cont-scan.log:152` | `tmp/cont-mutate.log:135` | `crates/bus/src/frame.rs:20 [defn/standard]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 135 | `tmp/cont-scan.log:153` | `tmp/cont-mutate.log:136` | `crates/bus/src/frame.rs:29 [defn/extended]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 136 | `tmp/cont-scan.log:154` | `tmp/cont-mutate.log:137` | `crates/bus/src/frame.rs:80 [defn/new]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 137 | `tmp/cont-scan.log:156` | `tmp/cont-mutate.log:138` | `crates/bus/src/lib.rs:117 [defn-/recv]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 138 | `tmp/cont-scan.log:158` | `tmp/cont-mutate.log:140` | `crates/cal-core/examples/read-calibration-config.rs:22 [defn-/main]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 139 | `tmp/cont-scan.log:159` | `tmp/cont-mutate.log:141` | `crates/cal-core/examples/read-calibration-config.rs:45 [defn-/main]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 140 | `tmp/cont-scan.log:161` | `tmp/cont-mutate.log:142` | `crates/cal-core/src/config.rs:35 [defn/from_toml]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 141 | `tmp/cont-scan.log:162` | `tmp/cont-mutate.log:143` | `crates/cal-core/src/config.rs:78 [defn-/line_of]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 142 | `tmp/cont-scan.log:163` | `tmp/cont-mutate.log:144` | `crates/cal-core/src/config.rs:80 [defn-/line_of]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 143 | `tmp/cont-scan.log:164` | `tmp/cont-mutate.log:145` | `crates/cal-core/src/config.rs:80 [defn-/line_of]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 144 | `tmp/cont-scan.log:166` | `tmp/cont-mutate.log:146` | `crates/cal-core/src/dataset.rs:61 [defn/new]` | `delete !` | `KILLED` | 真缺口已杀 |
| 145 | `tmp/cont-scan.log:167` | `tmp/cont-mutate.log:147` | `crates/cal-core/src/dataset.rs:108 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 146 | `tmp/cont-scan.log:168` | `tmp/cont-mutate.log:148` | `crates/cal-core/src/dataset.rs:108 [defn/new]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 147 | `tmp/cont-scan.log:169` | `tmp/cont-mutate.log:149` | `crates/cal-core/src/dataset.rs:108 [defn/new]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 148 | `tmp/cont-scan.log:170` | `tmp/cont-mutate.log:150` | `crates/cal-core/src/dataset.rs:110 [defn/new]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 149 | `tmp/cont-scan.log:171` | `tmp/cont-mutate.log:151` | `crates/cal-core/src/dataset.rs:144 [defn/get]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 150 | `tmp/cont-scan.log:172` | `tmp/cont-mutate.log:152` | `crates/cal-core/src/dataset.rs:171 [defn/from_json]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 151 | `tmp/cont-scan.log:173` | `tmp/cont-mutate.log:153` | `crates/cal-core/src/dataset.rs:228 [defn/diff]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 152 | `tmp/cont-scan.log:174` | `tmp/cont-mutate.log:154` | `crates/cal-core/src/dataset.rs:237 [defn/diff]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 153 | `tmp/cont-scan.log:176` | `tmp/cont-mutate.log:155` | `crates/cal-core/src/hex.rs:8 [defn/encode]` | `* -> /` | `SURVIVED` | 待拆 |
| 154 | `tmp/cont-scan.log:177` | `tmp/cont-mutate.log:156` | `crates/cal-core/src/hex.rs:18 [defn/decode]` | `delete !` | `KILLED` | 真缺口已杀 |
| 155 | `tmp/cont-scan.log:178` | `tmp/cont-mutate.log:157` | `crates/cal-core/src/hex.rs:24 [defn/decode]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 156 | `tmp/cont-scan.log:179` | `tmp/cont-mutate.log:158` | `crates/cal-core/src/hex.rs:25 [defn/decode]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 157 | `tmp/cont-scan.log:180` | `tmp/cont-mutate.log:159` | `crates/cal-core/src/hex.rs:26 [defn/decode]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 158 | `tmp/cont-scan.log:181` | `tmp/cont-mutate.log:160` | `crates/cal-core/src/hex.rs:26 [defn/decode]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 159 | `tmp/cont-scan.log:183` | `tmp/cont-mutate.log:161` | `crates/cal-core/src/ir/axis.rs:32 [defn-/fmt]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 160 | `tmp/cont-scan.log:184` | `tmp/cont-mutate.log:162` | `crates/cal-core/src/ir/axis.rs:144 [defn/is_empty]` | `&& -> \|\|` | `SURVIVED` | 待拆 |
| 161 | `tmp/cont-scan.log:185` | `tmp/cont-mutate.log:163` | `crates/cal-core/src/ir/axis.rs:312 [defn/new]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 162 | `tmp/cont-scan.log:186` | `tmp/cont-mutate.log:164` | `crates/cal-core/src/ir/axis.rs:312 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 163 | `tmp/cont-scan.log:187` | `tmp/cont-mutate.log:165` | `crates/cal-core/src/ir/axis.rs:405 [defn/new]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 164 | `tmp/cont-scan.log:188` | `tmp/cont-mutate.log:166` | `crates/cal-core/src/ir/axis.rs:405 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 165 | `tmp/cont-scan.log:189` | `tmp/cont-mutate.log:167` | `crates/cal-core/src/ir/axis.rs:405 [defn/new]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 166 | `tmp/cont-scan.log:190` | `tmp/cont-mutate.log:168` | `crates/cal-core/src/ir/axis.rs:405 [defn/new]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 167 | `tmp/cont-scan.log:191` | `tmp/cont-mutate.log:169` | `crates/cal-core/src/ir/axis.rs:451 [defn/kind]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 168 | `tmp/cont-scan.log:192` | `tmp/cont-mutate.log:170` | `crates/cal-core/src/ir/axis.rs:511 [defn/axis]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 169 | `tmp/cont-scan.log:193` | `tmp/cont-mutate.log:171` | `crates/cal-core/src/ir/axis.rs:516 [defn/value]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 170 | `tmp/cont-scan.log:194` | `tmp/cont-mutate.log:172` | `crates/cal-core/src/ir/axis.rs:533 [defn/resolve]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 171 | `tmp/cont-scan.log:195` | `tmp/cont-mutate.log:173` | `crates/cal-core/src/ir/axis.rs:573 [defn-/fmt]` | `> -> >=` | `SURVIVED` | 待拆 |
| 172 | `tmp/cont-scan.log:196` | `tmp/cont-mutate.log:174` | `crates/cal-core/src/ir/axis.rs:573 [defn-/fmt]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 173 | `tmp/cont-scan.log:197` | `tmp/cont-mutate.log:175` | `crates/cal-core/src/ir/axis.rs:603 [defn-/axis_len]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 174 | `tmp/cont-scan.log:198` | `tmp/cont-mutate.log:176` | `crates/cal-core/src/ir/axis.rs:652 [defn-/resolve_axes]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 175 | `tmp/cont-scan.log:199` | `tmp/cont-mutate.log:177` | `crates/cal-core/src/ir/axis.rs:666 [defn-/resolve_axes]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 176 | `tmp/cont-scan.log:200` | `tmp/cont-mutate.log:178` | `crates/cal-core/src/ir/axis.rs:666 [defn-/resolve_axes]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 177 | `tmp/cont-scan.log:201` | `tmp/cont-mutate.log:179` | `crates/cal-core/src/ir/axis.rs:705 [defn-/resolve_values]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 178 | `tmp/cont-scan.log:202` | `tmp/cont-mutate.log:180` | `crates/cal-core/src/ir/axis.rs:719 [defn-/resolve_values]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 179 | `tmp/cont-scan.log:203` | `tmp/cont-mutate.log:181` | `crates/cal-core/src/ir/axis.rs:727 [defn-/resolve_values]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 180 | `tmp/cont-scan.log:204` | `tmp/cont-mutate.log:182` | `crates/cal-core/src/ir/axis.rs:734 [defn-/resolve_values]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 181 | `tmp/cont-scan.log:205` | `tmp/cont-mutate.log:183` | `crates/cal-core/src/ir/axis.rs:740 [defn-/resolve_values]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 182 | `tmp/cont-scan.log:206` | `tmp/cont-mutate.log:184` | `crates/cal-core/src/ir/axis.rs:754 [defn-/reject_unbound]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 183 | `tmp/cont-scan.log:207` | `tmp/cont-mutate.log:185` | `crates/cal-core/src/ir/axis.rs:760 [defn-/reject_unbound]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 184 | `tmp/cont-scan.log:208` | `tmp/cont-mutate.log:186` | `crates/cal-core/src/ir/axis.rs:761 [defn-/reject_unbound]` | `delete !` | `KILLED` | 真缺口已杀 |
| 185 | `tmp/cont-scan.log:210` | `tmp/cont-mutate.log:187` | `crates/cal-core/src/ir/measurement.rs:111 [defn/as_str]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 186 | `tmp/cont-scan.log:211` | `tmp/cont-mutate.log:188` | `crates/cal-core/src/ir/measurement.rs:117 [defn-/fmt]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 187 | `tmp/cont-scan.log:212` | `tmp/cont-mutate.log:189` | `crates/cal-core/src/ir/measurement.rs:221 [defn/measurement_key]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 188 | `tmp/cont-scan.log:214` | `tmp/cont-mutate.log:190` | `crates/cal-core/src/ir/mod.rs:88 [defn-/check_name]` | `delete !` | `KILLED` | 真缺口已杀 |
| 189 | `tmp/cont-scan.log:215` | `tmp/cont-mutate.log:191` | `crates/cal-core/src/ir/mod.rs:88 [defn-/check_name]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 190 | `tmp/cont-scan.log:216` | `tmp/cont-mutate.log:192` | `crates/cal-core/src/ir/mod.rs:88 [defn-/check_name]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 191 | `tmp/cont-scan.log:217` | `tmp/cont-mutate.log:193` | `crates/cal-core/src/ir/mod.rs:104 [defn-/fmt]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 192 | `tmp/cont-scan.log:218` | `tmp/cont-mutate.log:194` | `crates/cal-core/src/ir/mod.rs:184 [defn-/fmt]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 193 | `tmp/cont-scan.log:219` | `tmp/cont-mutate.log:195` | `crates/cal-core/src/ir/mod.rs:203 [defn/new]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 194 | `tmp/cont-scan.log:220` | `tmp/cont-mutate.log:196` | `crates/cal-core/src/ir/mod.rs:203 [defn/new]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 195 | `tmp/cont-scan.log:221` | `tmp/cont-mutate.log:197` | `crates/cal-core/src/ir/mod.rs:203 [defn/new]` | `> -> >=` | `SURVIVED` | 待拆 |
| 196 | `tmp/cont-scan.log:222` | `tmp/cont-mutate.log:198` | `crates/cal-core/src/ir/mod.rs:282 [defn/apply]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 197 | `tmp/cont-scan.log:223` | `tmp/cont-mutate.log:199` | `crates/cal-core/src/ir/mod.rs:282 [defn/apply]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 198 | `tmp/cont-scan.log:224` | `tmp/cont-mutate.log:200` | `crates/cal-core/src/ir/mod.rs:339 [defn/is_empty]` | `&& -> \|\|` | `SURVIVED` | 待拆 |
| 199 | `tmp/cont-scan.log:225` | `tmp/cont-mutate.log:201` | `crates/cal-core/src/ir/mod.rs:339 [defn/is_empty]` | `&& -> \|\|` | `SURVIVED` | 待拆 |
| 200 | `tmp/cont-scan.log:226` | `tmp/cont-mutate.log:202` | `crates/cal-core/src/ir/mod.rs:373 [defn/with_dims]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 201 | `tmp/cont-scan.log:227` | `tmp/cont-mutate.log:203` | `crates/cal-core/src/ir/mod.rs:474 [defn/get]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 202 | `tmp/cont-scan.log:231` | `tmp/cont-mutate.log:204` | `crates/cal-core/src/quirk.rs:131 [defn/from_toml]` | `delete !` | `KILLED` | 真缺口已杀 |
| 203 | `tmp/cont-scan.log:232` | `tmp/cont-mutate.log:205` | `crates/cal-core/src/quirk.rs:190 [defn-/pad_dtos]` | `false -> true` | `UNCOVERED` | 待拆 |
| 204 | `tmp/cont-scan.log:233` | `tmp/cont-mutate.log:206` | `crates/cal-core/src/quirk.rs:211 [defn-/pad_dtos]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 205 | `tmp/cont-scan.log:234` | `tmp/cont-mutate.log:207` | `crates/cal-core/src/quirk.rs:215 [defn-/dto_padding]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 206 | `tmp/cont-scan.log:235` | `tmp/cont-mutate.log:208` | `crates/cal-core/src/quirk.rs:219 [defn-/page_echo]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 207 | `tmp/cont-scan.log:237` | `tmp/cont-mutate.log:209` | `crates/cal-core/src/time.rs:27 [defn/now]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 208 | `tmp/cont-scan.log:238` | `tmp/cont-mutate.log:210` | `crates/cal-core/src/time.rs:38 [defn/to_iso8601]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 209 | `tmp/cont-scan.log:239` | `tmp/cont-mutate.log:211` | `crates/cal-core/src/time.rs:40 [defn/to_iso8601]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 210 | `tmp/cont-scan.log:240` | `tmp/cont-mutate.log:212` | `crates/cal-core/src/time.rs:43 [defn/to_iso8601]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 211 | `tmp/cont-scan.log:241` | `tmp/cont-mutate.log:213` | `crates/cal-core/src/time.rs:44 [defn/to_iso8601]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 212 | `tmp/cont-scan.log:242` | `tmp/cont-mutate.log:214` | `crates/cal-core/src/time.rs:58 [defn-/civil_from_days]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 213 | `tmp/cont-scan.log:243` | `tmp/cont-mutate.log:215` | `crates/cal-core/src/time.rs:59 [defn-/civil_from_days]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 214 | `tmp/cont-scan.log:244` | `tmp/cont-mutate.log:216` | `crates/cal-core/src/time.rs:62 [defn-/civil_from_days]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 215 | `tmp/cont-scan.log:245` | `tmp/cont-mutate.log:217` | `crates/cal-core/src/time.rs:62 [defn-/civil_from_days]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 216 | `tmp/cont-scan.log:246` | `tmp/cont-mutate.log:218` | `crates/cal-core/src/time.rs:62 [defn-/civil_from_days]` | `+ -> -` | `SURVIVED` | 待拆 |
| 217 | `tmp/cont-scan.log:247` | `tmp/cont-mutate.log:219` | `crates/cal-core/src/time.rs:62 [defn-/civil_from_days]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 218 | `tmp/cont-scan.log:248` | `tmp/cont-mutate.log:220` | `crates/cal-core/src/time.rs:62 [defn-/civil_from_days]` | `- -> +` | `SURVIVED` | 待拆 |
| 219 | `tmp/cont-scan.log:249` | `tmp/cont-mutate.log:221` | `crates/cal-core/src/time.rs:62 [defn-/civil_from_days]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 220 | `tmp/cont-scan.log:250` | `tmp/cont-mutate.log:222` | `crates/cal-core/src/time.rs:62 [defn-/civil_from_days]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 221 | `tmp/cont-scan.log:251` | `tmp/cont-mutate.log:223` | `crates/cal-core/src/time.rs:63 [defn-/civil_from_days]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 222 | `tmp/cont-scan.log:252` | `tmp/cont-mutate.log:224` | `crates/cal-core/src/time.rs:63 [defn-/civil_from_days]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 223 | `tmp/cont-scan.log:253` | `tmp/cont-mutate.log:225` | `crates/cal-core/src/time.rs:64 [defn-/civil_from_days]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 224 | `tmp/cont-scan.log:254` | `tmp/cont-mutate.log:226` | `crates/cal-core/src/time.rs:64 [defn-/civil_from_days]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 225 | `tmp/cont-scan.log:255` | `tmp/cont-mutate.log:227` | `crates/cal-core/src/time.rs:64 [defn-/civil_from_days]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 226 | `tmp/cont-scan.log:256` | `tmp/cont-mutate.log:228` | `crates/cal-core/src/time.rs:64 [defn-/civil_from_days]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 227 | `tmp/cont-scan.log:257` | `tmp/cont-mutate.log:229` | `crates/cal-core/src/time.rs:64 [defn-/civil_from_days]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 228 | `tmp/cont-scan.log:258` | `tmp/cont-mutate.log:230` | `crates/cal-core/src/time.rs:64 [defn-/civil_from_days]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 229 | `tmp/cont-scan.log:259` | `tmp/cont-mutate.log:231` | `crates/cal-core/src/time.rs:65 [defn-/civil_from_days]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 230 | `tmp/cont-scan.log:260` | `tmp/cont-mutate.log:232` | `crates/cal-core/src/time.rs:65 [defn-/civil_from_days]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 231 | `tmp/cont-scan.log:261` | `tmp/cont-mutate.log:233` | `crates/cal-core/src/time.rs:65 [defn-/civil_from_days]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 232 | `tmp/cont-scan.log:262` | `tmp/cont-mutate.log:234` | `crates/cal-core/src/time.rs:66 [defn-/civil_from_days]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 233 | `tmp/cont-scan.log:263` | `tmp/cont-mutate.log:235` | `crates/cal-core/src/time.rs:66 [defn-/civil_from_days]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 234 | `tmp/cont-scan.log:264` | `tmp/cont-mutate.log:236` | `crates/cal-core/src/time.rs:66 [defn-/civil_from_days]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 235 | `tmp/cont-scan.log:265` | `tmp/cont-mutate.log:237` | `crates/cal-core/src/time.rs:66 [defn-/civil_from_days]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 236 | `tmp/cont-scan.log:266` | `tmp/cont-mutate.log:238` | `crates/cal-core/src/time.rs:66 [defn-/civil_from_days]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 237 | `tmp/cont-scan.log:267` | `tmp/cont-mutate.log:239` | `crates/cal-core/src/time.rs:66 [defn-/civil_from_days]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 238 | `tmp/cont-scan.log:268` | `tmp/cont-mutate.log:240` | `crates/cal-core/src/time.rs:67 [defn-/civil_from_days]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 239 | `tmp/cont-scan.log:269` | `tmp/cont-mutate.log:241` | `crates/cal-core/src/time.rs:67 [defn-/civil_from_days]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 240 | `tmp/cont-scan.log:270` | `tmp/cont-mutate.log:242` | `crates/cal-core/src/time.rs:67 [defn-/civil_from_days]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 241 | `tmp/cont-scan.log:271` | `tmp/cont-mutate.log:243` | `crates/cal-core/src/time.rs:68 [defn-/civil_from_days]` | `<= -> <` | `KILLED` | 真缺口已杀 |
| 242 | `tmp/cont-scan.log:272` | `tmp/cont-mutate.log:244` | `crates/cal-core/src/time.rs:68 [defn-/civil_from_days]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 243 | `tmp/cont-scan.log:273` | `tmp/cont-mutate.log:245` | `crates/cal-core/src/time.rs:68 [defn-/civil_from_days]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 244 | `tmp/cont-scan.log:275` | `tmp/cont-mutate.log:246` | `crates/cal-core/src/types.rs:26 [defn/get]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 245 | `tmp/cont-scan.log:276` | `tmp/cont-mutate.log:247` | `crates/cal-core/src/types.rs:31 [defn/checked_advance]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 246 | `tmp/cont-scan.log:277` | `tmp/cont-mutate.log:248` | `crates/cal-core/src/types.rs:39 [defn/checked_offset]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 247 | `tmp/cont-scan.log:278` | `tmp/cont-mutate.log:249` | `crates/cal-core/src/types.rs:48 [defn-/fmt]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 248 | `tmp/cont-scan.log:279` | `tmp/cont-mutate.log:250` | `crates/cal-core/src/types.rs:54 [defn-/from]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 249 | `tmp/cont-scan.log:280` | `tmp/cont-mutate.log:251` | `crates/cal-core/src/types.rs:75 [defn/new]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 250 | `tmp/cont-scan.log:281` | `tmp/cont-mutate.log:252` | `crates/cal-core/src/types.rs:75 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 251 | `tmp/cont-scan.log:282` | `tmp/cont-mutate.log:253` | `crates/cal-core/src/types.rs:80 [defn/get]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 252 | `tmp/cont-scan.log:283` | `tmp/cont-mutate.log:254` | `crates/cal-core/src/types.rs:94 [defn-/fmt]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 253 | `tmp/cont-scan.log:284` | `tmp/cont-mutate.log:255` | `crates/cal-core/src/types.rs:123 [defn/get]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 254 | `tmp/cont-scan.log:285` | `tmp/cont-mutate.log:256` | `crates/cal-core/src/types.rs:129 [defn-/fmt]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 255 | `tmp/cont-scan.log:287` | `tmp/cont-mutate.log:257` | `crates/cal-core/src/value.rs:15 [defn/decode]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 256 | `tmp/cont-scan.log:288` | `tmp/cont-mutate.log:258` | `crates/cal-core/src/value.rs:20 [defn/decode]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 257 | `tmp/cont-scan.log:289` | `tmp/cont-mutate.log:259` | `crates/cal-core/src/value.rs:24 [defn/decode]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 258 | `tmp/cont-scan.log:290` | `tmp/cont-mutate.log:260` | `crates/cal-core/src/value.rs:25 [defn/decode]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 259 | `tmp/cont-scan.log:291` | `tmp/cont-mutate.log:261` | `crates/cal-core/src/value.rs:27 [defn/decode]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 260 | `tmp/cont-scan.log:292` | `tmp/cont-mutate.log:262` | `crates/cal-core/src/value.rs:27 [defn/decode]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 261 | `tmp/cont-scan.log:293` | `tmp/cont-mutate.log:263` | `crates/cal-core/src/value.rs:29 [defn/decode]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 262 | `tmp/cont-scan.log:294` | `tmp/cont-mutate.log:264` | `crates/cal-core/src/value.rs:29 [defn/decode]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 263 | `tmp/cont-scan.log:295` | `tmp/cont-mutate.log:265` | `crates/cal-core/src/value.rs:43 [defn/encode]` | `delete !` | `KILLED` | 真缺口已杀 |
| 264 | `tmp/cont-scan.log:296` | `tmp/cont-mutate.log:266` | `crates/cal-core/src/value.rs:43 [defn/encode]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 265 | `tmp/cont-scan.log:297` | `tmp/cont-mutate.log:267` | `crates/cal-core/src/value.rs:43 [defn/encode]` | `delete !` | `SURVIVED` | 待拆 |
| 266 | `tmp/cont-scan.log:298` | `tmp/cont-mutate.log:268` | `crates/cal-core/src/value.rs:64 [defn/encode]` | `delete !` | `UNCOVERED` | 待拆 |
| 267 | `tmp/cont-scan.log:299` | `tmp/cont-mutate.log:269` | `crates/cal-core/src/value.rs:64 [defn/encode]` | `\|\| -> &&` | `UNCOVERED` | 待拆 |
| 268 | `tmp/cont-scan.log:300` | `tmp/cont-mutate.log:270` | `crates/cal-core/src/value.rs:64 [defn/encode]` | `< -> <=` | `UNCOVERED` | 待拆 |
| 269 | `tmp/cont-scan.log:301` | `tmp/cont-mutate.log:271` | `crates/cal-core/src/value.rs:64 [defn/encode]` | `\|\| -> &&` | `UNCOVERED` | 待拆 |
| 270 | `tmp/cont-scan.log:302` | `tmp/cont-mutate.log:272` | `crates/cal-core/src/value.rs:64 [defn/encode]` | `> -> >=` | `UNCOVERED` | 待拆 |
| 271 | `tmp/cont-scan.log:303` | `tmp/cont-mutate.log:273` | `crates/cal-core/src/value.rs:71 [defn/encode]` | `delete !` | `UNCOVERED` | 待拆 |
| 272 | `tmp/cont-scan.log:304` | `tmp/cont-mutate.log:274` | `crates/cal-core/src/value.rs:71 [defn/encode]` | `\|\| -> &&` | `UNCOVERED` | 待拆 |
| 273 | `tmp/cont-scan.log:305` | `tmp/cont-mutate.log:275` | `crates/cal-core/src/value.rs:71 [defn/encode]` | `< -> <=` | `UNCOVERED` | 待拆 |
| 274 | `tmp/cont-scan.log:306` | `tmp/cont-mutate.log:276` | `crates/cal-core/src/value.rs:71 [defn/encode]` | `\|\| -> &&` | `UNCOVERED` | 待拆 |
| 275 | `tmp/cont-scan.log:307` | `tmp/cont-mutate.log:277` | `crates/cal-core/src/value.rs:71 [defn/encode]` | `> -> >=` | `UNCOVERED` | 待拆 |
| 276 | `tmp/cont-scan.log:308` | `tmp/cont-mutate.log:278` | `crates/cal-core/src/value.rs:78 [defn/encode]` | `delete !` | `KILLED` | 真缺口已杀 |
| 277 | `tmp/cont-scan.log:309` | `tmp/cont-mutate.log:279` | `crates/cal-core/src/value.rs:78 [defn/encode]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 278 | `tmp/cont-scan.log:310` | `tmp/cont-mutate.log:280` | `crates/cal-core/src/value.rs:86 [defn/encode]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 279 | `tmp/cont-scan.log:311` | `tmp/cont-mutate.log:281` | `crates/cal-core/src/value.rs:115 [defn/from_physical]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 280 | `tmp/cont-scan.log:312` | `tmp/cont-mutate.log:282` | `crates/cal-core/src/value.rs:115 [defn/from_physical]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 281 | `tmp/cont-scan.log:313` | `tmp/cont-mutate.log:283` | `crates/cal-core/src/value.rs:115 [defn/from_physical]` | `delete !` | `KILLED` | 真缺口已杀 |
| 282 | `tmp/cont-scan.log:314` | `tmp/cont-mutate.log:284` | `crates/cal-core/src/value.rs:118 [defn/from_physical]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 283 | `tmp/cont-scan.log:315` | `tmp/cont-mutate.log:285` | `crates/cal-core/src/value.rs:118 [defn/from_physical]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 284 | `tmp/cont-scan.log:316` | `tmp/cont-mutate.log:286` | `crates/cal-core/src/value.rs:128 [defn-/read_u32]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 285 | `tmp/cont-scan.log:317` | `tmp/cont-mutate.log:287` | `crates/cal-core/src/value.rs:128 [defn-/read_u32]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 286 | `tmp/cont-scan.log:318` | `tmp/cont-mutate.log:288` | `crates/cal-core/src/value.rs:145 [defn-/to_unsigned]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 287 | `tmp/cont-scan.log:319` | `tmp/cont-mutate.log:289` | `crates/cal-core/src/value.rs:145 [defn-/to_unsigned]` | `>= -> >` | `SURVIVED` | 待拆 |
| 288 | `tmp/cont-scan.log:320` | `tmp/cont-mutate.log:290` | `crates/cal-core/src/value.rs:145 [defn-/to_unsigned]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 289 | `tmp/cont-scan.log:321` | `tmp/cont-mutate.log:291` | `crates/cal-core/src/value.rs:145 [defn-/to_unsigned]` | `<= -> <` | `SURVIVED` | 待拆 |
| 290 | `tmp/cont-scan.log:322` | `tmp/cont-mutate.log:292` | `crates/cal-core/src/value.rs:150 [defn-/to_signed]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 291 | `tmp/cont-scan.log:323` | `tmp/cont-mutate.log:293` | `crates/cal-core/src/value.rs:150 [defn-/to_signed]` | `>= -> >` | `SURVIVED` | 待拆 |
| 292 | `tmp/cont-scan.log:324` | `tmp/cont-mutate.log:294` | `crates/cal-core/src/value.rs:150 [defn-/to_signed]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 293 | `tmp/cont-scan.log:325` | `tmp/cont-mutate.log:295` | `crates/cal-core/src/value.rs:150 [defn-/to_signed]` | `<= -> <` | `SURVIVED` | 待拆 |
| 294 | `tmp/cont-scan.log:327` | `tmp/cont-mutate.log:296` | `crates/cli/src/calibration.rs:211 [defn-/resolve]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 295 | `tmp/cont-scan.log:328` | `tmp/cont-mutate.log:297` | `crates/cli/src/calibration.rs:219 [defn-/resolve]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 296 | `tmp/cont-scan.log:329` | `tmp/cont-mutate.log:298` | `crates/cli/src/calibration.rs:257 [defn/write_direct]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 297 | `tmp/cont-scan.log:330` | `tmp/cont-mutate.log:299` | `crates/cli/src/calibration.rs:264 [defn/write_direct]` | `true -> false` | `SURVIVED` | 待拆 |
| 298 | `tmp/cont-scan.log:331` | `tmp/cont-mutate.log:300` | `crates/cli/src/calibration.rs:266 [defn/write_direct]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 299 | `tmp/cont-scan.log:332` | `tmp/cont-mutate.log:301` | `crates/cli/src/calibration.rs:486 [defn/dataset_restore]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 300 | `tmp/cont-scan.log:333` | `tmp/cont-mutate.log:302` | `crates/cli/src/calibration.rs:500 [defn/dataset_restore]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 301 | `tmp/cont-scan.log:334` | `tmp/cont-mutate.log:303` | `crates/cli/src/calibration.rs:605 [defn-/open_direct]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 302 | `tmp/cont-scan.log:335` | `tmp/cont-mutate.log:304` | `crates/cli/src/calibration.rs:616 [defn-/parse_hex_bytes]` | `delete !` | `KILLED` | 真缺口已杀 |
| 303 | `tmp/cont-scan.log:337` | `tmp/cont-mutate.log:305` | `crates/cli/src/commands.rs:83 [defn-/xcp_connect]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 304 | `tmp/cont-scan.log:338` | `tmp/cont-mutate.log:306` | `crates/cli/src/commands.rs:111 [defn/read_memory]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 305 | `tmp/cont-scan.log:339` | `tmp/cont-mutate.log:307` | `crates/cli/src/commands.rs:179 [defn/read_via]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 306 | `tmp/cont-scan.log:340` | `tmp/cont-mutate.log:308` | `crates/cli/src/commands.rs:179 [defn/read_via]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 307 | `tmp/cont-scan.log:341` | `tmp/cont-mutate.log:309` | `crates/cli/src/commands.rs:204 [defn/probe_xcp_via]` | `delete !` | `KILLED` | 真缺口已杀 |
| 308 | `tmp/cont-scan.log:342` | `tmp/cont-mutate.log:310` | `crates/cli/src/commands.rs:209 [defn/probe_xcp_via]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 309 | `tmp/cont-scan.log:343` | `tmp/cont-mutate.log:311` | `crates/cli/src/commands.rs:455 [defn/doctor]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 310 | `tmp/cont-scan.log:344` | `tmp/cont-mutate.log:312` | `crates/cli/src/commands.rs:459 [defn/doctor]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 311 | `tmp/cont-scan.log:345` | `tmp/cont-mutate.log:313` | `crates/cli/src/commands.rs:460 [defn/doctor]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 312 | `tmp/cont-scan.log:346` | `tmp/cont-mutate.log:314` | `crates/cli/src/commands.rs:473 [defn/doctor]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 313 | `tmp/cont-scan.log:347` | `tmp/cont-mutate.log:315` | `crates/cli/src/commands.rs:478 [defn/doctor]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 314 | `tmp/cont-scan.log:349` | `tmp/cont-mutate.log:316` | `crates/cli/src/lease.rs:82 [defn-/with_lease_metadata]` | `true -> false` | `SURVIVED` | 待拆 |
| 315 | `tmp/cont-scan.log:350` | `tmp/cont-mutate.log:317` | `crates/cli/src/lease.rs:93 [defn-/status_fault]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 316 | `tmp/cont-scan.log:352` | `tmp/cont-mutate.log:318` | `crates/cli/src/lib.rs:18 [defn/usage_fault]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 317 | `tmp/cont-scan.log:354` | `tmp/cont-mutate.log:319` | `crates/cli/src/main.rs:390 [defn-/doctor]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 318 | `tmp/cont-scan.log:355` | `tmp/cont-mutate.log:320` | `crates/cli/src/main.rs:394 [defn-/doctor]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 319 | `tmp/cont-scan.log:356` | `tmp/cont-mutate.log:321` | `crates/cli/src/main.rs:397 [defn-/doctor]` | `> -> >=` | `UNCOVERED` | 待拆 |
| 320 | `tmp/cont-scan.log:357` | `tmp/cont-mutate.log:322` | `crates/cli/src/main.rs:397 [defn-/doctor]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 321 | `tmp/cont-scan.log:358` | `tmp/cont-mutate.log:323` | `crates/cli/src/main.rs:433 [defn-/metrics]` | `delete !` | `UNCOVERED` | 待拆 |
| 322 | `tmp/cont-scan.log:359` | `tmp/cont-mutate.log:324` | `crates/cli/src/main.rs:443 [defn-/metrics]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 323 | `tmp/cont-scan.log:362` | `tmp/cont-mutate.log:326` | `crates/daemon/examples/gui_capture.rs:14 [defn-/main]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 324 | `tmp/cont-scan.log:363` | `tmp/cont-mutate.log:327` | `crates/daemon/examples/gui_capture.rs:18 [defn-/main]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 325 | `tmp/cont-scan.log:364` | `tmp/cont-mutate.log:328` | `crates/daemon/examples/gui_capture.rs:19 [defn-/main]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 326 | `tmp/cont-scan.log:365` | `tmp/cont-mutate.log:329` | `crates/daemon/examples/gui_capture.rs:19 [defn-/main]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 327 | `tmp/cont-scan.log:367` | `tmp/cont-mutate.log:330` | `crates/daemon/src/boot.rs:167 [defn-/spec]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 328 | `tmp/cont-scan.log:368` | `tmp/cont-mutate.log:331` | `crates/daemon/src/boot.rs:202 [defn-/cli_overrides]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 329 | `tmp/cont-scan.log:369` | `tmp/cont-mutate.log:332` | `crates/daemon/src/boot.rs:202 [defn-/cli_overrides]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 330 | `tmp/cont-scan.log:370` | `tmp/cont-mutate.log:333` | `crates/daemon/src/boot.rs:243 [defn/parse_signal]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 331 | `tmp/cont-scan.log:371` | `tmp/cont-mutate.log:334` | `crates/daemon/src/boot.rs:243 [defn/parse_signal]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 332 | `tmp/cont-scan.log:372` | `tmp/cont-mutate.log:335` | `crates/daemon/src/boot.rs:310 [defn-/configured_quirks]` | `== -> !=` | `SURVIVED` | 待拆 |
| 333 | `tmp/cont-scan.log:373` | `tmp/cont-mutate.log:336` | `crates/daemon/src/boot.rs:367 [defn-/open_session_with]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 334 | `tmp/cont-scan.log:374` | `tmp/cont-mutate.log:337` | `crates/daemon/src/boot.rs:446 [defn-/open_replay_session_with]` | `delete !` | `KILLED` | 真缺口已杀 |
| 335 | `tmp/cont-scan.log:375` | `tmp/cont-mutate.log:338` | `crates/daemon/src/boot.rs:446 [defn-/open_replay_session_with]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 336 | `tmp/cont-scan.log:376` | `tmp/cont-mutate.log:339` | `crates/daemon/src/boot.rs:447 [defn-/open_replay_session_with]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 337 | `tmp/cont-scan.log:377` | `tmp/cont-mutate.log:340` | `crates/daemon/src/boot.rs:532 [defn-/open_udp_session_with]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 338 | `tmp/cont-scan.log:378` | `tmp/cont-mutate.log:341` | `crates/daemon/src/boot.rs:608 [defn-/open_socketcand_session_with]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 339 | `tmp/cont-scan.log:379` | `tmp/cont-mutate.log:342` | `crates/daemon/src/boot.rs:641 [defn-/open_link]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 340 | `tmp/cont-scan.log:380` | `tmp/cont-mutate.log:343` | `crates/daemon/src/boot.rs:650 [defn-/open_link]` | `delete !` | `SURVIVED` | 待拆 |
| 341 | `tmp/cont-scan.log:381` | `tmp/cont-mutate.log:344` | `crates/daemon/src/boot.rs:651 [defn-/open_link]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 342 | `tmp/cont-scan.log:382` | `tmp/cont-mutate.log:345` | `crates/daemon/src/boot.rs:652 [defn-/open_link]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 343 | `tmp/cont-scan.log:383` | `tmp/cont-mutate.log:346` | `crates/daemon/src/boot.rs:652 [defn-/open_link]` | `delete !` | `SURVIVED` | 待拆 |
| 344 | `tmp/cont-scan.log:384` | `tmp/cont-mutate.log:347` | `crates/daemon/src/boot.rs:777 [defn-/build_state_with_config]` | `delete !` | `SURVIVED` | 待拆 |
| 345 | `tmp/cont-scan.log:385` | `tmp/cont-mutate.log:348` | `crates/daemon/src/boot.rs:777 [defn-/build_state_with_config]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 346 | `tmp/cont-scan.log:386` | `tmp/cont-mutate.log:349` | `crates/daemon/src/boot.rs:892 [defn-/to_id]` | `<= -> <` | `KILLED` | 真缺口已杀 |
| 347 | `tmp/cont-scan.log:387` | `tmp/cont-mutate.log:350` | `crates/daemon/src/boot.rs:898 [defn-/usage]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 348 | `tmp/cont-scan.log:389` | `tmp/cont-mutate.log:351` | `crates/daemon/src/boot/demo.rs:75 [defn/open]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 349 | `tmp/cont-scan.log:390` | `tmp/cont-mutate.log:352` | `crates/daemon/src/boot/demo.rs:98 [defn-/demo_daq_list]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 350 | `tmp/cont-scan.log:391` | `tmp/cont-mutate.log:353` | `crates/daemon/src/boot/demo.rs:99 [defn-/demo_daq_list]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 351 | `tmp/cont-scan.log:392` | `tmp/cont-mutate.log:354` | `crates/daemon/src/boot/demo.rs:115 [defn-/open_bus]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 352 | `tmp/cont-scan.log:393` | `tmp/cont-mutate.log:355` | `crates/daemon/src/boot/demo.rs:186 [defn-/seeded_ecu]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 353 | `tmp/cont-scan.log:394` | `tmp/cont-mutate.log:356` | `crates/daemon/src/boot/demo.rs:191 [defn-/seeded_ecu]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 354 | `tmp/cont-scan.log:395` | `tmp/cont-mutate.log:357` | `crates/daemon/src/boot/demo.rs:194 [defn-/seeded_ecu]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 355 | `tmp/cont-scan.log:396` | `tmp/cont-mutate.log:358` | `crates/daemon/src/boot/demo.rs:217 [defn-/update_measurements]` | `* -> /` | `SURVIVED` | 待拆 |
| 356 | `tmp/cont-scan.log:397` | `tmp/cont-mutate.log:359` | `crates/daemon/src/boot/demo.rs:218 [defn-/update_measurements]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 357 | `tmp/cont-scan.log:398` | `tmp/cont-mutate.log:360` | `crates/daemon/src/boot/demo.rs:218 [defn-/update_measurements]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 358 | `tmp/cont-scan.log:399` | `tmp/cont-mutate.log:361` | `crates/daemon/src/boot/demo.rs:219 [defn-/update_measurements]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 359 | `tmp/cont-scan.log:400` | `tmp/cont-mutate.log:362` | `crates/daemon/src/boot/demo.rs:219 [defn-/update_measurements]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 360 | `tmp/cont-scan.log:401` | `tmp/cont-mutate.log:363` | `crates/daemon/src/boot/demo.rs:220 [defn-/update_measurements]` | `+ -> -` | `SURVIVED` | 待拆 |
| 361 | `tmp/cont-scan.log:402` | `tmp/cont-mutate.log:364` | `crates/daemon/src/boot/demo.rs:220 [defn-/update_measurements]` | `* -> /` | `SURVIVED` | 待拆 |
| 362 | `tmp/cont-scan.log:403` | `tmp/cont-mutate.log:365` | `crates/daemon/src/boot/demo.rs:221 [defn-/update_measurements]` | `+ -> -` | `SURVIVED` | 待拆 |
| 363 | `tmp/cont-scan.log:404` | `tmp/cont-mutate.log:366` | `crates/daemon/src/boot/demo.rs:221 [defn-/update_measurements]` | `* -> /` | `SURVIVED` | 待拆 |
| 364 | `tmp/cont-scan.log:405` | `tmp/cont-mutate.log:367` | `crates/daemon/src/boot/demo.rs:221 [defn-/update_measurements]` | `+ -> -` | `SURVIVED` | 待拆 |
| 365 | `tmp/cont-scan.log:406` | `tmp/cont-mutate.log:368` | `crates/daemon/src/boot/demo.rs:221 [defn-/update_measurements]` | `* -> /` | `SURVIVED` | 待拆 |
| 366 | `tmp/cont-scan.log:407` | `tmp/cont-mutate.log:369` | `crates/daemon/src/boot/demo.rs:229 [defn-/serve]` | `+ -> -` | `SURVIVED` | 待拆 |
| 367 | `tmp/cont-scan.log:408` | `tmp/cont-mutate.log:370` | `crates/daemon/src/boot/demo.rs:256 [defn-/serve]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 368 | `tmp/cont-scan.log:409` | `tmp/cont-mutate.log:371` | `crates/daemon/src/boot/demo.rs:264 [defn-/serve]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 369 | `tmp/cont-scan.log:410` | `tmp/cont-mutate.log:372` | `crates/daemon/src/boot/demo.rs:267 [defn-/serve]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 370 | `tmp/cont-scan.log:411` | `tmp/cont-mutate.log:373` | `crates/daemon/src/boot/demo.rs:272 [defn-/serve]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 371 | `tmp/cont-scan.log:412` | `tmp/cont-mutate.log:374` | `crates/daemon/src/boot/demo.rs:288 [defn-/demo_fault]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 372 | `tmp/cont-scan.log:414` | `tmp/cont-mutate.log:375` | `crates/daemon/src/config.rs:70 [defn-/default]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 373 | `tmp/cont-scan.log:415` | `tmp/cont-mutate.log:376` | `crates/daemon/src/config.rs:71 [defn-/default]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 374 | `tmp/cont-scan.log:416` | `tmp/cont-mutate.log:377` | `crates/daemon/src/config.rs:72 [defn-/default]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 375 | `tmp/cont-scan.log:417` | `tmp/cont-mutate.log:378` | `crates/daemon/src/config.rs:206 [defn/from_toml]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 376 | `tmp/cont-scan.log:418` | `tmp/cont-mutate.log:379` | `crates/daemon/src/config.rs:246 [defn/with_overrides]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 377 | `tmp/cont-scan.log:419` | `tmp/cont-mutate.log:380` | `crates/daemon/src/config.rs:267 [defn/with_overrides]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 378 | `tmp/cont-scan.log:420` | `tmp/cont-mutate.log:381` | `crates/daemon/src/config.rs:275 [defn/with_overrides]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 379 | `tmp/cont-scan.log:421` | `tmp/cont-mutate.log:382` | `crates/daemon/src/config.rs:319 [defn/with_overrides]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 380 | `tmp/cont-scan.log:422` | `tmp/cont-mutate.log:383` | `crates/daemon/src/config.rs:337 [defn-/from_table]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 381 | `tmp/cont-scan.log:423` | `tmp/cont-mutate.log:384` | `crates/daemon/src/config.rs:370 [defn-/from_table]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 382 | `tmp/cont-scan.log:424` | `tmp/cont-mutate.log:385` | `crates/daemon/src/config.rs:370 [defn-/from_table]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 383 | `tmp/cont-scan.log:425` | `tmp/cont-mutate.log:386` | `crates/daemon/src/config.rs:374 [defn-/from_table]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 384 | `tmp/cont-scan.log:426` | `tmp/cont-mutate.log:387` | `crates/daemon/src/config.rs:374 [defn-/from_table]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 385 | `tmp/cont-scan.log:427` | `tmp/cont-mutate.log:388` | `crates/daemon/src/config.rs:382 [defn-/from_table]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 386 | `tmp/cont-scan.log:428` | `tmp/cont-mutate.log:389` | `crates/daemon/src/config.rs:396 [defn-/from_table]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 387 | `tmp/cont-scan.log:429` | `tmp/cont-mutate.log:390` | `crates/daemon/src/config.rs:426 [defn-/from_table]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 388 | `tmp/cont-scan.log:430` | `tmp/cont-mutate.log:391` | `crates/daemon/src/config.rs:430 [defn-/from_table]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 389 | `tmp/cont-scan.log:431` | `tmp/cont-mutate.log:392` | `crates/daemon/src/config.rs:432 [defn-/from_table]` | `false -> true` | `SURVIVED` | 待拆 |
| 390 | `tmp/cont-scan.log:432` | `tmp/cont-mutate.log:393` | `crates/daemon/src/config.rs:545 [defn-/line_of]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 391 | `tmp/cont-scan.log:433` | `tmp/cont-mutate.log:394` | `crates/daemon/src/config.rs:547 [defn-/line_of]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 392 | `tmp/cont-scan.log:434` | `tmp/cont-mutate.log:395` | `crates/daemon/src/config.rs:547 [defn-/line_of]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 393 | `tmp/cont-scan.log:435` | `tmp/cont-mutate.log:396` | `crates/daemon/src/config.rs:607 [defn-/parse_can_id]` | `<= -> <` | `SURVIVED` | 待拆 |
| 394 | `tmp/cont-scan.log:436` | `tmp/cont-mutate.log:397` | `crates/daemon/src/config.rs:637 [defn-/validate_id]` | `<= -> <` | `SURVIVED` | 待拆 |
| 395 | `tmp/cont-scan.log:437` | `tmp/cont-mutate.log:398` | `crates/daemon/src/config.rs:648 [defn-/validate_name]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 396 | `tmp/cont-scan.log:438` | `tmp/cont-mutate.log:399` | `crates/daemon/src/config.rs:648 [defn-/validate_name]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 397 | `tmp/cont-scan.log:440` | `tmp/cont-mutate.log:400` | `crates/daemon/src/configuration.rs:76 [defn-/set_config]` | `&& -> \|\|` | `UNCOVERED` | 待拆 |
| 398 | `tmp/cont-scan.log:441` | `tmp/cont-mutate.log:401` | `crates/daemon/src/configuration.rs:81 [defn-/set_config]` | `&& -> \|\|` | `UNCOVERED` | 待拆 |
| 399 | `tmp/cont-scan.log:442` | `tmp/cont-mutate.log:402` | `crates/daemon/src/configuration.rs:81 [defn-/set_config]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 400 | `tmp/cont-scan.log:443` | `tmp/cont-mutate.log:403` | `crates/daemon/src/configuration.rs:86 [defn-/set_config]` | `&& -> \|\|` | `UNCOVERED` | 待拆 |
| 401 | `tmp/cont-scan.log:444` | `tmp/cont-mutate.log:404` | `crates/daemon/src/configuration.rs:86 [defn-/set_config]` | `delete !` | `UNCOVERED` | 待拆 |
| 402 | `tmp/cont-scan.log:445` | `tmp/cont-mutate.log:405` | `crates/daemon/src/configuration.rs:93 [defn-/set_config]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 403 | `tmp/cont-scan.log:446` | `tmp/cont-mutate.log:406` | `crates/daemon/src/configuration.rs:93 [defn-/set_config]` | `&& -> \|\|` | `UNCOVERED` | 待拆 |
| 404 | `tmp/cont-scan.log:447` | `tmp/cont-mutate.log:407` | `crates/daemon/src/configuration.rs:102 [defn-/set_config]` | `false -> true` | `UNCOVERED` | 待拆 |
| 405 | `tmp/cont-scan.log:449` | `tmp/cont-mutate.log:408` | `crates/daemon/src/control.rs:29 [defn-/connect_ecu]` | `delete !` | `KILLED` | 真缺口已杀 |
| 406 | `tmp/cont-scan.log:450` | `tmp/cont-mutate.log:409` | `crates/daemon/src/control.rs:29 [defn-/connect_ecu]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 407 | `tmp/cont-scan.log:451` | `tmp/cont-mutate.log:410` | `crates/daemon/src/control.rs:72 [defn-/set_capture]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 408 | `tmp/cont-scan.log:452` | `tmp/cont-mutate.log:411` | `crates/daemon/src/control.rs:87 [defn-/set_capture]` | `delete !` | `KILLED` | 真缺口已杀 |
| 409 | `tmp/cont-scan.log:454` | `tmp/cont-mutate.log:412` | `crates/daemon/src/editor.rs:19 [defn-/target]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 410 | `tmp/cont-scan.log:455` | `tmp/cont-mutate.log:413` | `crates/daemon/src/editor.rs:26 [defn-/target]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 411 | `tmp/cont-scan.log:456` | `tmp/cont-mutate.log:414` | `crates/daemon/src/editor.rs:27 [defn-/target]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 412 | `tmp/cont-scan.log:457` | `tmp/cont-mutate.log:415` | `crates/daemon/src/editor.rs:27 [defn-/target]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 413 | `tmp/cont-scan.log:458` | `tmp/cont-mutate.log:416` | `crates/daemon/src/editor.rs:28 [defn-/target]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 414 | `tmp/cont-scan.log:459` | `tmp/cont-mutate.log:417` | `crates/daemon/src/editor.rs:28 [defn-/target]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 415 | `tmp/cont-scan.log:460` | `tmp/cont-mutate.log:418` | `crates/daemon/src/editor.rs:29 [defn-/target]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 416 | `tmp/cont-scan.log:461` | `tmp/cont-mutate.log:419` | `crates/daemon/src/editor.rs:30 [defn-/target]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 417 | `tmp/cont-scan.log:462` | `tmp/cont-mutate.log:420` | `crates/daemon/src/editor.rs:30 [defn-/target]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 418 | `tmp/cont-scan.log:463` | `tmp/cont-mutate.log:421` | `crates/daemon/src/editor.rs:31 [defn-/target]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 419 | `tmp/cont-scan.log:464` | `tmp/cont-mutate.log:422` | `crates/daemon/src/editor.rs:31 [defn-/target]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 420 | `tmp/cont-scan.log:465` | `tmp/cont-mutate.log:423` | `crates/daemon/src/editor.rs:32 [defn-/target]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 421 | `tmp/cont-scan.log:466` | `tmp/cont-mutate.log:424` | `crates/daemon/src/editor.rs:48 [defn-/prepare]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 422 | `tmp/cont-scan.log:467` | `tmp/cont-mutate.log:425` | `crates/daemon/src/editor.rs:48 [defn-/prepare]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 423 | `tmp/cont-scan.log:468` | `tmp/cont-mutate.log:426` | `crates/daemon/src/editor.rs:48 [defn-/prepare]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 424 | `tmp/cont-scan.log:469` | `tmp/cont-mutate.log:427` | `crates/daemon/src/editor.rs:57 [defn-/prepare]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 425 | `tmp/cont-scan.log:470` | `tmp/cont-mutate.log:428` | `crates/daemon/src/editor.rs:60 [defn-/prepare]` | `delete !` | `KILLED` | 真缺口已杀 |
| 426 | `tmp/cont-scan.log:471` | `tmp/cont-mutate.log:429` | `crates/daemon/src/editor.rs:60 [defn-/prepare]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 427 | `tmp/cont-scan.log:472` | `tmp/cont-mutate.log:430` | `crates/daemon/src/editor.rs:60 [defn-/prepare]` | `delete !` | `KILLED` | 真缺口已杀 |
| 428 | `tmp/cont-scan.log:473` | `tmp/cont-mutate.log:431` | `crates/daemon/src/editor.rs:69 [defn-/prepare]` | `delete !` | `KILLED` | 真缺口已杀 |
| 429 | `tmp/cont-scan.log:474` | `tmp/cont-mutate.log:432` | `crates/daemon/src/editor.rs:70 [defn-/prepare]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 430 | `tmp/cont-scan.log:475` | `tmp/cont-mutate.log:433` | `crates/daemon/src/editor.rs:70 [defn-/prepare]` | `delete !` | `KILLED` | 真缺口已杀 |
| 431 | `tmp/cont-scan.log:476` | `tmp/cont-mutate.log:434` | `crates/daemon/src/editor.rs:71 [defn-/prepare]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 432 | `tmp/cont-scan.log:477` | `tmp/cont-mutate.log:435` | `crates/daemon/src/editor.rs:71 [defn-/prepare]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 433 | `tmp/cont-scan.log:478` | `tmp/cont-mutate.log:436` | `crates/daemon/src/editor.rs:71 [defn-/prepare]` | `> -> >=` | `SURVIVED` | 待拆 |
| 434 | `tmp/cont-scan.log:479` | `tmp/cont-mutate.log:437` | `crates/daemon/src/editor.rs:71 [defn-/prepare]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 435 | `tmp/cont-scan.log:480` | `tmp/cont-mutate.log:438` | `crates/daemon/src/editor.rs:71 [defn-/prepare]` | `* -> /` | `SURVIVED` | 待拆 |
| 436 | `tmp/cont-scan.log:481` | `tmp/cont-mutate.log:439` | `crates/daemon/src/editor.rs:103 [defn-/read_values]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 437 | `tmp/cont-scan.log:483` | `tmp/cont-mutate.log:440` | `crates/daemon/src/lease.rs:85 [defn-/grant]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 438 | `tmp/cont-scan.log:484` | `tmp/cont-mutate.log:441` | `crates/daemon/src/lease.rs:85 [defn-/grant]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 439 | `tmp/cont-scan.log:485` | `tmp/cont-mutate.log:442` | `crates/daemon/src/lease.rs:123 [defn-/acquire]` | `false -> true` | `UNCOVERED` | 待拆 |
| 440 | `tmp/cont-scan.log:486` | `tmp/cont-mutate.log:443` | `crates/daemon/src/lease.rs:129 [defn-/take_over]` | `true -> false` | `UNCOVERED` | 待拆 |
| 441 | `tmp/cont-scan.log:490` | `tmp/cont-mutate.log:444` | `crates/daemon/src/observation.rs:22 [defn-/stream_mixed]` | `delete !` | `KILLED` | 真缺口已杀 |
| 442 | `tmp/cont-scan.log:491` | `tmp/cont-mutate.log:445` | `crates/daemon/src/observation.rs:22 [defn-/stream_mixed]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 443 | `tmp/cont-scan.log:492` | `tmp/cont-mutate.log:446` | `crates/daemon/src/observation.rs:36 [defn-/stream_mixed]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 444 | `tmp/cont-scan.log:493` | `tmp/cont-mutate.log:447` | `crates/daemon/src/observation.rs:36 [defn-/stream_mixed]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 445 | `tmp/cont-scan.log:494` | `tmp/cont-mutate.log:448` | `crates/daemon/src/observation.rs:37 [defn-/stream_mixed]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 446 | `tmp/cont-scan.log:495` | `tmp/cont-mutate.log:449` | `crates/daemon/src/observation.rs:40 [defn-/stream_mixed]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 447 | `tmp/cont-scan.log:496` | `tmp/cont-mutate.log:450` | `crates/daemon/src/observation.rs:44 [defn-/stream_mixed]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 448 | `tmp/cont-scan.log:498` | `tmp/cont-mutate.log:451` | `crates/daemon/src/project.rs:20 [defn-/load_project]` | `delete !` | `UNCOVERED` | 待拆 |
| 449 | `tmp/cont-scan.log:499` | `tmp/cont-mutate.log:452` | `crates/daemon/src/project.rs:20 [defn-/load_project]` | `\|\| -> &&` | `UNCOVERED` | 待拆 |
| 450 | `tmp/cont-scan.log:500` | `tmp/cont-mutate.log:453` | `crates/daemon/src/project.rs:27 [defn-/load_project]` | `&& -> \|\|` | `UNCOVERED` | 待拆 |
| 451 | `tmp/cont-scan.log:501` | `tmp/cont-mutate.log:454` | `crates/daemon/src/project.rs:29 [defn-/load_project]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 452 | `tmp/cont-scan.log:502` | `tmp/cont-mutate.log:455` | `crates/daemon/src/project.rs:29 [defn-/load_project]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 453 | `tmp/cont-scan.log:503` | `tmp/cont-mutate.log:456` | `crates/daemon/src/project.rs:29 [defn-/load_project]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 454 | `tmp/cont-scan.log:504` | `tmp/cont-mutate.log:457` | `crates/daemon/src/project.rs:46 [defn-/items]` | `delete !` | `KILLED` | 真缺口已杀 |
| 455 | `tmp/cont-scan.log:505` | `tmp/cont-mutate.log:458` | `crates/daemon/src/project.rs:74 [defn-/items]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 456 | `tmp/cont-scan.log:506` | `tmp/cont-mutate.log:459` | `crates/daemon/src/project.rs:118 [defn-/list_measurements]` | `false -> true` | `UNCOVERED` | 待拆 |
| 457 | `tmp/cont-scan.log:507` | `tmp/cont-mutate.log:460` | `crates/daemon/src/project.rs:124 [defn-/list_characteristics]` | `true -> false` | `UNCOVERED` | 待拆 |
| 458 | `tmp/cont-scan.log:508` | `tmp/cont-mutate.log:461` | `crates/daemon/src/project.rs:136 [defn-/project_fault]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 459 | `tmp/cont-scan.log:510` | `tmp/cont-mutate.log:462` | `crates/daemon/src/quirk.rs:70 [defn-/quirk_fault]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 460 | `tmp/cont-scan.log:513` | `tmp/cont-mutate.log:463` | `crates/daemon/src/service.rs:139 [defn/idle]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 461 | `tmp/cont-scan.log:514` | `tmp/cont-mutate.log:464` | `crates/daemon/src/service.rs:141 [defn/idle]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 462 | `tmp/cont-scan.log:515` | `tmp/cont-mutate.log:465` | `crates/daemon/src/service.rs:175 [defn/with_capture]` | `false -> true` | `SURVIVED` | 待拆 |
| 463 | `tmp/cont-scan.log:516` | `tmp/cont-mutate.log:466` | `crates/daemon/src/service.rs:177 [defn/with_capture]` | `false -> true` | `SURVIVED` | 待拆 |
| 464 | `tmp/cont-scan.log:517` | `tmp/cont-mutate.log:467` | `crates/daemon/src/service.rs:215 [defn/record_fault]` | `>= -> >` | `SURVIVED` | 待拆 |
| 465 | `tmp/cont-scan.log:518` | `tmp/cont-mutate.log:468` | `crates/daemon/src/service.rs:216 [defn/record_fault]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 466 | `tmp/cont-scan.log:519` | `tmp/cont-mutate.log:469` | `crates/daemon/src/service.rs:304 [defn-/probe_channel]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 467 | `tmp/cont-scan.log:520` | `tmp/cont-mutate.log:470` | `crates/daemon/src/service.rs:376 [defn-/health]` | `true -> false` | `UNCOVERED` | 待拆 |
| 468 | `tmp/cont-scan.log:521` | `tmp/cont-mutate.log:471` | `crates/daemon/src/service.rs:396 [defn-/list_variables]` | `false -> true` | `UNCOVERED` | 待拆 |
| 469 | `tmp/cont-scan.log:522` | `tmp/cont-mutate.log:472` | `crates/daemon/src/service.rs:471 [defn-/open_recording]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 470 | `tmp/cont-scan.log:523` | `tmp/cont-mutate.log:473` | `crates/daemon/src/service.rs:539 [defn-/write_memory]` | `delete !` | `KILLED` | 真缺口已杀 |
| 471 | `tmp/cont-scan.log:524` | `tmp/cont-mutate.log:474` | `crates/daemon/src/service.rs:549 [defn-/write_memory]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 472 | `tmp/cont-scan.log:525` | `tmp/cont-mutate.log:475` | `crates/daemon/src/service.rs:609 [defn-/diff_pages]` | `delete !` | `UNCOVERED` | 待拆 |
| 473 | `tmp/cont-scan.log:526` | `tmp/cont-mutate.log:476` | `crates/daemon/src/service.rs:718 [defn-/parse_hex_bytes]` | `delete !` | `KILLED` | 真缺口已杀 |
| 474 | `tmp/cont-scan.log:527` | `tmp/cont-mutate.log:477` | `crates/daemon/src/service.rs:776 [defn-/resolve_target]` | `delete !` | `KILLED` | 真缺口已杀 |
| 475 | `tmp/cont-scan.log:528` | `tmp/cont-mutate.log:478` | `crates/daemon/src/service.rs:848 [defn-/now_us]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 476 | `tmp/cont-scan.log:529` | `tmp/cont-mutate.log:479` | `crates/daemon/src/service.rs:854 [defn-/write_response]` | `true -> false` | `SURVIVED` | 待拆 |
| 477 | `tmp/cont-scan.log:530` | `tmp/cont-mutate.log:480` | `crates/daemon/src/service.rs:856 [defn-/write_response]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 478 | `tmp/cont-scan.log:531` | `tmp/cont-mutate.log:481` | `crates/daemon/src/service.rs:881 [defn-/write_batch]` | `\|\| -> &&` | `UNCOVERED` | 待拆 |
| 479 | `tmp/cont-scan.log:532` | `tmp/cont-mutate.log:482` | `crates/daemon/src/service.rs:881 [defn-/write_batch]` | `> -> >=` | `UNCOVERED` | 待拆 |
| 480 | `tmp/cont-scan.log:533` | `tmp/cont-mutate.log:483` | `crates/daemon/src/service.rs:888 [defn-/write_batch]` | `delete !` | `KILLED` | 真缺口已杀 |
| 481 | `tmp/cont-scan.log:534` | `tmp/cont-mutate.log:484` | `crates/daemon/src/service.rs:909 [defn-/write_batch]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 482 | `tmp/cont-scan.log:535` | `tmp/cont-mutate.log:485` | `crates/daemon/src/service.rs:910 [defn-/write_batch]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 483 | `tmp/cont-scan.log:536` | `tmp/cont-mutate.log:486` | `crates/daemon/src/service.rs:910 [defn-/write_batch]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 484 | `tmp/cont-scan.log:537` | `tmp/cont-mutate.log:487` | `crates/daemon/src/service.rs:911 [defn-/write_batch]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 485 | `tmp/cont-scan.log:538` | `tmp/cont-mutate.log:488` | `crates/daemon/src/service.rs:911 [defn-/write_batch]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 486 | `tmp/cont-scan.log:539` | `tmp/cont-mutate.log:489` | `crates/daemon/src/service.rs:912 [defn-/write_batch]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 487 | `tmp/cont-scan.log:540` | `tmp/cont-mutate.log:490` | `crates/daemon/src/service.rs:912 [defn-/write_batch]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 488 | `tmp/cont-scan.log:541` | `tmp/cont-mutate.log:491` | `crates/daemon/src/service.rs:921 [defn-/write_batch]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 489 | `tmp/cont-scan.log:542` | `tmp/cont-mutate.log:492` | `crates/daemon/src/service.rs:921 [defn-/write_batch]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 490 | `tmp/cont-scan.log:543` | `tmp/cont-mutate.log:493` | `crates/daemon/src/service.rs:921 [defn-/write_batch]` | `!= -> ==` | `SURVIVED` | 待拆 |
| 491 | `tmp/cont-scan.log:544` | `tmp/cont-mutate.log:494` | `crates/daemon/src/service.rs:921 [defn-/write_batch]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 492 | `tmp/cont-scan.log:545` | `tmp/cont-mutate.log:495` | `crates/daemon/src/service.rs:921 [defn-/write_batch]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 493 | `tmp/cont-scan.log:546` | `tmp/cont-mutate.log:496` | `crates/daemon/src/service.rs:921 [defn-/write_batch]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 494 | `tmp/cont-scan.log:547` | `tmp/cont-mutate.log:497` | `crates/daemon/src/service.rs:931 [defn-/write_batch]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 495 | `tmp/cont-scan.log:549` | `tmp/cont-mutate.log:498` | `crates/daemon/src/telemetry.rs:29 [defn-/new]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 496 | `tmp/cont-scan.log:550` | `tmp/cont-mutate.log:499` | `crates/daemon/src/telemetry.rs:30 [defn-/new]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 497 | `tmp/cont-scan.log:551` | `tmp/cont-mutate.log:500` | `crates/daemon/src/telemetry.rs:30 [defn-/new]` | `delete !` | `KILLED` | 真缺口已杀 |
| 498 | `tmp/cont-scan.log:552` | `tmp/cont-mutate.log:501` | `crates/daemon/src/telemetry.rs:31 [defn-/new]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 499 | `tmp/cont-scan.log:553` | `tmp/cont-mutate.log:502` | `crates/daemon/src/telemetry.rs:31 [defn-/new]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 500 | `tmp/cont-scan.log:554` | `tmp/cont-mutate.log:503` | `crates/daemon/src/telemetry.rs:32 [defn-/new]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 501 | `tmp/cont-scan.log:555` | `tmp/cont-mutate.log:504` | `crates/daemon/src/telemetry.rs:32 [defn-/new]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 502 | `tmp/cont-scan.log:556` | `tmp/cont-mutate.log:505` | `crates/daemon/src/telemetry.rs:38 [defn-/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 503 | `tmp/cont-scan.log:557` | `tmp/cont-mutate.log:506` | `crates/daemon/src/telemetry.rs:57 [defn-/decode]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 504 | `tmp/cont-scan.log:558` | `tmp/cont-mutate.log:507` | `crates/daemon/src/telemetry.rs:65 [defn-/decode]` | `&& -> \|\|` | `SURVIVED` | 待拆 |
| 505 | `tmp/cont-scan.log:559` | `tmp/cont-mutate.log:508` | `crates/daemon/src/telemetry.rs:83 [defn-/stream_values]` | `delete !` | `UNCOVERED` | 待拆 |
| 506 | `tmp/cont-scan.log:560` | `tmp/cont-mutate.log:509` | `crates/daemon/src/telemetry.rs:93 [defn-/stream_values]` | `delete !` | `UNCOVERED` | 待拆 |
| 507 | `tmp/cont-scan.log:561` | `tmp/cont-mutate.log:510` | `crates/daemon/src/telemetry.rs:106 [defn-/stream_values]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 508 | `tmp/cont-scan.log:562` | `tmp/cont-mutate.log:511` | `crates/daemon/src/telemetry.rs:107 [defn-/stream_values]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 509 | `tmp/cont-scan.log:563` | `tmp/cont-mutate.log:512` | `crates/daemon/src/telemetry.rs:128 [defn-/stream_values]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 510 | `tmp/cont-scan.log:565` | `tmp/shell-repeat.log:1247` | `crates/desktop-shell/src/launch.rs:51 [defn-/drop_reserved]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 511 | `tmp/cont-scan.log:566` | `tmp/shell-repeat.log:1248` | `crates/desktop-shell/src/launch.rs:54 [defn-/drop_reserved]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 512 | `tmp/cont-scan.log:567` | `tmp/shell-repeat.log:1249` | `crates/desktop-shell/src/launch.rs:60 [defn-/drop_reserved]` | `delete !` | `KILLED` | 真缺口已杀 |
| 513 | `tmp/cont-scan.log:568` | `tmp/shell-repeat.log:1250` | `crates/desktop-shell/src/launch.rs:80 [defn-/spawn]` | `true -> false` | `SURVIVED` | 待拆 |
| 514 | `tmp/cont-scan.log:569` | `tmp/shell-repeat.log:1251` | `crates/desktop-shell/src/launch.rs:81 [defn-/spawn]` | `true -> false` | `SURVIVED` | 待拆 |
| 515 | `tmp/cont-scan.log:572` | `tmp/shell-repeat.log:1252` | `crates/desktop-shell/src/paths.rs:28 [defn-/find_daemon_named]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 516 | `tmp/cont-scan.log:573` | `tmp/shell-repeat.log:1253` | `crates/desktop-shell/src/paths.rs:34 [defn-/find_daemon_named]` | `< -> <=` | `SURVIVED` | 待拆 |
| 517 | `tmp/cont-scan.log:574` | `tmp/shell-repeat.log:1254` | `crates/desktop-shell/src/paths.rs:44 [defn-/find_daemon_named]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 518 | `tmp/cont-scan.log:575` | `tmp/shell-repeat.log:1255` | `crates/desktop-shell/src/paths.rs:65 [defn/find_ui_dir]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 519 | `tmp/cont-scan.log:576` | `tmp/shell-repeat.log:1256` | `crates/desktop-shell/src/paths.rs:67 [defn/find_ui_dir]` | `> -> >=` | `SURVIVED` | 待拆 |
| 520 | `tmp/cont-scan.log:577` | `tmp/shell-repeat.log:1257` | `crates/desktop-shell/src/paths.rs:76 [defn/find_ui_dir]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 521 | `tmp/cont-scan.log:579` | `tmp/shell-repeat.log:1258` | `crates/desktop-shell/src/supervisor.rs:98 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 522 | `tmp/cont-scan.log:580` | `tmp/shell-repeat.log:1259` | `crates/desktop-shell/src/supervisor.rs:100 [defn/new]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 523 | `tmp/cont-scan.log:581` | `tmp/shell-repeat.log:1260` | `crates/desktop-shell/src/supervisor.rs:135 [defn/tick]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 524 | `tmp/cont-scan.log:582` | `tmp/shell-repeat.log:1261` | `crates/desktop-shell/src/supervisor.rs:135 [defn/tick]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 525 | `tmp/cont-scan.log:583` | `tmp/shell-repeat.log:1262` | `crates/desktop-shell/src/supervisor.rs:141 [defn/tick]` | `< -> <=` | `SURVIVED` | 待拆 |
| 526 | `tmp/cont-scan.log:584` | `tmp/shell-repeat.log:1263` | `crates/desktop-shell/src/supervisor.rs:164 [defn/stop]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 527 | `tmp/cont-scan.log:585` | `tmp/shell-repeat.log:1264` | `crates/desktop-shell/src/supervisor.rs:183 [defn-/note_crash]` | `>= -> >` | `KILLED` | 真缺口已杀 |
| 528 | `tmp/cont-scan.log:586` | `tmp/shell-repeat.log:1265` | `crates/desktop-shell/src/supervisor.rs:187 [defn-/note_crash]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 529 | `tmp/cont-scan.log:587` | `tmp/shell-repeat.log:1266` | `crates/desktop-shell/src/supervisor.rs:188 [defn-/note_crash]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 530 | `tmp/cont-scan.log:588` | `tmp/shell-repeat.log:1267` | `crates/desktop-shell/src/supervisor.rs:202 [defn/free_port]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 531 | `tmp/cont-scan.log:589` | `tmp/shell-repeat.log:1268` | `crates/desktop-shell/src/supervisor.rs:204 [defn/free_port]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 532 | `tmp/cont-scan.log:590` | `tmp/shell-repeat.log:1269` | `crates/desktop-shell/src/supervisor.rs:230 [defn-/healthz_once]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 533 | `tmp/cont-scan.log:591` | `tmp/shell-repeat.log:1270` | `crates/desktop-shell/src/supervisor.rs:231 [defn-/healthz_once]` | `false -> true` | `UNCOVERED` | 待拆 |
| 534 | `tmp/cont-scan.log:592` | `tmp/shell-repeat.log:1271` | `crates/desktop-shell/src/supervisor.rs:237 [defn-/healthz_once]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 535 | `tmp/cont-scan.log:593` | `tmp/shell-repeat.log:1272` | `crates/desktop-shell/src/supervisor.rs:237 [defn-/healthz_once]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 536 | `tmp/cont-scan.log:594` | `tmp/shell-repeat.log:1273` | `crates/desktop-shell/src/supervisor.rs:238 [defn-/healthz_once]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 537 | `tmp/cont-scan.log:595` | `tmp/shell-repeat.log:1274` | `crates/desktop-shell/src/supervisor.rs:239 [defn-/healthz_once]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 538 | `tmp/cont-scan.log:596` | `tmp/shell-repeat.log:1275` | `crates/desktop-shell/src/supervisor.rs:239 [defn-/healthz_once]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 539 | `tmp/cont-scan.log:597` | `tmp/shell-repeat.log:1276` | `crates/desktop-shell/src/supervisor.rs:244 [defn/wait_healthy]` | `+ -> -` | `SURVIVED` | 待拆 |
| 540 | `tmp/cont-scan.log:598` | `tmp/shell-repeat.log:1277` | `crates/desktop-shell/src/supervisor.rs:248 [defn/wait_healthy]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 541 | `tmp/cont-scan.log:599` | `tmp/shell-repeat.log:1278` | `crates/desktop-shell/src/supervisor.rs:249 [defn/wait_healthy]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 542 | `tmp/cont-scan.log:600` | `tmp/shell-repeat.log:1279` | `crates/desktop-shell/src/supervisor.rs:252 [defn/wait_healthy]` | `>= -> >` | `SURVIVED` | 待拆 |
| 543 | `tmp/cont-scan.log:602` | `tmp/cont-mutate.log:576` | `crates/desktop-source/src/editor.rs:145 [defn-/read]` | `> -> >=` | `SURVIVED` | 待拆 |
| 544 | `tmp/cont-scan.log:603` | `tmp/cont-mutate.log:577` | `crates/desktop-source/src/editor.rs:164 [defn-/read]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 545 | `tmp/cont-scan.log:604` | `tmp/cont-mutate.log:578` | `crates/desktop-source/src/editor.rs:193 [defn-/commit]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 546 | `tmp/cont-scan.log:605` | `tmp/cont-mutate.log:579` | `crates/desktop-source/src/editor.rs:230 [defn-/signed]` | `true -> false` | `SURVIVED` | 待拆 |
| 547 | `tmp/cont-scan.log:606` | `tmp/cont-mutate.log:580` | `crates/desktop-source/src/editor.rs:243 [defn-/parse_symbols]` | `delete !` | `KILLED` | 真缺口已杀 |
| 548 | `tmp/cont-scan.log:607` | `tmp/cont-mutate.log:581` | `crates/desktop-source/src/editor.rs:265 [defn-/parse_commit]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 549 | `tmp/cont-scan.log:608` | `tmp/cont-mutate.log:582` | `crates/desktop-source/src/editor.rs:265 [defn-/parse_commit]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 550 | `tmp/cont-scan.log:609` | `tmp/cont-mutate.log:583` | `crates/desktop-source/src/editor.rs:273 [defn-/parse_commit]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 551 | `tmp/cont-scan.log:610` | `tmp/cont-mutate.log:584` | `crates/desktop-source/src/editor.rs:276 [defn-/parse_commit]` | `delete !` | `KILLED` | 真缺口已杀 |
| 552 | `tmp/cont-scan.log:611` | `tmp/cont-mutate.log:585` | `crates/desktop-source/src/editor.rs:288 [defn-/parse_commit]` | `delete !` | `KILLED` | 真缺口已杀 |
| 553 | `tmp/cont-scan.log:612` | `tmp/cont-mutate.log:586` | `crates/desktop-source/src/editor.rs:294 [defn-/parse_commit]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 554 | `tmp/cont-scan.log:613` | `tmp/cont-mutate.log:587` | `crates/desktop-source/src/editor.rs:301 [defn-/parse_commit]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 555 | `tmp/cont-scan.log:616` | `tmp/cont-mutate.log:588` | `crates/desktop-source/src/settings.rs:103 [defn-/run]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 556 | `tmp/cont-scan.log:617` | `tmp/cont-mutate.log:589` | `crates/desktop-source/src/settings.rs:103 [defn-/run]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 557 | `tmp/cont-scan.log:618` | `tmp/cont-mutate.log:590` | `crates/desktop-source/src/settings.rs:103 [defn-/run]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 558 | `tmp/cont-scan.log:619` | `tmp/cont-mutate.log:591` | `crates/desktop-source/src/settings.rs:158 [defn/description]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 559 | `tmp/cont-scan.log:620` | `tmp/cont-mutate.log:592` | `crates/desktop-source/src/settings.rs:159 [defn/description]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 560 | `tmp/cont-scan.log:621` | `tmp/cont-mutate.log:593` | `crates/desktop-source/src/settings.rs:159 [defn/description]` | `delete -` | `KILLED` | 真缺口已杀 |
| 561 | `tmp/cont-scan.log:622` | `tmp/cont-mutate.log:594` | `crates/desktop-source/src/settings.rs:174 [defn-/description_matches_only_exact_values]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 562 | `tmp/cont-scan.log:624` | `tmp/cont-mutate.log:595` | `crates/diag/src/blackbox.rs:71 [defn/new]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 563 | `tmp/cont-scan.log:625` | `tmp/cont-mutate.log:596` | `crates/diag/src/blackbox.rs:76 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 564 | `tmp/cont-scan.log:626` | `tmp/cont-mutate.log:597` | `crates/diag/src/blackbox.rs:113 [defn-/push]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 565 | `tmp/cont-scan.log:627` | `tmp/cont-mutate.log:598` | `crates/diag/src/blackbox.rs:114 [defn-/push]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 566 | `tmp/cont-scan.log:628` | `tmp/cont-mutate.log:599` | `crates/diag/src/blackbox.rs:144 [defn/is_empty]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 567 | `tmp/cont-scan.log:629` | `tmp/cont-mutate.log:600` | `crates/diag/src/blackbox.rs:144 [defn/is_empty]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 568 | `tmp/cont-scan.log:630` | `tmp/cont-mutate.log:601` | `crates/diag/src/blackbox.rs:176 [defn-/unix_ms]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 569 | `tmp/cont-scan.log:631` | `tmp/cont-mutate.log:602` | `crates/diag/src/blackbox.rs:180 [defn-/hex]` | `* -> /` | `SURVIVED` | 待拆 |
| 570 | `tmp/cont-scan.log:632` | `tmp/cont-mutate.log:603` | `crates/diag/src/blackbox.rs:182 [defn-/hex]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 571 | `tmp/cont-scan.log:633` | `tmp/cont-mutate.log:604` | `crates/diag/src/blackbox.rs:182 [defn-/hex]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 572 | `tmp/cont-scan.log:635` | `tmp/cont-mutate.log:605` | `crates/diag/src/fault.rs:41 [defn/code_base]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 573 | `tmp/cont-scan.log:636` | `tmp/cont-mutate.log:606` | `crates/diag/src/fault.rs:46 [defn/exit_base]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 574 | `tmp/cont-scan.log:637` | `tmp/cont-mutate.log:607` | `crates/diag/src/fault.rs:62 [defn/new]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 575 | `tmp/cont-scan.log:638` | `tmp/cont-mutate.log:608` | `crates/diag/src/fault.rs:62 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 576 | `tmp/cont-scan.log:639` | `tmp/cont-mutate.log:609` | `crates/diag/src/fault.rs:62 [defn/new]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 577 | `tmp/cont-scan.log:640` | `tmp/cont-mutate.log:610` | `crates/diag/src/fault.rs:62 [defn/new]` | `> -> >=` | `SURVIVED` | 待拆 |
| 578 | `tmp/cont-scan.log:641` | `tmp/cont-mutate.log:611` | `crates/diag/src/fault.rs:65 [defn/new]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 579 | `tmp/cont-scan.log:642` | `tmp/cont-mutate.log:612` | `crates/diag/src/fault.rs:85 [defn/get]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 580 | `tmp/cont-scan.log:643` | `tmp/cont-mutate.log:613` | `crates/diag/src/fault.rs:90 [defn/domain]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 581 | `tmp/cont-scan.log:644` | `tmp/cont-mutate.log:614` | `crates/diag/src/fault.rs:90 [defn/domain]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 582 | `tmp/cont-scan.log:645` | `tmp/cont-mutate.log:615` | `crates/diag/src/fault.rs:91 [defn/domain]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 583 | `tmp/cont-scan.log:646` | `tmp/cont-mutate.log:616` | `crates/diag/src/fault.rs:102 [defn-/fmt]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 584 | `tmp/cont-scan.log:649` | `tmp/cont-mutate.log:617` | `crates/diag/src/log.rs:41 [defn/init]` | `false -> true` | `SURVIVED` | 待拆 |
| 585 | `tmp/cont-scan.log:650` | `tmp/cont-mutate.log:618` | `crates/diag/src/log.rs:49 [defn/init]` | `true -> false` | `SURVIVED` | 待拆 |
| 586 | `tmp/cont-scan.log:651` | `tmp/cont-mutate.log:619` | `crates/diag/src/log.rs:66 [defn/trace_frame]` | `delete !` | `SURVIVED` | 待拆 |
| 587 | `tmp/cont-scan.log:652` | `tmp/cont-mutate.log:620` | `crates/diag/src/log.rs:96 [defn-/fmt]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 588 | `tmp/cont-scan.log:653` | `tmp/cont-mutate.log:621` | `crates/diag/src/log.rs:97 [defn-/fmt]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 589 | `tmp/cont-scan.log:654` | `tmp/cont-mutate.log:622` | `crates/diag/src/log.rs:97 [defn-/fmt]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 590 | `tmp/cont-scan.log:656` | `tmp/cont-mutate.log:623` | `crates/diag/src/metrics.rs:44 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 591 | `tmp/cont-scan.log:657` | `tmp/cont-mutate.log:624` | `crates/diag/src/metrics.rs:45 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 592 | `tmp/cont-scan.log:658` | `tmp/cont-mutate.log:625` | `crates/diag/src/metrics.rs:46 [defn/new]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 593 | `tmp/cont-scan.log:659` | `tmp/cont-mutate.log:626` | `crates/diag/src/metrics.rs:54 [defn/record_daq_frames]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 594 | `tmp/cont-scan.log:660` | `tmp/cont-mutate.log:627` | `crates/diag/src/metrics.rs:54 [defn/record_daq_frames]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 595 | `tmp/cont-scan.log:661` | `tmp/cont-mutate.log:628` | `crates/diag/src/metrics.rs:64 [defn/record_dropped_frames]` | `> -> >=` | `SURVIVED` | 待拆 |
| 596 | `tmp/cont-scan.log:662` | `tmp/cont-mutate.log:629` | `crates/diag/src/metrics.rs:64 [defn/record_dropped_frames]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 597 | `tmp/cont-scan.log:663` | `tmp/cont-mutate.log:630` | `crates/diag/src/metrics.rs:76 [defn/record_command_latency]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 598 | `tmp/cont-scan.log:664` | `tmp/cont-mutate.log:631` | `crates/diag/src/metrics.rs:157 [defn-/add]` | `== -> !=` | `SURVIVED` | 待拆 |
| 599 | `tmp/cont-scan.log:665` | `tmp/cont-mutate.log:632` | `crates/diag/src/metrics.rs:159 [defn-/add]` | `== -> !=` | `SURVIVED` | 待拆 |
| 600 | `tmp/cont-scan.log:666` | `tmp/cont-mutate.log:633` | `crates/diag/src/metrics.rs:172 [defn-/rate]` | `< -> <=` | `SURVIVED` | 待拆 |
| 601 | `tmp/cont-scan.log:667` | `tmp/cont-mutate.log:634` | `crates/diag/src/metrics.rs:180 [defn-/rate]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 602 | `tmp/cont-scan.log:668` | `tmp/cont-mutate.log:635` | `crates/diag/src/metrics.rs:181 [defn-/rate]` | `/ -> *` | `SURVIVED` | 待拆 |
| 603 | `tmp/cont-scan.log:669` | `tmp/cont-mutate.log:636` | `crates/diag/src/metrics.rs:188 [defn-/percentile]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 604 | `tmp/cont-scan.log:670` | `tmp/cont-mutate.log:637` | `crates/diag/src/metrics.rs:190 [defn-/percentile]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 605 | `tmp/cont-scan.log:671` | `tmp/cont-mutate.log:638` | `crates/diag/src/metrics.rs:190 [defn-/percentile]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 606 | `tmp/cont-scan.log:672` | `tmp/cont-mutate.log:639` | `crates/diag/src/metrics.rs:191 [defn-/percentile]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 607 | `tmp/cont-scan.log:673` | `tmp/cont-mutate.log:640` | `crates/diag/src/metrics.rs:191 [defn-/percentile]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 608 | `tmp/cont-scan.log:674` | `tmp/cont-mutate.log:641` | `crates/diag/src/metrics.rs:198 [defn-/unix_secs]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 609 | `tmp/cont-scan.log:675` | `tmp/cont-mutate.log:642` | `crates/diag/src/metrics.rs:205 [defn-/rust_resident_bytes]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 610 | `tmp/cont-scan.log:676` | `tmp/cont-mutate.log:643` | `crates/diag/src/metrics.rs:212 [defn-/rust_resident_bytes]` | `* -> /` | `SURVIVED` | 待拆 |
| 611 | `tmp/cont-scan.log:677` | `tmp/cont-mutate.log:644` | `crates/diag/src/metrics.rs:213 [defn-/rust_resident_bytes]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 612 | `tmp/cont-scan.log:678` | `tmp/cont-mutate.log:645` | `crates/diag/src/metrics.rs:218 [defn-/rust_resident_bytes]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 613 | `tmp/cont-scan.log:680` | `tmp/cont-mutate.log:646` | `crates/format-a2l/src/convert.rs:77 [defn-/claim]` | `false -> true` | `SURVIVED` | 待拆 |
| 614 | `tmp/cont-scan.log:681` | `tmp/cont-mutate.log:647` | `crates/format-a2l/src/convert.rs:81 [defn-/claim]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 615 | `tmp/cont-scan.log:682` | `tmp/cont-mutate.log:648` | `crates/format-a2l/src/convert.rs:110 [defn-/axis_pts_to_axis]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 616 | `tmp/cont-scan.log:683` | `tmp/cont-mutate.log:649` | `crates/format-a2l/src/convert.rs:110 [defn-/axis_pts_to_axis]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 617 | `tmp/cont-scan.log:684` | `tmp/cont-mutate.log:650` | `crates/format-a2l/src/convert.rs:218 [defn-/characteristic_to_value]` | `delete !` | `KILLED` | 真缺口已杀 |
| 618 | `tmp/cont-scan.log:685` | `tmp/cont-mutate.log:651` | `crates/format-a2l/src/convert.rs:237 [defn-/register_value]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 619 | `tmp/cont-scan.log:686` | `tmp/cont-mutate.log:652` | `crates/format-a2l/src/convert.rs:316 [defn-/axis_of_descr]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 620 | `tmp/cont-scan.log:687` | `tmp/cont-mutate.log:653` | `crates/format-a2l/src/convert.rs:320 [defn-/axis_of_descr]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 621 | `tmp/cont-scan.log:688` | `tmp/cont-mutate.log:654` | `crates/format-a2l/src/convert.rs:325 [defn-/axis_of_descr]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 622 | `tmp/cont-scan.log:689` | `tmp/cont-mutate.log:655` | `crates/format-a2l/src/convert.rs:330 [defn-/axis_of_descr]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 623 | `tmp/cont-scan.log:690` | `tmp/cont-mutate.log:656` | `crates/format-a2l/src/convert.rs:449 [defn-/semantics_of]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 624 | `tmp/cont-scan.log:693` | `tmp/cont-mutate.log:657` | `crates/format-a2l/src/layout.rs:72 [defn-/elem_of_deposit]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 625 | `tmp/cont-scan.log:695` | `tmp/cont-mutate.log:658` | `crates/format-a2l/src/lib.rs:78 [defn/load_str]` | `false -> true` | `SURVIVED` | 待拆 |
| 626 | `tmp/cont-scan.log:696` | `tmp/cont-mutate.log:659` | `crates/format-a2l/src/lib.rs:107 [defn-/select_module]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 627 | `tmp/cont-scan.log:698` | `tmp/cont-mutate.log:660` | `crates/format-a2l/src/project.rs:145 [defn-/extract]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 628 | `tmp/cont-scan.log:699` | `tmp/cont-mutate.log:661` | `crates/format-a2l/src/project.rs:169 [defn-/object_metadata]` | `delete !` | `KILLED` | 真缺口已杀 |
| 629 | `tmp/cont-scan.log:700` | `tmp/cont-mutate.log:662` | `crates/format-a2l/src/project.rs:176 [defn-/alias_of]` | `delete !` | `KILLED` | 真缺口已杀 |
| 630 | `tmp/cont-scan.log:701` | `tmp/cont-mutate.log:663` | `crates/format-a2l/src/project.rs:179 [defn-/alias_of]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 631 | `tmp/cont-scan.log:702` | `tmp/cont-mutate.log:664` | `crates/format-a2l/src/project.rs:179 [defn-/alias_of]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 632 | `tmp/cont-scan.log:703` | `tmp/cont-mutate.log:665` | `crates/format-a2l/src/project.rs:179 [defn-/alias_of]` | `delete !` | `SURVIVED` | 待拆 |
| 633 | `tmp/cont-scan.log:704` | `tmp/cont-mutate.log:666` | `crates/format-a2l/src/project.rs:183 [defn-/conversion_name]` | `delete !` | `KILLED` | 真缺口已杀 |
| 634 | `tmp/cont-scan.log:705` | `tmp/cont-mutate.log:667` | `crates/format-a2l/src/project.rs:183 [defn-/conversion_name]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 635 | `tmp/cont-scan.log:706` | `tmp/cont-mutate.log:668` | `crates/format-a2l/src/project.rs:183 [defn-/conversion_name]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 636 | `tmp/cont-scan.log:707` | `tmp/cont-mutate.log:669` | `crates/format-a2l/src/project.rs:187 [defn-/unit_of]` | `delete !` | `KILLED` | 真缺口已杀 |
| 637 | `tmp/cont-scan.log:708` | `tmp/cont-mutate.log:670` | `crates/format-a2l/src/project.rs:191 [defn-/unit_of]` | `delete !` | `KILLED` | 真缺口已杀 |
| 638 | `tmp/cont-scan.log:709` | `tmp/cont-mutate.log:671` | `crates/format-a2l/src/project.rs:196 [defn-/unit_of]` | `delete !` | `KILLED` | 真缺口已杀 |
| 639 | `tmp/cont-scan.log:710` | `tmp/cont-mutate.log:672` | `crates/format-a2l/src/project.rs:200 [defn-/unit_of]` | `delete !` | `UNCOVERED` | 待拆 |
| 640 | `tmp/cont-scan.log:711` | `tmp/cont-mutate.log:673` | `crates/format-a2l/src/project.rs:213 [defn-/characteristic_axis_names]` | `delete !` | `KILLED` | 真缺口已杀 |
| 641 | `tmp/cont-scan.log:712` | `tmp/cont-mutate.log:674` | `crates/format-a2l/src/project.rs:277 [defn-/integral_i64]` | `delete !` | `KILLED` | 真缺口已杀 |
| 642 | `tmp/cont-scan.log:713` | `tmp/cont-mutate.log:675` | `crates/format-a2l/src/project.rs:277 [defn-/integral_i64]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 643 | `tmp/cont-scan.log:714` | `tmp/cont-mutate.log:676` | `crates/format-a2l/src/project.rs:277 [defn-/integral_i64]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 644 | `tmp/cont-scan.log:715` | `tmp/cont-mutate.log:677` | `crates/format-a2l/src/project.rs:281 [defn-/integral_i64]` | `delete -` | `KILLED` | 真缺口已杀 |
| 645 | `tmp/cont-scan.log:716` | `tmp/cont-mutate.log:678` | `crates/format-a2l/src/project.rs:282 [defn-/integral_i64]` | `delete !` | `KILLED` | 真缺口已杀 |
| 646 | `tmp/cont-scan.log:718` | `tmp/cont-mutate.log:679` | `crates/format-a2l/src/writer.rs:60 [defn-/write]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 647 | `tmp/cont-scan.log:719` | `tmp/cont-mutate.log:680` | `crates/format-a2l/src/writer.rs:83 [defn-/is_bound]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 648 | `tmp/cont-scan.log:720` | `tmp/cont-mutate.log:681` | `crates/format-a2l/src/writer.rs:84 [defn-/is_bound]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 649 | `tmp/cont-scan.log:721` | `tmp/cont-mutate.log:682` | `crates/format-a2l/src/writer.rs:87 [defn-/is_bound]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 650 | `tmp/cont-scan.log:722` | `tmp/cont-mutate.log:683` | `crates/format-a2l/src/writer.rs:106 [defn-/write_compu_methods]` | `delete !` | `KILLED` | 真缺口已杀 |
| 651 | `tmp/cont-scan.log:723` | `tmp/cont-mutate.log:684` | `crates/format-a2l/src/writer.rs:111 [defn-/write_compu_methods]` | `delete !` | `KILLED` | 真缺口已杀 |
| 652 | `tmp/cont-scan.log:724` | `tmp/cont-mutate.log:685` | `crates/format-a2l/src/writer.rs:201 [defn-/write_bound_value]` | `> -> >=` | `SURVIVED` | 待拆 |
| 653 | `tmp/cont-scan.log:725` | `tmp/cont-mutate.log:686` | `crates/format-a2l/src/writer.rs:201 [defn-/write_bound_value]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 654 | `tmp/cont-scan.log:726` | `tmp/cont-mutate.log:687` | `crates/format-a2l/src/writer.rs:272 [defn-/write_loose_variable]` | `delete !` | `KILLED` | 真缺口已杀 |
| 655 | `tmp/cont-scan.log:727` | `tmp/cont-mutate.log:688` | `crates/format-a2l/src/writer.rs:303 [defn-/limits_of]` | `delete -` | `KILLED` | 真缺口已杀 |
| 656 | `tmp/cont-scan.log:728` | `tmp/cont-mutate.log:689` | `crates/format-a2l/src/writer.rs:308 [defn-/needs_compu_method]` | `delete !` | `KILLED` | 真缺口已杀 |
| 657 | `tmp/cont-scan.log:729` | `tmp/cont-mutate.log:690` | `crates/format-a2l/src/writer.rs:309 [defn-/needs_compu_method]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 658 | `tmp/cont-scan.log:730` | `tmp/cont-mutate.log:691` | `crates/format-a2l/src/writer.rs:309 [defn-/needs_compu_method]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 659 | `tmp/cont-scan.log:732` | `tmp/cont-mutate.log:692` | `crates/format-cdf/src/assign.rs:35 [defn/is_complete]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 660 | `tmp/cont-scan.log:733` | `tmp/cont-mutate.log:693` | `crates/format-cdf/src/assign.rs:60 [defn-/assign]` | `delete !` | `KILLED` | 真缺口已杀 |
| 661 | `tmp/cont-scan.log:736` | `tmp/cont-mutate.log:694` | `crates/format-cdf/src/lib.rs:258 [defn/shape_matches]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 662 | `tmp/cont-scan.log:737` | `tmp/cont-mutate.log:695` | `crates/format-cdf/src/lib.rs:259 [defn/shape_matches]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 663 | `tmp/cont-scan.log:738` | `tmp/cont-mutate.log:696` | `crates/format-cdf/src/lib.rs:283 [defn/by_path]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 664 | `tmp/cont-scan.log:739` | `tmp/cont-mutate.log:697` | `crates/format-cdf/src/lib.rs:365 [defn-/decode]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 665 | `tmp/cont-scan.log:740` | `tmp/cont-mutate.log:698` | `crates/format-cdf/src/lib.rs:366 [defn-/decode]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 666 | `tmp/cont-scan.log:742` | `tmp/cont-mutate.log:699` | `crates/format-cdf/src/parse.rs:77 [defn-/document]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 667 | `tmp/cont-scan.log:743` | `tmp/cont-mutate.log:700` | `crates/format-cdf/src/parse.rs:81 [defn-/document]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 668 | `tmp/cont-scan.log:744` | `tmp/cont-mutate.log:701` | `crates/format-cdf/src/parse.rs:86 [defn-/document]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 669 | `tmp/cont-scan.log:745` | `tmp/cont-mutate.log:702` | `crates/format-cdf/src/parse.rs:104 [defn-/document]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 670 | `tmp/cont-scan.log:746` | `tmp/cont-mutate.log:703` | `crates/format-cdf/src/parse.rs:108 [defn-/document]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 671 | `tmp/cont-scan.log:747` | `tmp/cont-mutate.log:704` | `crates/format-cdf/src/parse.rs:108 [defn-/document]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 672 | `tmp/cont-scan.log:748` | `tmp/cont-mutate.log:705` | `crates/format-cdf/src/parse.rs:128 [defn-/line]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 673 | `tmp/cont-scan.log:749` | `tmp/cont-mutate.log:706` | `crates/format-cdf/src/parse.rs:136 [defn-/check_children]` | `delete !` | `KILLED` | 真缺口已杀 |
| 674 | `tmp/cont-scan.log:750` | `tmp/cont-mutate.log:707` | `crates/format-cdf/src/parse.rs:218 [defn-/instance]` | `delete !` | `KILLED` | 真缺口已杀 |
| 675 | `tmp/cont-scan.log:751` | `tmp/cont-mutate.log:708` | `crates/format-cdf/src/parse.rs:218 [defn-/instance]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 676 | `tmp/cont-scan.log:752` | `tmp/cont-mutate.log:709` | `crates/format-cdf/src/parse.rs:218 [defn-/instance]` | `delete !` | `KILLED` | 真缺口已杀 |
| 677 | `tmp/cont-scan.log:753` | `tmp/cont-mutate.log:710` | `crates/format-cdf/src/parse.rs:266 [defn-/note_unparsed]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 678 | `tmp/cont-scan.log:754` | `tmp/cont-mutate.log:711` | `crates/format-cdf/src/parse.rs:303 [defn-/variant_value_cont]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 679 | `tmp/cont-scan.log:755` | `tmp/cont-mutate.log:712` | `crates/format-cdf/src/parse.rs:308 [defn-/variant_value_cont]` | `> -> >=` | `SURVIVED` | 待拆 |
| 680 | `tmp/cont-scan.log:756` | `tmp/cont-mutate.log:713` | `crates/format-cdf/src/parse.rs:308 [defn-/variant_value_cont]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 681 | `tmp/cont-scan.log:757` | `tmp/cont-mutate.log:714` | `crates/format-cdf/src/parse.rs:313 [defn-/variant_value_cont]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 682 | `tmp/cont-scan.log:758` | `tmp/cont-mutate.log:715` | `crates/format-cdf/src/parse.rs:334 [defn-/value_cont]` | `delete !` | `KILLED` | 真缺口已杀 |
| 683 | `tmp/cont-scan.log:759` | `tmp/cont-mutate.log:716` | `crates/format-cdf/src/parse.rs:344 [defn-/value_cont]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 684 | `tmp/cont-scan.log:760` | `tmp/cont-mutate.log:717` | `crates/format-cdf/src/parse.rs:344 [defn-/value_cont]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 685 | `tmp/cont-scan.log:761` | `tmp/cont-mutate.log:718` | `crates/format-cdf/src/parse.rs:365 [defn-/value_cont]` | `delete !` | `KILLED` | 真缺口已杀 |
| 686 | `tmp/cont-scan.log:762` | `tmp/cont-mutate.log:719` | `crates/format-cdf/src/parse.rs:368 [defn-/value_cont]` | `delete !` | `UNCOVERED` | 待拆 |
| 687 | `tmp/cont-scan.log:763` | `tmp/cont-mutate.log:720` | `crates/format-cdf/src/parse.rs:413 [defn-/values]` | `delete !` | `KILLED` | 真缺口已杀 |
| 688 | `tmp/cont-scan.log:764` | `tmp/cont-mutate.log:721` | `crates/format-cdf/src/parse.rs:453 [defn-/children]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 689 | `tmp/cont-scan.log:765` | `tmp/cont-mutate.log:722` | `crates/format-cdf/src/parse.rs:453 [defn-/children]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 690 | `tmp/cont-scan.log:768` | `tmp/cont-mutate.log:723` | `crates/format-dbc/src/parse.rs:25 [defn/message]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 691 | `tmp/cont-scan.log:769` | `tmp/cont-mutate.log:724` | `crates/format-dbc/src/parse.rs:25 [defn/message]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 692 | `tmp/cont-scan.log:770` | `tmp/cont-mutate.log:725` | `crates/format-dbc/src/parse.rs:26 [defn/message]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 693 | `tmp/cont-scan.log:771` | `tmp/cont-mutate.log:726` | `crates/format-dbc/src/parse.rs:28 [defn/message]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 694 | `tmp/cont-scan.log:772` | `tmp/cont-mutate.log:727` | `crates/format-dbc/src/parse.rs:29 [defn/message]` | `true -> false` | `SURVIVED` | 待拆 |
| 695 | `tmp/cont-scan.log:773` | `tmp/cont-mutate.log:728` | `crates/format-dbc/src/parse.rs:34 [defn/message_exact]` | `> -> >=` | `SURVIVED` | 待拆 |
| 696 | `tmp/cont-scan.log:774` | `tmp/cont-mutate.log:729` | `crates/format-dbc/src/parse.rs:68 [defn/dbc_id]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 697 | `tmp/cont-scan.log:775` | `tmp/cont-mutate.log:730` | `crates/format-dbc/src/parse.rs:93 [defn/signal]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 698 | `tmp/cont-scan.log:776` | `tmp/cont-mutate.log:731` | `crates/format-dbc/src/parse.rs:98 [defn/decode]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 699 | `tmp/cont-scan.log:777` | `tmp/cont-mutate.log:732` | `crates/format-dbc/src/parse.rs:145 [defn/is_empty]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 700 | `tmp/cont-scan.log:778` | `tmp/cont-mutate.log:733` | `crates/format-dbc/src/parse.rs:145 [defn/is_empty]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 701 | `tmp/cont-scan.log:779` | `tmp/cont-mutate.log:734` | `crates/format-dbc/src/parse.rs:187 [defn/decode]` | `* -> /` | `SURVIVED` | 待拆 |
| 702 | `tmp/cont-scan.log:780` | `tmp/cont-mutate.log:735` | `crates/format-dbc/src/parse.rs:187 [defn/decode]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 703 | `tmp/cont-scan.log:781` | `tmp/cont-mutate.log:736` | `crates/format-dbc/src/parse.rs:192 [defn/encode]` | `< -> <=` | `SURVIVED` | 待拆 |
| 704 | `tmp/cont-scan.log:782` | `tmp/cont-mutate.log:737` | `crates/format-dbc/src/parse.rs:192 [defn/encode]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 705 | `tmp/cont-scan.log:783` | `tmp/cont-mutate.log:738` | `crates/format-dbc/src/parse.rs:192 [defn/encode]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 706 | `tmp/cont-scan.log:784` | `tmp/cont-mutate.log:739` | `crates/format-dbc/src/parse.rs:200 [defn/encode]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 707 | `tmp/cont-scan.log:785` | `tmp/cont-mutate.log:740` | `crates/format-dbc/src/parse.rs:200 [defn/encode]` | `/ -> *` | `SURVIVED` | 待拆 |
| 708 | `tmp/cont-scan.log:786` | `tmp/cont-mutate.log:741` | `crates/format-dbc/src/parse.rs:222 [defn-/raw_intel]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 709 | `tmp/cont-scan.log:787` | `tmp/cont-mutate.log:742` | `crates/format-dbc/src/parse.rs:223 [defn-/raw_intel]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 710 | `tmp/cont-scan.log:788` | `tmp/cont-mutate.log:743` | `crates/format-dbc/src/parse.rs:224 [defn-/raw_intel]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 711 | `tmp/cont-scan.log:789` | `tmp/cont-mutate.log:744` | `crates/format-dbc/src/parse.rs:225 [defn-/raw_intel]` | `>= -> >` | `SURVIVED` | 待拆 |
| 712 | `tmp/cont-scan.log:790` | `tmp/cont-mutate.log:745` | `crates/format-dbc/src/parse.rs:228 [defn-/raw_intel]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 713 | `tmp/cont-scan.log:791` | `tmp/cont-mutate.log:746` | `crates/format-dbc/src/parse.rs:239 [defn-/raw_motorola]` | `/ -> *` | `KILLED` | 真缺口已杀 |
| 714 | `tmp/cont-scan.log:792` | `tmp/cont-mutate.log:747` | `crates/format-dbc/src/parse.rs:241 [defn-/raw_motorola]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 715 | `tmp/cont-scan.log:793` | `tmp/cont-mutate.log:748` | `crates/format-dbc/src/parse.rs:242 [defn-/raw_motorola]` | `< -> <=` | `SURVIVED` | 待拆 |
| 716 | `tmp/cont-scan.log:794` | `tmp/cont-mutate.log:749` | `crates/format-dbc/src/parse.rs:243 [defn-/raw_motorola]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 717 | `tmp/cont-scan.log:795` | `tmp/cont-mutate.log:750` | `crates/format-dbc/src/parse.rs:244 [defn-/raw_motorola]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 718 | `tmp/cont-scan.log:796` | `tmp/cont-mutate.log:751` | `crates/format-dbc/src/parse.rs:246 [defn-/raw_motorola]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 719 | `tmp/cont-scan.log:797` | `tmp/cont-mutate.log:752` | `crates/format-dbc/src/parse.rs:248 [defn-/raw_motorola]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 720 | `tmp/cont-scan.log:798` | `tmp/cont-mutate.log:753` | `crates/format-dbc/src/parse.rs:248 [defn-/raw_motorola]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 721 | `tmp/cont-scan.log:799` | `tmp/cont-mutate.log:754` | `crates/format-dbc/src/parse.rs:250 [defn-/raw_motorola]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 722 | `tmp/cont-scan.log:800` | `tmp/cont-mutate.log:755` | `crates/format-dbc/src/parse.rs:252 [defn-/raw_motorola]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 723 | `tmp/cont-scan.log:801` | `tmp/cont-mutate.log:756` | `crates/format-dbc/src/parse.rs:259 [defn-/sign_extend]` | `delete !` | `KILLED` | 真缺口已杀 |
| 724 | `tmp/cont-scan.log:802` | `tmp/cont-mutate.log:757` | `crates/format-dbc/src/parse.rs:259 [defn-/sign_extend]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 725 | `tmp/cont-scan.log:803` | `tmp/cont-mutate.log:758` | `crates/format-dbc/src/parse.rs:259 [defn-/sign_extend]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 726 | `tmp/cont-scan.log:804` | `tmp/cont-mutate.log:759` | `crates/format-dbc/src/parse.rs:259 [defn-/sign_extend]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 727 | `tmp/cont-scan.log:805` | `tmp/cont-mutate.log:760` | `crates/format-dbc/src/parse.rs:259 [defn-/sign_extend]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 728 | `tmp/cont-scan.log:806` | `tmp/cont-mutate.log:761` | `crates/format-dbc/src/parse.rs:259 [defn-/sign_extend]` | `>= -> >` | `SURVIVED` | 待拆 |
| 729 | `tmp/cont-scan.log:807` | `tmp/cont-mutate.log:762` | `crates/format-dbc/src/parse.rs:262 [defn-/sign_extend]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 730 | `tmp/cont-scan.log:808` | `tmp/cont-mutate.log:763` | `crates/format-dbc/src/parse.rs:262 [defn-/sign_extend]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 731 | `tmp/cont-scan.log:809` | `tmp/cont-mutate.log:764` | `crates/format-dbc/src/parse.rs:263 [defn-/sign_extend]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 732 | `tmp/cont-scan.log:810` | `tmp/cont-mutate.log:765` | `crates/format-dbc/src/parse.rs:263 [defn-/sign_extend]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 733 | `tmp/cont-scan.log:811` | `tmp/cont-mutate.log:766` | `crates/format-dbc/src/parse.rs:266 [defn-/sign_extend]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 734 | `tmp/cont-scan.log:812` | `tmp/cont-mutate.log:767` | `crates/format-dbc/src/parse.rs:307 [defn-/note_skipped]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 735 | `tmp/cont-scan.log:813` | `tmp/cont-mutate.log:768` | `crates/format-dbc/src/parse.rs:313 [defn-/note_skipped]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 736 | `tmp/cont-scan.log:814` | `tmp/cont-mutate.log:769` | `crates/format-dbc/src/parse.rs:316 [defn-/note_skipped]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 737 | `tmp/cont-scan.log:815` | `tmp/cont-mutate.log:770` | `crates/format-dbc/src/parse.rs:330 [defn-/parse_bo]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 738 | `tmp/cont-scan.log:816` | `tmp/cont-mutate.log:771` | `crates/format-dbc/src/parse.rs:330 [defn-/parse_bo]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 739 | `tmp/cont-scan.log:817` | `tmp/cont-mutate.log:772` | `crates/format-dbc/src/parse.rs:389 [defn-/parse_flags]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 740 | `tmp/cont-scan.log:818` | `tmp/cont-mutate.log:773` | `crates/format-dbc/src/parse.rs:390 [defn-/parse_flags]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 741 | `tmp/cont-scan.log:819` | `tmp/cont-mutate.log:774` | `crates/format-dbc/src/parse.rs:399 [defn-/parse_pair]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 742 | `tmp/cont-scan.log:821` | `tmp/cont-mutate.log:775` | `crates/format-elf/src/lib.rs:85 [defn/new]` | `delete !` | `KILLED` | 真缺口已杀 |
| 743 | `tmp/cont-scan.log:822` | `tmp/cont-mutate.log:776` | `crates/format-elf/src/lib.rs:207 [defn/get]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 744 | `tmp/cont-scan.log:823` | `tmp/cont-mutate.log:777` | `crates/format-elf/src/lib.rs:312 [defn-/integer_of_size]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 745 | `tmp/cont-scan.log:824` | `tmp/cont-mutate.log:778` | `crates/format-elf/src/lib.rs:333 [defn/load]` | `false -> true` | `SURVIVED` | 待拆 |
| 746 | `tmp/cont-scan.log:825` | `tmp/cont-mutate.log:779` | `crates/format-elf/src/lib.rs:348 [defn/load]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 747 | `tmp/cont-scan.log:826` | `tmp/cont-mutate.log:780` | `crates/format-elf/src/lib.rs:348 [defn/load]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 748 | `tmp/cont-scan.log:827` | `tmp/cont-mutate.log:781` | `crates/format-elf/src/lib.rs:349 [defn/load]` | `delete !` | `SURVIVED` | 待拆 |
| 749 | `tmp/cont-scan.log:828` | `tmp/cont-mutate.log:782` | `crates/format-elf/src/lib.rs:391 [defn-/byte_order_of]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 750 | `tmp/cont-scan.log:829` | `tmp/cont-mutate.log:783` | `crates/format-elf/src/lib.rs:391 [defn-/byte_order_of]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 751 | `tmp/cont-scan.log:830` | `tmp/cont-mutate.log:784` | `crates/format-elf/src/lib.rs:395 [defn-/byte_order_of]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 752 | `tmp/cont-scan.log:831` | `tmp/cont-mutate.log:785` | `crates/format-elf/src/lib.rs:406 [defn-/classify]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 753 | `tmp/cont-scan.log:832` | `tmp/cont-mutate.log:786` | `crates/format-elf/src/lib.rs:430 [defn-/build_var]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 754 | `tmp/cont-scan.log:834` | `tmp/cont-mutate.log:787` | `crates/format-elf/src/project.rs:96 [defn-/collect_type]` | `delete !` | `KILLED` | 真缺口已杀 |
| 755 | `tmp/cont-scan.log:835` | `tmp/cont-mutate.log:788` | `crates/format-elf/src/project.rs:106 [defn-/resolve_type]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 756 | `tmp/cont-scan.log:836` | `tmp/cont-mutate.log:789` | `crates/format-elf/src/project.rs:122 [defn-/project_shape]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 757 | `tmp/cont-scan.log:838` | `tmp/cont-mutate.log:791` | `crates/format-mf4/benches/encode_row.rs:16 [defn-/bench_encode_row]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 758 | `tmp/cont-scan.log:840` | `tmp/cont-mutate.log:792` | `crates/format-mf4/src/encode.rs:5 [defn-/encode_row]` | `+ -> -` | `SURVIVED` | 待拆 |
| 759 | `tmp/cont-scan.log:841` | `tmp/cont-mutate.log:793` | `crates/format-mf4/src/encode.rs:5 [defn-/encode_row]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 760 | `tmp/cont-scan.log:843` | `tmp/cont-mutate.log:794` | `crates/format-mf4/src/lib.rs:124 [defn/create]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 761 | `tmp/cont-scan.log:844` | `tmp/cont-mutate.log:795` | `crates/format-mf4/src/lib.rs:124 [defn/create]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 762 | `tmp/cont-scan.log:845` | `tmp/cont-mutate.log:796` | `crates/format-mf4/src/lib.rs:124 [defn/create]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 763 | `tmp/cont-scan.log:846` | `tmp/cont-mutate.log:797` | `crates/format-mf4/src/lib.rs:124 [defn/create]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 764 | `tmp/cont-scan.log:847` | `tmp/cont-mutate.log:798` | `crates/format-mf4/src/lib.rs:124 [defn/create]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 765 | `tmp/cont-scan.log:848` | `tmp/cont-mutate.log:799` | `crates/format-mf4/src/lib.rs:139 [defn/create]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 766 | `tmp/cont-scan.log:849` | `tmp/cont-mutate.log:800` | `crates/format-mf4/src/lib.rs:139 [defn/create]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 767 | `tmp/cont-scan.log:850` | `tmp/cont-mutate.log:801` | `crates/format-mf4/src/lib.rs:142 [defn/create]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 768 | `tmp/cont-scan.log:851` | `tmp/cont-mutate.log:802` | `crates/format-mf4/src/lib.rs:145 [defn/create]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 769 | `tmp/cont-scan.log:852` | `tmp/cont-mutate.log:803` | `crates/format-mf4/src/lib.rs:145 [defn/create]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 770 | `tmp/cont-scan.log:853` | `tmp/cont-mutate.log:804` | `crates/format-mf4/src/lib.rs:152 [defn/create]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 771 | `tmp/cont-scan.log:854` | `tmp/cont-mutate.log:805` | `crates/format-mf4/src/lib.rs:158 [defn/create]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 772 | `tmp/cont-scan.log:855` | `tmp/cont-mutate.log:806` | `crates/format-mf4/src/lib.rs:164 [defn/write_row]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 773 | `tmp/cont-scan.log:856` | `tmp/cont-mutate.log:807` | `crates/format-mf4/src/lib.rs:170 [defn/write_row]` | `delete !` | `KILLED` | 真缺口已杀 |
| 774 | `tmp/cont-scan.log:857` | `tmp/cont-mutate.log:808` | `crates/format-mf4/src/lib.rs:189 [defn/finish]` | `false -> true` | `SURVIVED` | 待拆 |
| 775 | `tmp/cont-scan.log:858` | `tmp/cont-mutate.log:809` | `crates/format-mf4/src/lib.rs:238 [defn/open]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 776 | `tmp/cont-scan.log:859` | `tmp/cont-mutate.log:810` | `crates/format-mf4/src/lib.rs:287 [defn/rows]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 777 | `tmp/cont-scan.log:861` | `tmp/cont-mutate.log:812` | `crates/proto/build.rs:12 [defn-/main]` | `true -> false` | `UNCOVERED` | 待拆 |
| 778 | `tmp/cont-scan.log:862` | `tmp/cont-mutate.log:813` | `crates/proto/build.rs:13 [defn-/main]` | `true -> false` | `UNCOVERED` | 待拆 |
| 779 | `tmp/cont-scan.log:864` | `tmp/cont-mutate.log:815` | `crates/proto/examples/report-to-json.rs:15 [defn-/main]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 780 | `tmp/cont-scan.log:865` | `tmp/cont-mutate.log:816` | `crates/proto/examples/report-to-json.rs:23 [defn-/main]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 781 | `tmp/cont-scan.log:868` | `tmp/cont-mutate.log:817` | `crates/session/src/audit.rs:74 [defn/append]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 782 | `tmp/cont-scan.log:869` | `tmp/cont-mutate.log:818` | `crates/session/src/audit.rs:75 [defn/append]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 783 | `tmp/cont-scan.log:870` | `tmp/cont-mutate.log:819` | `crates/session/src/audit.rs:85 [defn/records]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 784 | `tmp/cont-scan.log:872` | `tmp/cont-mutate.log:820` | `crates/session/src/can_signal_stream.rs:103 [defn-/new]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 785 | `tmp/cont-scan.log:873` | `tmp/cont-mutate.log:821` | `crates/session/src/can_signal_stream.rs:103 [defn-/new]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 786 | `tmp/cont-scan.log:874` | `tmp/cont-mutate.log:822` | `crates/session/src/can_signal_stream.rs:153 [defn-/push_at]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 787 | `tmp/cont-scan.log:875` | `tmp/cont-mutate.log:823` | `crates/session/src/can_signal_stream.rs:159 [defn-/record_rejected]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 788 | `tmp/cont-scan.log:876` | `tmp/cont-mutate.log:824` | `crates/session/src/can_signal_stream.rs:176 [defn/recv]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 789 | `tmp/cont-scan.log:878` | `tmp/cont-mutate.log:825` | `crates/session/src/capture.rs:119 [defn-/exclusive]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 790 | `tmp/cont-scan.log:879` | `tmp/cont-mutate.log:826` | `crates/session/src/capture.rs:142 [defn/is_active]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 791 | `tmp/cont-scan.log:880` | `tmp/cont-mutate.log:827` | `crates/session/src/capture.rs:142 [defn/is_active]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 792 | `tmp/cont-scan.log:881` | `tmp/cont-mutate.log:828` | `crates/session/src/capture.rs:142 [defn/is_active]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 793 | `tmp/cont-scan.log:882` | `tmp/cont-mutate.log:829` | `crates/session/src/capture.rs:159 [defn/pause]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 794 | `tmp/cont-scan.log:883` | `tmp/cont-mutate.log:830` | `crates/session/src/capture.rs:221 [defn-/spawn]` | `delete !` | `KILLED` | 真缺口已杀 |
| 795 | `tmp/cont-scan.log:884` | `tmp/cont-mutate.log:831` | `crates/session/src/capture.rs:267 [defn-/pump]` | `false -> true` | `SURVIVED` | 待拆 |
| 796 | `tmp/cont-scan.log:885` | `tmp/cont-mutate.log:832` | `crates/session/src/capture.rs:269 [defn-/pump]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 797 | `tmp/cont-scan.log:886` | `tmp/cont-mutate.log:833` | `crates/session/src/capture.rs:338 [defn-/pump]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 798 | `tmp/cont-scan.log:887` | `tmp/cont-mutate.log:834` | `crates/session/src/capture.rs:348 [defn-/pump]` | `delete !` | `SURVIVED` | 待拆 |
| 799 | `tmp/cont-scan.log:888` | `tmp/cont-mutate.log:835` | `crates/session/src/capture.rs:349 [defn-/pump]` | `true -> false` | `SURVIVED` | 待拆 |
| 800 | `tmp/cont-scan.log:889` | `tmp/cont-mutate.log:836` | `crates/session/src/capture.rs:381 [defn-/pump]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 801 | `tmp/cont-scan.log:890` | `tmp/cont-mutate.log:837` | `crates/session/src/capture.rs:403 [defn-/finish_exclusive]` | `delete !` | `KILLED` | 真缺口已杀 |
| 802 | `tmp/cont-scan.log:891` | `tmp/cont-mutate.log:838` | `crates/session/src/capture.rs:408 [defn-/finish_exclusive]` | `false -> true` | `SURVIVED` | 待拆 |
| 803 | `tmp/cont-scan.log:893` | `tmp/cont-mutate.log:839` | `crates/session/src/daq_stream.rs:98 [defn-/build]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 804 | `tmp/cont-scan.log:894` | `tmp/cont-mutate.log:840` | `crates/session/src/daq_stream.rs:98 [defn-/build]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 805 | `tmp/cont-scan.log:895` | `tmp/cont-mutate.log:841` | `crates/session/src/daq_stream.rs:104 [defn-/build]` | `false -> true` | `SURVIVED` | 待拆 |
| 806 | `tmp/cont-scan.log:896` | `tmp/cont-mutate.log:842` | `crates/session/src/daq_stream.rs:110 [defn-/build]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 807 | `tmp/cont-scan.log:897` | `tmp/cont-mutate.log:843` | `crates/session/src/daq_stream.rs:137 [defn-/push_packet]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 808 | `tmp/cont-scan.log:898` | `tmp/cont-mutate.log:844` | `crates/session/src/daq_stream.rs:145 [defn-/push_packet]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 809 | `tmp/cont-scan.log:899` | `tmp/cont-mutate.log:845` | `crates/session/src/daq_stream.rs:148 [defn-/push_packet]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 810 | `tmp/cont-scan.log:900` | `tmp/cont-mutate.log:846` | `crates/session/src/daq_stream.rs:166 [defn-/close]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 811 | `tmp/cont-scan.log:901` | `tmp/cont-mutate.log:847` | `crates/session/src/daq_stream.rs:169 [defn-/close]` | `true -> false` | `SURVIVED` | 待拆 |
| 812 | `tmp/cont-scan.log:902` | `tmp/cont-mutate.log:848` | `crates/session/src/daq_stream.rs:178 [defn/record_rejected]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 813 | `tmp/cont-scan.log:903` | `tmp/cont-mutate.log:849` | `crates/session/src/daq_stream.rs:215 [defn/recv_with_layout]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 814 | `tmp/cont-scan.log:904` | `tmp/cont-mutate.log:850` | `crates/session/src/daq_stream.rs:229 [defn/recv_with_layout]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 815 | `tmp/cont-scan.log:906` | `tmp/cont-mutate.log:851` | `crates/session/src/dbc_observer.rs:55 [defn/get]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 816 | `tmp/cont-scan.log:907` | `tmp/cont-mutate.log:852` | `crates/session/src/dbc_observer.rs:283 [defn/select]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 817 | `tmp/cont-scan.log:908` | `tmp/cont-mutate.log:853` | `crates/session/src/dbc_observer.rs:298 [defn/select]` | `delete !` | `KILLED` | 真缺口已杀 |
| 818 | `tmp/cont-scan.log:909` | `tmp/cont-mutate.log:854` | `crates/session/src/dbc_observer.rs:366 [defn/decode_frame]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 819 | `tmp/cont-scan.log:910` | `tmp/cont-mutate.log:855` | `crates/session/src/dbc_observer.rs:395 [defn-/can_id_for]` | `true -> false` | `SURVIVED` | 待拆 |
| 820 | `tmp/cont-scan.log:911` | `tmp/cont-mutate.log:856` | `crates/session/src/dbc_observer.rs:404 [defn-/can_id_for]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 821 | `tmp/cont-scan.log:914` | `tmp/cont-mutate.log:857` | `crates/session/src/lease.rs:80 [defn/new]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 822 | `tmp/cont-scan.log:915` | `tmp/cont-mutate.log:858` | `crates/session/src/lease.rs:80 [defn/new]` | `> -> >=` | `SURVIVED` | 待拆 |
| 823 | `tmp/cont-scan.log:916` | `tmp/cont-mutate.log:859` | `crates/session/src/lease.rs:81 [defn/new]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 824 | `tmp/cont-scan.log:917` | `tmp/cont-mutate.log:860` | `crates/session/src/lease.rs:82 [defn/new]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 825 | `tmp/cont-scan.log:918` | `tmp/cont-mutate.log:861` | `crates/session/src/lease.rs:129 [defn/parse_wire]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 826 | `tmp/cont-scan.log:919` | `tmp/cont-mutate.log:862` | `crates/session/src/lease.rs:139 [defn/to_wire]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 827 | `tmp/cont-scan.log:920` | `tmp/cont-mutate.log:863` | `crates/session/src/lease.rs:158 [defn/to_wire]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 828 | `tmp/cont-scan.log:921` | `tmp/cont-mutate.log:864` | `crates/session/src/lease.rs:521 [defn/status]` | `< -> <=` | `SURVIVED` | 待拆 |
| 829 | `tmp/cont-scan.log:922` | `tmp/cont-mutate.log:865` | `crates/session/src/lease.rs:559 [defn/authorize]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 830 | `tmp/cont-scan.log:923` | `tmp/cont-mutate.log:866` | `crates/session/src/lease.rs:560 [defn/authorize]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 831 | `tmp/cont-scan.log:924` | `tmp/cont-mutate.log:867` | `crates/session/src/lease.rs:567 [defn/authorize]` | `== -> !=` | `SURVIVED` | 待拆 |
| 832 | `tmp/cont-scan.log:925` | `tmp/cont-mutate.log:868` | `crates/session/src/lease.rs:567 [defn/authorize]` | `&& -> \|\|` | `SURVIVED` | 待拆 |
| 833 | `tmp/cont-scan.log:926` | `tmp/cont-mutate.log:869` | `crates/session/src/lease.rs:567 [defn/authorize]` | `>= -> >` | `SURVIVED` | 待拆 |
| 834 | `tmp/cont-scan.log:927` | `tmp/cont-mutate.log:870` | `crates/session/src/lease.rs:585 [defn/release]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 835 | `tmp/cont-scan.log:928` | `tmp/cont-mutate.log:871` | `crates/session/src/lease.rs:587 [defn/release]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 836 | `tmp/cont-scan.log:929` | `tmp/cont-mutate.log:872` | `crates/session/src/lease.rs:590 [defn/release]` | `>= -> >` | `SURVIVED` | 待拆 |
| 837 | `tmp/cont-scan.log:930` | `tmp/cont-mutate.log:873` | `crates/session/src/lease.rs:627 [defn-/expire_current]` | `>= -> >` | `KILLED` | 真缺口已杀 |
| 838 | `tmp/cont-scan.log:931` | `tmp/cont-mutate.log:874` | `crates/session/src/lease.rs:638 [defn-/retire]` | `>= -> >` | `SURVIVED` | 待拆 |
| 839 | `tmp/cont-scan.log:934` | `tmp/cont-mutate.log:875` | `crates/session/src/pages.rs:27 [defn-/on_calibration_page]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 840 | `tmp/cont-scan.log:935` | `tmp/cont-mutate.log:876` | `crates/session/src/pages.rs:107 [defn/copy_to_working_page]` | `!= -> ==` | `SURVIVED` | 待拆 |
| 841 | `tmp/cont-scan.log:937` | `tmp/cont-mutate.log:877` | `crates/session/src/recorder.rs:152 [defn-/try_enqueue]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 842 | `tmp/cont-scan.log:938` | `tmp/cont-mutate.log:878` | `crates/session/src/recorder.rs:165 [defn/start]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 843 | `tmp/cont-scan.log:939` | `tmp/cont-mutate.log:879` | `crates/session/src/recorder.rs:166 [defn/start]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 844 | `tmp/cont-scan.log:940` | `tmp/cont-mutate.log:880` | `crates/session/src/recorder.rs:172 [defn/start]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 845 | `tmp/cont-scan.log:941` | `tmp/cont-mutate.log:881` | `crates/session/src/recorder.rs:174 [defn/start]` | `>= -> >` | `SURVIVED` | 待拆 |
| 846 | `tmp/cont-scan.log:942` | `tmp/cont-mutate.log:882` | `crates/session/src/recorder.rs:182 [defn/start]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 847 | `tmp/cont-scan.log:943` | `tmp/cont-mutate.log:883` | `crates/session/src/recorder.rs:182 [defn/start]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 848 | `tmp/cont-scan.log:944` | `tmp/cont-mutate.log:884` | `crates/session/src/recorder.rs:188 [defn/start]` | `> -> >=` | `SURVIVED` | 待拆 |
| 849 | `tmp/cont-scan.log:945` | `tmp/cont-mutate.log:885` | `crates/session/src/recorder.rs:197 [defn/start]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 850 | `tmp/cont-scan.log:946` | `tmp/cont-mutate.log:886` | `crates/session/src/recorder.rs:198 [defn/start]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 851 | `tmp/cont-scan.log:947` | `tmp/cont-mutate.log:887` | `crates/session/src/recorder.rs:230 [defn/feed_sample]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 852 | `tmp/cont-scan.log:948` | `tmp/cont-mutate.log:888` | `crates/session/src/recorder.rs:233 [defn/feed_sample]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 853 | `tmp/cont-scan.log:949` | `tmp/cont-mutate.log:889` | `crates/session/src/recorder.rs:250 [defn/queue_depth]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 854 | `tmp/cont-scan.log:950` | `tmp/cont-mutate.log:890` | `crates/session/src/recorder.rs:280 [defn-/run]` | `/ -> *` | `SURVIVED` | 待拆 |
| 855 | `tmp/cont-scan.log:951` | `tmp/cont-mutate.log:891` | `crates/session/src/recorder.rs:291 [defn-/run]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 856 | `tmp/cont-scan.log:952` | `tmp/cont-mutate.log:892` | `crates/session/src/recorder.rs:302 [defn-/format_value]` | `== -> !=` | `SURVIVED` | 待拆 |
| 857 | `tmp/cont-scan.log:953` | `tmp/cont-mutate.log:893` | `crates/session/src/recorder.rs:302 [defn-/format_value]` | `&& -> \|\|` | `SURVIVED` | 待拆 |
| 858 | `tmp/cont-scan.log:954` | `tmp/cont-mutate.log:894` | `crates/session/src/recorder.rs:302 [defn-/format_value]` | `< -> <=` | `SURVIVED` | 待拆 |
| 859 | `tmp/cont-scan.log:957` | `tmp/cont-mutate.log:895` | `crates/session/src/trigger.rs:72 [defn/test]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 860 | `tmp/cont-scan.log:958` | `tmp/cont-mutate.log:896` | `crates/session/src/trigger.rs:79 [defn/test]` | `> -> >=` | `SURVIVED` | 待拆 |
| 861 | `tmp/cont-scan.log:959` | `tmp/cont-mutate.log:897` | `crates/session/src/trigger.rs:80 [defn/test]` | `< -> <=` | `UNCOVERED` | 待拆 |
| 862 | `tmp/cont-scan.log:960` | `tmp/cont-mutate.log:898` | `crates/session/src/trigger.rs:81 [defn/test]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 863 | `tmp/cont-scan.log:961` | `tmp/cont-mutate.log:899` | `crates/session/src/trigger.rs:145 [defn/new]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 864 | `tmp/cont-scan.log:962` | `tmp/cont-mutate.log:900` | `crates/session/src/trigger.rs:145 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 865 | `tmp/cont-scan.log:963` | `tmp/cont-mutate.log:901` | `crates/session/src/trigger.rs:157 [defn/new]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 866 | `tmp/cont-scan.log:964` | `tmp/cont-mutate.log:902` | `crates/session/src/trigger.rs:174 [defn/push]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 867 | `tmp/cont-scan.log:965` | `tmp/cont-mutate.log:903` | `crates/session/src/trigger.rs:183 [defn/push]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 868 | `tmp/cont-scan.log:966` | `tmp/cont-mutate.log:904` | `crates/session/src/trigger.rs:186 [defn/push]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 869 | `tmp/cont-scan.log:967` | `tmp/cont-mutate.log:905` | `crates/session/src/trigger.rs:186 [defn/push]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 870 | `tmp/cont-scan.log:968` | `tmp/cont-mutate.log:906` | `crates/session/src/trigger.rs:193 [defn/push]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 871 | `tmp/cont-scan.log:969` | `tmp/cont-mutate.log:907` | `crates/session/src/trigger.rs:200 [defn-/finish]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 872 | `tmp/cont-scan.log:970` | `tmp/cont-mutate.log:908` | `crates/session/src/trigger.rs:247 [defn/export]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 873 | `tmp/cont-scan.log:971` | `tmp/cont-mutate.log:909` | `crates/session/src/trigger.rs:309 [defn/spawn_trigger]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 874 | `tmp/cont-scan.log:973` | `tmp/cont-mutate.log:910` | `crates/session/src/tx.rs:86 [defn-/recover_failed_reconfigure]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 875 | `tmp/cont-scan.log:975` | `tmp/cont-mutate.log:911` | `crates/session/src/write.rs:152 [defn/write_batch]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 876 | `tmp/cont-scan.log:976` | `tmp/cont-mutate.log:912` | `crates/session/src/write.rs:152 [defn/write_batch]` | `> -> >=` | `SURVIVED` | 待拆 |
| 877 | `tmp/cont-scan.log:977` | `tmp/cont-mutate.log:913` | `crates/session/src/write.rs:158 [defn/write_batch]` | `+ -> -` | `SURVIVED` | 待拆 |
| 878 | `tmp/cont-scan.log:978` | `tmp/cont-mutate.log:914` | `crates/session/src/write.rs:159 [defn/write_batch]` | `== -> !=` | `SURVIVED` | 待拆 |
| 879 | `tmp/cont-scan.log:979` | `tmp/cont-mutate.log:915` | `crates/session/src/write.rs:160 [defn/write_batch]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 880 | `tmp/cont-scan.log:980` | `tmp/cont-mutate.log:916` | `crates/session/src/write.rs:162 [defn/write_batch]` | `!= -> ==` | `SURVIVED` | 待拆 |
| 881 | `tmp/cont-scan.log:981` | `tmp/cont-mutate.log:917` | `crates/session/src/write.rs:163 [defn/write_batch]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 882 | `tmp/cont-scan.log:982` | `tmp/cont-mutate.log:918` | `crates/session/src/write.rs:163 [defn/write_batch]` | `> -> >=` | `SURVIVED` | 待拆 |
| 883 | `tmp/cont-scan.log:983` | `tmp/cont-mutate.log:919` | `crates/session/src/write.rs:163 [defn/write_batch]` | `+ -> -` | `SURVIVED` | 待拆 |
| 884 | `tmp/cont-scan.log:984` | `tmp/cont-mutate.log:920` | `crates/session/src/write.rs:163 [defn/write_batch]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 885 | `tmp/cont-scan.log:985` | `tmp/cont-mutate.log:921` | `crates/session/src/write.rs:164 [defn/write_batch]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 886 | `tmp/cont-scan.log:986` | `tmp/cont-mutate.log:922` | `crates/session/src/write.rs:164 [defn/write_batch]` | `< -> <=` | `SURVIVED` | 待拆 |
| 887 | `tmp/cont-scan.log:987` | `tmp/cont-mutate.log:923` | `crates/session/src/write.rs:164 [defn/write_batch]` | `&& -> \|\|` | `SURVIVED` | 待拆 |
| 888 | `tmp/cont-scan.log:988` | `tmp/cont-mutate.log:924` | `crates/session/src/write.rs:164 [defn/write_batch]` | `< -> <=` | `SURVIVED` | 待拆 |
| 889 | `tmp/cont-scan.log:989` | `tmp/cont-mutate.log:925` | `crates/session/src/write.rs:196 [defn/write_batch]` | `== -> !=` | `SURVIVED` | 待拆 |
| 890 | `tmp/cont-scan.log:990` | `tmp/cont-mutate.log:926` | `crates/session/src/write.rs:201 [defn/write_batch]` | `!= -> ==` | `SURVIVED` | 待拆 |
| 891 | `tmp/cont-scan.log:991` | `tmp/cont-mutate.log:927` | `crates/session/src/write.rs:251 [defn-/write_checked]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 892 | `tmp/cont-scan.log:992` | `tmp/cont-mutate.log:928` | `crates/session/src/write.rs:278 [defn-/write_checked]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 893 | `tmp/cont-scan.log:993` | `tmp/cont-mutate.log:929` | `crates/session/src/write.rs:312 [defn/restore_snapshot]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 894 | `tmp/cont-scan.log:994` | `tmp/cont-mutate.log:930` | `crates/session/src/write.rs:363 [defn-/check_range]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 895 | `tmp/cont-scan.log:995` | `tmp/cont-mutate.log:931` | `crates/session/src/write.rs:379 [defn-/check_range]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 896 | `tmp/cont-scan.log:996` | `tmp/cont-mutate.log:932` | `crates/session/src/write.rs:380 [defn-/check_range]` | `delete !` | `KILLED` | 真缺口已杀 |
| 897 | `tmp/cont-scan.log:997` | `tmp/cont-mutate.log:933` | `crates/session/src/write.rs:384 [defn-/check_range]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 898 | `tmp/cont-scan.log:998` | `tmp/cont-mutate.log:934` | `crates/session/src/write.rs:409 [defn/persist_snapshot]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 899 | `tmp/cont-scan.log:999` | `tmp/cont-mutate.log:935` | `crates/session/src/write.rs:410 [defn/persist_snapshot]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 900 | `tmp/cont-scan.log:1000` | `tmp/cont-mutate.log:936` | `crates/session/src/write.rs:410 [defn/persist_snapshot]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 901 | `tmp/cont-scan.log:1001` | `tmp/cont-mutate.log:937` | `crates/session/src/write.rs:422 [defn/persist_snapshot]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 902 | `tmp/cont-scan.log:1003` | `tmp/cont-mutate.log:939` | `crates/sim-ecu/examples/perf_udp.rs:14 [defn-/main]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 903 | `tmp/cont-scan.log:1004` | `tmp/cont-mutate.log:940` | `crates/sim-ecu/examples/perf_udp.rs:22 [defn-/main]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 904 | `tmp/cont-scan.log:1006` | `tmp/cont-mutate.log:941` | `crates/sim-ecu/src/daq.rs:96 [defn/alloc_odts]` | `<= -> <` | `SURVIVED` | 待拆 |
| 905 | `tmp/cont-scan.log:1007` | `tmp/cont-mutate.log:942` | `crates/sim-ecu/src/daq.rs:98 [defn/alloc_odts]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 906 | `tmp/cont-scan.log:1008` | `tmp/cont-mutate.log:943` | `crates/sim-ecu/src/daq.rs:99 [defn/alloc_odts]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 907 | `tmp/cont-scan.log:1009` | `tmp/cont-mutate.log:944` | `crates/sim-ecu/src/daq.rs:99 [defn/alloc_odts]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 908 | `tmp/cont-scan.log:1010` | `tmp/cont-mutate.log:945` | `crates/sim-ecu/src/daq.rs:99 [defn/alloc_odts]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 909 | `tmp/cont-scan.log:1011` | `tmp/cont-mutate.log:946` | `crates/sim-ecu/src/daq.rs:129 [defn/write_entry]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 910 | `tmp/cont-scan.log:1012` | `tmp/cont-mutate.log:947` | `crates/sim-ecu/src/daq.rs:129 [defn/write_entry]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 911 | `tmp/cont-scan.log:1013` | `tmp/cont-mutate.log:948` | `crates/sim-ecu/src/daq.rs:132 [defn/write_entry]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 912 | `tmp/cont-scan.log:1014` | `tmp/cont-mutate.log:949` | `crates/sim-ecu/src/daq.rs:132 [defn/write_entry]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 913 | `tmp/cont-scan.log:1015` | `tmp/cont-mutate.log:950` | `crates/sim-ecu/src/daq.rs:138 [defn/write_entry]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 914 | `tmp/cont-scan.log:1016` | `tmp/cont-mutate.log:951` | `crates/sim-ecu/src/daq.rs:143 [defn/write_entry]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 915 | `tmp/cont-scan.log:1017` | `tmp/cont-mutate.log:952` | `crates/sim-ecu/src/daq.rs:151 [defn/set_mode]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 916 | `tmp/cont-scan.log:1018` | `tmp/cont-mutate.log:953` | `crates/sim-ecu/src/daq.rs:159 [defn/start_stop_list]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 917 | `tmp/cont-scan.log:1019` | `tmp/cont-mutate.log:954` | `crates/sim-ecu/src/daq.rs:167 [defn/start_stop_synch]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 918 | `tmp/cont-scan.log:1020` | `tmp/cont-mutate.log:955` | `crates/sim-ecu/src/daq.rs:177 [defn/clear_list]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 919 | `tmp/cont-scan.log:1021` | `tmp/cont-mutate.log:956` | `crates/sim-ecu/src/daq.rs:185 [defn/tick]` | `delete !` | `KILLED` | 真缺口已杀 |
| 920 | `tmp/cont-scan.log:1022` | `tmp/cont-mutate.log:957` | `crates/sim-ecu/src/daq.rs:188 [defn/tick]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 921 | `tmp/cont-scan.log:1023` | `tmp/cont-mutate.log:958` | `crates/sim-ecu/src/daq.rs:189 [defn/tick]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 922 | `tmp/cont-scan.log:1024` | `tmp/cont-mutate.log:959` | `crates/sim-ecu/src/daq.rs:192 [defn/tick]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 923 | `tmp/cont-scan.log:1025` | `tmp/cont-mutate.log:960` | `crates/sim-ecu/src/daq.rs:198 [defn/tick]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 924 | `tmp/cont-scan.log:1027` | `tmp/cont-mutate.log:962` | `crates/sim-ecu/src/lib.rs:94 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 925 | `tmp/cont-scan.log:1028` | `tmp/cont-mutate.log:963` | `crates/sim-ecu/src/lib.rs:94 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 926 | `tmp/cont-scan.log:1029` | `tmp/cont-mutate.log:964` | `crates/sim-ecu/src/lib.rs:95 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 927 | `tmp/cont-scan.log:1030` | `tmp/cont-mutate.log:965` | `crates/sim-ecu/src/lib.rs:96 [defn/new]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 928 | `tmp/cont-scan.log:1031` | `tmp/cont-mutate.log:966` | `crates/sim-ecu/src/lib.rs:97 [defn/new]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 929 | `tmp/cont-scan.log:1032` | `tmp/cont-mutate.log:967` | `crates/sim-ecu/src/lib.rs:103 [defn/new]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 930 | `tmp/cont-scan.log:1033` | `tmp/cont-mutate.log:968` | `crates/sim-ecu/src/lib.rs:104 [defn/new]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 931 | `tmp/cont-scan.log:1034` | `tmp/cont-mutate.log:969` | `crates/sim-ecu/src/lib.rs:154 [defn/peek]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 932 | `tmp/cont-scan.log:1035` | `tmp/cont-mutate.log:970` | `crates/sim-ecu/src/lib.rs:195 [defn/on_tick]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 933 | `tmp/cont-scan.log:1036` | `tmp/cont-mutate.log:971` | `crates/sim-ecu/src/lib.rs:199 [defn/on_tick]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 934 | `tmp/cont-scan.log:1037` | `tmp/cont-mutate.log:972` | `crates/sim-ecu/src/lib.rs:206 [defn-/dto_of]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 935 | `tmp/cont-scan.log:1038` | `tmp/cont-mutate.log:973` | `crates/sim-ecu/src/lib.rs:206 [defn-/dto_of]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 936 | `tmp/cont-scan.log:1039` | `tmp/cont-mutate.log:974` | `crates/sim-ecu/src/lib.rs:206 [defn-/dto_of]` | `* -> /` | `SURVIVED` | 待拆 |
| 937 | `tmp/cont-scan.log:1040` | `tmp/cont-mutate.log:975` | `crates/sim-ecu/src/lib.rs:214 [defn-/dto_of]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 938 | `tmp/cont-scan.log:1041` | `tmp/cont-mutate.log:976` | `crates/sim-ecu/src/lib.rs:214 [defn-/dto_of]` | `< -> <=` | `SURVIVED` | 待拆 |
| 939 | `tmp/cont-scan.log:1042` | `tmp/cont-mutate.log:977` | `crates/sim-ecu/src/lib.rs:241 [defn/handle_scenario]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 940 | `tmp/cont-scan.log:1043` | `tmp/cont-mutate.log:978` | `crates/sim-ecu/src/lib.rs:242 [defn/handle_scenario]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 941 | `tmp/cont-scan.log:1044` | `tmp/cont-mutate.log:979` | `crates/sim-ecu/src/lib.rs:257 [defn/handle_scenario]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 942 | `tmp/cont-scan.log:1045` | `tmp/cont-mutate.log:980` | `crates/sim-ecu/src/lib.rs:288 [defn-/apply_scenario_fault]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 943 | `tmp/cont-scan.log:1046` | `tmp/cont-mutate.log:981` | `crates/sim-ecu/src/lib.rs:332 [defn-/partial_write]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 944 | `tmp/cont-scan.log:1047` | `tmp/cont-mutate.log:982` | `crates/sim-ecu/src/lib.rs:332 [defn-/partial_write]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 945 | `tmp/cont-scan.log:1048` | `tmp/cont-mutate.log:983` | `crates/sim-ecu/src/lib.rs:368 [defn-/dispatch]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 946 | `tmp/cont-scan.log:1049` | `tmp/cont-mutate.log:984` | `crates/sim-ecu/src/lib.rs:399 [defn-/dispatch]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 947 | `tmp/cont-scan.log:1050` | `tmp/cont-mutate.log:985` | `crates/sim-ecu/src/lib.rs:399 [defn-/dispatch]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 948 | `tmp/cont-scan.log:1051` | `tmp/cont-mutate.log:986` | `crates/sim-ecu/src/lib.rs:408 [defn-/dispatch]` | `<= -> <` | `UNCOVERED` | 待拆 |
| 949 | `tmp/cont-scan.log:1052` | `tmp/cont-mutate.log:987` | `crates/sim-ecu/src/lib.rs:427 [defn-/dispatch]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 950 | `tmp/cont-scan.log:1053` | `tmp/cont-mutate.log:988` | `crates/sim-ecu/src/lib.rs:427 [defn-/dispatch]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 951 | `tmp/cont-scan.log:1054` | `tmp/cont-mutate.log:989` | `crates/sim-ecu/src/lib.rs:439 [defn-/dispatch]` | `delete !` | `KILLED` | 真缺口已杀 |
| 952 | `tmp/cont-scan.log:1055` | `tmp/cont-mutate.log:990` | `crates/sim-ecu/src/lib.rs:454 [defn-/dispatch]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 953 | `tmp/cont-scan.log:1056` | `tmp/cont-mutate.log:991` | `crates/sim-ecu/src/lib.rs:454 [defn-/dispatch]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 954 | `tmp/cont-scan.log:1057` | `tmp/cont-mutate.log:992` | `crates/sim-ecu/src/lib.rs:475 [defn-/dispatch]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 955 | `tmp/cont-scan.log:1058` | `tmp/cont-mutate.log:993` | `crates/sim-ecu/src/lib.rs:475 [defn-/dispatch]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 956 | `tmp/cont-scan.log:1059` | `tmp/cont-mutate.log:994` | `crates/sim-ecu/src/lib.rs:475 [defn-/dispatch]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 957 | `tmp/cont-scan.log:1060` | `tmp/cont-mutate.log:995` | `crates/sim-ecu/src/lib.rs:475 [defn-/dispatch]` | `>= -> >` | `SURVIVED` | 待拆 |
| 958 | `tmp/cont-scan.log:1061` | `tmp/cont-mutate.log:996` | `crates/sim-ecu/src/lib.rs:484 [defn-/dispatch]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 959 | `tmp/cont-scan.log:1062` | `tmp/cont-mutate.log:997` | `crates/sim-ecu/src/lib.rs:488 [defn-/dispatch]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 960 | `tmp/cont-scan.log:1063` | `tmp/cont-mutate.log:998` | `crates/sim-ecu/src/lib.rs:488 [defn-/dispatch]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 961 | `tmp/cont-scan.log:1064` | `tmp/cont-mutate.log:999` | `crates/sim-ecu/src/lib.rs:495 [defn-/dispatch]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 962 | `tmp/cont-scan.log:1065` | `tmp/cont-mutate.log:1000` | `crates/sim-ecu/src/lib.rs:495 [defn-/dispatch]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 963 | `tmp/cont-scan.log:1066` | `tmp/cont-mutate.log:1001` | `crates/sim-ecu/src/lib.rs:495 [defn-/dispatch]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 964 | `tmp/cont-scan.log:1067` | `tmp/cont-mutate.log:1002` | `crates/sim-ecu/src/lib.rs:500 [defn-/dispatch]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 965 | `tmp/cont-scan.log:1068` | `tmp/cont-mutate.log:1003` | `crates/sim-ecu/src/lib.rs:500 [defn-/dispatch]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 966 | `tmp/cont-scan.log:1069` | `tmp/cont-mutate.log:1004` | `crates/sim-ecu/src/lib.rs:500 [defn-/dispatch]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 967 | `tmp/cont-scan.log:1070` | `tmp/cont-mutate.log:1005` | `crates/sim-ecu/src/lib.rs:500 [defn-/dispatch]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 968 | `tmp/cont-scan.log:1071` | `tmp/cont-mutate.log:1006` | `crates/sim-ecu/src/lib.rs:500 [defn-/dispatch]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 969 | `tmp/cont-scan.log:1072` | `tmp/cont-mutate.log:1007` | `crates/sim-ecu/src/lib.rs:543 [defn-/dispatch]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 970 | `tmp/cont-scan.log:1073` | `tmp/cont-mutate.log:1008` | `crates/sim-ecu/src/lib.rs:543 [defn-/dispatch]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 971 | `tmp/cont-scan.log:1074` | `tmp/cont-mutate.log:1009` | `crates/sim-ecu/src/lib.rs:550 [defn-/dispatch]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 972 | `tmp/cont-scan.log:1075` | `tmp/cont-mutate.log:1010` | `crates/sim-ecu/src/lib.rs:550 [defn-/dispatch]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 973 | `tmp/cont-scan.log:1076` | `tmp/cont-mutate.log:1011` | `crates/sim-ecu/src/lib.rs:562 [defn-/require_unlocked]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 974 | `tmp/cont-scan.log:1077` | `tmp/cont-mutate.log:1012` | `crates/sim-ecu/src/lib.rs:569 [defn-/reset_session]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 975 | `tmp/cont-scan.log:1078` | `tmp/cont-mutate.log:1013` | `crates/sim-ecu/src/lib.rs:570 [defn-/reset_session]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 976 | `tmp/cont-scan.log:1079` | `tmp/cont-mutate.log:1014` | `crates/sim-ecu/src/lib.rs:573 [defn-/reset_session]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 977 | `tmp/cont-scan.log:1080` | `tmp/cont-mutate.log:1015` | `crates/sim-ecu/src/lib.rs:582 [defn-/get_seed]` | `> -> >=` | `SURVIVED` | 待拆 |
| 978 | `tmp/cont-scan.log:1081` | `tmp/cont-mutate.log:1016` | `crates/sim-ecu/src/lib.rs:582 [defn-/get_seed]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 979 | `tmp/cont-scan.log:1082` | `tmp/cont-mutate.log:1017` | `crates/sim-ecu/src/lib.rs:582 [defn-/get_seed]` | `\|\| -> &&` | `SURVIVED` | 待拆 |
| 980 | `tmp/cont-scan.log:1083` | `tmp/cont-mutate.log:1018` | `crates/sim-ecu/src/lib.rs:582 [defn-/get_seed]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 981 | `tmp/cont-scan.log:1084` | `tmp/cont-mutate.log:1019` | `crates/sim-ecu/src/lib.rs:582 [defn-/get_seed]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 982 | `tmp/cont-scan.log:1085` | `tmp/cont-mutate.log:1020` | `crates/sim-ecu/src/lib.rs:585 [defn-/get_seed]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 983 | `tmp/cont-scan.log:1086` | `tmp/cont-mutate.log:1021` | `crates/sim-ecu/src/lib.rs:585 [defn-/get_seed]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 984 | `tmp/cont-scan.log:1087` | `tmp/cont-mutate.log:1022` | `crates/sim-ecu/src/lib.rs:589 [defn-/get_seed]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 985 | `tmp/cont-scan.log:1088` | `tmp/cont-mutate.log:1023` | `crates/sim-ecu/src/lib.rs:606 [defn-/unlock]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 986 | `tmp/cont-scan.log:1089` | `tmp/cont-mutate.log:1024` | `crates/sim-ecu/src/lib.rs:606 [defn-/unlock]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 987 | `tmp/cont-scan.log:1090` | `tmp/cont-mutate.log:1025` | `crates/sim-ecu/src/lib.rs:606 [defn-/unlock]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 988 | `tmp/cont-scan.log:1091` | `tmp/cont-mutate.log:1026` | `crates/sim-ecu/src/lib.rs:609 [defn-/unlock]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 989 | `tmp/cont-scan.log:1092` | `tmp/cont-mutate.log:1027` | `crates/sim-ecu/src/lib.rs:617 [defn-/read_memory]` | `<= -> <` | `KILLED` | 真缺口已杀 |
| 990 | `tmp/cont-scan.log:1093` | `tmp/cont-mutate.log:1028` | `crates/sim-ecu/src/lib.rs:625 [defn-/write_memory]` | `false -> true` | `UNCOVERED` | 待拆 |
| 991 | `tmp/cont-scan.log:1094` | `tmp/cont-mutate.log:1029` | `crates/sim-ecu/src/lib.rs:628 [defn-/write_memory]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 992 | `tmp/cont-scan.log:1095` | `tmp/cont-mutate.log:1030` | `crates/sim-ecu/src/lib.rs:629 [defn-/write_memory]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 993 | `tmp/cont-scan.log:1096` | `tmp/cont-mutate.log:1031` | `crates/sim-ecu/src/lib.rs:632 [defn-/write_memory]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 994 | `tmp/cont-scan.log:1097` | `tmp/cont-mutate.log:1032` | `crates/sim-ecu/src/lib.rs:678 [defn/serve_with_metrics]` | `+ -> -` | `SURVIVED` | 待拆 |
| 995 | `tmp/cont-scan.log:1098` | `tmp/cont-mutate.log:1033` | `crates/sim-ecu/src/lib.rs:729 [defn/serve_udp]` | `+ -> -` | `SURVIVED` | 待拆 |
| 996 | `tmp/cont-scan.log:1099` | `tmp/cont-mutate.log:1034` | `crates/sim-ecu/src/lib.rs:732 [defn/serve_udp]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 997 | `tmp/cont-scan.log:1100` | `tmp/cont-mutate.log:1035` | `crates/sim-ecu/src/lib.rs:745 [defn/serve_udp]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 998 | `tmp/cont-scan.log:1101` | `tmp/cont-mutate.log:1036` | `crates/sim-ecu/src/lib.rs:754 [defn/serve_udp]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 999 | `tmp/cont-scan.log:1102` | `tmp/cont-mutate.log:1037` | `crates/sim-ecu/src/lib.rs:763 [defn/serve_udp]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 1000 | `tmp/cont-scan.log:1103` | `tmp/cont-mutate.log:1038` | `crates/sim-ecu/src/lib.rs:766 [defn/serve_udp]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 1001 | `tmp/cont-scan.log:1104` | `tmp/cont-mutate.log:1039` | `crates/sim-ecu/src/lib.rs:768 [defn/serve_udp]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1002 | `tmp/cont-scan.log:1105` | `tmp/cont-mutate.log:1040` | `crates/sim-ecu/src/lib.rs:788 [defn-/emit_daq]` | `> -> >=` | `SURVIVED` | 待拆 |
| 1003 | `tmp/cont-scan.log:1106` | `tmp/cont-mutate.log:1041` | `crates/sim-ecu/src/lib.rs:788 [defn-/emit_daq]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1004 | `tmp/cont-scan.log:1107` | `tmp/cont-mutate.log:1042` | `crates/sim-ecu/src/lib.rs:794 [defn-/emit_daq]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 1005 | `tmp/cont-scan.log:1108` | `tmp/cont-mutate.log:1043` | `crates/sim-ecu/src/lib.rs:796 [defn-/emit_daq]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1006 | `tmp/cont-scan.log:1109` | `tmp/cont-mutate.log:1044` | `crates/sim-ecu/src/lib.rs:808 [defn-/next_delay]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1007 | `tmp/cont-scan.log:1110` | `tmp/cont-mutate.log:1045` | `crates/sim-ecu/src/lib.rs:808 [defn-/next_delay]` | `* -> /` | `KILLED` | 真缺口已杀 |
| 1008 | `tmp/cont-scan.log:1111` | `tmp/cont-mutate.log:1046` | `crates/sim-ecu/src/lib.rs:809 [defn-/next_delay]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1009 | `tmp/cont-scan.log:1112` | `tmp/cont-mutate.log:1047` | `crates/sim-ecu/src/lib.rs:809 [defn-/next_delay]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1010 | `tmp/cont-scan.log:1113` | `tmp/cont-mutate.log:1048` | `crates/sim-ecu/src/lib.rs:810 [defn-/next_delay]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1011 | `tmp/cont-scan.log:1114` | `tmp/cont-mutate.log:1049` | `crates/sim-ecu/src/lib.rs:812 [defn-/next_delay]` | `+ -> -` | `SURVIVED` | 待拆 |
| 1012 | `tmp/cont-scan.log:1115` | `tmp/cont-mutate.log:1050` | `crates/sim-ecu/src/lib.rs:812 [defn-/next_delay]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 1013 | `tmp/cont-scan.log:1116` | `tmp/cont-mutate.log:1051` | `crates/sim-ecu/src/lib.rs:825 [defn-/new]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 1014 | `tmp/cont-scan.log:1117` | `tmp/cont-mutate.log:1052` | `crates/sim-ecu/src/lib.rs:829 [defn-/next]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1015 | `tmp/cont-scan.log:1118` | `tmp/cont-mutate.log:1053` | `crates/sim-ecu/src/lib.rs:830 [defn-/next]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1016 | `tmp/cont-scan.log:1119` | `tmp/cont-mutate.log:1054` | `crates/sim-ecu/src/lib.rs:833 [defn-/next]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1017 | `tmp/cont-scan.log:1120` | `tmp/cont-mutate.log:1055` | `crates/sim-ecu/src/lib.rs:842 [defn-/respond]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1018 | `tmp/cont-scan.log:1122` | `tmp/cont-mutate.log:1056` | `crates/sim-ecu/src/scenario.rs:62 [defn/once]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1019 | `tmp/cont-scan.log:1123` | `tmp/cont-mutate.log:1057` | `crates/sim-ecu/src/scenario.rs:170 [defn-/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1020 | `tmp/cont-scan.log:1124` | `tmp/cont-mutate.log:1058` | `crates/sim-ecu/src/scenario.rs:171 [defn-/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1021 | `tmp/cont-scan.log:1125` | `tmp/cont-mutate.log:1059` | `crates/sim-ecu/src/scenario.rs:177 [defn-/new]` | `false -> true` | `SURVIVED` | 待拆 |
| 1022 | `tmp/cont-scan.log:1126` | `tmp/cont-mutate.log:1060` | `crates/sim-ecu/src/scenario.rs:190 [defn-/disconnect]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 1023 | `tmp/cont-scan.log:1127` | `tmp/cont-mutate.log:1061` | `crates/sim-ecu/src/scenario.rs:194 [defn-/reconnect]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 1024 | `tmp/cont-scan.log:1128` | `tmp/cont-mutate.log:1062` | `crates/sim-ecu/src/scenario.rs:204 [defn-/next_fault]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1025 | `tmp/cont-scan.log:1129` | `tmp/cont-mutate.log:1063` | `crates/sim-ecu/src/scenario.rs:207 [defn-/next_fault]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1026 | `tmp/cont-scan.log:1130` | `tmp/cont-mutate.log:1064` | `crates/sim-ecu/src/scenario.rs:208 [defn-/next_fault]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 1027 | `tmp/cont-scan.log:1131` | `tmp/cont-mutate.log:1065` | `crates/sim-ecu/src/scenario.rs:208 [defn-/next_fault]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 1028 | `tmp/cont-scan.log:1132` | `tmp/cont-mutate.log:1066` | `crates/sim-ecu/src/scenario.rs:208 [defn-/next_fault]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 1029 | `tmp/cont-scan.log:1133` | `tmp/cont-mutate.log:1067` | `crates/sim-ecu/src/scenario.rs:208 [defn-/next_fault]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 1030 | `tmp/cont-scan.log:1134` | `tmp/cont-mutate.log:1068` | `crates/sim-ecu/src/scenario.rs:210 [defn-/next_fault]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1031 | `tmp/cont-scan.log:1136` | `tmp/cont-mutate.log:1070` | `crates/ui-gpui/src/desktop/curve.rs:47 [defn-/inner_padding]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1032 | `tmp/cont-scan.log:1137` | `tmp/cont-mutate.log:1071` | `crates/ui-gpui/src/desktop/curve.rs:70 [defn-/render]` | `> -> >=` | `UNCOVERED` | 待拆 |
| 1033 | `tmp/cont-scan.log:1138` | `tmp/cont-mutate.log:1072` | `crates/ui-gpui/src/desktop/curve.rs:70 [defn-/render]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1034 | `tmp/cont-scan.log:1139` | `tmp/cont-mutate.log:1073` | `crates/ui-gpui/src/desktop/curve.rs:91 [defn-/render]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1035 | `tmp/cont-scan.log:1140` | `tmp/cont-mutate.log:1074` | `crates/ui-gpui/src/desktop/curve.rs:91 [defn-/render]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1036 | `tmp/cont-scan.log:1141` | `tmp/cont-mutate.log:1075` | `crates/ui-gpui/src/desktop/curve.rs:176 [defn-/curve_lane]` | `delete -` | `UNCOVERED` | 待拆 |
| 1037 | `tmp/cont-scan.log:1142` | `tmp/cont-mutate.log:1076` | `crates/ui-gpui/src/desktop/curve.rs:226 [defn-/curve_lane]` | `< -> <=` | `UNCOVERED` | 待拆 |
| 1038 | `tmp/cont-scan.log:1143` | `tmp/cont-mutate.log:1077` | `crates/ui-gpui/src/desktop/curve.rs:238 [defn-/curve_lane]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1039 | `tmp/cont-scan.log:1144` | `tmp/cont-mutate.log:1078` | `crates/ui-gpui/src/desktop/curve.rs:239 [defn-/curve_lane]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1040 | `tmp/cont-scan.log:1145` | `tmp/cont-mutate.log:1079` | `crates/ui-gpui/src/desktop/curve.rs:242 [defn-/curve_lane]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1041 | `tmp/cont-scan.log:1146` | `tmp/cont-mutate.log:1080` | `crates/ui-gpui/src/desktop/curve.rs:242 [defn-/curve_lane]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1042 | `tmp/cont-scan.log:1147` | `tmp/cont-mutate.log:1081` | `crates/ui-gpui/src/desktop/curve.rs:243 [defn-/curve_lane]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1043 | `tmp/cont-scan.log:1148` | `tmp/cont-mutate.log:1082` | `crates/ui-gpui/src/desktop/curve.rs:246 [defn-/curve_lane]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1044 | `tmp/cont-scan.log:1149` | `tmp/cont-mutate.log:1083` | `crates/ui-gpui/src/desktop/curve.rs:247 [defn-/curve_lane]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1045 | `tmp/cont-scan.log:1150` | `tmp/cont-mutate.log:1084` | `crates/ui-gpui/src/desktop/curve.rs:250 [defn-/curve_lane]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1046 | `tmp/cont-scan.log:1151` | `tmp/cont-mutate.log:1085` | `crates/ui-gpui/src/desktop/curve.rs:252 [defn-/curve_lane]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1047 | `tmp/cont-scan.log:1152` | `tmp/cont-mutate.log:1086` | `crates/ui-gpui/src/desktop/curve.rs:253 [defn-/curve_lane]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1048 | `tmp/cont-scan.log:1153` | `tmp/cont-mutate.log:1087` | `crates/ui-gpui/src/desktop/curve.rs:288 [defn-/value_range]` | `delete !` | `UNCOVERED` | 待拆 |
| 1049 | `tmp/cont-scan.log:1154` | `tmp/cont-mutate.log:1088` | `crates/ui-gpui/src/desktop/curve.rs:294 [defn-/value_range]` | `<= -> <` | `UNCOVERED` | 待拆 |
| 1050 | `tmp/cont-scan.log:1155` | `tmp/cont-mutate.log:1089` | `crates/ui-gpui/src/desktop/curve.rs:298 [defn-/padded_domain]` | `- -> +` | `UNCOVERED` | 待拆 |
| 1051 | `tmp/cont-scan.log:1156` | `tmp/cont-mutate.log:1090` | `crates/ui-gpui/src/desktop/curve.rs:299 [defn-/padded_domain]` | `> -> >=` | `UNCOVERED` | 待拆 |
| 1052 | `tmp/cont-scan.log:1157` | `tmp/cont-mutate.log:1091` | `crates/ui-gpui/src/desktop/curve.rs:300 [defn-/padded_domain]` | `* -> /` | `UNCOVERED` | 待拆 |
| 1053 | `tmp/cont-scan.log:1158` | `tmp/cont-mutate.log:1092` | `crates/ui-gpui/src/desktop/curve.rs:302 [defn-/padded_domain]` | `* -> /` | `UNCOVERED` | 待拆 |
| 1054 | `tmp/cont-scan.log:1159` | `tmp/cont-mutate.log:1093` | `crates/ui-gpui/src/desktop/curve.rs:304 [defn-/padded_domain]` | `- -> +` | `UNCOVERED` | 待拆 |
| 1055 | `tmp/cont-scan.log:1160` | `tmp/cont-mutate.log:1094` | `crates/ui-gpui/src/desktop/curve.rs:304 [defn-/padded_domain]` | `+ -> -` | `UNCOVERED` | 待拆 |
| 1056 | `tmp/cont-scan.log:1161` | `tmp/cont-mutate.log:1095` | `crates/ui-gpui/src/desktop/curve.rs:309 [defn-/curve_color]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1057 | `tmp/cont-scan.log:1162` | `tmp/cont-mutate.log:1096` | `crates/ui-gpui/src/desktop/curve.rs:310 [defn-/curve_color]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1058 | `tmp/cont-scan.log:1164` | `tmp/cont-mutate.log:1098` | `crates/ui-gpui/src/desktop/editor.rs:38 [defn/show]` | `delete !` | `UNCOVERED` | 待拆 |
| 1059 | `tmp/cont-scan.log:1165` | `tmp/cont-mutate.log:1099` | `crates/ui-gpui/src/desktop/editor.rs:44 [defn/show]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1060 | `tmp/cont-scan.log:1166` | `tmp/cont-mutate.log:1100` | `crates/ui-gpui/src/desktop/editor.rs:114 [defn-/submit]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1061 | `tmp/cont-scan.log:1168` | `tmp/cont-mutate.log:1102` | `crates/ui-gpui/src/desktop/grid.rs:36 [defn/from_read]` | `\|\| -> &&` | `UNCOVERED` | 待拆 |
| 1062 | `tmp/cont-scan.log:1169` | `tmp/cont-mutate.log:1103` | `crates/ui-gpui/src/desktop/grid.rs:40 [defn/from_read]` | `> -> >=` | `UNCOVERED` | 待拆 |
| 1063 | `tmp/cont-scan.log:1170` | `tmp/cont-mutate.log:1104` | `crates/ui-gpui/src/desktop/grid.rs:47 [defn/from_read]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1064 | `tmp/cont-scan.log:1171` | `tmp/cont-mutate.log:1105` | `crates/ui-gpui/src/desktop/grid.rs:53 [defn/from_read]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1065 | `tmp/cont-scan.log:1172` | `tmp/cont-mutate.log:1106` | `crates/ui-gpui/src/desktop/grid.rs:53 [defn/from_read]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1066 | `tmp/cont-scan.log:1173` | `tmp/cont-mutate.log:1107` | `crates/ui-gpui/src/desktop/grid.rs:71 [defn/text]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1067 | `tmp/cont-scan.log:1174` | `tmp/cont-mutate.log:1108` | `crates/ui-gpui/src/desktop/grid.rs:76 [defn/text]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1068 | `tmp/cont-scan.log:1175` | `tmp/cont-mutate.log:1109` | `crates/ui-gpui/src/desktop/grid.rs:91 [defn/view]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1069 | `tmp/cont-scan.log:1177` | `tmp/cont-mutate.log:1111` | `crates/ui-gpui/src/desktop/mod.rs:50 [defn-/subscribe]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1070 | `tmp/cont-scan.log:1178` | `tmp/cont-mutate.log:1112` | `crates/ui-gpui/src/desktop/mod.rs:50 [defn-/subscribe]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1071 | `tmp/cont-scan.log:1179` | `tmp/cont-mutate.log:1113` | `crates/ui-gpui/src/desktop/mod.rs:93 [defn-/is_selected]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1072 | `tmp/cont-scan.log:1180` | `tmp/cont-mutate.log:1114` | `crates/ui-gpui/src/desktop/mod.rs:132 [defn-/new]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1073 | `tmp/cont-scan.log:1181` | `tmp/cont-mutate.log:1115` | `crates/ui-gpui/src/desktop/mod.rs:132 [defn-/new]` | `&& -> \|\|` | `UNCOVERED` | 待拆 |
| 1074 | `tmp/cont-scan.log:1182` | `tmp/cont-mutate.log:1116` | `crates/ui-gpui/src/desktop/mod.rs:132 [defn-/new]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1075 | `tmp/cont-scan.log:1183` | `tmp/cont-mutate.log:1117` | `crates/ui-gpui/src/desktop/mod.rs:139 [defn-/new]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1076 | `tmp/cont-scan.log:1184` | `tmp/cont-mutate.log:1118` | `crates/ui-gpui/src/desktop/mod.rs:155 [defn-/new]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1077 | `tmp/cont-scan.log:1185` | `tmp/cont-mutate.log:1119` | `crates/ui-gpui/src/desktop/mod.rs:222 [defn-/render]` | `delete !` | `UNCOVERED` | 待拆 |
| 1078 | `tmp/cont-scan.log:1186` | `tmp/cont-mutate.log:1120` | `crates/ui-gpui/src/desktop/mod.rs:245 [defn-/format_number]` | `delete !` | `UNCOVERED` | 待拆 |
| 1079 | `tmp/cont-scan.log:1187` | `tmp/cont-mutate.log:1121` | `crates/ui-gpui/src/desktop/mod.rs:248 [defn-/format_number]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1080 | `tmp/cont-scan.log:1188` | `tmp/cont-mutate.log:1122` | `crates/ui-gpui/src/desktop/mod.rs:253 [defn-/format_number]` | `delete !` | `UNCOVERED` | 待拆 |
| 1081 | `tmp/cont-scan.log:1189` | `tmp/cont-mutate.log:1123` | `crates/ui-gpui/src/desktop/mod.rs:290 [defn-/run]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1082 | `tmp/cont-scan.log:1191` | `tmp/cont-mutate.log:1125` | `crates/ui-gpui/src/desktop/settings.rs:28 [defn/new]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1083 | `tmp/cont-scan.log:1192` | `tmp/cont-mutate.log:1126` | `crates/ui-gpui/src/desktop/settings.rs:38 [defn-/send]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1084 | `tmp/cont-scan.log:1193` | `tmp/cont-mutate.log:1127` | `crates/ui-gpui/src/desktop/settings.rs:47 [defn-/send]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1085 | `tmp/cont-scan.log:1195` | `tmp/cont-mutate.log:1129` | `crates/ui-gpui/src/desktop/table.rs:30 [defn-/new]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1086 | `tmp/cont-scan.log:1196` | `tmp/cont-mutate.log:1130` | `crates/ui-gpui/src/desktop/table.rs:31 [defn-/new]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1087 | `tmp/cont-scan.log:1197` | `tmp/cont-mutate.log:1131` | `crates/ui-gpui/src/desktop/table.rs:32 [defn-/new]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1088 | `tmp/cont-scan.log:1198` | `tmp/cont-mutate.log:1132` | `crates/ui-gpui/src/desktop/table.rs:33 [defn-/new]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1089 | `tmp/cont-scan.log:1199` | `tmp/cont-mutate.log:1133` | `crates/ui-gpui/src/desktop/table.rs:34 [defn-/new]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1090 | `tmp/cont-scan.log:1200` | `tmp/cont-mutate.log:1134` | `crates/ui-gpui/src/desktop/table.rs:35 [defn-/new]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1091 | `tmp/cont-scan.log:1201` | `tmp/cont-mutate.log:1135` | `crates/ui-gpui/src/desktop/table.rs:36 [defn-/new]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1092 | `tmp/cont-scan.log:1202` | `tmp/cont-mutate.log:1136` | `crates/ui-gpui/src/desktop/table.rs:64 [defn-/inner_padding]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1093 | `tmp/cont-scan.log:1203` | `tmp/cont-mutate.log:1137` | `crates/ui-gpui/src/desktop/table.rs:83 [defn-/render]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1094 | `tmp/cont-scan.log:1204` | `tmp/cont-mutate.log:1138` | `crates/ui-gpui/src/desktop/table.rs:83 [defn-/render]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1095 | `tmp/cont-scan.log:1205` | `tmp/cont-mutate.log:1139` | `crates/ui-gpui/src/desktop/table.rs:115 [defn-/render]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1096 | `tmp/cont-scan.log:1206` | `tmp/cont-mutate.log:1140` | `crates/ui-gpui/src/desktop/table.rs:116 [defn-/render]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1097 | `tmp/cont-scan.log:1207` | `tmp/cont-mutate.log:1141` | `crates/ui-gpui/src/desktop/table.rs:117 [defn-/render]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1098 | `tmp/cont-scan.log:1208` | `tmp/cont-mutate.log:1142` | `crates/ui-gpui/src/desktop/table.rs:117 [defn-/render]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1099 | `tmp/cont-scan.log:1209` | `tmp/cont-mutate.log:1143` | `crates/ui-gpui/src/desktop/table.rs:139 [defn-/column]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1100 | `tmp/cont-scan.log:1210` | `tmp/cont-mutate.log:1144` | `crates/ui-gpui/src/desktop/table.rs:142 [defn-/column]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1101 | `tmp/cont-scan.log:1211` | `tmp/cont-mutate.log:1145` | `crates/ui-gpui/src/desktop/table.rs:143 [defn-/column]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1102 | `tmp/cont-scan.log:1212` | `tmp/cont-mutate.log:1146` | `crates/ui-gpui/src/desktop/table.rs:144 [defn-/column]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1103 | `tmp/cont-scan.log:1213` | `tmp/cont-mutate.log:1147` | `crates/ui-gpui/src/desktop/table.rs:146 [defn-/column]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1104 | `tmp/cont-scan.log:1214` | `tmp/cont-mutate.log:1148` | `crates/ui-gpui/src/desktop/table.rs:148 [defn-/column]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1105 | `tmp/cont-scan.log:1215` | `tmp/cont-mutate.log:1149` | `crates/ui-gpui/src/desktop/table.rs:149 [defn-/column]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1106 | `tmp/cont-scan.log:1216` | `tmp/cont-mutate.log:1150` | `crates/ui-gpui/src/desktop/table.rs:152 [defn-/column]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1107 | `tmp/cont-scan.log:1217` | `tmp/cont-mutate.log:1151` | `crates/ui-gpui/src/desktop/table.rs:153 [defn-/column]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1108 | `tmp/cont-scan.log:1218` | `tmp/cont-mutate.log:1152` | `crates/ui-gpui/src/desktop/table.rs:157 [defn-/column]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1109 | `tmp/cont-scan.log:1219` | `tmp/cont-mutate.log:1153` | `crates/ui-gpui/src/desktop/table.rs:158 [defn-/column]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1110 | `tmp/cont-scan.log:1220` | `tmp/cont-mutate.log:1154` | `crates/ui-gpui/src/desktop/table.rs:217 [defn-/render_td]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1111 | `tmp/cont-scan.log:1221` | `tmp/cont-mutate.log:1155` | `crates/ui-gpui/src/desktop/table.rs:235 [defn-/cell_label]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1112 | `tmp/cont-scan.log:1222` | `tmp/cont-mutate.log:1156` | `crates/ui-gpui/src/desktop/table.rs:241 [defn-/cell_label]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1113 | `tmp/cont-scan.log:1223` | `tmp/cont-mutate.log:1157` | `crates/ui-gpui/src/desktop/table.rs:250 [defn-/cell_label]` | `> -> >=` | `UNCOVERED` | 待拆 |
| 1114 | `tmp/cont-scan.log:1224` | `tmp/cont-mutate.log:1158` | `crates/ui-gpui/src/desktop/table.rs:250 [defn-/cell_label]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1115 | `tmp/cont-scan.log:1226` | `tmp/cont-mutate.log:1160` | `crates/ui-gpui/src/host.rs:26 [defn/start]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1116 | `tmp/cont-scan.log:1227` | `tmp/cont-mutate.log:1161` | `crates/ui-gpui/src/host.rs:26 [defn/start]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1117 | `tmp/cont-scan.log:1228` | `tmp/cont-mutate.log:1162` | `crates/ui-gpui/src/host.rs:29 [defn/start]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1118 | `tmp/cont-scan.log:1229` | `tmp/cont-mutate.log:1163` | `crates/ui-gpui/src/host.rs:32 [defn/start]` | `&& -> \|\|` | `UNCOVERED` | 待拆 |
| 1119 | `tmp/cont-scan.log:1230` | `tmp/cont-mutate.log:1164` | `crates/ui-gpui/src/host.rs:55 [defn/start]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1120 | `tmp/cont-scan.log:1231` | `tmp/cont-mutate.log:1165` | `crates/ui-gpui/src/host.rs:72 [defn/start]` | `+ -> -` | `UNCOVERED` | 待拆 |
| 1121 | `tmp/cont-scan.log:1232` | `tmp/cont-mutate.log:1166` | `crates/ui-gpui/src/host.rs:76 [defn/start]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1122 | `tmp/cont-scan.log:1233` | `tmp/cont-mutate.log:1167` | `crates/ui-gpui/src/host.rs:76 [defn/start]` | `\|\| -> &&` | `UNCOVERED` | 待拆 |
| 1123 | `tmp/cont-scan.log:1234` | `tmp/cont-mutate.log:1168` | `crates/ui-gpui/src/host.rs:76 [defn/start]` | `>= -> >` | `UNCOVERED` | 待拆 |
| 1124 | `tmp/cont-scan.log:1235` | `tmp/cont-mutate.log:1169` | `crates/ui-gpui/src/host.rs:89 [defn/start]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1125 | `tmp/cont-scan.log:1236` | `tmp/cont-mutate.log:1170` | `crates/ui-gpui/src/host.rs:98 [defn/start]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1126 | `tmp/cont-scan.log:1237` | `tmp/cont-mutate.log:1171` | `crates/ui-gpui/src/host.rs:102 [defn/start]` | `&& -> \|\|` | `UNCOVERED` | 待拆 |
| 1127 | `tmp/cont-scan.log:1238` | `tmp/cont-mutate.log:1172` | `crates/ui-gpui/src/host.rs:104 [defn/start]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1128 | `tmp/cont-scan.log:1243` | `tmp/cont-mutate.log:1173` | `crates/ui-tauri/src/main.rs:15 [defn-/main]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1129 | `tmp/cont-scan.log:1244` | `tmp/cont-mutate.log:1174` | `crates/ui-tauri/src/main.rs:54 [defn-/cancel]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1130 | `tmp/cont-scan.log:1245` | `tmp/cont-mutate.log:1175` | `crates/ui-tauri/src/main.rs:59 [defn-/cancel]` | `+ -> -` | `UNCOVERED` | 待拆 |
| 1131 | `tmp/cont-scan.log:1246` | `tmp/cont-mutate.log:1176` | `crates/ui-tauri/src/main.rs:60 [defn-/cancel]` | `delete !` | `UNCOVERED` | 待拆 |
| 1132 | `tmp/cont-scan.log:1247` | `tmp/cont-mutate.log:1177` | `crates/ui-tauri/src/main.rs:70 [defn-/cancel]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1133 | `tmp/cont-scan.log:1248` | `tmp/cont-mutate.log:1178` | `crates/ui-tauri/src/main.rs:78 [defn-/finish]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1134 | `tmp/cont-scan.log:1249` | `tmp/cont-mutate.log:1179` | `crates/ui-tauri/src/main.rs:104 [defn/run]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1135 | `tmp/cont-scan.log:1250` | `tmp/cont-mutate.log:1180` | `crates/ui-tauri/src/main.rs:180 [defn-/supervise]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1136 | `tmp/cont-scan.log:1251` | `tmp/cont-mutate.log:1181` | `crates/ui-tauri/src/main.rs:188 [defn-/supervise]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1137 | `tmp/cont-scan.log:1252` | `tmp/cont-mutate.log:1182` | `crates/ui-tauri/src/main.rs:207 [defn-/supervise]` | `false -> true` | `UNCOVERED` | 待拆 |
| 1138 | `tmp/cont-scan.log:1253` | `tmp/cont-mutate.log:1183` | `crates/ui-tauri/src/main.rs:222 [defn-/supervise]` | `delete !` | `UNCOVERED` | 待拆 |
| 1139 | `tmp/cont-scan.log:1254` | `tmp/cont-mutate.log:1184` | `crates/ui-tauri/src/main.rs:226 [defn-/supervise]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1140 | `tmp/cont-scan.log:1255` | `tmp/cont-mutate.log:1185` | `crates/ui-tauri/src/main.rs:313 [defn-/log]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1141 | `tmp/cont-scan.log:1256` | `tmp/cont-mutate.log:1186` | `crates/ui-tauri/src/main.rs:314 [defn-/log]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1142 | `tmp/cont-scan.log:1258` | `tmp/cont-mutate.log:1187` | `crates/ui-tauri/src/page.rs:40 [defn-/percent_encode]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 1143 | `tmp/cont-scan.log:1260` | `tmp/cont-mutate.log:1188` | `crates/workbench/src/lib.rs:79 [defn/apply]` | `delete !` | `SURVIVED` | 待拆 |
| 1144 | `tmp/cont-scan.log:1261` | `tmp/cont-mutate.log:1189` | `crates/workbench/src/lib.rs:80 [defn/apply]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1145 | `tmp/cont-scan.log:1262` | `tmp/cont-mutate.log:1190` | `crates/workbench/src/lib.rs:85 [defn/apply]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1146 | `tmp/cont-scan.log:1263` | `tmp/cont-mutate.log:1191` | `crates/workbench/src/lib.rs:108 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1147 | `tmp/cont-scan.log:1264` | `tmp/cont-mutate.log:1192` | `crates/workbench/src/lib.rs:109 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1148 | `tmp/cont-scan.log:1265` | `tmp/cont-mutate.log:1193` | `crates/workbench/src/lib.rs:118 [defn-/push]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 1149 | `tmp/cont-scan.log:1266` | `tmp/cont-mutate.log:1194` | `crates/workbench/src/lib.rs:118 [defn-/push]` | `delete !` | `KILLED` | 真缺口已杀 |
| 1150 | `tmp/cont-scan.log:1267` | `tmp/cont-mutate.log:1195` | `crates/workbench/src/lib.rs:119 [defn-/push]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 1151 | `tmp/cont-scan.log:1268` | `tmp/cont-mutate.log:1196` | `crates/workbench/src/lib.rs:130 [defn-/push]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1152 | `tmp/cont-scan.log:1269` | `tmp/cont-mutate.log:1197` | `crates/workbench/src/lib.rs:133 [defn-/push]` | `< -> <=` | `SURVIVED` | 待拆 |
| 1153 | `tmp/cont-scan.log:1270` | `tmp/cont-mutate.log:1198` | `crates/workbench/src/lib.rs:135 [defn-/push]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 1154 | `tmp/cont-scan.log:1271` | `tmp/cont-mutate.log:1199` | `crates/workbench/src/lib.rs:137 [defn-/push]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1155 | `tmp/cont-scan.log:1272` | `tmp/cont-mutate.log:1200` | `crates/workbench/src/lib.rs:141 [defn-/push]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 1156 | `tmp/cont-scan.log:1273` | `tmp/cont-mutate.log:1201` | `crates/workbench/src/lib.rs:151 [defn/toggle]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1157 | `tmp/cont-scan.log:1274` | `tmp/cont-mutate.log:1202` | `crates/workbench/src/lib.rs:153 [defn/toggle]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 1158 | `tmp/cont-scan.log:1275` | `tmp/cont-mutate.log:1203` | `crates/workbench/src/lib.rs:155 [defn/toggle]` | `delete !` | `KILLED` | 真缺口已杀 |
| 1159 | `tmp/cont-scan.log:1276` | `tmp/cont-mutate.log:1204` | `crates/workbench/src/lib.rs:156 [defn/toggle]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 1160 | `tmp/cont-scan.log:1277` | `tmp/cont-mutate.log:1205` | `crates/workbench/src/lib.rs:159 [defn/toggle]` | `true -> false` | `KILLED` | 真缺口已杀 |
| 1161 | `tmp/cont-scan.log:1278` | `tmp/cont-mutate.log:1206` | `crates/workbench/src/lib.rs:164 [defn/remove]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1162 | `tmp/cont-scan.log:1279` | `tmp/cont-mutate.log:1207` | `crates/workbench/src/lib.rs:179 [defn/curve]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1163 | `tmp/cont-scan.log:1280` | `tmp/cont-mutate.log:1208` | `crates/workbench/src/lib.rs:188 [defn/row_count]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1164 | `tmp/cont-scan.log:1281` | `tmp/cont-mutate.log:1209` | `crates/workbench/src/lib.rs:193 [defn/row]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1165 | `tmp/cont-scan.log:1283` | `tmp/cont-mutate.log:1211` | `crates/xcp-proto/benches/header_mode_unwrap_all.rs:15 [defn-/packet]` | `* -> /` | `UNCOVERED` | 待拆 |
| 1166 | `tmp/cont-scan.log:1284` | `tmp/cont-mutate.log:1212` | `crates/xcp-proto/benches/header_mode_unwrap_all.rs:15 [defn-/packet]` | `+ -> -` | `UNCOVERED` | 待拆 |
| 1167 | `tmp/cont-scan.log:1285` | `tmp/cont-mutate.log:1213` | `crates/xcp-proto/benches/header_mode_unwrap_all.rs:16 [defn-/packet]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1168 | `tmp/cont-scan.log:1286` | `tmp/cont-mutate.log:1214` | `crates/xcp-proto/benches/header_mode_unwrap_all.rs:18 [defn-/packet]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1169 | `tmp/cont-scan.log:1288` | `tmp/cont-mutate.log:1216` | `crates/xcp-proto/examples/craft-a-cro.rs:8 [defn-/main]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1170 | `tmp/cont-scan.log:1289` | `tmp/cont-mutate.log:1217` | `crates/xcp-proto/examples/craft-a-cro.rs:15 [defn-/main]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1171 | `tmp/cont-scan.log:1290` | `tmp/cont-mutate.log:1218` | `crates/xcp-proto/examples/craft-a-cro.rs:29 [defn-/main]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1172 | `tmp/cont-scan.log:1292` | `tmp/cont-mutate.log:1219` | `crates/xcp-proto/src/codec.rs:31 [defn-/align]` | `delete !` | `KILLED` | 真缺口已杀 |
| 1173 | `tmp/cont-scan.log:1293` | `tmp/cont-mutate.log:1220` | `crates/xcp-proto/src/codec.rs:32 [defn-/align]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1174 | `tmp/cont-scan.log:1294` | `tmp/cont-mutate.log:1221` | `crates/xcp-proto/src/codec.rs:38 [defn-/u8]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1175 | `tmp/cont-scan.log:1295` | `tmp/cont-mutate.log:1222` | `crates/xcp-proto/src/codec.rs:38 [defn-/u8]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 1176 | `tmp/cont-scan.log:1296` | `tmp/cont-mutate.log:1223` | `crates/xcp-proto/src/codec.rs:41 [defn-/u8]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1177 | `tmp/cont-scan.log:1297` | `tmp/cont-mutate.log:1224` | `crates/xcp-proto/src/codec.rs:48 [defn-/u16]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1178 | `tmp/cont-scan.log:1298` | `tmp/cont-mutate.log:1225` | `crates/xcp-proto/src/codec.rs:48 [defn-/u16]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1179 | `tmp/cont-scan.log:1299` | `tmp/cont-mutate.log:1226` | `crates/xcp-proto/src/codec.rs:54 [defn-/u32]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1180 | `tmp/cont-scan.log:1300` | `tmp/cont-mutate.log:1227` | `crates/xcp-proto/src/codec.rs:54 [defn-/u32]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1181 | `tmp/cont-scan.log:1301` | `tmp/cont-mutate.log:1228` | `crates/xcp-proto/src/codec.rs:58 [defn-/take]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1182 | `tmp/cont-scan.log:1302` | `tmp/cont-mutate.log:1229` | `crates/xcp-proto/src/codec.rs:59 [defn-/take]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 1183 | `tmp/cont-scan.log:1303` | `tmp/cont-mutate.log:1230` | `crates/xcp-proto/src/codec.rs:90 [defn-/align]` | `delete !` | `KILLED` | 真缺口已杀 |
| 1184 | `tmp/cont-scan.log:1304` | `tmp/cont-mutate.log:1231` | `crates/xcp-proto/src/codec.rs:91 [defn-/align]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1185 | `tmp/cont-scan.log:1306` | `tmp/cont-mutate.log:1232` | `crates/xcp-proto/src/command.rs:351 [defn/encode_max]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1186 | `tmp/cont-scan.log:1307` | `tmp/cont-mutate.log:1233` | `crates/xcp-proto/src/command.rs:365 [defn/encode_max]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1187 | `tmp/cont-scan.log:1308` | `tmp/cont-mutate.log:1234` | `crates/xcp-proto/src/command.rs:461 [defn/encode_max]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1188 | `tmp/cont-scan.log:1309` | `tmp/cont-mutate.log:1235` | `crates/xcp-proto/src/command.rs:470 [defn/encode_max]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 1189 | `tmp/cont-scan.log:1310` | `tmp/cont-mutate.log:1236` | `crates/xcp-proto/src/command.rs:482 [defn/decode]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1190 | `tmp/cont-scan.log:1311` | `tmp/cont-mutate.log:1237` | `crates/xcp-proto/src/command.rs:482 [defn/decode]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1191 | `tmp/cont-scan.log:1312` | `tmp/cont-mutate.log:1238` | `crates/xcp-proto/src/command.rs:484 [defn/decode]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1192 | `tmp/cont-scan.log:1313` | `tmp/cont-mutate.log:1239` | `crates/xcp-proto/src/command.rs:564 [defn/unlock_segment_len]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 1193 | `tmp/cont-scan.log:1314` | `tmp/cont-mutate.log:1240` | `crates/xcp-proto/src/command.rs:565 [defn/unlock_segment_len]` | `< -> <=` | `SURVIVED` | 待拆 |
| 1194 | `tmp/cont-scan.log:1316` | `tmp/cont-mutate.log:1241` | `crates/xcp-proto/src/dto_profile.rs:55 [defn/width]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1195 | `tmp/cont-scan.log:1317` | `tmp/cont-mutate.log:1242` | `crates/xcp-proto/src/dto_profile.rs:58 [defn/width]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1196 | `tmp/cont-scan.log:1318` | `tmp/cont-mutate.log:1243` | `crates/xcp-proto/src/dto_profile.rs:80 [defn/header_len]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1197 | `tmp/cont-scan.log:1319` | `tmp/cont-mutate.log:1244` | `crates/xcp-proto/src/dto_profile.rs:158 [defn/split]` | `delete !` | `KILLED` | 真缺口已杀 |
| 1198 | `tmp/cont-scan.log:1320` | `tmp/cont-mutate.log:1245` | `crates/xcp-proto/src/dto_profile.rs:161 [defn/split]` | `delete !` | `KILLED` | 真缺口已杀 |
| 1199 | `tmp/cont-scan.log:1321` | `tmp/cont-mutate.log:1246` | `crates/xcp-proto/src/dto_profile.rs:166 [defn/split]` | `delete !` | `KILLED` | 真缺口已杀 |
| 1200 | `tmp/cont-scan.log:1322` | `tmp/cont-mutate.log:1247` | `crates/xcp-proto/src/dto_profile.rs:166 [defn/split]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 1201 | `tmp/cont-scan.log:1323` | `tmp/cont-mutate.log:1248` | `crates/xcp-proto/src/dto_profile.rs:173 [defn/split]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 1202 | `tmp/cont-scan.log:1324` | `tmp/cont-mutate.log:1249` | `crates/xcp-proto/src/dto_profile.rs:182 [defn/split]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1203 | `tmp/cont-scan.log:1325` | `tmp/cont-mutate.log:1250` | `crates/xcp-proto/src/dto_profile.rs:188 [defn/split]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1204 | `tmp/cont-scan.log:1326` | `tmp/cont-mutate.log:1251` | `crates/xcp-proto/src/dto_profile.rs:191 [defn/split]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1205 | `tmp/cont-scan.log:1327` | `tmp/cont-mutate.log:1252` | `crates/xcp-proto/src/dto_profile.rs:191 [defn/split]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1206 | `tmp/cont-scan.log:1328` | `tmp/cont-mutate.log:1253` | `crates/xcp-proto/src/dto_profile.rs:195 [defn/split]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1207 | `tmp/cont-scan.log:1329` | `tmp/cont-mutate.log:1254` | `crates/xcp-proto/src/dto_profile.rs:218 [defn-/le_u32]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1208 | `tmp/cont-scan.log:1330` | `tmp/cont-mutate.log:1255` | `crates/xcp-proto/src/dto_profile.rs:313 [defn-/empty_message_is_short_even_for_the_standard_profile]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1209 | `tmp/cont-scan.log:1331` | `tmp/cont-mutate.log:1256` | `crates/xcp-proto/src/dto_profile.rs:314 [defn-/empty_message_is_short_even_for_the_standard_profile]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1210 | `tmp/cont-scan.log:1332` | `tmp/cont-mutate.log:1257` | `crates/xcp-proto/src/dto_profile.rs:367 [defn-/timestamp_wider_than_u32_is_rejected]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1211 | `tmp/cont-scan.log:1333` | `tmp/cont-mutate.log:1258` | `crates/xcp-proto/src/dto_profile.rs:377 [defn-/header_len_matches_the_walk]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1212 | `tmp/cont-scan.log:1335` | `tmp/cont-mutate.log:1259` | `crates/xcp-proto/src/ethernet.rs:31 [defn/wrap]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1213 | `tmp/cont-scan.log:1336` | `tmp/cont-mutate.log:1260` | `crates/xcp-proto/src/ethernet.rs:57 [defn/unwrap_all]` | `delete !` | `KILLED` | 真缺口已杀 |
| 1214 | `tmp/cont-scan.log:1337` | `tmp/cont-mutate.log:1261` | `crates/xcp-proto/src/ethernet.rs:59 [defn/unwrap_all]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1215 | `tmp/cont-scan.log:1338` | `tmp/cont-mutate.log:1262` | `crates/xcp-proto/src/ethernet.rs:78 [defn-/split_one]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1216 | `tmp/cont-scan.log:1339` | `tmp/cont-mutate.log:1263` | `crates/xcp-proto/src/ethernet.rs:78 [defn-/split_one]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1217 | `tmp/cont-scan.log:1340` | `tmp/cont-mutate.log:1264` | `crates/xcp-proto/src/ethernet.rs:81 [defn-/split_one]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 1218 | `tmp/cont-scan.log:1342` | `tmp/cont-mutate.log:1265` | `crates/xcp-proto/src/lib.rs:71 [defn/parse]` | `<= -> <` | `KILLED` | 真缺口已杀 |
| 1219 | `tmp/cont-scan.log:1343` | `tmp/cont-mutate.log:1266` | `crates/xcp-proto/src/lib.rs:73 [defn/parse]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1220 | `tmp/cont-scan.log:1344` | `tmp/cont-mutate.log:1267` | `crates/xcp-proto/src/lib.rs:97 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1221 | `tmp/cont-scan.log:1345` | `tmp/cont-mutate.log:1268` | `crates/xcp-proto/src/lib.rs:105 [defn/allocate]` | `<= -> <` | `SURVIVED` | 待拆 |
| 1222 | `tmp/cont-scan.log:1346` | `tmp/cont-mutate.log:1269` | `crates/xcp-proto/src/lib.rs:106 [defn/allocate]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1223 | `tmp/cont-scan.log:1347` | `tmp/cont-mutate.log:1270` | `crates/xcp-proto/src/lib.rs:106 [defn/allocate]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1224 | `tmp/cont-scan.log:1348` | `tmp/cont-mutate.log:1271` | `crates/xcp-proto/src/lib.rs:109 [defn/allocate]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1225 | `tmp/cont-scan.log:1349` | `tmp/cont-mutate.log:1272` | `crates/xcp-proto/src/lib.rs:109 [defn/allocate]` | `- -> +` | `KILLED` | 真缺口已杀 |
| 1226 | `tmp/cont-scan.log:1350` | `tmp/cont-mutate.log:1273` | `crates/xcp-proto/src/lib.rs:109 [defn/allocate]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1227 | `tmp/cont-scan.log:1351` | `tmp/cont-mutate.log:1274` | `crates/xcp-proto/src/lib.rs:110 [defn/allocate]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 1228 | `tmp/cont-scan.log:1352` | `tmp/cont-mutate.log:1275` | `crates/xcp-proto/src/lib.rs:113 [defn/allocate]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1229 | `tmp/cont-scan.log:1353` | `tmp/cont-mutate.log:1276` | `crates/xcp-proto/src/lib.rs:113 [defn/allocate]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1230 | `tmp/cont-scan.log:1354` | `tmp/cont-mutate.log:1277` | `crates/xcp-proto/src/lib.rs:320 [defn/decode]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1231 | `tmp/cont-scan.log:1355` | `tmp/cont-mutate.log:1278` | `crates/xcp-proto/src/lib.rs:320 [defn/decode]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1232 | `tmp/cont-scan.log:1356` | `tmp/cont-mutate.log:1279` | `crates/xcp-proto/src/lib.rs:323 [defn/decode]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1233 | `tmp/cont-scan.log:1357` | `tmp/cont-mutate.log:1280` | `crates/xcp-proto/src/lib.rs:327 [defn/decode]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1234 | `tmp/cont-scan.log:1358` | `tmp/cont-mutate.log:1281` | `crates/xcp-proto/src/lib.rs:328 [defn/decode]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1235 | `tmp/cont-scan.log:1360` | `tmp/cont-mutate.log:1282` | `crates/xcp-proto/src/protection.rs:37 [defn-/key]` | `delete !` | `KILLED` | 真缺口已杀 |
| 1236 | `tmp/cont-scan.log:1362` | `tmp/cont-mutate.log:1284` | `crates/xcp/benches/daq_layout_decode.rs:18 [defn-/bench_decode]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1237 | `tmp/cont-scan.log:1363` | `tmp/cont-mutate.log:1285` | `crates/xcp/benches/daq_layout_decode.rs:20 [defn-/bench_decode]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1238 | `tmp/cont-scan.log:1364` | `tmp/cont-mutate.log:1286` | `crates/xcp/benches/daq_layout_decode.rs:25 [defn-/bench_decode]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1239 | `tmp/cont-scan.log:1366` | `tmp/cont-mutate.log:1288` | `crates/xcp/src/can.rs:115 [defn-/plan_daq]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1240 | `tmp/cont-scan.log:1367` | `tmp/cont-mutate.log:1289` | `crates/xcp/src/can.rs:115 [defn-/plan_daq]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1241 | `tmp/cont-scan.log:1368` | `tmp/cont-mutate.log:1290` | `crates/xcp/src/can.rs:123 [defn-/plan_daq]` | `> -> >=` | `SURVIVED` | 待拆 |
| 1242 | `tmp/cont-scan.log:1369` | `tmp/cont-mutate.log:1291` | `crates/xcp/src/can.rs:140 [defn-/plan_daq]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1243 | `tmp/cont-scan.log:1370` | `tmp/cont-mutate.log:1292` | `crates/xcp/src/can.rs:140 [defn-/plan_daq]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1244 | `tmp/cont-scan.log:1371` | `tmp/cont-mutate.log:1293` | `crates/xcp/src/can.rs:152 [defn-/plan_daq]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1245 | `tmp/cont-scan.log:1372` | `tmp/cont-mutate.log:1294` | `crates/xcp/src/can.rs:189 [defn-/transact]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1246 | `tmp/cont-scan.log:1373` | `tmp/cont-mutate.log:1295` | `crates/xcp/src/can.rs:208 [defn-/command_frame]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 1247 | `tmp/cont-scan.log:1374` | `tmp/cont-mutate.log:1296` | `crates/xcp/src/can.rs:208 [defn-/command_frame]` | `< -> <=` | `SURVIVED` | 待拆 |
| 1248 | `tmp/cont-scan.log:1375` | `tmp/cont-mutate.log:1297` | `crates/xcp/src/can.rs:209 [defn-/command_frame]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1249 | `tmp/cont-scan.log:1376` | `tmp/cont-mutate.log:1298` | `crates/xcp/src/can.rs:229 [defn-/frame_width]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 1250 | `tmp/cont-scan.log:1377` | `tmp/cont-mutate.log:1299` | `crates/xcp/src/can.rs:237 [defn-/await_answer]` | `+ -> -` | `SURVIVED` | 待拆 |
| 1251 | `tmp/cont-scan.log:1378` | `tmp/cont-mutate.log:1300` | `crates/xcp/src/can.rs:247 [defn-/await_answer]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1252 | `tmp/cont-scan.log:1379` | `tmp/cont-mutate.log:1301` | `crates/xcp/src/can.rs:274 [defn-/decode_answer]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1253 | `tmp/cont-scan.log:1380` | `tmp/cont-mutate.log:1302` | `crates/xcp/src/can.rs:275 [defn-/decode_answer]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1254 | `tmp/cont-scan.log:1381` | `tmp/cont-mutate.log:1303` | `crates/xcp/src/can.rs:275 [defn-/decode_answer]` | `&& -> \|\|` | `KILLED` | 真缺口已杀 |
| 1255 | `tmp/cont-scan.log:1382` | `tmp/cont-mutate.log:1304` | `crates/xcp/src/can.rs:275 [defn-/decode_answer]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1256 | `tmp/cont-scan.log:1383` | `tmp/cont-mutate.log:1305` | `crates/xcp/src/can.rs:332 [defn-/status]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1257 | `tmp/cont-scan.log:1384` | `tmp/cont-mutate.log:1306` | `crates/xcp/src/can.rs:332 [defn-/status]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 1258 | `tmp/cont-scan.log:1385` | `tmp/cont-mutate.log:1307` | `crates/xcp/src/can.rs:332 [defn-/status]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1259 | `tmp/cont-scan.log:1386` | `tmp/cont-mutate.log:1308` | `crates/xcp/src/can.rs:333 [defn-/status]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1260 | `tmp/cont-scan.log:1387` | `tmp/cont-mutate.log:1309` | `crates/xcp/src/can.rs:345 [defn-/read]` | `<= -> <` | `UNCOVERED` | 待拆 |
| 1261 | `tmp/cont-scan.log:1388` | `tmp/cont-mutate.log:1310` | `crates/xcp/src/can.rs:349 [defn-/read]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1262 | `tmp/cont-scan.log:1389` | `tmp/cont-mutate.log:1311` | `crates/xcp/src/can.rs:358 [defn-/read]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1263 | `tmp/cont-scan.log:1390` | `tmp/cont-mutate.log:1312` | `crates/xcp/src/can.rs:364 [defn-/read]` | `< -> <=` | `UNCOVERED` | 待拆 |
| 1264 | `tmp/cont-scan.log:1391` | `tmp/cont-mutate.log:1313` | `crates/xcp/src/can.rs:365 [defn-/read]` | `- -> +` | `UNCOVERED` | 待拆 |
| 1265 | `tmp/cont-scan.log:1392` | `tmp/cont-mutate.log:1314` | `crates/xcp/src/can.rs:387 [defn-/write]` | `<= -> <` | `UNCOVERED` | 待拆 |
| 1266 | `tmp/cont-scan.log:1393` | `tmp/cont-mutate.log:1315` | `crates/xcp/src/can.rs:390 [defn-/write]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1267 | `tmp/cont-scan.log:1394` | `tmp/cont-mutate.log:1316` | `crates/xcp/src/can.rs:397 [defn-/write]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1268 | `tmp/cont-scan.log:1395` | `tmp/cont-mutate.log:1317` | `crates/xcp/src/can.rs:416 [defn-/cal_page]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1269 | `tmp/cont-scan.log:1396` | `tmp/cont-mutate.log:1318` | `crates/xcp/src/can.rs:417 [defn-/cal_page]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1270 | `tmp/cont-scan.log:1397` | `tmp/cont-mutate.log:1319` | `crates/xcp/src/can.rs:428 [defn-/cal_page]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1271 | `tmp/cont-scan.log:1398` | `tmp/cont-mutate.log:1320` | `crates/xcp/src/can.rs:449 [defn-/set_cal_page]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1272 | `tmp/cont-scan.log:1399` | `tmp/cont-mutate.log:1321` | `crates/xcp/src/can.rs:450 [defn-/set_cal_page]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1273 | `tmp/cont-scan.log:1400` | `tmp/cont-mutate.log:1322` | `crates/xcp/src/can.rs:456 [defn-/set_cal_page]` | `!= -> ==` | `UNCOVERED` | 待拆 |
| 1274 | `tmp/cont-scan.log:1401` | `tmp/cont-mutate.log:1323` | `crates/xcp/src/can.rs:471 [defn-/unlock]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1275 | `tmp/cont-scan.log:1402` | `tmp/cont-mutate.log:1324` | `crates/xcp/src/can.rs:480 [defn-/unlock]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1276 | `tmp/cont-scan.log:1403` | `tmp/cont-mutate.log:1325` | `crates/xcp/src/can.rs:480 [defn-/unlock]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1277 | `tmp/cont-scan.log:1404` | `tmp/cont-mutate.log:1326` | `crates/xcp/src/can.rs:484 [defn-/unlock]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1278 | `tmp/cont-scan.log:1405` | `tmp/cont-mutate.log:1327` | `crates/xcp/src/can.rs:484 [defn-/unlock]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1279 | `tmp/cont-scan.log:1406` | `tmp/cont-mutate.log:1328` | `crates/xcp/src/can.rs:484 [defn-/unlock]` | `+ -> -` | `UNCOVERED` | 待拆 |
| 1280 | `tmp/cont-scan.log:1407` | `tmp/cont-mutate.log:1329` | `crates/xcp/src/can.rs:490 [defn-/unlock]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1281 | `tmp/cont-scan.log:1408` | `tmp/cont-mutate.log:1330` | `crates/xcp/src/can.rs:496 [defn-/unlock]` | `\|\| -> &&` | `UNCOVERED` | 待拆 |
| 1282 | `tmp/cont-scan.log:1409` | `tmp/cont-mutate.log:1331` | `crates/xcp/src/can.rs:496 [defn-/unlock]` | `> -> >=` | `UNCOVERED` | 待拆 |
| 1283 | `tmp/cont-scan.log:1410` | `tmp/cont-mutate.log:1332` | `crates/xcp/src/can.rs:496 [defn-/unlock]` | `- -> +` | `UNCOVERED` | 待拆 |
| 1284 | `tmp/cont-scan.log:1411` | `tmp/cont-mutate.log:1333` | `crates/xcp/src/can.rs:514 [defn-/unlock]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1285 | `tmp/cont-scan.log:1412` | `tmp/cont-mutate.log:1334` | `crates/xcp/src/can.rs:515 [defn-/unlock]` | `== -> !=` | `UNCOVERED` | 待拆 |
| 1286 | `tmp/cont-scan.log:1413` | `tmp/cont-mutate.log:1335` | `crates/xcp/src/can.rs:515 [defn-/unlock]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1287 | `tmp/cont-scan.log:1414` | `tmp/cont-mutate.log:1336` | `crates/xcp/src/can.rs:534 [defn-/daq_events]` | `0 -> 1` | `UNCOVERED` | 待拆 |
| 1288 | `tmp/cont-scan.log:1415` | `tmp/cont-mutate.log:1337` | `crates/xcp/src/can.rs:579 [defn-/upload_name_cap]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1289 | `tmp/cont-scan.log:1416` | `tmp/cont-mutate.log:1338` | `crates/xcp/src/can.rs:609 [defn-/download_capacity]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1290 | `tmp/cont-scan.log:1417` | `tmp/cont-mutate.log:1339` | `crates/xcp/src/can.rs:609 [defn-/download_capacity]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1291 | `tmp/cont-scan.log:1418` | `tmp/cont-mutate.log:1340` | `crates/xcp/src/can.rs:633 [defn-/verify]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1292 | `tmp/cont-scan.log:1419` | `tmp/cont-mutate.log:1341` | `crates/xcp/src/can.rs:636 [defn-/verify]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1293 | `tmp/cont-scan.log:1420` | `tmp/cont-mutate.log:1342` | `crates/xcp/src/can.rs:637 [defn-/verify]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1294 | `tmp/cont-scan.log:1421` | `tmp/cont-mutate.log:1343` | `crates/xcp/src/can.rs:638 [defn-/verify]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1295 | `tmp/cont-scan.log:1422` | `tmp/cont-mutate.log:1344` | `crates/xcp/src/can.rs:690 [defn-/write_entries]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1296 | `tmp/cont-scan.log:1423` | `tmp/cont-mutate.log:1345` | `crates/xcp/src/can.rs:695 [defn-/write_entries]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1297 | `tmp/cont-scan.log:1424` | `tmp/cont-mutate.log:1346` | `crates/xcp/src/can.rs:705 [defn-/write_entries]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1298 | `tmp/cont-scan.log:1425` | `tmp/cont-mutate.log:1347` | `crates/xcp/src/can.rs:714 [defn-/write_entries]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1299 | `tmp/cont-scan.log:1426` | `tmp/cont-mutate.log:1348` | `crates/xcp/src/can.rs:736 [defn-/start_and_map]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 1300 | `tmp/cont-scan.log:1427` | `tmp/cont-mutate.log:1349` | `crates/xcp/src/can.rs:748 [defn-/start_and_map]` | `delete !` | `UNCOVERED` | 待拆 |
| 1301 | `tmp/cont-scan.log:1428` | `tmp/cont-mutate.log:1350` | `crates/xcp/src/can.rs:751 [defn-/start_and_map]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1302 | `tmp/cont-scan.log:1429` | `tmp/cont-mutate.log:1351` | `crates/xcp/src/can.rs:764 [defn-/start_and_map]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1303 | `tmp/cont-scan.log:1430` | `tmp/cont-mutate.log:1352` | `crates/xcp/src/can.rs:775 [defn-/start_and_map]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1304 | `tmp/cont-scan.log:1431` | `tmp/cont-mutate.log:1353` | `crates/xcp/src/can.rs:782 [defn-/start_and_map]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1305 | `tmp/cont-scan.log:1432` | `tmp/cont-mutate.log:1354` | `crates/xcp/src/can.rs:790 [defn-/start_list]` | `1 -> 0` | `SURVIVED` | 待拆 |
| 1306 | `tmp/cont-scan.log:1433` | `tmp/cont-mutate.log:1355` | `crates/xcp/src/can.rs:805 [defn-/first_pid]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 1307 | `tmp/cont-scan.log:1434` | `tmp/cont-mutate.log:1356` | `crates/xcp/src/can.rs:817 [defn-/take_exact]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 1308 | `tmp/cont-scan.log:1435` | `tmp/cont-mutate.log:1357` | `crates/xcp/src/can.rs:868 [defn-/parse_event_summary]` | `< -> <=` | `KILLED` | 真缺口已杀 |
| 1309 | `tmp/cont-scan.log:1436` | `tmp/cont-mutate.log:1358` | `crates/xcp/src/can.rs:876 [defn-/parse_event_summary]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1310 | `tmp/cont-scan.log:1437` | `tmp/cont-mutate.log:1359` | `crates/xcp/src/can.rs:877 [defn-/parse_event_summary]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1311 | `tmp/cont-scan.log:1438` | `tmp/cont-mutate.log:1360` | `crates/xcp/src/can.rs:878 [defn-/parse_event_summary]` | `!= -> ==` | `KILLED` | 真缺口已杀 |
| 1312 | `tmp/cont-scan.log:1439` | `tmp/cont-mutate.log:1361` | `crates/xcp/src/can.rs:878 [defn-/parse_event_summary]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1313 | `tmp/cont-scan.log:1440` | `tmp/cont-mutate.log:1362` | `crates/xcp/src/can.rs:879 [defn-/parse_event_summary]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1314 | `tmp/cont-scan.log:1441` | `tmp/cont-mutate.log:1363` | `crates/xcp/src/can.rs:880 [defn-/parse_event_summary]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1315 | `tmp/cont-scan.log:1442` | `tmp/cont-mutate.log:1364` | `crates/xcp/src/can.rs:886 [defn-/name_before_terminator]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1316 | `tmp/cont-scan.log:1443` | `tmp/cont-mutate.log:1365` | `crates/xcp/src/can.rs:886 [defn-/name_before_terminator]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1317 | `tmp/cont-scan.log:1444` | `tmp/cont-mutate.log:1366` | `crates/xcp/src/can.rs:895 [defn-/parse_connect_info]` | `< -> <=` | `SURVIVED` | 待拆 |
| 1318 | `tmp/cont-scan.log:1445` | `tmp/cont-mutate.log:1367` | `crates/xcp/src/can.rs:904 [defn-/parse_connect_info]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1319 | `tmp/cont-scan.log:1446` | `tmp/cont-mutate.log:1368` | `crates/xcp/src/can.rs:904 [defn-/parse_connect_info]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1320 | `tmp/cont-scan.log:1447` | `tmp/cont-mutate.log:1369` | `crates/xcp/src/can.rs:914 [defn-/parse_connect_info]` | `>= -> >` | `KILLED` | 真缺口已杀 |
| 1321 | `tmp/cont-scan.log:1448` | `tmp/cont-mutate.log:1370` | `crates/xcp/src/can.rs:914 [defn-/parse_connect_info]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1322 | `tmp/cont-scan.log:1449` | `tmp/cont-mutate.log:1371` | `crates/xcp/src/can.rs:915 [defn-/parse_connect_info]` | `>= -> >` | `KILLED` | 真缺口已杀 |
| 1323 | `tmp/cont-scan.log:1450` | `tmp/cont-mutate.log:1372` | `crates/xcp/src/can.rs:915 [defn-/parse_connect_info]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1324 | `tmp/cont-scan.log:1451` | `tmp/cont-mutate.log:1373` | `crates/xcp/src/can.rs:917 [defn-/parse_connect_info]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1325 | `tmp/cont-scan.log:1452` | `tmp/cont-mutate.log:1374` | `crates/xcp/src/can.rs:918 [defn-/parse_connect_info]` | `1 -> 0` | `KILLED` | 真缺口已杀 |
| 1326 | `tmp/cont-scan.log:1455` | `tmp/cont-mutate.log:1375` | `crates/xcp/src/daq.rs:48 [defn/new]` | `\|\| -> &&` | `KILLED` | 真缺口已杀 |
| 1327 | `tmp/cont-scan.log:1456` | `tmp/cont-mutate.log:1376` | `crates/xcp/src/daq.rs:48 [defn/new]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1328 | `tmp/cont-scan.log:1457` | `tmp/cont-mutate.log:1377` | `crates/xcp/src/daq.rs:48 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1329 | `tmp/cont-scan.log:1458` | `tmp/cont-mutate.log:1378` | `crates/xcp/src/daq.rs:55 [defn/new]` | `false -> true` | `KILLED` | 真缺口已杀 |
| 1330 | `tmp/cont-scan.log:1459` | `tmp/cont-mutate.log:1379` | `crates/xcp/src/daq.rs:56 [defn/new]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1331 | `tmp/cont-scan.log:1460` | `tmp/cont-mutate.log:1380` | `crates/xcp/src/daq.rs:62 [defn/with_timestamp]` | `true -> false` | `UNCOVERED` | 待拆 |
| 1332 | `tmp/cont-scan.log:1461` | `tmp/cont-mutate.log:1381` | `crates/xcp/src/daq.rs:99 [defn/insert_odt]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1333 | `tmp/cont-scan.log:1462` | `tmp/cont-mutate.log:1382` | `crates/xcp/src/daq.rs:126 [defn/absolute_pid]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1334 | `tmp/cont-scan.log:1463` | `tmp/cont-mutate.log:1383` | `crates/xcp/src/daq.rs:128 [defn/absolute_pid]` | `<= -> <` | `KILLED` | 真缺口已杀 |
| 1335 | `tmp/cont-scan.log:1464` | `tmp/cont-mutate.log:1384` | `crates/xcp/src/daq.rs:153 [defn/decode]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1336 | `tmp/cont-scan.log:1465` | `tmp/cont-mutate.log:1385` | `crates/xcp/src/daq.rs:183 [defn-/plan_odts]` | `== -> !=` | `KILLED` | 真缺口已杀 |
| 1337 | `tmp/cont-scan.log:1466` | `tmp/cont-mutate.log:1386` | `crates/xcp/src/daq.rs:183 [defn-/plan_odts]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1338 | `tmp/cont-scan.log:1467` | `tmp/cont-mutate.log:1387` | `crates/xcp/src/daq.rs:196 [defn-/plan_odts]` | `> -> >=` | `SURVIVED` | 待拆 |
| 1339 | `tmp/cont-scan.log:1468` | `tmp/cont-mutate.log:1388` | `crates/xcp/src/daq.rs:207 [defn-/plan_odts]` | `+ -> -` | `KILLED` | 真缺口已杀 |
| 1340 | `tmp/cont-scan.log:1469` | `tmp/cont-mutate.log:1389` | `crates/xcp/src/daq.rs:207 [defn-/plan_odts]` | `> -> >=` | `KILLED` | 真缺口已杀 |
| 1341 | `tmp/cont-scan.log:1470` | `tmp/cont-mutate.log:1390` | `crates/xcp/src/daq.rs:209 [defn-/plan_odts]` | `0 -> 1` | `KILLED` | 真缺口已杀 |
| 1342 | `tmp/cont-scan.log:1471` | `tmp/cont-mutate.log:1391` | `crates/xcp/src/daq.rs:214 [defn-/plan_odts]` | `delete !` | `KILLED` | 真缺口已杀 |
| 1343 | `tmp/cont-scan.log:1473` | `tmp/cont-mutate.log:1392` | `crates/xcp/src/eth.rs:48 [defn/open]` | `0 -> 1` | `SURVIVED` | 待拆 |
| 1344 | `tmp/cont-scan.log:1474` | `tmp/cont-mutate.log:1393` | `crates/xcp/src/eth.rs:75 [defn-/send]` | `1 -> 0` | `UNCOVERED` | 待拆 |
| 1345 | `tmp/cont-scan.log:1475` | `tmp/cont-mutate.log:1394` | `crates/xcp/src/eth.rs:82 [defn-/send]` | `!= -> ==` | `UNCOVERED` | 待拆 |

<!-- M5-18 逐项三态归档结束 -->
