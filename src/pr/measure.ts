import { exactInterval } from '../calibration.js';
import type { Result, Timing } from '../model.js';
import { judge, runRegression, type Comparison } from '../regression/index.js';
import { intervalStatus, judgeCapturedResource, units } from '../regression/resources.js';
import type { ResourceGoal, Verdict } from '../regression/resources.js';
import type { Workload } from './policy.js';
import type { Pair, Plan } from './revisions.js';

export type Metric = 'time' | ResourceGoal;
export type Status = Verdict | 'mismatch';
export type Row = {
  metric: Metric;
  unit: 'seconds' | 'bytes' | 'milliseconds';
  limit?: number;
  status: Verdict | 'measured' | 'unavailable';
  before?: number;
  after?: number;
  change?: number;
  low?: number;
  high?: number;
  noise?: number;
  samples?: Timing['samples'];
};
export type Check = {
  id: string;
  status: Status;
  reason?:
    'inputs' | 'execution' | 'dependency' | 'baseline' | 'mismatch' | 'evidence' | 'output' | 'tests';
  rows: Row[];
  runs?: number;
  observed?: Result['observed'];
  tested?: boolean;
  testCounts?: Result['testCounts'];
};

export function combined(checks: readonly { status: Status }[]): Status {
  if (!checks.length) return 'inconclusive';
  for (const status of ['mismatch', 'regression', 'inconclusive'] as const)
    if (checks.some((check) => check.status === status)) return status;
  return checks.every((c) => c.status === 'pass') ? 'pass' : 'inconclusive';
}

export function completeOutput(o: Result['observed']) {
  return (
    !!o &&
    [o.files, o.state].every((v) => Number.isSafeInteger(v) && v >= 0) &&
    (o.stdout === 'exact' || (o.stdout === 'empty' && (o.files > 0 || o.state > 0)))
  );
}

export function completeTests(counts: Result['testCounts']) {
  return (
    !counts ||
    (Number.isSafeInteger(counts.before) &&
      counts.before > 0 &&
      counts.after !== null &&
      Number.isSafeInteger(counts.after) &&
      counts.after >= counts.before)
  );
}

function validElapsed(t: Timing, runs: number) {
  const valid = (n: number) => Number.isFinite(n) && n > 0;
  if (
    ![t.before, t.after, t.low, t.high, t.noise, t.speedup].every(valid) ||
    t.low > t.high ||
    !valid(1 / t.low) ||
    !valid(1 / t.high) ||
    !valid(t.after / t.before) ||
    Math.abs(t.before / t.after / t.speedup - 1) > 1e-8 ||
    t.low / t.speedup > 1 + 1e-8 ||
    t.high / t.speedup < 1 - 1e-8
  )
    return false;
  const { base, trial, control } = t.samples ?? {};
  if (
    ![base, trial, control].every(
      (a) => Array.isArray(a) && a.length === runs && Array.from(a).every(valid),
    )
  )
    return false;
  const median = (values: number[]) => {
    const a = values.toSorted((a, b) => a - b);
    const i = a.length >> 1;
    return a.length % 2 ? a[i]! : a[i - 1]! / 2 + a[i]! / 2;
  };
  return Math.abs(median(base) / t.before - 1) < 1e-8 && Math.abs(median(trial) / t.after - 1) < 1e-8;
}

// Export only numeric readings, never arbitrary worker fields or process output.
function readingsOnly(s: Timing['samples'] | undefined) {
  return s && { base: [...s.base], trial: [...s.trial], control: [...s.control] };
}

export function readings(t: Timing, w: Workload): Row[] {
  const limits = w.maxIncreasePercent;
  const time = limits.time / 100;
  const elapsed = judge(t, time);
  if (!('before' in elapsed)) throw new Error('Invalid elapsed time evidence.');
  const rows: Row[] = [
    {
      metric: 'time',
      unit: 'seconds',
      status: elapsed.status,
      limit: time,
      before: elapsed.before,
      after: elapsed.after,
      change: elapsed.change,
      low: elapsed.low,
      high: elapsed.high,
      noise: elapsed.noise,
      samples: readingsOnly(t.samples),
    },
  ];
  for (const metric of ['memory', 'cpu', 'gpu', 'vram'] as const) {
    const percent = limits[metric];
    if (percent === undefined && (metric === 'gpu' || metric === 'vram')) continue;
    const limit = percent === undefined ? undefined : percent / 100;
    const r = judgeCapturedResource(t, metric, limit ?? 0);
    rows.push({
      metric,
      unit: units[metric],
      limit,
      status: limit === undefined ? (r.before === undefined ? 'unavailable' : 'measured') : r.status,
      before: r.before,
      after: r.after,
      change: r.change,
      low: r.low,
      high: r.high,
      noise: r.noise,
      samples: r.before === undefined ? undefined : readingsOnly(t.resources?.[metric]?.samples),
    });
  }
  // A finite bootstrap can miss a tail, especially for CPU timer ticks.
  // Only widen the worker's bounds. Compare in the original ratio direction
  // so an exact limit does not flip status after two reciprocals.
  for (const row of rows) {
    if (!row.samples || row.limit === undefined) continue;
    const source = row.metric === 'time' ? t : t.resources?.[row.metric];
    const exact = exactInterval(t, row.metric);
    if (!exact || source?.low == null || source.high == null || source.noise == null) continue;
    const low = Math.min(source.low, exact.low);
    const high = Math.max(source.high, exact.high);
    row.low = 1 / high - 1;
    row.high = 1 / low - 1;
    row.noise = Math.max(source.noise, exact.noise);
    row.status = intervalStatus(low, high, row.noise, row.limit);
  }
  return rows;
}

