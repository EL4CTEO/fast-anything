import { readFileSync, existsSync } from 'node:fs';
import { join } from 'node:path';
import { snapshot } from '../checkout.js';
import { slowdownByRounds } from '../calibration.js';
import { labels, quantity } from '../measurements.js';
import type { Options, Progress, Result, Timing } from '../model.js';
import { clean, worker } from '../system.js';
import { execution } from '../ts/project.js';
import { safe, Vault } from '../workspace.js';
import { changes, checkout, firstParents, mount, resolveCommit, snapshotFiles } from './git.js';
import { dependencyDrift, skippedPolicy } from './dependencies.js';
import { isolatedPython } from './python.js';
import {
  intervalStatus,
  judgeResource,
  resourceGoal,
  type Metric,
  type ResourceGoal,
  type ResourceSummary,
  type Verdict,
} from './resources.js';

export type { ResourceGoal, ResourceSummary } from './resources.js';

type Action = 'guard' | 'investigate';
type Status = 'pass' | 'regression' | 'inconclusive' | 'mismatch';
export type RegressionOptions = Pick<
  Options,
  | 'argv'
  | 'script'
  | 'workspace'
  | 'workload'
  | 'noInfer'
  | 'test'
  | 'build'
  | 'runs'
  | 'base'
  | 'head'
  | 'steps'
  | 'goal'
  | 'growth'
  | 'slowdown'
  | 'timeout'
> & {
  /** Internal resource ceilings can request graphics alongside elapsed time. */
  graphics?: boolean;
  /** A verified patch may exactly restore the original tree during a PR recheck. */
  restoringBaseline?: boolean;
};
type Evidence = {
  workload: string;
  maxRegression: number | null;
  reason: string;
  status: 'measured' | 'mismatch' | 'inconclusive';
  checks?: string[];
  testCounts?: Result['testCounts'];
  observed?: Result['observed'];
  timing?: Timing;
};
export type Comparison = {
  candidate: string;
  tree?: string;
  status: Status;
  reason: string;
  issue?: 'dependencies' | 'baseline' | 'execution' | 'unchanged';
  mirroredCrlf?: number;
  checks?: string[];
  testCounts?: Result['testCounts'];
  observed?: Result['observed'];
  before?: number;
  after?: number;
  change?: number;
  low?: number;
  high?: number;
  noise?: number;
  memoryRatio?: number | null;
  samples?: Timing['samples'];
  elapsedStatus?: Verdict;
  resource?: ResourceSummary;
};
export type RegressionResult = {
  status: Status;
  summary: string;
  workload: string;
  dependencies: 'current';
  incomplete?: boolean;
  baseline: string;
  candidate: string;
  slowdown: number;
  goal?: ResourceGoal;
  growth?: number;
  /** The failing metric followed when narrowing Git history. */
  metric?: Metric;
  comparisons: Comparison[];
  range?: { good: string; bad: string; commits: number };
  culprit?: string;
  subject?: string;
  files?: string[];
  fileCount?: number;
};

const short = (id: string) => id.slice(0, 12);
const percent = (n: number) => +(100 * n).toFixed(2) + '%';
const delta = (n: number) => (n > 0 ? '+' : '') + percent(n);

// The verifier reports base / candidate speedup. Invert both bounds in
// reverse order to obtain the interval for candidate / base - 1.
export function judge(t: Timing, slowdown: number) {
  const { before, after, noise, memoryRatio, samples } = t;
  const valid = (n: number) => Number.isFinite(n) && n > 0;
  if (
    ![before, after, noise, t.low, t.high].every(valid) ||
    t.high < t.low ||
    !Array.isArray(samples?.base) ||
    samples.base.length < 3 ||
    ![samples.base, samples.trial, samples.control].every(
      (row) => Array.isArray(row) && row.length === samples.base.length && row.every(valid),
    )
  )
    return { status: 'inconclusive' as const, reason: 'Too few usable timings.', samples };
  const low = 1 / t.high - 1,
    high = 1 / t.low - 1;
  const change = after / before - 1;
  const timing = { before, after, change, low, high, noise, memoryRatio, samples };
  const status = intervalStatus(t.low, t.high, noise, slowdown);
  if (status === 'regression')
    return {
      ...timing,
      status: 'regression' as const,
      reason: 'Slowdown exceeds both the limit and control noise.',
    };
  if (status === 'pass')
    return { ...timing, status: 'pass' as const, reason: 'The full interval is within the limit.' };
  // Runs taken seconds apart can answer where a busy machine widens the interval of the session.
  const { drawn, load } = t as { drawn?: boolean; load?: Timing['samples'] };
  const rounds = drawn ? slowdownByRounds(samples, slowdown, load) : undefined;
  const against = `rounds, against both runs of the reference${rounds?.load ? ' at the same load of the machine' : ''}.`;
  if (rounds?.status === 'regression' && change > slowdown)
    return {
      ...timing,
      status: 'regression' as const,
      reason: `Slower than the limit in ${rounds.wins} of ${rounds.rounds} ${against}`,
    };
  if (rounds?.status === 'pass' && change <= slowdown)
    return {
      ...timing,
      status: 'pass' as const,
      reason: `Within the limit in ${rounds.wins} of ${rounds.rounds} ${against}`,
    };
  return {
    ...timing,
    status: 'inconclusive' as const,
    reason: 'The interval or control noise prevents a verdict. Retry with more runs.',
  };
}

