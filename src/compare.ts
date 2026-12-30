import { symbolId } from './meta.js';
import { protectedSource } from './languages.js';
import type { Options, Session } from './model.js';

// A scan saves one clean run and one sampled profile. A sampled profile counts how often each
// function was on the stack, so a function's seconds are a number of samples times the time one
// sample stands for. A difference of a few samples is what sampling alone produces, whatever the
// code did. A function is named only when its count moved by more than that, with an allowance
// for the number of functions looked at, and by more than the noise the functions show among
// themselves. Everything else is counted and left unnamed.
//
// Chance of naming any function when nothing moved, over all functions looked at.
const level = 0.001;
// A function needs this many samples on both sides together to be named.
const fewest = 5;
// Samples come in bursts: one call of a function takes several samples in a row. A function's
// count therefore varies more between scans of the same code than independent samples would. On
// repeated scans of unchanged code the factor was 1.0 at the median and 2.2 at the 90th percentile
// of the functions with 10 samples or more. Naming a function is the claim that costs when it is
// wrong, so this much is always assumed. The functions of the comparison can show more, if there
// are enough of them to read it from.
const assumed = 2;
const needed = 8;
// The whole run is called slower or faster only when the clean run and the profiled run both
// moved by more than this factor, and a named function moves the same way. On a busy machine
// two single runs of the same code differ by this much now and then, and by far more at times.
const wholeRun = 1.25;
// The clean run and the profiled run are two readings of the same code. When they differ by
// more than this, one of them met a busy machine.
const apart = 0.2;
// Sessions read when looking for a partner. History shows the same order.
const recent = 50;
// Most scans added up on one side.
const most = 16;
// One sample stands for about 2.6 ms. The size is read from each scan, between these limits.
const shortest = 0.001;
const longest = 0.05;

export type Saved = Pick<Session, 'id' | 'created' | 'scan'> &
  Partial<Pick<Session, 'engine' | 'request' | 'execution'>>;
// Vault fits this. list() returns the newest session first.
export type Store = { list(): string[]; load(id?: string): Saved };
// same: the function moved less than this comparison can tell apart. That does not say it
// did not move.
export type Change = 'slower' | 'faster' | 'new' | 'gone' | 'same';
export type Moved = {
  id: string;
  // Self seconds from the profiled run. With several scans on a side: their mean.
  before: number;
  after: number;
  delta: number;
  // Seconds left after the change of the whole profiled run is taken out.
  beyond: number;
  // About how many samples the function had on each side, over all scans of that side.
  samples: [number, number];
  change: Change;
};
// With several scans on a side, session is the newest and sessions lists all of them.
type Side = { session: string; when: string; seconds: number; sessions?: string[] };
export type Comparison = {
  before: Side;
  after: Side;
  command: string[];
  // Clean run seconds. The function rows come from the slower profiled run. The verdict is
  // faster or slower only beyond what one run each can show, or beyond the spread of the
  // scans given. Otherwise it is unclear.
  total: { ratio: number; delta: number; verdict: 'faster' | 'slower' | 'unclear' };
  // Self seconds summed over all functions of the profiled run.
  profiled?: { before: number; after: number };
  evidence?: {
    // Seconds one sample stands for.
    sample: number;
    // Samples over all functions and scans of a side.
    samples: { before: number; after: number };
    // Functions with enough samples to be named. The allowance counts these.
    looked: number;
    // How many times the noise of sampling alone the functions show among themselves (at least 1).
    noise: number;
    // Functions that moved less than this comparison can tell apart.
    untold: number;
  };
  functions: Moved[];
  comparable: boolean;
  notes: string[];
  // Largest slowdown that context can explain in the later session.
  focus?: string;
  // Set when the scans used a named fast.toml workload.
  workload?: string;
};

// Command text is for display. It cannot distinguish an argument containing
// spaces from several arguments with literal quotes. Check the saved vectors
// too, including a separate profiler command when one was used.
const argvOf = (s: Saved) => s.request?.argv ?? s.execution?.argv;
const profileOf = (s: Saved) => s.request?.profileCommand ?? s.scan.profileArgv;
const sameArgs = (a: string[] = [], b: string[] = []) =>
  a.length === b.length && a.every((arg, i) => arg === b[i]);
