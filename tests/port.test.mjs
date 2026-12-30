import { test } from 'node:test';
import assert from 'node:assert/strict';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { mkdtempSync, readFileSync, rmSync, existsSync, cpSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { Engine } from '../dist/engine.js';

test('a Rust port is built, verified, deployed with its library and reverted byte-for-byte', async (t) => {
  const temp = mkdtempSync(join(tmpdir(), 'fast-anything-ffi-'));
  t.after(() => rmSync(temp, { recursive: true, force: true, maxRetries: 5 }));
  process.env.FAST_ANYTHING_HOME = join(temp, 'home');
  const root = join(temp, 'app');
  cpSync(resolve('examples/kernel'), root, { recursive: true });
  const before = readFileSync(join(root, 'kernel.py'));
  const engine = new Engine(root);
  // Under load the paired proof needs P <= 0.0005. Even 3/3 wins give 1/27.
  // With ten rounds, 9/10 wins suffice (21/59049) despite one slow launch.
  const trial = await engine.execute('go', { target: 'rust', runs: 10 });
  const result = trial.attempts[0];
  assert.equal(result.choice.language, 'rust');
  assert.equal(result.result.status, 'keep', JSON.stringify(result.result));
  const artifact = join(root, result.artifacts[0]);
  assert.ok(!existsSync(artifact));
  await engine.execute('apply', { session: trial.session });
  assert.ok(existsSync(artifact));
  const out = execFileSync('python', ['-c', 'from kernel import sum_squares; print(sum_squares(42))'], {
    cwd: root,
    encoding: 'utf8',
  });
  assert.equal(out.trim(), '23821');
  await engine.execute('undo', { session: trial.session });
  assert.ok(!existsSync(artifact));
  assert.ok(!existsSync(join(root, 'native', 'squares.rs')));
  assert.deepEqual(readFileSync(join(root, 'kernel.py')), before);
});
