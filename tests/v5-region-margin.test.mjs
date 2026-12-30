import { test } from 'node:test';
import assert from 'node:assert/strict';
import { diagnosis } from '../dist/diagnosis.js';
import { visibleScan } from '../dist/engine/state.js';

function region(charged, details = {}) {
  const symbol = { file: 'src/tasks.py', name: 'dispatch', line: 12 };
  const h = {
    symbol,
    sampled: true,
    known: true,
    self: 0.01,
    share: 0.005,
    charged,
    total: 0.8,
    calls: 5,
    pure: false,
  };
  const scan = visibleScan({
    level: 'replay',
    profileSeconds: 2,
    seconds: 0.5,
    gain: 0.03,
    hot: [h],
    issues: [{ kind: 'hot-compute', targets: [symbol], share: 0.4 }],
    notes: [],
    stdoutChecks: { profile: true },
    ...details,
  });
  return diagnosis({ session: 'fixed', scan }, 300);
}

test('a region can merit inspection even if local work is below the gain target', () => {
  const d = region(0.02);
  assert.equal(d.hot[0].share, 0.4);
  assert.equal(d.hot[0].selfShare, 0.005);
  assert.match(d.hot[0].evidence, /Local and library samples below 3\.0% target\. Trace callees first/);
  assert.match(d.hot[0].check, /Preserve/);
  assert.equal(d.actions[0].tool, 'fast_verify');
});

test('the local margin uses all charged work and skips incomplete profiles', () => {
  for (const d of [
    region(0.08),
    region(0.06),
    region(undefined),
    region(0.02, { quick: true }),
    region(0.02, { gain: 0.5 }),
    region(0.02, { profileSeconds: undefined }),
    region(0.02, { stdoutChecks: { profile: false } }),
  ])
    assert.doesNotMatch(d.hot[0].evidence, /Trace callees first/);
});
