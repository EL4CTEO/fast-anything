import type { Adapter, Binding, Inline, ProbeMode, Shape } from './types.js';
import { arrayShape, sameBinding } from './native.js';

type Param = {
  name: string;
  type: string;
  shape: Shape;
  move: boolean;
  mutable: boolean;
  slice: boolean;
};
type Site = { binding: Binding; args: Param[]; result?: string; space: string; body: number };

// A string holds code between ${ and }, which may hold strings again.
function skipString(text: string, at: number): number {
  if (text.startsWith('"""', at)) {
    const end = text.indexOf('"""', at + 3);
    return end < 0 ? -1 : end + 3;
  }
  for (let i = at + 1; i < text.length;) {
    const ch = text[i]!;
    if (ch === '"') return i + 1;
    if (ch === '\\' || text.startsWith('$$', i)) i += 2;
    else if (text.startsWith('${', i)) {
      let depth = 1;
      for (i += 2; depth;) {
        if (i >= text.length) return -1;
        if (text[i] === '"') {
          i = skipString(text, i);
          if (i < 0) return -1;
          continue;
        }
        if (text[i] === '{') depth++;
        else if (text[i] === '}') depth--;
        i++;
      }
    } else i++;
  }
  return -1;
}

// Blank out comments and literals and keep every offset where it was.
function mask(text: string): string | undefined {
  if (text.length > 2_000_000 || text.includes('fa_v5')) return;
  const out: string[] = [];
  const plain = /[^/"']+/y;
  let at = 0;
  while (at < text.length) {
    const start = at;
    const raw = text[at] === '"' && /(?:^|[^\w])r(#*)$/.exec(text.slice(Math.max(0, at - 16), at));
    if (text.startsWith('//', at)) {
      at = text.indexOf('\n', at);
      if (at < 0) at = text.length;
    } else if (raw) {
      const end = text.indexOf('"' + raw[1], at + 1);
      if (end < 0) return;
      at = end + 1 + raw[1]!.length;
    } else if (text[at] === '"') {
      at = skipString(text, at);
      if (at < 0) return;
    } else if (text[at] === "'") {
      const char = /'(?:[^'\\\n]|\\[^\n])+'/y;
      char.lastIndex = at;
      if (!char.exec(text)) return;
      at = char.lastIndex;
    } else {
      plain.lastIndex = at;
      out.push(plain.exec(text)?.[0] ?? text[at]!);
      at += out.at(-1)!.length;
      continue;
    }
    out.push(text.slice(start, at).replace(/[^\n]/g, ' '));
  }
  return out.join('');
}

