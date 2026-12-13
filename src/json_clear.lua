-- Valkey clears strings and booleans too. Select only containers and numbers
-- before the single write, while the document is locked by this script.
local key, path = KEYS[1], ARGV[1]
local function eligible(kind)
    if type(kind) == "table" then kind = kind.ok end
    return kind == "object" or kind == "array" or kind == "integer" or kind == "number"
end
local function fail() return redis.error_reply("ERR unsupported JSON.CLEAR selection") end
local parent = path:match("^(.-)%.%*$") or path:match("^(.-)%[%*%]$")
if parent then
    if not parent:match("^%$[%w_%.]*$") or parent:find("..", 1, true) then return fail() end
    local kind = redis.call("JSON.TYPE", key, parent)
    if not kind or not kind[1] then return redis.call("JSON.CLEAR", key, path) end
    local parentType = type(kind[1]) == "table" and kind[1].ok or kind[1]
    local object = parentType == "object"
    if not object and parentType ~= "array" then return 0 end
    local length = redis.call(object and "JSON.OBJLEN" or "JSON.ARRLEN", key, parent)[1]
    if length > 512 then return fail() end
    local types = redis.call("JSON.TYPE", key, path)
    if #types == 0 then return 0 end
    if #types ~= length then return fail() end
    local names = object and redis.call("JSON.OBJKEYS", key, parent)[1]
    local targets = {}
    for i, t in ipairs(types) do
        if eligible(t) then
            if object then
                local name = names[i]
                if #name > 128 or name:find('["\\%c]') then return fail() end
                targets[#targets + 1] = '"' .. name .. '"'
            else
                targets[#targets + 1] = tostring(i - 1)
            end
        end
    end
    if #targets == 0 then return 0 end
    path = parent .. "[" .. table.concat(targets, ",") .. "]"
    local selected = redis.call("JSON.TYPE", key, path)
    if #selected ~= #targets then return fail() end
    for _, t in ipairs(selected) do
        if not eligible(t) then return fail() end
    end
else
    local types = redis.call("JSON.TYPE", key, path)
    if type(types) == "string" or (types and types.ok) then
        if not eligible(types) then return 0 end
    elseif types then
        local selected = 0
        for _, t in ipairs(types) do
            if eligible(t) then selected = selected + 1 end
        end
        if selected == 0 then return 0 end
        if selected ~= #types then return fail() end
    end
end
return redis.call("JSON.CLEAR", key, path)
