
local k = KEYS[1]
local t = redis.call('TYPE', k)['ok']
local ttl = redis.call('PTTL', k)
local at = ARGV[1]
local n = tonumber(ARGV[2])
if t == 'string' then return {t, ttl, redis.call('STRLEN', k), '0', redis.call('GETRANGE', k, 0, tonumber(ARGV[3]) - 1)}
elseif t == 'hash' then local r = redis.call('HSCAN', k, at, 'COUNT', n) return {t, ttl, redis.call('HLEN', k), r[1], r[2]}
elseif t == 'set' then local r = redis.call('SSCAN', k, at, 'COUNT', n) return {t, ttl, redis.call('SCARD', k), r[1], r[2]}
elseif t == 'list' then local s = tonumber(at) return {t, ttl, redis.call('LLEN', k), tostring(s + n), redis.call('LRANGE', k, s, s + n - 1)}
elseif t == 'zset' then local s = tonumber(at) return {t, ttl, redis.call('ZCARD', k), tostring(s + n), redis.call('ZRANGE', k, s, s + n - 1, 'WITHSCORES')}
elseif t == 'stream' then
  local r = redis.call('XRANGE', k, at == '0' and '-' or '(' .. at, '+', 'COUNT', n)
  local flat = {}
  for _, e in ipairs(r) do flat[#flat + 1] = e[1]; flat[#flat + 1] = e[2] end
  local nextAt = '0'
  if #r == n then nextAt = r[#r][1] end
  return {t, ttl, redis.call('XLEN', k), nextAt, flat}
end
return {t, ttl, -1, '0', {}}
