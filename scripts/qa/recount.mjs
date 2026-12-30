#!/usr/bin/env node
// Independently recount saved --json results without importing production code.
// Emit only trusted labels and numbers. Never echo commands, paths or project data.
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { isDeepStrictEqual } from 'node:util';

const UNITS = {
  memory: 'bytes',
  resident: 'bytes',
  cpu: 'seconds',
  gpu: 'milliseconds',
  vram: 'bytes',
  read: 'bytes',
  write: 'bytes',
};
const GATED = ['memory', 'cpu', 'gpu', 'vram']; // resource goals with intervals
const GOALS = ['speed', 'balanced', ...GATED];
const SIDES = ['base', 'trial', 'control'];
const STATUSES = ['keep', 'rejected', 'inconclusive'];
const CAPS = {
  elapsed: 'maxTime',
  memory: 'maxMemory',
  cpu: 'maxCpu',
  gpu: 'maxGpu',
  vram: 'maxVram',
  read: 'maxRead',
  write: 'maxWrite',
};

class Rejected extends Error {}
// Error messages use only constant text or labels from the lists above.
function need(ok, why) {
  if (!ok) throw new Rejected(why);
}

const isObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
const isIo = (key) => key === 'read' || key === 'write';
const num = (n) => (Number.isInteger(n) ? String(n) : n.toFixed(3));

function midpoint(a, b) {
  const sum = a + b;
  return Number.isFinite(sum) ? sum / 2 : a / 2 + b / 2;
}

function median(values) {
  const s = [...values].sort((a, b) => a - b),
    mid = s.length >> 1;
  return s.length % 2 ? s[mid] : midpoint(s[mid - 1], s[mid]);
}

function count(n, label) {
  need(
    Number.isInteger(n) && n >= 3 && n <= 100,
    label + ': invalid run count or raw samples missing (compact or incomplete)',
  );
  return n;
}

// Validate every reading before returning the median.
function group(values, runs, unit, zeroAllowed, label) {
  need(Array.isArray(values), label + ': raw samples missing (compact or incomplete)');
  need(values.length === runs, label + ': sample count differs from run count');
  need(
    values.every(
      (n) =>
        Number.isFinite(n) &&
        (zeroAllowed ? n >= 0 : n > 0) &&
        (unit !== 'bytes' || Number.isSafeInteger(n)),
    ),
    label + ': invalid reading for ' + unit,
  );
  return median(values);
}

// The worker's seeded interval is separate from the exact recount below.
function interval(v, mid, label) {
  need(
    [v.noise, v.low, v.high].every((n) => Number.isFinite(n) && n > 0) && v.low <= mid && mid <= v.high,
    label + ': inconsistent interval or noise',
  );
}

function knownMetrics(values, label) {
  need(isObject(values), label + ': metrics missing (compact or incomplete)');
  need(
    Object.keys(values).every((k) => Object.hasOwn(UNITS, k)),
    label + ': unknown metric',
  );
}

// Convert the original user amount independently of the CLI parser. Decimal
// exponents keep sub-millisecond limits precise at equality. Byte limits are
// floored to whole bytes before converting to Number.
function ceiling(request, unit) {
  const parts =
    typeof request === 'string' && /^([0-9]{1,16})(?:\.([0-9]{1,9}))?([a-zA-Z]+)$/.exec(request);
  need(parts, 'limits: invalid requested amount');
  const [, whole, decimal = '', suffix] = parts;
  let value;
  if (unit === 'bytes') {
    const power = ['B', 'KB', 'MB', 'GB', 'TB'].indexOf(suffix);
    const binary = ['B', 'KiB', 'MiB', 'GiB', 'TiB'].indexOf(suffix);
    need(power >= 0 || binary >= 0, 'limits: invalid byte unit');
    const factor = power >= 0 ? 1000n ** BigInt(power) : 1024n ** BigInt(binary);
    value = Number((BigInt(whole + decimal) * factor) / 10n ** BigInt(decimal.length));
  } else {
    need(suffix === 'ms' || suffix === 's', 'limits: invalid time unit');
    const scale = (unit === 'seconds' ? 0 : 3) - (suffix === 's' ? 0 : 3);
    value = Number(whole + '.' + (decimal || '0') + 'e' + scale);
  }
  need(value <= Number.MAX_SAFE_INTEGER, 'limits: requested amount too large');
  return value;
}

