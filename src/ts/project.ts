import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { dirname, isAbsolute, join, relative, resolve, matchesGlob, sep } from 'node:path';
import { parse as parseToml, stringify } from 'smol-toml';
import { parse as parseYaml } from 'yaml';
import { parseTsconfig } from 'get-tsconfig';
import { z } from 'zod';
import type { Options } from '../model.js';

const managers = ['npm', 'pnpm', 'yarn', 'bun'] as const;
type Manager = (typeof managers)[number];
const manifest = z.object({
  name: z.string().optional(),
  packageManager: z.string().optional(),
  scripts: z.record(z.string(), z.string()).default({}),
  workspaces: z.union([z.array(z.string()), z.object({ packages: z.array(z.string()) })]).optional(),
});
type Package = {
  name: string;
  dir: string;
  scripts: string[];
  benchmarks: string[];
  checks: Partial<Record<'build' | 'test' | 'typecheck', string>>;
  config?: string;
  outDir?: string;
  dependencies: boolean;
};
export type CargoPackage = {
  name: string;
  dir: string;
  bins: string[];
  benches: string[];
  benchmarks: string[];
  defaultRun?: string;
  hasLib: boolean;
  checks: { build: string[]; test: string[] };
};
export type CargoInspection = {
  workspace: boolean;
  packages: CargoPackage[];
  test: string[];
  suggestion?: { package: string; bin: string; build: string[]; run: string[] };
};
export type Inspection = {
  manager: Manager;
  configured: boolean;
  packages: Package[];
  cargo?: CargoInspection;
  workloads: string[];
  suggestion?: { workspace: string; script: string };
  warnings: string[];
};
export type Execution = {
  argv?: string[];
  build?: string[];
  typecheck?: string[];
  test?: string[];
  imports?: string[];
  config?: string;
  script?: string;
  workspace?: string;
};
const slash = (s: string) => s.split(sep).join('/');
const text = (path: string) => readFileSync(path, 'utf8').replace(/^\uFEFF/, '');
function readManifest(root: string) {
  const file = join(root, 'package.json');
  if (!existsSync(file)) return manifest.parse({});
  try {
    return manifest.parse(JSON.parse(text(file)));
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
const persistent = /(?:^|\s)(?:--watch(?:=|\s|$)|-w(?:\s|$)|watch(?:\s|$)|--ui(?:\s|$))/;
const isBench = (s: string) => /^(?:bench(?:mark)?s?|perf(?:ormance)?|profile)(?:[:/-]|$)/.test(s);
const checks = {
  build: ['build', 'compile'],
  typecheck: ['typecheck', 'type-check', 'check:types', 'types:check', 'test:types'],
  test: ['test:ci', 'test', 'test:unit'],
} as const;
function describe(root: string, dir: string, warnings: string[]): Package {
  const abs = join(root, dir);
  const pkg = readManifest(abs);
  const scripts = Object.keys(pkg.scripts).filter(
    (name) => scriptName.test(name) && !!pkg.scripts[name]?.trim(),
  );
  const ok = (s: string) =>
    scripts.includes(s) && !persistent.test(pkg.scripts[s]!) && !/no test specified/i.test(pkg.scripts[s]!);
  const result: Package = {
    name: pkg.name ?? dir,
    dir,
    scripts,
    benchmarks: scripts.filter((s) => isBench(s) && ok(s)),
    checks: {},
    dependencies: existsSync(join(abs, 'node_modules')) || existsSync(join(root, 'node_modules')),
  };
  for (const kind of ['build', 'typecheck', 'test'] as const) {
    const first = checks[kind].find(ok);
    if (first) result.checks[kind] = first;
  }
  const config = join(abs, 'tsconfig.json');
  if (existsSync(config)) {
    result.config = slash(relative(root, config));
    try {
      const options = parseTsconfig(config).compilerOptions;
      if (options?.outDir) result.outDir = slash(relative(root, join(abs, options.outDir)));
    } catch {
      warnings.push('Could not resolve ' + result.config + '. Check extends and installed dependencies.');
    }
  }
  return result;
}
function workspaceDirs(root: string, patterns: string[], warnings: string[]) {
  if (!patterns.length) return [];
  const include = patterns
    .filter((p) => !p.startsWith('!'))
    .map((p) => p.replace(/^\.\//, '').replace(/\/$/, ''));
  const exclude = patterns
    .filter((p) => p.startsWith('!'))
    .map((p) => p.slice(1).replace(/^\.\//, '').replace(/\/$/, ''));
  const found: string[] = [],
    queue = ['.'];
  const ignored = new Set([
    'node_modules',
    'dist',
    'target',
    'build',
    'coverage',
    '__pycache__',
    '.git',
    '.pnpm',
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
      if (
        !entry.isDirectory() ||
        entry.name.startsWith('.') ||
        ignored.has(entry.name) ||
        entry.isSymbolicLink()
      )
        continue;
      const rel = dir === '.' ? entry.name : dir + '/' + entry.name;
      if (exclude.some((glob) => matchesGlob(rel, glob))) continue;
      if (include.some((glob) => matchesGlob(rel, glob)) && existsSync(join(root, rel, 'package.json')))
        found.push(rel);
      if (include.some((glob) => glob.includes('**') || glob.split('/').length > rel.split('/').length))
        queue.push(rel);
    }
  }
  return found.sort();
}
type FastConfig = {
  workload?: { name: string; run: string | string[] }[];
  checks?: { build?: string | string[] };
};
function config(root: string): FastConfig | undefined {
  const path = join(root, 'fast.toml');
  if (!existsSync(path)) return;
  return parseToml(text(path)) as FastConfig;
}

type CargoManifest = {
  package?: {
    name?: string;
    autobins?: boolean;
    autobenches?: boolean;
    'default-run'?: string;
  };
  workspace?: {
    members?: string[];
    exclude?: string[];
  };
  bin?: { name?: string; path?: string }[];
  bench?: { name?: string; path?: string }[];
  lib?: { name?: string; path?: string };
};
const isCargoBench = (name: string) =>
  /^(?:bench(?:mark)?s?|perf(?:ormance)?|profile)(?:[_:-]|$)/i.test(name);
const exeSuffix = process.platform === 'win32' ? '.exe' : '';

function readCargoManifest(abs: string, warnings: string[]): CargoManifest | undefined {
  const file = join(abs, 'Cargo.toml');
  if (!existsSync(file)) return;
  try {
    return parseToml(text(file)) as CargoManifest;
  } catch {
    warnings.push('Could not parse ' + file + '. Check that Cargo.toml is valid TOML.');
    return;
  }
}

function cargoTargetsInDir(dir: string): string[] {
  if (!existsSync(dir)) return [];
  const names: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.name.startsWith('.')) continue;
    if (entry.isFile() && entry.name.endsWith('.rs')) {
      names.push(entry.name.slice(0, -3));
    } else if (entry.isDirectory() && existsSync(join(dir, entry.name, 'main.rs'))) {
      names.push(entry.name);
    }
  }
  return names;
}

function describeCargoPackage(
  root: string,
  dir: string,
  parsed: CargoManifest,
  inWorkspace: boolean,
): CargoPackage | undefined {
  if (!parsed.package) return;
  const abs = join(root, dir);
  const name = parsed.package.name ?? (dir === '.' ? 'app' : (dir.split('/').at(-1) ?? 'app'));
  const binSet = new Set<string>();
  for (const b of parsed.bin ?? []) if (b.name) binSet.add(b.name);
  if (parsed.package.autobins !== false) {
    if (existsSync(join(abs, 'src', 'main.rs'))) binSet.add(name);
    for (const b of cargoTargetsInDir(join(abs, 'src', 'bin'))) binSet.add(b);
  }
  const benchSet = new Set<string>();
  for (const b of parsed.bench ?? []) if (b.name) benchSet.add(b.name);
  if (parsed.package.autobenches !== false) {
    for (const b of cargoTargetsInDir(join(abs, 'benches'))) benchSet.add(b);
  }
  const bins = [...binSet].sort();
  const benches = [...benchSet].sort();
  // Keep runnable bench binaries separate from `benches/*.rs` targets (`cargo bench --bench`).
  const benchmarks = bins.filter(isCargoBench);
  const hasLib = !!parsed.lib || existsSync(join(abs, 'src', 'lib.rs'));
  const pkgFlag = inWorkspace && dir !== '.' ? ['-p', name] : [];
  return {
    name,
    dir,
    bins,
    benches,
    benchmarks,
    defaultRun: parsed.package['default-run'],
    hasLib,
    checks: {
      build: ['cargo', 'build', '--release', ...pkgFlag],
      test: ['cargo', 'test', ...pkgFlag],
    },
  };
}

function cargoMemberDirs(root: string, members: string[], excludes: string[], warnings: string[]) {
  if (!members.length) return [];
  const include = members.map((p) => p.replace(/^\.\//, '').replace(/\/$/, ''));
  const exclude = excludes.map((p) => p.replace(/^\.\//, '').replace(/\/$/, ''));
  const found: string[] = [];
  const queue = ['.'];
  const ignored = new Set(['node_modules', 'dist', 'target', 'build', '.git', '.venv', 'vendor']);
  for (let i = 0; i < queue.length; i++) {
    if (i >= 5000) {
      warnings.push('Cargo workspace discovery reached 5,000 folders.');
      break;
    }
    const dir = queue[i]!;
    for (const entry of readdirSync(join(root, dir), { withFileTypes: true })) {
      if (
        !entry.isDirectory() ||
        entry.name.startsWith('.') ||
        ignored.has(entry.name) ||
        entry.isSymbolicLink()
      )
        continue;
      const rel = dir === '.' ? entry.name : dir + '/' + entry.name;
      if (exclude.some((glob) => matchesGlob(rel, glob))) continue;
      if (include.some((glob) => matchesGlob(rel, glob)) && existsSync(join(root, rel, 'Cargo.toml')))
        found.push(rel);
      if (include.some((glob) => glob.includes('**') || glob.split('/').length > rel.split('/').length))
        queue.push(rel);
    }
  }
  return found.sort();
}

function inspectCargo(root: string, warnings: string[]): CargoInspection | undefined {
  const rootManifest = readCargoManifest(root, warnings);
  if (!rootManifest) return;
  const workspace = !!rootManifest.workspace;
  const packages: CargoPackage[] = [];
  const rootPkg = describeCargoPackage(root, '.', rootManifest, workspace);
  if (rootPkg) packages.push(rootPkg);
  if (rootManifest.workspace?.members?.length) {
    for (const dir of cargoMemberDirs(
      root,
      rootManifest.workspace.members,
      rootManifest.workspace.exclude ?? [],
      warnings,
    )) {
      const m = readCargoManifest(join(root, dir), warnings);
      if (!m) continue;
      const pkg = describeCargoPackage(root, dir, m, true);
      if (pkg) packages.push(pkg);
    }
  }
  const benchBins = packages.flatMap((p) =>
    p.benchmarks.map((bin) => ({ package: p.name, dir: p.dir, bin })),
  );
  let suggestion: CargoInspection['suggestion'];
  if (benchBins.length === 1) {
    const only = benchBins[0]!;
    const pkgFlag = workspace && only.dir !== '.' ? ['-p', only.package] : [];
    suggestion = {
      package: only.package,
      bin: only.bin,
      build: ['cargo', 'build', '--release', ...pkgFlag, '--bin', only.bin],
      run: ['./target/release/' + only.bin + exeSuffix],
    };
  } else if (benchBins.length === 0) {
    const allBins = packages.flatMap((p) => p.bins.map((bin) => ({ package: p.name, dir: p.dir, bin })));
    if (allBins.length === 1) {
      const only = allBins[0]!;
      const pkgFlag = workspace && only.dir !== '.' ? ['-p', only.package] : [];
      suggestion = {
        package: only.package,
        bin: only.bin,
        build: ['cargo', 'build', '--release', ...pkgFlag, '--bin', only.bin],
        run: ['./target/release/' + only.bin + exeSuffix],
      };
    }
  }
  return {
    workspace,
    packages,
    test: ['cargo', 'test'],
    suggestion,
  };
}

const cargoValueFlags = new Set([
  '--bin',
  '--example',
  '-p',
  '--package',
  '--profile',
  '--target',
  '--target-dir',
  '--features',
  '-F',
  '--manifest-path',
  '--config',
  '-j',
  '--jobs',
  '--message-format',
  '--color',
  '-Z',
  '-C',
]);
const cargoPreValueFlags = new Set(['--config', '--color', '-C', '-Z']);

function splitCargoRun(
  root: string,
  argv: string[],
  cargo?: CargoInspection,
): { build: string[]; run: string[] } | undefined {
  const first = argv[0]?.replace(/\.exe$/i, '');
  if (!first || !/(?:^|[\\/])cargo$/i.test(first)) return;
  let i = 1;
  const pre: string[] = [];
  if (argv[i]?.startsWith('+')) {
    pre.push(argv[i]!);
    i++;
  }
  while (i < argv.length && argv[i]!.startsWith('-')) {
    const flag = argv[i]!;
    pre.push(flag);
    if (cargoPreValueFlags.has(flag) && i + 1 < argv.length) {
      pre.push(argv[i + 1]!);
      i += 2;
    } else {
      i++;
    }
  }
  const sub = argv[i];
  if (sub !== 'run' && sub !== 'r') return;
  const rest = argv.slice(i + 1);
  const sepIdx = rest.indexOf('--');
  const cargoArgs = sepIdx < 0 ? rest : rest.slice(0, sepIdx);
  const appArgs = sepIdx < 0 ? [] : rest.slice(sepIdx + 1);

  let profileDir = 'debug';
  let binName: string | undefined;
  let exampleName: string | undefined;
  let pkgName: string | undefined;
  let targetTriple: string | undefined;
  let targetDir: string | undefined;
  let manifestPath: string | undefined;
  const buildFlags: string[] = [];

  for (let j = 0; j < cargoArgs.length; j++) {
    const a = cargoArgs[j]!;
    if (a === '--release' || a === '-r') {
      profileDir = 'release';
      buildFlags.push(a);
    } else if (a === '--profile' && j + 1 < cargoArgs.length) {
      const p = cargoArgs[++j]!;
      profileDir = p === 'dev' || p === 'test' ? 'debug' : p === 'bench' ? 'release' : p;
      buildFlags.push(a, p);
    } else if (a.startsWith('--profile=')) {
      const p = a.slice(10);
      profileDir = p === 'dev' || p === 'test' ? 'debug' : p === 'bench' ? 'release' : p;
      buildFlags.push(a);
    } else if (a === '--bin' && j + 1 < cargoArgs.length) {
      binName = cargoArgs[++j]!;
      buildFlags.push(a, binName);
    } else if (a.startsWith('--bin=')) {
      binName = a.slice(6);
      buildFlags.push(a);
    } else if (a === '--example' && j + 1 < cargoArgs.length) {
      exampleName = cargoArgs[++j]!;
      buildFlags.push(a, exampleName);
    } else if (a.startsWith('--example=')) {
      exampleName = a.slice(10);
      buildFlags.push(a);
    } else if ((a === '-p' || a === '--package') && j + 1 < cargoArgs.length) {
      pkgName = cargoArgs[++j]!;
      buildFlags.push(a, pkgName);
    } else if (a.startsWith('--package=')) {
      pkgName = a.slice(10);
      buildFlags.push(a);
    } else if (a === '--target' && j + 1 < cargoArgs.length) {
      targetTriple = cargoArgs[++j]!;
      buildFlags.push(a, targetTriple);
    } else if (a.startsWith('--target=')) {
      targetTriple = a.slice(9);
      buildFlags.push(a);
    } else if (a === '--target-dir' && j + 1 < cargoArgs.length) {
      targetDir = cargoArgs[++j]!;
      buildFlags.push(a, targetDir);
    } else if (a.startsWith('--target-dir=')) {
      targetDir = a.slice(13);
      buildFlags.push(a);
    } else if (a === '--manifest-path' && j + 1 < cargoArgs.length) {
      manifestPath = cargoArgs[++j]!;
      buildFlags.push(a, manifestPath);
    } else if (a.startsWith('--manifest-path=')) {
      manifestPath = a.slice(16);
      buildFlags.push(a);
    } else if (cargoValueFlags.has(a) && j + 1 < cargoArgs.length) {
      buildFlags.push(a, cargoArgs[++j]!);
    } else if (a.startsWith('-')) {
      buildFlags.push(a);
    } else {
      // Positional argument after `cargo run` is passed to the binary.
      appArgs.unshift(...cargoArgs.slice(j));
      break;
    }
  }

  let effectiveCargo = cargo;
  let defaultBaseTarget = './target';
  let targetPkgDir = '.';
  if (manifestPath) {
    const absManifest = isAbsolute(manifestPath) ? resolve(manifestPath) : resolve(root, manifestPath);
    const relManifest = relative(root, absManifest).replaceAll('\\', '/');
    if (
      !relManifest ||
      relManifest.startsWith('..') ||
      isAbsolute(relManifest) ||
      !existsSync(absManifest)
    ) {
      return;
    }
    const manifestDir = dirname(absManifest);
    const relDir = relative(root, manifestDir).replaceAll('\\', '/') || '.';
    const isRootWorkspaceMember = !!cargo?.workspace && cargo.packages.some((p) => p.dir === relDir);
    if (relDir !== '.' && !isRootWorkspaceMember) {
      defaultBaseTarget = './' + relDir + '/target';
      effectiveCargo = inspectCargo(manifestDir, []);
      if (!effectiveCargo) return;
      targetPkgDir = '.';
    } else {
      targetPkgDir = relDir;
    }
  }

  let relExe: string | undefined;
  if (exampleName) {
    relExe = 'examples/' + exampleName + exeSuffix;
  } else {
    if (!binName) {
      if (!effectiveCargo) return;
      const pkg = pkgName
        ? effectiveCargo.packages.find((p) => p.name === pkgName)
        : (effectiveCargo.packages.find((p) => p.dir === targetPkgDir) ??
          (effectiveCargo.packages.length === 1 ? effectiveCargo.packages[0] : undefined));
      binName = pkg?.defaultRun ?? (pkg?.bins.length === 1 ? pkg.bins[0] : undefined);
    }
    if (!binName) return;
    relExe = binName + exeSuffix;
  }
  const baseTarget = (targetDir ?? defaultBaseTarget).replace(/\/+$/, '');
  const binary = [baseTarget, ...(targetTriple ? [targetTriple] : []), profileDir, relExe].join('/');
  return {
    build: [argv[0]!, ...pre, 'build', ...buildFlags],
    run: [binary, ...appArgs],
  };
}

/** Read-only inventory. Never starts package managers or installs dependencies. */
export function inspectProject(root: string): Inspection {
  const pkg = readManifest(root);
  const warnings: string[] = [];
  const pm = manager(root, pkg.packageManager);
  let patterns = Array.isArray(pkg.workspaces) ? pkg.workspaces : (pkg.workspaces?.packages ?? []);
  const pnpm = join(root, 'pnpm-workspace.yaml');
  if (pm === 'pnpm' && existsSync(pnpm)) {
    const file = parseYaml(text(pnpm), { maxAliasCount: 50 });
    if (Array.isArray(file?.packages)) patterns = z.array(z.string()).parse(file.packages);
  }
  const packages = [
    ...(existsSync(join(root, 'package.json')) || existsSync(join(root, 'tsconfig.json'))
      ? [describe(root, '.', warnings)]
      : []),
    ...workspaceDirs(root, patterns, warnings).map((dir) => describe(root, dir, warnings)),
  ];
  const cargo = inspectCargo(root, warnings);
  const fast = config(root);
  const rootPkg = packages.find((p) => p.dir === '.');
  const candidates = rootPkg?.benchmarks.length
    ? [rootPkg]
    : packages.filter((p) => p.benchmarks.length > 0);
  const chosen = candidates.length === 1 ? candidates[0] : undefined;
  const benchmark = chosen?.benchmarks.length === 1 ? chosen.benchmarks[0] : undefined;
  const suggestion = chosen && benchmark ? { workspace: chosen.dir, script: benchmark } : undefined;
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
    ...(cargo ? { cargo } : {}),
    warnings,
    configured: !!fast,
    workloads: (fast?.workload ?? []).map((w) => w.name),
    suggestion,
  };
}

function resolvePackage(project: Inspection, value: string) {
  const key = value.replaceAll('\\', '/').replace(/^\.\//, '').replace(/\/$/, '') || '.';
  const matches = project.packages.filter((p) => p.dir === key || p.name === key);
  if (matches.length !== 1)
    throw new Error('Choose one workspace package name or folder from fast-anything inspect.');
  return matches[0]!;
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
function launcher(argv: string[]) {
  const tool = argv[0]?.replace(/\.cmd$/i, '');
  if (!tool || !managers.includes(tool as Manager)) return;
  const index = argv.findIndex((s) => s === 'run' || s === 'run-script');
  if (index < 0) return;
  return argv.slice(index + 1).find((s) => !s.startsWith('-'));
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
  const selected = !!o.script || !!o.workspace || (!fast && !o.argv?.length);
  const result: Execution = { argv: o.argv?.length ? o.argv : undefined, test: o.test };
  const argv =
    result.argv ?? (Array.isArray(configured?.run) ? configured.run : configured?.run.split(/\s+/)) ?? [];
  const hasCargo = existsSync(join(root, 'Cargo.toml'));
  const isCargoCommand = /(?:^|[\\/])cargo(?:\.exe)?$/i.test(argv[0] ?? '');
  if ((hasCargo || isCargoCommand) && !o.script && !o.workspace) {
    const info = inspectProject(root);
    const cargo = info.cargo;
    if ((cargo || isCargoCommand) && !o.noInfer) {
      if (result.argv?.length && isCargoCommand) {
        const split = splitCargoRun(root, result.argv, cargo);
        if (split) {
          result.build = split.build;
          result.argv = split.run;
        }
      } else if (selected && cargo && !info.packages.length) {
        if (cargo.suggestion) {
          result.build = cargo.suggestion.build;
          result.argv = cargo.suggestion.run;
        } else {
          const available = cargo.packages.flatMap((p) =>
            (p.benchmarks.length ? p.benchmarks : p.bins).map((bin) => ({
              pkg: p.name,
              dir: p.dir,
              bin,
            })),
          );
          if (available.length) {
            const first = available[0]!;
            const pkgFlag = cargo.workspace && first.dir !== '.' ? ` -p ${first.pkg}` : '';
            throw new Error(
              'Multiple Cargo binary targets found (' +
                available
                  .slice(0, 6)
                  .map((a) => a.bin)
                  .join(', ') +
                '). Pass a command after --, e.g. fast-anything scan -- cargo run --release' +
                pkgFlag +
                ' --bin ' +
                first.bin +
                '.',
            );
          }
          const benches = cargo.packages.flatMap((p) => p.benches);
          throw new Error(
            benches.length
              ? 'No Cargo binary target found (found Cargo benches: ' +
                  benches.slice(0, 6).join(', ') +
                  '). Pass a command after --, e.g. fast-anything scan -- cargo bench --bench ' +
                  benches[0] +
                  '.'
              : 'No Cargo binary target found. Pass your workload after --.',
          );
        }
      }
      if (cargo && (!fast || init) && !result.test && !info.packages.length) {
        result.test = cargo.test;
      }
      if (!info.packages.length) return result;
    } else if (selected && !info.packages.length) {
      throw new Error('No unique benchmark. Run fast-anything inspect or pass a command after --.');
    }
  }
  const projectHint =
    !!o.script ||
    !!o.workspace ||
    !argv.length ||
    /^(?:node|tsx|ts-node|npm|pnpm|yarn|bun)(?:\.cmd|\.exe)?$/i.test(argv[0] ?? '');
  if (!projectHint) return result;
  const info = inspectProject(root);
  const workspaceFlag = argv.find((value) => value.startsWith('--workspace='))?.slice(12);
  const workspaceArg = argv.findIndex((v) => ['--workspace', '--dir', '--cwd', '-w'].includes(v));
  const selectedDir =
    workspaceFlag ??
    (workspaceArg > 0 ? argv[workspaceArg + 1] : argv[1] === 'workspace' ? argv[2] : undefined);
  const requested =
    o.workspace ??
    (launcher(argv) ? selectedDir : undefined) ??
    (selected && !o.script ? info.suggestion?.workspace : undefined);
  let pack = requested ? resolvePackage(info, requested) : info.packages.find((p) => p.dir === '.');
  let script = o.script ?? launcher(argv);
  if (selected) {
    if (!requested && script && !pack?.scripts.includes(script)) {
      const matches = info.packages.filter((p) => p.scripts.includes(script!));
      if (matches.length === 1) pack = matches[0];
    }
    if (!pack)
      throw new Error('No unique benchmark. Run fast-anything inspect or pass a command after --.');
    script = script ?? (pack.benchmarks.length === 1 ? pack.benchmarks[0] : undefined);
    if (!script)
      throw new Error('Choose --script NAME from fast-anything inspect, or pass your workload after --.');
    result.argv = scriptCommand(info.manager, pack, script);
  }
  let command = argv.join(' ');
  if (pack && script) {
    const body = readManifest(join(root, pack.dir)).scripts[script];
    if (body) {
      command = body;
      result.script = script;
      result.workspace = pack.dir;
    }
  }
  if (!o.noInfer) {
    const imports = loaders(command);
    if (imports.length) {
      result.imports = imports;
      if (pack?.config) result.config = pack.config;
      else if (existsSync(join(root, 'tsconfig.json'))) result.config = 'tsconfig.json';
    }
    if (pack && (!fast || init)) {
      const rootPkg = info.packages.find((p) => p.dir === '.');
      const pkgBuild = pack.checks.build ? pack : rootPkg;
      const emit = /(?:^|[\s/\\])(?:dist|lib|out|build)[/\\]/.test(command);
      if (pkgBuild?.checks.build && (emit || !!pack.outDir || selected) && script !== pkgBuild.checks.build)
        result.build = scriptCommand(info.manager, pkgBuild, pkgBuild.checks.build);
      const typed = pack.checks.typecheck ? pack : rootPkg;
      const tested = pack.checks.test ? pack : rootPkg;
      if (typed?.checks.typecheck && script !== typed.checks.typecheck)
        result.typecheck = scriptCommand(info.manager, typed, typed.checks.typecheck);
      if (!result.test && tested?.checks.test && script !== tested.checks.test)
        result.test = scriptCommand(info.manager, tested, tested.checks.test);
    }
  }
  return result;
}
export function configText(exe: Execution) {
  if (!exe.argv?.length) throw new Error('A workload command is required');
  const checks: Record<string, string[]> = {};
  for (const k of ['build', 'typecheck', 'test'] as const) if (exe[k]?.length) checks[k] = exe[k];
  return stringify({
    workload: [{ name: 'main', run: exe.argv }],
    ...(Object.keys(checks).length ? { checks } : {}),
    proof: { runs: 7, min_gain: '3%' },
  });
}