// Structs of this file that say how they turn into JSON. Another file may declare the same name
// again only in another namespace, which a plain name does not reach.
function structs(code: string) {
  const found = new Set<string>();
  for (const m of code.matchAll(
    /@derive\s*\(([^()]*)\)\s*(?:@\w+(?:\([^()]*\))?\s*)*(?:pub\s+|priv\s+)?struct\s+(\w+)\s*\{/g,
  ))
    if (/\bJson\b/.test(m[1]!)) found.add(m[2]!);
  return found;
}

function shapeOf(type: string, known: Set<string>, depth = 0): Shape | undefined {
  if (/^u(?:8|16|32|64)$/.test(type)) return 'uint';
  if (/^i(?:8|16|32|64)$/.test(type)) return 'int';
  if (/^f(?:32|64)$/.test(type)) return 'float';
  if (type === 'bool') return 'bool';
  if (type === 'str') return 'string';
  if (known.has(type)) return 'json';
  const inner = /^(?:std\.)?(Vec|Option)<(.+)>$/.exec(type);
  if (!inner || depth > 6) return;
  const element = shapeOf(inner[2]!, known, depth + 1);
  if (element) return inner[1] === 'Vec' ? arrayShape(element) : 'json';
}

function parameters(list: string, known: Set<string>): Param[] | undefined {
  const args: Param[] = [];
  let depth = 0,
    start = 0;
  const parts: string[] = [];
  for (let i = 0; i < list.length; i++) {
    if ('<([{'.includes(list[i]!)) depth++;
    else if ('>)]}'.includes(list[i]!)) depth--;
    else if (list[i] === ',' && !depth) {
      parts.push(list.slice(start, i));
      start = i + 1;
    }
  }
  if (list.slice(start).trim()) parts.push(list.slice(start));
  for (const part of parts) {
    const m = /^\s*(?:(mut|move)\s+)?([A-Za-z_]\w*)\s*:\s*([^=]+?)\s*$/.exec(part);
    if (!m || m[2] === '_' || args.some((a) => a.name === m[2])) return;
    let type = m[3]!.replace(/\s+/g, '');
    // A slice is borrowed from a list the caller owns.
    const slice = /^\[([^;[\]]+)\]$/.exec(type);
    if (slice) {
      if (m[1]) return;
      type = `Vec<${slice[1]}>`;
    }
    const shape = shapeOf(type, known);
    if (!shape) return;
    args.push({ name: m[2]!, type, shape, move: m[1] === 'move', mutable: m[1] === 'mut', slice: !!slice });
  }
  return args;
}

function inspect(text: string, file: string): Site[] {
  if (!file.endsWith('.blood')) return [];
  const code = mask(text);
  if (!code) return [];
  const known = structs(code);
  const found: Site[] = [];
  const names = new Map<string, number>();
  const step = /[{}]|\bnamespace\s+([\w.]+)|\bfn\s+([A-Za-z_][\w.]*)\s*/g;
  let depth = 0,
    space = '';
  for (let m = step.exec(code); m; m = step.exec(code)) {
    if (m[0] === '{') depth++;
    else if (m[0] === '}') {
      if (--depth < 0) return [];
    } else if (depth) continue;
    else if (m[1]) space = m[1];
    else if (m[2]) {
      const name = m[2];
      names.set(name, (names.get(name) ?? 0) + 1);
      if (name === 'main' || code[step.lastIndex] !== '(') continue;
      let end = step.lastIndex + 1;
      for (let nested = 1; nested && end < code.length; end++) {
        if (code[end] === '(') nested++;
        else if (code[end] === ')') nested--;
      }
      // Effects, failures and contracts come between the result and the body. A function that
      // needs a service or may fail cannot be called with nothing but its arguments.
      const head = /^\s*(?:->\s*([\w.<>,\s]+?))?\s*(?:needs\s*\{\s*\}\s*)?\{/.exec(
        code.slice(end, end + 2000),
      );
      const args = head && parameters(code.slice(step.lastIndex + 1, end - 1), known);
      const result = head?.[1]?.replace(/\s+/g, '');
      if (!head || !args || (result && !shapeOf(result, known))) continue;
      found.push({
        binding: {
          name,
          line: code.slice(0, m.index).split('\n').length,
          parameters: args.map((a) => a.shape),
          signature: `${name}(${args.map((a) => (a.move ? 'move ' : a.mutable ? 'mut ' : '') + a.type).join(',')})->(${result ?? ''})`,
        },
        args,
        ...(result ? { result } : {}),
        space,
        body: end + head[0].length,
      });
    }
  }
  // The replay is written after the last line, under the function's own namespace.
  return depth ? [] : found.filter((site) => names.get(site.binding.name) === 1 && (site.space || !space));
}

// Text inside a Blood string. JSON escapes every control character already.
const quote = (s: string) =>
  '"' + s.replaceAll('\\', '\\\\').replaceAll('"', '\\"').replaceAll('$', '$$$$') + '"';
const json = (arg: { type: string }, value: string) => `std.json.encode<${arg.type}>(${value})`;

// `dbg` is the one way a function without effects can write. It works in --dev builds only, on
// standard error, and the coordinator stops reading after enough calls.
function recorder({ args }: Site, prefix: string) {
  // Only a list knows how to become JSON, so a borrowed slice is copied into one.
  const lists = args.flatMap((a, i) =>
    a.slice
      ? [
          `    let fa_v5_list${i}: ${a.type} = []`,
          `    for fa_v5_item in ${a.name} { fa_v5_list${i}.push(fa_v5_item.clone()) }`,
        ]
      : [],
  );
  const values = args.map((a, i) => '${' + json(a, a.slice ? 'fa_v5_list' + i : a.name) + '}');
  return ['', ...lists, `    let _ = dbg("${prefix}{\\"args\\":[${values.join(',')}]}")`, ''].join('\n');
}

// Results are text that holds JSON, so a number too wide for JavaScript is compared digit by digit.
function answers(site: Site, prefix: string, payload: string) {
  const { args, result, binding } = site;
  const text = (value: string) => `std.json.encode<str>(${value})`;
  const calls = payload
    .trimEnd()
    .split('\n')
    .map((line) => {
      const row = JSON.parse(line) as unknown[];
      // Slice the original text: parsing and printing again would lose the sign of -0.
      const parts = split(line, row.length);
      return [
        '    {',
        ...args.map(
          (a, i) => `        let a${i}: ${a.type} = std.json.decode<${a.type}>(${quote(parts[i]!)})?`,
        ),
        ...args.flatMap((a, i) => (a.move ? [`        let b${i}: str = ${json(a, 'a' + i)}`] : [])),
        `        ${result ? `let value: ${result} = ` : ''}${binding.name}(${args.map((a, i) => (a.move ? 'move ' : a.mutable ? 'mut ' : '') + 'a' + i).join(', ')})`,
        `        out.push("${prefix}{\\"value\\":")`,
        `        out.push(${result ? text(json({ type: result }, 'value')) : '"null"'})`,
        '        out.push(",\\"after\\":[")',
        ...args.flatMap((a, i) => [
          ...(i ? ['        out.push(",")'] : []),
          `        out.push(${text(a.move ? 'b' + i : json(a, 'a' + i))})`,
        ]),
        '        out.push("]}\\n")',
        '    }',
      ].join('\n');
    });
  return `
fn fa_v5_answers() -> str fails { std.json.Bad } {
    let out = ""
${calls.join('\n')}
    out
}
`;
}

// The items of a compact JSON array, as they are written.
function split(line: string, count: number) {
  const parts: string[] = [];
  let depth = 0,
    start = 1;
  for (let i = 1; i < line.length; i++) {
    const ch = line[i]!;
    if (ch === '"') {
      for (i++; line[i] !== '"'; i++) if (line[i] === '\\') i++;
    } else if ('[{'.includes(ch)) depth++;
    else if ((ch === ',' || i === line.length - 1) && !depth) {
      if (i > start) parts.push(line.slice(start, i));
      start = i + 1;
    } else if (']}'.includes(ch)) depth--;
  }
  if (parts.length !== count) throw new Error('Unreadable call input.');
  return parts;
}

export const blood: Adapter = {
  languages: ['blood'],
  inline: true,
  // Effects are part of a signature, so the replay is a program of its own beside the original.
  entry: (mode) => (mode === 'replay' ? 'fa_v5.main' : undefined),
  discover: (text, file) => inspect(text, file).map((site) => site.binding),
  instrument(text: string, file: string, target: Binding, mode: ProbeMode, inline?: Inline) {
    const site = inspect(text, file).find((s) => sameBinding(s.binding, target));
    if (!site || !inline) return;
    if (mode === 'record') {
      return text.slice(0, site.body) + recorder(site, inline.prefix) + text.slice(site.body);
    }
    if (!inline.payload) return;
    const call = (site.space ? site.space + '.' : '') + 'fa_v5_answers';
    return `${text.trimEnd()}

${site.space ? `namespace ${site.space}\n` : ''}${answers(site, inline.prefix, inline.payload)}
namespace fa_v5

pub fn main() needs { std.sys.Stdio } fails { std.sys.IoError } {
    std.sys.Stdio.write_out((try ${call}()).ok() ?? "")?
}
`;
  },
};