function recountLimits(report, elapsed, samples, declarations = [], result) {
  const actual = new Map();
  let outcome = 'pass';
  if (report !== undefined) {
    need(
      isObject(report) &&
        report.rule === 'every-run' &&
        Array.isArray(report.checks) &&
        report.checks.length > 0 &&
        report.checks.length <= Object.keys(CAPS).length,
      'limits: invalid report',
    );
    for (const c of report.checks) {
      need(
        isObject(c) &&
          typeof c.metric === 'string' &&
          Object.hasOwn(CAPS, c.metric) &&
          !actual.has(c.metric),
        'limits: duplicate or unknown metric',
      );
      const { metric, requested } = c;
      actual.set(metric, requested);
      const unit = metric === 'elapsed' ? 'seconds' : UNITS[metric];
      const limit = ceiling(requested, unit);
      need(c.unit === unit && c.limit === limit, 'limits: wrong unit or threshold');
      // Only complete readings are eligible. Direct-process GPU diagnostics
      // cannot stand in for the whole workload here.
      const group = metric === 'elapsed' ? elapsed : samples(metric);
      const max = group ? Math.max(...group) : null;
      const above = group ? group.reduce((n, v) => n + Number(v > limit), 0) : null;
      const status = above === null ? 'unavailable' : above === 0 ? 'pass' : 'exceeded';
      need(
        c.observedMax === max && c.above === above && c.runs === elapsed.length && c.status === status,
        'limits: per-run result differs',
      );
      if (status === 'exceeded') outcome = 'exceeded';
      else if (status === 'unavailable' && outcome === 'pass') outcome = 'inconclusive';
    }
    need(report.status === outcome, 'limits: overall result differs');
    need(result !== 'keep' || outcome === 'pass', 'limits: kept attempt outside limits');
    need(result !== 'inconclusive' || outcome !== 'exceeded', 'limits: exceeded limit must reject');
  }
  for (const objective of declarations) {
    for (const [metric, key] of Object.entries(CAPS)) {
      need(objective[key] === actual.get(metric), 'limits: report differs from declared objective');
    }
  }
  return report === undefined ? [] : ['every-run limits ' + actual.size + ' · ' + outcome];
}

function resourceReport(r) {
  need(isObject(r), 'resources: report missing');
  need(r.outputChecked === true, 'resources: output was not checked');
  const runs = count(r.runs, 'resources');
  need(
    group(r.samples, runs, 'seconds', false, 'elapsed') === r.seconds,
    'elapsed: reported median differs',
  );
  knownMetrics(r.metrics, 'resources');
  const shown = Object.entries(UNITS).map(([key, unit]) => {
    const m = r.metrics[key];
    if (m == null) return key + ' unavailable';
    need(m.unit === unit, key + ': unexpected unit');
    const mid = group(m.samples, runs, unit, isIo(key), key);
    need(m.median === mid, key + ': reported median differs');
    return key + ' ' + num(mid) + ' ' + unit + (key === 'resident' ? ' (direct process only)' : '');
  });
  if (r.directGpu !== undefined) {
    const d = r.directGpu;
    need(isObject(d) && d.scope === 'direct-process-only', 'direct GPU: invalid scope');
    need(r.metrics.gpu == null && r.metrics.vram == null, 'direct GPU: conflicting tree measurements');
    need(
      Array.isArray(d.processCounts) &&
        d.processCounts.length === runs &&
        d.processCounts.every((n) => n === null || (Number.isSafeInteger(n) && n > 0)) &&
        d.processCounts.some((n) => n > 1),
      'direct GPU: invalid process counts',
    );
    need(isObject(d.gpu) || isObject(d.vram), 'direct GPU: no readings');
    for (const key of ['gpu', 'vram']) {
      const m = d[key];
      if (m === null) continue;
      const label = 'direct ' + key;
      need(isObject(m) && m.unit === UNITS[key], label + ': unexpected unit');
      const mid = group(m.samples, runs, UNITS[key], false, label);
      need(m.median === mid, label + ': reported median differs');
      shown.push(label + ' ' + num(mid) + ' ' + m.unit + ' (children excluded)');
    }
  }
  shown.push(...recountLimits(r.limits, r.samples, (key) => r.metrics[key]?.samples));
  return [
    'resources · ' + runs + ' runs · elapsed median ' + num(r.seconds) + ' seconds',
    shown.join(' · '),
  ];
}

function timing(t) {
  need(isObject(t) && isObject(t.samples), 'timing: raw samples missing (compact or incomplete)');
  need(GOALS.includes(t.goal), 'timing: unknown goal');
  const runs = count(t.samples.base?.length, 'timing');
  const [before, after] = SIDES.map((s) => group(t.samples[s], runs, 'seconds', false, 'elapsed ' + s));
  need(t.runs === undefined || t.runs === runs, 'timing: reported run count differs');
  need(
    t.extendedFrom === undefined ||
      (Number.isInteger(t.extendedFrom) && t.extendedFrom >= 3 && t.extendedFrom < runs),
    'timing: invalid extension count',
  );
  need(t.before === before && t.after === after, 'elapsed: reported median differs');
  // fa-stats uses the ratio of the two medians.
  need(t.speedup === before / after, 'elapsed: speedup differs from the ratio of medians');
  interval(t, before / after, 'elapsed');
  need(Number.isFinite(t.minGain) && t.minGain >= 0 && t.minGain < 1, 'timing: invalid minimum gain');

  knownMetrics(t.resources, 'timing');
  const shown = Object.entries(UNITS).map(([key, unit]) => {
    const v = t.resources[key];
    if (v == null) return key + ' unavailable';
    need(v.unit === unit, key + ': unexpected unit');
    need(isObject(v.samples), key + ': raw samples missing (compact or incomplete)');
    const [a, b] = SIDES.map((s) => group(v.samples[s], runs, unit, isIo(key), key + ' ' + s));
    need(v.before === a && v.after === b, key + ': reported median differs');
    // A zero I/O baseline has no defined ratio or saving.
    const ratio = a > 0 ? b / a : null;
    need(
      v.ratio === ratio && v.saving === (ratio === null ? null : 1 - ratio),
      key + ': ratio or saving differs',
    );
    if (isIo(key))
      need(v.low === null && v.high === null && v.noise === null, key + ': unexpected statistics on I/O');
    else interval(v, a / b, key);
    if (ratio === null) return key + ' no ratio';
    if (Math.abs(v.saving) < 0.0005) return key + ' unchanged at displayed precision';
    return (
      key +
      ' ' +
      (Math.abs(v.saving) * 100).toFixed(1) +
      '% ' +
      (v.saving < 0 ? 'more' : 'less') +
      (key === 'resident' ? ' (direct process only)' : '')
    );
  });
  const memory = t.resources.memory;
  need(
    t.memoryRatio === (memory ? memory.after / memory.before : null),
    'memory: memoryRatio differs from raw readings',
  );
  return { runs, shown };
}