function commandDifference(a: Saved, b: Saved) {
  if (a.scan.command !== b.scan.command) return a.scan.command + ' · ' + b.scan.command;
  if ((a.execution?.workspace ?? '') !== (b.execution?.workspace ?? '')) return 'different workspaces';
  if (a.scan.workload !== b.scan.workload) return 'different workloads';
  if (!sameArgs(argvOf(a), argvOf(b))) return 'different arguments for ' + a.scan.command;
  if (!sameArgs(profileOf(a), profileOf(b))) return 'different profile commands for ' + a.scan.command;
  // Named workloads can build different packages or features into the same executable path.
  const left = a.scan.cargoTarget;
  const right = b.scan.cargoTarget;
  if (left?.package !== right?.package || left?.manifest !== right?.manifest)
    return 'different Cargo targets for ' + a.scan.command;
  if (left?.buildHash !== right?.buildHash)
    return left?.buildHash && right?.buildHash
      ? 'different Cargo build commands'
      : 'missing Cargo build information in one session';
}
const sameCommand = (a: Saved, b: Saved) => !commandDifference(a, b);
const mode = (s: Saved) => (s.scan.quick ? 'quick ' : 'full ') + s.scan.level;
// Subtraction leaves float dust such as 0.0029000000000000002.
// Adding 0 turns a rounded -0 into 0, which JSON cannot tell apart.
const tidy = (seconds: number) => Math.round(seconds * 1e9) / 1e9 + 0;
const percent = (share: number) => (share * 100).toFixed(1) + '%';
const signed = (ratio: number) => (ratio >= 1 ? '+' : '-') + percent(Math.abs(ratio - 1));
const sum = (xs: Iterable<number>) => [...xs].reduce((x, y) => x + y, 0);
const average = (xs: number[]) => sum(xs) / xs.length;
// The typical clean time of several scans: their geometric mean.
const typical = (xs: number[]) => (xs.length === 1 ? xs[0]! : Math.exp(average(xs.map(Math.log))) || 0);

// ---- Evidence from sample counts -----------------------------------------------------------

// Tail of the standard normal: P(Z > z).
function tail(z: number): number {
  if (z < 0) return 1 - tail(-z);
  if (z < 3) {
    // Series for the error function.
    let term = z,
      total = z;
    for (let n = 1; n < 80; n++) {
      term *= -(z * z) / (2 * n);
      total += term / (2 * n + 1);
    }
    return 0.5 - total / Math.sqrt(2 * Math.PI);
  }
  // Continued fraction for the Mills ratio.
  let fraction = z;
  for (let n = 60; n >= 1; n--) fraction = z + n / fraction;
  return Math.exp(-0.5 * z * z) / Math.sqrt(2 * Math.PI) / fraction;
}
// The z with P(Z > z) = p. Abramowitz and Stegun 26.2.23, then Newton steps on the exact tail.
export function upper(p: number): number {
  if (!(p > 0)) return 38;
  if (p >= 0.5) return 0;
  const t = Math.sqrt(-2 * Math.log(p));
  let z =
    t -
    (2.515517 + 0.802853 * t + 0.010328 * t * t) /
      (1 + 1.432788 * t + 0.189269 * t * t + 0.001308 * t ** 3);
  for (let i = 0; i < 3; i++) z += (tail(z) - p) / (Math.exp(-0.5 * z * z) / Math.sqrt(2 * Math.PI));
  return z;
}

// The exact two-sided chance of a split at least as lopsided as y of m, when each sample falls
// in the second scan with chance p. Above this many samples the normal curve is exact enough.
const exact = 20000;
export function lopsided(y: number, m: number, p: number): number {
  if (m <= 0) return 1;
  if (m > exact) return Math.min(1, 2 * tail(Math.abs(y - m * p) / Math.sqrt(m * p * (1 - p))));
  const factorials = [0];
  for (let i = 1; i <= m; i++) factorials.push(factorials[i - 1]! + Math.log(i));
  const at = (k: number) =>
    factorials[m]! - factorials[k]! - factorials[m - k]! + k * Math.log(p) + (m - k) * Math.log(1 - p);
  const seen = at(y) + 1e-9;
  let total = 0;
  for (let k = 0; k <= m; k++) if (at(k) <= seen) total += Math.exp(at(k));
  return Math.min(1, total);
}

