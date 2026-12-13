-- Exact search for small collections. Keep one hash per index for atomic expiry and deletion.
local key, cmd = KEYS[1], ARGV[1]
local function fail(msg) return redis.error_reply('ERR '..msg) end
local meta = redis.call('HMGET', key, 'srh.vector.dimension', 'srh.vector.metric')
local dim, metric = tonumber(meta[1]), meta[2]
if not dim and redis.call('EXISTS', key) ~= 0 then return fail('wrong index type') end
if cmd == 'VECTOR.CREATE' then
  local d, m = tonumber(ARGV[3]), ARGV[5]
  if not d or d < 1 or d > 4096 or d%1 ~= 0 or
     (m ~= 'COSINE' and m ~= 'EUCLIDEAN' and m ~= 'DOT') then return fail('invalid index definition') end
  if dim and (ARGV[6] ~= 'EXISTSOK' or dim ~= d or metric ~= m) then return fail('index exists') end
  redis.call('HSET', key, 'srh.vector.dimension', d, 'srh.vector.metric', m)
  return redis.status_reply('OK')
end
if cmd == 'VECTOR.DROP' then return redis.call('DEL', key) end
if not dim then
  if cmd == 'VECTOR.INFO' or cmd == 'VECTOR.GET' then return false end
  return fail('missing vector index')
end
if dim < 1 or dim > 4096 or dim%1 ~= 0 then return fail('invalid index') end
local count = redis.call('HLEN', key) - 2
if cmd == 'VECTOR.INFO' then return {'dimension', dim, 'metric', metric} end
if cmd == 'VECTOR.COUNT' then return count end
local field = 'v:'..ARGV[2]
if cmd == 'VECTOR.DEL' then return redis.call('HDEL',key,field) end
if cmd == 'VECTOR.GET' then
  local bytes = redis.call('HGET', key, field)
  if not bytes then return false end
  local result = {}
  for i=1,dim do result[i] = string.format('%.9g',struct.unpack('<f',bytes,i*4-3)) end
  return result
end
if count > 4096 or dim*count > 262144 then return fail('index limit') end
local start = cmd == 'VECTOR.ADD' and 3 or 4
if ARGV[start] == 'PROFILE' then start = start + 2 end
if ARGV[start] ~= 'VALUES' or tonumber(ARGV[start+1]) ~= dim or #ARGV ~= start+1+dim then
  return fail('invalid vector dimensions')
end
local query, norm, packed = {}, 0, {}
for i=1,dim do
  local x = tonumber(ARGV[start+1+i])
  if not x or x ~= x or math.abs(x) > 3.40282347e38 then return fail('invalid float') end
  packed[i] = struct.pack('<f',x)
  query[i] = struct.unpack('<f',packed[i])
  norm = norm + query[i]^2
end
if metric == 'COSINE' and norm == 0 then return fail('zero vector') end
if cmd == 'VECTOR.ADD' then
  if (count >= 4096 or dim*(count+1) > 262144) and redis.call('HEXISTS',key,field)==0 then
    return fail('index limit')
  end
  return redis.call('HSET',key,field,table.concat(packed))
end
local k = tonumber(ARGV[3])
if not k or k < 1 or k > 1000 or k%1 ~= 0 then return fail('invalid topK') end
local hits = {}
local data = redis.call('HGETALL',key)
for i=1,#data,2 do
  if string.sub(data[i],1,2) == 'v:' then
    local dot, dist, length = 0,0,0
    for j=1,dim do
      local x = struct.unpack('<f',data[i+1],j*4-3)
      dot = dot + x*query[j]
      length = length + x*x
      dist = dist + (x-query[j])^2
    end
    local score
    if metric == 'COSINE' then score = (1+dot/math.sqrt(length*norm))/2
    elseif metric == 'EUCLIDEAN' then score = 1/(1+dist)
    else score = 1/(1+math.exp(-dot)) end
    hits[#hits+1] = {string.sub(data[i],3),score,dot,dist}
  end
end
table.sort(hits,function(a,b)
  if metric == 'DOT' and a[3] ~= b[3] then return a[3] > b[3] end
  if a[2] == b[2] then return a[1] < b[1] end
  return a[2] > b[2]
end)
local result = {}
for i=1,math.min(k,#hits) do result[i] = {hits[i][1],tostring(hits[i][2])} end
return result
