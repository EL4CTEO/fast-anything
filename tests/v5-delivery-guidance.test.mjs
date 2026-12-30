import assert from 'node:assert/strict';
import test from 'node:test';
import { catalog } from './actions.mjs';
import { homeFor, safeContinuations } from '../dist/console.js';
import { render } from '../dist/ui.js';
import { shortActions } from '../dist/mcp-routes.js';

const focus = { file: 'app.mjs', name: 'work', line: 1 };
const attempt = {
  id: 'a1',
  focus,
  choice: { kind: 'local', strategy: 'algorithm' },
  result: { status: 'keep', reason: 'Passed' },
};
const context = {
  opportunity: {
    focus,
    kind: 'hot-compute',
    evidence: 'Measured',
    suggestion: 'Try a change.',
    caution: '',
  },
  checks: [],
  constraints: [],
  alternatives: [],
};
const interrupted = (operation) => ({
  session: 's1',
  delivery: { operation, attempt: attempt.id, patch: 'abc' },
  confirmation: { status: 'passed', attempt: attempt.id, runs: 5 },
  ...(operation === 'undo' ? { applied: attempt.id } : {}),
});

test('all readable session views offer only recovery after interrupted apply or undo', async (t) => {
  const check = await catalog(t);
  for (const operation of ['apply', 'undo']) {
    for (const view of [
      { action: 'status', attempts: [attempt] },
      { action: 'diff', attempt, diff: '+ patch' },
      { action: 'report', attempts: [attempt] },
      { action: 'context', context },
    ]) {
      const result = check({ ...view, ...interrupted(operation) });
      assert.equal(result.outcome, 'inconclusive');
      assert.deepEqual(
        result.actions.map((a) => a.tool),
        ['fast_undo'],
      );
      assert.deepEqual(result.actions[0].args, { session: 's1' });
      assert.deepEqual(shortActions(result).actions[0].args, { session: 's1', compact: true });
      assert.deepEqual(safeContinuations(result), []);
      for (const details of [true, false]) {
        const text = render(result, details).replace(/\s+/g, ' ');
        assert.match(text, new RegExp('Interrupted ' + operation));
        assert.match(text, /undo --session s1/);
        assert.doesNotMatch(text, /confirmation does not establish a winner|project is unchanged/i);
      }
    }
  }
});

test('an active writer takes priority over recovery and the menu keeps the dedicated undo step', async (t) => {
  const check = await catalog(t);
  for (const operation of ['apply', 'undo']) {
    const saved = interrupted(operation);
    const busy = check({ action: 'status', busy: true, ...saved });
    assert.equal(busy.outcome, 'running');
    assert.deepEqual(
      busy.actions.map((a) => a.tool),
      ['fast_status'],
    );
    const { home, more } = homeFor(
      { ...saved, id: saved.session, attempts: [attempt], scan: { command: 'node app.mjs', hot: [] } },
      { git: false, scenario: false, checks: false },
    );
    assert.deepEqual(
      home.slice(0, 2).map((item) => item.value),
      ['status', 'undo'],
    );
    for (const item of [...home, ...more])
      assert.ok(!['apply', 'verify', 'prepare', 'go', 'plan'].includes(item.value));
  }
});
