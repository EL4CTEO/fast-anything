import type { Options, Scan } from './model.js';
import { symbolId } from './meta.js';
import { sample as sampleSize } from './compare.js';

export type Growth = { exponent: number; low: number; high: number; label: string };
export type ScaleReport = {
  sizes: number[];
  command: string[];
  program: {
    seconds: number[];
    // False when the time did not rise with n beyond the variation between runs.
    rises: boolean;
    // The clean times of every size that was run more than once. The fit uses the faster one.
    repeats?: { size: number; seconds: number[] }[];
  } & Growth;
  functions: ({
    id: string;
    seconds: number[];
    share: number[];
    // The one function the closing sentence names. It is always the first row.
    headline?: 'faster' | 'carries';
    // Only for a function that is clearly steeper than the whole run. The range carries both ranges through.
    projected?: { size: number; share: number; low: number; high: number };
  } & Growth)[];
  unfitted: string[];
  warnings: string[];
};

const marker = '{n}';
const listed = 12;
// Run-to-run noise of one time, as a fraction. A busy PC is rarely quieter than this.
const noise = 0.1;
// A function's time is a count of samples. They are 1 to 3 ms apart on a busy PC, so a function
// seen in a few of them is mostly luck. The count adds its own variance: 1 / samples. This is the
// least one sample stands for. A scan whose own samples are further apart is read at its own size.
const tick = 0.0025;
// A profile that says how far apart its samples were is read at that spacing, down to this. Scale
// asks for a denser profile than a scan (about 0.5 ms), so a short run still gives enough samples.
const finest = 0.0002;
// A function seen in fewer samples than this at the smallest size is too thin to place on a line.
// A count of 2 is off by half. A count of 10 is right to about a third.
const enough = 10;
// The range is the exponent plus or minus this many standard errors.
const reach = 2;
// A label holds when the whole range sits inside its band, give or take this much.
const slack = 0.25;
// A function is steep when even the low end of its range is above the linear band.
const steepFrom = 1.15;
// A range wider than this says nothing about which class the function is in.
const widest = 1;
// A function needs this many samples at three sizes, the largest among them, to be named.
const sampled = 4;
// The largest run must beat the smallest by more than this (a factor of 1.5), and by more than
// 1.5 times the gap between two runs of the same size, or the time did not rise with n. The gap is
// the smaller of the two: a cold first run opens a wide gap at one size, but it is dropped, and
// the other size shows how much the machine varies once warm.
const smallestRise = Math.log(1.5);
// A larger size that is this much faster than a smaller one is out of order (a factor of 1.28).
const smallestInversion = Math.log(1.28);
// Two runs of one size that differ by more than this (a factor of 1.35) are reported.
const smallestGap = Math.log(1.35);

export const withSize = (argv: string[], size: number) =>
  argv.map((part) => part.replaceAll(marker, String(size)));

// PowerShell turns an unquoted {n} into a script block. A native command then receives these
// arguments in its place: -encodedCommand, the block as base64, -inputFormat and -outputFormat,
// each with text or xml (xml when the output goes through a pipe).
function scriptBlock(argv: string[]) {
  return argv.findIndex(
    (part, i) =>
      /^-encodedCommand$/i.test(part) &&
      /^[A-Za-z0-9+/]+={0,2}$/.test(argv[i + 1] ?? '') &&
      /^-inputFormat$/i.test(argv[i + 2] ?? '') &&
      /^(xml|text)$/.test(argv[i + 3] ?? '') &&
      /^-outputFormat$/i.test(argv[i + 4] ?? '') &&
      /^(xml|text)$/.test(argv[i + 5] ?? ''),
  );
}

