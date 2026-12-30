import type { Attempt, Options, Scan, Session } from '../model.js';

export type VerificationCosts = {
  checkCount?: number;
  draft?: number;
  copies?: number;
  configuredChecks?: number;
  checkFloor?: number;
  probes?: number;
  recorder?: number;
  review?: number;
  round?: number;
};

type Scope = 'whole' | 'probes' | 'recorder';
type CostScan = Pick<Scan, 'seconds'> &
  Partial<Pick<Scan, 'buildSeconds' | 'warmup' | 'tests' | 'phases' | 'verificationCosts'>>;
type CostOptions = {
  scope?: Scope;
  runs?: number;
  confirmationRuns?: number;
  draft?: boolean;
  checks?: number;
  targetBuild?: boolean;
  reviewSteps?: number;
};

const minimumRounds = 3;
const finite = (value?: number) => value !== undefined && Number.isFinite(value) && value >= 0;
const rounded = (seconds: number) => Math.round(seconds * 100) / 100;

/** Project checks are separate from the timed workload. A round runs the original twice. */
export function estimateVerification(scan: CostScan, options: CostOptions = {}) {
  const { scope = 'whole', confirmationRuns, draft, targetBuild, reviewSteps = 0 } = options;
  const saved = scan.verificationCosts ?? {};
  const run = Math.max(0.01, finite(scan.seconds) ? scan.seconds : 0);
  const rounds = options.runs ?? minimumRounds;
  const count = options.checks ?? saved.checkCount ?? Number(!!scan.tests);
  const build = scan.buildSeconds ?? 0;
  const target = targetBuild ? Math.max(build, run, 1) : 0;
  const copy = saved.copies ?? Math.max(0.15, (scan.phases?.snapshotMs ?? 0) / 1000);
  const perCheck = Math.max(1, Math.min(10, Math.max(run, build / 2)));
  const knownChecks = !targetBuild && finite(saved.configuredChecks) ? saved.configuredChecks : undefined;
  const builds = Math.min(2 * build + target, knownChecks ?? Infinity);
  const checks =
    knownChecks === undefined
      ? Math.max(2 * count * perCheck, (saved.checkFloor ?? 0) - builds)
      : Math.max(0, knownChecks - builds);
  const replay =
    scope === 'probes'
      ? (saved.probes ?? 2 * (copy + build + run) + target)
      : scope === 'recorder'
        ? (saved.recorder ?? 4 * run + (scan.tests ? perCheck : 0))
        : 0;
  const warmup = 2 * run * (scan.warmup ?? 0);
  const output = (scope === 'recorder' ? 1 : 2) * run;
  const round = Math.max(3 * run, saved.round ?? 0);
  const review = reviewSteps ? (saved.review ?? copy + reviewSteps * Math.max(2, 11 * run)) : 0;
  // The estimate assumes comparably fast sides. The gate uses the two
  // mandatory original runs per round and allows for a faster candidate,
  // concurrent builds/copies and ordinary variation in the scan reading.
  const optimisticSetup =
    0.75 * (1 + (scan.warmup ?? 0)) * run +
    Math.max(build * 0.4, (knownChecks ?? 0) * 0.6) +
    (saved.copies ?? 0) / 2;
  const optimisticRound = 1.5 * run;
  const stages = confirmationRuns === undefined ? 1 : 2;
  const totalRounds = rounds + (confirmationRuns ?? 0);
  const draftTime = draft ? (saved.draft ?? copy) : 0;
  const fixed = copy + builds + checks + replay + warmup + output + review;
  const phases = {
    copies: rounded(copy * stages + draftTime),
    builds: rounded(builds * stages),
    checks: rounded(checks * stages),
    replay: rounded(replay * stages),
    warmup: rounded(warmup * stages),
    output: rounded(output * stages),
    rounds: rounded(round * totalRounds),
    review: rounded(review * stages),
  };
  return {
    minimumSeconds: Math.max(1, Math.ceil(1.15 * (fixed * stages + round * totalRounds + draftTime))),
    optimisticSeconds: optimisticSetup * stages + optimisticRound * totalRounds,
    estimatedChecks:
      (count > 0 && knownChecks === undefined) || !!target || !!(reviewSteps && !saved.review),
    rounds,
    fixedRuns: options.runs,
    confirmationRuns,
    phases,
    secondsPerRound: round,
    setupSeconds: fixed,
    reservedSeconds: confirmationRuns === undefined ? 0 : 1.15 * (fixed + confirmationRuns * round),
  };
}