export type Verdict = { told: boolean; direction: 1 | -1 | 0; z: number };
// Can a function with a samples before and b after be told apart? growth is how much the part
// of the run that did not move grew in samples. looked is the number of functions looked at.
// noise is how many times the noise of sampling alone the functions show.
export function judge(a: number, b: number, growth: number, looked: number, noise = 1): Verdict {
  const [x, y] = [Math.round(a), Math.round(b)];
  const direction = b > a * growth ? 1 : b < a * growth ? -1 : 0;
  if (x + y < fewest || !direction) return { told: false, direction, z: 0 };
  // The chance of so lopsided a split, in units of the normal curve, with the extra noise divided out.
  const chance = lopsided(y, x + y, growth / (1 + growth));
  const z = upper(Math.max(chance, 1e-300) / 2) / Math.sqrt(Math.max(1, noise));
  return { told: z >= upper(level / (2 * Math.max(1, looked))), direction, z };
}

// ---- What a scan holds ---------------------------------------------------------------------

// Self seconds for each function ID, and their sum: the whole profiled run.
function selfTimes(s: Saved) {
  const times = new Map<string, number>();
  let whole = 0;
  for (const h of s.scan.hot) {
    if (!(h.self > 0)) continue;
    // Two closures can share a file and a name. Their time adds up under one ID.
    times.set(symbolId(h.symbol), (times.get(symbolId(h.symbol)) ?? 0) + h.self);
    whole += h.self;
  }
  return { times, whole };
}

// The single samples of one scan lie within this factor of each other. Two samples in a row weigh
// twice as much, so the next group of stacks is always further away than this.
const spread = 1.5;
// A group of stacks that weigh the same stands for single samples only if it is not much smaller
// than the biggest group. The odd fraction after a pause is a few stacks at most.
const dominance = 0.3;
const clamp = (seconds: number) => Math.min(longest, Math.max(shortest, seconds));
// What a scan offers for reading the size of a sample, lightest first: its stacks, or, when it
// saved none, the times of its functions.
function weightsOf(s: Pick<Saved, 'scan'>) {
  const stacks = (s.scan.flame ?? []).map(([, weight]) => weight).filter((w) => w > 0);
  return (stacks.length >= 2 ? stacks : s.scan.hot.map((h) => h.self).filter((w) => w > 0)).sort(
    (x, y) => x - y,
  );
}
// Seconds one sample stands for in this scan, read from its stacks. The weight of a stack is a
// whole number of samples, so the lightest big group of stacks that weigh about the same is the
// single samples. A stray fraction after a pause is alone or in a small group, and the stacks of
// many samples are heavier. A program with few distinct stacks has few single samples, so two of
// them are enough there. Undefined when no group of stacks agrees: a scan of three stacks with one
// single sample, for instance.
export function sample(s: Pick<Saved, 'scan'>): number | undefined {
  return singleWeight(weightsOf(s));
}
function singleWeight(weights: number[]): number | undefined {
  // Groups from the lightest up: each holds the weights within `spread` of its first.
  const groups: number[][] = [];
  for (let i = 0; i < weights.length;) {
    let j = i;
    while (j < weights.length && weights[j]! <= spread * weights[i]!) j++;
    groups.push(weights.slice(i, j));
    i = j;
  }
  const most = Math.max(0, ...groups.map((group) => group.length));
  const need = Math.max(weights.length >= 9 ? 3 : 2, Math.ceil(dominance * most));
  const single = groups.find((group) => group.length >= need);
  return single && clamp(single[single.length >> 1]!);
}
// The size of one sample belongs to the profiler on this machine. A scan whose stacks cannot show it
// takes, in this order: the spacing its own profiler measured, the size of the other scans, or the
// lower third of its stacks. That last one is never a stray and often a long stack, so the count is
// low and the comparison cautious. When the stacks and the profiler both speak, the larger counts:
// a sample never stands for less than the samples were apart.
function calibration(s: Pick<Saved, 'scan'>) {
  const weights = weightsOf(s);
  const read = singleWeight(weights);
  const spaced = (s.scan.interval ?? 0) > 0 ? clamp(s.scan.interval!) : undefined;
  // A scan can lend the period its stacks show, but never a shorter one
  // than the profiler measured. Sort the stacks only once per scan.
  const shown = read === undefined ? undefined : Math.max(read, spaced ?? 0);
  const fallback = clamp(weights[Math.floor(weights.length / 3)] ?? longest);
  return { shown, tick: (others?: number) => shown ?? spaced ?? others ?? fallback };
}
export function tick(s: Pick<Saved, 'scan'>, others?: number): number {
  return calibration(s).tick(others);
}

