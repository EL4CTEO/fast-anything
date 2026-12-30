import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { hash } from '../dist/system.js';
import { Vault } from '../dist/workspace.js';

function applied(t) {
  const tmp = mkdtempSync(join(tmpdir(), 'fast-undo-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true, maxRetries: 5 }));
  const root = join(tmp, 'project');
  mkdirSync(root);
  const v = new Vault(root, join(tmp, 'store'));
  const id = v.reserve();
  const paths = ['a.txt', 'b.txt'];
  const files = Object.fromEntries(paths.map((p) => [p, [hash('original'), hash('updated')]]));
  const a = { id: 'a1', paths, files, patch: hash('fixture'), result: { status: 'keep' } };
  const s = { id, root: v.root, applied: a.id, attempts: [a] };
  mkdirSync(join(v.dir(id), a.id));
  writeFileSync(join(v.dir(id), a.id, 'change.patch'), 'fixture');
  mkdirSync(join(v.dir(id), 'base'));
  for (const p of paths) {
    writeFileSync(join(v.dir(id), 'base', p), 'original');
    writeFileSync(join(root, p), 'updated');
  }
  const read = () => paths.map((p) => readFileSync(join(root, p), 'utf8'));
  function refuse() {
    v.save(s);
    const saved = v.load(id);
    const before = read();
    assert.throws(() => v.deliver(s, a, true), /saved file list/);
    assert.deepEqual(read(), before);
    assert.deepEqual(v.load(id), saved);
    assert.deepEqual(s, saved);
  }
  return { v, s, a, read, refuse };
}

test('undo refuses a partial file list before editing or clearing recovery state', (t) => {
  const { v, s, a, read, refuse } = applied(t);
  const complete = a.files;
  a.files = { 'a.txt': complete['a.txt'] };
  refuse();
  for (const operation of ['undo', 'apply']) {
    if (operation === 'apply') delete s.applied;
    s.delivery = { operation, attempt: a.id, patch: a.patch };
    refuse();
  }
  a.files = complete;
  v.deliver(s, a, true);
  assert.deepEqual(read(), ['original', 'original']);
  assert.equal(v.load(s.id).delivery, undefined);
  assert.equal(v.load(s.id).undone, a.id);
});

test('undo checks built artifacts in addition to the patch paths', (t) => {
  const { v, s, a, read, refuse } = applied(t);
  a.build = ['build'];
  a.artifacts = ['out.bin'];
  const output = join(v.root, 'out.bin');
  writeFileSync(output, 'built');
  refuse();
  assert.equal(readFileSync(output, 'utf8'), 'built');
  a.files['out.bin'] = [null, hash('built')];
  v.deliver(s, a, true);
  assert.deepEqual(read(), ['original', 'original']);
  assert.equal(existsSync(output), false);
});

test('undo accepts older sessions without paths only with a nonempty digest map', (t) => {
  const { v, s, a, read, refuse } = applied(t);
  delete a.paths;
  const complete = a.files;
  a.files = {};
  refuse();
  a.files = complete;
  v.deliver(s, a, true);
  assert.deepEqual(read(), ['original', 'original']);
});
