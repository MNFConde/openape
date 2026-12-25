//! 各后端共用的适配测试向量（M9-03.05）。
//!
//! 一组向量覆盖：端序与缩放、复用选择（含选择器缺失与"原值 vs 物理值"两种错法）、
//! 标准与私有 DTO、多 ODT、有限状态超时、畸形包与越权意图。期望值全部来自手算与
//! `cal-core` 的独立对照，不由脚本自己算。另附**故意改错**的脚本（端序、复用条件、
//! 选择器缺失、物理值比选择器），正确实现必须能识别它们。

use crate::abi::{BatchIn, DtoIn, RawFrameIn, SignalIn};

/// 向量脚本的默认变异标记。
pub const NO_MUTATION: &str = "none";

/// 向量脚本：通用位提取（小端/锯齿序大端）、复用选择、私有 DTO、超时状态机。
///
/// 脚本自己带映射表——真实转接脚本也是自己声明要解哪些字段，宿主只给原始帧
/// 与 DTO。`MUTATION` 一行是给"改错实现"测试留的钩子，正常路径恒为 `none`。
pub const VECTOR_SCRIPT: &str = r#"
local MUTATION = "none"
state_version = 1

local FIELDS = {
  { key = "rpm",       kind = "frame", can_id = 0x123, frame_len = 2, start = 0,  width = 16, le = true,  signed = false, scale = 0.5,  offset = 3.0 },
  { key = "rpm_be",    kind = "frame", can_id = 0x124, frame_len = 2, start = 7,  width = 16, le = false, signed = false, scale = 0.5,  offset = 3.0 },
  { key = "torque_raw",kind = "frame", can_id = 0x125, frame_len = 2, start = 0,  width = 16, le = true,  signed = true,  scale = 1.0,  offset = 0.0 },
  { key = "unaligned", kind = "frame", can_id = 0x126, frame_len = 2, start = 4,  width = 12, le = true,  signed = false, scale = 1.0,  offset = 0.0 },
  { key = "mode",      kind = "frame", can_id = 0x127, frame_len = 3, start = 0,  width = 8,  le = true,  signed = false, scale = 1.0,  offset = 0.0 },
  { key = "torque",    kind = "frame", can_id = 0x127, frame_len = 3, start = 8,  width = 16, le = true,  signed = false, scale = 1.0,  offset = 0.0, mux_key = "mode", mux_value = 2 },
  -- 选择器与复用字段在**两帧**上、且选择器带非 1 缩放/偏置：这样"选择器缺失"
  -- 与"拿缩放后的物理值去比选择器"两种错法才分别能被打出来。
  { key = "sel",       kind = "frame", can_id = 0x128, frame_len = 1, start = 0,  width = 8,  le = true,  signed = false, scale = 2.0,  offset = 1.0 },
  { key = "muxed",     kind = "frame", can_id = 0x129, frame_len = 2, start = 0,  width = 16, le = true,  signed = false, scale = 1.0,  offset = 0.0, mux_key = "sel", mux_value = 3 },
  { key = "ohm",       kind = "dto",   odt = 3, start = 0, width = 16, le = true, signed = false, scale = 0.01, offset = 0.0 },
  { key = "temp",      kind = "dto",   odt = 5, start = 0, width = 16, le = true, signed = true,  scale = 1.0,  offset = 0.0 },
  { key = "private",   kind = "dto",   odt = 9, start = 8, width = 16, le = true, signed = false, scale = 1.0,  offset = 0.0 },
}

local TIMEOUT_US = 50000

