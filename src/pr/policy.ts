import { z } from 'zod';
import { privateComponent } from '../private-files.js';
import { parse } from 'smol-toml';
import { posix } from 'node:path';

export const policyFile = '.github/fast-anything.json';
export const maxPolicyBytes = 64 * 1024;
export const relative = z
  .string()
  .max(240)
  .refine((p) =>
    p
      .split('/')
      .every(
        (part) =>
          /^[a-zA-Z0-9._@+-][a-zA-Z0-9._@+ -]*$/.test(part) &&
          !/[. ]$/.test(part) &&
          part.toLowerCase() !== '.git' &&
          !privateComponent(part),
      ),
  );
const command = z
  .array(
    z
      .string()
      .max(4096)
      .regex(/^[^\0\r\n]*$/),
  )
  .min(1)
  .max(64)
  .refine((value) => !!value[0]?.trim());
const percent = z.number().min(0).max(1000);
const workload = z
  .strictObject({
    id: z.string().regex(/^[A-Za-z0-9][A-Za-z0-9-]{0,47}$/),
    run: command.optional(),
    whenChanged: z.array(relative).min(1).max(64).optional(),
    workload: z
      .string()
      .regex(/^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$/)
      .optional(),
    maxIncreasePercent: z.strictObject({
      time: percent,
      memory: percent.optional(),
      cpu: percent.optional(),
      gpu: percent.optional(),
      vram: percent.optional(),
    }),
  })
  .refine((w) => Boolean(w.run) !== Boolean(w.workload));
/** The most runs per group a policy may ask for, and the size of the one repeat of an unsettled reading. */
export const mostRuns = 21;
const schema = z.strictObject({
  schema: z.literal(1),
  project: z.union([z.literal('.'), relative]).default('.'),
  runs: z.number().int().min(3).max(mostRuns).default(7),
  timeout: z.number().int().min(1).max(180).default(45),
  build: command.optional(),
  test: command.optional(),
  protect: z.array(relative).max(64).default([]),
  suggest: z.array(relative).max(64).default([]),
  workloads: z.array(workload).min(1).max(8),
});
export type Policy = z.output<typeof schema>;
export type Workload = z.output<typeof workload>;

export function readPolicy(text: string): Policy {
  if (Buffer.byteLength(text) > maxPolicyBytes) throw new Error('Review policy exceeds 64 KiB.');
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    throw new Error('Invalid JSON in ' + policyFile + ' on the base branch.');
  }
  const parsed = schema.safeParse(value);
  if (!parsed.success) {
    const where = parsed.error.issues[0]?.path
      .filter((p) => typeof p === 'number' || /^[a-zA-Z]+$/.test(String(p)))
      .join('.');
    throw new Error(
      'Invalid ' +
        policyFile +
        (where ? ' at ' + where : '') +
        '. Check schema 1 and the percentage limits.',
    );
  }
  const plan = parsed.data;
  if (new Set(plan.workloads.map((w) => w.id.toLowerCase())).size !== plan.workloads.length)
    throw new Error('Use a distinct ID for each pull request workload.');
  return plan;
}

export const inScope = (path: string, entries: readonly string[]) =>
  entries.some((p) => path === p || path.startsWith(p + '/'));

// Guard direct entry points, common extensionless launchers, module names and
// test selectors. Extra fixture folders and indirect scripts belong in protect.
function argumentsOf(cmd: unknown): string[] {
  return Array.isArray(cmd)
    ? cmd.filter((v) => typeof v === 'string')
    : typeof cmd === 'string'
      ? cmd.split(/\s+/)
      : [];
}
function protectCommand(paths: Set<string>, cmd: unknown, cwd = '.') {
  const argv = argumentsOf(cmd);
  for (const [index, word] of argv.entries()) {
    if (word.startsWith('-') && !word.includes('=')) continue;
    const value = word
      .replaceAll('\\', '/')
      .replace(/^--?[^=]+=/, '')
      .split('::')[0]!
      .replace(/^['"]|['"]$/g, '');
    if (!value || value.startsWith('/') || value.split('/').includes('..')) continue;
    const path = posix.join(cwd, value).replace(/\/$/, '');
    if (relative.safeParse(path).success) {
      paths.add(path);
      if (!posix.extname(path))
        for (const ext of ['.js', '.mjs', '.cjs', '.ts', '.py']) paths.add(path + ext);
    }
    if (argv[index - 1] === '-m' && /^[\w.]+$/.test(value)) {
      const module = posix.join(cwd, value.replaceAll('.', '/'));
      for (const src of [module, 'src/' + module]) {
        paths.add(src);
        paths.add(src + '.py');
      }
    }
  }
}

type ConfigWorkload = {
  name?: string;
  run?: unknown;
  cwd?: string;
  outputs?: string[];
  state?: unknown[];
  reset?: unknown[];
  drive?: unknown;
  stdout?: string;
  ignore_lines?: unknown[];
};
type Config = {
  workload?: ConfigWorkload[];
  checks?: {
    test?: unknown;
    build?: unknown;
    lint?: unknown;
    typecheck?: unknown;
    extra?: { run: unknown }[];
  };
};
export type Inputs = {
  paths: string[];
  test: boolean;
  build: boolean;
  observations: Map<string, { files: boolean; state: boolean }>;
};

export function reviewInputs(policy: Policy, config: string): Inputs {
  const paths = new Set([
    'fast.toml',
    'fast-checks.json',
    '.github',
    'package.json',
    'tests',
    'test',
    'benchmarks',
    ...policy.protect,
  ]);
  const observations: Inputs['observations'] = new Map();
  let parsed: Config;
  try {
    parsed = parse(config) as Config;
  } catch {
    throw new Error('Invalid fast.toml on the base branch.');
  }
  const checks = parsed.checks ?? {};
  for (const cmd of [
    policy.test,
    policy.build,
    checks.test,
    checks.build,
    checks.lint,
    checks.typecheck,
    ...(checks.extra ?? []).map((e) => e.run),
  ])
    protectCommand(paths, cmd);
  const known = parsed.workload ?? [];
  for (const w of policy.workloads) {
    if (w.run) {
      if (known.some((k) => k.outputs?.length || k.state?.length))
        throw new Error('Select a named workload to retain fast.toml file and state checks.');
      protectCommand(paths, w.run);
      continue;
    }
    const matches = known.filter((k) => k.name === w.workload);
    if (matches.length !== 1) throw new Error('Choose a unique fast.toml workload for ' + w.id + '.');
    const k = matches[0]!;
    if (k.stdout === 'ignore' || k.ignore_lines?.length)
      throw new Error('Pull request checks require unfiltered output.');
    for (const cmd of [k.run, k.drive, ...(k.state ?? []), ...(k.reset ?? [])])
      protectCommand(paths, cmd, k.cwd);
    observations.set(w.id, { files: !!k.outputs?.length, state: !!k.state?.length });
  }
  return {
    paths: Array.from(paths, (p) => p.toLowerCase()),
    observations,
    test: !!(policy.test || checks.test),
    build: !!(policy.build || checks.build),
  };
}
