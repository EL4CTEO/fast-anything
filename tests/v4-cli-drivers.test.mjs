import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';
import { Engine } from '../dist/engine.js';

const win = process.platform === 'win32';
const clang =
  ['win32', 'linux'].includes(process.platform) &&
  process.arch === 'x64' &&
  spawnSync('clang', ['--version'], { windowsHide: true, timeout: 10000 }).status === 0;

async function challenge(t, project, options, file, before, after, count) {
  const dir = mkdtempSync(join(tmpdir(), 'fa cases '));
  const root = join(dir, project);
  const old = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(dir, 'sessions');
  t.after(() => {
    if (old === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = old;
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  });
  cpSync(resolve('examples', project), root, { recursive: true });
  const engine = new Engine(root);
  const scan = await engine.execute('scan', options);
  assert.equal(scan.scan.callReplay.adapter, 'command');
  assert.equal(scan.scan.callReplay.provided, count);
  assert.equal(scan.scan.callReplay.target.file, file);
  const draft = await engine.execute('prepare', { session: scan.session, mode: 'native' });
  const src = readFileSync(join(root, file), 'utf8');
  assert.ok(src.includes(before));
  writeFileSync(join(draft.workspace, file), src.replace(before, after));
  const check = await engine.execute('verify', {
    session: scan.session,
    attempt: draft.attempt.id,
    runs: 3,
  });
  assert.equal(check.attempt.result.status, 'rejected');
  assert.match(check.attempt.result.reason, /mismatch on (return value|stdout)/);
  assert.equal(check.attempt.result.timing, undefined);
  assert.equal(readFileSync(join(root, file), 'utf8'), src);
}

test(
  'Windows batch classification catches a change on the generated empty parcel',
  { skip: win ? false : 'Requires Windows cmd.exe' },
  async (t) => {
    // `.\` is needed, not decoration. Windows can be set to stop cmd.exe from looking in the
    // current folder (the environment variable NoDefaultCurrentDirectoryInExePath), and then a
    // bare `region.cmd` is "not recognized". `.\region.cmd` works with and without that setting.
    const argv = ['cmd.exe', '/d', '/q', '/c', '.\\region.cmd'];
    const run = spawnSync(argv[0], argv.slice(1), {
      cwd: resolve('examples/v4-batch'),
      input: 'IT-0421\n',
      encoding: 'utf8',
      windowsHide: true,
      timeout: 10000,
    });
    assert.equal(run.status, 0, run.stderr);
    assert.equal(run.stdout.trim(), 'IT');
    await challenge(
      t,
      'v4-batch',
      { argv, focus: 'region.cmd', inputs: 'cases.json' },
      'region.cmd',
      'echo UNKNOWN',
      'echo OTHER',
      4,
    );
  },
);

test(
  'x86-64 Assembly replay catches a lost high bit outside the ordinary mask range',
  { skip: clang ? false : 'Requires x86-64 Clang on Windows or Linux' },
  async (t) => {
    await challenge(
      t,
      'v4-assembly',
      { calls: true },
      'flags.S',
      'xorl %eax, %eax',
      'andl $0x7fffffff, %ecx\n    xorl %eax, %eax',
      5,
    );
  },
);
