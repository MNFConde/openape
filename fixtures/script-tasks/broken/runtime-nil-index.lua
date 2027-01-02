function init(config)
  return { n = 0 }
end

function step(state, batch)
  local table_missing = nil
  return { { key = "rpm", physical = table_missing.x } }, {}
end
