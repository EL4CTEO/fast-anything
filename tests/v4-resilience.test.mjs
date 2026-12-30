import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync, execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { dirname, join } from 'node:path';
import { tmpdir } from 'node:os';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
  realpathSync,
  renameSync,
} from 'node:fs';
import { Vault, git } from '../dist/workspace.js';
import { Engine } from '../dist/engine.js';
import { hash } from '../dist/system.js';
import { choose } from '../dist/optimizer.js';
import { needsGraphics } from '../dist/limits.js';

function sandbox(t) {
  const dir = mkdtempSync(join(tmpdir(), 'fast-v4 recovery-'));
  const root = join(dir, 'Example');
  mkdirSync(root);
  const prev = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(dir, 'sessions');
  t.after(() => {
    if (prev === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = prev;
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  });
  return new Vault(root);
}
const moduleUrl = new URL('../dist/workspace.js', import.meta.url).href;
const child = (v, source) => [
  '--input-type=module',
  '-e',
  'import {Vault} from ' + JSON.stringify(moduleUrl) + '; const v=new Vault(process.argv[1]);' + source,
  v.root,
];
test(
  'a live writer survives contention and its lock is recoverable after a hard stop',
  { timeout: 30000 },
  async (t) => {
    const v = sandbox(t);
    mkdirSync(v.home, { recursive: true });
    assert.equal(v.hasWriter(), false);
    assert.ok(!existsSync(join(dirname(v.home), '.writers')));
    const lock = join(v.home, 'session.lock');
    writeFileSync(lock, 'v4-aa422b');
    const owner = spawn(
      process.execPath,
      child(
        v,
        'await v.locked(async()=>{process.send("ready");await new Promise(r=>process.on("message",r))})',
      ),
      { stdio: ['ignore', 'ignore', 'inherit', 'ipc'] },
    );
    t.after(() => {
      if (owner.exitCode === null && !owner.killed) owner.kill();
    });
    const exited = once(owner, 'exit');
    await Promise.race([
      once(owner, 'message'),
      exited.then(([code]) => {
        throw new Error('writer closed early ' + code);
      }),
    ]);
    assert.equal(v.hasWriter(), true);
    const token = readFileSync(lock, 'utf8');
    assert.notEqual(token, 'v4-aa422b');
    await Promise.all(
      [1, 2, 3].map(() =>
        assert.rejects(
          v.locked(async () => assert.fail()),
          /Another comparison/,
        ),
      ),
    );
    assert.equal(readFileSync(lock, 'utf8'), token);
    owner.kill('SIGKILL');
    await exited;
    assert.equal(v.hasWriter(), false);
    await v.locked(async () => assert.equal(v.hasWriter(), true));
    assert.equal(existsSync(lock), false);
    writeFileSync(lock, String(process.pid));
    await assert.rejects(
      v.locked(async () => assert.fail()),
      /Another comparison/,
    );
    assert.equal(readFileSync(lock, 'utf8'), String(process.pid));
  },
);

const initial = 'original\n',
  updated = 'verified\n';
async function proof(t, executable = false) {
  const v = sandbox(t);
  for (const file of ['a.txt', 'b.txt']) writeFileSync(join(v.root, file), initial);
  if (executable) {
    git(v.root, ['init', '-q', '--template=']);
    git(v.root, ['add', '--', 'a.txt', 'b.txt']);
    git(v.root, ['update-index', '--chmod=+x', 'a.txt']);
  }
  const { id, commit, tree, modules, state } = await v.snapshot();
  const a = {
    id: 'a1',
    focus: { file: 'a.txt' },
    additional: [{ focus: { file: 'b.txt' } }],
    choice: { kind: 'native' },
    result: { status: 'keep', timing: { low: 1.75 } },
  };
  const s = {
    id,
    commit,
    tree,
    modules,
    root: v.root,
    attempts: [a],
    request: {},
    scan: { level: 'workload', hot: [], issues: [] },
  };
  const dir = join(state, 'a1'),
    edit = join(dir, 'edit');
  mkdirSync(dir);
  v.clone(s, edit);
  for (const file of ['a.txt', 'b.txt']) writeFileSync(join(edit, file), updated);
  for (const [k, value] of [
    ['diff.noprefix', 'true'],
    ['color.ui', 'always'],
    ['diff.mnemonicPrefix', 'true'],
  ])
    execFileSync('git', ['config', k, value], { cwd: edit });
  const { paths, patch } = v.patch(s, a);
  assert.match(patch, /^diff --git a\/a\.txt b\/a\.txt/m);
  assert.ok(!patch.includes('\x1b'));
  execFileSync('git', ['apply', '--check', '-'], { cwd: v.root, input: patch });
  writeFileSync(join(dir, 'change.patch'), patch);
  a.patch = hash(patch);
  const source = join(dir, 'proof-' + a.patch.slice(0, 16));
  mkdirSync(source);
  for (const path of paths) writeFileSync(join(source, path), updated);
  a.files = Object.fromEntries(paths.map((path) => [path, [hash(initial), hash(updated)]]));
  v.save(s);
  return { v, s, a, read: () => paths.map((name) => readFileSync(join(v.root, name), 'utf8')) };
}
test(
  'Windows review preserves a tracked executable and checks the current mode before delivery',
  { skip: process.platform !== 'win32' },
  async (t) => {
    const { v, s, a, read } = await proof(t, true);
    assert.equal(s.tree, git(v.root, ['write-tree']).trim());
    git(v.root, ['update-index', '--chmod=-x', 'a.txt']);
    assert.throws(() => v.deliver(s, a, false), /Project changed/);
    assert.deepEqual(read(), [initial, initial]);
    git(v.root, ['update-index', '--chmod=+x', 'a.txt']);
    const index = readFileSync(join(v.root, '.git', 'index'));
    v.deliver(s, a, false);
    assert.deepEqual(read(), [updated, updated]);
    v.deliver(s, a, true);
    assert.deepEqual(read(), [initial, initial]);
    assert.deepEqual(readFileSync(join(v.root, '.git', 'index')), index);
  },
);
for (const operation of ['apply', 'undo']) {
  test('undo recovers an interrupted ' + operation + ' without overwriting later edits', async (t) => {
    const { v, s, a, read } = await proof(t);
    const e = new Engine(v.root);
    const undo = operation === 'undo';
    if (undo) v.deliver(s, a, false);
    const kill = spawnSync(
      process.execPath,
      child(
        v,
        [
          "import fs from 'node:fs'; import {syncBuiltinESMExports} from 'node:module'; import {join} from 'node:path';",
          "const rename=fs.renameSync; fs.renameSync=(from,to)=>{rename(from,to);if(to===join(v.root,'a.txt'))process.exit(88)};syncBuiltinESMExports();",
          'await v.locked(async()=>{const s=v.load();v.deliver(s,s.attempts[0],' + undo + ')});',
        ].join('\n'),
      ),
      { encoding: 'utf8', timeout: 15000 },
    );
    assert.equal(kill.status, 88, kill.stderr);
    const partial = undo ? [initial, updated] : [updated, initial];
    assert.deepEqual(read(), partial);
    const view = await e.execute('status', { session: s.id });
    assert.equal(view.delivery.operation, operation);
    assert.equal(view.winner, undefined);
    await assert.rejects(e.execute('apply', { session: s.id }), /recovery/);
    const changed = join(v.root, 'b.txt');
    writeFileSync(changed, 'later edit');
    await assert.rejects(e.execute('undo', { session: s.id }), /overwrite/);
    assert.deepEqual(read(), [partial[0], 'later edit']);
    writeFileSync(changed, partial[1]);
    await e.execute('undo', { session: s.id });
    assert.equal(v.load().delivery, undefined);
    assert.equal(v.load().applied, undefined);
    assert.equal(v.load().undone, a.id);
    assert.deepEqual(read(), [initial, initial]);
  });
}
test('legacy saved winners that failed the timing recheck cannot be delivered', async (t) => {
  const { v, s, a, read } = await proof(t);
  a.result.timing.recheck = { agrees: false };
  assert.throws(() => v.deliver(s, a, false), /verified/);
  assert.deepEqual(read(), [initial, initial]);
  for (const goal of ['speed', 'memory', 'balanced', 'gpu']) {
    const timing = {
      goal,
      low: 2,
      resources: { [goal]: { low: 2 } },
      maxSlowdown: 0.05,
      recheck: { agrees: false },
    };
    const trial = { id: 'test', choice: { kind: 'native' }, result: { status: 'keep', timing } };
    const session = { objective: { goal }, attempts: [trial] };
    assert.equal(choose(session), undefined);
    timing.recheck.agrees = true;
    assert.equal(choose(session), trial);
  }
});
test('GPU ceilings and secondary axes require counters independently of the primary goal', () => {
  assert.equal(needsGraphics({ maxTime: '1s' }, ['speed', 'memory']), false);
  for (const axis of ['gpu', 'vram']) assert.equal(needsGraphics({}, ['speed', axis]), true);
  assert.equal(needsGraphics({ maxVram: '0B' }), true);
  assert.equal(needsGraphics({ maxGpu: '2ms' }), true);
});
test(
  'Windows case aliases share a store and can reopen sessions from older versions',
  { skip: process.platform !== 'win32' },
  async (t) => {
    const v = sandbox(t);
    const alias = v.root.toUpperCase();
    const both = new Vault(alias);
    assert.equal(v.home, both.home);
    await v.locked(async () => assert.ok(both.hasWriter()));
    const spelling = realpathSync(alias);
    const older = join(dirname(v.home), hash(spelling).slice(0, 16));
    const id = v.reserve();
    v.save({ root: spelling, id });
    if (older !== v.home) {
      mkdirSync(older);
      renameSync(v.dir(id), join(older, id));
    }
    assert.deepEqual(both.list(), [id]);
    const opened = new Vault(v.root);
    assert.equal(opened.load(id).root, v.root);
    assert.equal(opened.dir(id), join(older, id));
  },
);

test('a trial follows an edit made only in the file of another measured function', async (t) => {
  const v = sandbox(t);
  for (const file of ['a.py', 'b.py', 'c.py']) writeFileSync(join(v.root, file), initial);
  const snapshot = await v.snapshot();
  const { id, commit, state, modules } = snapshot;
  const row = (file) => ({ symbol: { file, name: 'work' }, runtime: 'python', known: true });
  const scan = { level: 'workload', hot: [row('b.py')], issues: [] };
  const s = { ...snapshot, root: v.root, attempts: [], request: {}, scan };
  const trial = (attempt, file) => {
    const a = { id: attempt, focus: { file: 'a.py', name: 'slow' }, choice: { kind: 'native' } };
    mkdirSync(join(state, attempt));
    const edit = join(state, attempt, 'edit');
    v.clone({ id, commit, modules }, edit);
    writeFileSync(join(edit, file), updated);
    return { a, run: () => v.patch(s, a) };
  };

  const followed = trial('a1', 'b.py');
  assert.deepEqual(followed.run().paths, ['b.py']);
  assert.deepEqual(followed.a.focus, row('b.py').symbol);

  // No function of c.py was measured, and replayed calls belong to the function they were recorded from.
  assert.throws(trial('a2', 'c.py').run, /a\.py is unchanged in the trial copy.*--focus/);
  scan.callReplay = {};
  assert.throws(trial('a3', 'b.py').run, /a\.py is unchanged/);
});
