import type { Options } from './model.js';

// What `noise` returns and how it reads the numbers. Nothing here runs a program: the worker
// replays the sessions (`power` op) and this file turns its answer into words.

export const noiseLimits = {
  defaultRounds: 21,
  minRounds: 8,
  maxRounds: 40,
  // Seconds. Lowers the rounds for a slow command, never below minRounds.
  defaultBudget: 90,
  // A gain counts as provable when this share of the replayed sessions kept it.
  provableShare: 0.8,
  // Above this share, a session that was given no gain at all still said "faster".
  worryShare: 0.05,
} as const;

export type NoiseRating = 'quiet' | 'usable' | 'noisy';
// `kept` is the share of replayed sessions that called the candidate faster. `byRounds` is the part of
// them kept because the candidate won enough rounds, where the interval alone could not tell.
export type NoiseRow = { gain: number; kept: number; byRounds: number; rounds: number };
// What the worker's `power` op sends back.
export type PowerAnswer = {
  sessions: number;
  wrapped: boolean;
  settings: { runs: number; maxRuns: number; minGain: number; earlyStop: boolean };
  curve: NoiseRow[];
};
export type NoiseReport = {
  command: string[];
  // How the command was chosen, so a follow-up can ask for the same one.
  selector: Pick<Options, 'argv' | 'workload' | 'script' | 'workspace' | 'noInfer'>;
  // The saved session the command was taken from, when --session was used.
  session?: string;
  rounds: number;
  requestedRounds: number;
  runs: number;
  budgetLimited: boolean;
  seconds: { median: number; min: number; p90: number; max: number };
  // Typical difference between one run and the next, as a share of the median.
  spread: number;
  // The smallest gain on the grid that most replayed sessions proved, and the rounds it took.
  // `gain` is null when none did; `rounds` is then the most a session may take.
  provable: { gain: number | null; rounds: number };
  curve: NoiseRow[];
  // Share of sessions that called the candidate faster when it was not.
  falseKeeps: number;
  rating: NoiseRating;
  advice: string[];
  wrapped: boolean;
  sessions: number;
  settings: PowerAnswer['settings'];
  // Wall seconds of every kept run, in the order taken.
  samples: number[];
};

/** Rounds to take: what was asked for, lowered when the budget cannot pay for it. */
export function planRounds(request: { rounds?: number; budget?: number }, perRun: number) {
  const { defaultRounds, minRounds, maxRounds, defaultBudget } = noiseLimits;
  const requested = Math.min(maxRounds, Math.max(minRounds, request.rounds ?? defaultRounds));
  const budget = request.budget ?? defaultBudget;
  const affordable = perRun > 0 ? Math.floor(budget / (3 * perRun)) : requested;
  const rounds = Math.max(minRounds, Math.min(requested, affordable));
  return { requested, rounds, budget, budgetLimited: rounds < requested, estimate: 3 * rounds * perRun };
}

/** The value at share `q` (0 to 1) of an ascending list, between neighbours when it falls between. */
export function quantile(sorted: number[], q: number) {
  if (!sorted.length) return NaN;
  const at = (sorted.length - 1) * q;
  const low = Math.floor(at);
  const high = Math.ceil(at);
  return sorted[low]! + (sorted[high]! - sorted[low]!) * (at - low);
}

/** How long one run takes, and how much one run differs from the next. */
export function describeRuns(times: number[]) {
  const sorted = [...times].sort((a, b) => a - b);
  const median = quantile(sorted, 0.5);
  const steps = times.slice(1).map((t, i) => Math.abs(t - times[i]!));
  const spread =
    steps.length && median > 0
      ? quantile(
          steps.sort((a, b) => a - b),
          0.5,
        ) / median
      : 0;
  return {
    seconds: { median, min: sorted[0]!, p90: quantile(sorted, 0.9), max: sorted.at(-1)! },
    spread,
  };
}

/** The smallest gain that at least `provableShare` of the sessions kept. Gain 0 is not a gain. */
export function provableGain(curve: NoiseRow[], maxRuns: number): NoiseReport['provable'] {
  const hit = curve.find((row) => row.gain > 0 && row.kept >= noiseLimits.provableShare);
  return hit ? { gain: hit.gain, rounds: hit.rounds } : { gain: null, rounds: maxRuns };
}

