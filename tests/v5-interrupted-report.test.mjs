import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { Engine } from '../dist/engine.js';
import { report } from '../dist/report.js';
import { Vault } from '../dist/workspace.js';

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'fa interrupted report '));
  const root = join(dir, 'project');
  mkdirSync(root);
  writeFileSync(join(root, 'app.mjs'), 'export function work(n) { return n; }\n');
  const prev = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(dir, 'sessions');
  t.after(() => {
    if (prev === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = prev;
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  });
  const focus = { file: 'app.mjs', name: 'work', line: 1 };
  const a = {
    id: 'a1',
    implementation: 'custom',
    focus,
    choice: { kind: 'local', language: 'javascript', strategy: 'algorithm', reason: 'Reduce work' },
  };
  const s = {
    root,
    created: '2026-12-01',
    request: { argv: ['node', 'app.mjs'], whole: true },
    scan: {
      command: 'node app.mjs',
      level: 'workload',
      workload: 'adhoc',
      seconds: 1,
      hot: [{ symbol: focus, known: true, self: 0, total: 0 }],
      issues: [],
      flame: [],
      languages: ['javascript'],
    },
    attempts: [a],
    currentAttempt: a.id,
  };
  return { dir, root, s, a };
}

test('a prepared draft with no patch does not describe edits as completed', (t) => {
  const { dir, s, a } = fixture(t);
  s.search = { tried: 0, stop: 'needs-edit' };
  for (const combined of [false, true]) {
    if (combined) a.additional = [{ focus: { file: 'util.mjs', name: 'util', line: 2 } }];
    const doc = readFileSync(report(s, dir), 'utf8');
    assert.match(doc, combined ? /Draft for 2 functions/ : /Draft for work/);
    assert.match(doc, /No patch saved/);
    assert.doesNotMatch(doc, /Combined changes|Custom change to|changed together|Review the saved patch/);
  }
});

test('whole-command reports count files in both a draft and a saved change', (t) => {
  const { dir, s, a } = fixture(t);
  a.focus.name = '[workload]';
  a.additional = [{ focus: { file: 'util.mjs', name: '[workload]', line: 1 } }];
  assert.match(readFileSync(report(s, dir), 'utf8'), /Draft for 2 files/);
  a.patch = 'abc';
  const doc = readFileSync(report(s, dir), 'utf8');
  assert.match(doc, /2 files changed together/);
  assert.doesNotMatch(doc, /2 functions changed together/);
});

for (const operation of ['apply', 'undo'])
  test('an interrupted ' + operation + ' takes precedence over the previous delivery state', (t) => {
    const { dir, s, a } = fixture(t);
    s[operation === 'apply' ? 'undone' : 'applied'] = a.id;
    s.delivery = { operation, attempt: a.id };
    s.confirmation = { status: 'passed', attempt: a.id };
    a.result = { status: 'keep', reason: 'Passed' };
    s.attempts.push({ ...a, id: 'a2' });
    s.currentAttempt = 'a2';
    const doc = readFileSync(report(s, dir, a.id), 'utf8');
    for (const text of [doc, readFileSync(join(dir, 'PROOF.md'), 'utf8')]) {
      assert.match(text, new RegExp('Interrupted ' + operation + '. Run undo'));
      assert.doesNotMatch(
        text,
        /Original files restored|Applied a1|outside the current comparison|saved confirmation does not establish/,
      );
    }
    const data = JSON.parse(readFileSync(join(dir, 'report.json'), 'utf8'));
    assert.equal(data.delivery.operation, operation);
    assert.equal(data.featured, a.id);
    assert.equal(data.winner, undefined);
  });

test('a live writer with a delivery intent is not reported as interrupted', async (t) => {
  const { root, s, a } = fixture(t);
  const engine = new Engine(root);
  const { id } = await engine.vault.snapshot();
  engine.vault.save({ ...s, id, delivery: { operation: 'apply', attempt: a.id } });
  await engine.vault.locked(async () => {
    const status = await engine.execute('status', { session: id });
    assert.equal(status.outcome, 'running');
    assert.equal(status.message, undefined);
  });
  const stopped = await engine.execute('status', { session: id });
  assert.match(stopped.message, /Interrupted apply/);
});

test('cancellation after saving a new draft refreshes the previous search report', async (t) => {
  const { root, s } = fixture(t);
  const stop = new AbortController();
  const engine = new Engine(root, () => {}, stop.signal);
  const { id, commit, tree, modules, state } = await engine.vault.snapshot();
  Object.assign(s, { id, commit, tree, modules });
  engine.vault.save(s);
  report(s, state);
  const save = Vault.prototype.save;
  t.mock.method(Vault.prototype, 'save', function (session) {
    save.call(this, session);
    if (session.currentAttempt === 'a2' && !stop.signal.aborted) {
      stop.abort();
      stop.signal.throwIfAborted();
    }
  });
  await assert.rejects(
    engine.execute('optimize', { session: id, focus: 'app.mjs', mode: 'native', limit: 1 }),
    { name: 'AbortError' },
  );
  const data = JSON.parse(readFileSync(join(state, 'report.json'), 'utf8'));
  assert.equal(data.currentAttempt, 'a2');
  assert.equal(data.search.stop, 'cancelled');
  assert.equal(data.winner, undefined);
  assert.deepEqual(data.search, engine.vault.load(id).search);
});
