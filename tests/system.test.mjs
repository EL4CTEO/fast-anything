import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { delimiter, dirname, isAbsolute, join } from 'node:path';
import test from 'node:test';
import { plan } from '../dist/planner.js';
import { commandPrompt } from '../dist/tool-path.js';
import { executableLookup } from '../dist/toolchains.js';
import { git } from '../dist/workspace.js';

const windows = process.platform === 'win32';
function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'fa compiler '));
  const bin = join(root, 'tools & helpers');
  mkdirSync(bin);
  mkdirSync(join(root, 'relative'));
  const cwd = process.cwd();
  const { PATH, PATHEXT } = process.env;
  const spawn = childProcess.spawnSync;
  const execute = childProcess.execFileSync;
  const calls = [];
  const failures = new Set();
  // Only inspect launch requests. All the files below are empty fixtures.
  childProcess.spawnSync = (file, args, options) => {
    calls.push({ file, args, options });
    return { status: failures.has(file) ? 1 : 0 };
  };
  childProcess.execFileSync = (file, args, options) => {
    calls.push({ file, args, options });
    return 'fixture';
  };
  syncBuiltinESMExports();
  t.after(() => {
    childProcess.spawnSync = spawn;
    childProcess.execFileSync = execute;
    syncBuiltinESMExports();
    process.chdir(cwd);
    for (const [k, v] of Object.entries({ PATH, PATHEXT })) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
    rmSync(root, { recursive: true, force: true, maxRetries: 4 });
  });
  process.chdir(root);
  process.env.PATH = ['.', 'relative', '"' + bin + '"'].join(delimiter);
  const place = (name, dir = bin, ext = windows ? '.exe' : '') => {
    const file = join(dir, name + ext);
    writeFileSync(file, '', { mode: 0o755 });
    return file;
  };
  return { root, bin, calls, failures, place };
}

test(
  'Windows Git operations resolve outside the project, even without a PATH match',
  { skip: !windows },
  (t) => {
    const { root, place, calls } = fixture(t);
    place('git', root);
    const installed = place('git');
    git(root, ['--version']);
    assert.equal(calls[0].file, installed);
    process.env.PATH = '.';
    git(root, ['--version']);
    assert.ok(isAbsolute(calls[1].file));
    assert.notEqual(dirname(calls[1].file), root);
    assert.notEqual(calls[1].file, installed);
  },
);

test('lookups skip relative directories and cache successful and failed checks per plan', (t) => {
  const { root, bin, calls, failures, place } = fixture(t);
  place('rustc', root);
  place('go', join(root, 'relative'));
  place('compiler-from-project');
  const javac = place('javac');
  const zig = place('zig');
  failures.add(javac);
  assert.equal(executableLookup()('javac'), true);
  assert.equal(executableLookup()('rustc'), false);
  assert.equal(executableLookup({ javac: 'installed' }, true)('javac'), true);
  const checked = executableLookup(undefined, true);
  assert.equal(checked('compiler-from-project'), true);
  assert.equal(checked('rustc'), false);
  assert.equal(checked('go'), false);
  assert.equal(calls.length, 0);
  assert.equal(checked('javac'), false);
  failures.clear();
  assert.equal(checked('javac'), false);
  assert.equal(checked('zig'), true);
  assert.equal(checked('zig'), true);
  assert.deepEqual(
    calls.map(({ file, args }) => [file, args]),
    [
      [javac, ['--version']],
      [zig, ['version']],
    ],
  );
  for (const { options } of calls) {
    assert.equal(options.cwd, dirname(process.execPath));
    if (windows)
      assert.deepEqual(
        Object.keys(options.env).filter((k) => k.toUpperCase() === 'PATH'),
        ['PATH'],
      );
    assert.equal(options.env.PATH, bin);
    assert.ok(!options.shell && options.timeout > 0);
  }
  assert.equal(executableLookup(undefined, true)('javac'), true);
  assert.equal(calls.length, 3);
});

test('explicit ports validate built-ins, use a working C++ fallback and never run custom tools', (t) => {
  const { root, calls, failures, place } = fixture(t);
  const clang = place('clang++');
  const gcc = place('g++');
  const go = place('go');
  const kotlinc = place('kotlinc');
  place('custom-compiler');
  failures.add(clang);
  const symbol = { file: 'lib.py', name: 'calc', line: 1 };
  const scan = {
    hot: [{ symbol, share: 0.7, self: 0.7, total: 0.7, calls: 3, known: true, pure: true }],
    issues: [],
    ports: true,
  };
  writeFileSync(join(root, symbol.file), 'def calc(n): return sum(range(n))');
  writeFileSync(
    join(root, 'fast-targets.json'),
    JSON.stringify([
      { language: 'custom', tool: 'custom-compiler', extension: 'src', reason: 'Custom target' },
    ]),
  );
  const auto = plan(scan, root, { mode: 'auto' });
  assert.ok(auto.choices.some((c) => c.tool === 'clang++' && c.available));
  assert.equal(plan(scan, root, { target: 'custom' }).choices[0].available, true);
  assert.equal(calls.length, 0);
  const selected = plan(scan, root, { target: 'cpp' }).choices[0];
  assert.equal(selected.tool, 'g++');
  assert.equal(selected.available, true);
  assert.deepEqual(
    calls.map((entry) => entry.file),
    [clang, gcc],
  );
  calls.length = 0;
  plan(scan, root, { mode: 'port' });
  assert.deepEqual(
    calls.map(({ file, args }) => [file, args]),
    [
      [clang, ['--version']],
      [gcc, ['--version']],
      [go, ['version']],
      [kotlinc, ['-version']],
    ],
  );
});

test('Windows compiler shims use PATHEXT, absolute paths and fixed arguments', { skip: !windows }, (t) => {
  const { root, bin, calls, place } = fixture(t);
  const script = place('javac', bin, '.cmd');
  const executable = place('javac');
  process.env.PATHEXT = '.CMD;.EXE';
  assert.equal(executableLookup(undefined, true)('javac'), true);
  assert.equal(calls.length, 1);
  const [{ file, args, options }] = calls;
  assert.equal(file, commandPrompt());
  assert.deepEqual(args, ['/d', '/v:off', '/s', '/c', '""' + script + '" --version"']);
  assert.equal(options.windowsVerbatimArguments, true);
  assert.equal(options.env.NoDefaultCurrentDirectoryInExePath, '1');
  process.env.PATHEXT = '.EXE;.CMD';
  assert.equal(executableLookup(undefined, true)('javac'), true);
  assert.equal(calls[1].file, executable);
  const literal = join(root, 'literal%name');
  mkdirSync(literal);
  place('javac', literal, '.bat');
  process.env.PATH = literal;
  assert.equal(executableLookup(undefined, true)('javac'), false);
  assert.equal(calls.length, 2);
});
