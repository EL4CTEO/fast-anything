import { isDeepStrictEqual } from 'node:util';
import type { Attempt, Confirmation, Options, ReplayCounts, Result, Session, Timing } from './model.js';
import { targetMetric } from './measurements.js';
import { drawnSeed, symbolId } from './meta.js';
import { hash } from './system.js';
import { confirmationRequired } from './session-storage.js';

export { confirmationRequired };

export function startConfirmation(s: Session, o: Options) {
  if (!o.confirm && !confirmationRequired(s)) return;
  const runs = o.runs ?? s.confirmation?.runs ?? s.request.runs ?? s.scan.runs;
  if (!Number.isSafeInteger(runs) || runs < 3 || runs > 100)
    throw new Error('Confirmation needs a fixed count of 3 to 100 runs per side.');
  // Require confirmation before selecting another winner.
  s.comparison = [];
  s.request.confirm = true;
  if (s.search) s.search.confirm = true;
  s.confirmation = { status: 'pending', runs };
}

export function stopConfirmation(s: Session) {
  if (s.confirmation?.status !== 'pending') return;
  s.confirmation.status = 'inconclusive';
  s.confirmation.reason = 'Verification ended before the fresh comparison was complete.';
}

export function confirmationText(c: Confirmation, winner?: string) {
  switch (c.status) {
    case 'passed':
      return winner && c.attempt === winner
        ? 'Confirmed ' + winner + ' with ' + c.runs + ' fresh runs per side.'
        : 'The saved confirmation does not establish a winner.';
    case 'pending':
      return 'Confirmation is incomplete. No patch can be applied.';
    case 'no-winner':
      return 'No patch qualified for confirmation.';
    default:
      return (
        (c.status === 'rejected' ? 'Confirmation rejected the patch.' : 'Confirmation was inconclusive.') +
        (c.reason ? ' ' + c.reason : '')
      );
  }
}

export function freshOrder(t?: Timing) {
  if (!t?.goal || !!t.paired === !!t.schedule) return;
  const draw = targetMetric(t) ? t.schedule : t.paired;
  return drawnSeed(draw);
}

function complete(t: Timing, runs?: number) {
  // Both comparisons go through confirmedTiming. Confirmation additionally
  // requires a stored exact check, including for older long trials.
  return (
    t.recheck?.method === 'exact-median-bootstrap' &&
    (runs === undefined || t.samples?.base?.length === runs)
  );
}

const quantities = ['recorded', 'generated', 'heldOut', 'skipped'] as const;
const mutations = ['mutants', 'caught'] as const;
function sameCounts(x: ReplayCounts, y: ReplayCounts) {
  const valid = (n: number) => Number.isSafeInteger(n) && n >= 0;
  return (
    !!x &&
    !!y &&
    x.adapter === y.adapter &&
    x.provided === y.provided &&
    (x.provided === undefined || valid(x.provided)) &&
    (x.recorded > 0 || (x.provided ?? 0) > 0) &&
    x.heldOut <= x.recorded &&
    ((x.mutants === undefined && x.caught === undefined) ||
      (valid(x.mutants) && valid(x.caught) && x.caught <= x.mutants && (!x.mutants || x.caught > 0))) &&
    mutations.every((key) => x[key] === y[key]) &&
    quantities.every((key) => valid(x[key]) && x[key] === y[key])
  );
}

