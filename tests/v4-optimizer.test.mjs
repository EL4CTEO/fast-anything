import assert from 'node:assert/strict';
import { test } from 'node:test';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { Engine } from '../dist/engine.js';
import { choose, experiments, recombine, searchSettings } from '../dist/optimizer.js';
import { plan } from '../dist/planner.js';
import { compact } from '../dist/compact.js';

const root = mkdtempSync(join(tmpdir(), 'fa optimizer v4 '));
process.env.FAST_ANYTHING_HOME = join(root, 'artifacts');
test.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
const rule = (name, line = 1) => ({ id: name, title: name, strategy: name, line, reason: 'test' });
function trial(id, low, ratio, status = 'keep', kind = 'local') {
  const choice = {
    language: kind === 'local' ? 'typescript' : 'rust',
    kind,
    available: true,
    strategy: id,
    rewrite: rule(id),
  };
  return {
    id,
    choice,
    implementation: 'builtin',
    focus: { file: 'app.ts', name: id, line: 1 },
    result: { status, timing: { low, high: low + 0.15, memoryRatio: ratio, speedup: low + 0.05 } },
  };
}

test('every goal uses the same evidence gate and the current comparison only', () => {
  const fast = trial('fast', 3, 2),
    balanced = trial('middle', 2.8, 0.85),
    lean = trial('lean', 1.2, 0.7);
  const attempts = [
    trial('older', 8, 0.2),
    fast,
    balanced,
    lean,
    trial('reject', 20, 0.01, 'rejected'),
    trial('unclear', 30, 0.01, 'inconclusive'),
    { id: 'empty', result: { status: 'keep' } },
  ];
  const s = { attempts, comparison: attempts.slice(1).map((a) => a.id) };
  for (const [goal, id] of [
    ['speed', 'fast'],
    ['memory', 'lean'],
    ['balanced', 'middle'],
  ]) {
    s.search = { goal };
    assert.equal(choose(s).id, id);
    assert.equal(choose({ ...s, comparison: [] }), undefined);
    assert.equal(choose({ ...s, comparison: ['reject', 'unclear', 'empty'] }), undefined);
  }
  assert.equal(
    choose({ attempts: [trial('unknown', 2, undefined), lean], search: { goal: 'memory' } }).id,
    'lean',
  );
  const port = trial('r', 3.1, 1, 'keep', 'port');
  assert.equal(choose({ attempts: [fast, port] }).id, fast.id);
  assert.equal(choose({ attempts: [lean, port] }).id, port.id);
  assert.deepEqual(
    attempts.map((t) => t.id),
    ['older', 'fast', 'middle', 'lean', 'reject', 'unclear', 'empty'],
  );
});

test('plans diversify measured sites first, keep fixed scope and deduplicate equivalent bundles', () => {
  const hot = ['alpha', 'beta', 'gamma', 'cold'].map((name, i) => ({
    symbol: { file: 'app.ts', name, line: i * 5 + 1 },
    known: true,
    self: i === 3 ? 0 : 3 - i,
    share: i === 3 ? 0 : (3 - i) / 6,
    calls: i === 3 ? 0 : 10,
    rewrites: [rule('index', i + 1), rule('accumulate', i + 2)],
  }));
  const scan = { level: 'replay', hot, issues: [], notes: [], ports: false };
  const first = plan(scan, root, { mode: 'native' });
  const list = experiments(scan, root, { mode: 'native', deep: true }, first);
  assert.equal(list.length, 7);
  assert.deepEqual(
    list[0].plan.additional.map((h) => h.focus.name),
    ['beta', 'gamma'],
  );
  assert.deepEqual(
    list.slice(1, 4).map((t) => t.plan.focus.name),
    ['alpha', 'beta', 'gamma'],
  );
  assert.equal(
    list.some((t) => t.plan.focus.name === 'cold'),
    false,
  );
  const fixed = experiments(scan, root, { mode: 'native', focus: 'alpha' }, first);
  assert.deepEqual(
    fixed.map((t) => t.choice.rewrite.id),
    ['index', 'accumulate'],
  );
  assert.ok(fixed.every((t) => !t.plan.additional && t.plan.focus.name === 'alpha'));
  assert.equal(searchSettings({ deep: true }).limit, 6);
  assert.equal(searchSettings({ deep: false, budget: 7, limit: 2 }).budget, 7);
  const results = list.slice(1, 4).map(({ choice, plan: p }, i) => ({
    ...trial('a' + i, 3 - i, 0.9),
    choice,
    focus: p.focus,
  }));
  assert.equal(recombine(results, list), undefined);
  results[1].result.status = 'rejected';
  const subset = recombine(results, list);
  assert.equal(subset.plan.focus.name, 'alpha');
  assert.deepEqual(
    subset.plan.additional.map((t) => t.focus.name),
    ['gamma'],
  );
  assert.equal(recombine(results, [...list, subset]), undefined);
  results[2].implementation = 'editor';
  assert.equal(recombine(results, list), undefined);
});

