import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { worker } from '../dist/system.js';
import { git, writeCommit } from '../dist/workspace.js';

async function scanBuiltProject(t, run, warmup = 0) {
  const dir = mkdtempSync(join(tmpdir(), 'fa-build-once-'));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const state = join(dir, 'home', 'session');
  const base = join(state, 'base');
  mkdirSync(base, { recursive: true });
  git(base, ['init', '-q', '--template=']);
  const build = [process.execPath, 'build.cjs'];
  writeFileSync(
    join(base, 'fast.toml'),
    '[checks]\nbuild=' +
      JSON.stringify(build) +
      '\n[[workload]]\nname="job"\nwarmup=' +
      warmup +
      '\nrun=' +
      JSON.stringify(run) +
      '\n',
  );
  writeFileSync(join(base, '.gitignore'), '/built.txt\n/invocations.txt\n');
  writeFileSync(join(base, 'read.cmd'), '@echo off\r\necho x>>invocations.txt\r\ntype built.txt\r\n');
  writeFileSync(join(base, 'build.cjs'), "require('node:fs').appendFileSync('built.txt', 'x');\n");
  writeFileSync(
    join(base, 'read.cjs'),
    "console.log(require('node:fs').readFileSync('built.txt', 'utf8'));\n",
  );
  git(base, ['add', '--', '.gitignore', 'fast.toml', 'build.cjs', 'read.cjs', 'read.cmd']);
  writeCommit(base, 'Count builds');

  // Quick requires a detected language, so a launcher cannot skip the probe
  // and accidentally exercise only the whole-workload path.
  const scan = await worker({ op: 'scan', state, base, workload: 'job', quick: true }, () => {});
  assert.equal(readFileSync(join(base, 'built.txt'), 'utf8'), 'x', 'one build per scan');
  assert.ok(scan.buildSeconds > 0, 'the scan reports the baseline build separately');
  assert.equal(scan.built, true);
  assert.deepEqual(scan.checks, ['build']);
  const invocations = run.includes('read.cmd')
    ? readFileSync(join(base, 'invocations.txt'), 'utf8').trim().split(/\r?\n/).length
    : undefined;
  return { scan, invocations };
}

test(
  'a JS project launcher falling back to whole-workload timing builds once',
  {
    skip: process.platform !== 'win32',
  },
  async (t) => {
    // The launcher reads the generated output without starting a Node process.
    const argv = ['cmd.exe', '/d', '/c', 'read.cmd'];
    const { scan, invocations } = await scanBuiltProject(t, argv);
    assert.equal(scan.level, 'workload');
    const warm = await scanBuiltProject(t, argv, 2);
    assert.equal(warm.scan.warmup, 2);
    assert.equal(warm.invocations, invocations + 2, 'warmup is shared across the fallback');
  },
);

test('a direct JavaScript replay scan reports the build time without a fallback', async (t) => {
  const { scan } = await scanBuiltProject(t, [process.execPath, 'read.cjs']);
  assert.equal(scan.level, 'replay');
  assert.ok(scan.probes > 0);
  assert.equal(scan.stdoutChecks.profile, true);
});