// A proven failure in either gate blocks the tip. Once a search starts, every
// midpoint answers the same question, even if the other gate changed earlier.
export function judgePair(
  t: Timing,
  slowdown: number,
  goal: ResourceGoal,
  growth: number,
  metric?: Metric,
): Omit<Comparison, 'candidate'> {
  const elapsed = judge(t, slowdown);
  const resource = judgeResource(t, goal, growth);
  const followTime =
    metric === 'speed' || (!metric && resource.status !== 'regression' && elapsed.status !== 'pass');
  const gate = followTime ? elapsed : resource;
  return {
    ...elapsed,
    elapsedStatus: elapsed.status,
    resource,
    status: gate.status,
    reason: gate.reason,
  };
}

function validate(action: Action, o: RegressionOptions) {
  if (action === 'investigate' && !o.base) throw new Error('Use --base with a known good Git revision.');
  if (action === 'guard' && o.steps !== undefined) throw new Error('--steps applies only to investigate.');
  if (o.workload && o.argv) throw new Error('Choose a named workload or pass argv after --.');
  for (const [key, args] of Object.entries({ argv: o.argv, build: o.build, test: o.test })) {
    if (args && (!args[0]?.trim() || args.some((s) => s.includes('\0'))))
      throw new Error('Expected non-empty ' + key + ' arguments.');
  }
  if (o.slowdown !== undefined && (!Number.isFinite(o.slowdown) || o.slowdown < 0))
    throw new Error('Expected a finite nonnegative --max-slowdown.');
  for (const [key, n, min, max] of [
    ['runs', o.runs, 3, 100],
    ['steps', o.steps, 1, 32],
    ['timeout', o.timeout, 1, 3600],
  ] as const) {
    if (n !== undefined && (!Number.isInteger(n) || n < min || n > max))
      throw new Error('Expected --' + key + ' between ' + min + ' and ' + max + '.');
  }
}

