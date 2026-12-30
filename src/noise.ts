import type { Options, Progress, Session } from './model.js';
import type { Vault } from './workspace.js';
import { snapshot } from './checkout.js';
import { useBuilt } from './ts/built.js';
import { execution, workloadCommand } from './ts/project.js';
import { worker } from './system.js';
import { unsupported } from './problems.js';
import {
  describeRuns,
  planRounds,
  shapeNoise,
  type NoiseReport,
  type PowerAnswer,
} from './noise-report.js';

// `noise` times the UNCHANGED command again and again in a private copy, the way `resources` does,
// then asks the worker which gains a verification could prove from runs like these.
type Collected = { samples: number[]; load?: number[] };
// The worker takes 3 to 100 runs in one call. Longer series are taken in equal parts, in order.
const callLimit = 100;
// Warm-up runs that are not kept. The worker's smallest request is 3 runs, so that is the warm-up.
const warmups = 3;

/**
 * How a saved session's scan chose its command, in the words `noise` itself uses: an ad-hoc command,
 * a named workload, a package script, or the project's default. The scan stored that choice in its
 * request, so the same choice gives the same command again.
 */
export function selectorOf(saved: Pick<Session, 'id' | 'request'>): NoiseReport['selector'] {
  const r = saved.request ?? {};
  // A scenario scan runs a driver that starts the server and talks to it. `noise` times a plain
  // command, so it cannot take that run over, and timing the driver alone would not mean anything.
  if (r.scenario)
    throw new Error(
      'Session ' +
        saved.id +
        ' measured a local service scenario (' +
        r.scenario +
        '). noise times a command, not a service scenario. Use resources --scenario ' +
        r.scenario +
        ' instead.',
    );
  return {
    ...(r.argv?.length ? { argv: r.argv } : {}),
    ...(r.workload ? { workload: r.workload } : {}),
    ...(r.script ? { script: r.script } : {}),
    ...(r.workspace ? { workspace: r.workspace } : {}),
    ...(r.noInfer ? { noInfer: true } : {}),
  };
}

// The option schema has already refused an ID that is not shaped like one.
function savedSession(v: Vault, id: string) {
  try {
    return v.load(id);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
    throw new Error('No session ' + id + ' in this project.');
  }
}

export async function measureNoise(
  v: Vault,
  input: Options,
  progress: Progress,
  signal?: AbortSignal,
): Promise<NoiseReport> {
  const valid = new Set([
    'argv',
    'script',
    'workspace',
    'noInfer',
    'workload',
    'noiseRounds',
    'budget',
    'session',
  ]);
  for (const key of Object.keys(input)) if (!valid.has(key)) throw new Error(unsupported('noise', key));
  let o = input;
  if (input.session) {
    if (input.argv?.length || input.workload || input.script || input.workspace || input.noInfer)
      throw new Error(
        'Use --session without a command, --script, --workload, --workspace or --no-infer. The command comes from the session.',
      );
    o = { ...input, ...selectorOf(savedSession(v, input.session)), session: undefined };
  }
  if (o.workload && o.argv?.length) throw new Error('Choose a configured workload or a command after --.');
  const selected = execution(v.root, o);
  progress('Snapshotting project');
  const { id, base, state, modules } = await snapshot(v, progress, signal);
  useBuilt(v.root, base, selected);
  try {
    const collect = (runs: number, onStep: Progress) =>
      worker<Collected>(
        {
          op: 'resources',
          base,
          state,
          whole: true,
          argv: selected.argv,
          workload: o.workload,
          jsLinks: modules,
          jsBuild: selected.build,
          jsConfig: selected.config,
          runs,
        },
        onStep,
        signal,
      );
    // The warm-up also tells how long one run really takes, with everything around it: the worker
    // announces each run as it starts, so the gaps between announcements are the cost per run.
    const stamps: number[] = [];
    const warm = await collect(warmups, (message) => {
      if (/^Measuring resources \d+ \/ \d+$/.test(message)) stamps.push(performance.now());
      progress(message.replace(/^Measuring resources (\d+) \/ (\d+)$/, 'Warming up · run $1 / $2'));
    });
    const typical = describeRuns(warm.samples).seconds.median;
    const gap = stamps.length > 1 ? (stamps.at(-1)! - stamps[0]!) / 1000 / (stamps.length - 1) : 0;
    const perRun = Math.max(typical, gap) || 0.05;
    const plan = planRounds({ rounds: o.noiseRounds, budget: o.budget }, perRun);
    const total = 3 * plan.rounds;
    const parts = Math.ceil(total / callLimit);
    const times: number[] = [];
    const load: number[] = [];
    for (let part = 0; part < parts; part++) {
      const runs = Math.ceil((total - times.length) / (parts - part));
      const first = times.length;
      const taken = await collect(runs, (message) =>
        progress(
          message.replace(
            /^Measuring resources (\d+) \/ (\d+)$/,
            (_, n: string) => 'Timing the command · run ' + (first + Number(n)) + ' / ' + total,
          ),
        ),
      );
      times.push(...taken.samples);
      load.push(...(taken.load ?? []));
    }
    progress('Replaying timing sessions');
    const power = await worker<PowerAnswer>(
      { op: 'power', times, ...(load.length === times.length ? { load } : {}) },
      progress,
      signal,
    );
    const command = selected.argv ??
      workloadCommand(v.root, o.workload) ?? [o.workload ? 'workload ' + o.workload : 'default workload'];
    const selector = {
      ...(o.argv ? { argv: o.argv } : {}),
      ...(o.workload ? { workload: o.workload } : {}),
      ...(o.script ? { script: o.script } : {}),
      ...(o.workspace ? { workspace: o.workspace } : {}),
      ...(o.noInfer ? { noInfer: true } : {}),
    };
    return shapeNoise({ command, selector, times, power, plan, session: input.session });
  } finally {
    await v.discardPending(id);
  }
}
