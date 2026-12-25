-- 真实链路转接脚本（M9-03.12）：把每个 DTO 载荷里的两字节小端信号解出来求和。
--
-- 链路场景里 daemon 拿到的是 XCP DTO 事件（UDP 每 1 ms 一拍、每拍 96 个两字节
-- 信号），因此脚本按 `batch.dtos` 逐条解码，不做设备命令、不发事务意图。
state_version = 1

local SCALE = 0.5
local OFFSET = 3.0

function init(config)
  return { n = 0, last_us = 0, timed_out = 0 }
end

function step(state, batch)
  local sum = 0.0
  local count = 0
  for _, dto in ipairs(batch.dtos) do
    local data = dto.data
    local n = #data
    local i = 1
    while i + 1 <= n do
      local lo = data:byte(i)
      local hi = data:byte(i + 1)
      local raw = lo + hi * 256
      sum = sum + raw * SCALE + OFFSET
      count = count + 1
      i = i + 2
    end
  end
  state.n = state.n + 1
  if state.last_us > 0 and batch.time_us - state.last_us > 50000 then
    state.timed_out = 1
  else
    state.timed_out = 0
  end
  state.last_us = batch.time_us
  return { { key = "link_sum", physical = sum }, { key = "link_count", physical = count } }, {}
end