export async function runRegression(
  root: string,
  action: Action,
  o: RegressionOptions = {},
  progress: Progress = () => {},
  signal?: AbortSignal,
  onMeasured?: (timing: Timing) => void,
): Promise<RegressionResult> {
  signal?.throwIfAborted();
  validate(action, o);
  const goal = resourceGoal(o.goal, o.growth);
  const growth = o.growth ?? 0.05;
  const vault = new Vault(root);
  root = vault.root;
  const baseline = await resolveCommit(root, o.base ?? 'HEAD', signal);
  const worktree = action === 'guard' && o.head === undefined;
  const candidate = worktree ? 'WORKTREE' : await resolveCommit(root, o.head ?? 'HEAD', signal);
  const chain =
    action === 'investigate' ? await firstParents(root, baseline, candidate, signal) : undefined;
  const path = safe(root, 'fast.toml');
  const config = existsSync(path) ? readFileSync(path, 'utf8') : '';
  if (o.workload && !config) throw new Error('No workload configured in fast.toml.');
  const exe = execution(root, o);
  const comparisons: Comparison[] = [];

  // Start every pair fresh, including a new copy of the known-good revision.
  // A build or reset from a previous midpoint cannot prime the next one.
  async function measure(id: string, metric?: Metric) {
    progress('Preparing ' + short(baseline) + ' and ' + short(id));
    const current = worktree ? await snapshot(vault, progress, signal) : undefined;
    const key = current?.id ?? vault.reserve();
    const state = vault.dir(key);
    try {
      const base = join(state, 'reference');
      const trial = current?.base ?? join(state, 'candidate');
      const frozen = current ? { dir: trial, files: await snapshotFiles(trial, signal) } : undefined;
      const left = await checkout(root, baseline, base, signal, frozen);
      const right = frozen ?? (await checkout(root, id, trial, signal));
      const independent = isolatedPython(root, signal);
      if (!independent || dependencyDrift(base, trial, left.files, right.files)) {
        const comparison: Comparison = {
          candidate: id,
          tree: current?.tree,
          status: 'inconclusive',
          issue: 'dependencies',
          reason: !independent
            ? 'A Python environment may import a live or editable checkout. Use an isolated installation for this comparison.'
            : 'Dependency declarations differ or could not be compared. Both revisions would use the current installation.',
          mirroredCrlf: left.mirrored,
        };
        const policy = exe.argv
          ? { workload: 'adhoc', maxRegression: null }
          : skippedPolicy(config, o.workload);
        return {
          comparison,
          workload: policy.workload,
          slowdown: o.slowdown ?? policy.maxRegression ?? 0.05,
        };
      }
      const baseModules = mount(root, base, left.files, signal);
      const trialModules = current?.modules ?? mount(root, trial, right.files, signal);
      const evidence = await worker<Evidence>(
        {
          op: 'guard',
          graphics: o.graphics,
          whole: true,
          ...(goal ? { goal } : {}),
          base,
          state,
          candidate: trial,
          guardConfig: config,
          guardTimeout: o.timeout,
          argv: exe.argv,
          workload: o.workload,
          runs: o.runs,
          ...(o.slowdown === undefined ? {} : { slowdown: o.slowdown }),
          jsLinks: [...new Set([...baseModules, ...trialModules])],
          jsBuild: exe.build,
          jsCheck: exe.typecheck,
          build: o.build,
          test: exe.test,
        },
        (msg) => progress(short(id) + ' · ' + msg),
        signal,
      );
      if (
        !['mismatch', 'inconclusive'].includes(evidence.status) &&
        (evidence.status !== 'measured' || !evidence.timing)
      )
        throw new Error(
          'Expected whole-workload guard evidence from the worker. Check that the installed worker matches this version.',
        );
      if (action === 'guard' && evidence.status === 'measured' && evidence.timing)
        onMeasured?.(evidence.timing);
      const slowdown = o.slowdown ?? evidence.maxRegression ?? 0.05;
      const comparison: Comparison = {
        candidate: id,
        tree: current?.tree,
        mirroredCrlf: left.mirrored,
        checks: evidence.checks,
        testCounts: evidence.testCounts,
        observed: evidence.observed,
        ...(evidence.status !== 'measured'
          ? {
              status: evidence.status,
              reason: evidence.reason,
              issue: evidence.status === 'inconclusive' ? ('baseline' as const) : undefined,
            }
          : goal
            ? judgePair(evidence.timing!, slowdown, goal, growth, metric)
            : judge(evidence.timing!, slowdown)),
      };
      if (
        action === 'guard' &&
        !o.restoringBaseline &&
        evidence.status === 'measured' &&
        left.files.size === right.files.size &&
        [...left.files].every(([file, oid]) => right.files.get(file) === oid)
      ) {
        // Keep amplitude and instability diagnostics, but never certify a comparison
        // that did not exercise a source change.
        comparison.status = 'inconclusive';
        comparison.issue = 'unchanged';
        comparison.reason =
          'No source change to compare. Set the base and head to distinct revisions that change this project.';
      }
      return { comparison, workload: evidence.workload, slowdown };
    } finally {
      await vault.discardPending(key);
    }
  }

  const { comparison: tip, workload, slowdown } = await measure(candidate);
  signal?.throwIfAborted();
  comparisons.push(tip);
  const label = short(candidate) + ' vs ' + short(baseline);
  const metric =
    goal && tip.status === 'regression'
      ? tip.resource?.status === 'regression'
        ? goal
        : 'speed'
      : undefined;
  const elapsed = tip.change === undefined ? '' : (goal ? ' · elapsed time ' : ' ') + delta(tip.change);
  const resource =
    tip.resource?.change === undefined
      ? ''
      : ' · ' + labels[tip.resource.goal] + ' ' + delta(tip.resource.change);
  const result: RegressionResult = {
    status: tip.status,
    summary: label + elapsed + resource + '. ' + tip.reason,
    baseline,
    candidate,
    comparisons,
    slowdown,
    ...(goal ? { goal, growth, ...(metric ? { metric } : {}) } : {}),
    dependencies: 'current',
    workload,
  };
  if (!chain || tip.status !== 'regression') return result;

  let good = 0,
    bad = chain.length - 1;
  let stop = 'Comparison limit reached.';
  while (bad - good > 1 && comparisons.length < (o.steps ?? 12)) {
    const mid = Math.floor((good + bad) / 2);
    let comparison: Comparison;
    try {
      comparison = (await measure(chain[mid]!, metric)).comparison;
    } catch (error) {
      signal?.throwIfAborted();
      if (
        error instanceof Error &&
        (error.name === 'AbortError' || error.message === 'Operation cancelled.')
      )
        throw error;
      comparison = {
        candidate: chain[mid]!,
        status: 'inconclusive',
        issue: 'execution',
        reason: goal
          ? 'Could not prepare or run this revision. The measured tip still exceeds its limit.'
          : 'Could not prepare or run this revision. The measured tip is still slower.',
      };
    }
    signal?.throwIfAborted();
    comparisons.push(comparison);
    if (comparison.status === 'regression') bad = mid;
    else if (comparison.status === 'pass') good = mid;
    else {
      stop = short(comparison.candidate) + ' · ' + comparison.reason;
      break;
    }
  }
  result.range = { good: chain[good]!, bad: chain[bad]!, commits: bad - good };
  if (bad - good === 1) {
    result.culprit = chain[bad]!;
    Object.assign(result, await changes(root, chain[good]!, result.culprit, signal));
    result.summary += ' Likely introduced by ' + short(result.culprit) + '.';
  } else {
    result.incomplete = true;
    result.summary +=
      ' Search incomplete. ' +
      stop +
      ' ' +
      (bad - good) +
      ' commits remain in ' +
      short(chain[good]!) +
      '..' +
      short(chain[bad]!) +
      '.';
  }
  return result;
}

