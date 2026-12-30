-- Runs a Lua script and samples its stack every few thousand instructions. A call hook would slow
-- call-heavy programs many times over; sampling costs little and keeps their real shape.
local out, script = arg[1], arg[2]
local getinfo, sethook, clock, exit = debug.getinfo, debug.sethook, os.clock, os.exit
local me = getinfo(1, "S").source
-- Lua 5.1 has `unpack` as a global.
local unpack = table.unpack or unpack
local rows, known = {}, setmetatable({}, { __mode = "k" })
local wall, samples, last = 0, 0, clock()

-- The name a function was declared with (`Deck:shared`), which the call site does not always say.
local sources = {}
local function declared(path, number)
  local lines = sources[path]
  if not lines then
    lines = {}
    local file = io.open(path, "r")
    if file then
      for text in file:lines() do lines[#lines + 1] = text end
      file:close()
    end
    sources[path] = lines
  end
  local text = lines[number] or ""
  local name = text:match("function%s+([%w_%.:]+)%s*%(") or text:match("([%w_%.:]+)%s*=%s*function")
  return name and (name:gsub(":", "."))
end

-- The row of a function written in the project, or false.
local function row(f)
  local found = known[f]
  if found ~= nil then return found end
  local info = getinfo(f, "S")
  local source = info.source
  found = false
  if info.what == "Lua" and source ~= me and source:sub(1, 1) == "@" then
    local file = source:sub(2):gsub("\\", "/"):gsub("^%./", "")
    local key = file .. ":" .. info.linedefined
    found = rows[key]
    if not found then
      found = { file = file, line = info.linedefined, self = 0, total = 0, at = 0,
        name = declared(source:sub(2), info.linedefined) }
      rows[key] = found
    end
  end
  known[f] = found
  return found
end

-- The time since the last sample goes to the innermost project function, as its own (library
-- functions it called included), and to every project function above it, once each.
local function sample()
  local now = clock()
  local spent = now - last
  samples, wall = samples + 1, wall + spent
  local own = true
  for level = 2, 200 do
    local info = getinfo(level, "f")
    if not info then break end
    local r = row(info.func)
    if r then
      if own then r.self, own = r.self + spent, false end
      if r.at ~= samples then r.total, r.at = r.total + spent, samples end
    end
  end
  last = clock()
end

local function watch(thread)
  if thread then sethook(thread, sample, "", 5000) else sethook(sample, "", 5000) end
end

local function text(s)
  return '"' .. s:gsub('[%c"\\]', function(c) return string.format("\\u%04x", c:byte()) end) .. '"'
end

local written = false
local function write()
  if written then return end
  written = true
  sethook()
  local whole = math.max(wall, 1e-9)
  local parts = {}
  for _, r in pairs(rows) do
    if r.name and r.total > 0 then
      parts[#parts + 1] = string.format('{"file":%s,"name":%s,"line":%d,"self":%.6f,"total":%.6f,"share":%.6f}',
        text(r.file), text(r.name), r.line, r.self, r.total, math.min(r.self / whole, 1))
    end
  end
  local file = assert(io.open(out, "w"))
  file:write('{"functions":[', table.concat(parts, ","), "]}")
  file:close()
end

os.exit = function(...) write(); exit(...) end
local rest = { unpack(arg, 3) }
arg = { [0] = script, unpack(rest) }
local chunk = assert(loadfile(script))
local create = coroutine.create
coroutine.create = function(f)
  local thread = create(f)
  watch(thread)
  return thread
end
coroutine.wrap = function(f)
  local thread = coroutine.create(f)
  local function give(ok, ...)
    if not ok then error((...), 0) end
    return ...
  end
  return function(...) return give(coroutine.resume(thread, ...)) end
end
watch()
last = clock()
local ok, problem = pcall(chunk, unpack(rest))
write()
if not ok then error(problem, 0) end
