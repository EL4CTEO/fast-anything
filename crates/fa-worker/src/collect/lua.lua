-- Runs a Lua script and samples its stack every few thousand instructions. A call hook would slow
-- call-heavy programs many times over; sampling costs little and keeps their real shape.
-- What the script waits for is timed from outside: its own clock stands still meanwhile. Each wait writes a
-- mark to a file when it begins and one when it ends.
local out, marks, script = arg[1], assert(io.open(arg[2], "w")), arg[3]
local getinfo, sethook, clock, exit, open = debug.getinfo, debug.sethook, os.clock, os.exit, io.open
local me = getinfo(1, "S").source
-- Lua 5.1 has `unpack` as a global.
local unpack = table.unpack or unpack
local rows, known = {}, setmetatable({}, { __mode = "k" })
local samples, last = 0, clock()
local waits, asked, paths, pipes = {}, {}, setmetatable({}, { __mode = "k" }), setmetatable({}, { __mode = "k" })

-- The name a function was declared with (`Deck:shared`), which the call site does not always say.
local sources = {}
local function declared(path, number)
  local lines = sources[path]
  if not lines then
    lines = {}
    local file = open(path, "r")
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
  local main = info.what == "main"
  local name = main and "<module>" or declared(source:sub(2), info.linedefined)
  if (main or info.what == "Lua") and name and source ~= me and source:sub(1, 1) == "@" then
    local file = source:sub(2):gsub("\\", "/"):gsub("^%./", "")
    local key = file .. ":" .. info.linedefined
    found = rows[key]
    if not found then
      found = { file = file, line = math.max(info.linedefined, 1), self = 0, total = 0, at = 0, lines = {}, name = name }
      rows[key] = found
    end
  end
  known[f] = found
  return found
end