// Both the paired tests and the exact bootstrap use up to 100 rounds.
const binomial = [[1n]];
function choose(n, k) {
  while (binomial.length <= n) {
    const row = binomial.at(-1);
    binomial.push([1n, ...row.slice(1).map((x, i) => x + row[i]), 1n]);
  }
  return binomial[n][k];
}

function winChance(n, wins) {
  // Of the 3^n possible fastest sides, two are losses in each lost round.
  let ways = 0n;
  for (let k = wins; k <= n; k++) ways += choose(n, k) * 2n ** BigInt(n - k);
  return Number(ways) / 3 ** n;
}

function loadSlope(samples, load) {
  const n = samples.base.length;
  need(
    isObject(load) &&
      SIDES.every(
        (s) =>
          Array.isArray(load[s]) &&
          load[s].length === n &&
          load[s].every((x) => Number.isFinite(x) && x >= 0 && x <= 1),
      ),
    'paired: incomplete or invalid load samples',
  );
  const steps = [];
  for (let i = 0; i < n; i++) {
    for (const [a, b] of [
      ['base', 'trial'],
      ['base', 'control'],
      ['trial', 'control'],
    ]) {
      const gap = load[a][i] - load[b][i];
      if (Math.abs(gap) > 0.01)
        steps.push({
          weight: Math.abs(gap),
          slope: (Math.log(samples[a][i]) - Math.log(samples[b][i])) / gap,
        });
    }
  }
  need(steps.length >= 9, 'paired: too few load differences');
  steps.sort((a, b) => a.slope - b.slope || a.weight - b.weight);
  const half = steps.reduce((sum, step) => sum + step.weight, 0) / 2;
  let seen = 0;
  const slope = Math.min(3, steps.find((step) => (seen += step.weight) >= half).slope);
  need(
    slope > 0 && Number.isFinite(load.slope) && Math.abs(load.slope - slope) <= 1e-9,
    'paired: load correction differs',
  );
  return slope;
}

const seeded = (order) => typeof order?.orderSeed === 'string' && /^[a-f0-9]{16}$/.test(order.orderSeed);
const close = (x, y) => Number.isFinite(x) && x > 0 && Math.abs(x - y) <= 1e-12 * y;
const PAIRED_LEVEL = 0.0005;
const NOISE_FLOOR = 0.005;

function pairedRounds(t, bar) {
  const p = t.paired;
  if (p === undefined) return;
  need(
    !GATED.includes(t.goal) && seeded(p) && ['drawn', 'fixed'].includes(p.order),
    'paired: invalid goal or run order',
  );
  const { base, trial, control } = t.samples;
  const n = base.length;
  const rawWins = (factor) => trial.filter((x, i) => x * factor < Math.min(base[i], control[i])).length;
  const observed = rawWins(bar);
  let wins = observed,
    agrees = true;
  if (p.load !== undefined) {
    const slope = loadSlope(t.samples, p.load);
    const adjusted = (s, i) => Math.log(t.samples[s][i]) - slope * p.load[s][i];
    wins = trial.filter(
      (_, i) =>
        adjusted('trial', i) + Math.log(bar) < Math.min(adjusted('base', i), adjusted('control', i)),
    ).length;
    agrees = winChance(n, rawWins(1)) <= 0.05;
    need(p.load.agrees === agrees, 'paired: unadjusted wins disagree');
  }
  const chance = winChance(n, wins);
  need(
    p.rounds === n &&
      p.wins === wins &&
      p.level === PAIRED_LEVEL &&
      typeof p.proves === 'boolean' &&
      close(p.chance, chance),
    'paired: win count or probability differs',
  );

  // Endpoints of the 95% round interval follow a fair-coin tail. Older
  // records omit these bounds, but even then the lower bound must clear 1.
  const ratios = base.map((x, i) => Math.sqrt(x * control[i]) / trial[i]).sort((a, b) => a - b);
  let skip = 0,
    tail = 0n;
  for (let k = 0; k < Math.floor(n / 2); k++) {
    tail += choose(n, k);
    if (40n * tail > 2n ** BigInt(n)) break;
    skip = k;
  }
  const low = ratios[skip],
    high = ratios[n - 1 - skip];
  need(
    Number.isFinite(high) &&
      (p.low === undefined || close(p.low, low)) &&
      (p.high === undefined || close(p.high, high)),
    'paired: round interval differs',
  );
  const proves = p.order === 'drawn' && chance <= PAIRED_LEVEL && agrees && low > 1 && t.speedup > bar;
  return { rounds: n, wins, chance, proves, observed };
}

