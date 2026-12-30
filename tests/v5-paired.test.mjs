import assert from 'node:assert/strict';
import test from 'node:test';
import { choose } from '../dist/optimizer.js';
import { Vault } from '../dist/workspace.js';
import {
  PAIRED_LEVEL,
  loadSlope,
  odds,
  recheckLabel,
  recheckTime,
  recountRounds,
  winChance,
} from '../dist/calibration.js';
import { loadNote, uncertainTiming } from '../dist/meta.js';
import { shortAnswer } from '../dist/compact.js';
import { distribution } from '../dist/report-timing.js';
import { trial as showTrial } from '../dist/views/trial.js';

// A machine that runs at a different speed in every round. Inside a round the three runs are close.
const speed = [1.0, 2.2, 0.7, 1.6, 3.0, 0.9, 1.3];
const median = (values) => values.toSorted((a, b) => a - b)[Math.floor(values.length / 2)];
function session(candidate, { wins = undefined, proves = undefined } = {}) {
  const base = speed.map((s) => s);
  const control = speed.map((s) => s * 1.01);
  const trial = speed.map(candidate);
  const counted = trial.filter((t, i) => t / 0.97 < Math.min(base[i], control[i])).length;
  const chance = winChance(speed.length, wins ?? counted);
  return {
    goal: 'speed',
    minGain: 0.03,
    before: median(base),
    after: median(trial),
    speedup: median(base) / median(trial),
    // What the worker's interval said: far too wide to clear the bar on such a machine.
    low: 0.6,
    high: 2.4,
    noise: 0.4,
    memoryRatio: 1,
    samples: { base, trial, control },
    paired: {
      rounds: speed.length,
      wins: wins ?? counted,
      chance,
      level: PAIRED_LEVEL,
      proves: proves ?? chance <= PAIRED_LEVEL,
      order: 'drawn',
      orderSeed: '00000000000004d2',
    },
  };
}

test('the chance of winning rounds by luck is the binomial tail at one third', () => {
  assert.equal(winChance(7, 0), 1);
  assert.ok(Math.abs(winChance(7, 7) - 1 / 2187) < 1e-15);
  assert.ok(Math.abs(winChance(7, 6) - 15 / 2187) < 1e-15);
  assert.equal(winChance(5, 6), 0);
  // How many wins are proof at each length. Six rounds can never be; seven need a clean sweep.
  const needed = (n) => {
    for (let w = 0; w <= n; w++) if (winChance(n, w) <= PAIRED_LEVEL) return w;
  };
  assert.deepEqual([5, 6, 7, 9, 10, 21, 100].map(needed), [undefined, undefined, 7, 9, 9, 15, 50]);
  assert.equal(odds(1 / 2187), '1 in 2,187');
  assert.equal(odds(0.25), '25%');
});

test('a sweep of the rounds is kept where the interval cannot tell, and the recount agrees', () => {
  const t = session((s) => s / 1.12);
  assert.deepEqual([t.paired.wins, t.paired.proves], [7, true]);
  const counted = recountRounds(t);
  assert.deepEqual([counted.rounds, counted.wins, counted.proves, counted.matches], [7, 7, true, true]);
  const check = recheckTime(t);
  // The exact interval is as wide as the worker's, so only the rounds pass.
  assert.ok(check.low < 1.03 && check.paired.proves);
  assert.ok(check.passesTimeThreshold && check.agrees);
  assert.match(recheckLabel(check), /Rounds cleared the timing threshold · won 7 of 7, recounted/);
});

test('an interval win can also pass the paired recount without needing it', () => {
  const t = intervalWin(7);
  const check = recheckTime(t);
  assert.equal(t.paired.proves, false);
  assert.ok(check.agrees && check.paired.matches && check.paired.proves);
  assert.equal(check.paired.decided, false);
  assert.match(recheckLabel(check, t), /The rounds agree/);
});

