import type { Attempt } from './model.js';

export type Axis = 'speed' | 'cpu' | 'memory' | 'gpu' | 'vram';
export type Tradeoffs = {
  axes: Axis[];
  frontier: { id: string; ratios: Partial<Record<Axis, number>>; score: number }[];
  excluded: string[];
  preferred?: string;
  /** Frontier entries whose point-estimate score reaches the preferred conservative score. */
  rivals?: string[];
};

type Ratios = Partial<Record<Axis, number>>;
type Reading = { ratio: number; point: number };
type Candidate = { id: string; ratios: Ratios; points: Ratios; mean: number; point: number };

const AXES: readonly Axis[] = ['speed', 'cpu', 'memory', 'gpu', 'vram'];
// Speed has no unit field on Timing; every resource axis must carry exactly this unit.
const UNIT: Partial<Record<Axis, string>> = {
  cpu: 'seconds',
  gpu: 'milliseconds',
  memory: 'bytes',
  vram: 'bytes',
};

const rec = (x: unknown): Record<string, unknown> | undefined =>
  typeof x === 'object' && x !== null && !Array.isArray(x) ? (x as Record<string, unknown>) : undefined;
const isAxis = (x: unknown): x is Axis => AXES.some((a) => a === x);
const pos = (x: unknown): x is number => typeof x === 'number' && Number.isFinite(x) && x > 0;
const series = (x: unknown): x is number[] =>
  Array.isArray(x) && x.length >= 3 && x.length <= 100 && Array.from(x).every(pos);
const close = (a: number, b: number): boolean =>
  Number.isFinite(a) && Number.isFinite(b) && Math.abs(a - b) <= 1e-8 * Math.max(a, b);

function median(xs: readonly number[]): number {
  const s = [...xs].sort((a, b) => a - b);
  const i = s.length >> 1;
  return s.length % 2 === 1 ? (s[i] ?? NaN) : ((s[i - 1] ?? NaN) + (s[i] ?? NaN)) / 2;
}

// Conservative ratio (>1 is better) and point estimate for one axis, or undefined when unusable.
// A gain is credited only beyond the control drift, as in the worker gate. A loss is kept as measured.
export function ratioOf(timing: Record<string, unknown> | undefined, axis: Axis): Reading | undefined {
  const raw = axis === 'speed' ? timing : rec(rec(timing?.['resources'])?.[axis]);
  const unit = UNIT[axis];
  if (!raw || (unit !== undefined && raw['unit'] !== unit)) return undefined;
  const before = raw['before'];
  const after = raw['after'];
  const low = raw['low'];
  const high = raw['high'];
  const noise = raw['noise'];
  const samples = rec(raw['samples']);
  const base = samples?.['base'];
  const trial = samples?.['trial'];
  const control = samples?.['control'];
  if (!pos(before) || !pos(after) || !pos(low) || !pos(high) || low > high) return undefined;
  if (!series(base) || !series(trial) || !series(control)) return undefined;
  if (base.length !== trial.length || base.length !== control.length) return undefined;
  if (!close(median(base), before) || !close(median(trial), after)) return undefined;
  const center = before / after;
  if (!pos(center) || (low > center && !close(low, center)) || (high < center && !close(high, center)))
    return undefined;
  if (typeof noise !== 'number' || !Number.isFinite(noise) || noise < 0) return undefined;
  // The worker's control interval includes its observed median ratio.
  // A drift larger than the claimed noise contradicts that interval.
  if (Math.abs(before / median(control) - 1) > noise + 1e-10) return undefined;
  if (axis !== 'speed') {
    const elapsedBase = rec(timing?.['samples'])?.['base'];
    if (!series(elapsedBase) || elapsedBase.length !== base.length) return undefined;
    // Same floors as the worker verdict: one scheduler or GPU timer tick is not evidence.
    const floor = axis === 'cpu' ? 0.05 : axis === 'gpu' ? 5 : 0;
    if (Math.min(before, after, median(control)) < floor) return undefined;
    if (axis === 'gpu' && !pos(raw['windowMs'])) return undefined;
    const ratio = raw['ratio'];
    if (!pos(ratio) || !close(ratio, after / before)) return undefined;
  } else {
    const speedup = raw['speedup'];
    if (!pos(speedup) || !close(speedup, center)) return undefined;
  }
  const bound = Math.min(low, center);
  return { ratio: bound > 1 + noise ? bound : Math.min(bound, 1), point: center };
}

