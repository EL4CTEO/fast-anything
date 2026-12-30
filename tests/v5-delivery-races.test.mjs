import assert from 'node:assert/strict';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { Vault, git } from '../dist/workspace.js';
import { copy, snapshot } from '../dist/checkout.js';
import { hash } from '../dist/system.js';

const before = 'one\r\ntwo\n';
const after = 'one\r\nchanged\n';
const link = (from, to) => fs.symlinkSync(from, to, process.platform === 'win32' ? 'junction' : 'dir');

function project(t) {
  const temp = fs.mkdtempSync(join(tmpdir(), 'fa-delivery-'));
  t.after(() => fs.rmSync(temp, { recursive: true, force: true, maxRetries: 5 }));
  const root = join(temp, 'project');
  fs.mkdirSync(root);
  fs.writeFileSync(join(root, 'a.txt'), before);
  fs.writeFileSync(join(root, 'b.txt'), before);
  const store = join(temp, 'vault');
  return { temp, root, vault: new Vault(root, store), store };
}

test('a progress failure stops checkout and discards only the pending snapshot', async (t) => {
  const { root, vault } = project(t);
  git(root, ['init', '-q', '--template=']);
  const nested = join(root, 'nested');
  fs.mkdirSync(nested);
  git(nested, ['init', '-q', '--template=']);
  const old = vault.reserve();
  vault.save({ id: old, root: vault.root });
  let reports = 0;
  await assert.rejects(
    snapshot(vault, () => {
      reports++;
      throw new Error('progress channel closed');
    }),
    /progress channel closed/,
  );
  assert.equal(reports, 1);
  assert.deepEqual(fs.readdirSync(vault.home), [old]);
  assert.equal(fs.readFileSync(join(root, 'a.txt'), 'utf8'), before);
});

async function verified(t) {
  const { temp, root, vault: v } = project(t);
  git(root, ['init', '-q', '--template=']);
  fs.writeFileSync(join(root, 'other.txt'), 'staged');
  git(root, ['add', '--', '.']);
  fs.writeFileSync(join(root, 'other.txt'), 'working');
  const index = fs.readFileSync(join(root, '.git', 'index'));
  const { id, tree, commit, state } = await v.snapshot();
  const patch = 'fixture';
  const paths = ['a.txt', 'b.txt'];
  const files = Object.fromEntries(paths.map((path) => [path, [hash(before), hash(after)]]));
  const a = {
    id: 'a1',
    paths,
    files,
    patch: hash(patch),
    result: { status: 'keep', timing: { low: 1.75 } },
  };
  const s = { id, tree, commit, root: v.root, attempts: [a], request: {}, scan: { level: 'workload' } };
  const proof = join(state, a.id, 'proof-' + a.patch.slice(0, 16));
  fs.mkdirSync(proof, { recursive: true });
  fs.writeFileSync(join(state, a.id, 'change.patch'), patch);
  for (const path of paths) fs.writeFileSync(join(proof, path), after);
  v.save(s);
  const read = () => paths.map((path) => fs.readFileSync(join(root, path), 'utf8'));
  return { v, a, s, temp, root, read, proof, index };
}

// Simulate the editor synchronously, without depending on disk speed or a scheduling race.
function intercept(t, method, handler, run) {
  const original = fs[method];
  const mock = t.mock.method(fs, method, (...args) => handler(original, ...args));
  syncBuiltinESMExports();
  try {
    run();
  } finally {
    mock.mock.restore();
    syncBuiltinESMExports();
  }
}

test('a checkout from a linked project uses its real root and refuses a redirected trial parent', async (t) => {
  const { temp, root, store } = project(t);
  const alias = join(temp, 'alias');
  link(root, alias);
  const v = new Vault(alias, store);
  const taken = await snapshot(v, () => {});
  const trial = join(taken.state, 'a1');
  link(root, trial);
  await assert.rejects(
    copy(v, taken, join(trial, 'edit'), () => {}),
    /linked path|private checkout/,
  );
  assert.ok(!fs.existsSync(join(root, 'edit')));
  await copy(v, taken, join(taken.state, 'ordinary'), () => {});
  assert.equal(fs.readFileSync(join(taken.state, 'ordinary', 'a.txt'), 'utf8'), before);
});