export type VerificationBudget = Pick<
  ReturnType<typeof estimateVerification>,
  'minimumSeconds' | 'estimatedChecks' | 'rounds' | 'fixedRuns' | 'confirmationRuns' | 'phases'
> & {
  status: 'insufficient' | 'exhausted';
  remainingSeconds: number;
};

export function budgetOptions(s: Session, a: Attempt, o: Options, confirming = false): CostOptions {
  const scope = s.scan.callReplay
    ? 'probes'
    : a.workloadEdit || s.request.whole || s.scan.level !== 'replay'
      ? 'whole'
      : 'recorder';
  return {
    scope,
    runs: o.runs ?? s.request.runs,
    confirmationRuns: confirming ? undefined : s.confirmation?.runs,
    checks:
      s.scan.verificationCosts?.checkCount ??
      Number(!!(s.scan.tests || s.request.test || s.execution?.test)) + Number(!!s.execution?.typecheck),
    targetBuild: a.choice.kind === 'port',
    reviewSteps: s.reviewPlan?.steps.length,
  };
}

export function budgetResult(
  status: VerificationBudget['status'],
  estimate: ReturnType<typeof estimateVerification>,
  remaining: number,
): VerificationBudget {
  const { minimumSeconds, estimatedChecks, rounds, fixedRuns, confirmationRuns, phases } = estimate;
  return {
    status,
    minimumSeconds,
    estimatedChecks,
    rounds,
    fixedRuns,
    confirmationRuns,
    phases,
    remainingSeconds: Math.max(0, rounded(remaining)),
  };
}

export function budgetReason(budget: VerificationBudget) {
  const start =
    budget.status === 'exhausted'
      ? 'Verification reached its time limit.'
      : 'Only ' + budget.remainingSeconds + ' s remain for the required verification.';
  const rounds = budget.rounds + (budget.confirmationRuns ?? 0);
  return (
    start +
    ' Allow about ' +
    budget.minimumSeconds +
    ' s for a fresh run with ' +
    rounds +
    ' comparison rounds' +
    (budget.confirmationRuns ? ' including confirmation' : '') +
    '.' +
    (budget.estimatedChecks ? ' Some check durations are estimated.' : '')
  );
}

export function secondsLeft(deadline: number) {
  return (deadline - performance.now()) / 1000;
}

export class VerificationBudgetStop extends Error {
  constructor(readonly budget: VerificationBudget) {
    super(budgetReason(budget));
  }
}

export function verificationPreflight(
  deadline: number | undefined,
  scan: CostScan,
  options: CostOptions,
  copied = false,
) {
  if (deadline === undefined) return;
  const left = secondsLeft(deadline);
  const estimate = estimateVerification(scan, options);
  const floor = estimate.optimisticSeconds - (copied ? (scan.verificationCosts?.copies ?? 0) / 2 : 0);
  if (left < floor)
    throw new VerificationBudgetStop(
      budgetResult(left <= 0 ? 'exhausted' : 'insufficient', estimate, left),
    );
}

export function verificationRunLimit(
  scan: CostScan,
  remainingSeconds: number,
  options: CostOptions,
  spent: { copies: boolean; probes: boolean },
) {
  const estimate = estimateVerification(scan, options);
  const stages = options.confirmationRuns ? 2 : 1;
  const spentSeconds =
    (spent.copies ? estimate.phases.copies / stages : 0) +
    (spent.probes ? estimate.phases.replay / stages : 0);
  const available = (remainingSeconds - estimate.reservedSeconds) / 1.15;
  return Math.max(
    minimumRounds,
    Math.min(
      100,
      Math.floor((available - estimate.setupSeconds + spentSeconds) / estimate.secondsPerRound),
    ),
  );
}