/** Quiet up to 5%, usable up to 15%, noisy beyond that or when nothing on the grid was proven. */
export function rate(gain: number | null): NoiseRating {
  if (gain === null) return 'noisy';
  return gain <= 0.05 + 1e-9 ? 'quiet' : gain <= 0.15 + 1e-9 ? 'usable' : 'noisy';
}

export const percent = (gain: number) => Math.round(gain * 100) + '%';
export const roundsText = (n: number) =>
  'about ' + Math.max(3, Math.round(n)) + (Math.round(n) === 1 ? ' round' : ' rounds');

type Plan = { requested: number; rounds: number; budget: number; budgetLimited: boolean; estimate: number };

/** Plain advice from the numbers. */
export function advise(
  r: Pick<NoiseReport, 'curve' | 'provable' | 'rating' | 'falseKeeps' | 'wrapped' | 'runs'>,
  plan: Plan,
) {
  const lines: string[] = [];
  const top = r.curve.at(-1)?.gain ?? 0.5;
  if (r.provable.gain === null)
    lines.push('No gain up to ' + percent(top) + ' can be proven here with the default settings.');
  else
    lines.push(
      'Gains under ' + percent(r.provable.gain) + ' cannot be proven here with the default settings.',
    );
  if (r.rating !== 'quiet')
    lines.push('Close other programs or use a quieter machine to prove smaller gains.');
  const bigger = r.curve.find(
    (row) => row.gain >= 0.2 && row.gain > (r.provable.gain ?? 0) && row.kept >= noiseLimits.provableShare,
  );
  if (bigger)
    lines.push('A gain of ' + percent(bigger.gain) + ' is proven in ' + roundsText(bigger.rounds) + '.');
  if (r.falseKeeps > noiseLimits.worryShare)
    lines.push(
      'With no real gain, ' +
        percent(r.falseKeeps) +
        ' of replayed sessions still said faster. Treat small wins with care.',
    );
  // The budget can lower the rounds, and even the fewest rounds can cost more than the budget.
  const over = plan.estimate > plan.budget * 1.2;
  if (plan.budgetLimited || over) {
    const said = plan.budgetLimited
      ? 'The ' +
        plan.budget +
        ' s budget lowered the rounds from ' +
        plan.requested +
        ' to ' +
        plan.rounds +
        '.'
      : '';
    const rest = over
      ? plan.rounds +
        ' rounds is the least that gives an answer, and takes about ' +
        Math.round(plan.estimate) +
        ' s here.'
      : 'Raise --budget for a firmer answer.';
    lines.push((said + ' ' + rest).trim());
  }
  if (r.wrapped && r.runs < 3 * noiseLimits.defaultRounds)
    lines.push(
      'Only ' +
        r.runs +
        ' runs were taken, so the replay reuses them. Use more rounds for a firmer answer.',
    );
  return lines;
}

/** Everything the view shows, from the runs taken and the worker's replay. */
export function shapeNoise(input: {
  command: string[];
  selector: NoiseReport['selector'];
  times: number[];
  power: PowerAnswer;
  plan: Plan;
  session?: string;
}): NoiseReport {
  const { times, power, plan } = input;
  const { seconds, spread } = describeRuns(times);
  const provable = provableGain(power.curve, power.settings.maxRuns);
  const rating = rate(provable.gain);
  const falseKeeps = power.curve.find((row) => row.gain === 0)?.kept ?? 0;
  const report = {
    command: input.command,
    selector: input.selector,
    ...(input.session ? { session: input.session } : {}),
    rounds: plan.rounds,
    requestedRounds: plan.requested,
    runs: times.length,
    budgetLimited: plan.budgetLimited,
    seconds,
    spread,
    provable,
    curve: power.curve,
    falseKeeps,
    rating,
    wrapped: power.wrapped,
    sessions: power.sessions,
    settings: power.settings,
    samples: times,
  };
  return { ...report, advice: advise(report, plan) };
}

/** One sentence for the summary line and for agents. */
export function noiseSummary(r: NoiseReport) {
  return (
    (r.provable.gain === null
      ? 'No gain up to ' + percent(r.curve.at(-1)?.gain ?? 0.5) + ' can be proven here'
      : 'The smallest provable gain is ' + percent(r.provable.gain)) +
    ' · ' +
    r.rating +
    ' machine for this command.'
  );
}
