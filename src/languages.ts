import { z } from 'zod';
import { basename, extname, relative, isAbsolute } from 'node:path';
import { readFileSync, statSync } from 'node:fs';
import { git, safe } from './workspace.js';
import type { Hot, Scan } from './model.js';

const extensions: Record<string, string> = {
  python: 'py pyw',
  javascript: 'js mjs cjs jsx',
  typescript: 'ts tsx mts cts',
  ruby: 'rb rake',
  php: 'php phtml',
  java: 'java',
  kotlin: 'kt kts',
  go: 'go',
  rust: 'rs',
  zig: 'zig',
  c: 'c h',
  cpp: 'cpp cc cxx hpp hh hxx',
  cuda: 'cu cuh',
  swift: 'swift',
  csharp: 'cs csx',
  r: 'r',
  powershell: 'ps1 psm1',
  lua: 'lua',
  luau: 'luau',
  julia: 'jl',
  scala: 'scala sc',
  dart: 'dart',
  elixir: 'ex exs',
  erlang: 'erl hrl',
  haskell: 'hs lhs',
  ocaml: 'ml mli',
  clojure: 'clj cljs cljc',
  fsharp: 'fs fsx',
  vb: 'vb',
  perl: 'pl pm',
  shell: 'sh bash zsh fish',
  batch: 'bat cmd',
  fortran: 'f f90 f95 f03 f08',
  nim: 'nim',
  groovy: 'groovy',
  crystal: 'cr',
  objectivec: 'm mm',
  d: 'd di',
  odin: 'odin',
  pascal: 'pas pp',
  gdscript: 'gd',
  solidity: 'sol',
  sql: 'sql',
  css: 'css scss',
  vue: 'vue',
  svelte: 'svelte',
  assembly: 'asm s',
  wasm: 'wat',
  jvm: 'j',
  cobol: 'cob cbl',
  racket: 'rkt',
  scheme: 'scm',
  lisp: 'lisp lsp',
  haxe: 'hx',
  v: 'v',
  tcl: 'tcl',
  gleam: 'gleam',
  elm: 'elm',
  vhdl: 'vhd vhdl',
  verilog: 'sv',
  mojo: 'mojo',
};
const executables: Record<string, string> = {
  typescript: 'node',
  javascript: 'node',
  csharp: 'dotnet',
  python: 'python',
  powershell: 'pwsh',
  shell: 'sh',
  batch: 'cmd',
  scala: 'scalac',
  elixir: 'elixir',
  erlang: 'erl',
  haskell: 'ghc',
  ocaml: 'ocamlc',
  fsharp: 'dotnet',
  vb: 'dotnet',
  r: 'Rscript',
  objectivec: 'clang',
  gdscript: 'godot',
  luau: 'luau',
  fortran: 'gfortran',
  d: 'dmd',
  pascal: 'fpc',
  solidity: 'solc',
  sql: 'sqlite3',
  cuda: 'nvcc',
  vue: 'node',
  svelte: 'node',
  wasm: 'wat2wasm',
  assembly: 'nasm',
  vhdl: 'ghdl',
  verilog: 'iverilog',
  lisp: 'sbcl',
  clojure: 'clj',
  cobol: 'cobc',
};
export function manualTarget(lang: string) {
  return {
    language: lang,
    tool: executables[lang] ?? lang,
    extension: extensions[lang]!.split(' ')[0]!,
    manual: true,
    reason:
      'Explicit target. Provide an idiomatic integration and a reproducible build or syntax check. Measure runtime startup and transfer costs.',
  };
}
const registry = new Map(
  Object.entries(extensions).flatMap(([lang, list]) => list.split(' ').map((ext) => [ext, lang] as const)),
);
export const coverage = {
  replay: ['python', 'javascript', 'typescript'],
  profile: [
    'ruby',
    'java',
    'kotlin',
    'go',
    'php',
    'c',
    'cpp',
    'cuda',
    'swift',
    'csharp',
    'r',
    'powershell',
    'rust',
  ],
  workload: 'Any executable workload with deterministic results',
  sources: Object.keys(extensions),
};
export function language(file: string) {
  const ext = extname(file).toLowerCase().slice(1);
  return registry.get(ext) ?? (ext || 'source');
}
export function protectedSource(file: string) {
  return (
    /(?:Test|Tests|Spec)\.\w+$/.test(file) ||
    /(^|\/)(?:__tests__|tests?|specs?|fixtures?|\.github|\.git|vendor|node_modules|\.venv|target|dist|build)(?:\/|$)|(^|[\/._-])(?:test|spec)(?:[._-]|$)|(?:^|\/)(?:fast\.toml|fast-targets\.json|Cargo\.toml|package\.json|go\.mod|Makefile|CMakeLists\.txt|.*lock(?:\.json)?)$/i.test(
      file,
    )
  );
}
const profileSchema = z
  .array(
    z.object({
      name: z.string().min(1).max(1000),
      file: z.string().min(1),
      line: z.number().int().nonnegative().default(1),
      calls: z.number().int().nonnegative().nullable().default(null),
      self: z.number().nonnegative(),
      total: z.number().nonnegative().optional(),
      share: z.number().min(0).optional(),
      portable: z.boolean().default(false),
    }),
  )
  .max(5000);
