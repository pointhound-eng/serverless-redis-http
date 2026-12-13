-- STRING and STREAM are evaluated from a bounded snapshot in the same keyspace.
-- Keep source definitions in one hash so gateways and deployments share state.
local catalog, command, name = KEYS[1], ARGV[1], ARGV[2]
local function fail(message) return redis.error_reply("ERR "..message) end
local function check(condition, message)
    if not condition then error(message,0) end
end
if command == 'SCAN' then
    local all = redis.call('HKEYS', catalog)
    local native = redis.pcall('FT._LIST')
    if not native.err then
        for _,index in ipairs(native) do all[#all+1] = index end
    end
    return all
end
local function strings(prefixes)
    check(redis.call("DBSIZE") <= 8192, "STRING search keyspace exceeds 8192 keys")
    local cursor, docs, pages, bytes, count = "0", {}, 0, 0, 0
    repeat
        pages = pages + 1
        check(pages <= 128, "STRING search scan limit")
        local page = redis.call("SCAN", cursor, "COUNT", 128, "TYPE", "string")
        cursor = page[1]
        for _,key in ipairs(page[2]) do
            for _,prefix in ipairs(prefixes) do
                if key:sub(1,#prefix) == prefix then
                    count = count + 1
                    bytes = bytes + #key + redis.call("STRLEN", key)
                    check(count <= 512 and bytes <= 2097152,"STRING search candidate limit")
                    local value = redis.call("GET",key)
                    if value and value:match("^%s*{") and pcall(cjson.decode,value) then
                        docs[key] = value
                    end
                    break
                end
            end
        end
    until cursor=="0"
    return docs
end
local raw=redis.call('HGET',catalog,name)
if command == 'SEARCH.CREATE' then
    local args=cjson.decode(ARGV[3])
    local skip,existsOk=false,false
    local i=3
    while args[i]~='ON' do
        if args[i]=='EXISTSOK' then existsOk=true
        elseif args[i]=='SKIPINITIALSCAN' then skip=true
        else return fail('invalid index options') end
        i=i+1
    end
    if raw then
        if existsOk then return redis.status_reply("OK") end
        return fail("index already exists")
    end
    check(redis.call('HLEN',catalog)<256,"search index limit")
    local def={args=args,source=args[i+1],prefixes={},start="-",skip={},schema={}}
    i=i+2
    if def.source=="STREAM" then
        def.prefixes={args[i]}
        if skip then
            local tail=redis.call("XREVRANGE",args[i],"+","-","COUNT",1)
            if tail[1] then def.start="("..tail[1][1] end
        end
        i=i+1
    elseif def.source=="STRING" and args[i]=="PREFIX" then
        local n=tonumber(args[i+1])
        check(n and n>=1 and n<=32 and n%1==0,"invalid prefix count")
        i=i+2
        for j=1,n do def.prefixes[j]=args[i]; i=i+1 end
        if skip then
            for k,v in pairs(strings(def.prefixes)) do def.skip[redis.sha1hex(k)]=redis.sha1hex(v) end
        end
    else return fail("invalid index source") end
    if args[i]=="LANGUAGE" then def.language=args[i+1]; i=i+2 end
    check(args[i]=="SCHEMA" and args[i+1],"missing schema")
    i=i+1
    while i<=#args do
        local field={args[i],args[i+1]}
        check(#field==2 and #def.schema<128,"invalid field")
        i=i+2
        while args[i]=="FAST" or args[i]=="NOSTEM" or args[i]=="NOTOKENIZE" or args[i]=="FROM" do
            field[#field+1]=args[i]
            if args[i]=="FROM" then i=i+1; field[#field+1]=args[i] end
            i=i+1
        end
        def.schema[#def.schema+1]=field
    end
    redis.call("HSET",catalog,name,cjson.encode(def))
    return redis.status_reply("OK")
end
if command=="SEARCH.DROP" then return redis.call("HDEL",catalog,name) end
if not raw then return fail("index changed during query") end
local def=cjson.decode(raw)
if command=="SEARCH.DESCRIBE" then
    return {"name",name,"type",def.source,"prefixes",def.prefixes,"schema",def.schema,"language",def.language or "english"}
end
if command=="SEARCH.WAITINDEXING" then return 1 end
local rows={0}
local function add(key,fields)
    rows[1]=rows[1]+1
    rows[#rows+1]=key
    rows[#rows+1]="1"
    rows[#rows+1]=fields
end
if def.source=="STREAM" then
    local items=redis.call("XRANGE",def.prefixes[1],def.start,"+","COUNT",513)
    check(#items<=512,"STREAM search candidate limit")
    for _,item in ipairs(items) do add(item[1],item[2]) end
else
    for key,value in pairs(strings(def.prefixes)) do
        if def.skip[redis.sha1hex(key)]~=redis.sha1hex(value) then add(key,{"$",value}) end
    end
end
return {def.args,rows}
