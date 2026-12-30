import { readFileSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Engine } from '../engine.js';
import type { Progress } from '../model.js';
import { symbolId } from '../meta.js';
import { localGit } from '../regression/git.js';
import { hash } from '../system.js';
import { safe, withTemporaryHome } from '../workspace.js';
import { DependencyError } from './dependencies.js';
import { findHotspot, locate, primaryFault, type Fault, type Boundary, type Hotspot } from './diagnosis.js';
import { combined, compareAll, type Check, type Metric, type Status } from './measure.js';
import { inScope, type Workload } from './policy.js';
import { proofOf, identifiedPatch, type Proof } from './proof.js';
import { privatePair, stageFix, type Plan, type Pair, type Range } from './revisions.js';

type Unavailable =
  | 'disabled'
  | 'build'
  | 'test'
  | 'profile'
  | 'scope'
  | 'rule'
  | 'proof'
  | 'identity'
  | 'recheck'
  | 'incomplete'
  | 'execution';
export type Suggestion =
  | { status: 'withheld'; reason: Unavailable; checks?: Check[] }
  | {
      status: 'verified';
      rule: string;
      line: number;
      sha256: string;
      proof: Proof;
      checks: Check[];
      saved?: boolean;
    };
export type Review = Range & {
  action: 'pr';
  schema: 1;
  status: Status | 'skipped' | 'preview';
  project: string;
  platform: NodeJS.Platform;
  runs: number;
  workloads: Pick<Workload, 'id' | 'maxIncreasePercent'>[];
  checks: Check[];
  omitted: string[];
  diagnosis?: { id: string; metric: Metric; boundary?: Boundary; hotspot?: Hotspot };
  suggestion?: Suggestion;
  protectedInput: boolean;
};
export type Result = { report: Review; diff?: string };

async function suggest(
  plan: Plan,
  pair: Pair,
  fault: Fault,
  report: Review,
  progress: Progress,
  signal: AbortSignal,
) {
  const withhold = (reason: Unavailable, checks?: Check[]) => {
    report.suggestion = { status: 'withheld', reason, checks };
    return undefined;
  };
  if (plan.inputs.build) return withhold('build');
  const w = fault.workload;
  const engine = new Engine(pair.dir, () => {}, signal);
  progress('Profiling the changed functions in ' + w.id);
  const started = await engine.execute('scan', {
    argv: w.run,
    workload: w.workload,
    test: plan.policy.test,
    noInfer: true,
  });
  if (!started.session) return withhold('profile');
  const { scan, tree } = engine.vault.load(started.session);
  if (tree !== (await localGit(pair.dir, ['rev-parse', pair.head + '^{tree}'], signal)).trim())
    return withhold('identity');
  if (scan.stdoutPolicy || Object.values(scan.stdoutChecks ?? {}).includes(false))
    return withhold('profile');
  const hot = await findHotspot(plan, scan, signal);
  if (!hot) return withhold('profile');
  const { file, name, line } = hot.symbol;
  report.diagnosis!.hotspot = { file, name, line, share: hot.share, calls: hot.calls ?? undefined };
  if (!plan.policy.suggest.length) return withhold('disabled');
  if (!inScope(file, plan.policy.suggest)) return withhold('scope');
  if (!plan.inputs.test) return withhold('test');
  const rule = hot.rewrites?.[0];
  if (!rule || scan.level !== 'replay' || !hot.calls || hot.calls < 1 || scan.built)
    return withhold('rule');
  if (report.checks.some((c) => c.status !== 'regression' && c.status !== 'pass'))
    return withhold('incomplete');
  const goal = fault.metric === 'time' ? 'speed' : fault.metric;
  progress('Trying one built-in change in a disposable copy');
  const trial = await engine.execute('go', {
    session: started.session,
    mode: 'native',
    focus: symbolId(hot.symbol),
    strategy: rule.strategy,
    goal,
    ...(goal === 'speed' ? {} : { slowdown: w.maxIncreasePercent.time / 100 }),
    limit: 1,
    runs: plan.policy.runs,
  });
  const proof = proofOf(trial, hot, fault);
  if (!proof || trial.session !== started.session) return withhold('proof');
  const change = await engine.execute('diff', { session: started.session, attempt: proof.id });
  const patch = identifiedPatch(pair, file, change, proof);
  const { fixed, diff } = await stageFix(pair, plan, file, patch, signal);
  if (hash(readFileSync(safe(pair.dir, file))) !== proof.after) return withhold('identity');
  progress('Checking the proposed patch against the original baseline');
  const checks = await compareAll(pair, plan, fixed, signal);
  if (
    checks.length !== plan.policy.workloads.length ||
    combined(checks) !== 'pass' ||
    checks.some((c, i) => !c.tested || c.id !== report.checks[i]?.id)
  )
    return withhold('recheck', checks);
  report.suggestion = {
    status: 'verified',
    rule: rule.id,
    line: rule.line,
    sha256: hash(diff),
    proof: proof.proof,
    checks,
  };
  return diff;
}

export async function review(
  plan: Plan,
  signal: AbortSignal,
  dryRun = false,
  progress: Progress = () => {},
): Promise<Result> {
  signal.throwIfAborted();
  const report: Review = {
    schema: 1,
    action: 'pr',
    ...plan.range,
    status: 'preview',
    project: plan.policy.project,
    platform: process.platform,
    runs: plan.policy.runs,
    protectedInput: plan.protectedInput,
    omitted: plan.omitted,
    workloads: plan.policy.workloads.map(({ id, maxIncreasePercent }) => ({ id, maxIncreasePercent })),
    checks: [],
  };
  const blocked = (reason: Check['reason']): Result => {
    report.status = 'inconclusive';
    report.checks = report.workloads.map(({ id }) => ({ id, status: 'inconclusive', reason, rows: [] }));
    return { report };
  };
  if (dryRun) return { report };
  if (plan.protectedInput) return blocked('inputs');
  if (!plan.changed.size || !plan.policy.workloads.length) {
    report.status = 'skipped';
    return { report };
  }
  const folder = await mkdtemp(join(tmpdir(), 'fa-pr-'));
  try {
    return await withTemporaryHome(join(folder, 'sessions'), async () => {
      progress('Comparing the pull request with its common ancestor');
      let pair: Pair;
      try {
        pair = await privatePair(plan, folder, signal);
      } catch (error) {
        signal.throwIfAborted();
        return blocked(error instanceof DependencyError ? 'dependency' : 'execution');
      }
      report.checks = await compareAll(pair, plan, pair.head, signal);
      report.status = combined(report.checks);
      const fault = primaryFault(plan, report.checks);
      if (report.status !== 'regression' || !fault) return { report };
      // The verdict describes the submitted head, even if a fix is verified.
      report.diagnosis = { id: fault.workload.id, metric: fault.metric };
      progress('Checking first-parent history');
      try {
        report.diagnosis.boundary = await locate(
          plan,
          fault,
          folder,
          AbortSignal.any([signal, AbortSignal.timeout(90000)]),
        );
      } catch {
        signal.throwIfAborted();
      }
      try {
        const diff = await suggest(plan, pair, fault, report, progress, signal);
        signal.throwIfAborted();
        return { report, diff };
      } catch {
        signal.throwIfAborted();
        report.suggestion = { status: 'withheld', reason: 'execution' };
        return { report };
      }
    });
  } finally {
    await rm(folder, { recursive: true, force: true, maxRetries: 5 });
  }
}