// A single trial must describe a usable comparison. A confirmation must
// also cover the same checks, observed outputs and cases as the first trial.
export function validCoverage(first: Result, trial: Attempt, last: Result = first) {
  if (first.level !== 'workload' && first.level !== 'replay') return false;
  const seen = first.observed;
  if (seen !== undefined) {
    if (
      !seen ||
      !['exact', 'filtered', 'ignored', 'empty'].includes(seen.stdout) ||
      ![seen.files, seen.state].every((n) => Number.isSafeInteger(n) && n >= 0)
    )
      return false;
    // With no replay, the worker requires at least one observable result.
    if (
      first.level === 'workload' &&
      !seen.files &&
      !seen.state &&
      (seen.stdout === 'ignored' || seen.stdout === 'empty')
    )
      return false;
  }
  const before = first.testCounts;
  const after = last.testCounts;
  // A guard can pass within both comparisons even if the second comparison
  // ran fewer tests on both sides. Match coverage for each pinned step.
  const prior = first.suite?.results;
  const current = last.suite?.results;
  if (prior !== undefined || current !== undefined) {
    if (
      !Array.isArray(prior) ||
      !Array.isArray(current) ||
      prior.length !== current.length ||
      prior.some((row, i) => !isDeepStrictEqual(row?.testCounts, current[i]?.testCounts))
    )
      return false;
  }
  // A build or lint command may have no countable test summary. Retain the
  // names of those checks too, including the distinction between absent and empty.
  if (first.checks !== undefined || last.checks !== undefined) {
    const checks = last.checks;
    if (
      !Array.isArray(first.checks) ||
      !Array.isArray(checks) ||
      first.checks.length !== checks.length ||
      first.checks.some((key, i) => typeof key !== 'string' || !key.trim() || key !== checks[i])
    )
      return false;
  }
  if (
    before?.runner !== after?.runner ||
    before?.before !== after?.before ||
    before?.after !== after?.after ||
    first.observed?.stdout !== last.observed?.stdout ||
    first.observed?.files !== last.observed?.files ||
    first.observed?.state !== last.observed?.state
  )
    return false;
  const a = first.replay;
  const b = last.replay;
  if (first.level === 'workload') return a == null && a === b;
  if (
    !a ||
    !b ||
    !sameCounts(a, b) ||
    (a.capture !== undefined && !['passed', 'omitted'].includes(a.capture?.tests)) ||
    a.capture?.tests !== b.capture?.tests
  )
    return false;
  if (a.adapter !== undefined)
    return (
      typeof a.adapter === 'string' &&
      !!a.adapter.trim() &&
      !trial.additional?.length &&
      a.targets === undefined &&
      b.targets === undefined
    );
  // Totals can hide cases lost from an individual function.
  if (a.provided) return false;
  if (trial.additional !== undefined && !Array.isArray(trial.additional)) return false;
  const expected = [trial, ...(trial.additional ?? [])];
  const rows = a.targets,
    other = b.targets;
  if (
    !Array.isArray(rows) ||
    !Array.isArray(other) ||
    rows.length !== expected.length ||
    other.length !== expected.length
  )
    return false;
  const sources = new Set<string>(),
    runtimes = new Set<string>();
  for (const [i, target] of expected.entries()) {
    const row = rows[i],
      next = other[i];
    if (
      !target?.focus ||
      !row ||
      !next ||
      row.source !== symbolId(target.focus) ||
      row.source !== next.source ||
      row.runtime !== symbolId(target.runtime ?? target.focus) ||
      row.runtime !== next.runtime ||
      sources.has(row.source) ||
      runtimes.has(row.runtime) ||
      !sameCounts(row.counts, next.counts) ||
      row.counts.adapter !== undefined ||
      !!row.counts.provided
    )
      return false;
    sources.add(row.source);
    runtimes.add(row.runtime);
  }
  return (
    quantities.every((key) => rows.reduce((sum, row) => sum + row.counts[key], 0) === a[key]) &&
    mutations.every((key) =>
      a[key] === undefined
        ? rows.every((row) => row.counts[key] === undefined)
        : rows.reduce((sum, row) => sum + row.counts[key], 0) === a[key],
    )
  );
}

// Detect accidental changes to either result, including altered samples
// that leave the medians and intervals unchanged. The digest is stored
// alongside the measurements, so it cannot authenticate their author.
export function evidenceDigest(a: Attempt) {
  const first = Array.isArray(a.previous) ? a.previous.at(-1)?.result : undefined;
  return hash(JSON.stringify([a.id, a.patch, a.paths, a.files, first, a.result]));
}

// Both verdicts also go through the ordinary eligibility checks. This
// additional check binds the measurements to one frozen patch and policy.
export function separateMeasurements(c: Confirmation, a: Attempt) {
  if (!Array.isArray(a.previous)) return false;
  const earlier = a.previous?.at(-1);
  const first = earlier?.result?.timing;
  const last = a.result?.timing;
  if (
    c.attempt !== a.id ||
    !a.patch ||
    !/^[a-f0-9]{64}$/.test(a.patch) ||
    c.patch !== a.patch ||
    earlier?.patch !== a.patch ||
    earlier.result?.status !== 'keep' ||
    a.result?.status !== 'keep' ||
    !first ||
    !last ||
    c.evidence !== evidenceDigest(a)
  )
    return false;
  const order = freshOrder(first);
  const second = freshOrder(last);
  return (
    !!order &&
    !!second &&
    order !== second &&
    first.goal === last.goal &&
    first.maxSlowdown === last.maxSlowdown &&
    first.minGain === last.minGain &&
    earlier.result.level === a.result.level &&
    validCoverage(earlier.result, a, a.result) &&
    Number.isSafeInteger(c.runs) &&
    complete(first) &&
    complete(last, c.runs) &&
    last.extendedFrom === undefined &&
    last.settled === undefined
  );
}
