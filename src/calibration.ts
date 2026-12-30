import { isDeepStrictEqual } from 'node:util';
import type { Timing } from './model.js';
import { loadNote, rawWins } from './meta.js';
import { labels, targetMetric } from './measurements.js';
import { distribution, interval } from './bootstrap.js';
import { ratioOf } from './tradeoffs.js';

// The chance that unchanged code wins at least `wins` of `rounds` rounds of three runs: the upper
// tail of a binomial with success chance 1/3. The same sum as the worker's, term by term.
export function winChance(rounds: number, wins: number) {
  let total = 0;
  for (let k = wins; k <= rounds; k++) {
    let term = 1;
    for (let i = 0; i < k; i++) term *= (rounds - i) / (i + 1) / 3;
    for (let i = k; i < rounds; i++) term *= 2 / 3;
    total += term;
  }
  return Math.min(total, 1);
}

// A small chance in words: "1 in 2,187".
export function odds(chance: number) {
  if (!(chance > 0)) return 'none';
  return chance >= 0.1
    ? Math.round(chance * 100) + '%'
    : '1 in ' + Math.round(1 / chance).toLocaleString('en-US');
}

// The luck allowed at one look at the rounds. The worker reports its own level; a result is only
// accepted when the two are the same number.
export const PAIRED_LEVEL = 0.0005;

const validGain = (gain: number) => Number.isFinite(gain) && gain >= 0 && gain < 1;
const positive = (value: number) => Number.isFinite(value) && value > 0;
const complete = (row: number[], runs: number) =>
  Array.isArray(row) && row.length === runs && Array.from(row).every(positive);

