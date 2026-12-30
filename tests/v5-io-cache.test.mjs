import assert from 'node:assert/strict';
import test from 'node:test';
import { plan } from '../dist/planner.js';

test('repeated reads can still lead to a batch trial without caching an effectful operation', () => {
  const symbol = { file: 'lib.js', name: 'request', line: 1 };
  const profile = {
    level: 'replay',
    seconds: 1,
    notes: [],
    ports: false,
    hot: [{ symbol, known: true, pure: false, share: 0.1, self: 0.1, total: 0.7, calls: 500, distinct: 1 }],
    issues: [{ kind: 'repeated-io', targets: [symbol], strategies: ['cache', 'batch-io'], share: 0.7 }],
  };
  const result = plan(profile, '.', { mode: 'native' });
  assert.equal(result.choices[0].strategy, 'batch-io');
  assert.ok(!result.choices.some((c) => c.strategy === 'cache'));
});