function sourcePaths(base: string) {
  return git(base, ['ls-files', '-z'])
    .split('\0')
    .filter((file) => file && !protectedSource(file));
}
export function sourceFocus(base: string, wanted: string): Hot {
  // A Rust method is named Type::method, so only the first separator ends the file.
  const [file, ...rest] = wanted.replaceAll('\\', '/').split('::');
  const name = rest.join('::');
  if (!file || !sourcePaths(base).includes(file))
    throw new Error('Select one unprotected source file in this snapshot');
  const path = safe(base, file);
  if (!statSync(path).isFile() || statSync(path).size > 2000000 || readFileSync(path).includes(0))
    throw new Error('Select a text source file under 2 MB');
  return {
    symbol: { file, name: name || '[workload]', line: 1 },
    pure: false,
    known: true,
    share: 0,
    total: 0,
    self: 0,
    distinct: null,
    calls: null,
  };
}
export function integrate(scan: Scan, base: string) {
  if (scan.level === 'replay') return;
  const files = sourcePaths(base);
  const args = scan.profileArgv ?? [];
  const hints = new Set(args.map((a) => a.replaceAll('\\', '/').replace(/^\.\//, '')));
  const sources = files.filter(
    (path) => registry.has(extname(path).slice(1).toLowerCase()) || hints.has(path),
  );
  scan.files = sources.length;
  scan.languages = [...new Set(sources.map(language))];
  const candidates: Hot[] = [];
  for (const h of profileSchema.parse(scan.functions ?? [])) {
    if (!h.file || !h.name) continue;
    const file = (isAbsolute(h.file) ? relative(base, h.file) : h.file)
      .replaceAll('\\', '/')
      .replace(/^\.\//, '');
    if (!files.includes(file)) continue;
    const share = Math.max(0, Math.min(1, h.share ?? (scan.seconds > 0 ? h.self / scan.seconds : 0)));
    const symbol = { file, name: h.name, line: h.line };
    candidates.push({
      symbol,
      pure: h.portable,
      known: true,
      share,
      self: h.self,
      total: h.total ?? h.self,
      calls: h.calls,
      distinct: null,
    });
  }
  delete scan.functions;
  if (candidates.length) {
    scan.languages = [...new Set([...scan.languages, ...candidates.map((h) => language(h.symbol.file))])];
    scan.level = 'profile';
    scan.probes = 1;
    scan.symbols = candidates.length;
    scan.hot = candidates.sort((a, b) => b.self - a.self).slice(0, 40);
    scan.issues = scan.hot
      .filter((h) => h.share >= 0.02)
      .slice(0, 8)
      .map((h) => ({
        id: 'cpu:' + h.symbol.file + '::' + h.symbol.name,
        kind: 'hot-compute',
        title: h.symbol.name + ' · ' + (h.share * 100).toFixed(1) + '% measured self time',
        targets: [h.symbol],
        share: h.share,
        strategies: ['algorithm'],
        portable: h.pure,
        evidence: [{ label: 'calls', value: String(h.calls) }],
        risk: 'medium',
      }));
  } else {
    scan.level = 'workload';
    const rank = (file: string) =>
      hints.has(file) ? 0 : /^(main|app|program|lib|index|run)\./i.test(basename(file)) ? 1 : 2;
    sources.sort((a, b) => rank(a) - rank(b) || a.localeCompare(b));
    scan.hot = sources.slice(0, 40).map((file) => ({
      symbol: { file, name: '[workload]', line: 1 },
      known: true,
      share: 0,
      self: 0,
      total: 0,
      calls: null,
      distinct: null,
      pure: false,
    }));
    scan.notes.unshift(
      'No function timing. Listed files are source candidates only. Choose --focus path/to/file for an explicit scope.',
    );
  }
}
