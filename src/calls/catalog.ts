import { existsSync, readFileSync, statSync } from 'node:fs';
import { z } from 'zod';
import { language, protectedSource, sourceFocus } from '../languages.js';
import type { Scan, SymbolRef, Options, Hot } from '../model.js';
import { symbolId } from '../meta.js';
import { safe } from '../workspace.js';
import type { Adapter, Binding } from './types.js';

import { modules } from './registry.js';

export async function adapter(language: string): Promise<Adapter | undefined> {
  if (!Object.hasOwn(modules, language)) return;
  const module = modules[language]!;
  const a: Adapter = (await import('./' + module + '.js'))[module];
  if (!a?.languages.includes(language)) throw new Error('Missing call adapter for ' + language);
  return a;
}

const argv = z.array(z.string().min(1).max(8192)).min(1).max(64);
const shape = z.enum(['int', 'uint', 'float', 'bool', 'string', 'ints', 'uints', 'strings', 'json']);
const driver = z
  .strictObject({
    file: z.string().min(1).max(1000),
    name: z.string().regex(/^[^\x00-\x1f:]{1,256}$/),
    line: z.number().int().min(1),
    parameters: z.array(shape).max(32),
    run: argv,
    record: argv.optional(),
    transport: z.enum(['stdio', 'files', 'json', 'text']).default('stdio'),
    cases: z.array(z.array(z.unknown()).max(32)).min(1).max(16).optional(),
    generate: z.boolean().default(true),
  })
  .refine((t) => !t.cases || !t.record)
  .refine((t) => !['text', 'json'].includes(t.transport) || !!t.cases)
  .refine((t) => t.transport !== 'text' || (t.parameters.length === 1 && t.parameters[0] === 'string'));
const config = z.strictObject({ version: z.literal(1), targets: z.array(driver).min(1).max(64) });
export type Driver = z.infer<typeof driver>;
export type Site = { target: SymbolRef; adapter: string; binding: Binding; driver?: Driver };

function matches(target: SymbolRef, focus?: string) {
  return !focus || focus === symbolId(target) || focus === target.file || focus === target.name;
}
export function source(root: string, file: string) {
  const src = safe(root, file);
  const stat = statSync(src);
  if (!stat.isFile() || stat.size > 2 * 1024 * 1024 || protectedSource(file))
    throw new Error('Expected an application source under 2 MiB.');
  const text = readFileSync(src, 'utf8');
  if (text.includes('\ufffd') || text.includes('\0'))
    throw new Error('Expected a UTF-8 application source.');
  return text;
}

export const configured = (root: string) => existsSync(safe(root, 'fast-replay.json'));

export function fromInputs(root: string, options: Options): Site {
  const { inputs, focus, argv } = options;
  if (!inputs || !focus || !argv?.length)
    throw new Error('Use --inputs FILE with --focus SOURCE and a command after --.');
  const { file, name, line } = sourceFocus(root, focus).symbol;
  if (file.toLowerCase() === inputs.toLowerCase())
    throw new Error('Choose a source file separate from the input cases.');
  let cases: string[][];
  try {
    const path = safe(root, inputs);
    const stat = statSync(path);
    if (!stat.isFile() || stat.size > 1024 * 1024) throw new Error();
    const text = new TextDecoder('utf-8', { fatal: true }).decode(readFileSync(path));
    const list = z.array(z.string()).min(1).max(16).parse(JSON.parse(text));
    if (list.some((x) => !x.isWellFormed())) throw new Error();
    cases = list.map((s) => [s]);
  } catch {
    throw new Error('Expected --inputs to name a local UTF-8 JSON array of 1–16 strings up to 1 MiB.');
  }
  const d = driver.parse({
    file,
    name: name === '[workload]' ? '[stdin]' : name,
    line,
    parameters: ['string'],
    run: argv,
    transport: 'text',
    cases,
  });
  return {
    adapter: 'command',
    target: { file, name: d.name, line },
    driver: d,
    binding: { name: d.name, line, parameters: d.parameters, signature: d.name },
  };
}

