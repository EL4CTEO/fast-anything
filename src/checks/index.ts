import type { Options, Timing, View } from '../model.js';
import type { Vault } from '../workspace.js';
import { quantity } from '../measurements.js';
import { limitText, resourceLimits, trialLimits, type LimitReport } from '../limits.js';
import { problem } from '../problems.js';
import { readPlan, type CheckKind, type Step } from './plan.js';
import { analyze, BATCHES, thresholdBytes } from '../leaks/analysis.js';
import { units, type ResourceSummary } from '../regression/resources.js';

type Status = 'preview' | 'pass' | 'fail' | 'inconclusive' | 'error';
type Result = {
  id: string;
  kind: CheckKind;
  status: Status;
  summary: string;
  config?: Options;
  testCounts?: import('../model.js').Result['testCounts'];
  limits?: LimitReport;
  size?: { actual: number; limit: number };
  leaks?: Pick<
    NonNullable<View['leaks']>,
    'status' | 'runtime' | 'mode' | 'growthBytes' | 'thresholdBytes' | 'callsPerBatch' | 'bytesPerCall'
  >;
  guard?: Pick<
    NonNullable<View['regression']>,
    'baseline' | 'candidate' | 'status' | 'slowdown' | 'goal' | 'growth'
  >;
  error?: { code: string; hint?: string };
};
export type CheckReport = {
  path: string;
  planHash: string;
  only?: string;
  status: Status;
  exitCode: 0 | 1 | 3;
  summary: string;
  runsCode: boolean;
  results: Result[];
};
type CheckView = View & { pairedTiming?: Timing };
type Run = (kind: CheckKind, input: Options, label: string) => Promise<CheckView>;

function completeSeries(series: number[] | undefined, runs?: number) {
  return (
    Array.isArray(series) &&
    series.length >= 3 &&
    series.length <= 100 &&
    (runs === undefined || series.length === runs) &&
    Array.from(series).every((n) => Number.isFinite(n) && n >= 0)
  );
}

function completeLeak(report: NonNullable<View['leaks']>) {
  const resident = report.runtime === 'resident';
  if (
    typeof report.reason !== 'string' ||
    !report.reason.trim() ||
    !['node', 'python', 'resident'].includes(report.runtime) ||
    !['function', 'service'].includes(report.mode) ||
    !Number.isSafeInteger(report.callsPerBatch) ||
    report.callsPerBatch <= 0 ||
    report.thresholdBytes !== thresholdBytes(resident) ||
    !Number.isFinite(report.growthBytes) ||
    !Number.isFinite(report.bytesPerCall) ||
    !Array.isArray(report.passes) ||
    report.passes.length !== 2
  )
    return false;
  for (const pass of report.passes) {
    if (!Array.isArray(pass?.checkpoints) || pass.checkpoints.length !== BATCHES + 1) return false;
    const points = Array.from(pass.checkpoints, (p, seq) => ({ ...p, seq, sites: [] }));
    if (analyze(points, report.callsPerBatch, resident).status !== pass.status) return false;
  }
  const [left, right] = report.passes;
  return (left!.status === right!.status ? left!.status : 'inconclusive') === report.status;
}

function consistentPass(
  row: Pick<ResourceSummary, 'before' | 'after' | 'low' | 'high' | 'change' | 'noise'>,
  limit: number,
) {
  const { before, after, low, high, change, noise } = row;
  if (
    before === undefined ||
    after === undefined ||
    low === undefined ||
    high === undefined ||
    change === undefined ||
    noise === undefined ||
    ![before, after, low, high, change, noise, limit].every(Number.isFinite)
  )
    return false;
  // The comparison stores growth fractions. Allow for the final reciprocal
  // and subtraction at an inclusive limit (e.g. 1.05 - 1).
  const tolerance = 1e-10 * Math.max(1, Math.abs(change));
  return (
    before > 0 &&
    after > 0 &&
    low > -1 &&
    noise > 0 &&
    low <= high &&
    Math.abs(after / before - 1 - change) <= tolerance &&
    change >= low - tolerance &&
    change <= high + tolerance &&
    limit >= 0 &&
    high <= limit + tolerance &&
    (noise <= limit || 1 / (1 + high) > 1 + noise)
  );
}

