import { existsSync, lstatSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, isAbsolute, join, relative, matchesGlob, resolve, sep } from 'node:path';
import { benchmarkFile } from '../languages.js';
import type { Options } from '../model.js';
import { cargoExcludes, cargoPattern, cargoTargets } from './cargo.js';
import { cargoBuild } from './built.js';

const managers = ['npm', 'pnpm', 'yarn', 'bun'] as const;
type Manager = (typeof managers)[number];
type Manifest = {
  name?: string;
  packageManager?: string;
  scripts: Record<string, string>;
  workspaces?: string[] | { packages: string[] };
};
const isObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);
const isList = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((item) => typeof item === 'string');
// The four fields read here, checked by hand: every scan and `inspect` read a package.json, and the
// schema library alone takes longer than the rest of `inspect`.
function manifest(value: unknown): Manifest {
  if (!isObject(value)) throw new Error('Expected an object');
  const { name, packageManager, scripts = {}, workspaces } = value;
  for (const text of [name, packageManager])
    if (text !== undefined && typeof text !== 'string') throw new Error('Expected a string');
  if (!isObject(scripts) || !isList(Object.values(scripts))) throw new Error('Expected string scripts');
  if (
    workspaces !== undefined &&
    !isList(workspaces) &&
    !(isObject(workspaces) && isList(workspaces.packages))
  )
    throw new Error('Expected workspace patterns');
  return { name, packageManager, scripts, workspaces } as Manifest;
}
// Each parser loads with the first file that needs it.
const load = createRequire(import.meta.url);
const toml = () => load('smol-toml') as typeof import('smol-toml');
const yaml = () => load('yaml') as typeof import('yaml');
const tsconfig = () => load('get-tsconfig') as typeof import('get-tsconfig');
type Package = {
  name: string;
  dir: string;
  scripts: string[];
  benchmarks: string[];
  checks: Partial<Record<'build' | 'test' | 'typecheck', string>>;
  placeholderTest?: true;
  config?: string;
  outDir?: string;
  dependencies: boolean;
};
export type Inspection = {
  leaks?: string;
  scenario?: string;
  manager: Manager;
  configured: boolean;
  packages: Package[];
  workloads: string[];
  suggestion?: { workspace: string; script: string };
  benchmark?: string[];
  warnings: string[];
};
export type Execution = {
  argv?: string[];
  build?: string[];
  typecheck?: string[];
  test?: string[];
  testWarning?: string;
  imports?: string[];
  config?: string;
  script?: string;
  workspace?: string;
  /** A prebuilt program whose execution cannot validate changes to its sources. */
  prebuilt?: string;
};
const slash = (s: string) => s.split(sep).join('/');
const text = (path: string) => readFileSync(path, 'utf8').replace(/^\uFEFF/, '');
function readManifest(root: string) {
  const file = join(root, 'package.json');
  if (!existsSync(file)) return manifest({});
  try {
    return manifest(JSON.parse(text(file)));
  } catch {
    throw new Error(
      'Cannot read ' + file + '. Check that package.json contains valid JSON and string-valued scripts.',
    );
  }
}
function manager(root: string, declared?: string): Manager {
  const name = declared?.split('@')[0];
  if (managers.includes(name as Manager)) return name as Manager;
  if (['pnpm-workspace.yaml', 'pnpm-lock.yaml'].some((f) => existsSync(join(root, f)))) return 'pnpm';
  if (existsSync(join(root, 'yarn.lock'))) return 'yarn';
  if (['bun.lock', 'bun.lockb'].some((f) => existsSync(join(root, f)))) return 'bun';
  return 'npm';
}
const scriptName = /^[\w][\w:./-]*$/;
// In a simple npm run or npm test command -w selects a workspace. Never guess at shell
// syntax or treat an option forwarded to the script after -- as npm's own.
function npmWorkspaces(command: string) {
  if (!/^\s*npm(?:\.cmd|\.exe)?[ \t]/i.test(command) || /[^\w@./:= \t-]/.test(command)) return;
  const argv = command.trim().split(/\s+/);
  const stop = argv.indexOf('--');
  for (const [index, arg] of argv.entries()) {
    if (arg !== '-w' && !arg.startsWith('-w=')) continue;
    const value = arg === '-w' ? argv[index + 1] : arg.slice(3);
    if ((stop >= 0 && index > stop) || !value || value.startsWith('-')) return;
  }
  return launcher(argv, 'npm-script').workspaces;
}
function persistent(command: string) {
  if (/(?:^|\s)(?:--watch(?:=|\s|$)|watch(?:\s|$)|--ui(?:\s|$))/.test(command)) return true;
  return /(?:^|\s)-w(?:=|\s|$)/.test(command) && !npmWorkspaces(command);
}
const isBench = (s: string) => /^(?:bench(?:mark)?s?|perf(?:ormance)?|profile)(?:[:/-]|$)/.test(s);
// A JS driver can exercise TypeScript sources. Only look at explicit local
// imports, and keep the parser off the ordinary command discovery path.
function importsTypeScript(path: string) {
  try {
    if (statSync(path).size > 256 * 1024) return false;
    const source = readFileSync(path, 'utf8');
    if (!/\.[cm]?tsx?['"]/i.test(source)) return false;
    const { parse } = createRequire(import.meta.url)('@babel/parser') as typeof import('@babel/parser');
    return parse(source, { sourceType: 'unambiguous' }).program.body.some(
      (statement) =>
        statement.type === 'ImportDeclaration' && /^\.\/.*\.[cm]?tsx?$/i.test(statement.source.value),
    );
  } catch {
    return false;
  }
}
// Only direct children, never symlinks, shell commands, test globs or long-lived entry points.
// Avoid guessing which of several workloads the user wants to speed up.
function standalone(root: string, warnings: string[]) {
  const files = readdirSync(root, { withFileTypes: true })
    .filter(({ name }) => benchmarkFile.test(name))
    .filter((entry) => entry.isFile() && !entry.isSymbolicLink());
  if (files.length > 1) warnings.push('Several benchmark files are available. Pass one command after --.');
  if (!files.length) return bloodProgram(root, warnings) ?? compiledProgram(root, warnings);
  if (files.length !== 1) return;
  const file = files[0]!.name;
  if (/\.py$/i.test(file)) return ['python', file];
  if (
    existsSync(join(root, 'node_modules', 'tsx', 'package.json')) &&
    (/\.[cm]?ts$/i.test(file) || importsTypeScript(join(root, file)))
  )
    return ['node', '--import', 'tsx', file];
  return ['node', file];
}
/** The programs a Blood project declares: the `entry` of every package.blood near the root. */
function bloodProgram(root: string, warnings: string[]) {
  const entries = new Set<string>();
  const look = (dir: string, depth: number) => {
    const manifest = join(dir, 'package.blood');
    if (existsSync(manifest)) {
      const source = text(manifest).replace(/^\s*\/\/.*$/gm, '');
      for (const [, entry] of source.matchAll(/\bentry:\s*"([\w.]+)"/g)) entries.add(entry!);
    }
    if (depth === 3) return;
    for (const child of readdirSync(dir, { withFileTypes: true }))
      if (child.isDirectory() && !/^(?:\.|target$|node_modules$)/.test(child.name))
        look(join(dir, child.name), depth + 1);
  };
  if (!existsSync(join(root, 'package.blood')) && !existsSync(join(root, 'workspace.blood'))) return;
  look(root, 0);
  const names = [...entries].sort();
  if (names.length === 1) return ['blood', 'run', names[0]!];
  if (names.length)
    warnings.push(
      names.length +
        ' Blood programs are available. Pass one with its input, e.g. -- blood run ' +
        names[0] +
        ' -- ARGS. Found ' +
        names.slice(0, 40).join(', ') +
        (names.length > 40 ? ' and more.' : '.'),
    );
}
const folders = (dir: string) =>
  readdirSync(dir, { withFileTypes: true })
    .filter(
      (entry) =>
        entry.isDirectory() && !/^(?:[._]|target$|node_modules$|vendor$|testdata$)/.test(entry.name),
    )
    .map((entry) => entry.name);
/** `go run ./cmd/app` for every folder of the module that holds a `package main`. */
function goPrograms(root: string) {
  if (!existsSync(join(root, 'go.mod'))) return [];
  const found: string[][] = [];
  const look = (dir: string, depth: number) => {
    const main = readdirSync(join(root, dir)).some(
      (name) =>
        name.endsWith('.go') &&
        !name.endsWith('_test.go') &&
        /^package main\b/m.test(text(join(root, dir, name))) &&
        !/^\/\/go:build ignore\b/m.test(text(join(root, dir, name))),
    );
    if (main) found.push(['go', 'run', dir ? './' + dir : '.']);
    // Another go.mod below is another module.
    if (depth < 3)
      for (const name of folders(join(root, dir)))
        if (!existsSync(join(root, dir, name, 'go.mod'))) look(dir ? dir + '/' + name : name, depth + 1);
  };
  look('', 0);
  return found;
}
type Cargo = {
  package?: {
    name?: string;
    edition?: string | { workspace?: boolean };
    autobins?: boolean;
    autoexamples?: boolean;
  };
  bin?: { name?: string; path?: string }[];
  example?: { name?: string; path?: string }[];
  workspace?: { members?: string[]; exclude?: string[]; package?: { edition?: string } };
};
/** `cargo run --release` for every program and example of the package or workspace. */
function cargoPrograms(root: string, warnings: string[]) {
  const stat = (...parts: string[]) => lstatSync(join(root, ...parts), { throwIfNoEntry: false });
  const read = (dir: string): Cargo | undefined => {
    try {
      if (!stat(dir, 'Cargo.toml')?.isFile()) return;
      return toml().parse(text(join(root, dir, 'Cargo.toml'))) as Cargo;
    } catch {
      return; // no manifest there, or one that cargo itself will explain
    }
  };
  const top = read('');
  if (!top) return [];
  const members = memberDirs(
    root,
    top.workspace?.members ?? [],
    top.workspace?.exclude ?? [],
    warnings,
    'Cargo.toml',
  );
  const found: string[][] = [];
  for (const dir of [...(top.package ? [''] : []), ...members]) {
    const manifest = dir ? read(dir) : top;
    const name = manifest?.package?.name;
    if (!name) continue;
    const pkg = manifest.package!;
    const names = (kind: 'bin' | 'example', auto?: boolean) => {
      const listed = manifest[kind] ?? [];
      const targets = new Set(listed.flatMap((item) => item.name ?? []));
      const { automatic, available } = cargoTargets(
        listed,
        auto,
        pkg.edition,
        top.workspace?.package?.edition,
      );
      if (automatic && (kind === 'example' || stat(dir, 'src')?.isDirectory())) {
        if (kind === 'bin' && available('src/main.rs') && stat(dir, 'src/main.rs')?.isFile())
          targets.add(name);
        const folder = kind === 'bin' ? 'src/bin' : 'examples';
        if (stat(dir, folder)?.isDirectory()) {
          for (const entry of readdirSync(join(root, dir, folder), { withFileTypes: true })) {
            if (entry.name.startsWith('.')) continue;
            const path = folder + '/' + entry.name;
            if (entry.isFile() && entry.name.endsWith('.rs') && available(path))
              targets.add(entry.name.slice(0, -3));
            if (entry.isDirectory() && available(path + '/main.rs') && stat(dir, path, 'main.rs')?.isFile())
              targets.add(entry.name);
          }
        }
      }
      return [...targets].sort();
    };
    const bins = names('bin', pkg.autobins);
    const examples = names('example', pkg.autoexamples);
    const run = ['cargo', 'run', '--release', ...(top.workspace ? ['-p', name] : [])];
    // Keep the target name even for a single binary. The package can have a different name.
    for (const bin of bins) found.push([...run, '--bin', bin]);
    for (const example of examples) found.push([...run, '--example', example]);
  }
  return found;
}
/**
 * The programs a Go module or a Cargo package declares. Only a name that says benchmark is taken as
 * the workload: another program may need input, or run until it is closed.
 */
function compiledProgram(root: string, warnings: string[]) {
  const programs = [...goPrograms(root), ...cargoPrograms(root, warnings)];
  if (!programs.length) return;
  const measured = programs.filter((argv) =>
    /(?:^|[-_])(?:bench(?:mark)?s?|perf|workload)(?:$|[-_])/i.test(argv.at(-1)!.split('/').at(-1)!),
  );
  if (measured.length === 1) return measured[0];
  const shown = programs.slice(0, 12).map((argv) => argv.join(' '));
  warnings.push(
    (programs.length === 1
      ? 'This project has one program: '
      : 'This project has ' + programs.length + ' programs: ') +
      shown.join(', ') +
      (shown.length < programs.length ? ' and more' : '') +
      '. Pass one after -- with an input that makes it work for a second or more.',
  );
}
const checks = {
  build: ['build', 'compile'],
  typecheck: ['typecheck', 'type-check', 'check:types', 'types:check', 'test:types'],
  test: ['test:ci', 'test', 'test:unit'],
} as const;
const testWarning =
  'Skipped a placeholder test script that only prints an error and exits. Supply an explicit test command or set checks.test in fast.toml.';
// Only literal messages. Even inside double quotes the shell may expand
// variables or run commands. Lifecycle hooks can run an actual suite too.
function placeholderTest(scripts: Manifest['scripts'], name: string) {
  if (scripts['pre' + name]?.trim() || scripts['post' + name]?.trim()) return false;
  const command = scripts[name]?.trim() ?? '';
  return (
    command === 'echo "Error: no test specified" && exit 1' ||
    (/\('(please )?(run|use|choose|select)\b[^']*\btests?\b/i.test(command) &&
      /^node[ \t]+-e[ \t]+"console\.error\('[\w .,:<>/-]+'\);[ \t]*process\.exit\(1\);?"$/.test(command))
  );
}
function describe(
  root: string,
  dir: string,
  warnings: string[],
  pkg = readManifest(join(root, dir)),
): Package {
  const abs = join(root, dir);
  const scripts = Object.keys(pkg.scripts).filter(
    (name) => scriptName.test(name) && !!pkg.scripts[name]?.trim(),
  );
  const ok = (s: string, test = false) =>
    scripts.includes(s) &&
    !persistent(pkg.scripts[s]!) &&
    (test || !/no test specified/i.test(pkg.scripts[s]!));
  const result: Package = {
    name: pkg.name ?? dir,
    dir,
    scripts,
    benchmarks: scripts.filter((s) => isBench(s) && ok(s)),
    checks: {},
    dependencies: existsSync(join(abs, 'node_modules')) || existsSync(join(root, 'node_modules')),
  };
  for (const kind of ['build', 'typecheck', 'test'] as const) {
    let skipped = false;
    const first = checks[kind].find((s) => {
      if (!ok(s, kind === 'test')) return false;
      if (kind !== 'test' || !placeholderTest(pkg.scripts, s)) return true;
      skipped = true;
      return false;
    });
    if (first) result.checks[kind] = first;
    else if (skipped) result.placeholderTest = true;
  }
  const config = join(abs, 'tsconfig.json');
  if (existsSync(config)) {
    result.config = slash(relative(root, config));
    try {
      const options = tsconfig().parseTsconfig(config).compilerOptions;
      if (options?.outDir) result.outDir = slash(relative(root, join(abs, options.outDir)));
    } catch {
      warnings.push('Could not resolve ' + result.config + '. Check extends and installed dependencies.');
    }
  }
  return result;
}
function rootPackages(root: string, pkg: Manifest, warnings: string[]) {
  return existsSync(join(root, 'package.json')) || existsSync(join(root, 'tsconfig.json'))
    ? [describe(root, '.', warnings, pkg)]
    : [];
}
function workspaceDirs(root: string, patterns: string[], warnings: string[]) {
  const include = patterns.filter((p) => !p.startsWith('!'));
  const exclude = patterns.filter((p) => p.startsWith('!')).map((p) => p.slice(1));
  return memberDirs(root, include, exclude, warnings, 'package.json');
}
function memberDirs(
  root: string,
  patterns: string[],
  exclusions: string[],
  warnings: string[],
  manifest: 'package.json' | 'Cargo.toml',
) {
  if (!patterns.length || !isList(patterns) || !isList(exclusions)) return [];
  const clean = (p: string) =>
    manifest === 'Cargo.toml' ? cargoPattern(p) : p.replace(/^\.\//, '').replace(/\/$/, '');
  const include = patterns.map(clean);
  const exclude = exclusions.map(clean);
  const excluded =
    manifest === 'Cargo.toml'
      ? cargoExcludes(include, exclude)
      : (dir: string) => exclude.some((glob) => matchesGlob(dir, glob));
  // A workspace glob such as packages/*/tools/* only needs the branches that
  // could match its parent. Leave complex patterns to the full glob matcher.
  const branches = include.map((glob) => {
    const parts = glob.split('/');
    const simple = parts.every((part) => /^[\w@.*-]+$/.test(part) && !part.includes('**'));
    const parents =
      simple && parts.length <= 64 ? parts.map((_, i) => parts.slice(0, i).join('/')) : undefined;
    return { depth: glob.includes('**') ? Infinity : parts.length, parents };
  });
  const found: string[] = [],
    queue = ['.'];
  const ignored = new Set([
    'node_modules',
    'target',
    ...(manifest === 'Cargo.toml'
      ? ['vendor', 'testdata']
      : ['dist', 'build', 'coverage', '__pycache__', '.git', '.pnpm']),
  ]);
  // Walk only normal directories under this root. Never interpret a glob
  // supplied by the project as an absolute path or a parent directory.
  for (let i = 0; i < queue.length; i++) {
    if (i >= 10000) {
      warnings.push('Workspace discovery reached 10,000 folders. Choose a narrower root.');
      break;
    }
    const dir = queue[i]!;
    for (const entry of readdirSync(join(root, dir), { withFileTypes: true })) {
      if (!entry.isDirectory() || entry.isSymbolicLink() || entry.name.toLowerCase() === '.git') continue;
      const rel = dir === '.' ? entry.name : dir + '/' + entry.name;
      const skip = excluded(rel);
      if (skip || entry.name.startsWith('.') || ignored.has(entry.name)) {
        // An explicitly named Cargo member may live in e.g. vendor/tool.
        if (
          manifest !== 'Cargo.toml' ||
          !include.some((path) => path === rel || path.startsWith(rel + '/'))
        )
          continue;
      }
      // Cargo reads only regular manifests in cargoPrograms, after matching the folder.
      if (
        !skip &&
        include.some((glob) => matchesGlob(rel, glob)) &&
        (manifest === 'Cargo.toml' || existsSync(join(root, rel, manifest)))
      )
        found.push(rel);
      const depth = rel.split('/').length;
      if (
        branches.some(
          (branch) => depth < branch.depth && (!branch.parents || matchesGlob(rel, branch.parents[depth]!)),
        )
      )
        queue.push(rel);
    }
  }
  return found.sort();
}
type FastConfig = {
  workload?: { name: string; run: string | string[]; cwd?: string }[];
  checks?: Partial<Record<'build' | 'test' | 'typecheck' | 'lint', string | string[]>> & {
    extra?: unknown[];
  };
};
function config(root: string): FastConfig | undefined {
  const path = join(root, 'fast.toml');
  if (!existsSync(path)) return;
  return toml().parse(text(path)) as FastConfig;
}
/** Whether fast.toml names a build: the private copy then holds the program it writes. */
export const configuredBuild = (root: string) => !!config(root)?.checks?.build;

/** Count project checks separately from builds and workload warm-up. */
export function configuredCheckCount(root: string, selected: Execution): number {
  const checks = config(root)?.checks;
  return (
    Number(!!(selected.test?.length || checks?.test)) +
    Number(!!(selected.typecheck?.length || checks?.typecheck)) +
    Number(!!checks?.lint) +
    (checks?.extra?.length ?? 0)
  );
}

/** Skip copying Rust dependencies for interpreted commands in a mixed workspace. */
export function needsCargo(root: string, selected: Execution, workload?: string) {
  if (!existsSync(join(root, 'Cargo.lock'))) return false;
  const argv = selected.argv ?? workloadCommand(root, workload);
  const command = argv?.[0];
  if (!command || selected.build?.length || configuredBuild(root)) return true;
  if (/(?:^|[\\/])cargo(?:\.exe)?$/i.test(command) && (argv?.[1] === 'run' || argv?.[1] === 'r'))
    return 'scan';
  return !/^(?:node|python(?:\d+(?:\.\d+)*)?|py|deno|bun|tsx)(?:\.exe)?$/i.test(
    command.split(/[\\/]/).at(-1)!,
  );
}
/** The command of a saved workload (the first one when no name is given), for display. */
export function workloadCommand(root: string, name?: string): string[] | undefined {
  const run = config(root)?.workload?.find((w) => name === undefined || w.name === name)?.run;
  return Array.isArray(run) ? run : run?.split(/\s+/);
}

/** A workload that invokes a program directly. Leave shell expressions to the worker. */
export function directCommand(root: string, selected: Execution, name?: string) {
  const workload =
    selected.script && selected.workspace
      ? {
          run: readManifest(join(root, selected.workspace)).scripts[selected.script],
          cwd: selected.workspace,
        }
      : selected.argv
        ? { run: selected.argv, cwd: undefined }
        : config(root)?.workload?.find((w) => name === undefined || w.name === name);
  if (!workload) return;
  const { run, cwd } = workload;
  if (Array.isArray(run)) return { argv: run, cwd };
  if (typeof run === 'string' && !/[\\'"&|><;$]/.test(run)) return { argv: run.trim().split(/\s+/), cwd };
}

/** Whether a JavaScript entry point lies under its TypeScript config's output directory. */
export function emittedEntry(root: string, file: string, config?: string) {
  const entry = join(root, file);
  try {
    const ts = tsconfig();
    const found = config
      ? { path: join(root, config), config: ts.parseTsconfig(join(root, config)) }
      : ts.getTsconfig(dirname(entry));
    const outDir = found?.config.compilerOptions?.outDir;
    if (!found || !outDir) return false;
    const out = resolve(dirname(found.path), outDir);
    const local = relative(out, entry);
    return !!local && !isAbsolute(local) && local !== '..' && !local.startsWith('..' + sep);
  } catch {
    return false;
  }
}

/** Read-only inventory. Never starts package managers or installs dependencies. */
export function inspectProject(root: string): Inspection {
  return inventory(root, readManifest(root), config(root));
}
function inventory(root: string, pkg: Manifest, fast: FastConfig | undefined): Inspection {
  const warnings: string[] = [];
  const pm = manager(root, pkg.packageManager);
  let patterns = Array.isArray(pkg.workspaces) ? pkg.workspaces : (pkg.workspaces?.packages ?? []);
  const pnpm = join(root, 'pnpm-workspace.yaml');
  if (pm === 'pnpm' && existsSync(pnpm)) {
    const file = yaml().parse(text(pnpm), { maxAliasCount: 50 });
    if (isList(file?.packages)) patterns = file.packages;
    else if (Array.isArray(file?.packages))
      throw new Error('Cannot read ' + pnpm + '. Its packages must be a list of folder patterns.');
  }
  const packages = [
    ...rootPackages(root, pkg, warnings),
    ...workspaceDirs(root, patterns, warnings).map((dir) => describe(root, dir, warnings)),
  ];
  const rootPkg = packages.find((p) => p.dir === '.');
  if (!fast?.checks?.test && packages.some((p) => p.placeholderTest)) warnings.push(testWarning);
  const candidates = rootPkg?.benchmarks.length
    ? [rootPkg]
    : packages.filter((p) => p.benchmarks.length > 0);
  const chosen = candidates.length === 1 ? candidates[0] : undefined;
  const benchmark = chosen?.benchmarks.length === 1 ? chosen.benchmarks[0] : undefined;
  const suggestion = chosen && benchmark ? { workspace: chosen.dir, script: benchmark } : undefined;
  const entry =
    !fast && !packages.some((p) => p.scripts.some(isBench)) ? standalone(root, warnings) : undefined;
  if (candidates.length && !suggestion)
    warnings.push('Several benchmarks are available. Choose --workspace and --script explicitly.');
  if (existsSync(join(root, '.pnp.cjs')))
    warnings.push(
      'Yarn Plug’n’Play may require a project-specific loader. Verify that every import resolves inside the snapshot.',
    );
  if (!existsSync(join(root, 'node_modules')) && packages.some((p) => !p.dependencies && p.scripts.length))
    warnings.push(
      'No installed dependencies detected. If needed, install them in the project before scanning.',
    );
  return {
    manager: pm,
    packages,
    warnings,
    configured: !!fast,
    ...(existsSync(join(root, 'fast-service.json')) ? { scenario: 'fast-service.json' } : {}),
    ...(existsSync(join(root, 'fast-leaks.json')) ? { leaks: 'fast-leaks.json' } : {}),
    workloads: (fast?.workload ?? []).map((w) => w.name),
    suggestion,
    ...(entry ? { benchmark: entry } : {}),
  };
}

function findPackage(project: Pick<Inspection, 'packages'>, value: string) {
  const key = value.replaceAll('\\', '/').replace(/^\.\//, '').replace(/\/$/, '') || '.';
  const matches = project.packages.filter((p) => p.dir === key || p.name === key);
  return matches.length === 1 ? matches[0] : undefined;
}
function scriptCommand(pm: Manager, p: Package, script: string): string[] {
  if (!scriptName.test(script) || !p.scripts.includes(script))
    throw new Error(
      'No script ' + script + ' in ' + p.name + '. Available scripts: ' + p.scripts.join(', '),
    );
  const nested = p.dir !== '.';
  switch (pm) {
    case 'npm':
      return ['npm', '--silent', ...(nested ? ['--workspace=./' + p.dir] : []), 'run', script];
    case 'pnpm':
      return ['pnpm', ...(nested ? ['--dir', './' + p.dir] : []), '--silent', 'run', script];
    case 'yarn':
      return ['yarn', ...(nested ? ['workspace', p.name] : []), 'run', script];
    case 'bun':
      return ['bun', ...(nested ? ['--cwd', './' + p.dir] : []), 'run', script];
  }
}
function loaders(command: string) {
  const result: string[] = [];
  if (/(?:^|[\s/\\])tsx(?:\.cmd)?(?:\s|$)|--import(?:=|\s+)tsx(?:\s|$)/.test(command)) result.push('tsx');
  else if (/(?:^|\s)tsx\/esm(?:\s|$)/.test(command)) result.push('tsx/esm');
  else if (/(?:^|\s)tsx\/cjs(?:\s|$)/.test(command)) result.push('tsx/cjs');
  if (/\bts-node\/esm\b|\bts-node-esm\b/.test(command)) result.push('ts-node/esm');
  else if (/\bts-node(?:\/register)?\b/.test(command)) result.push('ts-node/register');
  if (/\btsconfig-paths\/register\b/.test(command)) result.push('tsconfig-paths/register');
  return result;
}
const workspaceOptions: Record<Manager, { flags: string[]; prefixes: string[] }> = {
  npm: { flags: ['--workspace', '-w'], prefixes: ['--workspace=', '-w='] },
  pnpm: { flags: ['--dir', '-C'], prefixes: ['--dir='] },
  yarn: { flags: ['--cwd'], prefixes: ['--cwd='] },
  bun: { flags: ['--cwd'], prefixes: ['--cwd='] },
};
function launcher(
  argv: string[],
  context: 'argv' | 'npm-script' = 'argv',
): { script?: string; workspaces?: string[] } {
  const tool = argv[0]?.replace(/\.(?:cmd|exe)$/i, '').toLowerCase() as Manager | undefined;
  if (!tool || !managers.includes(tool)) return {};
  const { flags, prefixes } = workspaceOptions[tool];
  const stop = argv.indexOf('--');
  const head = stop < 0 ? argv : argv.slice(0, stop);
  const workspaces: string[] = [];
  let running = false;
  let script: string | undefined;
  for (let i = 1; i < head.length; i++) {
    const arg = head[i]!;
    const prefix = prefixes.find((p) => arg.startsWith(p));
    if (prefix) {
      const value = arg.slice(prefix.length);
      if (value) workspaces.push(value);
      continue;
    }
    if (flags.includes(arg) || (!running && tool === 'yarn' && arg === 'workspace')) {
      const next = head[++i];
      if (next) workspaces.push(next);
      continue;
    }
    if (arg.startsWith('-')) continue;
    if (!running) {
      // npm test abbreviates npm run test. Keep raw npm test on the direct path.
      if (context === 'npm-script' && arg === 'test') script = arg;
      else if (arg !== 'run' && arg !== 'run-script') return {};
      running = true;
      continue;
    }
    script ??= arg;
    if (tool !== 'npm') break;
  }
  return script ? { script, workspaces: workspaces.length ? workspaces : undefined } : {};
}

// npm accepts repeated workspace selectors. Using only the first one can
// make a change pass when it breaks a different package in the same run.
function workspaceGroup(info: Pick<Inspection, 'packages'>, names: string[]) {
  const packages = new Set<Package>();
  for (const name of names) {
    const pack = findPackage(info, name);
    if (!pack || pack.dir === '.')
      throw new Error('Choose an unambiguous workspace package name or folder from fast inspect.');
    packages.add(pack);
  }
  return [...packages];
}

function groupCheck(packages: Package[], kind: keyof Package['checks'], script: string | undefined) {
  const targets = packages.filter((p) => p.checks[kind] && p.checks[kind] !== script);
  const name = targets[0]?.checks[kind];
  if (!name) return;
  if (targets.some((p) => p.checks[kind] !== name)) {
    throw new Error(
      'Selected npm workspaces use different ' +
        kind +
        ' scripts. Define a shared check in fast.toml or select one workspace.',
    );
  }
  return ['npm', '--silent', ...targets.map((p) => '--workspace=./' + p.dir), 'run', name];
}
function inferLoaders(result: Execution, root: string, command: string, pack?: Package) {
  const imports = loaders(command);
  if (!imports.length) return;
  result.imports = imports;
  if (pack?.config) result.config = pack.config;
  else if (existsSync(join(root, 'tsconfig.json'))) result.config = 'tsconfig.json';
}

// Only a package script needs an inventory of other workspaces. A direct
// command can inherit checks from the root, never from a sibling package.
function rootOnly(
  root: string,
  pkg: Manifest,
): Pick<Inspection, 'manager' | 'packages' | 'suggestion' | 'benchmark'> {
  return { manager: manager(root, pkg.packageManager), packages: rootPackages(root, pkg, []) };
}
export function execution(root: string, o: Options, init = false): Execution {
  if (o.script && o.argv?.length) throw new Error('Select a package script or supply argv after --');
  if (o.workspace && o.argv?.length)
    throw new Error(
      'Use --workspace with a package script. With raw argv, pass workspace flags to your command.',
    );
  if (o.workload && (o.script || o.workspace))
    throw new Error('Choose a fast.toml workload or a package script.');
  const fast = config(root),
    configured = fast?.workload?.find((w) => o.workload === undefined || w.name === o.workload);
  if (o.workload !== undefined && !configured)
    throw new Error(
      fast?.workload?.length
        ? 'No workload ' +
            o.workload +
            ' in fast.toml. It has ' +
            fast.workload.map((w) => w.name).join(', ') +
            '.'
        : 'No workload ' + o.workload + ': this project has none saved in fast.toml.',
    );
  const selected = !!o.script || !!o.workspace || (!fast && !o.argv?.length);
  const result: Execution = { argv: o.argv?.length ? o.argv : undefined, test: o.test };
  const argv =
    result.argv ?? (Array.isArray(configured?.run) ? configured.run : configured?.run.split(/\s+/)) ?? [];
  const projectHint =
    !!o.script ||
    !!o.workspace ||
    !argv.length ||
    /^(?:node|tsx|ts-node|npm|pnpm|yarn|bun)(?:\.cmd|\.exe)?$/i.test(argv[0] ?? '');
  if (!projectHint) {
    const build = !o.noInfer && !fast?.checks?.build && cargoBuild(root, argv);
    return build ? { ...result, build } : result;
  }
  const launched = launcher(argv);
  const direct = !selected && !launched.script && argv.length > 0;
  if (direct && (o.noInfer || (fast && !init))) {
    if (!o.noInfer) inferLoaders(result, root, argv.join(' '));
    return result;
  }
  const pkg = readManifest(root);
  const info = direct ? rootOnly(root, pkg) : inventory(root, pkg, fast);
  if (selected && !o.script && !o.workspace && !o.workload && info.benchmark)
    return execution(root, { ...o, argv: info.benchmark }, init);
  const multiple = (launched.workspaces?.length ?? 0) > 1 && /^npm(?:\.cmd|\.exe)?$/i.test(argv[0] ?? '');
  const requested =
    o.workspace ??
    (multiple ? undefined : launched.workspaces?.[0]) ??
    (selected && !o.script ? info.suggestion?.workspace : undefined);
  const rootPkg = info.packages.find((p) => p.dir === '.');
  let pack = requested ? findPackage(info, requested) : rootPkg;
  if (requested && !pack) throw new Error('Choose one workspace package name or folder from fast inspect.');
  let script = o.script ?? launched.script;
  if (selected) {
    if (!requested && script && !pack?.scripts.includes(script)) {
      const matches = info.packages.filter((p) => p.scripts.includes(script!));
      if (matches.length === 1) pack = matches[0];
    }
    if (!pack)
      throw new Error(
        script ? 'No script ' + script + ' in this project.' : 'No command to measure was given.',
      );
    script = script ?? (pack.benchmarks.length === 1 ? pack.benchmarks[0] : undefined);
    if (!script) throw new Error('No command to measure was given.');
    result.argv = scriptCommand(info.manager, pack, script);
  }
  let command = argv.join(' ');
  if (pack && script && !multiple) {
    const body = (pack === rootPkg ? pkg : readManifest(join(root, pack.dir))).scripts[script];
    if (body) {
      command = body;
      result.script = script;
      result.workspace = pack.dir;
    }
  }
  if (!o.noInfer) {
    inferLoaders(result, root, command, pack);
    if (pack && (!fast || init)) {
      const forwarded = multiple
        ? launched.workspaces
        : result.script && pack === rootPkg
          ? npmWorkspaces(command)
          : undefined;
      if (forwarded && forwarded.length > 1) {
        const packages = workspaceGroup(info, forwarded);
        for (const kind of ['build', 'typecheck', 'test'] as const) {
          if (result[kind]) continue;
          const named = pack.checks[kind];
          if (named && !multiple) {
            if (named !== script) result[kind] = scriptCommand(info.manager, pack, named);
          } else {
            const check = groupCheck(packages, kind, script);
            if (check) result[kind] = check;
            else if (named && named !== script) result[kind] = scriptCommand(info.manager, pack, named);
          }
        }
        if (!result.test && (pack.placeholderTest || packages.some((p) => p.placeholderTest)))
          result.testWarning = testWarning;
        return result;
      }
      const fallback = forwarded ? findPackage(info, forwarded[0]!) : rootPkg;
      const pkgBuild = pack.checks.build ? pack : fallback;
      const emit = /(?:^|[\s/\\])(?:dist|lib|out|build)[/\\]/.test(command);
      const needsBuild = emit || !!pack.outDir || selected || !!forwarded;
      if (pkgBuild?.checks.build && needsBuild && script !== pkgBuild.checks.build)
        result.build = scriptCommand(info.manager, pkgBuild, pkgBuild.checks.build);
      const typed = pack.checks.typecheck ? pack : fallback;
      const tested = pack.checks.test ? pack : fallback;
      if (typed?.checks.typecheck && script !== typed.checks.typecheck)
        result.typecheck = scriptCommand(info.manager, typed, typed.checks.typecheck);
      if (!result.test && tested?.checks.test && script !== tested.checks.test)
        result.test = scriptCommand(info.manager, tested, tested.checks.test);
      if (!result.test && (pack.placeholderTest || fallback?.placeholderTest))
        result.testWarning = testWarning;
    }
  }
  return result;
}
export function configText(exe: Execution) {
  if (!exe.argv?.length) throw new Error('A workload command is required');
  const checks: Record<string, string[]> = {};
  for (const k of ['build', 'typecheck', 'test'] as const) if (exe[k]?.length) checks[k] = exe[k];
  return toml().stringify({
    workload: [{ name: 'main', run: exe.argv }],
    ...(Object.keys(checks).length ? { checks } : {}),
    proof: { runs: 7, min_gain: '3%' },
  });
}