// Refuse a request that cannot give a fit before any project code runs.
export function scaleRequest(o: Options) {
  const argv = o.argv ?? [];
  if (!argv.length)
    throw new Error(
      'Add the command after -- and write "{n}" where the input size goes, e.g. scale --sizes 2000,4000,8000 -- node bench.mjs "{n}".',
    );
  if (scriptBlock(argv) >= 0)
    throw new Error(
      'PowerShell turned {n} into a script block, so the command received -encodedCommand instead of the size. In PowerShell write \'{n}\' in quotes (or the whole argument, e.g. "--rows={n}"): scale --sizes 2000,4000,8000 -- node bench.mjs "{n}".',
    );
  if (!argv.some((part) => part.includes(marker)))
    throw new Error(
      'Write {n} in the command where the input size goes, e.g. scale --sizes 2000,4000,8000 -- node bench.mjs "{n}".',
    );
  const given = o.sizes ?? [];
  if (given.some((n) => !Number.isSafeInteger(n) || n < 1))
    throw new Error('Use positive whole numbers for --sizes, e.g. 2000,4000,8000.');
  const sizes = [...new Set(given)].sort((a, b) => a - b);
  if (sizes.length < 3)
    throw new Error('Give at least 3 different sizes with --sizes, e.g. 2000,4000,8000.');
  if (sizes.length > 8) throw new Error('Give at most 8 sizes with --sizes.');
  if (sizes.at(-1)! < sizes[0]! * 4)
    throw new Error(
      'Spread the --sizes further apart. The largest must be at least 4 times the smallest, e.g. 2000,4000,8000.',
    );
  return { argv, sizes };
}

// The one rule for labels. The middle exponent picks the band, as in docs/scale.md. The label is
// kept only when the whole range sits inside that band, give or take a little. Otherwise the data
// cannot tell, and the answer is "unclear".
const bands: [from: number, label: string][] = [
  [-Infinity, 'flat'],
  [0.3, 'sublinear'],
  [0.85, 'linear'],
  [1.15, 'between linear and quadratic'],
  [1.8, 'quadratic'],
  [2.2, 'between quadratic and cubic'],
  [2.6, 'cubic or worse'],
];
const eps = 1e-9;
export function growthLabel(k: number, low: number, high: number) {
  // A band holds its lower edge: "0.85 up to 1.15" is linear at 0.85 and not at 1.15.
  const at = bands.findLastIndex(([from]) => k >= from - eps);
  const [from, label] = bands[at]!;
  const to = bands[at + 1]?.[0] ?? Infinity;
  return low >= from - slack - eps && high <= to + slack + eps ? label : 'unclear';
}
export const steep = (label: string) =>
  ['quadratic', 'between quadratic and cubic', 'cubic or worse'].includes(label);

const median = (values: number[]) => {
  const sorted = [...values].sort((a, b) => a - b);
  const half = sorted.length >> 1;
  return sorted.length % 2 ? sorted[half]! : (sorted[half - 1]! + sorted[half]!) / 2;
};

// Fit seconds = a * n^k on log-log axes. The exponent is the median of the slopes between every
// two sizes (Theil–Sen), so one bent point cannot move it far. The range is that exponent plus or
// minus two standard errors. Each point has a variance: the run-to-run noise, plus 1 / samples when
// `sample` (the seconds one sample stands for) is given, because a function is timed by counting
// samples. Points that sit far from the line widen the range. A size with no measured time is left
// out, and fewer than 3 sizes leave no fit. `sample` is one number for all sizes, or one for each.
export function fit(sizes: number[], seconds: number[], sample: number | number[] = 0): Growth | undefined {
  const points = sizes.flatMap((n, i) =>
    seconds[i]! > 0
      ? [
          {
            x: Math.log(n),
            y: Math.log(seconds[i]!),
            v: noise ** 2 + (typeof sample === 'number' ? sample : sample[i]!) / seconds[i]!,
          },
        ]
      : [],
  );
  if (points.length < 3) return;
  const slopes: number[] = [];
  for (const [i, a] of points.entries())
    for (const b of points.slice(i + 1)) slopes.push((b.y - a.y) / (b.x - a.x));
  const exponent = median(slopes);
  const base = median(points.map((p) => p.y - exponent * p.x));
  const weight = points.map((p) => 1 / p.v);
  const total = weight.reduce((a, b) => a + b, 0);
  const mean = points.reduce((sum, p, i) => sum + weight[i]! * p.x, 0) / total;
  const spread = points.reduce((sum, p, i) => sum + weight[i]! * (p.x - mean) ** 2, 0);
  const misfit = points.reduce((sum, p, i) => sum + weight[i]! * (p.y - base - exponent * p.x) ** 2, 0);
  // The noise above is an assumption. How far the points really sit from the line can only widen it.
  const widen = Math.sqrt(Math.max(1, misfit / (points.length - 2)));
  const margin = (reach * widen) / Math.sqrt(spread);
  const low = exponent - margin,
    high = exponent + margin;
  return { exponent, low, high, label: growthLabel(exponent, low, high) };
}

