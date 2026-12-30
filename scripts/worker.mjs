import { spawn } from 'node:child_process';
import { once } from 'node:events';
import {
  closeSync,
  constants,
  copyFileSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readSync,
  renameSync,
  rmdirSync,
  rmSync,
  statSync,
} from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';

const programs = ['fa-worker', 'fa-profiler'];

// A fresh Cargo artifact can still differ from bin/ after switching profiles or worktrees.
function sameFile(src, out) {
  const dest = lstatSync(out, { throwIfNoEntry: false });
  if (!dest?.isFile()) return false;
  const { size, mode } = statSync(src);
  if (size !== dest.size || (mode & 0o111) !== (dest.mode & 0o111)) return false;
  const a = Buffer.allocUnsafe(1024 * 1024);
  const b = Buffer.allocUnsafe(a.length);
  const left = openSync(src, 'r');
  let right;
  try {
    right = openSync(out, 'r');
    for (let offset = 0; offset < size; offset += a.length) {
      const n = Math.min(a.length, size - offset);
      if (
        readSync(left, a, 0, n) !== n ||
        readSync(right, b, 0, n) !== n ||
        !a.subarray(0, n).equals(b.subarray(0, n))
      )
        return false;
    }
    return true;
  } finally {
    closeSync(left);
    if (right !== undefined) closeSync(right);
  }
}

// A scan finishing during a build can keep either .exe mapped for a moment.
// Retry the entire preflight before moving anything. A persistent lock still
// fails the build with the original error and leaves both binaries in place.
async function waitForWorkers(pending) {
  for (let wait = 50; ; wait *= 2) {
    try {
      for (const { out } of pending) {
        const dest = lstatSync(out, { throwIfNoEntry: false });
        if (dest && !dest.isSymbolicLink()) closeSync(openSync(out, 'r+'));
      }
      return;
    } catch (error) {
      if (wait > 800 || !['EBUSY', 'EPERM', 'EACCES'].includes(error.code)) throw error;
      await delay(wait);
    }
  }
}

export async function stageWorkers(cargo, dir) {
  // Cargo also reports fresh binaries here, including configured target directories and triples.
  const artifacts = new Map();
  let ambiguous, finished;
  createInterface({ input: cargo.stdout }).on('line', (line) => {
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      console.error(line);
      return;
    }
    if (msg?.reason === 'build-finished') finished = msg.success === true;
    if (
      msg?.reason !== 'compiler-artifact' ||
      typeof msg.executable !== 'string' ||
      !msg.target?.kind?.includes('bin')
    )
      return;
    const name = msg.target.name;
    if (!programs.includes(name)) return;
    if (artifacts.has(name) && artifacts.get(name) !== msg.executable) ambiguous = name;
    artifacts.set(name, msg.executable);
  });
  const [code, signal] = await once(cargo, 'close');
  if (code !== 0 || !finished)
    throw new Error('Cargo build failed or incomplete (' + (signal ?? code) + ')');
  if (ambiguous) throw new Error('Cargo built multiple targets for ' + ambiguous);
  for (const name of programs) {
    if (!artifacts.has(name) || !statSync(artifacts.get(name), { throwIfNoEntry: false })?.isFile())
      throw new Error('Missing Cargo executable for ' + name);
  }
  mkdirSync(dir, { recursive: true });
  const pending = [];
  let staging;
  try {
    for (const name of programs) {
      const src = artifacts.get(name);
      const out = join(dir, name + (process.platform === 'win32' ? '.exe' : ''));
      if (sameFile(src, out)) continue;
      staging ??= mkdtempSync(join(dir, '.fa-stage-'));
      const temp = join(staging, name);
      pending.push({ temp, out });
      copyFileSync(src, temp, constants.COPYFILE_EXCL);
    }
    // A running Windows executable is readable but cannot be replaced. Probe both
    // before publishing either. The two renames are still separate operations.
    if (process.platform === 'win32') await waitForWorkers(pending);
    for (const { temp, out } of pending) renameSync(temp, out);
  } finally {
    for (const { temp } of pending) rmSync(temp, { force: true });
    if (staging) rmdirSync(staging);
  }
}

// Rust's trim-paths does not cover __FILE__ in native parser assertions.
// Keep assertions enabled and remove the private registry prefix at compile time.
export function releaseEnv(env = process.env) {
  const registry = resolve(env.CARGO_HOME || join(homedir(), '.cargo'), 'registry', 'src');
  if (process.platform === 'win32') {
    // MSVC also applies this to wide string literals in C headers.
    return { ...env, CL: [env.CL, '"/d1trimfile:' + registry + '"'].filter(Boolean).join(' ') };
  }
  if (/\s/.test(registry)) return env;
  const map = '-ffile-prefix-map=' + registry + '=registry';
  return {
    ...env,
    CFLAGS: [env.CFLAGS, map].filter(Boolean).join(' '),
    CXXFLAGS: [env.CXXFLAGS, map].filter(Boolean).join(' '),
  };
}

if (import.meta.main) {
  const target = process.argv.indexOf('--target');
  const debug = process.argv.includes('--debug');
  const cargo = spawn(
    'cargo',
    [
      'build',
      '--locked',
      '-p',
      'fa-worker',
      '-p',
      'fa-profiles',
      '--bins',
      '--message-format=json-render-diagnostics',
      ...(debug ? [] : ['--release']),
      ...(target < 0 ? [] : ['--target', process.argv[target + 1]]),
    ],
    { stdio: ['inherit', 'pipe', 'inherit'], env: debug ? process.env : releaseEnv() },
  );
  await stageWorkers(cargo, 'bin');
}
