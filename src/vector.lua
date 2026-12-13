-- Exact search for small collections. Keep one hash per index for atomic expiry and deletion.
local key, cmd = KEYS[1], ARGV[1]
local function fail(msg) return redis.error_reply('ERR '..msg) end
local function valid_metric(m) return m == 'COSINE' or m == 'EUCLIDEAN' or m == 'DOT' end
local meta = redis.call('HMGET', key, 'srh.vector.dimension', 'srh.vector.metric')
local dim, metric = tonumber(meta[1]), meta[2]
if dim then
  if dim < 1 or dim > 32768 or dim%1 ~= 0 or not valid_metric(metric) then return fail('invalid index') end
elseif redis.call('EXISTS', key) ~= 0 then
  return fail('wrong index type')
end
if cmd == 'VECTOR.CREATE' then
  local d, m = tonumber(ARGV[2]), ARGV[3]
  if not valid_metric(m) then return fail('invalid index metric') end
  if dim then
    if ARGV[4] ~= 'true' then return fail('Index already exists') end
    if dim ~= d or metric ~= m then return fail('Index exists with different configuration') end
    return 0
  end
  redis.call('HSET', key, 'srh.vector.dimension', d, 'srh.vector.metric', m)
  return 1
end
if cmd == 'VECTOR.DROP' then return redis.call('DEL', key) end
if not dim then
  if cmd == 'VECTOR.INFO' then return false end
  if cmd == 'VECTOR.COUNT' then return 0 end
  return fail('Index is not found')
end
local count = redis.call('HLEN', key) - 2
if cmd == 'VECTOR.INFO' then return {'dimension', dim, 'metric', metric} end
if cmd == 'VECTOR.COUNT' then return count end
local field = 'v:'..ARGV[2]
if cmd == 'VECTOR.DEL' then return redis.call('HDEL',key,field) end
if cmd == 'VECTOR.GET' then
  local bytes = redis.call('HGET', key, field)
  if not bytes then return false end
  if #bytes ~= dim*4 then return fail('invalid stored vector') end
  local result = {}
  for i=1,dim do result[i] = string.format('%.17g',struct.unpack('<f',bytes,i*4-3)) end
  return result
end
if count > 4096 or dim*count > 262144 then return fail('index limit') end
if #ARGV - 2 ~= dim then
  return fail('vector dimension mismatch: expected '..dim..', got '..(#ARGV - 2))
end
local query, norm, packed = {}, 0, {}
for i=1,dim do
  local x = tonumber(ARGV[2+i])
  if not x or x ~= x or math.abs(x) > 3.40282347e38 then return fail('invalid float') end
  packed[i] = struct.pack('<f',x)
  query[i] = struct.unpack('<f',packed[i])
  norm = norm + query[i]^2
end
if metric == 'COSINE' and norm == 0 then return fail('zero vector') end
-- Allow float32 rounding when checking squared magnitude, including [0.6, 0.8].
if metric == 'DOT' and math.abs(norm - 1) > 1e-5 then return fail('DOT requires a unit vector') end
if cmd == 'VECTOR.ADD' then
  if (count >= 4096 or dim*(count+1) > 262144) and redis.call('HEXISTS',key,field)==0 then
    return fail('index limit')
  end
  return redis.call('HSET',key,field,table.concat(packed))
end
local k = tonumber(ARGV[2])
local hits = {}
local data = redis.call('HGETALL',key)
for i=1,#data,2 do
  if string.sub(data[i],1,2) == 'v:' then
    local dot, dist, length = 0,0,0
    if #data[i+1] ~= dim*4 then return fail('invalid stored vector') end
    for j=1,dim do
      local x = struct.unpack('<f',data[i+1],j*4-3)
      dot = dot + x*query[j]
      length = length + x*x
      dist = dist + (x-query[j])^2
    end
    local score
    if metric == 'COSINE' then score = (1+dot/math.sqrt(length*norm))/2
    elseif metric == 'EUCLIDEAN' then score = 1/(1+dist)
    else score = (1+dot)/2 end
    if score ~= score then return fail('invalid stored vector') end
    hits[#hits+1] = {string.sub(data[i],3),math.max(0, math.min(1,score))}
  end
end
table.sort(hits,function(a,b)
  if a[2] == b[2] then return a[1] < b[1] end
  return a[2] > b[2]
end)
local result = {}
for i=1,math.min(k,#hits) do result[i] = {hits[i][1],string.format('%.17g',hits[i][2])} end
return result
