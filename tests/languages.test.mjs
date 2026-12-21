import { test } from 'node:test';
import assert from 'node:assert/strict';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync, rmSync, mkdirSync, cpSync } from 'node:fs';
import { Engine } from '../dist/engine.js';
import { coverage, language } from '../dist/languages.js';
import { indexedCollection } from '../dist/collections.js';
import { advise, question } from '../dist/advisor.js';
import { targets } from '../dist/planner.js';
import { bin } from '../dist/system.js';
const home = mkdtempSync(join(tmpdir(), 'fa matrix-'));
process.env.FAST_ANYTHING_HOME = join(home, 'artifacts');
test.after(() => rmSync(home, { recursive: true, force: true, maxRetries: 5 }));
test('advice can reorder eligible strategies but never add a command or change scope', () => {
  const p = {
    mode: 'auto',
    focus: { file: 'main.ts', name: 'run', line: 1 },
    choices: [
      { strategy: 'algorithm', available: true },
      { strategy: 'port-cpp', available: true },
      { strategy: 'port-zig', available: false },
    ],
  };
  assert.ok(question(p, { hot: [] }).includes('port-cpp'));
  assert.ok(!question(p, { hot: [] }).includes('port-zig'));
  assert.equal(
    advise(p, '{"strategy":"port-cpp","reason":"numeric buffer"}').choices[0].strategy,
    'port-cpp',
  );
  for (const choice of ['port-zig', 'anything'])
    assert.throws(() => advise(p, JSON.stringify({ strategy: choice, reason: 'invalid' })));
  assert.throws(() => advise(p, '{"strategy":"algorithm","reason":"local","command":"foo"}'));
});
test('source recognition, editable languages and bounded local edits', () => {
  assert.ok(coverage.sources.length >= 50);
  const all = targets(home);
  for (const name of [
    'lua',
    'julia',
    'csharp',
    'go',
    'kotlin',
    'python',
    'rust',
    'cpp',
    'typescript',
    'fortran',
    'dart',
    'ocaml',
    'zig',
    'cuda',
    'r',
    'ruby',
  ]) {
    assert.ok(
      all.some((t) => t.language === name),
      name,
    );
  }
  for (const file of [
    'ruby/main.rb',
    'go/main.go',
    'php/main.php',
    'rust/main.rs',
    'cpp/main.cpp',
    'java/Main.java',
    'swift/main.swift',
    'csharp/Main.cs',
  ]) {
    const source = readFileSync(resolve('examples', file), 'utf8');
    assert.equal(language(file), file.split('/')[0]);
    const a = { focus: { name: '[workload]', line: 1, file } };
    const result = indexedCollection(source, a);
    assert.ok(result && result !== source, file);
    assert.ok(!indexedCollection(result, a));
  }
  assert.ok(
    readFileSync(join(bin, '..', 'fa-profiler' + (process.platform === 'win32' ? '.exe' : ''))).length >
      1000,
  );
});
test('an arbitrary runtime needs observable results, and a wrong answer never reaches timing', async () => {
  const root = join(home, 'foreign');
  mkdirSync(root);
  const file = join(root, 'calc.unknown');
  writeFileSync(file, '100');
  writeFileSync(
    join(root, 'fast.toml'),
    '[project]\nlanguages=["other"]\n[[workload]]\nname="calc"\nrun=["node","-e","console.log(require(\'fs\').readFileSync(\'calc.unknown\',\'utf8\'))"]\n',
  );
  const e = new Engine(root);
  const scan = await e.execute('scan', { whole: true });
  assert.equal(scan.scan.level, 'workload');
  const { workspace, attempt } = await e.execute('prepare', { mode: 'native', focus: 'calc.unknown' });
  assert.equal(attempt.choice.language, 'unknown');
  writeFileSync(join(workspace, 'calc.unknown'), '101');
  const wrong = await e.execute('verify', { attempt: attempt.id, runs: 3 });
  assert.equal(wrong.attempt.result.status, 'rejected');
  assert.match(wrong.attempt.result.reason, /output/);
  assert.equal(readFileSync(file, 'utf8'), '100');
  const silent = await e.execute('scan', { whole: true, argv: ['node', '-e', 'void 0'] });
  const draft = await e.execute('prepare', {
    session: silent.session,
    mode: 'native',
    focus: 'calc.unknown',
  });
  writeFileSync(join(draft.workspace, 'calc.unknown'), '102');
  const verdict = await e.execute('verify', {
    session: silent.session,
    attempt: draft.attempt.id,
    runs: 3,
  });
  assert.match(verdict.attempt.result.reason, /insufficient whole-workload evidence/);
});
test('Rust sources build outside the timed command and retain workload-only evidence', async () => {
  const root = join(home, 'compiled');
  cpSync(resolve('examples/rust'), root, { recursive: true });
  const e = new Engine(root);
  const r = await e.execute('go', { mode: 'native', runs: 3 });
  assert.equal(r.scan.level, 'workload');
  assert.equal(r.attempts[0].choice.language, 'rust');
  const verdict = r.attempts[0].result;
  assert.equal(verdict.level, 'workload', verdict.reason);
  assert.equal(verdict.replay, null);
  assert.ok(verdict.checks.includes('build'));
  assert.equal(verdict.timing.samples.base.length, 3);
  assert.match(readFileSync(r.report, 'utf8'), /No per-call replay/);
});
test('a Cargo project is timed by function and its sources stay as they were', async (t) => {
  if (spawnSync('cargo', ['--version'], { stdio: 'ignore' }).status !== 0)
    return t.skip('cargo is not installed');
  const root = join(home, 'cargo');
  cpSync(resolve('examples/rust-cargo'), root, { recursive: true });
  const before = readFileSync(join(root, 'src/main.rs'), 'utf8');
  const e = new Engine(root);
  const { scan } = await e.execute('scan', { argv: ['cargo', 'run', '--release', '--quiet'] });
  assert.equal(scan.level, 'profile', scan.notes.join('\n'));
  assert.ok(scan.languages.includes('rust'));
  assert.deepEqual(
    [scan.hot[0].symbol.file, scan.hot[0].symbol.name, scan.hot[0].calls],
    ['src/main.rs', 'unique_count', 1],
  );
  assert.ok(scan.hot[0].self > 0 && scan.hot[0].share > 0);
  assert.equal(readFileSync(join(root, 'src/main.rs'), 'utf8'), before);
  assert.ok(!readFileSync(join(root, 'Cargo.toml'), 'utf8').includes('fa_prof_rt'));
});
test('custom collector can profile a new source language and cannot nominate a file outside the snapshot', async () => {
  const root = join(home, 'plugin');
  mkdirSync(root);
  writeFileSync(join(root, 'app.foo'), 'test\n');
  const profile = JSON.stringify({
    functions: [
      { file: 'app.foo', name: 'parse', line: 1, self: 0.1, share: 0.4, calls: 9 },
      { file: '../outside.foo', name: 'ignored', line: 1, self: 1 },
    ],
  });
  const e = new Engine(root);
  const scan = await e.execute('scan', {
    argv: ['node', '-e', 'console.log(42)'],
    profileCommand: [
      '@json',
      'node',
      '-e',
      'process.stdin.resume(); console.log(' + JSON.stringify(profile) + ')',
    ],
  });
  assert.equal(scan.scan.level, 'profile');
  assert.deepEqual(scan.scan.languages, ['foo']);
  assert.deepEqual(
    scan.scan.hot.map((h) => h.symbol.name),
    ['parse'],
  );
  const plan = await e.execute('plan', { mode: 'native' });
  assert.equal(plan.plan.choices[0].language, 'foo');
});