const round = (value: number, digits = 3) => Number(value.toFixed(digits));
const rounded = (g: Growth): Growth => ({
  exponent: round(g.exponent),
  low: round(g.low),
  high: round(g.high),
  label: g.label,
});
// A function with no name of its own is shown with its file, or three of them look like one.
const generic = /^(<module>|\(module\)|\(anonymous\)|<lambda>)$/;
export function shortName(id: string) {
  const at = id.lastIndexOf('::');
  const name = id.slice(at + 2);
  return generic.test(name) ? id.slice(0, at).split('/').at(-1) + '::' + name : name;
}
const clock = (value: number) =>
  value >= 1 ? value.toFixed(2) + ' s' : (value * 1000).toFixed(value >= 0.01 ? 0 : 1) + ' ms';
// About how many samples a time is, as words.
const samples = (seconds: number, sample: number) => {
  const n = Math.round(seconds / sample);
  if (n === 0) return seconds > 0 ? 'less than 1 sample' : 'no samples';
  return n === 1 ? 'about 1 sample' : 'about ' + n + ' samples';
};
const list = (values: (string | number)[]) =>
  values.length > 1 ? values.slice(0, -1).join(', ') + ' and ' + values.at(-1) : String(values[0]);

type Run = { all: Scan[]; best: Scan; repeat?: Scan };
type Row = {
  seconds: number[];
  share: number[];
  effectiveInterval: number[];
  absent: number[];
};

// Pool only calibrated profiles. An unreadable profile gives no second measurement.
const usable = (s: Scan) =>
  s.stdoutChecks?.baseline !== false &&
  s.stdoutChecks?.profile !== false &&
  (s.interval ?? 0) > 0 &&
  (s.profileSeconds ?? 0) > 0;

// What one profile charges to each project function: its own time and the time of what it called
// outside the project (built-ins, the runtime, libraries), up to the next project function. The
// work a function hands to Array.prototype.sort or to a library grows with that function's input,
// and no other row would show it. A profile without that reading gives the function's own time.
function charges(scan: Scan) {
  // When all project time sits in built-ins, no row has a positive self share.
  // Older scans only give the denominator indirectly through unsaturated shares.
  const known = scan.hot.find((h) => h.self > 0 && h.share > 0 && h.share < 1);
  const whole = scan.profileSeconds ?? (known ? known.self / known.share : 0);
  const totals = new Map<string, { seconds: number; share: number }>();
  for (const h of scan.hot) {
    // Two functions can share a name in one file. Combine them before comparing repeats.
    const id = symbolId(h.symbol);
    const row = totals.get(id) ?? { seconds: 0, share: 0 };
    const seconds = Math.max(h.self, h.charged ?? 0);
    row.seconds += seconds;
    row.share += seconds > h.self && whole > 0 ? Math.min(1, seconds / whole) : h.share;
    totals.set(id, row);
  }
  return totals;
}

// Average function times at each repeated size. Their shares use the combined profiled wall time.
function profileRows(runs: Run[], sample: number[]) {
  const rows = new Map<string, Row>();
  for (const [i, { best, repeat }] of runs.entries()) {
    const first = charges(best);
    const second = repeat && charges(repeat);
    for (const id of new Set([...first.keys(), ...(second?.keys() ?? [])])) {
      let row = rows.get(id);
      if (!row) {
        row = {
          seconds: sample.map(() => 0),
          share: sample.map(() => 0),
          effectiveInterval: [...sample],
          absent: [],
        };
        rows.set(id, row);
      }
      const a = first.get(id)?.seconds ?? 0;
      if (!repeat) {
        row.seconds[i] = a;
        row.share[i] = first.get(id)!.share;
        continue;
      }
      const b = second!.get(id)?.seconds ?? 0;
      if (a + b <= 0) continue;
      row.seconds[i] = (a + b) / 2;
      row.share[i] = (a + b) / (best.profileSeconds! + repeat.profileSeconds!);
      // fit divides this term by the mean and adds its 10% noise floor.
      // Keep at least the observed relative variance of the mean, ((a-b)/(a+b))².
      row.effectiveInterval[i] = Math.max(sample[i]!, (a - b) ** 2 / (2 * (a + b)));
      // The coarser period limits precision of the mean. Only the profile
      // that saw the function tells us how many samples it actually had.
      if (a === 0 || b === 0) {
        const observed = a > 0 ? best : repeat;
        if (a + b >= enough * Math.max(finest, observed.interval!)) row.absent.push(i);
      }
    }
  }
  return rows;
}

