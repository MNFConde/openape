function init(config)
  return { n = 0 }
end

function step(state, batch)
  return { { key = "rpm", physical = 1.0 } }, { { id = 1, address = 0x9999, data = "\x01\x02" } }
end
