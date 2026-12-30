import { test } from 'node:test';
import { strict as assert } from 'node:assert';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Engine } from '../dist/engine.js';
import { plan } from '../dist/planner.js';

function setup(t) {
  const box = mkdtempSync(join(tmpdir(), 'fa files ')),
    root = join(box, 'app');
  const old = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(box, 'home');
  t.after(() => {
    if (old === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = old;
    rmSync(box, { recursive: true, force: true, maxRetries: 4 });
  });
  const put = (name, text) => writeFileSync(join(root, name), text);
  for (const folder of ['src', 'test', 'assets']) mkdirSync(join(root, folder), { recursive: true });
  const first = 'export const selected = (list, keys) => list.filter(x => keys.includes(x));\n';
  const second = 'export const lookup = keys => keys;\n';
  const driver =
    "import {selected} from './src/filter.mjs'; import {lookup} from './src/keys.mjs';\nconst list=Array.from({length:29000},(_,i)=>i), keys=lookup(list.filter(x=>x%2===0)); console.log(selected(list, keys).length);\n";
  put('src/filter.mjs', first);
  put('src/keys.mjs', second);
  put('bench.mjs', driver);
  put('unrelated.mjs', 'export const x = 1;\n');
  put('src/other.rs', 'pub fn f() {}\n');
  put('src/config.mjs', 'export const version = 1;\n');
  put('test/case.mjs', 'export const value = true;\n');
  put('check-this.mjs', 'process.exit(0)\n');
  put('assets/app.json', '{}\n');
  put('binary.mjs', Buffer.from([1, 0, 1]));
  put('fast.toml', '[checks]\ntest = ["node", "check-this.mjs"]\n');
  const e = new Engine(root);
  return { e, root, first, second, driver };
}

const command = { argv: [process.execPath, 'bench.mjs'], mode: 'native', whole: true };
const scope = { focus: 'src/filter.mjs', also: ['src/keys.mjs'] };

test('a whole-command session takes explicit application files only and preserves the exact plan', async (t) => {
  const { e } = setup(t);
  const { session } = await e.execute('scan', command);
  const result = await e.execute('plan', { session, ...scope });
  assert.equal(result.plan.mode, 'native');
  assert.equal(result.plan.focus.name, '[workload]');
  assert.deepEqual(
    result.plan.additional.map((h) => h.focus.file),
    scope.also,
  );
  assert.match(result.plan.warnings.join(' '), /whole command/i);
  const prepare = result.actions.find((a) => a.command === 'prepare');
  assert.ok(prepare);
  assert.ok(prepare.argv.includes(scope.also[0]));
  const sessionState = e.vault.load(session);
  const base = join(e.vault.dir(session), 'base');
  for (const extra of [
    'src/filter.mjs',
    'test/case.mjs',
    'src/other.rs',
    'bench.mjs',
    'assets/app.json',
    'binary.mjs',
    'check-this.mjs',
    'fast.toml',
    '../escape.js',
    'no-file.js',
    'src/keys.mjs::lookup',
  ]) {
    assert.throws(
      () => plan(sessionState.scan, base, { ...command, ...scope, also: [extra] }),
      /file|application|scope|source|workload|text|language/i,
      extra,
    );
  }
  for (const invalid of [
    { mode: 'port' },
    { whole: false },
    { calls: true },
    { bundle: true },
    { scenario: 'api.json' },
    { focus: 'src/filter.mjs::selected' },
    { focus: undefined },
    { also: Array(8).fill('src/keys.mjs') },
  ]) {
    assert.throws(
      () => plan(sessionState.scan, base, { ...command, ...scope, ...invalid }),
      undefined,
      JSON.stringify(invalid),
    );
  }
  const draft = await e.execute('prepare', { session, focus: scope.focus, also: ['src\\keys.mjs'] });
  assert.match(draft.brief, /src\/keys.mjs/);
  assert.ok(!draft.brief.includes('::[workload]'));
  assert.ok(!draft.brief.includes('Keep other functions unchanged'));
});

test(
  'one project edit verifies all and only its named files, then applies and undoes together',
  { timeout: 240000 },
  async (t) => {
    const { e, root, first, second, driver } = setup(t);
    const draft = await e.execute('optimize', {
      ...command,
      ...scope,
      limit: 1,
      budget: 200,
      runs: 3,
      confirm: true,
    });
    const { session, workspace } = draft;
    assert.ok(workspace);
    assert.equal(draft.outcome, 'needs-edit');
    const verify = () => e.execute('verify', { session, runs: 3 });
    const candidate = (path, text) => writeFileSync(join(workspace, path), text);
    const filtered = first.replace('keys.includes(x)', 'keys.has(x)'),
      lookup = second.replace('=> keys;', '=> new Set(keys);');
    candidate('src/filter.mjs', filtered);
    assert.match((await verify()).attempt.result.reason, /keys.mjs is unchanged/);
    candidate('src/keys.mjs', lookup);
    candidate('unrelated.mjs', '// hidden\n');
    assert.match((await verify()).attempt.result.reason, /Out of scope/);
    candidate('unrelated.mjs', 'export const x = 1;\n');
    candidate('src/keys.mjs', lookup.replace('new Set(keys)', 'new Set()'));
    const failed = await verify();
    assert.equal(failed.attempt.result.status, 'rejected');
    assert.ok(!failed.winner);
    candidate('src/keys.mjs', lookup);
    const result = await verify();
    const a = result.attempt;
    assert.equal(a.result.level, 'workload', a.result.reason);
    assert.ok(a.result.timing, a.result.reason);
    assert.ok(a.result.replay == null);
    assert.deepEqual(a.paths, [scope.focus, ...scope.also]);
    const check = (left, right) => {
      assert.equal(readFileSync(join(root, scope.focus), 'utf8'), left);
      assert.equal(readFileSync(join(root, scope.also[0]), 'utf8'), right);
      assert.equal(readFileSync(join(root, 'bench.mjs'), 'utf8'), driver);
    };
    check(first, second);
    if (!result.winner) {
      await assert.rejects(e.execute('apply', { session }), /No verified change/);
      return;
    }
    assert.equal(result.confirmation.status, 'passed');
    await e.execute('apply', { session });
    check(filtered, lookup);
    await e.execute('undo', { session });
    check(first, second);
  },
);