function clears(v, bar) {
  return v.low > Math.max(1 + v.noise, bar);
}

// Only the rank weights depend on n. Cache these small tables across sides
// and attempts, never the readings. Each of n^n ordered resamples counts once.
const rankTables = new Map();
function ranks(n) {
  if (rankTables.has(n)) return rankTables.get(n);
  const h = Math.ceil(n / 2);
  const total = BigInt(n) ** BigInt(n);
  const halves = n % 2 === 0 ? choose(n, h) : 0n;
  const range = Array.from({ length: n }, (_, i) => i);
  // Number of sequences with at least h draws in a given set of k ranks.
  const tail = range.map((k) => {
    let count = 0n;
    for (let j = h; j <= n; j++)
      count += choose(n, j) * BigInt(k) ** BigInt(j) * BigInt(n - k) ** BigInt(n - j);
    return count;
  });
  const power = (k) => BigInt(k) ** BigInt(h);
  // To have the middle rank(s) all at i, exclude sequences with h draws
  // strictly below it or strictly above it. For even n the two sets overlap.
  const same = range.map((i) => {
    const above = n - i - 1;
    return total - tail[i] - tail[above] + halves * power(i) * power(above);
  });
  const end = range.map((i) => power(i + 1) - power(i));
  const table = { same, end, halves, total };
  rankTables.set(n, table);
  return table;
}

function medianMass(values) {
  const sorted = [...values].sort((a, b) => a - b);
  const n = sorted.length;
  const { same, end, halves, total } = ranks(n);
  const mass = new Map();
  const add = (value, ways) => mass.set(value, (mass.get(value) ?? 0n) + ways);
  for (let i = 0; i < n; i++) {
    add(sorted[i], same[i]);
    if (halves) {
      // Distinct middle ranks i < j. Exactly half the draws must end
      // at a maximum of i and the other half start at a minimum of j.
      const lower = halves * end[i];
      for (let j = i + 1; j < n; j++) add(midpoint(sorted[i], sorted[j]), lower * end[n - 1 - j]);
    }
  }
  const rows = [...mass].sort(([a], [b]) => a - b);
  const suffix = Array(rows.length + 1);
  suffix[rows.length] = 0n;
  for (let i = rows.length - 1; i >= 0; i--) suffix[i] = suffix[i + 1] + rows[i][1];
  need(suffix[0] === total, 'recheck: incomplete bootstrap distribution');
  return { rows, suffix };
}

// Compare the k/40 quantile to a saved bound. For each increasing numerator,
// ratios at or below the bound occupy a suffix of the denominator list, as
// do ratios strictly below it. Both cursors only advance, avoiding a sort of
// up to 5,050² pairs. Apply monotone adjustments to the ratios themselves so
// rounding in GPU bounds and control drift is preserved.
function compareQuantile(original, other, k, bound, adjust) {
  const threshold = (k * original.suffix[0] * other.suffix[0] + 39n) / 40n;
  const { rows, suffix } = other;
  let firstAtMost = 0,
    firstBelow = 0,
    atMost = 0n,
    below = 0n;
  for (const [a, ways] of original.rows) {
    while (firstAtMost < rows.length && adjust(a / rows[firstAtMost][0]) > bound) firstAtMost++;
    if (firstAtMost === rows.length) break;
    firstBelow = Math.max(firstBelow, firstAtMost);
    while (firstBelow < rows.length && adjust(a / rows[firstBelow][0]) >= bound) firstBelow++;
    atMost += ways * suffix[firstAtMost];
    below += ways * suffix[firstBelow];
    if (below >= threshold) return -1;
  }
  return atMost >= threshold ? 0 : 1;
}

function exactEstimate(reading, saved, metric) {
  const { base, trial, control } = reading.samples;
  const { low, high, noise } = saved;
  const mismatch = 'recheck: exact interval or noise differs from samples';
  need(
    [low, high, noise].every((x) => Number.isFinite(x) && x > 0) &&
      Number.isFinite(1 / low) &&
      Number.isFinite(1 / high) &&
      noise >= NOISE_FLOOR,
    mismatch,
  );
  let shrink = 1,
    expand = 1;
  if (metric === 'gpu') {
    const window = reading.windowMs;
    need(Number.isFinite(window) && window > 0, 'recheck: GPU sampling window missing');
    shrink += (2 * window) / Math.min(...trial);
    expand += (2 * window) / Math.min(...base);
    need(Number.isFinite(shrink) && Number.isFinite(expand), mismatch);
  }
  const original = medianMass(base);
  const candidate = medianMass(trial);
  need(
    compareQuantile(original, candidate, 1n, low, (q) => q / shrink) === 0 &&
      compareQuantile(original, candidate, 39n, high, (q) => q * expand) === 0,
    mismatch,
  );
  // Noise is max(floor, 1 - q025, q975 - 1). Both deviations must fit,
  // and at least one must reach the reported noise unless the floor wins.
  const reference = medianMass(control);
  const drift = (q) => q - 1;
  const left = compareQuantile(original, reference, 1n, -noise, drift);
  const right = compareQuantile(original, reference, 39n, noise, drift);
  need(left >= 0 && right <= 0 && (noise === NOISE_FLOOR || left === 0 || right === 0), mismatch);
  return { low, high, noise };
}

