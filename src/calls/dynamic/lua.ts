// Lua has no standard JSON module. This reader accepts the coordinator's
// compact list/scalar grammar. In particular it never compiles input text.
const reader = String.raw`
    local function __fa_probe_read(line)
      local pos = 1
      local escapes = {['"']='"', ['\\']='\\', ['/']='/', b='\b', f='\f', n='\n', r='\r', t='\t'}
      local function hex()
        local h = line:sub(pos,pos+3)
        if not h:match('^%x%x%x%x$') then __fa_probe_invalid() end
        pos = pos + 4
        return tonumber(h,16)
      end
      local function quoted()
        local parts = {}
        pos = pos+1
        while true do
          local j = line:find('[%z\1-\31"\\]',pos)
          if not j then __fa_probe_invalid() end
          parts[#parts+1] = line:sub(pos,j-1)
          local c = line:sub(j,j)
          pos = j+1
          if c == '"' then return table.concat(parts) end
          if c ~= '\\' then __fa_probe_invalid() end
          local esc = line:sub(pos,pos)
          pos = pos+1
          if esc == 'u' then
            local cp = hex()
            if cp >= 0xd800 and cp <= 0xdbff then
              if line:sub(pos,pos+1) ~= '\\u' then __fa_probe_invalid() end
              pos = pos+2
              local low = hex()
              if low < 0xdc00 or low > 0xdfff then __fa_probe_invalid() end
              cp = 0x10000 + (cp-0xd800)*1024 + (low-0xdc00)
            elseif cp >= 0xdc00 and cp <= 0xdfff then __fa_probe_invalid() end
            parts[#parts+1] = utf8.char(cp)
          elseif escapes[esc] then parts[#parts+1] = escapes[esc]
          else __fa_probe_invalid() end
        end
      end
      local function parse(depth)
        if depth >= 16 then __fa_probe_invalid() end
        local c = line:sub(pos,pos)
        if c == '[' then
          pos = pos+1
          local a = {}
          if line:sub(pos,pos) ~= ']' then
            while true do
              if #a >= 300000 then __fa_probe_invalid() end
              a[#a+1] = parse(depth+1)
              if line:sub(pos,pos) ~= ',' then break end
              pos = pos+1
            end
          end
          if line:sub(pos,pos) ~= ']' then __fa_probe_invalid() end
          pos = pos+1
          return a
        elseif c == '{' then
          pos = pos+1
          local o, count, class = {}, 0, nil
          if line:sub(pos,pos) ~= '}' then
            while true do
              if count >= 300000 or line:sub(pos,pos) ~= '"' then __fa_probe_invalid() end
              local key = quoted()
              if line:sub(pos,pos) ~= ':' then __fa_probe_invalid() end
              pos = pos+1
              local item = parse(depth+1)
              if key == '@' then class = __fa_classes[item] or __fa_probe_invalid()
              else o[key] = item end
              count = count+1
              if line:sub(pos,pos) ~= ',' then break end
              pos = pos+1
            end
          end
          if line:sub(pos,pos) ~= '}' then __fa_probe_invalid() end
          pos = pos+1
          if class then setmetatable(o, class) end
          return o
        elseif c == '"' then return quoted()
        elseif line:sub(pos,pos+3) == 'true' then pos = pos+4; return true
        elseif line:sub(pos,pos+4) == 'false' then pos = pos+5; return false
        else
          local number = line:match('^-?%d+',pos)
          if not number or number:match('^-?0%d') then __fa_probe_invalid() end
          local rest = line:match('^%.%d+',pos+#number) or ''
          rest = rest .. (line:match('^[eE][+-]?%d+',pos+#number+#rest) or '')
          pos = pos+#number+#rest
          local n = tonumber(number..rest)
          if #number > 17 or not n or n < -9007199254740991 or n > 9007199254740991 then __fa_probe_invalid() end
          return n
        end
      end
      local args = parse(0)
      if pos ~= #line+1 or type(args) ~= 'table' or not utf8.len(line) then __fa_probe_invalid() end
      return args
    end`;

const writer = String.raw`
    local function __fa_probe_encode(value,before)
      local seen = {}
      local budget = before and 2097152 or 8388608
      local function escape(c)
        if c == '"' or c == '\\' then return '\\' .. c end
        return string.format('\\u%04x',c:byte())
      end
      local function walk(v,depth)
        if depth >= 16 or budget <= 0 then return nil end
        budget = budget-1
        local kind = type(v)
        if kind == 'nil' then return 'null' end
        if kind == 'boolean' then return v and 'true' or 'false' end
        if kind == 'number' and __fa_probe_integer(v) then
          local s = string.format('%d',v)
          if v >= -9007199254740991 and v <= 9007199254740991 then return s end
          if not before then return '"'..s..'"' end
          return nil
        end
        -- A float, finite and small enough to survive the trip; 1.0 stays a float.
        if kind == 'number' and v >= -9007199254740991 and v <= 9007199254740991 then
          local s = string.format('%.17g',v)
          return s:find('[%.eE]') and s or s..'.0'
        end
        if kind == 'string' then
          budget = budget-#v
          if budget < 0 or not utf8.len(v) then return nil end
          return '"'..v:gsub('[%z\1-\31"\\]',escape)..'"'
        end
        if kind ~= 'table' or seen[v] then return nil end
        local meta, class = getmetatable(v), nil
        if meta ~= nil then
          for name, known in next,__fa_classes do
            if known == meta then class = name end
          end
          if not class then return nil end
        end
        seen[v] = true
        local count, high = 0, 0
        local keys = {}
        for key in next,v do
          if type(key) == 'string' and key ~= '@' then keys[#keys+1] = key end
        end
        if #keys > 0 or class then
          local total = 0
          for _ in next,v do total = total+1 end
          if total ~= #keys or total > 300000 or total > budget then return nil end
          table.sort(keys)
          local out = {}
          if class then out[1] = '"@":"'..class..'"' end
          for _, key in ipairs(keys) do
            local k, item = walk(key,depth+1), walk(rawget(v,key),depth+1)
            if not k or not item then return nil end
            out[#out+1] = k..':'..item
          end
          if not before then seen[v] = nil end
          return '{'..table.concat(out,',')..'}'
        end
        for key in next,v do
          if not __fa_probe_integer(key) or key < 1 then return nil end
          count = count+1
          if key > high then high = key end
          if count > 300000 or count > budget then return nil end
        end
        if count ~= high then return nil end
        local out = {}
        for i=1,count do
          out[i] = walk(v[i],depth+1)
          if not out[i] then return nil end
        end
        if not before then seen[v] = nil end
        return '['..table.concat(out,',')..']'
      end
      return walk(value,0)
    end`;

export const readJson = 'local function __fa_probe_invalid() os.exit(86) end\n' + reader;
// `__fa_classes` (name to metatable) and ipairs, rawget come from the surrounding script.
export const writeJson =
  "local function __fa_probe_integer(v) return math.type(v)=='integer' end\n" + writer;
export const luauReadJson =
  'local __fa_classes = {}\nlocal function __fa_probe_invalid() error("Invalid call input",0) end\n' +
  reader;
// Luau uses binary64 numbers. Results outside the safe range have already
// lost precision and cannot be recovered as decimal strings.
export const luauWriteJson =
  `local __fa_classes = {}\nlocal function __fa_probe_integer(v)
  return type(v)=='number' and v%1==0 and v>=-9007199254740991 and v<=9007199254740991
end\n` + writer;
