
local cursor = ARGV[1]
local out = {}
local rounds = 0
repeat
  local r = redis.call('SCAN', cursor, 'MATCH', ARGV[2], 'COUNT', 500)
  cursor = r[1]
  for _, k in ipairs(r[2]) do
    local t = redis.call('TYPE', k)['ok']
    local size = -1
    if t == 'string' then size = redis.call('STRLEN', k)
    elseif t == 'hash' then size = redis.call('HLEN', k)
    elseif t == 'list' then size = redis.call('LLEN', k)
    elseif t == 'set' then size = redis.call('SCARD', k)
    elseif t == 'zset' then size = redis.call('ZCARD', k)
    elseif t == 'stream' then size = redis.call('XLEN', k) end
    out[#out + 1] = {k, t, redis.call('PTTL', k), size}
  end
  rounds = rounds + 1
until cursor == '0' or #out >= tonumber(ARGV[3]) or rounds >= 20
return {cursor, out}