function exactGates(t, bar, paired) {
  const saved = t.recheck;
  // Older exports can predate pairing or the extension past 21 rounds.
  // A passed confirmation always requires both recounts below.
  if (saved === undefined && ((!paired && t.schedule === undefined) || t.samples.base.length > 21)) return;
  need(
    saved?.method === 'exact-median-bootstrap' &&
      saved.agrees === true &&
      saved.passesTimeThreshold === true,
    'recheck: missing or inconsistent exact verdict',
  );
  const time = exactEstimate(t, saved, 'time');
  const p = saved.paired,
    r = saved.resource;
  if (paired) {
    need(
      p?.matches === true &&
        p.rounds === paired.rounds &&
        p.wins === paired.wins &&
        close(p.chance, paired.chance) &&
        p.proves === paired.proves &&
        p.decided === (!clears(time, bar) && paired.proves),
      'recheck: inconsistent paired verdict',
    );
  } else need(p === undefined, 'recheck: unexpected paired verdict');
  if (GATED.includes(t.goal)) {
    need(
      r?.metric === t.goal &&
        r.passesThreshold === true &&
        r.agrees === true &&
        1 / time.low <= 1 + t.maxSlowdown &&
        (time.noise <= t.maxSlowdown || time.low > 1 + time.noise) &&
        1 / t.low <= 1 + t.maxSlowdown &&
        clears(exactEstimate(t.resources[t.goal], r, t.goal), bar),
      'recheck: resource or elapsed threshold failed',
    );
  } else
    need(r === undefined && (clears(time, bar) || paired?.proves), 'recheck: elapsed threshold failed');
}

function controlNoise(v) {
  // The control interval includes the observed ratio of medians.
  const drift = Math.abs(v.before / median(v.samples.control) - 1);
  need(
    v.noise >= NOISE_FLOOR && drift <= v.noise + 1e-10,
    'winner: noise below the measurement floor or observed control drift',
  );
}

// A multi-objective winner must have a usable reading on every requested
// axis in both comparisons. Recount only the winner's score. Other attempts
// may be historical, or no longer eligible after confirmation.
function rankingGates(t, view) {
  const declarations = [view.objectives, view.search?.objectives, view.tradeoffs?.axes].filter(
    (axes) => axes !== undefined,
  );
  if (!declarations.length) return;
  const axes = declarations[0];
  need(
    Array.isArray(axes) &&
      axes.length >= 2 &&
      axes.length <= 5 &&
      axes[0] === t.goal &&
      axes.every((axis) => axis === 'speed' || GATED.includes(axis)) &&
      new Set(axes).size === axes.length &&
      declarations.every((other) => isDeepStrictEqual(axes, other)),
    'winner: invalid or conflicting ranking objectives',
  );
  let score = 0;
  for (const axis of axes) {
    const v = axis === 'speed' ? t : t.resources[axis];
    need(v, 'winner: missing ranking measurement');
    controlNoise(v);
    if (axis === 'gpu')
      need(Number.isFinite(v.windowMs) && v.windowMs > 0, 'winner: missing GPU sampling window');
    const floor = axis === 'cpu' ? 0.05 : axis === 'gpu' ? 5 : 0;
    need(
      SIDES.every((side) => median(v.samples[side]) >= floor),
      'winner: ranking measurement too brief to judge',
    );
    const bound = Math.min(v.low, v.before / v.after);
    score += Math.log(bound > 1 + v.noise ? bound : Math.min(bound, 1));
  }
  need(Math.round((score / axes.length) * 1e12) > 0, 'winner: ranking score does not exceed one');
}

function resourceGates(t, objectives, bar) {
  need(
    Number.isFinite(t.maxSlowdown) &&
      t.maxSlowdown >= 0 &&
      objectives.every((o) => o.slowdown === undefined || o.slowdown === t.maxSlowdown),
    'winner: slowdown limit missing or different',
  );
  const v = t.resources[t.goal];
  need(v, 'winner: goal metric unavailable');
  const floor = t.goal === 'cpu' ? 0.05 : t.goal === 'gpu' ? 5 : 0;
  need(
    SIDES.every((side) => median(v.samples[side]) >= floor),
    'winner: resource use is too brief to judge',
  );
  controlNoise(v);
  need(clears(v, bar), 'winner: lower bound does not clear noise and minimum gain');
  need(1 / t.low <= 1 + t.maxSlowdown, 'winner: elapsed lower bound crosses the slowdown limit');
  need(
    t.noise <= t.maxSlowdown || t.low > 1 + t.noise,
    'winner: elapsed control noise exceeds the slowdown limit without a clear speed gain',
  );
}