export function fromConfig(root: string, focus?: string): Site {
  let targets: Driver[];
  try {
    const path = safe(root, 'fast-replay.json');
    if (!statSync(path).isFile() || statSync(path).size > 2 * 1024 * 1024) throw new Error();
    targets = config.parse(JSON.parse(readFileSync(path, 'utf8').replace(/^\uFEFF/, ''))).targets;
  } catch {
    throw new Error('Invalid fast-replay.json. Check the version, targets, parameters, command and cases.');
  }
  const selected = targets.filter((t) => matches(t, focus));
  if (selected.length !== 1)
    throw new Error('Choose a single --focus path::function from fast-replay.json.');
  const d = selected[0]!;
  const { file, name, line, parameters } = d;
  sourceFocus(root, file);
  if (line > source(root, file).split('\n').length)
    throw new Error('Invalid source line in fast-replay.json.');
  const adapter = ['text', 'json'].includes(d.transport) ? 'command' : 'driver';
  return {
    adapter,
    target: { file, name, line },
    driver: d,
    binding: { name, line, parameters, signature: name },
  };
}

function same(h: SymbolRef, b: Binding) {
  return h.name === b.name || (h.line === b.line && h.name.split(/(?:\.|::|\\|->)/).at(-1) === b.name);
}

// A method and a free function may have the same short name. Never move a
// hot method's samples to an unrelated declaration because it ranks first.
export function measuredTarget(hot: Hot[], target: SymbolRef) {
  const rows = hot.filter((h) => h.symbol.file === target.file);
  const direct = rows.filter((h) => h.symbol.name === target.name);
  if (direct.length === 1) return direct[0];
  const qualified = (direct.length ? direct : rows).filter(
    (h) => h.symbol.line === target.line && h.symbol.name.split(/(?:\.|::|\\|->)/).at(-1) === target.name,
  );
  return qualified.length === 1 ? qualified[0] : undefined;
}

export async function discover(root: string, scan: Scan, focus?: string): Promise<Site[]> {
  const sites: Site[] = [];
  const parsed = new Map<string, Binding[]>();
  const hot = scan.hot.filter((h) => h.known && !protectedSource(h.symbol.file));
  if (
    focus &&
    !hot.some((h) => matches(h.symbol, focus) || focus.startsWith(h.symbol.file + '::')) &&
    (focus.includes('::') || focus.includes('.'))
  ) {
    hot.unshift(sourceFocus(root, focus));
  }
  let budget = 4 * 1024 * 1024;
  for (const { symbol: h } of hot) {
    const file = h.file,
      kind = language(file);
    if (!Object.hasOwn(modules, kind)) continue;
    if (focus?.includes('::') && !focus.startsWith(file + '::')) continue;
    if (!parsed.has(file)) {
      if (budget <= 0) break;
      try {
        const text = source(root, file);
        budget -= Buffer.byteLength(text);
        const a = await adapter(kind);
        parsed.set(file, a?.discover(text, file, root) ?? []);
      } catch {
        parsed.set(file, []);
      }
    }
    const declarations = parsed.get(file)!;
    for (const binding of declarations) {
      if (declarations.filter((d) => d.name === binding.name).length !== 1) continue;
      if (h.name !== '[workload]' && !same(h, binding) && !focus) continue;
      const target = { file, name: binding.name, line: binding.line };
      if (!matches(target, focus) && !(same(h, binding) && matches(h, focus))) continue;
      if (!sites.some((s) => symbolId(s.target) === symbolId(target)))
        sites.push({ target, adapter: kind, binding });
    }
    if (!focus && sites.length >= 3) break;
  }
  if (focus && sites.length > 1)
    throw new Error('Ambiguous call target. Choose one --focus path::function.');
  return sites;
}