test('passing a timing check alone does not announce a kept patch', () => {
  const t = session((s) => s / 1.12, { proves: false });
  const check = recheckTime(t);
  assert.ok(check.paired.decided && !check.agrees);
  assert.doesNotMatch(recheckLabel(check, t), /\bkept\b/i);
  // A later review can reject a patch even when the worker accepted its timing.
  assert.doesNotMatch(
    distribution(
      session((s) => s / 1.12),
      false,
    ),
    /change was kept/,
  );
});

// Other programs come and go: every run is slower by what they took. The gain is 9% everywhere.
function busySession(change = {}) {
  const jump = [0.4, 0.51, 0.45, 0.53, 0.42, 0.49, 0.47, 0.41, 0.52];
  const share = (i, side) => jump[(4 * i + 5 * side + i * side) % jump.length];
  const wobble = (i, side) => ((i * 7 + side * 3) % 5) / 400;
  const time = (side, own) => jump.map((_, i) => own * Math.exp(share(i, side) + wobble(i, side)));
  const [base, trial, control] = [time(0, 1), time(1, 0.91), time(2, 1)];
  const load = Object.fromEntries(
    ['base', 'trial', 'control'].map((name, side) => [name, jump.map((_, i) => share(i, side))]),
  );
  const slope = loadSlope([base, trial, control], [load.base, load.trial, load.control]);
  const t = session((s) => s);
  Object.assign(t, {
    before: median(base),
    after: median(trial),
    speedup: median(base) / median(trial),
    samples: { base, trial, control },
    paired: {
      ...t.paired,
      rounds: 9,
      wins: 9,
      chance: winChance(9, 9),
      proves: true,
      load: { slope, agrees: true, ...load },
    },
  });
  Object.assign(t.paired.load, change);
  return t;
}

test('rounds read at the same load are counted again from the saved loads', () => {
  const t = busySession();
  const { slope } = t.paired.load;
  assert.ok(Math.abs(slope - 1) < 0.1, String(slope));
  const raw = t.samples.trial.filter(
    (x, i) => x / 0.97 < Math.min(t.samples.base[i], t.samples.control[i]),
  ).length;
  assert.ok(raw < 9, 'the times as they are do not sweep the rounds: ' + raw);
  const counted = recountRounds(t);
  assert.deepEqual([counted.wins, counted.matches], [9, true]);
  // The loads, the slope and what the plain times say must all be the worker's.
  assert.equal(recountRounds(busySession({ slope: slope + 0.01 })).matches, false);
  assert.equal(recountRounds(busySession({ agrees: false })).matches, false);
  assert.equal(recountRounds(busySession({ base: t.paired.load.base.map(() => 0.4) })).matches, false);
  assert.equal(recountRounds(busySession({ trial: [0.4] })), undefined);
  assert.equal(recountRounds(busySession({ trial: t.paired.load.trial.map(() => 2) })), undefined);
  assert.equal(recountRounds(busySession({ trial: t.paired.load.trial.map(String) })), undefined);
  assert.equal(recountRounds(busySession({ slope: String(slope) })), undefined);
  const partial = busySession();
  delete partial.paired.load.base[2];
  assert.equal(recountRounds(partial), undefined);
});

test('compact evidence and reports distinguish raw wins from wins adjusted for load', () => {
  const timing = busySession();
  const trial = kept(timing);
  const saved = structuredClone(timing);
  const raw = timing.samples.trial.filter(
    (value, i) => value < 0.97 * Math.min(timing.samples.base[i], timing.samples.control[i]),
  ).length;
  assert.ok(raw < 9);
  const compact = () => shortAnswer({ action: 'status', attempts: [trial] }).attempts[0].timing.paired;
  const { wins, rounds, loadAdjusted, rawWins, load } = compact();
  assert.deepEqual([wins, rounds, loadAdjusted, rawWins, load], [9, 9, true, raw, undefined]);
  const note = new RegExp('adjusted for machine load, ' + raw + ' before adjustment');
  assert.match(distribution(timing, true), note);
  assert.match(recheckLabel(timing.recheck, timing), note);
  assert.match(
    uncertainTiming({
      status: 'inconclusive',
      reason: 'gain did not clear noise and minimum gain',
      timing,
    }).message,
    note,
  );
  assert.deepEqual(timing, saved);
  assert.equal(loadNote(session((s) => s)), '');
  delete timing.samples.control[3];
  assert.equal(compact().rawWins, undefined);
  assert.equal(loadNote(timing), ' (adjusted for machine load)');
});