function winnerGates(t, objectives, selected) {
  const resource = GATED.includes(t.goal);
  need(
    (!resource || !selected || objectives.length) &&
      objectives.every((o) => o.goal === t.goal || (!resource && o.goal === undefined)),
    'winner: goal does not match the declared objective',
  );
  controlNoise(t);
  const bar = 1 / (1 - t.minGain);
  const paired = pairedRounds(t, bar);
  if (resource) resourceGates(t, objectives, bar);
  else {
    // The worker sets proves only when paired rounds decided the outcome.
    // Even an interval winner must carry a consistent count if one is given.
    const pass = clears(t, bar);
    need(
      t.paired?.proves ? paired.proves && !pass && t.settled === undefined : pass,
      'winner: elapsed gain does not clear noise and minimum gain or contradicts paired evidence',
    );
  }
  exactGates(t, bar, paired);
  return paired;
}

function checkCounts(c) {
  if (c === undefined) return;
  need(
    isObject(c) &&
      typeof c.runner === 'string' &&
      c.runner.length &&
      Number.isSafeInteger(c.before) &&
      c.before >= 0 &&
      Number.isSafeInteger(c.after) &&
      c.after >= c.before,
    'review: missing or reduced test count',
  );
}

function checkReview(r, plan) {
  checkCounts(r.testCounts);
  const suite = r.suite;
  if (plan === undefined && suite === undefined) return;
  need(
    isObject(plan) &&
      typeof plan.checks === 'string' &&
      plan.checks.length &&
      typeof plan.planHash === 'string' &&
      /^[a-f0-9]{64}$/.test(plan.planHash) &&
      Array.isArray(plan.steps) &&
      plan.steps.length >= 1 &&
      plan.steps.length <= 64 &&
      isObject(suite) &&
      suite.status === 'pass' &&
      suite.exitCode === 0 &&
      suite.only === undefined &&
      suite.planHash === plan.planHash &&
      suite.path === plan.checks &&
      Array.isArray(suite.results) &&
      suite.results.length === plan.steps.length,
    'review: missing, failed, partial or mismatched suite',
  );
  const ids = new Set();
  for (const [i, step] of plan.steps.entries()) {
    const row = suite.results[i];
    need(
      typeof step?.id === 'string' &&
        step.id.length &&
        !ids.has(step.id) &&
        ['resources', 'guard', 'size', 'leaks'].includes(step.kind) &&
        row?.id === step.id &&
        row.kind === step.kind &&
        row.status === 'pass',
      'review: missing, failed or mismatched check',
    );
    ids.add(step.id);
    checkCounts(row.testCounts);
  }
}

function measured(r, declared, selected, plan) {
  const t = r.timing;
  const { runs, shown } = timing(t);
  need(
    declared.every((o) => o.gain === undefined || o.gain === t.minGain),
    'attempt: minimum gain differs from the declared objective',
  );
  shown.push(
    ...recountLimits(
      t.limits,
      t.samples.trial,
      (key) => t.resources[key]?.samples.trial,
      declared,
      r.status,
    ),
  );
  if (r.status === 'keep') {
    checkReview(r, plan);
    const paired = winnerGates(t, declared, selected);
    if (paired && t.paired.load !== undefined)
      shown.push(
        paired.wins +
          '/' +
          paired.rounds +
          ' wins adjusted for machine load, ' +
          paired.observed +
          '/' +
          paired.rounds +
          ' before adjustment',
      );
  }
  return { runs, shown };
}

function confirmedAttempt(view, attempts, winner) {
  const c = view.confirmation;
  need(
    view.search?.confirm === undefined || typeof view.search.confirm === 'boolean',
    'confirmation: invalid search setting',
  );
  if (c === undefined && !view.search?.confirm) return;
  need(
    isObject(c) && ['pending', 'passed', 'inconclusive', 'rejected', 'no-winner'].includes(c.status),
    'confirmation: missing or invalid status',
  );
  count(c.runs, 'confirmation');
  if (c.status !== 'passed') {
    need(!winner, 'confirmation: winner without a passing result');
    return;
  }
  // An interrupted delivery can hide the winner in a status response.
  const a = attempts.get(c.attempt);
  const d = view.delivery;
  const interrupted =
    !winner && d?.attempt === c.attempt && d?.patch === c.patch && ['apply', 'undo'].includes(d?.operation);
  need(a && ((!d && a === winner) || interrupted), 'confirmation: wrong or missing winner');
  return a;
}