// One or more scans of one side, added up. Seconds are the mean of the scans and samples the
// sum, so that more scans give more samples.
function pool(sessions: Saved[], sizes: number[]) {
  const seconds = new Map<string, number>();
  const samples = new Map<string, number>();
  const wholes: number[] = [];
  for (const [i, s] of sessions.entries()) {
    const { times, whole } = selfTimes(s);
    const size = sizes[i]!;
    wholes.push(whole);
    for (const [id, t] of times) {
      seconds.set(id, (seconds.get(id) ?? 0) + t / sessions.length);
      samples.set(id, (samples.get(id) ?? 0) + t / size);
    }
  }
  return {
    seconds,
    samples,
    total: sum(samples.values()),
    whole: average(wholes),
    wholes,
    size: average(sizes),
  };
}

// A function that holds this share of all the samples, on both sides together, is most of the run:
// the rest is too small to say whether it moved, and the function is the yardstick for the rest.
const dominant = 2 / 3;
// The growth of the function that holds most of the samples, if there is one.
function carrier(counts: (readonly [number, number])[]) {
  const all = sum(counts.map(([u, v]) => u + v));
  const big = counts.find(([u, v]) => u + v >= dominant * all);
  return big && big[0] > 0 && big[1] > 0 ? big[1] / big[0] : undefined;
}

// How the part of the run that did not move grew, in samples. A function that can be told apart
// is left out, or it would pull the others the other way. It starts from the growth of the
// functions seen on both sides. A function seen on one side only is new or gone, and says nothing
// about how the machine moved: a large one that is gone takes the whole run down, and the
// functions that stayed would then all read as slower than the run. When every function can be
// told apart from the start, none is left to read the growth from. If one function holds most of
// the samples, the run grew because a small one did, and that big function would read as faster
// than the run: it is the yardstick instead.
function growthOf(counts: (readonly [number, number])[], whole: number, looked: number) {
  const both = counts.filter(([u, v]) => Math.round(u) > 0 && Math.round(v) > 0);
  const [before, after] = [sum(both.map(([u]) => u)), sum(both.map(([, v]) => v))];
  let growth = before > 0 && after > 0 ? after / before : whole;
  for (let pass = 0; pass < 3; pass++) {
    let [x, y] = [0, 0];
    for (const [u, v] of counts)
      if (!judge(u, v, growth, looked).told) {
        x += u;
        y += v;
      }
    if (x > 0 && y > 0) growth = y / x;
    else if (pass === 0) growth = carrier(counts) ?? growth;
  }
  return growth;
}