-- The functions of the project on the stack, innermost first and once each, with the line each is at.
local function stack(level)
  local found = {}
  samples = samples + 1
  for at = level + 1, 200 do
    local info = getinfo(at, "fl")
    if not info then break end
    local r = row(info.func)
    if r and r.at ~= samples then
      r.at = samples
      found[#found + 1] = { r, info.currentline }
    end
  end
  return found
end

-- The time goes to the innermost function, as its own (library functions it called included), and to every
-- function above it.
local function spend(seconds, on)
  for i, at in ipairs(on) do
    local r, line = at[1], at[2]
    if i == 1 then r.self = r.self + seconds end
    r.total = r.total + seconds
    r.lines[line] = (r.lines[line] or 0) + seconds
  end
end

local function sample()
  spend(clock() - last, stack(2))
  last = clock()
end

-- Waits for something outside: a program, or the time to pass.
local function wait(kind, what, f, ...)
  spend(clock() - last, stack(2))
  waits[#waits + 1] = { kind = kind, what = what, on = stack(2) }
  marks:write("b")
  marks:flush()
  return (function(...)
    marks:write("e")
    marks:flush()
    last = clock()
    return ...
  end)(f(...))
end

-- Reads a file: the system does that on the clock of the script.
local function reads(path, f, ...)
  local on = stack(2)
  spend(clock() - last, on)
  local began = clock()
  return (function(...)
    last = clock()
    spend(last - began, on)
    if on[1] then
      local r, line = on[1][1], on[1][2]
      local key = r.file .. "\t" .. r.name .. "\t" .. line
      local site = asked[key] or { on = on[1], seconds = 0, count = 0, distinct = 0, paths = {} }
      asked[key] = site
      site.seconds, site.count = site.seconds + last - began, site.count + 1
      if not site.paths[path] then site.paths[path], site.distinct = true, site.distinct + 1 end
    end
    return ...
  end)(f(...))
end

-- A command that only sleeps is a pause, whatever program does it.
local function command(line)
  local program = (tostring(line):match("^%s*(%S+)") or ""):gsub(".*[/\\]", ""):gsub("%.exe$", "")
  if program == "sleep" or program == "timeout" then return "sleep" end
  return "process", program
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
  local ids, functions, waited, read = {}, {}, {}, {}
  for _, r in pairs(rows) do
    local lines = {}
    for line, spent in pairs(r.lines) do lines[#lines + 1] = string.format("[%d,%.9f]", line, spent) end
    ids[r] = #functions
    functions[#functions + 1] = string.format('{"file":%s,"name":%s,"line":%d,"self":%.9f,"total":%.9f,"lines":[%s]}',
      text(r.file), text(r.name), r.line, r.self, r.total, table.concat(lines, ","))
  end
  for _, w in ipairs(waits) do
    local on = {}
    for _, at in ipairs(w.on) do on[#on + 1] = string.format("[%d,%d]", ids[at[1]], at[2]) end
    waited[#waited + 1] = string.format('{"kind":"%s","what":%s,"on":[%s]}', w.kind, w.what and text(w.what) or "null",
      table.concat(on, ","))
  end
  for _, s in pairs(asked) do
    read[#read + 1] = string.format('{"at":[%d,%d],"seconds":%.9f,"count":%d,"distinct":%d}', ids[s.on[1]], s.on[2],
      s.seconds, s.count, s.distinct)
  end
  local file = assert(open(out, "w"))
  file:write('{"functions":[', table.concat(functions, ","), '],"waits":[', table.concat(waited, ","), '],"reads":[',
    table.concat(read, ","), "]}")
  file:close()
end

local execute, popen, lines = os.execute, io.popen, io.lines
os.execute = function(line, ...)
  if not line then return execute() end
  local kind, what = command(line)
  return wait(kind, what, execute, line, ...)
end
if popen then
  io.popen = function(line, ...)
    local kind, what = command(line)
    return (function(file, ...)
      if file then pipes[file] = { kind, what } end
      return file, ...
    end)(wait(kind, what, popen, line, ...))
  end
end
io.open = function(path, mode, ...)
  if mode and not mode:find("r", 1, true) then return open(path, mode, ...) end
  return (function(file, ...)
    if file then paths[file] = path end
    return file, ...
  end)(reads(path, open, path, mode, ...))
end
io.lines = function(path, ...)
  if not path then return lines() end
  return reads(path, lines, path, ...)
end
-- The methods of every open file. Only reading a whole file at once is timed: a call for each line would cost
-- more than the line.
local methods = getmetatable(io.stdout).__index
if type(methods) == "table" then
  local read, each, close = methods.read, methods.lines, methods.close
  methods.read = function(file, what, ...)
    local pipe = pipes[file]
    if pipe then return wait(pipe[1], pipe[2], read, file, what, ...) end
    if paths[file] and (what == "a" or what == "*a") then return reads(paths[file], read, file, what, ...) end
    if what == nil then return read(file) end
    return read(file, what, ...)
  end
  methods.lines = function(file, ...)
    local pipe, step = pipes[file], each(file, ...)
    if not pipe then return step end
    return function() return wait(pipe[1], pipe[2], step) end
  end
  methods.close = function(file)
    local pipe = pipes[file]
    if pipe then return wait(pipe[1], pipe[2], close, file) end
    return close(file)
  end
end
-- Modules that can pause: LuaSocket, luaposix and lua-system.
local load = require
require = function(name)
  local got = { load(name) }
  local module = got[1]
  if type(module) == "table" and type(name) == "string" and not known[module] then
    for _, field in ipairs({ "sleep", "usleep", "nanosleep" }) do
      local pause = rawget(module, field)
      if type(pause) == "function" and getinfo(pause, "S").what == "C" then
        known[module] = true
        module[field] = function(...) return wait("sleep", nil, pause, ...) end
      end
    end
  end
  return unpack(got)
end

os.exit = function(...) write(); exit(...) end
local rest = { unpack(arg, 4) }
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
