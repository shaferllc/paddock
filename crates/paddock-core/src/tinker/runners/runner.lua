-- Paddock Tinker runner for Lua / LuaJIT. Piped on stdin; code in PADDOCK_TINKER_CODE.
local NONCE, CODE = os.getenv("PADDOCK_TINKER_NONCE"), os.getenv("PADDOCK_TINKER_CODE") or ""
local out = io.stdout

local function q(s)
  return '"' .. s:gsub('[%c"\\]', function(c) return string.format("\\u%04x", c:byte()) end) .. '"'
end
local function emit(t, body)
  out:write('{"t":"' .. t .. '",' .. body .. (NONCE and (',"n":' .. q(NONCE)) or "") .. "}\n")
  out:flush()
end

local function node(v, d, seen)
  local k = type(v)
  if k == "nil" then return '{"k":"null"}' end
  if k == "boolean" then return '{"k":"bool","v":' .. tostring(v) .. "}" end
  if k == "number" then
    if v ~= v or v == math.huge or v == -math.huge then return '{"k":"float","v":null,"repr":' .. q(tostring(v)) .. "}" end
    if v == math.floor(v) and math.abs(v) < 2 ^ 53 and not tostring(v):find("%.") then return '{"k":"int","v":' .. string.format("%.0f", v) .. "}" end
    return '{"k":"float","v":' .. string.format("%.17g", v) .. "}"
  end
  if k == "string" then
    return '{"k":"string","v":' .. q(v:sub(1, 20000)) .. ',"len":' .. #v .. ',"truncated":' .. tostring(#v > 20000) .. "}"
  end
  if k == "function" then
    local i = debug.getinfo(v, "S")
    return '{"k":"closure","file":' .. q(i.short_src) .. ',"line":' .. math.max(i.linedefined, 0) .. "}"
  end
  if k ~= "table" then return '{"k":"resource","type":' .. q(k) .. "}" end
  if seen[v] then return '{"k":"recursion","ref":"#0"}' end
  if d >= 6 then return '{"k":"depth","class":"table"}' end
  seen[v] = true
  local keys = {}
  for key in pairs(v) do keys[#keys + 1] = key end
  table.sort(keys, function(a, b)
    if type(a) == "number" and type(b) == "number" then return a < b end
    return tostring(a) < tostring(b)
  end)
  local list = #keys == #v
  local items = {}
  for i = 1, math.min(#keys, 200) do
    local key = keys[i]
    local jk = type(key) == "number" and string.format("%.14g", list and key - 1 or key) or q(tostring(key))
    items[#items + 1] = '{"key":' .. jk .. ',"value":' .. node(v[key], d + 1, seen) .. "}"
  end
  seen[v] = nil
  return '{"k":"array","len":' .. #keys .. ',"list":' .. tostring(list) .. ',"items":[' .. table.concat(items, ",") .. '],"truncated":' .. tostring(#keys > 200) .. "}"
end

local function user_line()
  for level = 2, 20 do
    local i = debug.getinfo(level, "Sl")
    if not i then break end
    if i.source == "=tinker" then return i.currentline end
  end
  return "null"
end
local function stdout(text) emit("stdout", '"line":' .. user_line() .. ',"text":' .. q(text)) end
print = function(...)
  local parts = {}
  for i = 1, select("#", ...) do parts[i] = tostring((select(i, ...))) end
  stdout(table.concat(parts, "\t") .. "\n")
end
io.write = function(...)
  local parts = {}
  for i = 1, select("#", ...) do parts[i] = tostring((select(i, ...))) end
  stdout(table.concat(parts))
end
dump = function(...)
  for i = 1, select("#", ...) do emit("dump", '"line":' .. user_line() .. ',"value":' .. node((select(i, ...)), 0, {})) end
  return ...
end

emit("start", '"driver":"plain","language":"lua","runtime":' .. q(jit and jit.version or _VERSION))
local load_ = loadstring or load
local function fail(err)
  local msg = tostring(err)
  local line = msg:match("tinker:(%d+):") or "0"
  emit("error", '"class":"LuaError","message":' .. q((msg:gsub("^tinker:%d+: ", ""))) .. ',"file":"tinker","line":' .. line .. ',"trace":[]')
end

-- A trailing expression becomes the result: try `return <last lines>`.
local lines = {}
for l in (CODE .. "\n"):gmatch("(.-)\n") do lines[#lines + 1] = l end
while #lines > 0 and lines[#lines]:match("^%s*$") do lines[#lines] = nil end
local chunk, at
for i = #lines, 1, -1 do
  local head = table.concat(lines, "\n", 1, i - 1)
  local tail = table.concat(lines, "\n", i):gsub("^%s*return%s", "")
  if load_(head, "=tinker") then
    local f = load_(head .. "\nreturn " .. tail, "=tinker")
    if f then chunk, at = f, i break end
  end
end
local ok = true
local err
if not chunk then chunk, err = load_(CODE, "=tinker") end
if not chunk then
  fail(err); ok = false
else
  local function pack(...) return select("#", ...), { ... } end
  local n, r = pack(pcall(chunk))
  if not r[1] then
    fail(r[2]); ok = false
  elseif at and n > 1 then
    emit("result", '"line":' .. at .. ',"value":' .. node(r[2], 0, {}))
  end
end
emit("end", '"ms":' .. math.floor(os.clock() * 1000) .. ',"memory_peak":' .. math.floor(collectgarbage("count") * 1024) .. ',"queries":0,"ok":' .. tostring(ok))