// Two-sided 99% Student t for 1 to 10 degrees of freedom. Beyond that the normal value is close.
const student = [63.66, 9.92, 5.84, 4.6, 4.03, 3.71, 3.5, 3.36, 3.25, 3.17];
// Did a reading move beyond what the scans allow? The floor is the stated factor. Several scans
// on a side show their own spread, and the move must beat that as well. Scans taken one after
// the other share the machine's mood, so their spread can only raise the floor.
function reading(before: number[], after: number[]): 1 | -1 | 0 {
  if ([...before, ...after].some((x) => !Number.isFinite(x) || x <= 0)) return 0;
  const [x, y] = [before.map(Math.log), after.map(Math.log)];
  const move = average(y) - average(x);
  let df = 0,
    squares = 0;
  for (const side of [x, y]) {
    df += side.length - 1;
    squares += sum(side.map((v) => (v - average(side)) ** 2));
  }
  const spread = df
    ? (student[df - 1] ?? 2.58) * Math.sqrt(squares / df) * Math.sqrt(1 / x.length + 1 / y.length)
    : 0;
  // Subtracting logarithms can put an exact 1.25 ratio a few ulps past
  // the strict floor, e.g. 2 s → 2.5 s. Allow for that rounding at either end.
  return Math.abs(move) > Math.max(Math.log(wholeRun), spread) + 1e-12 ? (move > 0 ? 1 : -1) : 0;
}

// A value moved when it differs from the other by at least the larger of two amounts: 5% of
// the larger value and a floor.
const moved = (was: number, is: number, floor: number) =>
  Math.abs(is - was) >= Math.max(0.05 * Math.max(was, is), floor);
const order = (change: Change) => (change === 'same' ? 1 : 0);

