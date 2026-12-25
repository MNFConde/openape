function init(config)
  return { n = 0 }
end

function step(state, batch)
  state.n = state.n + 1
  if state.n > 0 then
    return { { key = "rpm", physical = state.n } }, {}
end