function replayCoverage({ level, replay }, attempt) {
  // Whole-command comparisons serialize the absent Rust Option as null.
  // Older exports may omit it. Preserve that distinction between trials,
  // and never accept two missing records as matching replay evidence.
  if (level === 'workload') {
    need(replay == null, 'confirmation: unexpected replay for whole command');
    return replay;
  }
  need(isObject(replay), 'confirmation: missing replay evidence');
  const keys = ['recorded', 'heldOut', 'generated', 'skipped'];
  if (replay.caught !== undefined || replay.mutants !== undefined) keys.push('mutants', 'caught');
  const valid = (n) => Number.isSafeInteger(n) && n >= 0;
  const text = (s) => typeof s === 'string' && s.trim().length > 0;
  const counts = (v, adapter = false) => {
    need(
      isObject(v) &&
        keys.every((key) => valid(v[key])) &&
        (keys.includes('mutants')
          ? v.caught <= v.mutants && (v.mutants === 0 || v.caught > 0)
          : v.caught === undefined && v.mutants === undefined) &&
        (v.provided === undefined || valid(v.provided)) &&
        (adapter || (v.adapter === undefined && (v.provided ?? 0) === 0)) &&
        (v.recorded > 0 || (adapter && v.provided > 0)) &&
        v.heldOut <= v.recorded,
      'confirmation: invalid replay counts',
    );
    return keys.map((key) => v[key]);
  };
  const { adapter, provided, targets, capture } = replay;
  const tests = capture?.tests;
  need(capture === undefined || ['omitted', 'passed'].includes(tests), 'confirmation: invalid capture');
  need(
    attempt.additional === undefined || Array.isArray(attempt.additional),
    'confirmation: invalid scope',
  );
  if (adapter !== undefined) {
    need(
      text(adapter) && targets === undefined && !attempt.additional?.length,
      'confirmation: invalid replay adapter',
    );
    return [adapter, provided, tests, counts(replay, true)];
  }

  // Built-in replay retains each target in patch order. Recompute the
  // totals too, since an unchanged sum could hide a loss at one site.
  const total = counts(replay);
  need(Array.isArray(targets) && targets.length > 0, 'confirmation: invalid replay targets');
  const sources = new Set(),
    runtimes = new Set();
  const id = (ref) => {
    need(text(ref?.file) && text(ref?.name), 'confirmation: invalid target reference');
    return ref.file + '::' + ref.name;
  };
  let scope;
  if (attempt.focus !== undefined || attempt.additional !== undefined || attempt.runtime !== undefined) {
    scope = [attempt, ...(attempt.additional ?? [])];
    need(scope.length === targets.length, 'confirmation: replay target count differs from scope');
  }
  const rows = targets.map((row, i) => {
    need(
      text(row?.source) && text(row.runtime) && !sources.has(row.source) && !runtimes.has(row.runtime),
      'confirmation: invalid or duplicate replay target',
    );
    sources.add(row.source);
    runtimes.add(row.runtime);
    if (scope) {
      const target = scope[i];
      need(
        row.source === id(target?.focus) && row.runtime === id(target.runtime ?? target.focus),
        'confirmation: replay target differs from scope',
      );
    }
    return [row.source, row.runtime, counts(row.counts)];
  });
  need(
    keys.every((key) => replay[key] === targets.reduce((n, row) => n + row.counts[key], 0)),
    'confirmation: inconsistent replay totals',
  );
  return [tests, total, rows];
}

function coverage(result, attempt) {
  const { testCounts, observed, checks, level } = result;
  need(level === 'workload' || level === 'replay', 'review: invalid verification level');
  if (observed !== undefined) {
    need(
      isObject(observed) &&
        ['exact', 'filtered', 'ignored', 'empty'].includes(observed.stdout) &&
        [observed.files, observed.state].every((n) => Number.isSafeInteger(n) && n >= 0) &&
        (level === 'replay' ||
          observed.files > 0 ||
          observed.state > 0 ||
          ['exact', 'filtered'].includes(observed.stdout)),
      'review: invalid or empty observations',
    );
  }
  need(
    checks === undefined ||
      (Array.isArray(checks) && checks.every((x) => typeof x === 'string' && x.trim())),
    'confirmation: invalid checks',
  );
  return [
    checks,
    testCounts?.runner,
    testCounts?.before,
    testCounts?.after,
    Array.isArray(result.suite?.results)
      ? result.suite.results.map((step) => [step?.id, step?.kind, step?.testCounts])
      : undefined,
    observed?.stdout,
    observed?.files,
    observed?.state,
    replayCoverage(result, attempt),
  ];
}

function checkConfirmation(c, a, declared, runs, view) {
  const prior = Array.isArray(a.previous) && a.previous.at(-1);
  need(
    typeof a.patch === 'string' &&
      /^[a-f0-9]{64}$/.test(a.patch) &&
      a.patch === c.patch &&
      a.patch === prior?.patch,
    'confirmation: patch evidence missing or different',
  );
  need(
    prior.result?.status === 'keep' &&
      a.result.status === 'keep' &&
      ['replay', 'workload'].includes(a.result.level) &&
      prior.result.level === a.result.level,
    'confirmation: expected two kept results at the same verification level',
  );
  need(
    isDeepStrictEqual(coverage(prior.result, a), coverage(a.result, a)),
    'confirmation: test, observation or replay coverage differs',
  );
  measured(prior.result, declared, true, a.reviewPlan);
  const first = prior.result.timing,
    last = a.result.timing;
  rankingGates(first, view);
  need(
    first.goal === last.goal && first.minGain === last.minGain && first.maxSlowdown === last.maxSlowdown,
    'confirmation: measurement thresholds differ',
  );
  need(
    runs === c.runs && last.settled === undefined && last.extendedFrom === undefined,
    'confirmation: final trial must use the planned run count',
  );
  const draw = (t) => {
    // Both trials postdate the exact recount. Legacy omissions do not apply.
    need(t.recheck?.method === 'exact-median-bootstrap', 'confirmation: missing exact recount');
    if (t.goal === 'gpu') {
      const window = t.resources.gpu.windowMs;
      need(Number.isFinite(window) && window > 0, 'confirmation: GPU sampling window missing');
    }
    if (GATED.includes(t.goal)) return t.schedule;
    need(t.schedule === undefined, 'confirmation: conflicting run orders');
    return t.paired;
  };
  const orders = [draw(first), draw(last)];
  need(
    orders.every((o) => seeded(o) && o.order === 'drawn') && orders[0].orderSeed !== orders[1].orderSeed,
    'confirmation: two distinct drawn run orders required',
  );
  // A digest in the same file detects accidental edits but cannot prove authorship.
  const saved = JSON.stringify([a.id, a.patch, a.paths, a.files, prior.result, a.result]);
  need(
    c.evidence === createHash('sha256').update(saved).digest('hex'),
    'confirmation: result digest missing or different',
  );
}