// Every size times one round factor, large enough for a function to take `need` seconds at the
// smallest size if it keeps growing like n^k from the first size where it was seen. The spacing
// between the sizes stays as the person chose it. Undefined when no reasonable factor gets there.
const factors = [1.5, 2, 3, 4, 5, 6, 8, 10, 15, 20, 30, 50];
function raised(sizes: number[], seconds: number[], need: number, k: number) {
  const seen = seconds.findIndex((value) => value > 0);
  if (seen < 0) return;
  const reach = sizes[seen]! * (need / seconds[seen]!) ** (1 / Math.min(3, Math.max(1, k)));
  // A little more than the bare factor, or a slightly lower exponent leaves it thin again.
  const factor = factors.find((f) => f >= (1.1 * reach) / sizes[0]!);
  return factor === undefined ? undefined : { factor, sizes: sizes.map((n) => Math.round(n * factor)) };
}
const about = (seconds: number) =>
  seconds >= 10
    ? seconds.toFixed(0) + ' s'
    : seconds >= 1
      ? seconds.toFixed(1).replace(/\.0$/, '') + ' s'
      : (seconds * 1000).toFixed(seconds >= 0.01 ? 0 : 1).replace(/\.0$/, '') + ' ms';

// What the time of one function could be at ten times the largest size, if the whole run
// keeps the other exponent. share is the function's own share now.
const projection = (share: number, mine: number, rest: number) => {
  const a = share * 10 ** mine,
    b = (1 - share) * 10 ** rest;
  return a / (a + b);
};

// The saved session and the clean growth curve must agree, including on ties.
export const fasterScan = (a: Scan, b: Scan) => (b.seconds < a.seconds ? b : a);

