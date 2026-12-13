#!lua flags=no-writes
-- Both EVAL_RO and the shebang enforce read-only execution on the backend.
local target = table.remove(ARGV, 1)
local selected
local function register(name, callback)
  if type(name) == 'table' then
    callback, name = name.callback, name.function_name
  end
  if name == target then selected = callback end
end

local function init(redis, server)
-- LIBRARY_BODY
end

local api = setmetatable({register_function = register}, {__index = redis})
init(api, api)
if type(selected) ~= 'function' then return redis.error_reply('ERR Function not found') end
return selected(KEYS, ARGV)
