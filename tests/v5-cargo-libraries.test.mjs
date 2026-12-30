import assert from 'node:assert/strict';
import test from 'node:test';
import {
  existsSync,
  linkSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { externalPackages, keepLibraries, lendLibraries } from '../dist/cargo.js';
import { copy } from '../dist/checkout.js';
import { Vault, git } from '../dist/workspace.js';

const lock = `version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = ["serde", "local"]

[[package]]
name = "local"
version = "0.1.0"

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "00"

[[package]]
name = "twice"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "twice"
version = "2.0.0"
`;

test('only packages from elsewhere are shared, and none that shares a name with one of the project', () => {
  assert.deepEqual([...externalPackages(lock)], ['serde']);
  assert.deepEqual([...externalPackages(lock.replaceAll('\n', '\r\n'))], ['serde']);
  assert.equal(externalPackages('').size, 0);
  assert.equal(externalPackages(lock.replace('name = "local"', 'name = "Serde"')).size, 0);
});

function put(tree, file, text = 'x') {
  const path = join(tree, file);
  mkdirSync(join(path, '..'), { recursive: true });
  writeFileSync(path, text);
  return path;
}

function fixture(t) {
  const previous = process.env.CARGO_TARGET_DIR;
  delete process.env.CARGO_TARGET_DIR;
  const home = mkdtempSync(join(tmpdir(), 'fa cargo '));
  t.after(() => {
    if (previous === undefined) delete process.env.CARGO_TARGET_DIR;
    else process.env.CARGO_TARGET_DIR = previous;
    rmSync(home, { recursive: true, force: true, maxRetries: 5 });
  });
  const tree = (name, contents = lock) => {
    const dir = join(home, 's1', name);
    put(dir, 'Cargo.lock', contents);
    return dir;
  };
  return {
    home,
    tree,
    first: tree('base'),
    second: tree('proof'),
    store: join(home, '.cargo-libraries-v2'),
  };
}

function library(tree, { name = 'serde', profile = 'release', id = 'a'.repeat(16) } = {}) {
  const unit = join(profile, 'build', name, id);
  const root = join(tree, 'target', unit);
  const marker = put(root, 'fingerprint/lib-' + name, '271ba0bb1a2d663a');
  put(root, 'fingerprint/lib-' + name + '.json', '{"rustc":1}');
  put(root, 'fingerprint/dep-lib-' + name);
  put(root, 'fingerprint/invoked.timestamp');
  const relative = join(unit, 'out', 'lib' + name + '-' + id + '.rlib');
  const file = put(join(tree, 'target'), relative, 'library');
  return { file, unit, root, marker, relative };
}

test('drafts skip cached libraries while both verification copies still borrow them', async (t) => {
  const { home, first } = fixture(t);
  const file = 'src/main.rs';
  put(first, file, 'fn main() {}\n');
  const vault = new Vault(first, join(home, 'vault'));
  const taken = await vault.snapshot();
  const made = library(taken.base);
  keepLibraries(vault.home, taken.base);
  const trial = join(taken.state, 'a1');
  const edit = join(trial, 'edit');
  const progress = () => {};
  await copy(vault, taken, edit, progress, undefined, 'draft');
  assert.ok(!existsSync(join(edit, 'target')));
  assert.equal(readFileSync(join(edit, 'Cargo.lock'), 'utf8'), lock);
  const updated = 'fn main() { println!("edited"); }\n';
  put(edit, file, updated);
  put(edit, 'target/release/app.exe', 'local build');
  const { paths, patch } = vault.patch(taken, { id: 'a1', focus: { file }, choice: { kind: 'local' } });
  assert.deepEqual(paths, [file]);
  for (const role of ['proof', 'control']) {
    const dest = join(trial, role);
    await copy(vault, taken, dest, progress);
    if (role === 'proof') git(dest, ['apply', '--index', '-'], Buffer.from(patch));
    assert.equal(readFileSync(join(dest, file), 'utf8'), role === 'proof' ? updated : 'fn main() {}\n');
    assert.equal(readFileSync(join(dest, 'target', made.relative), 'utf8'), 'library');
    assert.ok(!existsSync(join(dest, 'target/release/app.exe')));
  }
});

test('a new copy gets the compiled libraries and never the project itself', (t) => {
  const { home, tree, first, second } = fixture(t);
  const made = library(first);
  for (const name of ['app', 'local', 'twice']) library(first, { name });
  const other = library(first, { profile: 'x86_64-pc-windows-msvc/release' });
  put(first, 'target/release/app.exe', 'program');

  keepLibraries(home, first);
  lendLibraries(home, second);
  const at = (...path) => join(second, 'target', ...path);
  assert.equal(readFileSync(at(made.relative), 'utf8'), 'library');
  assert.ok(Math.abs(statSync(at(made.relative)).mtimeMs - statSync(made.file).mtimeMs) < 1);
  assert.ok(existsSync(at(other.relative)));
  for (const own of ['app', 'local', 'twice']) assert.ok(!existsSync(at('release', 'build', own)), own);
  assert.ok(!existsSync(at('release', 'app.exe')));

  const third = tree('third');
  put(third, 'target/keep.txt');
  lendLibraries(home, third);
  assert.ok(!existsSync(join(third, 'target', 'release')));
});

test('changing a borrowed output or fingerprint cannot change the baseline, cache or later trials', (t) => {
  const { home, tree, first, second } = fixture(t);
  const made = library(first);
  const original = join(home, 'original.rlib');
  linkSync(made.file, original);
  keepLibraries(home, first);
  lendLibraries(home, second);
  writeFileSync(join(second, 'target', made.relative), 'new');
  writeFileSync(join(second, 'target', made.unit, 'fingerprint/lib-serde'), '');
  assert.equal(readFileSync(original, 'utf8'), 'library');
  assert.equal(readFileSync(made.marker, 'utf8'), '271ba0bb1a2d663a');
  writeFileSync(made.file, 'baseline changed');
  const third = tree('third');
  lendLibraries(home, third);
  assert.equal(readFileSync(join(third, 'target', made.relative), 'utf8'), 'library');
});

test('an unfinished rebuild, missing output or linked unit is never published', (t) => {
  const { home, first, second, store } = fixture(t);
  const unfinished = library(first);
  writeFileSync(unfinished.marker, '');
  const missing = library(first, { id: 'b'.repeat(16) });
  rmSync(missing.file);
  const linked = library(first, { id: 'c'.repeat(16) });
  symlinkSync(unfinished.root, join(linked.root, 'other'), 'junction');
  const partial = library(first, { id: '.d.123' });
  keepLibraries(home, first);
  assert.ok(!existsSync(store));
  const ok = library(first, { id: 'e'.repeat(16) });
  keepLibraries(home, first);
  lendLibraries(home, second);
  for (const { unit } of [unfinished, missing, linked, partial])
    assert.ok(!existsSync(join(second, 'target', unit)));
  assert.ok(existsSync(join(second, 'target', ok.relative)));
});

test('changed locks and truncated caches miss, and a fresh baseline can repair the cache', (t) => {
  const { home, first, second, tree, store } = fixture(t);
  const made = library(first);
  keepLibraries(home, first);
  const changed = tree('changed', lock.replace('checksum = "00"', 'checksum = "01"'));
  lendLibraries(home, changed);
  assert.ok(!existsSync(join(changed, 'target')));
  writeFileSync(join(store, made.relative), 'truncated');
  lendLibraries(home, second);
  assert.ok(!existsSync(join(second, 'target')));
  keepLibraries(home, first);
  lendLibraries(home, second);
  assert.equal(readFileSync(join(second, 'target', made.relative), 'utf8'), 'library');

  const next = library(changed, { id: 'b'.repeat(16) });
  keepLibraries(home, changed);
  assert.ok(!existsSync(join(store, made.relative)));
  assert.ok(existsSync(join(store, next.relative)));
  assert.ok(!readdirSync(home).some((name) => name.startsWith('.cargo-tmp-')));
});

test('redirected targets and cache roots do not receive writes', (t) => {
  const { home, first, second, store } = fixture(t);
  library(first);
  const outside = join(home, 'outside');
  put(outside, 'keep');
  process.env.CARGO_TARGET_DIR = outside;
  keepLibraries(home, first);
  assert.ok(!existsSync(store));
  delete process.env.CARGO_TARGET_DIR;
  symlinkSync(outside, store, 'junction');
  keepLibraries(home, first);
  assert.deepEqual(readdirSync(outside), ['keep']);
  rmSync(store);
  keepLibraries(home, first);
  symlinkSync(outside, join(second, 'target'), 'junction');
  lendLibraries(home, second);
  assert.deepEqual(readdirSync(outside), ['keep']);
});

test('Cargo build scripts need separate complete compile and run units', (t) => {
  const { home, first, second } = fixture(t);
  const compiled = join('target/release/build/serde', 'a'.repeat(16));
  const run = join('target/release/build/serde', 'b'.repeat(16));
  const unfinished = join('target/release/build/serde', 'c'.repeat(16));
  const script = 'build-script-build-script-build';
  for (const dir of [compiled, run, unfinished]) {
    const marker = dir === compiled ? script : 'run-' + script;
    put(first, join(dir, 'fingerprint', marker), '0123456789abcdef');
    put(first, join(dir, 'fingerprint', marker + '.json'), '{"rustc":1}');
  }
  put(first, join(compiled, 'fingerprint', 'dep-' + script));
  put(first, join(compiled, 'fingerprint/invoked.timestamp'));
  put(first, join(compiled, 'out/build_script_build.exe'));
  for (const dir of [run, unfinished]) {
    put(first, join(dir, 'run/invoked.timestamp'));
    put(first, join(dir, 'run/root-output'), join(first, dir, 'out'));
    put(first, join(dir, 'out/generated.rs'));
  }
  put(first, join(run, 'run/stdout'), '');
  keepLibraries(home, first);
  lendLibraries(home, second);
  assert.ok(existsSync(join(second, compiled, 'out/build_script_build.exe')));
  assert.ok(existsSync(join(second, run, 'out/generated.rs')));
  assert.ok(!existsSync(join(second, unfinished)));
});
