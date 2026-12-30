import { join } from 'node:path';
import type { Options, Progress } from '../model.js';
import type { Vault } from '../workspace.js';
import { quantity } from '../measurements.js';
import { copy, snapshot } from '../checkout.js';
import { analyze, BATCHES, thresholdBytes, type Site } from './analysis.js';
import type { Counter } from './resident.js';
import { loadJob, type LeakJob } from './job.js';
import { runProbe } from './run.js';
import { notFor } from '../problems.js';

type Pass = ReturnType<typeof analyze> & { checkpoints: { bytes: number; rss: number | null }[] };
export type LeakReport = {
  mode: LeakJob['mode'];
  runtime: LeakJob['runtime'];
  status: Pass['status'];
  callsPerBatch: number;
  growthBytes: number;
  bytesPerCall: number;
  thresholdBytes: number;
  counter?: Counter;
  reason: string;
  sites: Site[];
  passes: Pass[];
};

function combine(job: LeakJob, passes: Pass[], counter?: Counter): LeakReport {
  const a = passes[0]!,
    b = passes[1]!;
  const status = a.status === b.status ? a.status : 'inconclusive';
  const resident = job.runtime === 'resident';
  const floor = thresholdBytes(resident);
  const unit = job.mode === 'service' ? 'request' : 'call';
  let reason: string;
  if (status === 'growth') {
    reason = resident
      ? 'Process memory rose consistently in both runs. Caches and allocator behavior can also cause this pattern. Investigate before attributing it to a leak.'
      : 'Retained memory kept growing after garbage collection in both runs. Check long-lived references and caches.';
  } else if (status === 'stable') {
    const perCall = quantity(floor / (BATCHES * job.calls), 'bytes');
    const total = quantity(floor, 'bytes').replace('.0 ', ' ');
    reason =
      'Neither run showed sustained growth for these inputs. Detection requires at least ' +
      total +
      ' over ' +
      BATCHES +
      ' batches (about ' +
      perCall +
      ' per ' +
      unit +
      '). Smaller or slower growth may go undetected.';
  } else {
    reason =
      'The two runs did not establish a clear trend. Try a longer batch or more representative inputs.';
  }
  // Report only recurrent locations as leads. Sampling can miss an allocation
  // entirely or attribute it to a caller. The full passes retain each observation.
  const sites: Site[] = [];
  if (status === 'growth')
    for (const s of a.sites) {
      const same = b.sites.find((t) => t.file === s.file && t.line === s.line && t.name === s.name);
      if (same) sites.push({ ...s, bytes: Math.min(s.bytes, same.bytes) });
    }
  return {
    mode: job.mode,
    runtime: job.runtime,
    callsPerBatch: job.calls,
    status,
    reason,
    thresholdBytes: floor,
    ...(counter ? { counter } : {}),
    growthBytes: Math.round((a.growthBytes + b.growthBytes) / 2),
    bytesPerCall: (a.bytesPerCall + b.bytesPerCall) / 2,
    sites: sites.sort((x, y) => y.bytes - x.bytes),
    passes,
  };
}

export async function runLeaks(
  v: Vault,
  o: Options,
  progress: Progress,
  signal?: AbortSignal,
): Promise<LeakReport> {
  for (const key of Object.keys(o))
    if (!['inputs', 'focus', 'scenario', 'timeout', 'resident'].includes(key))
      throw new Error(notFor('leaks', key));
  if (!!o.inputs !== !!o.focus || (o.inputs && o.scenario))
    throw new Error('Use --focus file::function with --inputs cases.json, or --scenario for a service.');
  const timeout = AbortSignal.timeout((o.timeout ?? 120) * 1000);
  const control = signal ? AbortSignal.any([signal, timeout]) : timeout;
  progress('Snapshotting project');
  const snapshotInfo = await snapshot(v, progress, control);
  try {
    const job = loadJob(snapshotInfo.base, o);
    const resident = job.runtime === 'resident';
    const label = resident ? 'Checking process memory' : 'Checking retained memory';
    const passes: Pass[] = [];
    let signature: string | undefined;
    let counter: Counter | undefined;
    for (let i = 1; i <= 2; i++) {
      progress(label + ' · fresh process ' + i + ' / 2');
      const tree = join(snapshotInfo.state, 'pass-' + i);
      await copy(v, snapshotInfo, tree, progress, control);
      const result = await runProbe(job, snapshotInfo.state, tree, control, progress);
      control.throwIfAborted();
      signature ??= result.signature;
      if (signature !== result.signature)
        throw new Error(
          'Results changed across fresh processes. Use the same deterministic workload for both runs.',
        );
      if (resident && (!result.counter || (counter && result.counter !== counter)))
        throw new Error('Missing or inconsistent service memory counter.');
      counter = result.counter;
      passes.push({
        ...analyze(result.samples, job.calls, resident),
        checkpoints: result.samples.map(({ bytes, rss }) => ({ bytes, rss })),
      });
    }
    return combine(job, passes, counter);
  } catch (e) {
    signal?.throwIfAborted();
    if (timeout.aborted)
      throw new Error('Memory check timed out. Use smaller batches or raise --timeout in seconds.');
    throw e;
  } finally {
    await v.discardPending(snapshotInfo.id);
  }
}

export function renderLeaks(r: LeakReport) {
  const resident = r.runtime === 'resident';
  const measure = resident
    ? r.counter === 'private'
      ? 'Current private committed memory'
      : 'Current resident memory (RSS)'
    : (r.runtime === 'node' ? 'JS heap and external memory' : 'Python traced allocations') +
      ' after garbage collection';
  const unit = r.mode === 'function' ? 'call' : 'request';
  const title = resident ? 'Process memory growth' : 'Possible memory leak';
  const lines = [
    r.status === 'growth'
      ? title
      : r.status === 'stable'
        ? 'No sustained growth observed'
        : 'Memory trend uncertain',
    r.reason,
    '2 fresh processes · 10 measured batches each · ' +
      r.callsPerBatch +
      ' ' +
      unit +
      (r.callsPerBatch === 1 ? '' : 's') +
      ' per batch',
    measure,
  ];
  for (const [i, p] of r.passes.entries()) {
    const points = p.checkpoints;
    lines.push(
      'Run ' +
        (i + 1) +
        '   ' +
        quantity(points[0]!.bytes, 'bytes') +
        ' → ' +
        quantity(points.at(-1)!.bytes, 'bytes') +
        '   ' +
        p.status,
    );
  }
  if (r.status === 'growth') {
    lines.push('Estimated growth per ' + unit + '   ' + quantity(r.bytesPerCall, 'bytes'));
    if (r.sites.length)
      lines.push(
        'Allocation sites seen in both runs',
        ...r.sites
          .slice(0, 4)
          .map((s) => '  ' + s.file + ':' + s.line + '   ' + quantity(s.bytes, 'bytes')),
      );
    else if (!resident)
      lines.push('No common allocation site was captured. Inspect retained references in the tested path.');
  }
  return lines.join('\n');
}