test('the raw count excludes ties at the saving threshold and preserves zero wins', () => {
  const timing = busySession();
  timing.minGain = 0.5;
  timing.samples.control.fill(2);
  timing.samples.base.fill(3);
  timing.samples.trial.fill(1);
  assert.equal(loadNote(timing), ' (adjusted for machine load, 0 before adjustment)');
  timing.samples.trial[4] = 0.99;
  assert.equal(loadNote(timing), ' (adjusted for machine load, 1 before adjustment)');
  timing.minGain = NaN;
  assert.equal(loadNote(timing), ' (adjusted for machine load)');
});

test('a result from before paired rounds existed is judged on its interval alone', () => {
  const t = session((s) => s / 1.12);
  delete t.paired;
  assert.equal(recountRounds(t), undefined);
  const check = recheckTime(t);
  assert.ok(!check.passesTimeThreshold && check.agrees && check.paired === undefined);
});

test('a round count that the saved runs do not give is never trusted', () => {
  // Two rounds lost to a hiccup: five wins, yet the result claims a sweep.
  const forged = session((s, i) => (i < 2 ? s * 1.4 : s / 1.12), { wins: 7, proves: true });
  const check = recheckTime(forged);
  assert.deepEqual([check.paired.wins, check.paired.matches, check.paired.proves], [5, false, false]);
  assert.ok(!check.passesTimeThreshold && !check.agrees);
  // The right count with a false claim of proof disagrees too.
  const claimed = session((s, i) => (i < 2 ? s * 1.4 : s / 1.12), { proves: true });
  const again = recheckTime(claimed);
  assert.ok(again.paired.matches && !again.paired.proves && !again.passesTimeThreshold && !again.agrees);
  // And a looser level than the product's is not accepted.
  const loose = session((s) => s / 1.12);
  loose.paired.level = 0.05;
  assert.ok(!recheckTime(loose).agrees);
});

test('rounds taken in an order that was not drawn for the session prove nothing', () => {
  const fixed = session((s) => s / 1.12, { proves: false });
  fixed.paired.order = 'fixed';
  const check = recheckTime(fixed);
  assert.ok(check.paired.matches && !check.paired.proves && !check.passesTimeThreshold && check.agrees);
  // A result that claims proof on a fixed order is refused.
  const claimed = session((s) => s / 1.12);
  claimed.paired.order = 'fixed';
  assert.ok(!recheckTime(claimed).agrees);
  // So is one from a worker that did not say how the order was made.
  const silent = session((s) => s / 1.12);
  delete silent.paired.order;
  assert.ok(!recheckTime(silent).agrees);
});

test('fixed orders report descriptive counts in the terminal and compact JSON', () => {
  const timing = intervalWin(7);
  timing.paired.order = 'fixed';
  const a = kept(timing);
  a.choice = { kind: 'local', language: 'typescript', strategy: 'algorithm' };
  const text = showTrial(a, undefined, true);
  assert.match(text, /descriptive/);
  assert.doesNotMatch(text, /luck at most/);
  const compact = shortAnswer({ action: 'status', attempts: [a] });
  assert.equal(compact.attempts[0].timing.paired.order, 'fixed');
  assert.equal(compact.attempts[0].timing.paired.chance, undefined);
  assert.equal(compact.attempts[0].timing.paired.proves, false);
});

