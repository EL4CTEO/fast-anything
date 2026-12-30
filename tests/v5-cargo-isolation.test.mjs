import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { Engine } from '../dist/engine.js';

const binary = 'target/debug/spazio' + (process.platform === 'win32' ? '.exe' : '');
const source = 'src/bin/spazio.rs';
const program = 'fn main() { println!("files=42 {:?}", std::env::args().skip(1).collect::<Vec<_>>()); }';
const args = ['--bench', 'a folder', '--target-dir', 'data', '--locked'];

test('Cargo measures the selected executable and keeps the original and trial builds separate', async (t) => {
  if (spawnSync('cargo', ['--version'], { stdio: 'ignore' }).status !== 0)
    return t.skip('cargo is not installed');
  const dir = mkdtempSync(join(tmpdir(), 'fa cargo '));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const home = join(dir, 'home');
  const root = join(dir, 'project');
  const external = join(dir, 'shared builds');
  const intermediate = join(dir, 'shared intermediate');
  const externalLock = join(dir, 'shared lock', 'Cargo.lock');
  const env = join(dir, 'env builds');
  const explicit = join(dir, 'flag builds');
  const before = {
    FAST_ANYTHING_HOME: process.env.FAST_ANYTHING_HOME,
    CARGO_TARGET_DIR: process.env.CARGO_TARGET_DIR,
    CARGO_BUILD_BUILD_DIR: process.env.CARGO_BUILD_BUILD_DIR,
    CARGO_RESOLVER_LOCKFILE_PATH: process.env.CARGO_RESOLVER_LOCKFILE_PATH,
  };
  t.after(() => {
    for (const [k, v] of Object.entries(before)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  });
  process.env.FAST_ANYTHING_HOME = home;
  delete process.env.CARGO_TARGET_DIR;
  delete process.env.CARGO_RESOLVER_LOCKFILE_PATH;
  process.env.CARGO_BUILD_BUILD_DIR = intermediate;
  mkdirSync(join(root, 'src/bin'), { recursive: true });
  mkdirSync(join(root, '.cargo'));
  writeFileSync(
    join(root, 'Cargo.toml'),
    '[package]\nname="tools"\nversion="0.1.0"\nedition="2021"\ndefault-run="spazio"\n',
  );
  writeFileSync(join(root, '.cargo/config.toml'), '[build]\ntarget-dir=' + JSON.stringify(external) + '\n');
  writeFileSync(join(root, source), program);
  writeFileSync(join(root, 'src/bin/other.rs'), 'compile_error!("building an unrelated binary");');
  const engine = new Engine(root);
  async function check(input) {
    const { scan, session } = await engine.execute('scan', { whole: true, ...input });
    assert.deepEqual(scan.profileArgv, [binary, ...args]);
    assert.equal(scan.hot[0]?.symbol.file, source);
    assert.equal(scan.level, 'workload');
    assert.ok(scan.buildSeconds > 0);
    const state = engine.vault.dir(session);
    assert.ok(existsSync(join(state, 'base', binary)));
    assert.equal(
      readFileSync(join(state, 'baseline/stdout.txt'), 'utf8').trim(),
      'files=42 ' + JSON.stringify(args).replaceAll('","', '", "'),
    );
    for (const path of [
      external,
      intermediate,
      externalLock,
      env,
      explicit,
      join(root, 'target'),
      join(root, 'Cargo.lock'),
    ])
      assert.ok(!existsSync(path), path);
    return session;
  }
  const argv = ['cargo', 'run', '--quiet', '--bin', 'spazio', '--', ...args];
  await check({ argv });
  process.env.CARGO_TARGET_DIR = env;
  await check({
    argv: [
      'cargo',
      '--config',
      'build.build-dir=' + JSON.stringify(intermediate),
      'r',
      '--bin=spazio',
      '--',
      ...args,
    ],
  });
  process.env.CARGO_RESOLVER_LOCKFILE_PATH = externalLock;
  await assert.rejects(engine.execute('scan', { whole: true, argv }), /lockfile outside the private copy/);
  assert.ok(!existsSync(externalLock));
  delete process.env.CARGO_RESOLVER_LOCKFILE_PATH;
  await assert.rejects(
    engine.execute('scan', {
      whole: true,
      argv: [
        'cargo',
        'run',
        '--config',
        'resolver.lockfile-path=' + JSON.stringify(externalLock),
        '--bin=spazio',
      ],
    }),
    /lockfile outside the private copy/,
  );
  assert.ok(!existsSync(externalLock));
  await check({ argv: ['cargo', 'run', '--target-dir', explicit, '--', ...args] });
  await check({ argv: [binary, ...args] });
  writeFileSync(join(root, 'fast.toml'), '[[workload]]\nname="count"\nrun=' + JSON.stringify(argv) + '\n');
  const session = await check({ workload: 'count' });
  const draft = await engine.execute('prepare', { session, mode: 'native', focus: source });
  writeFileSync(join(draft.workspace, source), program.replace('files=42', 'files=41'));
  const result = await engine.execute('verify', { session, attempt: draft.attempt.id, runs: 3 });
  assert.equal(result.attempt.result.status, 'rejected');
  assert.match(result.attempt.result.reason, /output/);
  if (process.platform === 'win32') {
    const state = engine.vault.dir(session);
    const dir = join(state, draft.attempt.id);
    assert.deepEqual(
      readdirSync(dir).filter((entry) => /^(?:control|c)-[0-9a-f]{10}$/.test(entry)),
      [],
    );
    assert.ok(existsSync(join(state, 'base', binary)));
    assert.match(readFileSync(join(draft.workspace, source), 'utf8'), /files=41/);
  }
  assert.equal(readFileSync(join(root, source), 'utf8'), program);
  assert.ok(!existsSync(env) && !existsSync(external));
});
