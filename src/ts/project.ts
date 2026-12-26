import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { join, relative, matchesGlob, sep } from 'node:path';
import { parse as parseToml, stringify } from 'smol-toml';
import { createRequire } from 'node:module';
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
export type Inspection = {
  leaks?: string;
  scenario?: string;
  manager: Manager;
  configured: boolean;
  packages: Package[];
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
function npmWorkspace(command: string) {
  if (/[^\w@./:= \t-]/.test(command)) return;
  const argv = command.trim().split(/\s+/);
  if (!/^npm(?:\.cmd|\.exe)?$/i.test(argv[0]!)) return;
  const stop = argv.indexOf('--');
  for (const [index, arg] of argv.entries()) {
    if (arg !== '-w') continue;
    const value = argv[index + 1];
    if ((stop >= 0 && index > stop) || !value || value.startsWith('-')) return;
  }
  return launcher(argv).workspace;
}
function persistent(command: string) {
  if (/(?:^|\s)(?:--watch(?:=|\s|$)|watch(?:\s|$)|--ui(?:\s|$))/.test(command)) return true;
  return /(?:^|\s)-w(?:\s|$)/.test(command) && !npmWorkspace(command);
}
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
    scripts.includes(s) && !persistent(pkg.scripts[s]!) && !/no test specified/i.test(pkg.scripts[s]!);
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

/** Read-only inventory. Never starts package managers or installs dependencies. */
export function inspectProject(root: string): Inspection {
  const pkg = readManifest(root);
  const warnings: string[] = [];
  const pm = manager(root, pkg.packageManager);
  let patterns = Array.isArray(pkg.workspaces) ? pkg.workspaces : (pkg.workspaces?.packages ?? []);
  const pnpm = join(root, 'pnpm-workspace.yaml');
  if (pm === 'pnpm' && existsSync(pnpm)) {
    // only pnpm workspaces need YAML: load it here, not on every command
    const { parse } = createRequire(import.meta.url)('yaml') as typeof import('yaml');
    const file = parse(text(pnpm), { maxAliasCount: 50 });
    if (Array.isArray(file?.packages)) patterns = z.array(z.string()).parse(file.packages);
  }
  const packages = [
    ...(existsSync(join(root, 'package.json')) || existsSync(join(root, 'tsconfig.json'))
      ? [describe(root, '.', warnings)]
      : []),
    ...workspaceDirs(root, patterns, warnings).map((dir) => describe(root, dir, warnings)),
  ];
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
    warnings,
    configured: !!fast,
    ...(existsSync(join(root, 'fast-service.json')) ? { scenario: 'fast-service.json' } : {}),
    ...(existsSync(join(root, 'fast-leaks.json')) ? { leaks: 'fast-leaks.json' } : {}),
    workloads: (fast?.workload ?? []).map((w) => w.name),
    suggestion,
  };
}

function findPackage(project: Inspection, value: string) {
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
  npm: { flags: ['--workspace', '-w'], prefixes: ['--workspace='] },
  pnpm: { flags: ['--dir', '-C'], prefixes: ['--dir='] },
  yarn: { flags: ['--cwd'], prefixes: ['--cwd='] },
  bun: { flags: ['--cwd'], prefixes: ['--cwd='] },
};
function launcher(argv: string[]): { script?: string; workspace?: string } {
  const tool = argv[0]?.replace(/\.(?:cmd|exe)$/i, '').toLowerCase() as Manager | undefined;
  if (!tool || !managers.includes(tool)) return {};
  const { flags, prefixes } = workspaceOptions[tool];
  const stop = argv.indexOf('--');
  const head = stop < 0 ? argv : argv.slice(0, stop);
  let workspace: string | undefined;
  let runIndex = -1;
  let script: string | undefined;
  for (let i = 1; i < head.length; i++) {
    const arg = head[i]!;
    const prefix = prefixes.find((p) => arg.startsWith(p));
    if (prefix) {
      workspace ??= arg.slice(prefix.length) || undefined;
      continue;
    }
    if (flags.includes(arg) || (runIndex < 0 && tool === 'yarn' && arg === 'workspace')) {
      const next = head[++i];
      if (!workspace && next) workspace = next;
      continue;
    }
    if (arg.startsWith('-')) continue;
    if (runIndex < 0) {
      if (arg === 'run' || arg === 'run-script') {
        runIndex = i;
        continue;
      }
      return {};
    }
    script ??= arg;
    if (tool !== 'npm') break;
  }
  return runIndex >= 0 && script ? { script, workspace } : {};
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
  const projectHint =
    !!o.script ||
    !!o.workspace ||
    !argv.length ||
    /^(?:node|tsx|ts-node|npm|pnpm|yarn|bun)(?:\.cmd|\.exe)?$/i.test(argv[0] ?? '');
  if (!projectHint) return result;
  const info = inspectProject(root);
  const parsed = launcher(argv);
  const requested =
    o.workspace ?? parsed.workspace ?? (selected && !o.script ? info.suggestion?.workspace : undefined);
  const rootPkg = info.packages.find((p) => p.dir === '.');
  let pack = requested ? findPackage(info, requested) : rootPkg;
  if (requested && !pack)
    throw new Error('Choose one workspace package name or folder from fast-anything inspect.');
  let script = o.script ?? parsed.script;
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
      const forwarded = selected && pack === rootPkg ? npmWorkspace(command) : undefined;
      const fallback = forwarded ? findPackage(info, forwarded) : rootPkg;
      const pkgBuild = pack.checks.build ? pack : fallback;
      const emit = /(?:^|[\s/\\])(?:dist|lib|out|build)[/\\]/.test(command);
      if (pkgBuild?.checks.build && (emit || !!pack.outDir || selected) && script !== pkgBuild.checks.build)
        result.build = scriptCommand(info.manager, pkgBuild, pkgBuild.checks.build);
      const typed = pack.checks.typecheck ? pack : fallback;
      const tested = pack.checks.test ? pack : fallback;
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
