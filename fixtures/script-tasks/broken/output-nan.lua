function init(config)
  return { n = 0 }
end

function step(state, batch)
  local value = 0.0 / 0.0
  return { { key = "rpm", physical = value } }, {}
end