test('only a recorded draw can support odds or a suggestion to extend a close trial', () => {
  const timing = session((s) => s / 1.12);
  const a = kept(timing);
  a.choice = { kind: 'local', language: 'typescript', strategy: 'algorithm' };
  const compact = () => shortAnswer({ action: 'status', attempts: [a] }).attempts[0].timing.paired;
  const report = () => distribution(timing, true);
  const terminal = () => showTrial(a, undefined, true);
  const next = () =>
    uncertainTiming({
      status: 'inconclusive',
      reason: 'gain did not clear noise and minimum gain',
      timing,
    });
  assert.ok(Math.abs(compact().chance - timing.paired.chance) < 1e-8);
  assert.match(report(), /1 in 2,187/);
  assert.match(terminal(), /1 in 2,187/);
  assert.equal(next().promising, true);
  for (const [order, orderSeed] of [
    ['fixed', '00000000000004d2'],
    ['drawn', undefined],
    ['drawn', 'x'],
    [undefined, '00000000000004d2'],
  ]) {
    Object.assign(timing.paired, { order, orderSeed });
    assert.equal(compact().chance, undefined);
    assert.equal(compact().proves, false);
    assert.doesNotMatch(report(), /1 in 2,187|the count cleared/);
    assert.doesNotMatch(terminal(), /1 in 2,187|kept by rounds/);
    assert.equal(next().promising, false);
  }
});

test('a win needs the whole minimum gain against both runs of the original', () => {
  // 2% faster in every round: a real difference, but under the 3% worth having.
  const small = session((s) => s / 1.02);
  assert.deepEqual([small.paired.wins, small.paired.proves], [0, false]);
  const check = recheckTime(small);
  assert.ok(!check.passesTimeThreshold && check.agrees);
  // Unusable runs are never counted.
  const broken = session((s) => s / 1.12);
  broken.samples.trial[3] = 0;
  assert.equal(recountRounds(broken), undefined);
});

test('an inconclusive result says how the rounds went and when more runs are worth it', () => {
  const near = session((s, i) => (i < 2 ? s * 1.4 : s / 1.12));
  const note = uncertainTiming({
    status: 'inconclusive',
    reason: 'gain did not clear noise and minimum gain',
    timing: near,
  });
  assert.match(note.message, /won 5 of 7 paired rounds/);
  assert.equal(note.promising, true);
});

function kept(timing) {
  const recheck = recheckTime(timing);
  if (recheck) timing.recheck = recheck;
  return { id: 'a1', choice: { kind: 'local' }, result: { status: 'keep', timing } };
}

function intervalWin(n) {
  const t = session((s) => s / 2);
  Object.assign(t, {
    before: 1,
    after: 0.5,
    low: 2,
    high: 2,
    noise: 0.005,
    samples: { base: Array(n).fill(1), control: Array(n).fill(1), trial: Array(n).fill(0.5) },
  });
  Object.assign(t.paired, { rounds: n, wins: n, chance: winChance(n, n), proves: false });
  return t;
}

test('a drawn-order proof requires the order seed written by the worker', () => {
  for (const seed of [undefined, null, 123, 'abcd', 'x'.repeat(16), 'a'.repeat(17)]) {
    const t = session((s) => s / 1.12);
    t.paired.orderSeed = seed;
    assert.equal(recountRounds(t).proves, false);
    assert.equal(recheckTime(t).agrees, false);
  }
});

test('missing samples, sparse rows and invalid lengths cannot be recounted', () => {
  for (const damage of [
    (t) => delete t.samples,
    (t) => delete t.samples.base,
    (t) => delete t.samples.control[2],
    (t) => (t.minGain = '0.03'),
  ]) {
    const t = intervalWin(7);
    damage(t);
    assert.equal(recountRounds(t), undefined);
    assert.equal(recheckTime(t), undefined);
  }
  assert.equal(recountRounds(intervalWin(101)), undefined);
});

