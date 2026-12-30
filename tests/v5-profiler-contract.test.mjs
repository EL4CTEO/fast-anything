import { strict as assert } from 'node:assert';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { test } from 'node:test';

test('a function profile never opens or overwrites legacy port state or application logs', (t) => {
  const python = process.platform === 'win32' ? 'python' : 'python3';
  if (spawnSync(python, ['--version']).status !== 0) return t.skip('requires Python');
  const cwd = mkdtempSync(join(tmpdir(), 'fa-profile-'));
  t.after(() => rmSync(cwd, { force: true, recursive: true }));
  const fast = join(cwd, '.fast');
  mkdirSync(join(cwd, '.git'));
  mkdirSync(fast);
  const state = join(fast, 'state.json');
  const log = join(fast, 'app.log');
  writeFileSync(state, 'unrelated state\n');
  writeFileSync(log, 'old log\n');
  writeFileSync(join(cwd, 'app.py'), 'def answer(x):\n    return sum(range(x))\nprint(answer(30000))\n');
  const exe = resolve('bin', process.platform === 'win32' ? 'fa-profiler.exe' : 'fa-profiler');
  const proc = spawnSync(exe, [], {
    cwd,
    input: JSON.stringify([python, 'app.py']),
    encoding: 'utf8',
    timeout: 30000,
  });
  assert.equal(proc.status, 0, proc.error?.message ?? proc.stderr);
  const profile = JSON.parse(proc.stdout);
  const row = profile.functions.find((f) => f.name === 'answer');
  assert.equal(row?.calls, 1);
  assert.equal(row.file, 'app.py');
  assert.ok(row.self >= 0 && row.total >= row.self);
  assert.ok(profile.wall > 0);
  assert.equal(readFileSync(state, 'utf8'), 'unrelated state\n');
  assert.equal(readFileSync(log, 'utf8'), 'old log\n');
  assert.ok(!readdirSync(fast).includes('state.json.bad'));
});
