import assert from 'node:assert/strict';
import fs from 'node:fs';
import { registerHooks } from 'node:module';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import test from 'node:test';
import { keepLibraries, lendLibraries } from '../dist/cargo.js';
import { copy, snapshot } from '../dist/checkout.js';
import { Vault, git } from '../dist/workspace.js';

const lock = `version = 4
[[package]]
name = "app"
version = "0.1.0"
dependencies = ["serde"]

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
`;
const id = 'a'.repeat(16);
const unit = (name, hash = id) => join('target', 'release', 'build', name, hash);
const out = (name) => join(unit(name), 'out', 'lib' + name + '-' + id);
const artifact = out('serde') + '.rlib';
const metadata = out('serde') + '.rmeta';
const program = join('target', 'release', 'app.exe');
const command = { argv: ['cargo', 'run', '--release'] };
const rust = { cargoTarget: { package: 'app', buildHash: 'test' } };
const read = (root, path) => fs.readFileSync(join(root, path), 'utf8');
const missing = (root, path) => assert.ok(!fs.existsSync(join(root, path)), path);

function put(root, path, text = 'data') {
  const file = join(root, path);
  fs.mkdirSync(dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
}

function library(root, name = 'serde') {
  const fp = join(unit(name), 'fingerprint');
  put(root, join(fp, 'lib-' + name), '0123456789abcdef');
  put(root, join(fp, 'lib-' + name + '.json'), '{"rustc":1}');
  put(root, join(fp, 'invoked.timestamp'));
  put(root, join(fp, 'dep-lib-' + name));
  put(root, out(name) + '.rlib', name);
  put(root, out(name) + '.rmeta');
}

// Keep real package selection, checkout workers, session saving, cache and cleanup.
// Only the workload is simulated. No Rust toolchain or benchmark is required.
const fake =
  'data:text/javascript,' +
  encodeURIComponent(`
  export const bin = 'stub', errorText = e => e.message;
  export let worker;
  export function use(fn) { worker = fn }
`);
async function measure(vault, options, build, signal) {
  const loader = registerHooks({
    resolve(id, context, next) {
      if (id === '../system.js' && context.parentURL?.endsWith('/engine/scanning.js?cargo-session'))
        return { shortCircuit: true, url: fake };
      return next(id, context);
    },
  });
  try {
    const { use } = await import(fake);
    use(({ base }) => ({ level: 'workload', command: 'sample', notes: [], hot: [], ...build(base) }));
    const { scan } = await import('../dist/engine/scanning.js?cargo-session');
    const saved = await scan({ vault, progress() {}, signal }, { whole: true, ...options });
    const session = vault.load(saved.id);
    const state = vault.dir(session.id);
    return { session, base: join(state, 'base'), proof: join(state, 'a1', 'proof') };
  } finally {
    loader.deregister();
  }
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
  const project = join(temp, 'project');
  put(project, 'Cargo.lock', lock);
  put(project, 'src/main.rs', 'fn main() {}\n');
  const vault = new Vault(project, join(temp, 'vault'));
  const fresh = join(temp, 'fresh');
  put(fresh, 'Cargo.lock', lock);
  function warm(bytes) {
    const previous = join(temp, 'previous');
    put(previous, 'Cargo.lock', lock);
    library(previous);
    if (bytes) put(previous, artifact, Buffer.alloc(bytes, 7));
    fs.utimesSync(join(previous, artifact), 1700000000, 1700000000);
    fs.mkdirSync(vault.home, { recursive: true });
    keepLibraries(vault.home, previous);
    const path = fs
      .readdirSync(vault.home, { recursive: true })
      .find((p) => basename(p) === basename(artifact));
    assert.ok(path);
    return join(vault.home, path);
  }
  return { vault, project, fresh, warm };
}

for (const original of ['intact', 'changed', 'missing']) {
  test(
    `cancelled builds discard new units and check the original (${original})`,
    { skip: process.platform !== 'win32' },
    async (t) => {
      const { vault, fresh, warm } = fixture(t);
      warm();
      const store = join(vault.home, '.cargo-libraries-v2');
      const seal = read(store, 'snapshot');
      const stop = new AbortController();
      function build(base) {
        assert.equal(read(base, artifact), 'serde');
        missing(store, 'snapshot');
        fs.cpSync(join(base, 'target', 'release'), join(base, 'target', 'debug'), { recursive: true });
        if (original === 'missing') fs.unlinkSync(join(base, artifact));
        if (original === 'changed') {
          put(base, artifact, 'other');
          fs.utimesSync(join(base, artifact), 1700000000, 1700000000);
        }
        stop.abort();
        return rust;
      }
      await assert.rejects(
        vault.locked(() => measure(vault, command, build, stop.signal)),
        /aborted/i,
      );
      assert.deepEqual(vault.list(), []);
      lendLibraries(vault.home, fresh);
      if (original === 'intact') {
        assert.equal(read(store, 'snapshot'), seal);
        assert.equal(read(fresh, artifact), 'serde');
        missing(store, 'debug');
        missing(fresh, 'target/debug');
      } else {
        missing(store, 'snapshot');
        missing(fresh, 'target');
      }
    },
  );
}

test(
  'cancelling while a scan takes the warm cache returns it before discarding the snapshot',
  { skip: process.platform !== 'win32' },
  async (t) => {
    const { vault, fresh, warm } = fixture(t);
    const bytes = 8 * 1024 ** 2;
    const saved = warm(bytes);
    const stop = new AbortController();
    const watcher = fs.watch(vault.home, () => {
      if (!fs.existsSync(saved)) stop.abort();
    });
    try {
      await assert.rejects(
        vault.locked(() => snapshot(vault, () => {}, stop.signal, 'scan')),
        /cancelled/i,
      );
    } finally {
      watcher.close();
    }
    assert.ok(stop.signal.aborted);
    assert.deepEqual(vault.list(), []);
    lendLibraries(vault.home, fresh);
    assert.equal(fs.statSync(join(fresh, artifact)).size, bytes);
    assert.equal(read(fresh, metadata), 'data');
  },
);

test(
  'a failed checkout progress callback cannot take the warm cache',
  { skip: process.platform !== 'win32' },
  async (t) => {
    const { vault, fresh, warm } = fixture(t);
    warm();
    const fail = () => {
      throw new Error('Checkout observer stopped');
    };
    await assert.rejects(
      vault.locked(() => snapshot(vault, fail, undefined, 'scan')),
      /observer stopped/,
    );
    lendLibraries(vault.home, fresh);
    assert.equal(read(fresh, artifact), 'serde');
  },
);

test(
  'failed dependency setup preserves the cache for the next scan',
  { skip: process.platform !== 'win32' },
  async (t) => {
    const { vault, project, fresh, warm } = fixture(t);
    warm();
    put(project, '.gitignore', 'node_modules/\n');
    put(project, 'node_modules/.bin', 'unexpected regular file');
    await assert.rejects(
      vault.locked(() => snapshot(vault, () => {}, undefined, 'scan')),
      /\.bin/,
    );
    lendLibraries(vault.home, fresh);
    assert.equal(read(fresh, artifact), 'serde');
  },
);

for (const [description, options] of [
  ['direct Node', { argv: [process.execPath, 'driver.mjs'] }],
  ['named Python', { workload: 'python' }],
]) {
  test('a ' + description + ' workload skips warm Cargo outputs in both copies', async (t) => {
    const { vault, project, warm } = fixture(t);
    warm();
    put(project, 'driver.mjs', 'console.log(1)\n');
    put(project, 'driver.py', 'print(1)\n');
    put(project, 'fast.toml', '[[workload]]\nname="python"\nrun=["python3.12","driver.py"]\n');
    const { session, proof } = await measure(vault, options, (base) => missing(base, 'target'));
    await copy(vault, session, proof, () => {});
    missing(proof, 'target');
  });
}

test('a saved Rust session releases external intermediates and lends them to verification', async (t) => {
  const { vault } = fixture(t);
  const dll = join(unit('serde'), 'out', 'support.dll');
  const { session, base, proof } = await measure(vault, command, (tree) => {
    library(tree);
    library(tree, 'app');
    put(tree, program);
    put(tree, dll);
    return rust;
  });
  missing(base, artifact);
  missing(base, metadata);
  assert.equal(read(base, out('app') + '.rlib'), 'app');
  assert.equal(read(base, program), 'data');
  assert.equal(read(base, dll), 'data');
  await copy(vault, session, proof, () => {});
  assert.equal(read(proof, artifact), 'serde');
  assert.equal(read(proof, metadata), 'data');
  missing(proof, unit('app'));
  missing(proof, program);
});

test('a target tracked with the sources is neither compacted nor shared', async (t) => {
  const { vault, project, fresh } = fixture(t);
  library(project);
  git(project, ['init', '-q', '--template=']);
  git(project, ['add', '-f', '--', 'target']);
  const { base } = await measure(vault, command, () => rust);
  assert.equal(read(base, artifact), 'serde');
  assert.equal(read(project, artifact), 'serde');
  lendLibraries(vault.home, fresh);
  missing(fresh, 'target');
});

test('an explicit target directory disables cleanup and publication', async (t) => {
  const { vault, fresh, project } = fixture(t);
  const redirect = join(project, 'scratch');
  process.env.CARGO_TARGET_DIR = redirect;
  const { base } = await measure(vault, command, (tree) => {
    library(tree);
    return rust;
  });
  assert.equal(read(base, artifact), 'serde');
  assert.ok(!fs.existsSync(redirect));
  delete process.env.CARGO_TARGET_DIR;
  lendLibraries(vault.home, fresh);
  missing(fresh, 'target');
});

test('generated build-script outputs survive even when named like compiler files', async (t) => {
  const { vault } = fixture(t);
  const run = unit('serde', 'b'.repeat(16));
  const pdb = join(run, 'out', 'build_script_build.pdb');
  const nested = join(run, 'out', artifact);
  const { base } = await measure(vault, command, (tree) => {
    const marker = join(run, 'fingerprint', 'run-build-script-build-script-build');
    put(tree, marker, '0123456789abcdef');
    put(tree, marker + '.json', '{"rustc":1}');
    put(tree, join(run, 'run/stdout'), '');
    put(tree, join(run, 'run/invoked.timestamp'));
    put(tree, join(run, 'run/root-output'), join(tree, run, 'out'));
    put(tree, pdb);
    put(tree, nested);
    return rust;
  });
  assert.equal(read(base, pdb), 'data');
  assert.equal(read(base, nested), 'data');
});

test('damage during a configured Cargo build leaves at least one usable copy', async (t) => {
  const { vault, warm, fresh, project } = fixture(t);
  put(project, 'fast.toml', '[checks]\nbuild=["cargo","build","--release"]\n');
  put(project, 'driver.mjs', 'console.log(1)\n');
  const saved = warm();
  const { base } = await measure(vault, { argv: ['node', 'driver.mjs'] }, (tree) => {
    assert.equal(read(tree, artifact), 'serde');
    fs.writeFileSync(saved, 'other');
    return rust;
  });
  lendLibraries(vault.home, fresh);
  const intact = fs.existsSync(join(fresh, artifact)) ? fresh : base;
  assert.equal(read(intact, artifact), 'serde');
});
