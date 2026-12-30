import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';

const cli = resolve('dist/cli.js');
function fa(cwd, args, home) {
  return spawnSync(process.execPath, [cli, ...args], {
    cwd,
    env: { ...process.env, FAST_ANYTHING_HOME: home, NO_COLOR: '1' },
    encoding: 'utf8',
    windowsHide: true,
    timeout: 60000,
  });
}

test('an unknown session ID is reported as such, without a file system error', (t) => {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), 'fa sessions ')));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const project = join(dir, 'project');
  mkdirSync(project);
  const run = fa(project, ['status', '--json', '--session', 'zzz-nope'], join(dir, 'outside'));
  assert.equal(run.status, 1);
  const failure = JSON.parse(run.stdout);
  assert.equal(failure.code, 'session_missing');
  assert.match(failure.error.message, /^No session zzz-nope in this project/);
  assert.doesNotMatch(failure.error.message, /ENOENT/);
});