export function compareScans(before: Saved | Saved[], after: Saved | Saved[], force = false): Comparison {
  const [old, now] = [before, after].map((side) => (Array.isArray(side) ? side : [side])) as [
    Saved[],
    Saved[],
  ];
  const notes: string[] = [];
  const all = [...old, ...now];
  const odd = all.find((s) => !sameCommand(old[0]!, s));
  if (odd) {
    if (!force)
      throw new Error(
        'These sessions measured different commands · ' +
          commandDifference(old[0]!, odd) +
          '. Use --force to compare them anyway.',
      );
    notes.push('The sessions measured different commands. Compared because of --force.');
  }
  const newest = (side: Saved[]) => side.reduce((x, y) => (y.created > x.created ? y : x));
  const [lastOld, lastNow] = [newest(old), newest(now)];
  if (lastOld.created > lastNow.created)
    notes.push('The session given as BEFORE is newer than the one given as AFTER.');
  const modes = [...new Set(all.map(mode))];
  if (modes.length > 1)
    notes.push(
      'The scans used different modes (' +
        modes.join(' and ') +
        '). Function times may not be like for like.',
    );
  const engines = [...new Set(all.map((s) => s.engine ?? 'unknown'))];
  if (engines.length > 1)
    notes.push(
      'Engine versions differ (' + engines.join(' and ') + '). They may attribute time differently.',
    );
  const [cleanOld, cleanNow] = [old, now].map((side) => side.map((s) => s.scan.seconds));
  const [b, a] = [typical(cleanOld!), typical(cleanNow!)];
  const ratio = b > 0 ? a / b : 1;
  // Only the clean run and the profile contribute times. Call counts come from
  // a separate run. A failed census alone does not invalidate these readings.
  const changed = all.filter(
    ({ scan }) => scan.stdoutChecks?.baseline === false || scan.stdoutChecks?.profile === false,
  );
  const functions: Moved[] = [];
  let profiled: Comparison['profiled'];
  let evidence: Comparison['evidence'];
  let profile: ReturnType<typeof reading> = 0;
  let named = 0;
  if (changed.length)
    notes.push(
      'Output differed between runs in ' +
        changed.map((s) => s.id).join(', ') +
        '. Only the clean totals are shown. Check that the command gives a repeatable result.',
    );
  // A missing profile would count as zero in the mean of a pool.
  else if (all.some((s) => !s.scan.hot.some((h) => h.self > 0)))
    notes.push('At least one scan saved no function times. Only the totals are compared.');
  else {
    // A scan that cannot show the size of a sample takes the middle one of those that can.
    const periods = all.map(calibration);
    const shown = periods
      .map((p) => p.shown)
      .filter((size) => size !== undefined)
      .sort((x, y) => x - y);
    const others = shown[shown.length >> 1];
    const sizes = periods.map((p) => p.tick(others));
    const pOld = pool(old, sizes.slice(0, old.length));
    const pNow = pool(now, sizes.slice(old.length));
    profiled = { before: pOld.whole, after: pNow.whole };
    const profileRatio = pNow.whole / pOld.whole;
    profile = reading(pOld.wholes, pNow.wholes);
    // One percent of the run. It is the larger of the two totals, as the headline shows them.
    const floor = 0.01 * Math.max(a, b);
    const ids = [...new Set([...pOld.seconds.keys(), ...pNow.seconds.keys()])];
    const counts = ids.map((id) => [pOld.samples.get(id) ?? 0, pNow.samples.get(id) ?? 0] as const);
    const enough = counts.filter(([u, v]) => Math.round(u) + Math.round(v) >= fewest);
    const growth = growthOf(counts, pNow.total / pOld.total, enough.length);
    // The noise of the functions themselves, read from those with enough samples. The median of
    // a chi-square variable with one degree of freedom is 0.455.
    const p = growth / (1 + growth);
    const squares = enough
      .map(([u, v]) => (v - (u + v) * p) ** 2 / ((u + v) * p * (1 - p)))
      .sort((x, y) => x - y);
    const middle = (squares[(squares.length - 1) >> 1]! + squares[squares.length >> 1]!) / 2;
    // The estimate is rough with so few functions. It counts only when it is clearly above the
    // assumed noise.
    const noise =
      squares.length >= needed && middle / 0.455 > Math.max(assumed, 1 + 2 * Math.sqrt(2 / squares.length))
        ? middle / 0.455
        : assumed;
    ids.forEach((id, i) => {
      // Callers without self time are not in either map, so every ID has a reading.
      const [u, v] = counts[i]!;
      const was = pOld.seconds.get(id) ?? 0,
        is = pNow.seconds.get(id) ?? 0;
      // What the function would read if it had changed like the whole run.
      const expected = was * profileRatio;
      const { told, direction } = judge(u, v, growth, enough.length, noise);
      let change: Change = 'same';
      // The seconds must also move, in the way the samples did and beyond what the whole run's
      // change gives the function. Then only a function with samples on both sides can be
      // called slower or faster. One with none on a side is new or gone.
      if (told && moved(was, is, floor) && direction === (is > was ? 1 : -1)) {
        if (direction > 0 && Math.round(u) === 0) change = 'new';
        else if (direction < 0 && Math.round(v) === 0) change = 'gone';
        else if (moved(expected, is, floor) && is > expected === is > was)
          change = direction > 0 ? 'slower' : 'faster';
      }
      if (change !== 'same') named++;
      functions.push({
        id,
        before: was,
        after: is,
        delta: tidy(is - was),
        beyond: tidy(is - expected),
        samples: [Math.round(u), Math.round(v)],
        change,
      });
    });
    functions.sort(
      (x, y) =>
        order(x.change) - order(y.change) ||
        Math.abs(y.delta) - Math.abs(x.delta) ||
        (x.id < y.id ? -1 : 1),
    );
    evidence = {
      sample: (pOld.size + pNow.size) / 2,
      samples: { before: Math.round(pOld.total), after: Math.round(pNow.total) },
      looked: enough.length,
      noise,
      untold: functions.length - named,
    };
    const between = Math.abs(ratio / profileRatio - 1);
    if (between > apart)
      notes.push(
        'The clean runs differ by ' +
          signed(ratio) +
          ' but the profiled runs by ' +
          signed(profileRatio) +
          '. Two readings of the same code should be closer. A busy machine can cause this.',
      );
    if (evidence.untold)
      notes.push(
        evidence.untold +
          (evidence.untold === 1 ? ' function moved' : ' functions moved') +
          ' less than this comparison can tell apart.',
      );
  }
  // The whole run is called slower or faster when the clean run and the profiled run both moved
  // beyond the floor, and a named function moves the same way. The machine alone can move the
  // total by this much, and several scans in a row share its mood. A named function does not:
  // its share of the samples does not depend on how fast the machine ran.
  const clean = reading(cleanOld!, cleanNow!);
  const net = sum(functions.filter((f) => f.change !== 'same').map((f) => f.beyond));
  const supported = clean !== 0 && profile === clean && named > 0 && Math.sign(net) === clean;
  // The sum of sampled self times need not cover startup, waits or library
  // work. If the profiler recorded elapsed time, require it to corroborate
  // the total too. Older scans only have the sampled sum.
  const elapsed = (s: Saved) => s.scan.profileSeconds ?? 0;
  const measured = all.some((s) => s.scan.profileSeconds !== undefined);
  const stated = supported && (!measured || reading(old.map(elapsed), now.map(elapsed)) === clean);
  const verdict = stated ? (clean > 0 ? 'slower' : 'faster') : 'unclear';
  if (supported && !stated)
    notes.push(
      'The elapsed times recorded during profiling do not confirm the change in sampled function time. Repeat both scans before drawing a conclusion about the total.',
    );
  else if (!stated && Math.abs(ratio - 1) >= 0.05)
    notes.push(
      'The total moved ' +
        signed(ratio) +
        (profiled && !named ? ' but no function moved by more than its samples allow' : '') +
        '. That is not called faster or slower: the machine alone can move one clean run that much' +
        (named ? ', and the named functions do not account for it.' : '.') +
        // One scan each shows little. Scans added up give more samples, and a function that really
        // moved then shows beyond sampling.
        (profiled && !named && old.length + now.length === 2
          ? ' To see more, scan each side two more times and add the scans up: compare BEFORE1,BEFORE2,BEFORE3 AFTER1,AFTER2,AFTER3.'
          : ''),
    );
  notes.push(
    (old.length + now.length > 2
      ? old.length + ' scans before and ' + now.length + ' after are added up. They are still not a proof.'
      : 'One scan each is not a proof.') + ' Use guard for a verified comparison.',
  );
  // context accepts one known, unprotected function. Skip the others.
  const focus = functions
    .filter(({ change }) => change === 'slower' || change === 'new')
    .find(({ id }) => {
      const rows = lastNow.scan.hot.filter((h) => symbolId(h.symbol) === id);
      return rows.length === 1 && rows[0]!.known && !protectedSource(rows[0]!.symbol.file);
    })?.id;
  const argv = argvOf(lastNow);
  const side = (sessions: Saved[], last: Saved, seconds: number): Side => ({
    session: last.id,
    when: last.created,
    seconds,
    ...(sessions.length > 1 ? { sessions: sessions.map((s) => s.id) } : {}),
  });
  return {
    before: side(old, lastOld, b),
    after: side(now, lastNow, a),
    command: argv ?? lastNow.scan.command.split(/\s+/),
    total: { ratio, delta: tidy(a - b), verdict },
    ...(profiled ? { profiled } : {}),
    ...(evidence ? { evidence } : {}),
    functions: functions.slice(0, 15),
    comparable: !odd && modes.length === 1 && !changed.length,
    notes,
    ...(focus ? { focus } : {}),
    ...(!argv && lastNow.scan.workload !== 'adhoc' ? { workload: lastNow.scan.workload } : {}),
  };
}

