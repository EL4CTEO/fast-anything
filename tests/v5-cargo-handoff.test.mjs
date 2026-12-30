import assert from 'node:assert/strict';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import test from 'node:test';
import { keepLibraries, lendLibraries, takeLibraries } from '../dist/cargo.js';
import { copy, saveLibraries, snapshot } from '../dist/checkout.js';
import { Vault } from '../dist/workspace.js';

const windows = { skip: process.platform !== 'win32' };
const lock = `version = 4
[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
`;
const unit = join('release', 'build', 'serde', 'a'.repeat(16));
const marker = join(unit, 'fingerprint', 'lib-serde');
const artifact = join(unit, 'out', 'libserde-' + 'a'.repeat(16) + '.rlib');
const target = (tree) => join(tree, 'target');
const read = (tree, file = artifact) => fs.readFileSync(join(target(tree), file), 'utf8');
const empty = (tree) => assert.ok(!fs.existsSync(target(tree)), 'a missed checkout must start cold');
const progress = () => {};

function put(root, path, text = 'data') {
  const file = join(root, path);
  fs.mkdirSync(dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
  fs.utimesSync(file, 1700000000, 1700000000);
}
function build(tree, bytes = 'good') {
  const root = target(tree);
  put(root, marker, '0123456789abcdef');
  put(root, marker + '.json', '{"rustc":1}');
  put(root, join(unit, 'fingerprint', 'dep-lib-serde'));
  put(root, join(unit, 'fingerprint', 'invoked.timestamp'));
  put(root, artifact, bytes);
}

function libraryMetadata(tree) {
  const stem = 'serde-' + 'a'.repeat(16);
  put(target(tree), join(unit, 'out', stem + '.d'));
  put(target(tree), join(unit, 'out', 'lib' + stem + '.rmeta'));
}
function complete(tree) {
  assert.equal(read(tree), 'good');
  assert.equal(read(tree, marker), '0123456789abcdef');
  assert.ok(!fs.existsSync(join(target(tree), 'snapshot')));
}

function fixture(t) {
  const temp = fs.mkdtempSync(join(tmpdir(), 'fa cargo '));
  const prior = process.env.CARGO_TARGET_DIR;
  delete process.env.CARGO_TARGET_DIR;
  t.after(() => {
    if (prior === undefined) delete process.env.CARGO_TARGET_DIR;
    else process.env.CARGO_TARGET_DIR = prior;
    fs.rmSync(temp, { recursive: true, force: true, maxRetries: 5 });
  });
  const tree = (name) => {
    const root = join(temp, name);
    put(root, 'Cargo.lock', lock);
    return root;
  };
  const vault = new Vault(tree('project'), join(temp, 'vault'));
  const home = vault.home;
  fs.mkdirSync(home, { recursive: true });
  function seed() {
    const producer = tree('producer');
    build(producer);
    keepLibraries(home, producer);
    const store = fs.readdirSync(home).find((dir) => fs.existsSync(join(home, dir, artifact)));
    assert.ok(store);
    return join(home, store);
  }
  return { home, vault, seed, tree, base: tree('base'), proof: tree('proof') };
}

for (const kind of ['extra file', 'hard link', 'junction']) {
  test('scan handoff declines a cache containing an unexpected ' + kind, windows, (t) => {
    const { home, seed, tree, base, proof } = fixture(t);
    const store = seed();
    const outside = tree('outside');
    const extra = join(store, 'release', 'other');
    if (kind === 'extra file') put(store, 'release/other', 'keep');
    if (kind === 'hard link') fs.linkSync(join(store, artifact), join(outside, 'shared'));
    if (kind === 'junction') fs.symlinkSync(outside, extra, 'junction');
    assert.equal(takeLibraries(home, base), undefined);
    empty(base);
    lendLibraries(home, proof);
    complete(proof);
    assert.ok(!fs.existsSync(join(target(proof), 'release', 'other')));
    put(target(proof), artifact, 'edit');
    assert.equal(fs.readFileSync(join(store, artifact), 'utf8'), 'good');
    assert.equal(fs.readFileSync(join(outside, 'Cargo.lock'), 'utf8'), lock);
    if (kind === 'hard link') assert.equal(fs.readFileSync(join(outside, 'shared'), 'utf8'), 'good');
    if (kind === 'extra file') assert.equal(fs.readFileSync(extra, 'utf8'), 'keep');
  });
}

test(
  'a locked scan can take a verified build while proof copies remain independent',
  windows,
  async (t) => {
    const { vault, home, proof } = fixture(t);
    await vault.locked(async () => {
      const scan = { cargoTarget: { package: 'app' } };
      const first = await snapshot(vault, progress, undefined, 'scan');
      empty(first.base);
      build(first.base);
      await saveLibraries(vault, first, scan, progress);
      const previous = join(first.state, 'a1', 'proof');
      await copy(vault, first, previous, progress);
      complete(previous);
      const racing = join(first.state, 'a2', 'proof');
      const [warm] = await Promise.all([
        snapshot(vault, progress, undefined, 'scan'),
        copy(vault, first, racing, progress),
      ]);
      assert.ok(warm.loan);
      complete(warm.base);
      if (fs.existsSync(target(racing))) complete(racing);
      put(target(previous), artifact, 'edit');
      complete(warm.base);
      lendLibraries(home, proof);
      empty(proof);
      await saveLibraries(vault, warm, scan, progress);
      lendLibraries(home, proof);
      complete(proof);
      assert.equal(read(previous), 'edit');
    });
  },
);

for (const changed of [false, true]) {
  const action = changed ? 'rejects a changed baseline' : 'restores the original cache';
  test('a failed scan ' + action, windows, (t) => {
    const { home, seed, base, proof } = fixture(t);
    seed();
    const loan = takeLibraries(home, base);
    assert.ok(loan);
    complete(base);
    if (changed) put(target(base), artifact, 'edit');
    keepLibraries(home, base, true, loan);
    lendLibraries(home, proof);
    if (changed) empty(proof);
    else complete(proof);
  });
}

function intercept(t, method, handler, run) {
  const original = fs[method];
  const mock = t.mock.method(fs, method, (...args) => handler(original, ...args));
  syncBuiltinESMExports();
  try {
    return run();
  } finally {
    mock.mock.restore();
    syncBuiltinESMExports();
  }
}

test('a known cache miss never rescans or copies invalid libraries', windows, (t) => {
  for (const reason of ['lockfile', 'content']) {
    const { home, seed, base } = fixture(t);
    const store = seed();
    if (reason === 'lockfile') put(base, 'Cargo.lock', lock + '\n# change\n');
    else put(store, artifact, 'edit');
    let locks = 0,
      copies = 0;
    intercept(
      t,
      'readFileSync',
      (read, file, ...args) => {
        if (file === join(base, 'Cargo.lock')) locks++;
        return read(file, ...args);
      },
      () =>
        intercept(
          t,
          'copyFileSync',
          (copy, ...args) => {
            copies++;
            return copy(...args);
          },
          () => takeLibraries(home, base, true),
        ),
    );
    assert.equal(locks, 1, reason);
    assert.equal(copies, 0, reason);
    empty(base);
  }
});

test('an unrelated file still allows a verified copy, never a full handoff', windows, (t) => {
  const { home, seed, base } = fixture(t);
  const store = seed();
  put(store, 'release/other', 'keep');
  assert.equal(takeLibraries(home, base, true), undefined);
  complete(base);
  assert.equal(fs.existsSync(join(target(base), 'release/other')), false);
  assert.equal(fs.readFileSync(join(store, 'release/other'), 'utf8'), 'keep');
});

test('skip staging before touching any intermediates if the cache cannot be replaced', windows, (t) => {
  const { home, seed, base } = fixture(t);
  const store = seed();
  put(store, 'snapshot', 'partial');
  build(base);
  let touched = false;
  intercept(
    t,
    'mkdtempSync',
    (mk, ...args) => {
      touched = true;
      return mk(...args);
    },
    () => keepLibraries(home, base, true),
  );
  assert.equal(touched, false);
  assert.equal(fs.readFileSync(join(store, 'snapshot'), 'utf8'), 'partial');
  complete(base);
});

test('a complete rlib moves as a unit only without additional runtime files or links', windows, (t) => {
  for (const kind of ['ordinary', 'runtime', 'linked']) {
    const { home, base, proof, tree } = fixture(t);
    build(base);
    libraryMetadata(base);
    const directory = join(target(base), unit);
    const extra = join(unit, 'out', 'provider.dll');
    const linked = join(tree('other'), 'linked');
    if (kind === 'runtime') put(target(base), extra, 'provider');
    if (kind === 'linked') fs.linkSync(join(target(base), artifact), linked);
    keepLibraries(home, base, true);
    if (kind === 'ordinary' && fs.realpathSync.native(target(base)) === target(base))
      assert.equal(fs.existsSync(directory), false);
    if (kind === 'runtime') assert.equal(read(base, extra), 'provider');
    if (kind === 'linked') assert.equal(fs.readFileSync(linked, 'utf8'), 'good');
    lendLibraries(home, proof);
    complete(proof);
  }
});

test('failed publication restores a whole directory of compiler metadata', windows, (t) => {
  const { home, base, seed } = fixture(t);
  const store = seed();
  assert.ok(takeLibraries(home, base));
  libraryMetadata(base);
  intercept(
    t,
    'renameSync',
    (rename, from, to) => {
      if (to === store) throw Object.assign(new Error('busy'), { code: 'EBUSY' });
      rename(from, to);
    },
    () => keepLibraries(home, base, true),
  );
  complete(base);
  assert.equal(read(base, join(unit, 'out', 'serde-' + 'a'.repeat(16) + '.d')), 'data');
});

test('a busy snapshot marker never escapes into a checkout with no loan', windows, (t) => {
  const { home, seed, base, proof } = fixture(t);
  seed();
  const loan = intercept(
    t,
    'unlinkSync',
    (unlink, file) => {
      if (basename(file) === 'snapshot') throw Object.assign(new Error('busy'), { code: 'EBUSY' });
      unlink(file);
    },
    () => takeLibraries(home, base),
  );
  if (loan) complete(base);
  else {
    empty(base);
    lendLibraries(home, proof);
    complete(proof);
  }
});

test('failed cache publication preserves the only copy of a compiler output', windows, (t) => {
  const { home, seed, base } = fixture(t);
  const store = seed();
  assert.ok(takeLibraries(home, base));
  let busy = false;
  intercept(
    t,
    'renameSync',
    (rename, from, to) => {
      if (to === store) {
        busy = true;
        throw Object.assign(new Error('busy'), { code: 'EBUSY' });
      }
      rename(from, to);
    },
    () => keepLibraries(home, base, true),
  );
  assert.ok(busy);
  complete(base);
});

test('a late recovery cannot replace a newer snapshot published while it was copying', windows, (t) => {
  const { home, seed, tree, base, proof } = fixture(t);
  seed();
  const loan = takeLibraries(home, base);
  assert.ok(loan);
  const newer = tree('newer');
  build(newer, 'next');
  let published = false;
  intercept(
    t,
    'copyFileSync',
    (copy, ...args) => {
      copy(...args);
      if (!published) {
        published = true;
        keepLibraries(home, newer);
      }
    },
    () => keepLibraries(home, base, true, loan),
  );
  assert.ok(published);
  lendLibraries(home, proof);
  assert.equal(read(proof), 'next');
});
