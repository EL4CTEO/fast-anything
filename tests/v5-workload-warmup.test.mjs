import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { shortAnswer } from '../dist/compact.js';
import { worker } from '../dist/system.js';
import { git, writeCommit } from '../dist/workspace.js';

test('only the selected workload supplies the internal warmup count', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'fa-warmup-'));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const state = join(dir, 'home', 'session');
  const base = join(state, 'base');
  mkdirSync(base, { recursive: true });
  git(base, ['init', '-q', '--template=']);
  const argv = [process.execPath, '-e', 'console.log(42)'];
  writeFileSync(
    join(base, 'fast.toml'),
    [0, 2]
      .map((n) => '[[workload]]\nname="job' + n + '"\nwarmup=' + n + '\nrun=' + JSON.stringify(argv) + '\n')
      .join(''),
  );
  git(base, ['add', '--', 'fast.toml']);
  writeCommit(base, 'Workloads');
  const scan = (args) => worker({ op: 'scan', state, base, whole: true, ...args }, () => {});
  const warm = await scan({ workload: 'job2' });
  assert.equal(warm.warmup, 2);
  assert.equal(shortAnswer({ action: 'scan', scan: warm }).scan.warmup, undefined);
  assert.equal((await scan({ workload: 'job0' })).warmup ?? 0, 0);
  assert.equal((await scan({ argv })).warmup ?? 0, 0);
});