// ---- Choosing the sessions -----------------------------------------------------------------

const list = (ids: string | undefined) => [...new Set(ids?.split(',').filter(Boolean))];

function opener(store: Store) {
  return (id: string) => {
    try {
      return store.load(id);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
      throw new Error('No session ' + id + ' in this project.');
    }
  };
}
// The newest sessions, read one by one. An unreadable session must not hide the readable ones.
function reader(store: Store) {
  const ids = store.list().slice(0, recent);
  const seen = new Map<string, Saved | undefined>();
  const peek = (id: string) => {
    if (!seen.has(id)) {
      try {
        seen.set(id, store.load(id));
      } catch {
        seen.set(id, undefined);
      }
    }
    return seen.get(id);
  };
  return { ids, peek };
}

export function pickSessions(store: Store, o: Pick<Options, 'before' | 'after' | 'force'>) {
  const notes: string[] = [];
  const open = opener(store);
  if (o.before && o.after) {
    if (o.before === o.after)
      throw new Error(
        'BEFORE and AFTER are both ' + o.before + '. Choose two different sessions to compare.',
      );
    return { before: open(o.before), after: open(o.after), notes };
  }
  const { ids, peek } = reader(store);
  const fits = (a: Saved, b: Saved) => !!o.force || sameCommand(a, b);
  const given = o.before ?? o.after;
  if (given) {
    const one = open(given);
    for (const id of ids) {
      const other = id === given ? undefined : peek(id);
      if (!other || !fits(one, other)) continue;
      // With one ID the order follows the clock. The older scan is BEFORE.
      const [before, after] = one.created <= other.created ? [one, other] : [other, one];
      return { before, after, notes };
    }
    throw new Error(
      'No session to compare with ' +
        given +
        '. No other saved scan measured ' +
        one.scan.command +
        '. Scan it again, or give a second ID with --force.',
    );
  }
  if (ids.length < 2)
    throw new Error(
      ids.length
        ? 'No session to compare with. Only one scan is saved for this project. Scan the same command again first.'
        : 'No session yet. Compare needs two saved scans of the same command. Run fast scan -- <command> twice.',
    );
  let skipped = 0;
  for (const [i, id] of ids.entries()) {
    const after = peek(id);
    if (!after) continue;
    for (const older of ids.slice(i + 1)) {
      const before = peek(older);
      if (!before || !fits(before, after)) continue;
      if (skipped)
        notes.push(
          'Skipped ' +
            skipped +
            ' newer ' +
            (skipped === 1 ? 'session' : 'sessions') +
            ' of other commands.',
        );
      return { before, after, notes };
    }
    skipped++;
  }
  throw new Error(
    'No two saved scans measured the same command. Give two session IDs with --force to compare different commands. fast history lists IDs.',
  );
}

