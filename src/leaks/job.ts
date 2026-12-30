import { toolPath } from '../tool-path.js';
import { existsSync, lstatSync, readFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { basename, join } from 'node:path';
import { z } from 'zod';
import { safe } from '../workspace.js';
import type { Options } from '../model.js';
import { defaultScenario, loadScenario, type Scenario } from '../service/config.js';
import type { Checkpoint } from './analysis.js';

export const defaultFile = 'fast-leaks.json';
export const leakTarget = z.strictObject({
  file: z
    .string()
    .min(1)
    .max(1000)
    .regex(/\.(?:[cm]?[jt]s|py)$/),
  name: z
    .string()
    .max(250)
    .regex(/^[a-zA-Z_$][\w$]*$/),
});
const batch = leakTarget.extend({
  inputs: z.array(z.array(z.unknown()).max(32)).min(1).max(16),
  iterations: z.number().int().min(1).max(1000).default(5),
});
const number = z.number().int().nonnegative();
const point = z.strictObject({
  seq: number,
  bytes: number,
  rss: number.nullable(),
  sites: z
    .array(
      z.strictObject({
        file: z.string().min(1).max(1000),
        line: number.positive(),
        bytes: number.positive(),
        name: z.string().max(256).optional(),
      }),
    )
    .max(8),
});
type ManagedRuntime = 'node' | 'python';
export type LeakJob = { calls: number; runner: string } & (
  | { mode: 'service'; runtime: ManagedRuntime | 'resident'; scenario: Scenario }
  | { mode: 'function'; runtime: ManagedRuntime; target: z.infer<typeof batch> }
);

const clean = (path: string) => path.replaceAll('\\', '/').replace(/^(\.\/)+/, '');
function json(dir: string, file: string, size = 136 * 1024): unknown {
  try {
    const path = safe(dir, file);
    const stat = lstatSync(path);
    if (!stat.isFile() || stat.size > size) throw new Error();
    return JSON.parse(readFileSync(path, 'utf8').replace(/^\uFEFF/, ''), (_, value) => {
      if (typeof value === 'number' && !Number.isFinite(value)) throw new Error();
      return value;
    });
  } catch {
    throw new Error(
      'Expected a small JSON file inside the project or private probe folder. Check ' + file + '.',
    );
  }
}

export function checkpoint(dir: string, tree: string, seq: number): Checkpoint {
  const result = point.safeParse(json(dir, 'reply-' + seq + '.json', 32768));
  if (!result.success || result.data.seq !== seq || (seq !== 10 && result.data.sites.length))
    throw new Error('Incomplete memory probe checkpoint.');
  const sample = result.data;
  // Do not surface arbitrary external paths, stack frames or target output.
  sample.sites = sample.sites.filter((site) => {
    try {
      if (/[\x00-\x1f\x7f]|(?:^|\/)(?:node_modules|\.venv|site-packages)(?:\/|$)/i.test(site.file))
        return false;
      if (site.name && !/^[\w$.<>-]{1,120}$/.test(site.name)) delete site.name;
      return lstatSync(safe(tree, site.file)).isFile();
    } catch {
      return false;
    }
  });
  return sample;
}

export function resultSignature(dir: string, count: number) {
  const values = z
    .array(z.string().regex(/^(?:[a-f0-9]{64}|void)$/))
    .length(count)
    .safeParse(json(dir, 'results.json', 2048));
  if (!values.success) throw new Error('The probe did not finish comparing results.');
  return values.data.join('.');
}
export function checkFailure(dir: string) {
  if (!existsSync(join(dir, 'failed.json'))) return;
  const data = z.object({ error: z.string() }).safeParse(json(dir, 'failed.json', 1024));
  const code = data.success ? data.data.error : 'probe';
  if (code === 'unstable')
    throw new Error('Function result changed for repeated inputs. Choose a deterministic function.');
  if (code === 'target')
    throw new Error('Could not replay the function. Check its export, arguments and JSON return value.');
  throw new Error(
    'The memory probe stopped. Check runtime support or reduce the batch size (256 MiB growth guard).',
  );
}

function python() {
  const candidates = process.platform === 'win32' ? ['python', 'python3'] : ['python3', 'python'];
  for (const name of candidates) {
    const p = spawnSync(toolPath(name), ['-I', '-c', 'import sys; sys.exit(sys.version_info < (3, 9))'], {
      timeout: 4000,
      windowsHide: true,
      stdio: 'ignore',
    });
    if (p.status === 0) return toolPath(name);
  }
  throw new Error('Install Python 3.9 or later and activate the environment used by the project.');
}

function executable(runner: string) {
  return basename(runner.replaceAll('\\', '/'))
    .toLowerCase()
    .replace(/\.exe$/, '');
}

export function isPython(runner: string) {
  return /^python(?:3(?:\.\d+)?)?$/.test(executable(runner));
}

// A launcher may stay flat while its server child grows. Reject common
// launchers here. A custom executable must itself handle the requests.
const launchers = new Set([
  'npm',
  'npx',
  'pnpm',
  'yarn',
  'yarnpkg',
  'bunx',
  'corepack',
  'nodemon',
  'pm2',
  'tsx',
  'ts-node-dev',
  'go',
  'cargo',
  'make',
  'cmake',
  'gradle',
  'gradlew',
  'mvn',
  'mvnw',
  'sbt',
  'env',
  'sudo',
  'nohup',
  'sh',
  'bash',
  'dash',
  'zsh',
  'fish',
  'cmd',
  'powershell',
  'pwsh',
  'py',
  'uv',
  'poetry',
  'pipenv',
  'bundle',
  'gunicorn',
  'supervisord',
]);

function serviceRuntime(start: string[], resident = false): LeakJob['runtime'] {
  const [runner, entry, sub] = start;
  const bin = executable(runner!);
  const py = isPython(runner!);
  const module = py && entry === '-m' ? sub : undefined;
  const launcher =
    launchers.has(bin) ||
    /\.(?:cmd|bat|ps1|sh)$/.test(bin) ||
    ((bin === 'dotnet' || bin === 'bun' || bin === 'dart') && (entry === 'run' || entry === 'watch')) ||
    (bin === 'node' && /^(?:npm-cli|npx-cli|yarn|nodemon)\.(?:c?js|mjs)$/.test(executable(entry ?? ''))) ||
    (module && /^(?:gunicorn|poetry|pipenv|uv)(?:\.|$)/.test(module));
  const multiple =
    start.some((x) => /^--(?:reload|watch|workers)(?:=|$)/.test(x)) ||
    (bin === 'php' && Number(process.env.PHP_CLI_SERVER_WORKERS) > 1);
  if (!bin || launcher || multiple) {
    throw new Error(
      'Start a single server directly. Use the actual server executable instead of a shell, package runner, build command or reloader.',
    );
  }
  if ((py || bin === 'node') && (!entry || (entry.startsWith('-') && (!module || module.startsWith('-')))))
    throw new Error(
      'Start a single server directly. Use node server.mjs, python server.py or python -m package.server.',
    );
  if (resident) return 'resident';
  return py ? 'python' : bin === 'node' ? 'node' : 'resident';
}

export function loadJob(tree: string, o: Options): LeakJob {
  if (
    o.scenario ||
    (!o.focus && !existsSync(join(tree, defaultFile)) && existsSync(join(tree, defaultScenario)))
  ) {
    const scenario = loadScenario(tree, o.scenario);
    const runtime = serviceRuntime(scenario.start, o.resident);
    const calls = scenario.iterations * scenario.requests.length;
    if ((scenario.warmup + 11 * scenario.iterations) * scenario.requests.length > 10000)
      throw new Error(
        'Reduce scenario iterations for leaks. Warmup and 11 batches must fit in 10,000 requests per run.',
      );
    return { mode: 'service', runtime, runner: scenario.start[0]!, calls, scenario };
  }
  if (o.resident)
    throw new Error('Use --resident with a service scenario. Pass --scenario fast-service.json.');
  if (!o.focus && !existsSync(join(tree, defaultFile)))
    throw new Error(
      'Add fast-leaks.json, use --focus file::function --inputs cases.json, or provide a local --scenario.',
    );
  const [file, name, extra] = o.focus?.split('::') ?? [];
  if (o.focus && (!file || !name || extra !== undefined))
    throw new Error('Use --focus file::function with --inputs cases.json.');
  const input = o.focus
    ? { file: clean(file!), name, inputs: json(tree, clean(o.inputs!)) }
    : json(tree, defaultFile);
  const job = batch.safeParse(input);
  if (!job.success)
    throw new Error(
      'Expected file, name, 1–16 distinct inputs as arrays of arguments and optional iterations in fast-leaks.json.',
    );
  const target = job.data;
  const calls = target.iterations * target.inputs.length;
  if (
    calls > 1000 ||
    new Set(target.inputs.map((a) => JSON.stringify(a))).size !== target.inputs.length ||
    Buffer.byteLength(JSON.stringify(target.inputs)) > 128 * 1024
  )
    throw new Error('Use distinct inputs up to 128 KiB and at most 1,000 calls per batch.');
  const source = safe(tree, target.file);
  if (!existsSync(source) || !lstatSync(source).isFile())
    throw new Error('The function source is missing from the snapshot.');
  const py = target.file.endsWith('.py');
  return {
    mode: 'function',
    runtime: py ? 'python' : 'node',
    runner: py ? python() : process.execPath,
    calls,
    target,
  };
}
