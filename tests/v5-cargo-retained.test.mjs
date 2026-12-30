import assert from 'node:assert/strict';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { keepLibraries, lendLibraries } from '../dist/cargo.js';
import { releaseLibraries } from '../dist/workspace.js';

const lock = 'version = 4\n[[package]]\nname = "serde"\nversion = "1.0.0"\nsource = "registry+test"\n';
const id = 'a'.repeat(16);
const unit = join('debug', 'build', 'serde', id);
const stem = 'serde-' + id;
const archive = join(unit, 'out', 'lib' + stem + '.rlib');
const metadata = join(unit, 'out', 'lib' + stem + '.rmeta');
const windows = { skip: process.platform !== 'win32' };

function fixture(t) {
  const home = fs.mkdtempSync(join(tmpdir(), 'fa-retained-'));
  const prior = process.env.CARGO_TARGET_DIR;
  delete process.env.CARGO_TARGET_DIR;
  t.after(() => {
    if (prior === undefined) delete process.env.CARGO_TARGET_DIR;
    else process.env.CARGO_TARGET_DIR = prior;
    fs.rmSync(home, { recursive: true, force: true, maxRetries: 5 });
  });
  const put = (file, contents = 'good') => {
    fs.mkdirSync(dirname(file), { recursive: true });
    fs.writeFileSync(file, contents);
  };
  const base = join(home, 'base');
  const proof = join(home, 'proof');
  for (const dir of [base, proof]) put(join(dir, 'Cargo.lock'), lock);
  const target = join(base, 'target');
  const fp = join(target, unit, 'fingerprint');
  put(join(fp, 'lib-serde'), id);
  put(join(fp, 'lib-serde.json'), '{}');
  put(join(fp, 'dep-lib-serde'));
  put(join(fp, 'invoked.timestamp'));
  put(join(target, archive));
  put(join(target, metadata));
  return { home, put, base, target, proof };
}

for (const mode of ['file', 'directory', 'busy']) {
  test('cleanup receives only copied intermediates after a ' + mode + ' transfer', windows, (t) => {
    const { home, put, base, target, proof } = fixture(t);
    if (fs.realpathSync.native(base) !== base) return t.skip('redirected temporary directory');
    if (mode === 'directory') put(join(target, unit, 'out', stem + '.d'));
    const src = join(target, archive);
    const rename = fs.renameSync;
    const mock = t.mock.method(fs, 'renameSync', (from, to) => {
      if (mode === 'busy' && from === src) throw Object.assign(new Error('busy'), { code: 'EBUSY' });
      rename(from, to);
    });
    syncBuiltinESMExports();
    let pending;
    try {
      pending = keepLibraries(home, base, true);
    } finally {
      mock.mock.restore();
      syncBuiltinESMExports();
    }
    assert.deepEqual(
      pending?.map((row) => row.path),
      mode === 'busy' ? [archive] : [],
    );
    assert.equal(fs.existsSync(join(target, unit)), mode !== 'directory');
    assert.equal(fs.existsSync(src), mode === 'busy');
    assert.equal(fs.existsSync(join(target, metadata)), false);
    put(join(target, metadata), 'replacement');
    releaseLibraries(home, 'base', pending);
    assert.equal(fs.existsSync(src), false);
    assert.equal(fs.readFileSync(join(target, metadata), 'utf8'), 'replacement');
    lendLibraries(home, proof);
    for (const file of [archive, metadata]) {
      assert.equal(fs.readFileSync(join(proof, 'target', file), 'utf8'), 'good');
    }
  });
}

test('copy and unchanged generation keep both original identities until cleanup', (t) => {
  const { home, put, base, target, proof } = fixture(t);
  const copied = keepLibraries(home, base);
  const same = keepLibraries(home, base, true);
  assert.deepEqual(same, copied);
  assert.deepEqual(same?.map((row) => row.path).sort(), [archive, metadata].sort());
  const src = join(target, archive);
  fs.renameSync(src, join(home, 'original'));
  put(src, 'replacement');
  releaseLibraries(home, 'base', same);
  assert.equal(fs.readFileSync(src, 'utf8'), 'replacement');
  assert.equal(fs.existsSync(join(target, metadata)), false);
  lendLibraries(home, proof);
  assert.equal(fs.readFileSync(join(proof, 'target', archive), 'utf8'), 'good');
});
