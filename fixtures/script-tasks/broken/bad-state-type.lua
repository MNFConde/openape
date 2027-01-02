function init(config)
  return { n = 0 }
end

function step(state, batch)
  state.nested = { a = 1 }
  return { { key = "rpm", physical = 1.0 } }, {}
end
