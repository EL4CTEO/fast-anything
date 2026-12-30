import { test } from 'node:test';
import assert from 'node:assert/strict';
import { diagnosis } from '../dist/diagnosis.js';
import { visibleScan } from '../dist/engine/state.js';

function external(name, charged) {
  return {
    symbol: { file: 'src/tasks.py', name, line: 12 },
    known: true,
    sampled: true,
    pure: true,
    self: 0,
    share: 0,
    charged,
    total: charged,
    calls: 1,
    distinct: null,
  };
}

function report(hot, profileSeconds) {
  const scan = visibleScan({
    level: 'replay',
    profileSeconds,
    seconds: 0.5,
    hot,
    issues: [],
    notes: [],
  });
  return diagnosis({ session: 'fixed', scan }, 300).hot;
}

test('external work keeps its measured share when every project self sample is zero', () => {
  const small = external('small', 0.02);
  const large = external('large', 1.3);
  const anchor = { ...external('anchor', 0.01), self: 0.01, share: 0.005 };
  const rows = report([small, large], 2);
  assert.equal(rows[0].focus, 'src/tasks.py::large');
  assert.equal(rows[0].share, 0.65);
  assert.equal(rows[0].selfShare, 0);
  assert.equal(rows[1].share, 0.01);
  assert.deepEqual(report([small, large, anchor], 2).slice(0, 2), rows);
});

test('no external share is invented for missing, inconsistent or unsampled data', () => {
  const h = external('large', 1.3);
  for (const wall of [undefined, 0, -1, NaN, Infinity, 1]) assert.equal(report([h], wall)[0].share, 0);
  assert.equal(report([{ ...h, sampled: false }], 2)[0].share, 0);
  assert.equal(report([{ ...h, total: 0.1 }], 2)[0].share, 0);
});