test('undo refuses a project root redirected after the session was opened', async (t) => {
  const { v, s, a, temp, root, read } = await verified(t);
  v.deliver(s, a, false);
  const other = join(temp, 'other');
  fs.mkdirSync(other);
  for (const path of a.paths) fs.writeFileSync(join(other, path), after);
  fs.renameSync(root, join(temp, 'moved'));
  link(other, root);
  assert.throws(() => v.deliver(s, a, true), /project folder|linked path/);
  assert.deepEqual(read(), [after, after]);
  assert.equal(v.load(s.id).applied, a.id);
});

for (const undo of [false, true])
  test(
    (undo ? 'undo' : 'apply') + ' preserves an editor save during staging and rolls back earlier files',
    async (t) => {
      const { v, s, a, root, read, index } = await verified(t);
      if (undo) v.deliver(s, a, false);
      const dst = join(v.root, 'b.txt');
      let staged = 0;
      intercept(
        t,
        'writeFileSync',
        (write, file, ...args) => {
          write(file, ...args);
          if (typeof file === 'number' && ++staged === 2) write(dst, 'editor');
        },
        () => assert.throws(() => v.deliver(s, a, undo), /Refusing to overwrite/),
      );
      assert.equal(staged, 3); // Both files plus the rollback of the first.
      assert.deepEqual(read(), [undo ? after : before, 'editor']);
      assert.deepEqual(fs.readFileSync(join(root, '.git', 'index')), index);
      assert.equal(fs.readFileSync(join(root, 'other.txt'), 'utf8'), 'working');
      assert.equal(v.load(s.id).delivery, undefined);
      assert.equal(v.load(s.id).applied, undo ? a.id : undefined);
      assert.ok(!fs.readdirSync(root).some((name) => name.endsWith('.tmp')));
    },
  );

test('a new build output cannot replace a file created concurrently', async (t) => {
  const { v, s, a, root, read, proof } = await verified(t);
  const file = 'artifact.bin';
  a.build = ['build'];
  a.artifacts = [file];
  a.files[file] = [null, hash('built')];
  fs.writeFileSync(join(proof, file), 'built');
  const output = join(root, file);
  intercept(
    t,
    'linkSync',
    (publish, tmp, dst) => {
      if (dst === join(v.root, file)) fs.writeFileSync(output, 'user file');
      publish(tmp, dst);
    },
    () => assert.throws(() => v.deliver(s, a, false), /Refusing to overwrite/),
  );
  assert.equal(fs.readFileSync(output, 'utf8'), 'user file');
  assert.deepEqual(read(), [before, before]);
  assert.equal(v.load(s.id).delivery, undefined);
  fs.unlinkSync(output);
  v.deliver(s, a, false);
  assert.equal(fs.readFileSync(output, 'utf8'), 'built');
  assert.equal(fs.statSync(output).nlink, 1);
  v.deliver(s, a, true);
  assert.ok(!fs.existsSync(output));
  assert.deepEqual(read(), [before, before]);
});

test('a short write cleans its temporary file and rolls back earlier updates', async (t) => {
  const { v, s, a, read, root } = await verified(t);
  let staged = 0;
  intercept(
    t,
    'writeFileSync',
    (write, file, ...args) => {
      if (typeof file === 'number' && ++staged === 2) {
        write(file, 'partial');
        throw Object.assign(new Error('disk full'), { code: 'ENOSPC' });
      }
      write(file, ...args);
    },
    () => assert.throws(() => v.deliver(s, a, false), /disk full/),
  );
  assert.deepEqual(read(), [before, before]);
  assert.ok(!fs.readdirSync(root).some((name) => name.endsWith('.tmp')));
  assert.equal(v.load(s.id).delivery, undefined);
});

test('a failed final save and a later edit keep recovery pending until undo can restore exact bytes', async (t) => {
  const { v, s, a, root, read, index } = await verified(t);
  const save = v.save.bind(v);
  v.save = (session) => {
    if (session.applied) {
      fs.writeFileSync(join(root, 'a.txt'), 'editor');
      throw new Error('simulated metadata failure');
    }
    save(session);
  };
  assert.throws(() => v.deliver(s, a, false), /Interrupted file update/);
  assert.deepEqual(read(), ['editor', before]);
  v.save = save;
  const recovered = v.load(s.id);
  assert.equal(recovered.delivery.operation, 'apply');
  assert.throws(() => v.deliver(recovered, a, true), /Refusing to overwrite/);
  fs.writeFileSync(join(root, 'a.txt'), after);
  v.deliver(recovered, a, true);
  assert.deepEqual(read(), [before, before]);
  assert.equal(v.load(s.id).delivery, undefined);
  assert.deepEqual(fs.readFileSync(join(root, '.git', 'index')), index);
});