export function evidence(w: Workload, plan: Plan, c: Comparison, t: Timing | undefined): Check {
  const blocked = (reason: Check['reason'], status: Status = 'inconclusive'): Check => ({
    id: w.id,
    reason,
    status,
    rows: [],
  });
  if (c.status === 'mismatch') return { ...blocked('mismatch', 'mismatch'), testCounts: c.testCounts };
  if (c.issue === 'dependencies') return blocked('dependency');
  if (c.testCounts?.after === null) return { ...blocked('tests'), testCounts: c.testCounts };
  if (c.issue === 'baseline') return blocked('baseline');
  if (c.issue === 'unchanged') return blocked('inputs');
  const { policy, inputs } = plan;
  if (!t || !validElapsed(t, policy.runs)) return blocked('evidence');
  const required = inputs.observations.get(w.id);
  if (
    !completeOutput(c.observed) ||
    (required?.files && !(c.observed!.files > 0)) ||
    (required?.state && !(c.observed!.state > 0))
  )
    return blocked('output');
  const tested = c.checks?.includes('test') ?? false;
  if (inputs.test && !tested) return blocked('tests');
  if (!completeTests(c.testCounts))
    return {
      ...blocked(
        'tests',
        c.testCounts?.after != null && c.testCounts.after < c.testCounts.before
          ? 'mismatch'
          : 'inconclusive',
      ),
      testCounts: c.testCounts,
    };
  const rows = readings(t, w);
  const decisions = rows.flatMap((r) =>
    r.status === 'measured' || r.status === 'unavailable' ? [] : [{ status: r.status }],
  );
  return {
    id: w.id,
    // A worker veto still blocks a pass. A regression requires a row
    // that remains outside the budget after the independent recount.
    status: combined([...decisions, { status: c.status === 'pass' ? 'pass' : 'inconclusive' }]),
    rows,
    runs: policy.runs,
    observed: c.observed,
    tested,
    testCounts: c.testCounts,
  };
}

export async function compareAll(
  pair: Pair,
  plan: Plan,
  revision: string,
  signal: AbortSignal,
  workloads = plan.policy.workloads,
) {
  const { policy } = plan;
  if (plan.protectedInput)
    return workloads.map((w): Check => ({ id: w.id, status: 'inconclusive', reason: 'inputs', rows: [] }));
  const checks: Check[] = [];
  for (const w of workloads) {
    signal.throwIfAborted();
    const gpu =
      w.maxIncreasePercent.gpu !== undefined
        ? 'gpu'
        : w.maxIncreasePercent.vram !== undefined
          ? 'vram'
          : undefined;
    const options = {
      argv: w.run,
      workload: w.workload,
      test: policy.test,
      build: policy.build,
      noInfer: true,
      timeout: policy.timeout,
      base: pair.base,
      head: revision,
      restoringBaseline: revision !== pair.head,
      runs: policy.runs,
      slowdown: w.maxIncreasePercent.time / 100,
      ...(gpu ? { goal: gpu as ResourceGoal, growth: w.maxIncreasePercent[gpu]! / 100 } : {}),
    };
    try {
      let measured: Timing | undefined;
      const result = await runRegression(
        pair.dir,
        'guard',
        options,
        () => {},
        signal,
        (t) => {
          measured = t;
        },
      );
      const [tip] = result.comparisons;
      if (
        !tip ||
        result.comparisons.length !== 1 ||
        result.baseline !== pair.base ||
        result.candidate !== revision ||
        tip.candidate !== revision
      )
        throw new Error('Review revisions changed.');
      checks.push(evidence(w, plan, tip, measured));
    } catch {
      signal.throwIfAborted();
      // Command errors can contain arbitrary source, paths or stdout.
      checks.push({ id: w.id, status: 'inconclusive', reason: 'execution', rows: [] });
    }
  }
  return checks;
}
