import assert from 'node:assert/strict';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import test from 'node:test';
import { externalPackages, keepLibraries, lendLibraries } from '../dist/cargo.js';

const lock = `version = 4
[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
`;
const id = 'a'.repeat(16);
const unit = join('target', 'release', 'build', 'serde', id);
const marker = join(unit, 'fingerprint', 'lib-serde');
const artifact = join(unit, 'out', 'libserde-' + id + '.rlib');

test('an unused git patch after a local package does not make that package external', () => {
  const patched =
    lock +
    `
[[package]]
name = "zlocal"
version = "0.1.0"
dependencies = ["serde"]

[[patch.unused]]
name = "unused"
version = "1.0.0"
source = "git+https://example.org/unused#0123456789abcdef0123456789abcdef01234567"
`;
  assert.deepEqual([...externalPackages(patched)], ['serde']);
});

function put(file, contents) {
  fs.mkdirSync(dirname(file), { recursive: true });
  fs.writeFileSync(file, contents);
  fs.utimesSync(file, 1700000000, 1700000000);
}

function fixture(t) {
  const temp = fs.mkdtempSync(join(tmpdir(), 'fa cargo '));
  const previous = process.env.CARGO_TARGET_DIR;
  delete process.env.CARGO_TARGET_DIR;
  t.after(() => {
    if (previous !== undefined) process.env.CARGO_TARGET_DIR = previous;
    fs.rmSync(temp, { recursive: true, force: true, maxRetries: 5 });
  });
  const home = join(temp, 'cache');
  fs.mkdirSync(home);
  const tree = (name, version) => {
    const root = join(temp, name);
    put(join(root, 'Cargo.lock'), lock);
    if (version) {
      put(join(root, marker), version.repeat(16));
      put(join(root, marker + '.json'), '{"rustc":1}');
      put(join(root, unit, 'fingerprint', 'dep-lib-serde'), 'dep');
      put(join(root, unit, 'fingerprint', 'invoked.timestamp'), 'ok');
      put(join(root, artifact), version);
    }
    return root;
  };
  return { home, base: tree('base', 'a'), proof: tree('proof'), tree };
}

test('a rebuilt library replaces stale bytes even with the same fingerprint, size and mtime', (t) => {
  const { home, base, proof } = fixture(t);
  keepLibraries(home, base);
  put(join(base, artifact), 'b');
  keepLibraries(home, base);
  lendLibraries(home, proof);
  assert.equal(fs.readFileSync(join(proof, artifact), 'utf8'), 'b');
});

test('a changed byte inside a cached library causes a miss until the baseline repairs it', (t) => {
  const { home, base, proof } = fixture(t);
  const bytes = Buffer.alloc(2 * 1024 ** 2 + 17, 0x61);
  const offset = 1024 ** 2 + 1;
  put(join(base, artifact), bytes);
  keepLibraries(home, base);
  const saved = fs.readdirSync(home, { recursive: true }).find((p) => basename(p) === basename(artifact));
  assert.ok(saved);
  bytes[offset] ^= 1;
  put(join(home, saved), bytes);
  lendLibraries(home, proof);
  assert.ok(!fs.existsSync(join(proof, 'target')));
  keepLibraries(home, base);
  lendLibraries(home, proof);
  assert.equal(fs.readFileSync(join(proof, artifact))[offset], 0x61);
});

test('a concurrent cache refresh can cause a miss but never mixes two builds in a checkout', (t) => {
  const { home, base, proof, tree } = fixture(t);
  const next = tree('next', 'b');
  keepLibraries(home, base);
  // Run a second writer between the two copies without relying on process scheduling.
  const copy = fs.copyFileSync;
  let refreshed = false;
  const mock = t.mock.method(fs, 'copyFileSync', (from, ...args) => {
    copy(from, ...args);
    if (!refreshed && [basename(marker), basename(artifact)].includes(basename(from))) {
      refreshed = true;
      keepLibraries(home, next);
    }
  });
  syncBuiltinESMExports();
  try {
    lendLibraries(home, proof);
  } finally {
    mock.mock.restore();
    syncBuiltinESMExports();
  }
  assert.ok(refreshed);
  if (fs.existsSync(join(proof, 'target'))) {
    const version = fs.readFileSync(join(proof, artifact), 'utf8');
    assert.ok(['a', 'b'].includes(version));
    assert.equal(fs.readFileSync(join(proof, marker), 'utf8'), version.repeat(16));
  }
});