export function scaleReport(
  sizes: number[],
  command: string[],
  scans: Scan[],
  // A second run of some sizes, taken after the first pass, to see how much two runs differ.
  again: { size: number; scan: Scan }[] = [],
): ScaleReport {
  const largest = sizes.at(-1)!;
  // Keep the faster clean time. Profiling runs separately, so a fast clean run says
  // nothing about the profile that followed it. Use both profiles when possible.
  const runs: Run[] = sizes.map((n, i) => {
    const all = [scans[i]!, ...again.filter((a) => a.size === n).map((a) => a.scan)];
    const best = all.reduce(fasterScan);
    const repeat = all.length === 2 && all.every(usable) ? all.find((s) => s !== best) : undefined;
    return { all, best, repeat };
  });
  const wall = runs.map((run) => run.best.seconds);
  // Seconds one sample stands for at each size. A profile that measured how far apart its samples
  // were says so. Otherwise it is read from the stacks of the profile, and a profile that cannot
  // show it (no stacks, or none that agree) takes the middle of the others. A reading from the
  // stacks is never taken as less than the least assumed above.
  // Repeats can share JIT and machine effects. Keep the coarser period and
  // the precision of only one profile even where two measurements agree.
  const spaced = runs.map(({ best, repeat }) => {
    const interval = Math.max(best.interval ?? 0, repeat?.interval ?? 0);
    return interval > 0 ? Math.max(finest, interval) : 0;
  });
  const shown = runs.map((run, i) =>
    !spaced[i] && run.best.flame && run.best.flame.length >= 2 ? sampleSize({ scan: run.best }) : undefined,
  );
  const seen = shown.filter((size) => size !== undefined);
  const others = seen.length ? median(seen) : tick;
  const sample = shown.map((size, i) => spaced[i] || Math.max(tick, size ?? others));
  const program = fit(sizes, wall);
  if (!program) throw new Error('The command reported no elapsed time. Check that it runs at every size.');
  const repeated = runs.flatMap((run, i) =>
    run.all.length > 1
      ? [
          {
            size: sizes[i]!,
            seconds: run.all.map((scan) => scan.seconds),
            gap: Math.log(
              Math.max(...run.all.map((s) => s.seconds)) / Math.min(...run.all.map((s) => s.seconds)),
            ),
          },
        ]
      : [],
  );
  const gap = repeated.length ? Math.min(...repeated.map((r) => r.gap)) : 0;
  const rises = Math.log(wall.at(-1)! / wall[0]!) > Math.max(smallestRise, 1.5 * gap);

  // A changed result can mean a different code path. Keep the clean times, but do not
  // fit across incompatible profiles or treat those missing measurements as zeroes.
  const unstable = sizes.filter((_, i) => runs[i]!.best.stdoutChecks?.baseline === false);
  const changed = sizes.filter((_, i) => runs[i]!.best.stdoutChecks?.profile === false);
  // A profiling-only mismatch leaves the clean fit intact. A mismatch
  // between the clean runs undermines even the whole-program label.
  if (unstable.length) program.label = 'unclear';
  const mismatch =
    [
      unstable.length &&
        'Output changed between baseline runs at n = ' +
          list(unstable) +
          '. Check that the command gives a repeatable result before interpreting its growth.',
      changed.length &&
        'Output changed during profiling at n = ' +
          list(changed) +
          '. Only clean timings are shown. Check that the command gives the same result with and without profiling.',
    ]
      .filter(Boolean)
      .join(' ') || undefined;
  const rows = profileRows(mismatch ? [] : runs, sample);
  type Fitted = ScaleReport['functions'][number] & { weight: number; named: boolean };
  const fitted: Fitted[] = [];
  const small: { id: string; most: number }[] = [];
  const ahead = 10 * largest;
  // A function with no time at a size where it had to show. Next to a larger size where it took
  // time, even growth as steep as n^4 leaves `enough` samples there. Next to a smaller size, a
  // function that grows takes at least as long. Sampling does not lose that many, so the command
  // did other work at that size, and a line through the sizes that are left would be a claim
  // about a function that does not follow one.
  const missing = (row: Row) =>
    sizes.filter((n, j) => {
      if (row.seconds[j]! > 0) return row.absent.includes(j);
      const need = enough * sample[j]!;
      const below = row.seconds.findLastIndex((value, i) => i < j && value > 0);
      const above = row.seconds.findIndex((value, i) => i > j && value > 0);
      return (
        (below >= 0 && row.seconds[below]! >= need) ||
        (above >= 0 && row.seconds[above]! * (n / sizes[above]!) ** 4 >= need)
      );
    });
  const apart: { id: string; sizes: number[]; repeated: boolean }[] = [];
  for (const [id, row] of rows) {
    const gone = missing(row);
    if (gone.length) apart.push({ id, sizes: gone, repeated: row.absent.length > 0 });
    const growth = fit(sizes, row.seconds, row.effectiveInterval);
    if (!growth) {
      const most = Math.max(...row.seconds);
      if (most > 0 && !gone.length) small.push({ id, most });
      continue;
    }
    if (gone.length) growth.label = 'unclear';
    const last = row.seconds.findLastIndex((value) => value > 0);
    // Seen often enough, and at the largest size, to be named. A range that is not narrow says
    // nothing. Steep means the low end of the range is above the linear band.
    const named =
      row.seconds.filter((value, i) => value >= sampled * row.effectiveInterval[i]!).length >= 3 &&
      row.seconds.at(-1)! >= sampled * row.effectiveInterval.at(-1)! &&
      !gone.length &&
      growth.high - growth.low <= widest &&
      growth.low > steepFrom;
    fitted.push({
      id,
      seconds: row.seconds.map((value) => round(value, 6)),
      share: row.share.map((value) => round(Math.min(1, value), 4)),
      ...rounded(growth),
      named,
      // What it could cost at ten times the largest size, taking the low end of its range, so a
      // function with a wide range does not outrank one that is known.
      weight: row.seconds[last]! * (ahead / sizes[last]!) ** Math.max(0, growth.low),
    });
  }
  // Only a function whose whole range is above the whole run's range is "faster than the whole run".
  // Compare both endpoints at the precision of the returned fit. Rounding just
  // one of two overlapping bounds can reverse their order.
  const programHigh = round(program.high);
  const clear = (f: Fitted) => f.named && f.low > programHigh;
  const now = (f: Fitted) => Math.min(1, f.share.at(-1)!);
  for (const f of fitted)
    if (clear(f) && now(f) > 0)
      f.projected = {
        size: ahead,
        share: round(projection(now(f), f.exponent, program.exponent), 4),
        low: round(projection(now(f), f.low, program.high), 4),
        high: round(projection(now(f), f.high, program.low), 4),
      };
  // Rank by evidence, not by the biggest exponent. A function that is steep, well sampled and
  // heavy comes first. It is named only when it passes. The rest follow by what they would cost.
  const best = rises ? fitted.filter((f) => f.named).sort((a, b) => b.weight - a.weight)[0] : undefined;
  if (best) best.headline = clear(best) ? 'faster' : 'carries';
  const functions = rises
    ? fitted
        .sort((a, b) => Number(b === best) - Number(a === best) || b.weight - a.weight)
        .slice(0, listed)
        .map(({ weight: _, named: __, ...row }) => row)
    : [];
  small.sort((a, b) => b.most - a.most);

  const warnings: string[] = [];
  const first = sizes[0]!;
  // What the profile put inside project functions at each size. The rest is start-up,
  // libraries and waiting. That part does not grow with n, so it pulls the whole-run exponent down.
  const inside = sizes.map((_, i) => {
    let sum = 0;
    for (const row of rows.values()) sum += row.share[i]!;
    return Math.min(1, sum);
  });
  // A profile without sampled times can still list candidate functions. That is not a measurement.
  const measured = [...rows.values()].some((row) => row.seconds.some((value) => value > 0));
  if (wall[0]! < 0.05)
    warnings.push(
      'The smallest size ran in ' +
        (wall[0]! * 1000).toFixed(0) +
        ' ms. Start-up time dominates there and bends the fit. Use larger sizes: the smallest run should take at least 0.2 s.',
    );
  else if (measured && inside[0]! < 0.5) {
    const hollow = sizes.flatMap((n, i) => (inside[i]! < 0.5 ? [{ n, share: inside[i]! }] : []));
    const part = (share: number) => (share < 0.0005 ? 'under 0.1%' : percent(share));
    // Larger sizes help when the project's part grows with n. When it is next to nothing at every
    // size, the command waits or works outside the project, and no size changes that.
    const nowhere = hollow.length === sizes.length && inside.every((share) => share < 0.1);
    warnings.push(
      nowhere
        ? 'At every size less than 10% of the profiled time was inside project functions (' +
            part(inside.at(-1)!) +
            ' at n = ' +
            largest +
            '). The command waits, or spends its time in start-up or outside the project, so the functions say little about how the run grows.'
        : 'At n = ' +
            first +
            ' only ' +
            part(inside[0]!) +
            ' of the profiled time was inside project functions' +
            (hollow.length > 1
              ? ' (' +
                hollow
                  .slice(1)
                  .map((h) => 'n = ' + h.n + ': ' + part(h.share))
                  .join(', ') +
                ')'
              : '') +
            '. The rest is start-up or libraries. It pulls the whole-run exponent down. Drop ' +
            (hollow.length > 1 ? 'those sizes' : 'this size') +
            ' or raise ' +
            (hollow.length > 1 ? 'them' : 'it') +
            '.',
    );
  }
  // A larger size that ran faster than a smaller one: start-up or a cold cache, not growth.
  const cutoff = Math.max(smallestInversion, 1.5 * gap);
  const inverted = sizes.flatMap((n, i) => {
    const later = Math.min(...wall.slice(i + 1));
    return rises && wall[i]! > 0 && Math.log(wall[i]! / later) > cutoff ? [{ n, i, later }] : [];
  });
  if (inverted.length) {
    const worst = inverted.reduce((a, b) => (b.later / wall[b.i]! < a.later / wall[a.i]! ? b : a));
    const j = wall.findIndex((value, at) => at > worst.i && value === worst.later);
    warnings.push(
      'The run took longer at n = ' +
        worst.n +
        ' (' +
        clock(wall[worst.i]!) +
        ') than at n = ' +
        sizes[j]! +
        ' (' +
        clock(worst.later) +
        '). Start-up or a cold cache probably dominates the smaller sizes. Drop n = ' +
        list(inverted.map((x) => x.n)) +
        ' or raise ' +
        (inverted.length > 1 ? 'them' : 'it') +
        ' until the run takes at least 0.2 s.',
    );
  }
  for (const r of repeated)
    if (r.gap > smallestGap)
      warnings.push(
        'Two runs of n = ' +
          r.size +
          ' took ' +
          r.seconds.map(clock).join(' and ') +
          '. The faster one is used. Runs that differ this much make every range less certain. Close other programs or raise the sizes.',
      );
  if (sizes.length === 3)
    warnings.push('Three sizes give a rough label. Add one or two sizes for a steadier one.');
  if (sizes.some((n, i) => i > 0 && n < 2 * sizes[i - 1]!))
    warnings.push(
      'Some sizes are less than twice the one before. Sizes this close make the slopes noisy. Double each size.',
    );
  // A function seen in a few samples at the smallest size cannot be placed on a line: its time is
  // a count, and a count of 2 is off by half. When its range also reaches past linear and the label
  // is unclear, the data cannot tell. Say how much time it needs at the smallest size. A function
  // that is also thin at the largest size is just small, and a larger start would not change that.
  const few = functions.filter(
    (f) =>
      f.label === 'unclear' &&
      f.high > steepFrom &&
      !apart.some((row) => row.id === f.id) &&
      f.seconds[0]! < enough * sample[0]! &&
      f.seconds.at(-1)! >= enough * sample.at(-1)!,
  );
  if (few.length) {
    // The sizes that would give the thinnest of them enough samples, if one round factor does it.
    const need = enough * sample[0]!;
    const plans = few.slice(0, 3).map((f) => raised(sizes, f.seconds, need, f.exponent));
    const plan = plans.every((p) => p)
      ? plans.reduce((a, b) => (b!.factor > a!.factor ? b : a))
      : undefined;
    warnings.push(
      'At n = ' +
        first +
        ' ' +
        few
          .slice(0, 3)
          .map((f) => shortName(f.id) + ' (' + samples(f.seconds[0]!, sample[0]!) + ')')
          .join(', ') +
        (few.length > 3 ? ' and ' + (few.length - 3) + ' more' : '') +
        ' had too few profiler samples to place ' +
        (few.length === 1 ? 'its exponent' : 'their exponents') +
        (plan
          ? '. Use --sizes ' +
            plan.sizes.join(',') +
            ': ' +
            (few.length === 1 ? 'it' : 'each') +
            ' should then take about ' +
            about(need) +
            ' at the smallest size (' +
            enough +
            ' samples), and the largest run about ' +
            about(wall.at(-1)! * plan.factor ** Math.max(1, program.exponent)) +
            '.'
          : '. Raise the smallest size until ' +
            (few.length === 1 ? 'it takes' : 'they take') +
            ' about ' +
            about(need) +
            ' there (' +
            enough +
            ' samples).'),
    );
  }
  // A function with samples enough at every size whose range still reaches past linear without a
  // label: its times do not sit on one line. The function took a different time than its size
  // explains at some size (a busy moment, the JIT compiling it later in one run). One profile a
  // size cannot tell which point is the odd one, so it is said and no label is forced.
  const loose = functions.filter(
    (f) =>
      f.label === 'unclear' &&
      f.high > steepFrom &&
      !apart.some((row) => row.id === f.id) &&
      f.seconds.every((value, i) => value >= enough * sample[i]!),
  );
  if (loose.length)
    warnings.push(
      loose
        .slice(0, 3)
        .map((f) => shortName(f.id) + ' (' + f.seconds.map((value) => clock(value)).join(', ') + ')')
        .join(', ') +
        (loose.length > 3 ? ' and ' + (loose.length - 3) + ' more' : '') +
        (loose.length === 1 ? ' was' : ' were') +
        ' sampled well at every size, but ' +
        (loose.length === 1 ? 'its times do' : 'their times do') +
        ' not sit close enough to one curve for a label. The time of a function changes from run to run. Run scale again, or add sizes in between.',
    );
  if (apart.length) {
    const shown = apart.slice(0, 3);
    warnings.push(
      shown
        .map(
          (row) =>
            shortName(row.id) +
            (row.repeated ? ' took no time in one run at n = ' : ' took no time at n = ') +
            list(row.sizes),
        )
        .join(', ') +
        (apart.length > shown.length ? ' (and ' + (apart.length - shown.length) + ' more like that)' : '') +
        ', though ' +
        (apart.length === 1 ? 'it was' : 'each was') +
        ' sampled well at other sizes. ' +
        (apart.length === 1 ? 'Its time does' : 'Their times do') +
        ' not follow one curve over these sizes, so no growth is given for ' +
        (apart.length === 1 ? 'it' : 'them') +
        '. Check that the command does the same work at every size.',
    );
  }
  if (!measured)
    warnings.push(
      mismatch ??
        'No per-function times for this command. Only the whole run was fitted. Start-up time is inside that fit, so its exponent usually reads low. A profiler for this language may be missing.',
    );
  else if (rises && !functions.length)
    warnings.push(
      'No function had a measured time at 3 or more sizes. Use larger sizes or a command that spends its time in project code.',
    );
  if (rises && fitted.length > listed)
    warnings.push(
      fitted.length - listed + ' more fitted functions are not listed. They stay small at 10×.',
    );
  if (rises && small.length > listed)
    warnings.push(small.length - listed + ' more functions were too small to measure and are not listed.');
  return {
    sizes,
    command,
    program: {
      seconds: wall.map((value) => round(value, 6)),
      rises,
      ...(repeated.length
        ? { repeats: repeated.map((r) => ({ size: r.size, seconds: r.seconds.map((s) => round(s, 6)) })) }
        : {}),
      ...rounded(program),
    },
    functions,
    unfitted: rises ? small.slice(0, listed).map((row) => row.id) : [],
    // When the time did not rise, the other warnings are about a fit that is not printed.
    warnings: rises
      ? warnings
      : [
          ...(mismatch ? [mismatch] : []),
          'Whole-run times: ' +
            clock(wall[0]!) +
            ' at n = ' +
            first +
            ' and ' +
            clock(wall.at(-1)!) +
            ' at n = ' +
            largest +
            (repeated.length
              ? '. The same sizes run twice: ' +
                repeated.map((r) => 'n = ' + r.size + ': ' + r.seconds.map(clock).join(' and ')).join('; ')
              : '') +
            '. That is within the variation between runs.',
        ],
  };
}

