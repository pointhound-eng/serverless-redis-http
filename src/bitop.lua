-- Valkey lacks the extended bitmap operators. Compute all bytes before replacing
-- the destination, including when it is also a source.
local op = ARGV[1]
local inputs, width = {}, 0
for i=2,#KEYS do
    width=math.max(width,redis.call('STRLEN',KEYS[i]))
    if width*(#KEYS-1)>1048576 then return redis.error_reply('ERR bitmap work limit') end
    inputs[i-1]=redis.call('GET',KEYS[i]) or ''
end
local chunks = {}
for start=1,width,4096 do
    local bytes={}
    for n=start,math.min(width,start+4095) do
        local x = inputs[1]:byte(n) or 0
        local seen, duplicates=0,0
        for j=2,#inputs do
            local b=inputs[j]:byte(n) or 0
            duplicates=bit.bor(duplicates,bit.band(seen,b))
            seen=bit.bor(seen,b)
        end
        local result
        if op=='DIFF' then result=bit.band(x,bit.bnot(seen))
        elseif op=='DIFF1' then result=bit.band(seen,bit.bnot(x))
        elseif op=='ANDOR' then result=bit.band(x,seen)
        else result=bit.band(bit.bxor(x,seen),bit.bnot(duplicates)) end
        bytes[#bytes+1]=string.char(result)
    end
    chunks[#chunks+1]=table.concat(bytes)
end
if width==0 then redis.call('DEL',KEYS[1])
else redis.call('SET',KEYS[1],table.concat(chunks)) end
return width
