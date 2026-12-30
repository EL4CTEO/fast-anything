import assert from 'node:assert/strict';
import test from 'node:test';
import { catalog } from './actions.mjs';

test('a function the workload never reached is not offered a retry', async (t) => {
  const check = await catalog(t);
  const focus = { name: 'baseUnique', file: 'lib.js', line: 3 };
  const reason =
    'no replayable calls were recorded for lib.js::baseUnique. Choose a function exercised by the workload, or scan with --whole to compare the entire command';
  const attempt = { id: 'a1', focus, result: { status: 'inconclusive', reason } };
  const view = check({ action: 'verify', session: 's1', attempt, attempts: [attempt] });
  assert.equal(view.outcome, 'inconclusive');
  assert.ok(!view.actions.some((a) => a.command === 'verify'), 'retrying the same function cannot help');
  assert.ok(view.actions.some((a) => a.command === 'plan' || a.command === 'context'));
  // Other inconclusive reasons may still be worth a retry.
  const flaky = {
    id: 'a1',
    focus,
    result: { status: 'inconclusive', reason: 'unstable or unavailable original' },
  };
  const again = check({ action: 'verify', session: 's1', attempt: flaky, attempts: [flaky] });
  assert.ok(again.actions.some((a) => a.command === 'verify'));
});
