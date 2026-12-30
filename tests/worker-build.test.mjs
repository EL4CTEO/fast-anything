import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  utimesSync,
  writeFileSync,
} from 'node:fs';
import { once } from 'node:events';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { stageWorkers } from '../scripts/worker.mjs';

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'worker build '));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 3 }));
  const bin = join(root, 'bin');
  const custom = join(root, 'another target', 'triple', 'debug');
  mkdirSync(custom, { recursive: true });
  const exe = (name) => name + (process.platform === 'win32' ? '.exe' : '');
  const [worker, profiler] = ['fa-worker', 'fa-profiler'].map((name) => ({
    reason: 'compiler-artifact',
    target: { name, kind: ['bin'] },
    executable: join(custom, exe(name)),
    fresh: true,
  }));
  function build(messages, code = 0) {
    const cargo = spawn(process.execPath, [
      '-e',
      'process.stdin.pipe(process.stdout);process.exitCode=' + code,
    ]);
    cargo.stdin.end(messages.map((m) => JSON.stringify(m)).join('\n') + '\n');
    return stageWorkers(cargo, bin);
  }
  writeFileSync(worker.executable, 'worker');
  writeFileSync(profiler.executable, 'profiler');
  return {
    worker,
    profiler,
    build,
    bin,
    out: join(bin, exe('fa-worker')),
    sibling: join(bin, exe('fa-profiler')),
  };
}

const done = { reason: 'build-finished', success: true };

test('Cargo paths win and identical outputs stay untouched, even when only one binary changes', async (t) => {
  const { worker, profiler, build, out, sibling } = fixture(t);
  const bytes = Buffer.alloc(1024 * 1024 + 17);
  writeFileSync(worker.executable, bytes);
  await build([worker, profiler, done]);
  assert.deepEqual(readFileSync(out), bytes);
  assert.equal(readFileSync(sibling, 'utf8'), 'profiler');
  for (const file of [out, sibling]) utimesSync(file, 1000000000, 1000000000);
  await build([profiler, worker, done]);
  assert.equal(statSync(out).mtimeMs, 1000000000000);
  assert.equal(statSync(sibling).mtimeMs, 1000000000000);
  bytes[bytes.length - 1] = 1;
  writeFileSync(worker.executable, bytes);
  utimesSync(worker.executable, 1000000000, 1000000000);
  await build([worker, profiler, done]);
  assert.deepEqual(readFileSync(out), bytes);
  assert.equal(statSync(sibling).mtimeMs, 1000000000000);
});

test('failed, incomplete or ambiguous Cargo output leaves both installed binaries intact', async (t) => {
  const { worker, profiler, build, out, sibling, bin } = fixture(t);
  await build([worker, profiler, done]);
  writeFileSync(worker.executable, 'updated');
  await assert.rejects(build([worker, profiler, done], 101), /failed/);
  await assert.rejects(build([worker, profiler]), /incomplete/);
  await assert.rejects(build([worker, profiler, { ...done, success: false }]), /failed/);
  await assert.rejects(stageWorkers(spawn(join(bin, 'missing-cargo')), bin), { code: 'ENOENT' });
  await assert.rejects(build([worker, done]), /Missing Cargo executable for fa-profiler/);
  const other = { ...worker, executable: worker.executable + '.other' };
  await assert.rejects(build([worker, other, profiler, done]), /multiple targets/);
  rmSync(profiler.executable);
  await assert.rejects(build([worker, profiler, done]), /Missing Cargo executable for fa-profiler/);
  assert.equal(readFileSync(out, 'utf8'), 'worker');
  assert.equal(readFileSync(sibling, 'utf8'), 'profiler');
  assert.equal(readdirSync(bin).length, 2);
});

test(
  'a worker exiting during preflight releases the pair without another build',
  { skip: process.platform !== 'win32', timeout: 10000 },
  async (t) => {
    const { worker, profiler, build, out, sibling, bin } = fixture(t);
    copyFileSync(join(process.env.SystemRoot, 'System32', 'cmd.exe'), worker.executable);
    await build([worker, profiler, done]);
    const child = spawn(out, ['/d', '/q', '/k', 'echo ready'], { windowsHide: true });
    const closed = once(child, 'close');
    let release;
    try {
      await once(child.stdout, 'data');
      writeFileSync(worker.executable, 'new worker');
      writeFileSync(profiler.executable, 'new profiler');
      release = setTimeout(() => child.stdin.end('exit\r\n'), 320);
      await build([worker, profiler, done]);
      assert.equal(readFileSync(out, 'utf8'), 'new worker');
      assert.equal(readFileSync(sibling, 'utf8'), 'new profiler');
      assert.equal(readdirSync(bin).length, 2);
    } finally {
      clearTimeout(release);
      if (!child.stdin.writableEnded) child.stdin.end('exit\r\n');
      await closed;
    }
  },
);

test(
  'a running profiler blocks a changed pair but leaves an unchanged build usable',
  {
    skip: process.platform !== 'win32',
    timeout: 10000,
  },
  async (t) => {
    const { worker, profiler, build, out, sibling, bin } = fixture(t);
    // A tiny local executable stands in for a live profiler without a Rust build.
    copyFileSync(join(process.env.SystemRoot, 'System32', 'cmd.exe'), profiler.executable);
    await build([worker, profiler, done]);
    const child = spawn(sibling, ['/d', '/q', '/k', 'echo ready'], { windowsHide: true });
    const closed = once(child, 'close');
    try {
      await once(child.stdout, 'data');
      await build([worker, profiler, done]);
      writeFileSync(worker.executable, 'updated');
      writeFileSync(profiler.executable, 'updated profiler');
      await assert.rejects(build([worker, profiler, done]), (e) =>
        ['EBUSY', 'EPERM', 'EACCES'].includes(e.code),
      );
      assert.equal(readFileSync(out, 'utf8'), 'worker');
      assert.equal(readdirSync(bin).length, 2);
    } finally {
      child.stdin.end('exit\r\n');
      await closed;
    }
    await build([worker, profiler, done]);
    assert.equal(readFileSync(out, 'utf8'), 'updated');
    assert.equal(readFileSync(sibling, 'utf8'), 'updated profiler');
  },
);