const power = (g: Growth) => 'n^' + g.exponent.toFixed(2);
export const growthText = (g: Growth) => power(g) + ' (' + g.low.toFixed(2) + '–' + g.high.toFixed(2) + ')';
const percent = (share: number) => (share * 100).toFixed(share < 0.1 ? 1 : 0) + '%';
const between = (low: number, high: number) =>
  percent(low) === percent(high) ? percent(low) : percent(low).slice(0, -1) + '–' + percent(high);
const suffix = (g: Growth) => (g.label === 'unclear' ? '' : ', ' + g.label);

// One closing sentence: which function grows faster than the run, and where that leads.
export function scaleSummary(r: ScaleReport) {
  // With three sizes there are only three slopes, so the label can flip with one noisy run.
  const rough = r.sizes.length === 3 ? ' Only 3 sizes were used, so the labels are rough.' : '';
  if (!r.program.rises)
    return (
      'The run time did not rise with n, so no growth is reported. Either the command does not use {n}, or n is too small to matter, or the runs vary too much to tell. Check that {n} reaches the work, or raise the sizes.' +
      rough
    );
  const whole =
    r.program.label !== 'unclear'
      ? 'The whole run is ' + r.program.label + ', about ' + growthText(r.program) + '.'
      : r.functions.length
        ? 'The whole run grows about ' + growthText(r.program) + ', which is not clear enough for a label.'
        : 'The whole run is estimated to grow about ' +
          growthText(r.program) +
          ', with too much uncertainty for a label.';
  const top = r.functions[0];
  if (!top?.headline) {
    if (!r.functions.length) return whole + ' No function could be fitted.' + rough;
    return whole + ' No function stands out as growing faster. The data cannot name one.' + rough;
  }
  const name = shortName(top.id);
  if (top.headline === 'carries')
    return (
      whole +
      ' ' +
      name +
      ' grows steeply, about ' +
      growthText(top) +
      suffix(top) +
      ', and took ' +
      percent(top.share.at(-1)!) +
      ' of the profiled time at n = ' +
      r.sizes.at(-1) +
      '. It is not clearly faster than the whole run.' +
      rough
    );
  const ahead = top.projected;
  return (
    name +
    ' grows faster than the whole run: about ' +
    growthText(top) +
    suffix(top) +
    '.' +
    (ahead
      ? ' At 10× the largest size (n = ' +
        ahead.size +
        ') it is projected to take ' +
        between(ahead.low, ahead.high) +
        ' of the profiled time, up from ' +
        percent(top.share.at(-1)!) +
        ' now.'
      : '') +
    rough
  );
}
