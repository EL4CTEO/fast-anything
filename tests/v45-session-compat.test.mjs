import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { recheckTime } from '../dist/calibration.js';
import { evidenceDigest, startConfirmation } from '../dist/confirmation.js';
import { Engine } from '../dist/engine.js';
import { hash } from '../dist/system.js';
import { withTemporaryHome } from '../dist/workspace.js';

const file = 'lib.js';
const original = 'export function f(x) { return x * 2; }\r\n';
const edited = 'export function f(x) { return x + x; }\r\n';
const oldCli = process.env.FAST_ANYTHING_V401_CLI;

async function fixture(t) {
  const tmp = mkdtempSync(join(tmpdir(), 'fa-session-compat-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true, maxRetries: 5 }));
  const root = join(tmp, 'project');
  const store = join(tmp, 'store');
  mkdirSync(root);
  writeFileSync(join(root, file), original);
  const engine = await withTemporaryHome(store, async () => new Engine(root));
  const v = engine.vault;
  function legacy(command, session, wantError = false) {
    const args = session ? [command, '--session', session] : [command];
    const result = spawnSync(process.execPath, [oldCli, ...args, '--json'], {
      cwd: root,
      env: { ...process.env, FAST_ANYTHING_HOME: store },
      encoding: 'utf8',
      windowsHide: true,
    });
    assert.ifError(result.error);
    if (wantError) {
      assert.notEqual(result.status, 0);
      assert.match(result.stderr + result.stdout, /No session/);
    } else {
      assert.equal(result.status, 0, result.stderr + result.stdout);
      return JSON.parse(result.stdout);
    }
  }
  async function saved() {
    const { id, tree, commit, state } = await v.snapshot();
    const patch = [
      'diff --git a/lib.js b/lib.js\n',
      '--- a/lib.js\n',
      '+++ b/lib.js\n',
      '@@ -1 +1 @@\n',
      '-' + original,
      '+' + edited,
    ].join('');
    const a = {
      id: 'a1',
      patch: hash(patch),
      paths: [file],
      files: { [file]: [hash(original), hash(edited)] },
      focus: { file, name: 'f', line: 1 },
      choice: { kind: 'local', language: 'JavaScript', strategy: 'algorithm' },
      result: result(),
      verifiedAt: '2026-01-01T00:00:00.000Z',
    };
    const dir = join(state, a.id);
    const proof = join(dir, 'proof-' + a.patch.slice(0, 16));
    mkdirSync(proof, { recursive: true });
    writeFileSync(join(proof, file), edited);
    writeFileSync(join(dir, 'change.patch'), patch);
    const s = {
      id,
      tree,
      commit,
      engine: '4.0.1',
      root: v.root,
      created: '2026-01-01T00:00:00.000Z',
      request: { argv: ['node', 'lib.js'] },
      scan: { command: 'node lib.js', level: 'workload', runs: 5, hot: [], issues: [], notes: [] },
      attempts: [a],
      comparison: [a.id],
    };
    return {
      s,
      a,
      state,
      old: join(state, 'session.json'),
      gated: join(state, 'session-confirmation.json'),
    };
  }
  return { v, engine, legacy, saved, bytes: () => readFileSync(join(root, file), 'utf8') };
}

function result(seed) {
  const timing = {
    goal: 'speed',
    minGain: 0.03,
    noise: 0.01,
    before: 1,
    after: 0.5,
    speedup: 2,
    low: 2,
    high: 2,
    memoryRatio: 1,
    samples: { base: Array(5).fill(1), control: Array(5).fill(1), trial: Array(5).fill(0.5) },
  };
  if (seed) {
    timing.paired = {
      rounds: 5,
      wins: 5,
      chance: 1 / 243,
      level: 0.0005,
      proves: false,
      low: 2,
      high: 2,
      order: 'drawn',
      orderSeed: seed.repeat(16),
    };
  }
  // The unpaired exact check is the saved result of 4.0.1's recount for these samples.
  timing.recheck = seed
    ? recheckTime(timing)
    : {
        method: 'exact-median-bootstrap',
        low: 2,
        high: 2,
        noise: 0.005,
        passesTimeThreshold: true,
        agrees: true,
      };
  return {
    status: 'keep',
    level: 'workload',
    observed: { stdout: 'exact', files: 0, state: 0 },
    replay: null,
    timing,
  };
}

function confirm(s, a) {
  startConfirmation(s, { confirm: true });
  a.previous = [{ patch: a.patch, result: result('1') }];
  a.result = result('2');
  s.comparison = [a.id];
  Object.assign(s.confirmation, {
    status: 'passed',
    attempt: a.id,
    patch: a.patch,
    evidence: evidenceDigest(a),
  });
}

test('ordinary 4.0.1 sessions retain history and exact apply and undo across releases', async (t) => {
  const { engine, bytes, saved, legacy } = await fixture(t);
  const { s, old, gated } = await saved();
  writeFileSync(old, JSON.stringify(s));
  const history = await engine.execute('history', {});
  assert.equal(history.history[0].id, s.id);
  assert.equal(history.history[0].verdict, 'verified');
  const status = await engine.execute('status', { session: s.id });
  assert.equal(status.winner, 'a1');
  await engine.execute('apply', { session: s.id });
  assert.equal(bytes(), edited);
  if (oldCli) {
    assert.equal(legacy('history').history[0].verdict, 'applied');
    legacy('undo', s.id);
    assert.equal(bytes(), original);
    legacy('apply', s.id);
    assert.equal(bytes(), edited);
  }
  await engine.execute('undo', { session: s.id });
  assert.equal(bytes(), original);
  assert.ok(existsSync(old));
  assert.ok(!existsSync(gated));
});

test('new confirmation sessions stay isolated through selection, apply and exact undo', async (t) => {
  const { v, engine, bytes, saved, legacy } = await fixture(t);
  const { s, a, old, gated } = await saved();
  s.engine = '4.5.0';
  s.request.confirm = true;
  v.save(s);
  assert.deepEqual(v.list(), [s.id]);
  assert.ok(!existsSync(old) && existsSync(gated));
  await assert.rejects(engine.execute('apply', { session: s.id }), /No verified change/);
  confirm(s, a);
  v.save(s);
  assert.equal((await engine.execute('status', { session: s.id })).winner, a.id);
  if (oldCli) {
    assert.deepEqual(legacy('history').history, []);
    for (const action of ['status', 'apply', 'undo']) legacy(action, s.id, true);
  }
  assert.equal(bytes(), original);
  await engine.execute('apply', { session: s.id });
  assert.equal(bytes(), edited);
  if (oldCli) legacy('undo', s.id, true);
  await engine.execute('undo', { session: s.id });
  assert.equal(bytes(), original);
  assert.ok(!existsSync(old) && existsSync(gated));
  assert.equal(v.load(s.id).undone, a.id);
  delete s.request.confirm;
  delete s.confirmation;
  assert.throws(() => v.save(s), /missing its confirmation policy/);
  writeFileSync(gated, JSON.stringify(s));
  assert.throws(() => v.load(s.id), /missing its confirmation policy/);
});

test('confirmation converts legacy metadata in place and retains an interrupted upgrade until committed', async (t) => {
  const { v, engine, bytes, saved, legacy } = await fixture(t);
  const { s, a, state, old, gated } = await saved();
  writeFileSync(old, JSON.stringify(s));
  confirm(s, a);
  // Simulate interruption after publishing the replacement and before retiring the legacy file.
  writeFileSync(gated, JSON.stringify(s));
  assert.equal(v.load(s.id).confirmation, undefined);
  await v.locked(async () => v.save(s));
  assert.equal(v.dir(s.id), state);
  assert.ok(!existsSync(old) && existsSync(gated));
  assert.equal((await engine.execute('status', { session: s.id })).winner, a.id);
  if (oldCli) legacy('apply', s.id, true);
  assert.equal(bytes(), original);
});

test('the first 4.5 delivery isolates an existing private 5.0.0 confirmation record', async (t) => {
  const { engine, bytes, saved, legacy } = await fixture(t);
  const { s, a, old, gated } = await saved();
  s.engine = '5.0.0';
  confirm(s, a);
  writeFileSync(old, JSON.stringify(s));
  assert.equal((await engine.execute('status', { session: s.id })).winner, a.id);
  if (oldCli) assert.equal(legacy('status', s.id).winner, a.id);
  await engine.execute('apply', { session: s.id });
  assert.ok(!existsSync(old) && existsSync(gated));
  if (oldCli) legacy('undo', s.id, true);
  await engine.execute('undo', { session: s.id });
  assert.equal(bytes(), original);
});