// `a` dominates `b` when its lower bound is at least as good on every axis and, on one axis,
// beyond the point estimate of `b`. Small differences can leave both candidates visible.
function dominates(axes: readonly Axis[], a: Candidate, b: Candidate): boolean {
  let clear = false;
  for (const axis of axes) {
    const x = a.ratios[axis];
    const y = b.ratios[axis];
    if (x === undefined || y === undefined || x < y) return false;
    if (x > (b.points[axis] ?? Infinity)) clear = true;
  }
  return clear;
}

/**
 * Pure, offline comparison of already filtered, passing attempts.
 * - An attempt is skipped (listed in `excluded`) unless every requested axis has a valid reading;
 *   an absent metric is never treated as 0 or as neutral.
 * - `score` is the geometric mean of the conservative ratios (equal weights). It is a ranking aid
 *   only, not a probability or a guaranteed percentage.
 * - Equal scores stay visible (ordered by ID) and name no `preferred`. `preferred` also needs a
 *   unique top score above 1. `rivals` lists alternatives it is not clearly separated from.
 *   Nothing is applied here.
 */
export function tradeoffs(attempts: readonly Attempt[], axes: readonly Axis[]): Tradeoffs {
  const unique = [...new Set<unknown>(axes)];
  const wanted = unique.filter(isAxis);
  const usable = wanted.length > 0 && wanted.length === unique.length && axes.length === unique.length;

  const seen = new Map<string, number>();
  for (const item of attempts) {
    const id = rec(item)?.['id'];
    if (typeof id === 'string') seen.set(id, (seen.get(id) ?? 0) + 1);
  }

  const excluded = new Set<string>();
  const pool: Candidate[] = [];
  for (const item of attempts) {
    const a = rec(item);
    const id = a?.['id'];
    if (typeof id !== 'string') continue;
    const result = rec(a?.['result']);
    const timing = rec(result?.['timing']);
    const ratios: Ratios = {};
    const points: Ratios = {};
    let sum = 0;
    let best = 0;
    let ok =
      usable &&
      /^[a-z0-9-]{1,48}$/i.test(id) &&
      seen.get(id) === 1 &&
      result?.['status'] === 'keep' &&
      rec(timing?.['recheck'])?.['agrees'] !== false &&
      (!timing?.['limits'] || rec(timing['limits'])?.['status'] === 'pass') &&
      (!result['suite'] || rec(result['suite'])?.['status'] === 'pass') &&
      ratioOf(timing, 'speed') !== undefined;
    for (const axis of ok ? wanted : []) {
      const r = ratioOf(timing, axis);
      if (!r) {
        ok = false;
        break;
      }
      ratios[axis] = r.ratio;
      points[axis] = r.point;
      sum += Math.log(r.ratio);
      best += Math.log(r.point);
    }
    if (ok) pool.push({ id, ratios, points, mean: sum / wanted.length, point: best / wanted.length });
    else excluded.add(id);
  }

  const key = (c: Candidate): number => Math.round(c.mean * 1e12) / 1e12;
  const ranked = pool
    .filter((c) => !pool.some((o) => o !== c && dominates(wanted, o, c)))
    .sort((a, b) => key(b) - key(a) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  const frontier = ranked.map((c) => ({ id: c.id, ratios: c.ratios, score: Math.exp(key(c)) }));

  const out: Tradeoffs = { axes: wanted, frontier, excluded: [...excluded].sort() };
  const [first, second] = frontier;
  const top = ranked[0];
  if (top && first && first.score > 1 && (!second || second.score < first.score)) {
    out.preferred = first.id;
    const rivals = ranked
      .slice(1)
      .filter((c) => c.point >= top.mean)
      .map((c) => c.id);
    if (rivals.length) out.rivals = rivals;
  }
  return out;
}
