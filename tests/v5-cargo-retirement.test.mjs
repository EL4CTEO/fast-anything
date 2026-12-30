import assert from 'node:assert/strict';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { lendLibraries } from '../dist/cargo.js';
import { Vault } from '../dist/workspace.js';

function put(file, content = 'data') {
  fs.mkdirSync(dirname(file), { recursive: true });
  fs.writeFileSync(file, content);
}

test('baseline cleanup keeps a replacement that appeared during cache publication', (t) => {
  const tmp = fs.mkdtempSync(join(tmpdir(), 'fa-retire-'));
  const prior = process.env.CARGO_TARGET_DIR;
  delete process.env.CARGO_TARGET_DIR;
  t.after(() => {
    if (prior !== undefined) process.env.CARGO_TARGET_DIR = prior;
    fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 5 });
  });
  const project = join(tmp, 'project');
  const lock = `version = 4
[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
`;
  put(join(project, 'Cargo.lock'), lock);
  const vault = new Vault(project, join(tmp, 'vault'));
  const id = vault.reserve();
  const base = join(vault.dir(id), 'base');
  const proof = join(tmp, 'proof');
  for (const dir of [base, proof]) put(join(dir, 'Cargo.lock'), lock);
  const hash = 'a'.repeat(16);
  const unit = join('target', 'release', 'build', 'serde', hash);
  const fp = join(base, unit, 'fingerprint');
  put(join(fp, 'lib-serde'), '0123456789abcdef');
  put(join(fp, 'lib-serde.json'), '{"rustc":1}');
  put(join(fp, 'dep-lib-serde'));
  put(join(fp, 'invoked.timestamp'));
  const artifact = join(unit, 'out', 'libserde-' + hash + '.rlib');
  const file = join(base, artifact);
  put(file, 'original');
  const rename = fs.renameSync;
  let published = false;
  const hook = t.mock.method(fs, 'renameSync', (from, to) => {
    rename(from, to);
    if (to === join(vault.home, '.cargo-libraries-v2')) {
      published = true;
      // Another build writes the same path after the cache received the original.
      if (fs.existsSync(file)) rename(file, join(tmp, 'old'));
      put(file, 'replaced');
    }
  });
  syncBuiltinESMExports();
  try {
    vault.saveLibraries(id);
  } finally {
    hook.mock.restore();
    syncBuiltinESMExports();
  }
  assert.ok(published);
  lendLibraries(vault.home, proof);
  assert.equal(fs.readFileSync(join(proof, artifact), 'utf8'), 'original');
  assert.equal(fs.readFileSync(file, 'utf8'), 'replaced');
});