function completeGuard(report: NonNullable<View['regression']>, item: Extract<Step, { kind: 'guard' }>) {
  const row = report.comparisons?.[0];
  if (
    typeof report.summary !== 'string' ||
    !report.summary.trim() ||
    !report.baseline ||
    !report.candidate ||
    !row ||
    row.status !== report.status ||
    row.candidate !== report.candidate
  )
    return false;
  if (report.status !== 'pass') return true;
  const samples = row.samples;
  if (
    report.incomplete ||
    !samples ||
    !completeSeries(samples.base, item.runs) ||
    !completeSeries(samples.trial, samples.base.length) ||
    !completeSeries(samples.control, samples.base.length) ||
    ![samples.base, samples.trial, samples.control].every((group) => group.every((n) => n > 0)) ||
    (item.slowdown !== undefined && report.slowdown !== item.slowdown) ||
    !consistentPass(row, report.slowdown)
  )
    return false;
  if (!item.goal || item.goal === 'speed') return !report.goal;
  const resource = row.resource;
  return (
    row.elapsedStatus === 'pass' &&
    report.goal === item.goal &&
    report.growth !== undefined &&
    (item.growth === undefined || item.growth === report.growth) &&
    resource?.goal === item.goal &&
    resource.unit === units[item.goal] &&
    resource.runs === samples.base.length &&
    resource.status === 'pass' &&
    consistentPass(resource, report.growth)
  );
}

function sizeSummary(artifact: string, actual: number, limit: number) {
  const amount = quantity(actual, 'bytes'),
    budget = quantity(limit, 'bytes');
  // Rounding can make two sides look identical at the boundary.
  const raw = actual !== limit && amount === budget;
  const bytes = (value: number) => value.toLocaleString('en-US') + (value === 1 ? ' byte' : ' bytes');
  const comparison = raw ? bytes(actual) + ' of ' + bytes(limit) : amount + ' of ' + budget;
  return artifact + ' · ' + comparison + (actual > limit ? ' · ' + bytes(actual - limit) + ' over' : '');
}

function evidence(item: Step, v: CheckView): Result {
  const { id, kind } = item;
  // A pinned optimization has a known baseline. Measure the resource limits
  // on the candidate samples from a single output-checked paired comparison.
  if (item.kind === 'resources' && v.regression) {
    const report = v.regression;
    const testCounts = report.comparisons[0]?.testCounts;
    if (report.status === 'mismatch')
      return {
        id,
        kind,
        status: 'fail',
        ...(testCounts ? { testCounts } : {}),
        summary: report.summary,
      };
    const t = v.pairedTiming;
    const runs = t?.samples.trial.length;
    if (
      t &&
      completeSeries(t.samples.trial, item.runs) &&
      completeSeries(t.samples.base, runs) &&
      completeSeries(t.samples.control, runs) &&
      !report.comparisons[0]?.issue
    ) {
      const limits = trialLimits(item, t);
      if (limits)
        return {
          id,
          kind,
          limits,
          ...(testCounts ? { testCounts } : {}),
          status: limits.status === 'exceeded' ? 'fail' : limits.status,
          summary: limits.checks.map(limitText).join('\n'),
        };
    }
    return {
      id,
      kind,
      status: 'inconclusive',
      ...(testCounts ? { testCounts } : {}),
      summary: 'Could not compare this workload to the original snapshot. ' + report.summary,
    };
  }
  if (
    item.kind === 'resources' &&
    v.resources?.outputChecked === true &&
    Number.isInteger(v.resources.runs) &&
    completeSeries(v.resources.samples, v.resources.runs) &&
    (item.runs === undefined || v.resources.runs === item.runs) &&
    v.resources.metrics
  ) {
    // Recompute the decision from every sample. Missing readings, including
    // partial GPU counters, cannot become successful project checks.
    const limits = resourceLimits(item, v.resources);
    if (limits)
      return {
        id,
        kind,
        status: limits.status === 'exceeded' ? 'fail' : limits.status,
        limits,
        summary: limits.checks.map(limitText).join('\n'),
      };
  }
  if (item.kind === 'size' && v.size?.goal === 'audit') {
    const actual = v.size.bytes,
      limit = item.maxBytes;
    if (Number.isSafeInteger(actual) && actual >= 0)
      return {
        id,
        kind,
        status: actual <= limit ? 'pass' : 'fail',
        size: { actual, limit },
        summary: sizeSummary(item.artifact, actual, limit),
      };
  }
  if (kind === 'leaks' && v.leaks && completeLeak(v.leaks)) {
    const { status, runtime, mode, growthBytes, thresholdBytes, callsPerBatch, bytesPerCall, reason } =
      v.leaks;
    return {
      id,
      kind,
      status: status === 'stable' ? 'pass' : status === 'growth' ? 'fail' : 'inconclusive',
      summary: reason,
      leaks: { status, runtime, mode, growthBytes, thresholdBytes, callsPerBatch, bytesPerCall },
    };
  }
  if (item.kind === 'guard' && v.regression && completeGuard(v.regression, item)) {
    const { baseline, candidate, status, slowdown, goal, growth, summary } = v.regression;
    return {
      id,
      kind,
      status: status === 'pass' || status === 'inconclusive' ? status : 'fail',
      summary,
      ...(v.regression.comparisons[0]?.testCounts
        ? { testCounts: v.regression.comparisons[0].testCounts }
        : {}),
      guard: { baseline, candidate, status, slowdown, goal, growth },
    };
  }
  return { id, kind, status: 'inconclusive', summary: 'The required measurement was unavailable.' };
}