function check(view) {
  need(isObject(view) && view.schema === 1, 'not a saved --json result');
  need(!view.scan?.omitted, 'compact result');
  if (view.action === 'resources') return resourceReport(view.resources);

  need(view.attempts === undefined || Array.isArray(view.attempts), 'attempts: not a list');
  const attempts = new Map();
  for (const a of [...(view.attempts ?? []), ...(view.attempt === undefined ? [] : [view.attempt])]) {
    need(isObject(a) && typeof a.id === 'string', 'attempt: invalid entry');
    need(a.status === undefined && a.timing === undefined, 'compact result');
    need(
      !attempts.has(a.id) || JSON.stringify(attempts.get(a.id)) === JSON.stringify(a),
      'attempt: conflicting copies',
    );
    attempts.set(a.id, a);
  }
  const winner = view.winner === undefined ? undefined : attempts.get(view.winner);
  need(
    view.winner === undefined || winner,
    'winner: not among the attempts in this file. Export the full session with fast status --session <id> --json.',
  );
  need(
    !winner || (winner.result?.status === 'keep' && winner.result.timing),
    'winner: not a kept, measured attempt',
  );
  const confirmed = confirmedAttempt(view, attempts, winner);

  const lines = [];
  let skipped = 0,
    index = 0;
  for (const a of attempts.values()) {
    index++;
    const r = a.result;
    need(r === undefined || (isObject(r) && STATUSES.includes(r.status)), 'attempt: invalid result status');
    if (!r?.timing) {
      need(a !== confirmed && r?.status !== 'keep', 'attempt: kept without measurements');
      skipped++;
      continue;
    }
    const name = /^a\d{1,6}$/.test(a.id) ? a.id : '#' + index;
    // Historical attempts may have been measured under another objective.
    const selected = a === winner || a === confirmed;
    const active = selected || (a === view.attempt && attempts.size === 1);
    const declared = (active ? [view.objective, view.search, a.objective] : [a.objective]).filter(
      (o) => o !== undefined,
    );
    need(declared.every(isObject), 'attempt: invalid objective');
    if (active && r.status === 'keep')
      need(
        isDeepStrictEqual(a.reviewPlan, view.reviewPlan) &&
          (view.search?.reviewPlan === undefined ||
            isDeepStrictEqual(view.search.reviewPlan, view.reviewPlan)),
        'review: attempt, search and declared plan differ',
      );
    const { runs, shown } = measured(r, declared, selected, a.reviewPlan);
    if (r.status === 'keep') {
      const ordered = r.timing.paired !== undefined || r.timing.schedule !== undefined;
      if (ordered && a.verifiedAt !== undefined) need(r.observed, 'review: missing observations');
      if (a !== confirmed && (r.observed !== undefined || (ordered && r.level !== undefined)))
        coverage(r, a);
    }
    if (selected) rankingGates(r.timing, view);
    if (a === confirmed) {
      checkConfirmation(view.confirmation, a, declared, runs, view);
      shown.push('confirmation passed');
    }
    const verdict = a === winner ? ' · winner gates passed' : '';
    lines.push(
      [
        name,
        r.status,
        'goal ' + r.timing.goal,
        runs + ' runs per side',
        'speedup ' + r.timing.speedup.toFixed(3) + 'x',
        ...shown,
      ].join(' · ') + verdict,
    );
  }
  need(lines.length, 'no attempt with raw measurements');
  return [
    'attempts · ' +
      lines.length +
      ' measured · ' +
      skipped +
      ' without measurements' +
      (winner ? '' : ' · no declared winner'),
    ...lines,
  ];
}

function load(path) {
  let bytes;
  try {
    bytes = readFileSync(path);
  } catch {
    throw new Rejected('cannot read the file');
  }
  // Windows PowerShell 5 redirects to UTF-16LE.
  const text = bytes
    .toString(bytes[0] === 0xff && bytes[1] === 0xfe ? 'utf16le' : 'utf8')
    .replace(/^﻿/, '');
  // JSON parse errors can contain private input text.
  try {
    return JSON.parse(text);
  } catch {
    throw new Rejected('not valid JSON');
  }
}

const files = process.argv.slice(2);
if (!files.length) {
  console.error('usage: recount.mjs <saved --json result>...');
  process.exitCode = 2;
}
files.forEach((file, i) => {
  try {
    const [head, ...rest] = check(load(file));
    console.log('result ' + (i + 1) + ': OK · ' + head);
    for (const line of rest) console.log('  ' + line);
  } catch (e) {
    process.exitCode = 1;
    console.error(
      'result ' + (i + 1) + ': FAIL · ' + (e instanceof Rejected ? e.message : 'unexpected data shape'),
    );
  }
});