export function compareSessions(store: Store, o: Options): Comparison {
  for (const key of Object.keys(o))
    if (!['before', 'after', 'force'].includes(key))
      throw new Error('Use compare with up to two session IDs and --force. It reads saved scans only.');
  // IDs separated by commas name several scans of one side. They are added up.
  const [early, late] = [list(o.before), list(o.after)];
  if (early.length < 2 && late.length < 2) {
    const { before, after, notes } = pickSessions(store, {
      before: early[0],
      after: late[0],
      force: o.force,
    });
    const result = compareScans(before, after, o.force);
    return { ...result, notes: [...notes, ...result.notes] };
  }
  if (early.length > most || late.length > most)
    throw new Error('Add up at most ' + most + ' scans on one side.');
  const twice = early.find((id) => late.includes(id));
  if (twice)
    throw new Error(
      'Session ' + twice + ' is on both sides. Give each session to BEFORE or to AFTER, not both.',
    );
  const open = opener(store);
  if (early.length && late.length) return compareScans(early.map(open), late.map(open), o.force);
  // One side is given. The other is the newest other scan of the same command.
  const given = (early.length ? early : late).map(open);
  const { ids, peek } = reader(store);
  const other = ids
    .filter((id) => !given.some((s) => s.id === id))
    .map(peek)
    .find((s) => s && (o.force || sameCommand(given[0]!, s)));
  if (!other)
    throw new Error(
      'No session to compare with ' +
        given.map((s) => s.id).join(',') +
        '. No other saved scan measured ' +
        given[0]!.scan.command +
        '. Scan it again, or give a second ID with --force.',
    );
  const first = given.reduce((x, y) => (y.created > x.created ? y : x)).created <= other.created;
  return first ? compareScans(given, [other], o.force) : compareScans([other], given, o.force);
}

// One line for the summary and the terminal headline.
export function headline(c: Comparison) {
  const text = (s: number) => (s >= 1 ? s.toFixed(2) + ' s' : (s * 1000).toFixed(1) + ' ms');
  const share = Math.abs(c.total.ratio - 1);
  return (
    'Total ' +
    text(c.before.seconds) +
    ' → ' +
    text(c.after.seconds) +
    ' · ' +
    (share < 0.0005
      ? 'no change'
      : c.total.verdict === 'unclear'
        ? signed(c.total.ratio) + ', cannot tell'
        : percent(share) + (c.total.ratio > 1 ? ' slower' : ' faster'))
  );
}
