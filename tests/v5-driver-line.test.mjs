import { test } from 'node:test';
import assert from 'node:assert/strict';
import { visibleScan } from '../dist/engine/state.js';
import { diagnosis } from '../dist/diagnosis.js';
import { driverLine } from '../dist/python/driver-line.js';

const argv = ['python', '-B', '.\\bench.py', 'private-input'];
const module = {
  symbol: { file: 'bench.py', name: '<module>', line: 1 },
  known: false,
  sampled: true,
  self: 0,
  share: 0,
  charged: 1.23,
  total: 1.69,
  lines: [
    [28, 0.62844],
    [30, 0.08],
  ],
};
const scan = {
  level: 'replay',
  seconds: 4,
  profileSeconds: 1.93,
  interval: 0.006,
  account: [{ kind: 'top-level', share: 0.63 }],
  stdoutChecks: { profile: true, census: true },
  notes: ['first', 'second'],
  issues: [],
  hot: [module],
};

test('a dominant driver line survives truncation without displacing an editable function', () => {
  const hot = Array.from({ length: 14 }, (_, i) => ({
    symbol: { file: 'app.py', line: 1, name: 'job' + i },
    known: true,
    sampled: true,
    self: 0.01,
    total: 0.01,
    share: 0.005,
  }));
  const data = { ...scan, hot: [...hot, module] };
  const view = (argv) => diagnosis({ session: 'fixed', scan: visibleScan(data, undefined, argv) }, 90);
  const before = view(undefined);
  const after = view(argv);
  assert.match(after.warnings[0], /bench\.py:28.*62\.8% of profiled time including calls.*outside/);
  assert.equal(after.warnings.length, 2);
  assert.doesNotMatch(JSON.stringify(after), /private-input/);
  assert.deepEqual(after.hot, before.hot);
  assert.deepEqual(after.actions, before.actions);
  assert.deepEqual(data.notes, ['first', 'second']);
});

test('skip unsupported frames, ambiguous drivers, weak or overlapping line evidence and output changes', () => {
  for (const extra of [
    { level: 'workload' },
    { callReplay: {} },
    { stdoutChecks: {} },
    { stdoutChecks: { profile: true, census: false } },
    { stdoutChecks: { profile: false } },
    { interval: undefined },
    { interval: 0.09 },
    { profileSeconds: undefined },
    { account: [{ kind: 'loading', share: 0.8 }] },
    { hot: [module, module] },
    ...[
      { sampled: false },
      { charged: 0.2 },
      { charged: undefined },
      { total: 2 },
      { total: 1.92, charged: 0.97, lines: [[28, 0.51]] },
      { lines: [[0, 0.6]] },
      { lines: [[28, 0.4]] },
      { lines: [[28, 0.99]] },
      { symbol: { ...module.symbol, name: 'work' } },
    ].map((details) => ({ hot: [{ ...module, ...details }] })),
  ])
    assert.equal(driverLine({ ...scan, ...extra }, argv), undefined);
  for (const args of [
    ['node', 'bench.py'],
    ['python', '-m', 'app', 'bench.py'],
    ['python', 'other.py', 'bench.py'],
  ])
    assert.equal(driverLine(scan, args), undefined);
  for (const file of ['../bench.py', '/bench.py', 'C:/bench.py', 'tests/bench.py', 'bench.js', 'lib.py']) {
    const row = { ...module, symbol: { ...module.symbol, file } };
    assert.equal(driverLine({ ...scan, hot: [row] }, ['python', file]), undefined);
  }
});