local function extract_le(data, start, width)
  local raw = 0
  local i = 0
  while i < width do
    local pos = start + i
    local byte = data:byte(pos // 8 + 1)
    if byte == nil then error("malformed: frame shorter than declared") end
    local bit = (byte >> (pos % 8)) & 1
    raw = raw | (bit << i)
    i = i + 1
  end
  return raw
end

local function extract_be(data, start, width)
  local raw = 0
  local byte = start // 8
  local bit_in = start % 8
  local n = 0
  while n < width do
    local value = data:byte(byte + 1)
    if value == nil then error("malformed: frame shorter than declared") end
    raw = (raw << 1) | ((value >> bit_in) & 1)
    if bit_in == 0 then
      bit_in = 7
      byte = byte + 1
    else
      bit_in = bit_in - 1
    end
    n = n + 1
  end
  return raw
end

local function extract(data, start, width, le)
  if MUTATION == "endian" then
    le = not le
  end
  if le then
    return extract_le(data, start, width)
  end
  return extract_be(data, start, width)
end

local function sign_extend(raw, width, signed)
  if not signed then
    return raw
  end
  local sign = 1 << (width - 1)
  if (raw & sign) ~= 0 then
    return raw - (1 << width)
  end
  return raw
end

local function raw_of(field, frames, dtos)
  local data
  if field.kind == "frame" then
    for _, frame in ipairs(frames) do
      if frame.id == field.can_id then
        if #frame.data < field.frame_len then
          error("malformed: frame shorter than declared")
        end
        data = frame.data
        break
      end
    end
  else
    for _, dto in ipairs(dtos) do
      if dto.odt == field.odt then
        data = dto.data
        break
      end
    end
  end
  if data == nil then
    return nil
  end
  local raw = extract(data, field.start, field.width, field.le)
  return sign_extend(raw, field.width, field.signed), data
end

function init(config)
  return { last_us = 0, timed_out = 0, generation = config.generation }
end

function step(state, batch)
  local outputs = {}
  local intents = {}
  local values = {}

  for _, field in ipairs(FIELDS) do
    local raw, data = raw_of(field, batch.frames, batch.dtos)
    if raw ~= nil then
      local emit = true
      if field.mux_key ~= nil then
        local selector
        local sel_scale = 1.0
        local sel_offset = 0.0
        for _, other in ipairs(FIELDS) do
          if other.key == field.mux_key then
            selector = raw_of(other, batch.frames, batch.dtos)
            sel_scale = other.scale
            sel_offset = other.offset
            break
          end
        end
        local wanted = field.mux_value
        if MUTATION == "mux" then
          emit = selector ~= nil and selector ~= wanted
        elseif MUTATION == "mux_missing" then
          -- 错法一：选择器缺失时也出值（违反"未命中/缺失时复用字段不出值"）
          emit = selector == nil or selector == wanted
        elseif MUTATION == "mux_physical" then
          -- 错法二：拿缩放后的物理值去比选择器
          emit = selector ~= nil and (selector * sel_scale + sel_offset) == wanted
        else
          -- 按未缩放原值匹配；选择器缺失或未命中都不出值
          emit = selector ~= nil and selector == wanted
        end
      end
      if emit then
        local physical = raw * field.scale + field.offset
        values[field.key] = physical
        outputs[#outputs + 1] = { key = field.key, physical = physical }
      end
    end
  end

  local delta = batch.time_us - (state.last_us or 0)
  if state.last_us ~= nil and state.last_us > 0 and delta > TIMEOUT_US then
    state.timed_out = 1
    outputs[#outputs + 1] = { key = "timeout", physical = 1.0 }
  else
    state.timed_out = 0
    outputs[#outputs + 1] = { key = "timeout", physical = 0.0 }
  end
  state.last_us = batch.time_us

  if values["rpm"] ~= nil and values["rpm"] > 2000.0 then
    intents[#intents + 1] = { id = batch.batch_no, address = 0x2000, data = "\xAA\xBB" }
  end

  return outputs, intents
end
"#;

/// 越权意图脚本：对未声明的地址发事务意图，宿主必须拒。
pub const ESCALATION_SCRIPT: &str = r#"
function init(config)
  return { generation = config.generation }
end

function step(state, batch)
  return {}, { { id = 1, address = 0x9999, data = "\x01\x02" } }
end
"#;

/// 取一份改错的脚本。`mutation` 取 [`NO_MUTATION`]、`endian`、`mux`、
/// `mux_missing`（选择器缺失时也出值）或 `mux_physical`（拿物理值比选择器）。
pub fn script_with_mutation(mutation: &str) -> String {
    VECTOR_SCRIPT.replace(
        &format!("local MUTATION = \"{NO_MUTATION}\""),
        &format!("local MUTATION = \"{mutation}\""),
    )
}

/// 一个向量用例：一批输入加期望。
#[derive(Debug, Clone)]
pub struct VectorCase {
    /// 用例名（报告与断言里用）。
    pub name: &'static str,
    /// 逻辑时间（微秒）。
    pub time_us: u64,
    /// 原始帧。
    pub frames: Vec<(u32, Vec<u8>)>,
    /// XCP DTO。
    pub dtos: Vec<(u16, Vec<u8>)>,
    /// 期望输出（键，物理值），按时间顺序比较，不按脚本枚举顺序。
    pub expected_outputs: Vec<(&'static str, f64)>,
    /// 期望状态（键，浮点值），只比列出的项。
    pub expected_state: Vec<(&'static str, f64)>,
    /// 期望的错误消息子串（有则这一批必须报错）。
    pub expect_error: Option<&'static str>,
    /// 期望的事务意图条数。
    pub expected_intents: usize,
}

/// 用例表。批号按表序从 1 递增，状态机跨批连续。
pub fn cases() -> Vec<VectorCase> {
    vec![
        VectorCase {
            name: "little_16bit_start0_scaled",
            time_us: 1_000,
            frames: vec![(0x123, vec![0x34, 0x12])],
            dtos: vec![],
            expected_outputs: vec![("rpm", 2333.0), ("timeout", 0.0)],
            expected_state: vec![("last_us", 1000.0), ("timed_out", 0.0)],
            expect_error: None,
            expected_intents: 1,
        },
        VectorCase {
            name: "big_16bit_start7_scaled",
            time_us: 2_000,
            frames: vec![(0x124, vec![0x12, 0x34])],
            dtos: vec![],
            expected_outputs: vec![("rpm_be", 2333.0), ("timeout", 0.0)],
            expected_state: vec![("last_us", 2000.0)],
            expect_error: None,
            expected_intents: 0,
        },
        VectorCase {
            name: "signed_16bit_negative",
            time_us: 3_000,
            frames: vec![(0x125, vec![0xFE, 0xFF])],
            dtos: vec![],
            expected_outputs: vec![("torque_raw", -2.0), ("timeout", 0.0)],
            expected_state: vec![],
            expect_error: None,
            expected_intents: 0,
        },
        VectorCase {
            name: "cross_byte_unaligned_little",
            time_us: 4_000,
            frames: vec![(0x126, vec![0xA0, 0xCD])],
            dtos: vec![],
            expected_outputs: vec![("unaligned", 3290.0), ("timeout", 0.0)],
            expected_state: vec![],
            expect_error: None,
            expected_intents: 0,
        },
        VectorCase {
            name: "mux_hit",
            time_us: 5_000,
            frames: vec![(0x127, vec![0x02, 0x34, 0x12])],
            dtos: vec![],
            expected_outputs: vec![("mode", 2.0), ("torque", 4660.0), ("timeout", 0.0)],
            expected_state: vec![],
            expect_error: None,
            expected_intents: 0,
        },
        VectorCase {
            name: "mux_miss_leaves_selector",
            time_us: 6_000,
            frames: vec![(0x127, vec![0x01, 0x34, 0x12])],
            dtos: vec![],
            expected_outputs: vec![("mode", 1.0), ("timeout", 0.0)],
            expected_state: vec![],
            expect_error: None,
            expected_intents: 0,
        },
        VectorCase {
            // 选择器缺失（只来了复用字段那一帧）：复用字段不得出值。
            name: "mux_selector_missing_no_output",
            time_us: 6_500,
            frames: vec![(0x129, vec![0x34, 0x12])],
            dtos: vec![],
            expected_outputs: vec![("timeout", 0.0)],
            expected_state: vec![],
            expect_error: None,
            expected_intents: 0,
        },
        VectorCase {
            // 选择器原值 3 == mux_value，物理值 7.0 != 3：按原值匹配才出复用字段。
            name: "mux_selector_raw_not_physical",
            time_us: 6_700,
            frames: vec![(0x128, vec![0x03]), (0x129, vec![0x34, 0x12])],
            dtos: vec![],
            expected_outputs: vec![("sel", 7.0), ("muxed", 4660.0), ("timeout", 0.0)],
            expected_state: vec![],
            expect_error: None,
            expected_intents: 0,
        },
        VectorCase {
            // 反过来：物理值 3.0 撞上 mux_value 但原值 1 不是——按物理值匹配就会误出。
            name: "mux_selector_physical_collision",
            time_us: 6_800,
            frames: vec![(0x128, vec![0x01]), (0x129, vec![0x34, 0x12])],
            dtos: vec![],
            expected_outputs: vec![("sel", 3.0), ("timeout", 0.0)],
            expected_state: vec![],
            expect_error: None,
            expected_intents: 0,
        },
        VectorCase {
            name: "dto_multi_odt_and_private_layout",
            time_us: 7_000,
            frames: vec![],
            dtos: vec![
                (3, vec![0xE8, 0x03]),
                (5, vec![0xFE, 0xFF]),
                (9, vec![0x00, 0x2C, 0x01]),
            ],
            expected_outputs: vec![
                ("ohm", 10.0),
                ("temp", -2.0),
                ("private", 300.0),
                ("timeout", 0.0),
            ],
            expected_state: vec![],
            expect_error: None,
            expected_intents: 0,
        },
        VectorCase {
            name: "timeout_state_machine",
            time_us: 200_000,
            frames: vec![],
            dtos: vec![],
            expected_outputs: vec![("timeout", 1.0)],
            expected_state: vec![("timed_out", 1.0), ("last_us", 200000.0)],
            expect_error: None,
            expected_intents: 0,
        },
        VectorCase {
            name: "timeout_clears_on_next_batch",
            time_us: 201_000,
            frames: vec![(0x123, vec![0x00, 0x00])],
            dtos: vec![],
            expected_outputs: vec![("rpm", 3.0), ("timeout", 0.0)],
            expected_state: vec![("timed_out", 0.0)],
            expect_error: None,
            expected_intents: 0,
        },
        VectorCase {
            name: "malformed_short_frame",
            time_us: 202_000,
            frames: vec![(0x123, vec![0x34])],
            dtos: vec![],
            expected_outputs: vec![],
            expected_state: vec![],
            expect_error: Some("malformed"),
            expected_intents: 0,
        },
    ]
}

/// 把用例装成一批输入。`batch_no` 由调用方按表序给。
pub fn batch_of(case: &VectorCase, batch_no: u64, generation: u64, epoch: u64) -> BatchIn {
    BatchIn {
        batch_no,
        generation,
        epoch,
        time_us: case.time_us,
        seq: batch_no,
        frames: case
            .frames
            .iter()
            .map(|(id, data)| RawFrameIn {
                id: *id,
                extended: false,
                data: data.clone(),
            })
            .collect(),
        dtos: case
            .dtos
            .iter()
            .map(|(odt, data)| DtoIn {
                odt: *odt,
                data: data.clone(),
            })
            .collect(),
        signals: Vec::<SignalIn>::new(),
    }
}

/// 宿主声明的可写意图范围（(地址, 字节数)）。0x2000 两个字节是唯一被允许的。
pub fn allowed_intents() -> Vec<(u64, usize)> {
    vec![(0x2000, 2)]
}

/// 一次向量核对的偏差。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Divergence {
    /// 用例名。
    pub case: String,
    /// 具体差在哪：期望与实测。
    pub detail: String,
}

/// 向量核对报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyReport {
    /// 跑了多少用例。
    pub cases: usize,
    /// 偏差列表（空表示全部对上）。
    pub divergences: Vec<Divergence>,
}

impl VerifyReport {
    /// 是否全部通过。
    pub fn is_ok(&self) -> bool {
        self.divergences.is_empty()
    }

    /// 一行 JSON（给 CLI 与 MCP 用）。
    pub fn to_json(&self) -> String {
        let items: Vec<String> = self
            .divergences
            .iter()
            .map(|item| {
                format!(
                    "{{\"case\":{},\"detail\":{}}}",
                    crate::error::json_string(&item.case),
                    crate::error::json_string(&item.detail)
                )
            })
            .collect();
        format!(
            "{{\"cases\":{},\"ok\":{},\"divergences\":[{}]}}",
            self.cases,
            self.is_ok(),
            items.join(",")
        )
    }
}

/// 把一份脚本放到共用向量上跑一遍，返回偏差。
///
/// 这是"快速校验"的语义层：语法过了、一拍跑通了，不代表端序与复用写对了。
/// 偏差给到用例名 + 期望/实测，用户（或他的 AI）不必自己猜哪里错了。
pub fn verify_script(source: &str) -> Result<VerifyReport, crate::error::ScriptError> {
    use crate::ScriptHost;
    use crate::abi::{LoadOptions, Phase};
    use crate::engine::lua::LuaEngine;
    use crate::host::{HostConfig, IntentGate, StepOutcome};

    let mut host = ScriptHost::new(
        Box::new(LuaEngine::new()),
        HostConfig::default(),
        IntentGate::new(allowed_intents()),
    );
    host.load(source, &LoadOptions::default())?;
    host.init("verify-digest", 0, 0)?;
    let mut divergences = Vec::new();
    let cases = cases();
    for (index, case) in cases.iter().enumerate() {
        let batch = batch_of(case, index as u64 + 1, 0, 1);
        if host.submit(batch).is_err() {
            divergences.push(Divergence {
                case: case.name.to_owned(),
                detail: "入队被拒".to_owned(),
            });
            continue;
        }
        let outcomes = host.service();
        match (&case.expect_error, outcomes.first()) {
            (Some(fragment), Some(StepOutcome::Rejected { error, .. })) => {
                if !error.message().contains(fragment) {
                    divergences.push(Divergence {
                        case: case.name.to_owned(),
                        detail: format!("错误文案不含 {fragment}：{error}"),
                    });
                }
            }
            (None, Some(StepOutcome::Committed { out, .. })) => {
                let mut expected: Vec<(String, f64)> = case
                    .expected_outputs
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), *value))
                    .collect();
                expected.sort_by(|a, b| a.0.cmp(&b.0));
                let mut actual: Vec<(String, f64)> = out
                    .outputs
                    .iter()
                    .map(|signal| (signal.key.clone(), signal.physical))
                    .collect();
                actual.sort_by(|a, b| a.0.cmp(&b.0));
                if actual.len() != expected.len() {
                    divergences.push(Divergence {
                        case: case.name.to_owned(),
                        detail: format!("输出键不符：期望 {expected:?}，实测 {actual:?}"),
                    });
                    continue;
                }
                for ((key_a, value_a), (key_e, value_e)) in actual.iter().zip(expected.iter()) {
                    if key_a != key_e || (value_a - value_e).abs() > 1e-9 {
                        divergences.push(Divergence {
                            case: case.name.to_owned(),
                            detail: format!("{key_e} 期望 {value_e}，实测 {key_a}={value_a}"),
                        });
                    }
                }
                if out.intents.len() != case.expected_intents {
                    divergences.push(Divergence {
                        case: case.name.to_owned(),
                        detail: format!(
                            "意图条数期望 {}，实测 {}",
                            case.expected_intents,
                            out.intents.len()
                        ),
                    });
                }
            }
            (_, Some(other)) => divergences.push(Divergence {
                case: case.name.to_owned(),
                detail: format!("结果不符：{other:?}"),
            }),
            (_, None) => divergences.push(Divergence {
                case: case.name.to_owned(),
                detail: "没有产出结果".to_owned(),
            }),
        }
        let _ = Phase::Host;
    }
    Ok(VerifyReport {
        cases: cases.len(),
        divergences,
    })
}