test(
  'expiration during scan cancels the command and releases the session lock',
  { timeout: 45000 },
  async () => {
    const dir = join(root, 'deadline');
    mkdirSync(dir);
    writeFileSync(join(dir, 'app.cjs'), 'setTimeout(()=>console.log("done"),60000)');
    const engine = new Engine(dir);
    const r = await engine.execute('optimize', {
      budget: 1,
      whole: true,
      mode: 'native',
      argv: [process.execPath, 'app.cjs'],
    });
    assert.equal(r.search.stop, 'budget');
    assert.equal(r.search.tried, 0);
    assert.ok(r.search.elapsed < 30);
    assert.equal(r.winner, undefined);
    assert.equal(engine.vault.hasWriter(), false);
    assert.deepEqual(engine.vault.list(), []);
    assert.equal(readdirSync(engine.vault.home).filter((file) => file === 'session.lock').length, 0);
    await assert.rejects(engine.execute('go', { deep: true }), /optimize/);
  },
);

test(
  'a budgeted optimization leaves the project alone and saves a consistent verdict',
  { timeout: 190000 },
  async () => {
    const dir = join(root, 'dispatch');
    cpSync(resolve('examples/v4-dispatch'), dir, { recursive: true });
    const file = join(dir, 'manifest.mjs');
    const bytes = readFileSync(file);
    const e = new Engine(dir);
    const r = await e.execute('optimize', {
      budget: 150,
      limit: 1,
      goal: 'balanced',
      mode: 'native',
      runs: 3,
    });
    assert.equal(r.search.tried, 1, JSON.stringify(r.search));
    assert.ok(['limit', 'exhausted'].includes(r.search.stop), r.search.stop);
    const trial = r.attempts[0];
    assert.equal(trial.choice.rewrite.id, 'reduce-append');
    assert.ok(trial.result.replay?.recorded > 0, trial.result.reason);
    assert.ok(trial.result.timing, trial.result.reason);
    assert.equal(trial.result.timing.samples.trial.length, 3);
    assert.equal(r.search.goal, 'balanced');
    assert.deepEqual(compact(r).search, r.search);
    assert.deepEqual((await e.execute('status', { session: r.session })).search, r.search);
    assert.deepEqual(readFileSync(file), bytes);
    if (r.winner) {
      assert.equal(trial.result.status, 'keep');
      const d = await e.execute('diff', { session: r.session });
      assert.ok(JSON.stringify(d).includes('manifest.mjs'));
      await e.execute('apply', { session: r.session });
      assert.notDeepEqual(readFileSync(file), bytes);
      await e.execute('undo', { session: r.session });
      assert.deepEqual(readFileSync(file), bytes);
    } else {
      assert.equal(trial.result.status, 'inconclusive');
      await assert.rejects(
        e.execute('apply', { session: r.session }),
        /No verified change to apply|is not the verified change/,
      );
    }
  },
);
