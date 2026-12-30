import assert from 'node:assert/strict';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { keepLibraries, lendLibraries } from '../dist/cargo.js';

const lock = `version = 4
[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
`;
function put(file, contents = 'data') {
  fs.mkdirSync(dirname(file), { recursive: true });
  fs.writeFileSync(file, contents);
}
function fixture(t) {
  const home = fs.mkdtempSync(join(tmpdir(), 'fa cargo '));
  const prior = process.env.CARGO_TARGET_DIR;
  delete process.env.CARGO_TARGET_DIR;
  t.after(() => {
    if (prior !== undefined) process.env.CARGO_TARGET_DIR = prior;
    fs.rmSync(home, { recursive: true, force: true, maxRetries: 5 });
  });
  const base = join(home, 'base');
  const proof = join(home, 'proof');
  for (const tree of [base, proof]) put(join(tree, 'Cargo.lock'), lock);
  const unit = (id) => {
    const root = join('target', 'release', 'build', 'serde', id);
    const fp = join(base, root, 'fingerprint');
    put(join(fp, 'lib-serde'), '0123456789abcdef');
    put(join(fp, 'lib-serde.json'), '{"rustc":1}');
    put(join(fp, 'invoked.timestamp'));
    put(join(fp, 'dep-lib-serde'));
    const out = join(root, 'out');
    put(join(base, out, 'serde-' + id + '.d'));
    put(join(base, out, 'libserde-' + id + '.rmeta'));
    const lib = join(out, 'libserde-' + id + '.rlib');
    put(join(base, lib), 'good');
    return { root, lib };
  };
  const first = unit('a'.repeat(16));
  const second = unit('b'.repeat(16));
  keepLibraries(home, base);
  const store = join(home, '.cargo-libraries-v2');
  return { home, base, proof, store, first, second };
}

test('a fresh baseline can replace a legacy 192-byte seal without trusting its contents', (t) => {
  const { home, base, proof, store, first } = fixture(t);
  put(join(store, 'snapshot'), 'a'.repeat(192));
  lendLibraries(home, proof);
  assert.ok(!fs.existsSync(join(proof, 'target')));
  keepLibraries(home, base);
  lendLibraries(home, proof);
  assert.equal(fs.readFileSync(join(proof, first.lib), 'utf8'), 'good');
});

test(
  'one busy unit cannot prevent rollback of other moved units',
  { skip: process.platform !== 'win32' },
  (t) => {
    const { home, base, proof, store, first, second } = fixture(t);
    if (fs.realpathSync.native(base) !== base) return t.skip('the temporary folder is redirected');
    put(join(base, second.lib), 'next');
    const sentinel = join(base, first.root, 'new file');
    let busy = false;
    const rename = fs.renameSync;
    const mock = t.mock.method(fs, 'renameSync', (from, to) => {
      if (!busy && to === store) {
        busy = true;
        put(sentinel, 'keep');
        throw Object.assign(new Error('busy'), { code: 'EBUSY' });
      }
      rename(from, to);
    });
    syncBuiltinESMExports();
    try {
      keepLibraries(home, base, true);
    } finally {
      mock.mock.restore();
      syncBuiltinESMExports();
    }
    assert.ok(busy);
    assert.equal(fs.readFileSync(sentinel, 'utf8'), 'keep');
    assert.equal(fs.readFileSync(join(base, second.lib), 'utf8'), 'next');
    lendLibraries(home, proof);
    assert.equal(fs.readFileSync(join(proof, second.lib), 'utf8'), 'good');
  },
);
