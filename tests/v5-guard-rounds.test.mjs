import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { recountRounds, roundInterval } from '../dist/calibration.js';
import { judge } from '../dist/regression/index.js';

const median = (values) => values.toSorted((a, b) => a - b)[Math.floor(values.length / 2)];
// Every round at a speed of its own. The interval of the whole session is far too wide to say anything.
const speed = Array.from({ length: 21 }, (_, i) => 1 + ((i * 8) % 21) / 10);
function timing(by, drawn = true) {
  const base = [...speed];
  const control = speed.map((s) => s * 1.004);
  const trial = speed.map((s, i) => s * by * (1 + (i % 3) / 200));
  return {
    before: median(base),
    after: median(trial),
    speedup: median(base) / median(trial),
    low: 0.4,
    high: 1.9,
    noise: 0.5,
    memoryRatio: 1,
    minGain: 0,
    drawn,
    samples: { base, trial, control },
  };
}

test('a guard on a busy machine is answered by its rounds', () => {
  assert.equal(judge(timing(1), 0.05).status, 'pass');
  assert.equal(judge(timing(1.02), 0.05).status, 'pass');
  assert.equal(judge(timing(1.052), 0.05).status, 'inconclusive');
  const slower = judge(timing(1.3), 0.05);
  assert.equal(slower.status, 'regression');
  assert.match(slower.reason, /21 of 21 rounds/);
  // An order that is the same in every session proves nothing by rounds.
  assert.equal(judge(timing(1.3, false), 0.05).status, 'inconclusive');
});

test('the load of the machine explains rounds the times alone leave open', () => {
  const t = timing(1);
  // Another program slows the changed side down in the nine slowest rounds.
  const busy = speed.map((s) => (s > 2.15 ? 0.5 : 0));
  assert.equal(busy.filter(Boolean).length, 9);
  t.samples.trial = speed.map((s, i) => s * Math.exp(busy[i]));
  t.after = median(t.samples.trial);
  assert.equal(judge(t, 0.05).status, 'inconclusive');
  const quiet = speed.map(() => 0);
  t.load = { base: quiet, trial: busy, control: quiet };
  const verdict = judge(t, 0.05);
  assert.equal(verdict.status, 'pass');
  assert.match(verdict.reason, /21 of 21 .* same load/);
  t.load = { base: quiet, trial: busy.slice(1), control: quiet };
  assert.equal(judge(t, 0.05).status, 'inconclusive');
});

test('rounds do not keep a change whose own interval includes no gain', () => {
  const t = timing(1);
  t.minGain = 0.03;
  // Fifteen rounds won, six lost: enough for the count, and the sixth reading from below is a loss.
  t.samples.trial = speed.map((s, i) => s * (i < 15 ? 0.9 : 1.02));
  t.after = median(t.samples.trial);
  const { low, high } = roundInterval(t.samples);
  assert.ok(low < 1 && high > 1.1);
  t.paired = { rounds: 21, wins: 15, level: 0.0005, order: 'drawn', orderSeed: '00000000000004d2' };
  const lost = recountRounds({ ...t, paired: { ...t.paired, chance: 0, proves: false, low, high } });
  assert.equal(lost.wins, 15);
  assert.ok(lost.chance <= 0.0005);
  assert.equal(lost.proves, false);
  // One more round won puts the whole interval past no gain.
  t.samples.trial[15] = speed[15] * 0.9;
  t.after = median(t.samples.trial);
  const kept = recountRounds({ ...t, paired: { ...t.paired, wins: 16, proves: true } });
  assert.equal(kept.proves, true);
  assert.ok(roundInterval(t.samples).low > 1);
});