function median(values: number[]) {
  const sorted = values.toSorted((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid]! : sorted[mid - 1]! / 2 + sorted[mid]! / 2;
}

function validShares(row: number[] | undefined, rounds: number) {
  return (
    Array.isArray(row) &&
    row.length === rounds &&
    Array.from(row).every((x) => Number.isFinite(x) && x >= 0 && x <= 1)
  );
}

// The luck allowed in the times as measured before a count corrected for load may prove a gain.
const AGREE = 0.05;

// The worker's reading of the slope, step by step: the weighted median over every two runs of a
// round, without asking which side they are on.
export function loadSlope(times: number[][], load: number[][]) {
  const slopes: [number, number][] = [];
  for (let i = 0; i < times[0]!.length; i++)
    for (const [a, b] of [
      [0, 1],
      [0, 2],
      [1, 2],
    ] as const) {
      const step = load[a]![i]! - load[b]![i]!;
      if (Math.abs(step) > 0.01)
        slopes.push([(Math.log(times[a]![i]!) - Math.log(times[b]![i]!)) / step, Math.abs(step)]);
    }
  if (slopes.length < 9) return 0;
  slopes.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const half = slopes.reduce((sum, row) => sum + row[1], 0) / 2;
  let seen = 0;
  const middle = slopes.find((row) => (seen += row[1]) >= half);
  return Math.min(Math.max(middle?.[0] ?? 0, 0), 3);
}

// The worker's 95% interval of the speedup inside a round: the middle of the two original runs over
// the candidate, and at each end as many readings left out as a fair coin allows 1 time in 40.
export function roundInterval({ base, trial, control }: Timing['samples']) {
  const n = base.length;
  const ratios = base.map((b, i) => Math.sqrt(b * control[i]!) / trial[i]!).sort((a, b) => a - b);
  let out = 0;
  let term = 0.5 ** n;
  let tail = 0;
  while (out < Math.floor(n / 2)) {
    tail += term;
    if (tail > 0.025) break;
    term *= (n - out) / (out + 1);
    out++;
  }
  const skip = Math.max(out - 1, 0);
  return { low: ratios[skip]!, high: ratios[n - 1 - skip]! };
}

// The luck allowed at one look before rounds may say that a slowdown is inside its limit.
const WITHIN_LEVEL = 0.0125;

// What the rounds say about a slowdown of at most `limit`. A change exactly on the limit is the
// slowest of its round 1 time in 3 and the fastest 1 time in 3 once the limit is taken off.
// When the times alone do not tell, they are read again at the same load of the machine, and that
// counts only if the times as measured lean the same way.
// Only for an order of runs that was drawn for the session.
export function slowdownByRounds(samples: Timing['samples'], limit: number, load?: Timing['samples']) {
  const rounds = samples.base.length;
  const bar = 1 + limit;
  const read = ({ base, trial, control }: Timing['samples']) => {
    const past = base.filter((b, i) => trial[i]! > Math.max(b, control[i]!) * bar).length;
    const within = base.filter((b, i) => trial[i]! < Math.min(b, control[i]!) * bar).length;
    return { past, within, slower: winChance(rounds, past), same: winChance(rounds, within) };
  };
  const seen = read(samples);
  if (seen.slower <= PAIRED_LEVEL) return { status: 'regression' as const, rounds, wins: seen.past };
  if (seen.same <= WITHIN_LEVEL) return { status: 'pass' as const, rounds, wins: seen.within };
  const sides = ['base', 'trial', 'control'] as const;
  const usable = sides.every((side) => validShares(load?.[side], rounds));
  if (!load || !usable) return;
  const slope = loadSlope(
    sides.map((side) => samples[side]),
    sides.map((side) => load[side]),
  );
  if (!(slope > 0)) return;
  const rest = (side: (typeof sides)[number]) =>
    samples[side].map((time, i) => time * Math.exp(-slope * load[side][i]!));
  const even = read({ base: rest('base'), trial: rest('trial'), control: rest('control') });
  if (even.slower <= PAIRED_LEVEL && seen.slower <= AGREE)
    return { status: 'regression' as const, rounds, wins: even.past, load: true };
  if (even.same <= WITHIN_LEVEL && seen.same <= AGREE)
    return { status: 'pass' as const, rounds, wins: even.within, load: true };
  return;
}

// Count again, from the saved runs, the rounds the candidate won. A plain count: no random draw,
// so it either matches the worker exactly or the result is not trusted.
export function recountRounds(t: Timing) {
  if (!t.paired || !validGain(t.minGain) || !Array.isArray(t.samples?.base)) return;
  const { base, trial, control } = t.samples;
  const rounds = base.length;
  if (rounds < 3 || rounds > 100 || ![base, trial, control].every((row) => complete(row, rounds))) return;
  const bar = t.minGain > 0 ? 1 / (1 - t.minGain) : 1;
  const count = (won: (i: number) => boolean) => base.filter((_, i) => won(i)).length;
  let wins = rawWins(t.samples, bar);
  const load = t.paired.load;
  let agrees = true;
  let same = true;
  if (load !== undefined) {
    const shares = [load?.base, load?.trial, load?.control];
    if (!Number.isFinite(load?.slope) || !shares.every((s) => validShares(s, rounds))) return;
    const slope = loadSlope([base, trial, control], shares as number[][]);
    const atRest = (time: number, busy: number) => Math.log(time) - slope * busy;
    wins = count(
      (i) =>
        atRest(trial[i]!, load.trial[i]!) + Math.log(bar) <
        Math.min(atRest(base[i]!, load.base[i]!), atRest(control[i]!, load.control[i]!)),
    );
    agrees =
      winChance(
        rounds,
        count((i) => trial[i]! < Math.min(base[i]!, control[i]!)),
      ) <= AGREE;
    same = slope > 0 && Math.abs(load.slope - slope) <= 1e-9 && load.agrees === agrees;
  }
  const chance = winChance(rounds, wins);
  const { low, high } = roundInterval(t.samples);
  const saved = t.paired as { low?: number; high?: number };
  // Sessions saved before the interval was kept have none to compare.
  const close = (a: number | undefined, b: number) =>
    positive(b) && (a === undefined || (positive(a) && Math.abs(a - b) <= 1e-12 * b));
  const seeded = typeof t.paired.orderSeed === 'string' && /^[a-f0-9]{16}$/.test(t.paired.orderSeed);
  // The worker also asks for a measured speedup past the minimum gain before the rounds count.
  // And the count is only a test when the order of the runs was drawn afresh for the session.
  const proves =
    seeded &&
    t.paired.order === 'drawn' &&
    chance <= PAIRED_LEVEL &&
    agrees &&
    low > 1 &&
    median(base) / median(trial) > bar;
  const matches =
    seeded &&
    same &&
    close(saved.low, low) &&
    close(saved.high, high) &&
    (t.paired.order === 'drawn' || t.paired.order === 'fixed') &&
    typeof t.paired.proves === 'boolean' &&
    t.paired.rounds === rounds &&
    t.paired.wins === wins &&
    t.paired.level === PAIRED_LEVEL &&
    positive(t.paired.chance) &&
    Math.abs(t.paired.chance - chance) <= 1e-12 * chance;
  return { rounds, wins, chance, proves, matches };
}

type Estimate = {
  low: number;
  high: number;
  noise: number;
};
export type Recheck = Estimate & {
  method: 'exact-median-bootstrap';
  passesTimeThreshold: boolean;
  agrees: boolean;
  // Present when the worker counted paired rounds: the same count made again here.
  // decided is true when the rounds, and not the interval, are what keeps the change.
  paired?: {
    rounds: number;
    wins: number;
    chance: number;
    proves: boolean;
    matches: boolean;
    decided?: boolean;
  };
  resource?: Estimate & {
    metric: NonNullable<ReturnType<typeof targetMetric>>;
    passesThreshold: boolean;
    agrees: boolean;
  };
};

function estimate({ base, trial, control }: Timing['samples'], runs: number): Estimate | undefined {
  if (runs < 3 || runs > 100 || ![base, trial, control].every((row) => complete(row, runs))) return;
  const original = distribution(base);
  const ab = interval(original, distribution(trial));
  const aa = interval(original, distribution(control));
  if (!ab || !aa || ![aa.low, aa.high, ab.low, ab.high].every(Number.isFinite)) return;
  const noise = Math.max(0.005, Math.abs(1 - aa.low), Math.abs(1 - aa.high));
  return { ...ab, noise };
}

// Keep the GPU polling margin in both the PR gate and the separate optimizer recount.
export function exactInterval(t: Timing, metric: 'time' | NonNullable<ReturnType<typeof targetMetric>>) {
  const reading = metric === 'time' ? t : t.resources?.[metric];
  if (!reading?.samples || !Array.isArray(t.samples?.base)) return;
  const exact = estimate(reading.samples, t.samples.base.length);
  if (!exact) return;
  if (metric === 'gpu') {
    // Older workers did not retain the sampling window.
    const window = t.resources?.gpu?.windowMs;
    if (window == null || !Number.isFinite(window) || window <= 0) return;
    exact.low /= 1 + (2 * window) / Math.min(...reading.samples.trial);
    exact.high *= 1 + (2 * window) / Math.min(...reading.samples.base);
  }
  if ([exact.low, exact.high, 1 / exact.low, 1 / exact.high].every((v) => Number.isFinite(v) && v > 0))
    return exact;
}

// This recount is a sensitivity check on the interval thresholds. Replay,
// sensor quality, hard limits and the worker's verdict remain separate.
export function recheckTime(t: Timing): Recheck | undefined {
  if (!validGain(t.minGain) || ![t.noise, t.low].every(Number.isFinite)) return;
  const time = exactInterval(t, 'time');
  if (!time) return;
  const pass = (low: number, jitter: number) => low > Math.max(1 + jitter, 1 / (1 - t.minGain));
  const metric = targetMetric(t);
  if (metric) {
    const reading = t.resources?.[metric];
    const cap = t.maxSlowdown;
    if (
      !reading?.samples ||
      reading.low == null ||
      reading.noise == null ||
      ![reading.low, reading.noise, cap].every(Number.isFinite) ||
      cap == null ||
      cap < 0
    )
      return;
    const resource = exactInterval(t, metric);
    if (!resource) return;
    // Match the worker's resource gate. An apparently steady candidate
    // cannot establish a tight time cap if the unchanged control drifts.
    const withinCap = ({ low, noise }: Estimate) => 1 / low <= 1 + cap && (noise <= cap || low > 1 + noise);
    const passesTimeThreshold = withinCap(time);
    const workerPassesTime = withinCap(t);
    const passesThreshold = pass(resource.low, resource.noise);
    const agrees = passesThreshold === pass(reading.low, reading.noise);
    return {
      method: 'exact-median-bootstrap',
      ...time,
      passesTimeThreshold,
      resource: { metric, ...resource, passesThreshold, agrees },
      agrees: agrees && passesTimeThreshold === workerPassesTime,
    };
  }
  // A change is kept on the interval or on the rounds won. The two readings agree when they
  // reach the same answer, and the worker's round count must match the recount to the digit.
  const paired = recountRounds(t);
  const interval = pass(time.low, time.noise);
  const passesTimeThreshold = interval || (paired?.proves === true && paired.matches);
  const workerInterval = pass(t.low, t.noise);
  const worker = workerInterval || t.paired?.proves === true;
  return {
    method: 'exact-median-bootstrap',
    ...time,
    passesTimeThreshold,
    ...(paired ? { paired: { ...paired, decided: !interval && paired.proves && paired.matches } } : {}),
    agrees:
      passesTimeThreshold === worker &&
      (t.paired === undefined || paired?.matches === true) &&
      (!t.paired?.proves || (paired?.proves === true && !workerInterval)),
  };
}

// A saved "keep" and its old agreement flag can outlive the runs they describe.
// Recount on selection and apply. During verification we already have a fresh recount.
export function confirmedTiming(t: Timing, fresh?: Recheck) {
  const saved = t.recheck;
  if (
    saved !== undefined &&
    (saved?.agrees !== true ||
      saved.passesTimeThreshold === false ||
      saved.resource?.passesThreshold === false)
  )
    return false;
  // Only legacy results can lack both the exact check and an order record.
  // Never downgrade an unrecognized or truncated exact check to a legacy win.
  if (t.paired === undefined) {
    if (saved?.paired !== undefined) return false;
    if (saved?.method === undefined && t.schedule === undefined)
      return saved === undefined || Object.keys(saved).length === 1;
  }
  // Older workers did not store an exact interval above 21 rounds.
  // Preserve those saved trials while still recounting every paired win.
  const legacy = saved === undefined && t.samples?.base?.length > 21;
  const check = fresh ?? (legacy ? undefined : recheckTime(t));
  if (!isDeepStrictEqual(check, saved)) return false;
  // An exact interval describes the raw samples, not the summary we use
  // for ranking. Check both, including units, control drift and sensor floors.
  if (!validGain(t.minGain) || !ratioOf(t, 'speed') || t.noise < 0.005) return false;
  const metric = targetMetric(t);
  if (metric) {
    const reading = t.resources?.[metric];
    const bound = ratioOf(t, metric);
    const cap = t.maxSlowdown;
    return (
      t.paired === undefined &&
      (!!check || legacy) &&
      !!bound &&
      reading?.noise != null &&
      reading.noise >= 0.005 &&
      reading.ratio !== null &&
      reading.saving === 1 - reading.ratio &&
      bound.ratio > 1 / (1 - t.minGain) &&
      cap !== undefined &&
      Number.isFinite(cap) &&
      cap >= 0 &&
      1 / t.low <= 1 + cap &&
      (t.noise <= cap || t.low > 1 + t.noise)
    );
  }
  if (t.schedule !== undefined) return false;
  if (t.paired === undefined) return !!check;
  if (!t.paired) return false;
  const paired = check?.paired ?? recountRounds(t);
  if (!paired?.matches || (paired.rounds <= 21 && !check)) return false;

  const close = (x: number, y: number) => Math.abs(x - y) <= 1e-10 * Math.max(x, y);
  if (
    ![t.before, t.after, t.speedup, t.low, t.high, t.noise].every(positive) ||
    t.low > t.speedup ||
    t.high < t.speedup ||
    !close(t.before, median(t.samples.base)) ||
    !close(t.after, median(t.samples.trial)) ||
    !close(t.speedup, t.before / t.after)
  )
    return false;

  // Check both the worker's threshold and the paired record even when
  // the interval decided the win.
  const interval = t.low > Math.max(1 + t.noise, 1 / (1 - t.minGain));
  return t.paired.proves ? paired.proves && !interval && t.settled === undefined : interval;
}

export function recheckLabel(r: Recheck, timing?: Timing) {
  const range = (estimate: Estimate) => estimate.low.toFixed(3) + '–' + estimate.high.toFixed(3) + '×';
  const subject = r.resource ? 'time and resource checks' : 'timing checks';
  return (
    'Exact bootstrap · 95% time ratio ' +
    range(r) +
    (r.resource
      ? ' · ' + labels[r.resource.metric] + ' ratio (original/candidate) ' + range(r.resource)
      : '') +
    ' · ' +
    subject +
    (r.agrees ? ' agree' : ' disagree. Collect more runs before relying on this result.') +
    (r.paired?.proves && r.paired.matches
      ? (r.paired.decided
          ? ' · Rounds cleared the timing threshold · won '
          : ' · The rounds agree · won ') +
        r.paired.wins +
        ' of ' +
        r.paired.rounds +
        ', recounted' +
        (timing ? loadNote(timing) : '')
      : '')
  );
}
