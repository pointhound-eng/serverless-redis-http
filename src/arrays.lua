-- One bounded value keeps sparse slots, cursor and TTL on the same key.
-- Validate and compute the whole operation before the only mutating call.
local key, cmd, n = KEYS[1], string.upper(ARGV[1]), #ARGV
local MAX_BYTES, MAX_SLOTS, MAX_INDEX = 65536, 512, 9007199254740990
local prefix = "SRH-ARRAY-1:"
local function check(condition, message)
    if not condition then error(message or "invalid array argument", 0) end
end
local function decimal(i) return string.format("%.0f", i) end
local function index(s)
    check(type(s) == "string" and #s <= 16 and s:match("^%d+$"))
    local i = tonumber(s)
    check(i <= MAX_INDEX, "array index too large")
    return i
end
local function positive(s)
    local value = index(s)
    check(value > 0)
    return value
end
check(n <= 2 * MAX_SLOTS + 1, "too many array arguments")
local requestBytes = 0
for _, arg in ipairs(ARGV) do requestBytes = requestBytes + #arg end
check(requestBytes <= MAX_BYTES, "array input limit")
check(redis.call("STRLEN", key) <= MAX_BYTES, "array storage limit")
local raw = redis.call("GET", key)
local slots, cursor, ring, count, len = {}, 0, 0, 0, 0
if raw then
    if raw:sub(1, #prefix) ~= prefix then
        return redis.error_reply("WRONGTYPE expected an SRH array")
    end
    local data = cjson.decode(raw:sub(#prefix + 1))
    cursor, ring, slots = index(data.cursor), index(data.ring), data.slots
    check(type(slots) == "table")
    for k, value in pairs(slots) do
        local i = index(k)
        check(k == decimal(i) and type(value) == "string")
        count, len = count + 1, math.max(len, i + 1)
        check(count <= MAX_SLOTS)
    end
end

local function save(result)
    if not next(slots) then
        redis.call("DEL", key)
    else
        local size = 0
        for _ in pairs(slots) do size = size + 1 end
        check(size <= MAX_SLOTS and cursor <= MAX_INDEX, "array slot or cursor limit")
        local value = prefix .. cjson.encode({
            slots = slots, cursor = decimal(cursor), ring = decimal(ring)
        })
        check(#value <= MAX_BYTES, "array storage limit")
        redis.call("SET", key, value, "KEEPTTL")
    end
    return result
end
local function get(i) return slots[decimal(i)] or false end
local function recent(amount, reverse)
    local total, values = math.min(amount, count), {}
    local width = math.max(len, cursor, ring)
    for i = 1, total do
        values[reverse and i or total - i + 1] = get((cursor - i) % width)
    end
    return values
end

if cmd == "ARCOUNT" then check(n == 1); return count end
if cmd == "ARLEN" then check(n == 1); return decimal(len) end
if cmd == "ARNEXT" then check(n == 1); return decimal(cursor) end
if cmd == "ARINFO" then
    check(n == 1 or (n == 2 and ARGV[2] == "FULL"))
    check(raw, "no such key")
    return {"len", decimal(len), "count", count, "next-insert-index", decimal(cursor)}
end
if cmd == "ARGET" then check(n == 2); return get(index(ARGV[2])) end
if cmd == "ARMGET" or cmd == "ARGETRANGE" then
    local out, bytes = {}, 0
    local function push(i)
        local value = get(i)
        bytes = bytes + (value and #value or 0)
        check(bytes <= MAX_BYTES, "array reply limit")
        out[#out + 1] = value
    end
    if cmd == "ARMGET" then
        check(n >= 2 and n <= MAX_SLOTS + 1)
        for j = 2, n do push(index(ARGV[j])) end
    else
        check(n == 3)
        local a, b = index(ARGV[2]), index(ARGV[3])
        check(math.abs(b - a) < MAX_SLOTS, "array range limit")
        for i = a, b, a <= b and 1 or -1 do push(i) end
    end
    return out
end
if cmd == "ARSEEK" then
    check(n == 2)
    cursor = index(ARGV[2])
    if not raw then return 0 end
    return save(1)
end
if cmd == "ARLASTITEMS" then
    check(n == 2 or (n == 3 and ARGV[3] == "REV"))
    return recent(index(ARGV[2]), n == 3)
end
if cmd == "ARINSERT" or cmd == "ARRING" then
    local first = cmd == "ARRING" and 3 or 2
    check(n >= first and n - first < MAX_SLOTS)
    if cmd == "ARRING" then
        local size = positive(ARGV[2])
        check(size <= MAX_SLOTS)
        if ring ~= size then
            local old = recent(size, false)
            slots = {}
            for j, v in ipairs(old) do if v then slots[decimal(j - 1)] = v end end
            cursor, ring = #old % size, size
        end
    else
        ring = 0
    end
    local last
    for j = first, n do
        last = ring > 0 and cursor % ring or cursor
        slots[decimal(last)] = ARGV[j]
        cursor = ring > 0 and (last + 1) % ring or last + 1
    end
    return save(decimal(last))
end
if cmd == "ARSET" or cmd == "ARMSET" then
    check(n >= 3)
    local added = 0
    local function put(i, value)
        check(i <= MAX_INDEX)
        local k = decimal(i)
        if not slots[k] then added = added + 1 end
        slots[k] = value
    end
    if cmd == "ARSET" then
        local start = index(ARGV[2])
        check(n <= MAX_SLOTS + 2)
        for j = 3, n do put(start + (j - 3), ARGV[j]) end
    else
        check(n % 2 == 1)
        for j = 2, n, 2 do put(index(ARGV[j]), ARGV[j + 1]) end
    end
    return save(added)
end
if cmd == "ARDEL" or cmd == "ARDELRANGE" then
    local removed = 0
    local function remove(k)
        if slots[k] then slots[k], removed = nil, removed + 1 end
    end
    if cmd == "ARDEL" then
        check(n >= 2 and n <= MAX_SLOTS + 1)
        for j = 2, n do remove(decimal(index(ARGV[j]))) end
    else
        check(n >= 3 and n % 2 == 1 and n <= 65)
        for j = 2, n, 2 do
            local a, b = index(ARGV[j]), index(ARGV[j + 1])
            if a > b then a, b = b, a end
            for k in pairs(slots) do
                if tonumber(k) >= a and tonumber(k) <= b then remove(k) end
            end
        end
    end
    return save(removed)
end

-- Only occupied indexes are traversed, even for very wide sparse ranges.
local function endpoint(s)
    if s == "-" then return 0 end
    if s == "+" then return MAX_INDEX end
    return index(s)
end
local a, b = endpoint(ARGV[2]), endpoint(ARGV[3])
local indexes = {}
for k in pairs(slots) do
    local i = tonumber(k)
    if i >= math.min(a, b) and i <= math.max(a, b) then indexes[#indexes + 1] = i end
end
table.sort(indexes, function(i, j) return (a <= b and i < j) or (a > b and i > j) end)

if cmd == "AROP" then
    local op = ARGV[4]
    check(n == (op == "MATCH" and 5 or 4))
    if op == "USED" then return #indexes end
    local fold = ({AND = bit.band, OR = bit.bor, XOR = bit.bxor})[op]
    check(fold or op == "SUM" or op == "MIN" or op == "MAX" or op == "MATCH")
    local result = op == "MATCH" and 0 or nil
    local function integer(x)
        check(math.abs(x) <= MAX_INDEX, "array bitwise operand outside safe range")
        return x < 0 and math.ceil(x) or math.floor(x)
    end
    for _, i in ipairs(indexes) do
        local value = get(i)
        local x = tonumber(value)
        if op == "MATCH" then
            if value == ARGV[5] then result = result + 1 end
        elseif x and math.abs(x) < math.huge then
            if fold then
                x = integer(x)
                local y, base = result, 4294967296
                if not result then
                    result = x
                else
                    result = fold(math.floor(x/base), math.floor(y/base)) * base
                        + (fold(x % base, y % base) % base)
                end
            elseif op == "SUM" then result = (result or 0) + x
            elseif op == "MIN" then result = math.min(result or x, x)
            else result = math.max(result or x, x) end
        end
    end
    if not result then return false end
    return string.format("%.17g", result)
end

local limit, withValues, all, noCase, predicates = MAX_SLOTS, cmd == "ARSCAN", false, false, {}
local p = 4
while p <= n do
    local option = ARGV[p]
    if option == "LIMIT" then
        limit = positive(ARGV[p + 1])
        p = p + 1
    elseif cmd == "ARGREP" and (option == "EXACT" or option == "MATCH" or option == "GLOB") then
        local value = ARGV[p + 1]
        check(value and #value <= 256 and #predicates < 32)
        if option == "GLOB" then
            check(not value:find("[", 1, true) and not value:find("\\", 1, true), "unsupported glob syntax")
        end
        predicates[#predicates + 1] = {option, value}
        p = p + 1
    elseif cmd == "ARGREP" and option == "WITHVALUES" then withValues = true
    elseif cmd == "ARGREP" and option == "NOCASE" then noCase = true
    elseif cmd == "ARGREP" and (option == "AND" or option == "OR") then all = option == "AND"
    else return redis.error_reply("ERR unsupported array search option") end
    p = p + 1
end
check(cmd == "ARSCAN" or (cmd == "ARGREP" and #predicates > 0))
-- Never evaluate user input as a Lua pattern. Limit work even for repeated stars.
local work = 0
local function matches(text, predicate)
    local kind, pattern = predicate[1], predicate[2]
    work = work + (#text + 1) * (#pattern + 1)
    check(work <= 262144, "array search work limit")
    if noCase then text, pattern = text:lower(), pattern:lower() end
    if kind == "EXACT" then return text == pattern end
    if kind == "MATCH" then return text:find(pattern, 1, true) ~= nil end
    local i, j, star, retry = 1, 1
    while i <= #text do
        local c = pattern:sub(j, j)
        if c == "*" then star, retry, j = j, i, j + 1
        elseif c == "?" or c == text:sub(i, i) then i, j = i + 1, j + 1
        elseif star then retry = retry + 1; i, j = retry, star + 1
        else return false end
    end
    while pattern:sub(j, j) == "*" do j = j + 1 end
    return j > #pattern
end
local out = {}
for _, i in ipairs(indexes) do
    local value, hit = get(i), cmd == "ARSCAN" or all
    for _, predicate in ipairs(predicates) do
        hit = matches(value, predicate)
        if hit ~= all then break end
    end
    if hit then
        out[#out + 1] = withValues and {decimal(i), value} or decimal(i)
        if #out == limit then break end
    end
end
return out