test('selection recounts the saved runs and checks the original timing evidence', () => {
  const a = kept(session((s) => s / 1.12));
  assert.equal(choose({ attempts: [a] }), a);
  for (const damage of [
    (t) => (t.samples.trial = [...t.samples.base]),
    (t) => t.samples.control.pop(),
    (t) => (t.samples.base[0] = 0),
    (t) => delete t.samples,
    (t) => (t.speedup *= 2),
    (t) => t.paired.wins--,
    (t) => (t.paired.order = 'fixed'),
    (t) => (t.paired.proves = false),
    (t) => (t.settled = { after: 7, planned: 21, test: 'exact-permutation', chance: 0.0001 }),
    (t) => delete t.paired,
    (t) => delete t.recheck,
    (t) => (t.recheck.passesTimeThreshold = false),
    (t) => (t.recheck.paired.matches = false),
    (t) => (t.recheck.low *= 2),
  ]) {
    const damaged = structuredClone(a);
    damage(damaged.result.timing);
    assert.equal(choose({ attempts: [damaged] })?.id, undefined, String(damage));
  }
});

test('an interval win also needs matching counts, even outside the exact bootstrap range', () => {
  for (const n of [7, 35]) {
    const t = intervalWin(n);
    t.paired.order = 'fixed';
    const a = kept(t);
    assert.equal(choose({ attempts: [a] }), a);
    for (const damage of [
      (t) => (t.paired.proves = true),
      (t) => (t.paired.chance = 0),
      (t) => (t.paired.low = '2'),
      (t) => (t.paired.chance *= 2),
      (t) => t.paired.wins--,
      (t) => (t.low = 1),
      (t) => t.samples.base.pop(),
    ]) {
      const damaged = structuredClone(a);
      damage(damaged.result.timing);
      assert.equal(choose({ attempts: [damaged] })?.id, undefined, String(damage));
    }
  }
});

test('an old interval winner still qualifies while its stored exact check holds', () => {
  const t = intervalWin(7);
  delete t.paired;
  const legacy = kept(t);
  const s = { attempts: [legacy] };
  assert.equal(choose(s), legacy);
  t.samples.trial.fill(2);
  assert.equal(choose(s), undefined);
  const early = kept({ low: 2 });
  assert.equal(choose({ attempts: [early] }), early);
});

test('a long drawn session has an exact recount and retains earlier paired-only evidence', () => {
  const t = session((s) => s / 1.12);
  for (const [side, row] of Object.entries(t.samples)) t.samples[side] = Array(5).fill(row).flat();
  Object.assign(t.paired, { rounds: 35, wins: 35, chance: winChance(35, 35) });
  const a = kept(t);
  assert.equal(t.recheck.method, 'exact-median-bootstrap');
  assert.equal(t.recheck.agrees, true);
  assert.equal(t.recheck.paired.decided, true);
  assert.equal(choose({ attempts: [a] }), a);
  const damaged = structuredClone(a);
  damaged.result.timing.recheck.high += 0.1;
  assert.equal(choose({ attempts: [damaged] }), undefined);
  // Sessions saved before the extended recount had only the paired record.
  delete t.recheck;
  assert.equal(t.recheck, undefined);
  assert.equal(choose({ attempts: [a] }), a);
  delete t.paired.orderSeed;
  assert.equal(choose({ attempts: [a] }), undefined);
});

test('apply checks the saved proof before opening a file and still allows recovery by undo', () => {
  const a = kept(session((s) => s / 1.12));
  a.result.timing.samples.trial.fill(3);
  const vault = {
    dir: () => {
      throw new Error('opened the session');
    },
  };
  const files = { 'app.js': ['a'.repeat(64), 'b'.repeat(64)] };
  const deliver = (undo) => Vault.prototype.deliver.call(vault, {}, { ...a, patch: 'abc', files }, undo);
  assert.throws(() => deliver(false), /verified winners/);
  assert.throws(() => deliver(true), /opened the session/);
});
