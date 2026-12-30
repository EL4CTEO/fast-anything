import type { ProbeMode } from './types.js';
import { entryAdapter, type Site } from './scripting/source.js';
import { params, tokens } from './dynamic/source.js';
import { readJson, writeJson } from './dynamic/lua.js';

function luaSites(text: string) {
  const ts = tokens(text, 'lua');
  const assigned = new Set<string>();
  for (const [i, t] of ts.entries()) {
    if (['_G', '_ENV', 'load', 'dofile', 'loadfile', 'rawset'].includes(t.value)) return [];
    if (t.value === 'local' && ts[i + 1]?.value !== 'function') {
      for (let j = i + 1; j < ts.length; j += 2) {
        assigned.add(ts[j]!.value);
        if (ts[j + 1]?.value !== ',') break;
      }
    }
    if (t.value === '=') {
      for (let j = i - 1; j >= 0; j -= 2) {
        assigned.add(ts[j]!.value);
        if (ts[j - 1]?.value !== ',') break;
      }
    }
  }
  // A class is a table used as the metatable of its objects: `Deck.__index = Deck`.
  const classes: { name: string; at: number }[] = [];
  for (const [i, t] of ts.entries())
    if (
      t.value === '__index' &&
      ts[i - 1]?.value === '.' &&
      ts[i + 1]?.value === '=' &&
      ts[i + 2]?.value === ts[i - 2]?.value
    )
      classes.push({ name: ts[i - 2]!.value, at: ts[i]!.end });
  const word = /^[a-z_]\w*$/i;
  const found: LuaSite[] = [];
  const seen: string[] = [];
  for (const [i, t] of ts.entries()) {
    if (t.value !== 'function') continue;
    const first = ts[i + 1]?.value;
    if (!first || !word.test(first)) continue;
    const dot = ts[i + 2]?.value;
    const owner = dot === '.' || dot === ':' ? first : undefined;
    const name = owner ? ts[i + 3]?.value : first;
    if (!name || !word.test(name)) continue;
    const full = owner ? `${owner}.${name}` : name;
    seen.push(full);
    if (t.depth) continue;
    const args = params(ts, owner ? i + 4 : i + 2);
    if (!args) continue;
    const names = dot === ':' ? ['self', ...args.names] : args.names;
    if (
      args.names.includes(name) ||
      (owner ? reassigned(ts, owner, name) : assigned.has(name)) ||
      /^(?:math|string|utf8|type|getmetatable|setmetatable|next|os|io|table|tonumber)$/.test(first)
    )
      continue;
    const entry = ts[args.close]!.end;
    found.push({
      names,
      entry,
      // Only a class declared above this point is in scope inside the function.
      classes: classes.filter((k) => k.at < entry).map((k) => k.name),
      binding: {
        name: full,
        line: t.line,
        signature: full + '(' + names.join(',') + ')',
        parameters: names.map(() => 'json'),
      },
    });
  }
  return found.filter((s) => seen.indexOf(s.binding.name) === seen.lastIndexOf(s.binding.name));
}

type LuaSite = Site & { classes: string[] };

/** `Owner.name = …` outside its declaration would change which function a call reaches. */
function reassigned(ts: ReturnType<typeof tokens>, owner: string, name: string) {
  return ts.some(
    (t, i) =>
      t.value === owner &&
      ts[i + 1]?.value === '.' &&
      ts[i + 2]?.value === name &&
      ts[i + 3]?.value === '=',
  );
}

function emit(site: LuaSite, mode: ProbeMode) {
  const record = mode === 'record';
  const n = site.names.length;
  return `
  if not _G.__fa_probe_busy${record ? ' and (_G.__fa_probe_count or 0) < 16' : ''} then
    local __fa_probe_call = ${site.binding.name}
    ${record ? 'local __fa_probe_args = {' + site.names.join(',') + '}' : ''}
    local io, os, string, table, math, utf8 = _G.io, _G.os, _G.string, _G.table, _G.math, _G.utf8
    local type, next, getmetatable, tonumber = _G.type, _G.next, _G.getmetatable, _G.tonumber
    local setmetatable = _G.setmetatable
    local __fa_classes = {${site.classes.map((k) => `${k}=${k}`).join(',')}}
    local function __fa_probe_write(row)
      local f = io.open(os.getenv("FAST_ANYTHING_OUTPUT"),"ab")
      if not f then os.exit(86) end
      if f:seek("end") + #row + 1 <= ${record ? 8388608 : 33554432} then
        if not f:write(row,"\\n") then os.exit(86) end
      else ${record ? '_G.__fa_probe_count = 16' : 'os.exit(86)'} end
      if not f:close() then os.exit(86) end
    end
    ${writeJson}
    ${
      record
        ? `
    local before = #__fa_probe_args == ${n} and __fa_probe_encode(__fa_probe_args,true)
    if before and #before <= 2097152 then
      _G.__fa_probe_busy = true
      local results = table.pack(__fa_probe_call(table.unpack(__fa_probe_args,1,${n})))
      _G.__fa_probe_busy = false
      if results.n <= 1 then
        local value = __fa_probe_encode(results[1],false)
        local after = __fa_probe_encode(__fa_probe_args,false)
        if value and after then
          __fa_probe_write('{"args":'..before..',"after":'..after..',"value":'..value..'}')
          _G.__fa_probe_count = (_G.__fa_probe_count or 0) + 1
        end
      end
      return table.unpack(results,1,results.n)
    end`
        : `
    _G.__fa_probe_busy = true
    ${readJson}
    local input = io.open(os.getenv("FAST_ANYTHING_INPUT"),"rb")
    if not input then os.exit(86) end
    for line in input:lines() do
      line = line:gsub("\\r$","")
      if #line > 2097152 then os.exit(86) end
      local args = __fa_probe_read(line)
      if #args ~= ${n} then os.exit(86) end
      local results = table.pack(__fa_probe_call(table.unpack(args,1,${n})))
      if results.n > 1 then os.exit(86) end
      local value = __fa_probe_encode(results[1],false)
      local after = __fa_probe_encode(args,false)
      if not value or not after then os.exit(86) end
      __fa_probe_write('{"after":'..after..',"value":'..value..'}')
    end
    input:close()
    os.exit(0)`
    }
  end`;
}
export const lua = entryAdapter('lua', luaSites, emit);