function reportText(report: CheckReport) {
  const lines = report.results.flatMap((r) => [
    r.status.toUpperCase() + '   ' + r.id + ' · ' + r.kind,
    ...r.summary.split('\n').map((s) => '  ' + s),
  ]);
  if (report.status === 'preview')
    lines.push(
      report.runsCode
        ? 'Review the commands, referenced files and project scripts before running them.'
        : 'Only build sizes will be read. No project commands are needed.',
    );
  return lines.join('\n');
}

function summarize(results: Result[]): Pick<CheckReport, 'status' | 'exitCode' | 'summary'> {
  const count = (status: Status) => results.filter((r) => r.status === status).length;
  if (count('preview'))
    return { status: 'preview', exitCode: 0, summary: 'Plan reviewed. No project commands ran.' };
  const status = count('error')
    ? 'error'
    : count('fail')
      ? 'fail'
      : count('inconclusive')
        ? 'inconclusive'
        : 'pass';
  const summary = [
    count('pass') + ' of ' + results.length + (results.length === 1 ? ' check passed' : ' checks passed'),
    count('fail') ? count('fail') + ' failed' : '',
    count('inconclusive') ? count('inconclusive') + ' inconclusive' : '',
    count('error') ? count('error') + ' could not run' : '',
  ]
    .filter(Boolean)
    .join(' · ');
  return { status, exitCode: status === 'error' ? 1 : status === 'pass' ? 0 : 3, summary };
}

export async function runChecks(
  vault: Vault,
  input: Options,
  signal: AbortSignal | undefined,
  run: Run,
): Promise<View> {
  const { path, planHash, only, dryRun, selected } = readPlan(vault.root, input);
  const runsCode = selected.some((item) => item.kind !== 'size');
  const execute = async () => {
    const results: Result[] = [];
    for (const [index, item] of selected.entries()) {
      signal?.throwIfAborted();
      const { id, kind, ...args } = item;
      if (dryRun) {
        results.push({ id, kind, status: 'preview', summary: JSON.stringify(args), config: args });
        continue;
      }
      try {
        const view = await run(kind, args, 'Check ' + (index + 1) + ' / ' + selected.length + ' · ' + id);
        signal?.throwIfAborted();
        results.push(evidence(item, view));
      } catch (e) {
        signal?.throwIfAborted();
        const { code, error, hint } = problem(e);
        results.push({ id, kind, status: 'error', summary: error.slice(0, 480), error: { code, hint } });
      }
    }
    const check: CheckReport = { path, planHash, only, runsCode, results, ...summarize(results) };
    return { action: 'check', check, message: reportText(check) };
  };
  return !dryRun && runsCode ? vault.locked(execute) : execute();
}