export function renderRegression(result: RegressionResult, details = false): string {
  const lines = [
    result.status.toUpperCase() + '  ' + result.summary,
    // A command typed after `--` is filed under a name that means nothing to a person.
    (result.workload === 'adhoc' ? 'Command' : result.workload) +
      '  ·  maximum slowdown ' +
      percent(result.slowdown) +
      (result.goal ? '  ·  ' + labels[result.goal] + ' growth limit ' + percent(result.growth!) : '') +
      '  ·  current installed dependencies',
  ];
  if (result.range && result.metric)
    lines.push(
      'Tracking ' +
        (result.metric === 'speed' ? 'elapsed time' : labels[result.metric]) +
        ' across commits.',
    );
  for (const row of result.comparisons) {
    let text = short(row.candidate) + '  ' + row.status;
    if (row.change !== undefined) {
      const ms = (s: number) => (s * 1000).toFixed(2) + ' ms';
      text +=
        (row.elapsedStatus ? '  elapsed time ' + row.elapsedStatus + '  ' : '  ') +
        ms(row.before!) +
        ' → ' +
        ms(row.after!) +
        '  ' +
        delta(row.change) +
        '  ·  95% interval ' +
        delta(row.low!) +
        ' to ' +
        delta(row.high!) +
        '  ·  noise ' +
        percent(row.noise!) +
        '  ·  ' +
        row.samples!.base.length +
        ' runs per side';
    } else text += '  ' + row.reason;
    lines.push(text);
    if (row.testCounts) {
      const c = row.testCounts;
      lines.push('  Passing tests · ' + c.runner + ' · ' + c.before + ' → ' + (c.after ?? 'unconfirmed'));
    }
    const r = row.resource;
    if (r) {
      const heading = '  ' + labels[r.goal] + ' ' + r.status + '  ';
      lines.push(
        heading +
          (r.change === undefined
            ? r.reason
            : quantity(r.before!, r.unit) +
              ' → ' +
              quantity(r.after!, r.unit) +
              '  ' +
              delta(r.change) +
              '  ·  95% interval ' +
              delta(r.low!) +
              ' to ' +
              delta(r.high!) +
              '  ·  noise ' +
              percent(r.noise!)),
      );
    }
    if (row.mirroredCrlf)
      lines.push(
        '  Matched clean CRLF checkout bytes in ' +
          row.mirroredCrlf +
          (row.mirroredCrlf === 1 ? ' baseline file.' : ' baseline files.'),
      );
    if (details && row.observed)
      lines.push(
        '  stdout ' +
          row.observed.stdout +
          '  ·  files ' +
          row.observed.files +
          '  ·  state ' +
          row.observed.state +
          (row.checks?.length ? '  ·  checks ' + row.checks.join(', ') : ''),
      );
  }
  if (result.culprit) lines.push(result.culprit + '  ' + result.subject);
  if (result.files?.length)
    lines.push(
      result.fileCount +
        (result.fileCount === 1 ? ' changed path  ·  ' : ' changed paths  ·  ') +
        result.files
          .slice(0, details ? 25 : 4)
          .map(clean)
          .join(', '),
    );
  return lines.join('\n');
}
