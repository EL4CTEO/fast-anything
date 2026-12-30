import { automatic } from './calls/registry.js';
import { costly } from './hot-lines.js';
import { schemas } from './lazy.js';
import { createRequire } from 'node:module';
import { basename, extname, relative, isAbsolute, join, posix } from 'node:path';
import { closeSync, existsSync, openSync, readFileSync, readSync, statSync } from 'node:fs';
import { git, safe } from './workspace.js';
import { executableLookup } from './toolchains.js';
import type { Hot, Scan } from './model.js';

const load = createRequire(import.meta.url);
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
  blood: 'blood',
};
const executables: Record<string, string> = {
  rust: 'rustc',
  c: 'clang',
  cpp: 'clang++',
  kotlin: 'kotlinc',
  swift: 'swiftc',
  jvm: 'java',
  css: 'node',
  scheme: 'scheme',
  tcl: 'tclsh',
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
const integratedReplay = ['python', 'javascript', 'typescript'];
export const coverage = {
  replay: integratedReplay,
  callProbes: automatic,
  callDriver: 'Use --calls with a trusted fast-replay.json for other languages and unsupported signatures.',
  commandReplay:
    'Use --inputs cases.json --focus FILE -- COMMAND to replay stdin and compare stdout for any executable.',
  // Direct function timing. The worker handles some runtimes itself, others
  // through the bundled fa-profiler. Replay is an independent capability.
  profile: [
    ...integratedReplay,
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
    'blood',
    'dart',
    'lua',
    'scala',
    'shell',
  ],
  components: ['vue', 'svelte'],
  workload: 'Any executable workload with deterministic results',
  sources: Object.keys(extensions),
};
export function language(file: string) {
  const ext = extname(file).toLowerCase().slice(1);
  return registry.get(ext) ?? (ext || 'source');
}
const alternatives: Record<string, string[]> = {
  c: ['gcc', 'cl'],
  cpp: ['g++', 'cl'],
  rust: ['cargo'],
  python: ['python3', 'py'],
  kotlin: ['gradle', 'java', 'jfr'],
  java: ['javac', 'jfr'],
  scala: ['scala', 'scala-cli', 'sbt', 'java', 'jfr'],
  swift: ['swift'],
  powershell: ['powershell'],
  shell: ['bash'],
  lua: ['lua5.3', 'lua5.4', 'lua5.5'],
  erlang: ['erlc'],
  d: ['ldc2', 'gdc'],
  clojure: ['clojure'],
  scheme: ['chezscheme', 'guile'],
  lisp: ['clisp'],
  gdscript: ['godot4'],
  sql: ['node'],
  assembly: ['as', 'clang'],
  wasm: ['wasmtime'],
  solidity: ['solcjs'],
  verilog: ['verilator'],
};
const hints: Record<string, string> = {
  cuda: 'Time host functions with nvcc and a compatible GPU. Kernel execution is part of the workload. Kernel time is not reported separately.',
  csharp:
    'Use dotnet run with an SDK project. The profiling helper needs Roslyn and TraceEvent from NuGet on first use.',
  java: 'Use a JDK with Flight Recorder and jfr for function timing.',
  kotlin:
    'Profile Kotlin/JVM with a Gradle application and a JDK with Flight Recorder. Android runtime profiling is unavailable.',
  scala: 'Use a JDK with jfr and Scala sources. Run Scala directly or launch compiled classes with java.',
  lua: 'Run a Lua 5.3+ script directly. Luau uses a different runtime.',
  dart: 'Run a Dart VM script and let main return so the profiler can collect samples.',
  swift: 'Use a SwiftPM executable product or a supported Xcode scheme for function profiling.',
  objectivec:
    'Free C or C++ functions in .m or .mm files. Exercise Objective-C messages in the complete workload.',
  shell:
    'Use Bash 5+ for function timing. Supported shell functions compare exit status and stdout for string arguments.',
  powershell: 'Use a plain function with explicit parameters and a deterministic PowerShell script.',
  gdscript: 'Run a Godot 4 headless script. Use disposable project data.',
  zig: 'Use a conventional main function in the selected Zig file.',
  blood:
    'Use a Blood package with Clang 16+ for function timing. A standalone .blood file runs as a whole.',
  sql: 'Bind query inputs to a database fixture with fast-replay.json. See examples/v4-driver.',
  wasm: 'Build the module and call its exports from a driver. See examples/v4-wasm.',
  css: 'Exercise a deterministic page at fixed viewport sizes. Compare computed layout in a local driver.',
  batch:
    'Use cmd.exe with fixed arguments. Pass varying data via stdin to a batch command that reads it literally.',
  solidity: 'Use a deterministic local development chain and compare simulated calls and state.',
  assembly: 'Assemble and link in checks.build. Drive the resulting executable or a test harness.',
  jvm: 'Assemble the class in checks.build. Run a fixed JVM entry point with input cases.',
  cobol: 'Compile the program in checks.build. Compare reports, files and stdin cases on a fixture.',
  elm: 'Build the module and compare port messages through a deterministic host.',
  vhdl: 'Run a simulator testbench and compare its output for each vector.',
  verilog:
    'Use .sv for SystemVerilog. Use a simulator testbench to compare output vectors. The .v suffix selects V.',
  mojo: 'Build a CLI or a local test entry point, then supply stdin cases or an explicit driver.',
};
// How a language is written for a person, where that is not its ID with a capital letter.
const written: Record<string, string> = {
  c: 'C',
  cpp: 'C++',
  csharp: 'C#',
  fsharp: 'F#',
  objectivec: 'Objective-C',
  vb: 'Visual Basic',
  cuda: 'CUDA',
  php: 'PHP',
  r: 'R',
  d: 'D',
  v: 'V',
  powershell: 'PowerShell',
  javascript: 'JavaScript',
  typescript: 'TypeScript',
  ocaml: 'OCaml',
  gdscript: 'GDScript',
  wasm: 'WebAssembly',
  tcl: 'Tcl',
  hdl: 'HDL',
  css: 'CSS',
  cobol: 'COBOL',
};
export const languageName = (id: string) => written[id] ?? id.charAt(0).toUpperCase() + id.slice(1);
const aliases: Record<string, string> = {
  'c++': 'cpp',
  'c#': 'csharp',
  'f#': 'fsharp',
  'objective-c': 'objectivec',
  'objective-c++': 'objectivec',
  'vb.net': 'vb',
  webassembly: 'wasm',
};

// Commands are relative to the installed package or source checkout. Keep
// the example selection independent of what happens to be on this PATH.
const samples: Record<string, [string, string?]> = {
  javascript: ['v4-dispatch'],
  typescript: ['ts-invoices'],
  python: ['python'],
  c: ['c', '--focus main.c::mix -- clang -O2 main.c'],
  cpp: ['cpp', '--focus main.cpp::unique_count -- clang++ -O2 main.cpp'],
  cuda: ['cuda', '--focus app.cu::count_multiples -- nvcc -O2 app.cu'],
  batch: ['v4-batch', '--inputs cases.json --focus region.cmd -- cmd.exe /d /q /c .\\region.cmd'],
  assembly: ['v4-assembly'],
  cobol: ['v4-cobol', '--focus invoice.cob::price-order -- node check.mjs'],
  blood: ['blood', '-- blood run'],
  shell: ['shell', '-- bash app.sh'],
  sql: ['v4-driver'],
  wasm: ['v4-wasm'],
  css: ['v4-css'],
  solidity: ['v4-solidity'],
  jvm: ['v4-jvm'],
  elm: ['v4-elm'],
  vhdl: ['v4-hdl', '--focus adder.vhd::add_bytes -- node check.mjs vhd'],
  verilog: ['v4-hdl', '--focus adder.sv::add_bytes -- node check.mjs sv'],
  mojo: ['v4-mojo', '--inputs cases.json --focus length.mojo -- ./length'],
};
function exampleCommand(name: string) {
  const sample =
    samples[name] ??
    (['go', 'rust', 'java', 'php', 'ruby', 'csharp', 'r', 'powershell', 'swift', 'kotlin'].includes(name)
      ? [name]
      : undefined);
  if (!sample) return;
  const [folder, tail] = sample;
  return ['fast scan --cwd examples/' + folder, !tail?.startsWith('--inputs') ? '--calls' : undefined, tail]
    .filter(Boolean)
    .join(' ');
}
export function languageInfo(filter?: string, installed?: Record<string, string | null>) {
  const search = filter?.trim().toLowerCase();
  const key =
    search &&
    (Object.hasOwn(aliases, search)
      ? aliases[search]
      : Object.hasOwn(extensions, search)
        ? search
        : registry.get(search.replace(/^.*\./, '')));
  if (filter !== undefined && !key)
    throw new Error('Unknown language or extension. Run languages to list source families.');
  const available = executableLookup(installed);
  return (key ? [key] : coverage.sources).map((name) => {
    const integrated = coverage.replay.includes(name);
    const component = coverage.components.includes(name);
    const probe = coverage.callProbes.includes(name);
    const tools = [executables[name] ?? name, ...(alternatives[name] ?? [])];
    return {
      language: name,
      extensions: extensions[name]!.split(' '),
      tools,
      onPath: tools.filter(available),
      profile: coverage.profile.includes(name) ? 'builtin' : component ? 'node' : 'custom',
      replay: integrated ? 'integrated' : probe ? 'automatic' : 'driver',
      stdin: true,
      workload: true,
      example: exampleCommand(name),
      note:
        hints[name] ??
        (component
          ? `Node profiles generated JavaScript. For component calls, use --calls --focus Component.${name}::name with a Node server-side render.`
          : integrated
            ? 'Integrated replay includes observed writes for supported functions.'
            : probe
              ? 'Select a supported function reached by the original workload.'
              : 'Provide a trusted driver or a repeatable executable.'),
    } as const;
  });
}
export function protectedSource(file: string) {
  return (
    /(^|\/)(?:fast-(?:service|replay)\.json|(?:check|checks)\.[cm]?[jt]sx?)$/i.test(file) ||
    /(?:Test|Tests|Spec)\.\w+$/.test(file) ||
    /(^|\/)(?:__tests__|tests?|specs?|fixtures?|\.github|\.git|vendor|node_modules|\.venv|target|dist|build)(?:\/|$)|(^|[\/._-])(?:test|spec)(?:[._-]|$)|(?:^|\/)(?:fast\.toml|fast-targets\.json|Cargo\.toml|package\.json|go\.mod|Makefile|CMakeLists\.txt|.*lock(?:\.json)?)$/i.test(
      file,
    )
  );
}
// Patterns that explain CPU time spent in the function that holds them.
const structural = new Set([
  'nested-loop',
  'linear-search-in-loop',
  'sort-in-loop',
  'queue-on-array-in-loop',
  'string-concat-in-loop',
  'regex-compile-in-loop',
  'deep-copy-in-loop',
  'serialize-in-loop',
  'recursion-without-memo',
]);
function trackedPaths(base: string) {
  return git(base, ['ls-files', '-z']).split('\0');
}
function sourcePaths(base: string, paths = trackedPaths(base)) {
  return paths.filter((file) => file && !protectedSource(file));
}
/** File names that by convention hold a benchmark and not the program it measures. */
export const benchmarkFile = /^(?:[\w][\w.-]*[.-])?(?:bench(?:mark)?|perf|workload)\.(?:py|[cm]?[jt]s)$/i;
/**
 * The project source a benchmark file loads, when `file` is one. Such a file decides how much work is
 * measured: an edit there can do less of it and print the same result. A benchmark that holds the
 * measured code itself loads nothing and can be edited.
 */
export function measuredBy(base: string, file: string) {
  if (!benchmarkFile.test(posix.basename(file))) return;
  const loads = readFileSync(safe(base, file), 'utf8')
    .split('\n')
    .filter((line) => /\b(?:import|from|require)\b/.test(line));
  const stem = (path: string) => posix.basename(path).replace(/\.[^.]+$/, '');
  return sourcePaths(base).find((path) => {
    if (path === file || !/\.(?:py|[cm]?[jt]sx?)$/i.test(path)) return false;
    const name = ['index', '__init__'].includes(stem(path)) ? stem(posix.dirname(path)) : stem(path);
    const word = name.replace(/[^\w]/g, '\\$&');
    return !!name && loads.some((line) => new RegExp('(?<![\\w-])' + word + '(?![\\w-])').test(line));
  });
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
// These set a project up, describe it or hold its data. The program does not spend its time in them.
const setupFile =
  /(?:^|\/)(?:package\.(?:blood|swift)|build\.(?:rs|zig|sbt|mill)|(?:build|settings)\.gradle(?:\.kts)?|setup\.py|conftest\.py|mix\.exs|(?:rake|gulp|grunt)file(?:\.\w+)?|[^/]+\.config\.[cm]?[jt]s|[^/]+\.d\.[cm]?ts|[^/]+\.(?:json|csv|tsv|xml|ya?ml|toml|txt|md))$/i;
const entryFile = /^(?:main|app|program|lib|index|run|bench|benchmark|__init__|__main__|mod)\./i;
// Files that only the project's own build and test commands start.
function checkFiles(base: string) {
  const path = join(base, 'fast.toml');
  if (!existsSync(path)) return new Set<string>();
  try {
    const { checks = {} } = (load('smol-toml') as typeof import('smol-toml')).parse(
      readFileSync(path, 'utf8'),
    ) as { checks?: Record<string, unknown> };
    const words = Object.values(checks)
      .flat()
      // Each named extra check holds its own command. Keep argv entries with spaces intact.
      .flatMap((value) => (value && typeof value === 'object' && 'run' in value ? value.run : value))
      .flatMap((value) => (typeof value === 'string' ? [value, ...value.split(/\s+/)] : []));
    return new Set(words.map((word) => word.replaceAll('\\', '/').replace(/^\.\//, '')));
  } catch {
    // The worker reads the same file and reports what is wrong with it.
    return new Set<string>();
  }
}
// The same filename exclusions apply when ranking whole-command edit leads
// and when checking an actual patch. Only projectFiles validates the checkout.
export function applicationSource(commands: (string[] | undefined)[], locked = new Set<string>()) {
  const key = (word: string) => {
    const path = posix.normalize(word.replaceAll('\\', '/'));
    return process.platform === 'win32' ? path.toLowerCase() : path;
  };
  const excluded = new Set([...locked].map(key));
  for (const command of commands) for (const arg of command ?? []) excluded.add(key(arg));
  return (file: string) =>
    !excluded.has(key(file)) &&
    !setupFile.test(file) &&
    registry.has(extname(file).slice(1).toLowerCase()) &&
    !/(^|[\/._-])(?:bench(?:mark)?s?|perf|workload|fixtures?|checks?)(?:[\/._-]|$)/i.test(file);
}
// Keep the project spelling used by the snapshot and the draft. Parent
// components must still be rejected by the source allowlist.
export function sourceSpelling(value: string) {
  return value.replaceAll('\\', '/').replace(/^(\.\/)+/, '');
}

// A whole-command trial may span several files only when each source
// was named explicitly. Resolve the entire list from one private index.
export function projectFiles(
  base: string,
  wanted: string[],
  commands: (string[] | undefined)[],
  single = false,
) {
  if (wanted.length < (single ? 1 : 2) || wanted.length > 8)
    throw new Error('Choose two to eight application files for a whole-command trial.');
  const paths = new Set(sourcePaths(base));
  const allowed = applicationSource(commands, checkFiles(base));
  const unique = new Set<string>();
  const files = wanted.map((value) => {
    const file = sourceSpelling(value);
    if (!paths.has(file) || !allowed(file))
      throw new Error(
        'Choose application source files outside workloads, tests and checks (' + value + ').',
      );
    const key = process.platform === 'win32' ? file.toLowerCase() : file;
    if (unique.has(key)) throw new Error('Each source file may be selected only once (' + file + ').');
    unique.add(key);
    const path = safe(base, file);
    const info = statSync(path);
    if (!info.isFile() || info.size > 2_000_000 || readFileSync(path).includes(0))
      throw new Error('Select text source files under 2 MB.');
    return file;
  });
  if (new Set(files.map(language)).size !== 1)
    throw new Error('Choose files in the same project language.');
  return files;
}
/**
 * The files to offer when no function was timed. Code that the program imports comes before the file that
 * starts it, and among equals the file with more loops comes first. Nothing here was measured.
 */
function candidateFiles(base: string, sources: string[], started: Set<string>) {
  const checks = checkFiles(base);
  const code = sources.filter((file) => !setupFile.test(file) && !checks.has(file));
  let budget = 4_000_000;
  const loops = (file: string) => {
    const path = join(base, file);
    const size = statSync(path, { throwIfNoEntry: false })?.size ?? Infinity;
    if (size > Math.min(budget, 500_000)) return 0;
    budget -= size;
    return readFileSync(path, 'utf8').match(/\b(?:for|foreach|while|loop)\b/gi)?.length ?? 0;
  };
  return (code.length ? code : sources)
    .map((file) => ({
      file,
      entry: Number(started.has(file) || entryFile.test(basename(file))),
      loops: loops(file),
    }))
    .sort((a, b) => a.entry - b.entry || b.loops - a.loops || a.file.localeCompare(b.file))
    .map((row) => row.file);
}
// A command or a profile can name the executable itself. Inspect only a bounded prefix
// of possible targets, including extensionless scripts, rather than opening the entire tree.
function looksLikeSource(base: string, file: string) {
  try {
    const path = safe(base, file);
    if (!statSync(path).isFile()) return false;
    const fd = openSync(path, 'r');
    try {
      const bytes = Buffer.allocUnsafe(8192);
      const prefix = bytes.subarray(0, readSync(fd, bytes));
      return !prefix.includes(0);
    } finally {
      closeSync(fd);
    }
  } catch {
    return false;
  }
}
export function integrate(scan: Scan, base: string, scenario?: string, focus?: string) {
  if (scan.level === 'replay') return;
  // The worker adds this to every such scan. The plan and each trial say what they compare, where it matters.
  scan.notes = scan.notes
    .filter((note) => !note.startsWith('Whole-workload verification compares'))
    .map((note) => note.replace(/^Using whole-workload evidence\. /, 'No function was timed: '));
  const paths = trackedPaths(base);
  const files = sourcePaths(base, paths);
  const args = scan.profileArgv ?? [];
  const hints = new Set(args.map((a) => a.replaceAll('\\', '/').replace(/^\.\//, '')));
  const scenarioKey = scenario
    ?.replaceAll('\\', '/')
    .replace(/^(\.\/)+/, '')
    .toLowerCase();
  const checked = new Map<string, boolean>();
  const text = (file: string) => {
    if (!checked.has(file)) checked.set(file, looksLikeSource(base, file));
    return checked.get(file)!;
  };
  const sources = files.filter(
    (path) =>
      path.toLowerCase() !== scenarioKey &&
      (registry.has(extname(path).slice(1).toLowerCase()) || hints.has(path)) &&
      (!hints.has(path) || text(path)),
  );
  scan.files = sources.length;
  scan.languages = [...new Set(sources.map(language))];
  const candidates: Hot[] = [];
  const spans = new Set<Hot>();
  const patterns = new Map<Hot['symbol'], { kind: string; line: number; detail: string }[]>();
  // Only measured profiles need to match rows against the tracked files.
  let tracked: Set<string> | undefined;
  for (const h of schemas().profile.parse(scan.functions ?? [])) {
    if (!h.file || !h.name) continue;
    const file = (isAbsolute(h.file) ? relative(base, h.file) : h.file)
      .replaceAll('\\', '/')
      .replace(/^\.\//, '');
    tracked ??= new Set(files);
    if (!tracked.has(file) || !text(file)) continue;
    const share = Math.max(0, Math.min(1, h.share ?? (scan.seconds > 0 ? h.self / scan.seconds : 0)));
    const symbol = { file, name: h.name, line: h.line };
    if (h.smells?.length) patterns.set(symbol, h.smells);
    candidates.push({
      symbol,
      pure: h.portable,
      known: true,
      share,
      ...(h.lines?.length ? { lines: h.lines } : {}),
      self: h.self,
      total: h.total ?? h.self,
      calls: h.calls,
      distinct: null,
    });
    if (h.spans) spans.add(candidates.at(-1)!);
  }
  delete scan.functions;
  if (candidates.length) {
    scan.languages = [...new Set([...scan.languages, ...candidates.map((h) => language(h.symbol.file))])];
    scan.level = 'profile';
    scan.probes = 1;
    scan.symbols = candidates.length;
    // Functions with little time of their own follow when the work below them is spread over many.
    scan.hot = candidates.sort((a, b) => b.self - a.self).filter((h, i) => i < 40 || spans.has(h));
    scan.issues = scan.hot
      .filter((h) => h.share >= 0.02)
      .slice(0, 8)
      .map((h) => {
        // A slow pattern in the measured function names the cost and points at its line.
        const found = costly(
          h,
          (patterns.get(h.symbol) ?? []).filter((s) => structural.has(s.kind)),
        );
        const words = found[0]?.kind.replaceAll('-', ' ');
        return {
          id: 'cpu:' + h.symbol.file + '::' + h.symbol.name,
          kind: found[0]?.kind ?? 'hot-compute',
          title:
            h.symbol.name +
            ' · ' +
            (h.share * 100).toFixed(1) +
            '% measured self time' +
            (words ? ' · ' + words + ' at line ' + found[0]!.line : ''),
          targets: [h.symbol],
          share: h.share,
          strategies: ['algorithm'],
          portable: h.pure,
          ...(found.length
            ? {
                locations: found.map((s) => ({
                  file: h.symbol.file,
                  line: s.line,
                  end_line: s.line,
                  note: s.kind.replaceAll('-', ' ') + ': ' + s.detail,
                })),
              }
            : {}),
          evidence: h.calls === null ? [] : [{ label: 'calls', value: String(h.calls) }],
          risk: 'medium',
        };
      });
  } else {
    scan.level = 'workload';
    // An unprofiled binary may have come from an entirely different revision.
    // Do not attribute its time to files we happened to find in this checkout.
    if (scan.prebuilt) {
      scan.hot = [];
      return;
    }
    // When the source tree exceeds the suggestion window, counting loops in
    // the first few MB can nominate an unrelated benchmark or tool. A named
    // file is still usable, as are measured functions handled above.
    const limit = 40;
    const target = focus
      ?.split('::')[0]
      ?.replaceAll('\\', '/')
      .replace(/^(?:\.\/)+/, '');
    let selected = target && sources.includes(target) ? [target] : undefined;
    if (!focus && !scenario && args.length && scan.languages.includes('rust')) {
      const { cargoFocus } = load('./ts/cargo-focus.js') as typeof import('./ts/cargo-focus.js');
      selected = cargoFocus(base, args, paths, scan.cargoTarget)?.filter(
        (file) => sources.includes(file) && !setupFile.test(file) && !checkFiles(base).has(file),
      );
      if (selected?.length) scan.notes.push('Cargo identifies the entry point. No function was timed.');
    }
    if (selected?.length === 0 || (!selected && !scenario && sources.length > limit)) {
      scan.hot = [];
      scan.notes.push(
        'No function was timed. Choose --focus path/to/source or supply a function profile before editing this project.',
      );
      return;
    }
    const offered = selected ? selected.filter(text) : candidateFiles(base, sources.filter(text), hints);
    scan.hot = offered.slice(0, limit).map((file) => ({
      symbol: { file, name: '[workload]', line: 1 },
      known: true,
      share: 0,
      self: 0,
      total: 0,
      calls: null,
      distinct: null,
      pure: false,
    }));
  }
}
