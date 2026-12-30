import { strict as assert } from 'node:assert';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { Engine } from '../dist/engine.js';
import { inherited, requestedGoal } from '../dist/engine/state.js';
import { choose, objective } from '../dist/optimizer.js';

test('a different minimum saving cannot inherit a winner with incompatible evidence', () => {
  const attempt = (id, low, minGain) => ({
    id,
    choice: { kind: 'local' },
    result: { status: 'keep', timing: { low, high: low + 0.1, minGain } },
  });
  const a = attempt('older', 1.1, 0.01);
  const b = attempt('current', 1.5, 0.25);
  const s = { objective: { goal: 'speed', gain: 0.25 }, attempts: [a] };
  assert.equal(choose(s), undefined);
  s.attempts.push(b);
  assert.equal(choose(s)?.id, b.id);
  assert.equal(choose({ ...s, objective: { goal: 'speed', gain: 0 } }), undefined);
  assert.equal(choose({ ...s, objective: undefined, request: { gain: 0.01 } })?.id, a.id);
  assert.equal(
    choose({ ...s, request: { gain: 0.01 } })?.id,
    b.id,
    'the current goal replaces the original request',
  );
  assert.equal(choose({ ...s, search: { goal: 'speed', gain: 0.01 } }), undefined);
  assert.equal(choose({ ...s, attempts: [{ ...b, objective: { goal: 'speed', gain: 0 } }] }), undefined);
  // A legacy session with no explicit threshold still uses its worker verdict.
  assert.equal(choose({ ...s, objective: undefined })?.id, b.id);
});

test('zero is an explicit threshold, and the active threshold survives changing resource', () => {
  const current = objective({ goal: 'cpu', gain: 0.12 });
  assert.equal(requestedGoal(current, { goal: 'speed' }).gain, 0.12);
  assert.equal(requestedGoal(current, { gain: 0 }).gain, 0);
  assert.equal(inherited({ request: { gain: 0.17 }, objective: { goal: 'speed' } }).gain, 0.17);
});

test(
  'resumed optimize and verify send the current minimum saving to the real worker',
  { timeout: 240000 },
  async (t) => {
    const home = mkdtempSync(join(tmpdir(), 'fa-gain-'));
    const root = join(home, 'app');
    mkdirSync(root);
    const old = process.env.FAST_ANYTHING_HOME;
    process.env.FAST_ANYTHING_HOME = join(home, 'home');
    t.after(() => {
      if (old === undefined) delete process.env.FAST_ANYTHING_HOME;
      else process.env.FAST_ANYTHING_HOME = old;
      rmSync(home, { recursive: true, force: true, maxRetries: 5 });
    });
    writeFileSync(join(root, 'lib.mjs'), 'export function answer() { return 42; }\n');
    writeFileSync(join(root, 'bench.mjs'), "import {answer} from './lib.mjs'; console.log(answer());\n");
    const engine = new Engine(root);
    const { session } = await engine.execute('scan', {
      whole: true,
      argv: [process.execPath, 'bench.mjs'],
      gain: 0.01,
    });
    const scope = { session, mode: 'native', focus: 'lib.mjs' };
    const draft = await engine.execute('optimize', { ...scope, limit: 1, budget: 180, gain: 0.91 });
    assert.ok(draft.workspace);
    writeFileSync(join(draft.workspace, 'lib.mjs'), 'export function answer() { return 40 + 2; }\n');
    const verify = async (args = {}) => {
      const checked = await engine.execute('verify', {
        session,
        attempt: draft.attempt.id,
        runs: 3,
        ...args,
      });
      assert.ok(checked.attempt.result.timing, checked.attempt.result.reason);
      return checked.attempt.result.timing.minGain;
    };
    assert.equal(await verify(), 0.91);
    assert.equal(await verify({ gain: 0.93 }), 0.93);
    await engine.execute('plan', { ...scope, gain: 0.32 });
    assert.equal((await engine.execute('status', { session })).objective.gain, 0.93);
    const extra = await engine.execute('prepare', scope);
    assert.equal(extra.attempt.objective.gain, 0.93);
    assert.equal(extra.search, undefined);
    assert.equal(await verify(), 0.93);
    await assert.rejects(engine.execute('apply', { session }), /No verified change to apply/);
  },
);
