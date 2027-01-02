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
