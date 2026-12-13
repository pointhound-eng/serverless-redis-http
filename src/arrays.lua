-- One bounded value keeps sparse slots, cursor and TTL on the same key.
-- Validate and compute the whole operation before the only mutating call.
local key, cmd, n = KEYS[1], string.upper(ARGV[1]), #ARGV
local MAX_BYTES, MAX_SLOTS = 65536, 512
local MAX_INDEX, END = "18446744073709551614", "18446744073709551615"
local prefix = "SRH-ARRAY-1:"
local function check(condition, message)
    if not condition then error(message or "invalid array argument", 0) end
end
-- Keep canonical decimal keys. The two limbs remain exact despite Lua's
-- double precision, including when the cursor reaches the u64 sentinel.
local BASE = 1000000000000
local function less(a, b)
    return #a < #b or (#a == #b and a < b)
end
local function index(s)
    check(type(s) == "string" and #s <= 20 and s:match("^%d+$"))
    s = s:gsub("^0+", "")
    check(not less(MAX_INDEX, s), "array index too large")
    return s == "" and "0" or s
end
local function split(s)
    if #s <= 12 then return 0, tonumber(s) end
    return tonumber(s:sub(1, -13)), tonumber(s:sub(-12))
end
local function advance(s, delta)
    local hi, lo = split(s)
    lo = lo + delta
    if lo < 0 then hi, lo = hi - 1, lo + BASE end
    if lo >= BASE then hi, lo = hi + 1, lo - BASE end
    if hi == 0 then return string.format("%.0f", lo) end
    return string.format("%.0f%012.0f", hi, lo)
end
local function positive(s)
    local value = tonumber(index(s))
    check(value > 0)
    return value
end
check(n <= 2 * MAX_SLOTS + 1, "too many array arguments")
local requestBytes = 0
for _, arg in ipairs(ARGV) do requestBytes = requestBytes + #arg end
check(requestBytes <= MAX_BYTES, "array input limit")
check(redis.call("STRLEN", key) <= MAX_BYTES, "array storage limit")
local raw = redis.call("GET", key)
local slots, cursor, ring, count, len = {}, "0", 0, 0, "0"
if raw then
    if raw:sub(1, #prefix) ~= prefix then
        return redis.error_reply("WRONGTYPE expected an SRH array")
    end
    local data = cjson.decode(raw:sub(#prefix + 1))
    cursor = data.cursor == END and END or index(data.cursor)
    ring, slots = tonumber(index(data.ring)), data.slots
    check(ring <= MAX_SLOTS)
    check(type(slots) == "table")
    for k, value in pairs(slots) do
        local i = index(k)
        check(k == i and type(value) == "string")
        count = count + 1
        if not less(i, len) then len = advance(i, 1) end
        check(count <= MAX_SLOTS)
    end
end

local function save(result)
    if not next(slots) then
        redis.call("DEL", key)
    else
        local size = 0
        for _ in pairs(slots) do size = size + 1 end
        check(size <= MAX_SLOTS, "array slot limit")
        local value = prefix .. cjson.encode({
            slots = slots, cursor = cursor, ring = tostring(ring)
        })
        check(#value <= MAX_BYTES, "array storage limit")
        redis.call("SET", key, value, "KEEPTTL")
    end
    return result
end
local function get(i) return slots[i] or false end
local function recent(amount, reverse)
    local total, values = math.min(amount, count), {}
    local width = less(len, cursor) and cursor or len
    if less(width, tostring(ring)) then width = tostring(ring) end
    local pos = cursor
    for i = 1, total do
        pos = advance(pos == "0" and width or pos, -1)
        values[reverse and i or total - i + 1] = get(pos)
    end
    return values
end

if cmd == "ARCOUNT" then check(n == 1); return count end
if cmd == "ARLEN" then check(n == 1); return len end
if cmd == "ARNEXT" then check(n == 1); return cursor ~= END and cursor end
if cmd == "ARINFO" then
    check(n == 1 or (n == 2 and ARGV[2] == "FULL"))
    check(raw, "no such key")
    -- The adapter stores only occupied slots. Report the logical distribution
    -- across 4096-slot pages, with no allocated dense or super-directory pages.
    local pages, slices = {}, 0
    for k in pairs(slots) do
        local hi, lo = split(k)
        local page = hi * (BASE / 4096) + math.floor(lo / 4096)
        if not pages[page] then pages[page], slices = true, slices + 1 end
    end
    local info = {"len", len, "count", count, "next-insert-index", cursor ~= END and cursor,
                  "slice-size", 4096, "slices", slices, "directory-size", slices, "super-dir-entries", 0}
    if n == 2 then
        local stats = {"dense-slices", 0, "sparse-slices", slices, "avg-dense-size", 0,
                       "avg-dense-fill", 0, "avg-sparse-size", tostring(count / slices)}
        for _, v in ipairs(stats) do info[#info + 1] = v end
    end
    return info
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
        local delta = less(a, b) and 1 or -1
        while true do
            check(#out < MAX_SLOTS, "array range limit")
            push(a)
            if a == b then break end
            a = advance(a, delta)
        end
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
    return recent(tonumber(index(ARGV[2])), n == 3)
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
            for j, v in ipairs(old) do if v then slots[tostring(j - 1)] = v end end
            cursor, ring = tostring(#old % size), size
        end
    else
        ring = 0
    end
    local last
    for j = first, n do
        if ring > 0 then
            local hi, lo = split(cursor)
            last = tostring(((hi % ring) * (BASE % ring) + lo % ring) % ring)
            cursor = tostring((tonumber(last) + 1) % ring)
        else
            check(cursor ~= END, "insert index overflow")
            last, cursor = cursor, advance(cursor, 1)
        end
        slots[last] = ARGV[j]
    end
    return save(last)
end
if cmd == "ARSET" or cmd == "ARMSET" then
    check(n >= 3)
    local added = 0
    local function put(k, value)
        check(not less(MAX_INDEX, k), "array index too large")
        if not slots[k] then added = added + 1 end
        slots[k] = value
    end
    if cmd == "ARSET" then
        local start = index(ARGV[2])
        check(n <= MAX_SLOTS + 2)
        for j = 3, n do put(advance(start, j - 3), ARGV[j]) end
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
        for j = 2, n do remove(index(ARGV[j])) end
    else
        check(n >= 3 and n % 2 == 1 and n <= 65)
        for j = 2, n, 2 do
            local a, b = index(ARGV[j]), index(ARGV[j + 1])
            if less(b, a) then a, b = b, a end
            for k in pairs(slots) do
                if not less(k, a) and not less(b, k) then remove(k) end
            end
        end
    end
    return save(removed)
end

-- Only occupied indexes are traversed, even for very wide sparse ranges.
local function endpoint(s)
    if s == "-" then return "0" end
    if s == "+" then return MAX_INDEX end
    return index(s)
end
local a, b = endpoint(ARGV[2]), endpoint(ARGV[3])
local indexes, reverse = {}, less(b, a)
if reverse then a, b = b, a end
for k in pairs(slots) do
    if not less(k, a) and not less(b, k) then indexes[#indexes + 1] = k end
end
table.sort(indexes, reverse and function(x, y) return less(y, x) end or less)

if cmd == "AROP" then
    local op = ARGV[4]
    check(n == (op == "MATCH" and 5 or 4))
    if op == "USED" then return #indexes end
    local fold = ({AND = bit.band, OR = bit.bor, XOR = bit.bxor})[op]
    check(fold or op == "SUM" or op == "MIN" or op == "MAX" or op == "MATCH")
    local result = op == "MATCH" and 0 or nil
    -- Keep both halves of a signed 64-bit operand through the entire fold.
    -- Converting to a double between operands would erase the low mask bits.
    local WORD, high, low = 4294967296
    local function words(value, x)
        x = x < 0 and math.ceil(x) or math.floor(x)
        if math.abs(x) <= 9007199254740991 then
            return math.floor(x / WORD), x % WORD
        end
        local digits = value:match("^[+-]?(%d+)$") or value:match("^[+-]?(%d+)%.%d*$")
        digits = (digits or string.format("%.0f", math.abs(x))):gsub("^0+", "")
        local max = x < 0 and "9223372036854775808" or "9223372036854775807"
        check(not less(max, digits), "array bitwise operand outside i64 range")
        local hi, lo = 0, 0
        for j = 1, #digits do
            lo = lo * 10 + digits:byte(j) - 48
            hi, lo = hi * 10 + math.floor(lo / WORD), lo % WORD
        end
        if x < 0 then return -hi - (lo == 0 and 0 or 1), (-lo) % WORD end
        return hi, lo
    end
    for _, i in ipairs(indexes) do
        local value = get(i)
        local x = tonumber(value)
        if op == "MATCH" then
            if value == ARGV[5] then result = result + 1 end
        elseif x and math.abs(x) < math.huge then
            if fold then
                local hi, lo = words(value, x)
                if high then
                    high, low = fold(high, hi), fold(low, lo)
                else
                    high, low = hi, lo
                end
            elseif op == "SUM" then result = (result or 0) + x
            elseif op == "MIN" then result = math.min(result or x, x)
            else result = math.max(result or x, x) end
        end
    end
    if high then result = high * WORD + low % WORD end
    if not result then return false end
    return string.format("%.17g", result)
end

check(cmd == "ARSCAN" and (n == 3 or (n == 5 and ARGV[4] == "LIMIT")))
local limit = n == 5 and positive(ARGV[5]) or MAX_SLOTS
local out = {}
for i = 1, math.min(#indexes, limit) do
    local k = indexes[i]
    out[i] = {k, get(k)}
end
return out
