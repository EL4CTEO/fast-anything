import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import assert from 'node:assert/strict';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { existsSync, mkdtempSync, readFileSync, writeFileSync, rmSync, mkdirSync, cpSync } from 'node:fs';
import { Engine } from '../dist/engine.js';
import { coverage, integrate, language, languageInfo } from '../dist/languages.js';
import { git } from '../dist/workspace.js';
import { indexedCollection } from '../dist/collections.js';
import { advise, question } from '../dist/advisor.js';
import { targets } from '../dist/planner.js';
import { bin } from '../dist/system.js';
const home = mkdtempSync(join(tmpdir(), 'fa matrix-'));
process.env.FAST_ANYTHING_HOME = join(home, 'artifacts');
test.after(() => rmSync(home, { recursive: true, force: true, maxRetries: 5 }));
test('source support matrix distinguishes installed launchers, profiles, automatic probes and drivers', () => {
  const all = languageInfo(undefined, { node: 'v26', clang: 'test', python: 'test' });
  assert.deepEqual(
    all.map((r) => r.language),
    coverage.sources,
  );
  assert.ok(all.every((r) => r.stdin && r.workload && r.extensions.length && r.note));
  for (const row of all) {
    if (row.replay === 'driver') assert.ok(row.example, row.language);
    if (!row.example) continue;
    const root = resolve(row.example.match(/--cwd (\S+)/)[1]);
    assert.ok(existsSync(root), row.example);
    if (row.replay === 'driver') {
      const inputs = row.example.match(/--inputs (\S+)/);
      assert.ok(existsSync(join(root, inputs ? inputs[1] : 'fast-replay.json')), row.example);
    }
  }
  for (const row of all)
    for (const ext of row.extensions) assert.equal(language('src/sample.' + ext), row.language);
  for (const [query, name, replay] of [
    ['python', 'python', 'integrated'],
    ['.TSX', 'typescript', 'integrated'],
    ['c++', 'cpp', 'automatic'],
    ['C#', 'csharp', 'automatic'],
    ['F#', 'fsharp', 'automatic'],
    ['Objective-C', 'objectivec', 'automatic'],
    ['src/a.rs', 'rust', 'automatic'],
    ['test.sv', 'verilog', 'driver'],
    ['.v', 'v', 'automatic'],
    ['SQL', 'sql', 'driver'],
  ]) {
    const [row] = languageInfo(query, {});
    assert.equal(row.language, name);
    assert.equal(row.replay, replay);
    assert.deepEqual(row.onPath, []);
  }
  assert.equal(languageInfo('Rust', {})[0].profile, 'builtin');
  assert.equal(languageInfo('Zig', {})[0].profile, 'custom');
  assert.equal(languageInfo('Go', {})[0].profile, 'builtin');
  assert.deepEqual(languageInfo('d', { ldc2: 'yes' })[0].onPath, ['ldc2']);
  assert.throws(() => languageInfo('__proto__', {}), /unknown language/i);
});
test('function timers, Node components and call probes are independent capabilities', () => {
  const rows = languageInfo(undefined, {});
  const direct =
    'python javascript typescript blood c cpp cuda csharp dart go java kotlin lua php powershell r ruby rust scala shell swift'
      .split(' ')
      .sort();
  assert.deepEqual([...coverage.profile].sort(), direct);
  assert.deepEqual(
    rows
      .filter((r) => r.profile === 'builtin')
      .map((r) => r.language)
      .sort(),
    direct,
  );
  assert.deepEqual(
    rows.filter((r) => r.profile === 'node').map((r) => r.language),
    ['vue', 'svelte'],
  );
  const groups = new Map();
  for (const row of rows) {
    const key = row.profile + '/' + row.replay;
    groups.set(key, (groups.get(key) ?? 0) + 1);
  }
  assert.deepEqual(Object.fromEntries(groups), {
    'builtin/integrated': 3,
    'builtin/automatic': 18,
    'node/automatic': 2,
    'custom/automatic': 27,
    'custom/driver': 12,
  });
  assert.match(languageInfo('bash', {})[0].note, /Bash 5/);
  assert.match(languageInfo('shell', {})[0].example, /-- bash app.sh/);
  assert.match(languageInfo('cuda', {})[0].note, /host/);
  assert.equal(languageInfo('luau', {})[0].profile, 'custom');
  for (const id of ['vue', 'svelte']) assert.match(languageInfo(id, {})[0].note, /generated JavaScript/);
});
test('doctor and languages describe the same support as the README', () => {
  const [doctor, languages] = ['doctor', 'languages'].map((action) => {
    const proc = spawnSync(process.execPath, [resolve('dist/cli.js'), action, '--json'], {
      encoding: 'utf8',
      cwd: home,
      timeout: 30000,
      windowsHide: true,
    });
    assert.equal(proc.status, 0, proc.stderr || proc.stdout);
    return JSON.parse(proc.stdout);
  });
  assert.deepEqual(doctor.support, languages.support);
  assert.deepEqual(doctor.languageSupport, languages.languageSupport);
  for (const view of [doctor, languages]) {
    assert.match(view.message, /Built-in function profiling for 21 source families/);
    assert.match(view.message, /Rust.*Dart.*Lua.*Scala.*Bash/);
    assert.match(view.message, /Vue and Svelte/);
  }
  const readme = readFileSync(resolve('README.md'), 'utf8')
    .split('## Supported languages')[1]
    .split('\n## ')[0];
  const counts = [...readme.matchAll(/^\| \*\*(\d+)\*\*/gm)].map((m) => Number(m[1]));
  assert.deepEqual(counts, [3, 18, 2, 27, 12]);
  assert.equal(
    counts.reduce((sum, n) => sum + n, 0),
    languages.languageSupport.length,
  );
  assert.ok(readme.includes('function profiling for ' + coverage.profile.length));
  assert.ok(
    readme.includes('check calls in **' + (coverage.replay.length + coverage.callProbes.length) + '**'),
  );
});
test('profile paths match only tracked, unprotected files after normalization', () => {
  const root = join(home, 'tracked');
  mkdirSync(join(root, 'src'), { recursive: true });
  for (const file of ['app.foo', 'ignored.foo', 'app.test.foo'])
    writeFileSync(join(root, 'src', file), 'code');
  git(root, ['init', '-q', '--template=']);
  git(root, ['add', '--', 'src/app.foo', 'src/app.test.foo']);
  const scan = {
    level: 'workload',
    notes: [],
    seconds: 1,
    functions: [
      { file: join(root, 'src', 'app.foo'), name: 'first', line: 2, self: 0.4 },
      { file: '.\\src\\app.foo', name: 'second', line: 7, self: 0.3 },
      { file: 'src/ignored.foo', name: 'untracked', self: 0.1 },
      { file: 'src/app.test.foo', name: 'protected', self: 0.1 },
      { file: 'app.foo', name: 'same name', self: 0.1 },
    ],
  };
  integrate(scan, root);
  assert.equal(scan.symbols, 2);
  assert.deepEqual(
    scan.hot.map((h) => h.symbol),
    [
      { file: 'src/app.foo', name: 'first', line: 2 },
      { file: 'src/app.foo', name: 'second', line: 7 },
    ],
  );
});
test('a command or profile can name a binary without making it an edit target', () => {
  const root = join(home, 'binary');
  mkdirSync(root);
  git(root, ['init', '-q', '--template=']);
  const binary = Buffer.from('MZ\x01\x00machine code');
  const scan = (profileArgv, functions = [], focus) => {
    const data = { level: 'workload', seconds: 1, notes: [], profileArgv, functions };
    integrate(data, root, undefined, focus);
    return data;
  };
  for (const file of ['app.exe', 'program']) writeFileSync(join(root, file), binary);
  git(root, ['add', '--', 'app.exe', 'program']);
  for (const file of ['app.exe', 'program']) {
    const result = scan(['./' + file], [{ file, name: 'main', self: 0.6 }]);
    assert.equal(result.level, 'workload');
    assert.equal(result.files, 0);
    assert.deepEqual(result.hot, []);
    assert.deepEqual(result.languages, []);
  }
  writeFileSync(join(root, 'driver'), '#!/bin/sh\necho ok\n');
  writeFileSync(join(root, 'bad.js'), binary);
  git(root, ['add', '--', 'driver', 'bad.js']);
  assert.deepEqual(scan(['./app.exe'], [], 'bad.js').hot, []);
  assert.deepEqual(
    scan(['./program', 'driver']).hot.map((row) => row.symbol.file),
    ['driver'],
  );
});
test('a same-named overload never inherits another definition’s slow pattern', () => {
  const root = join(home, 'overloads');
  mkdirSync(root);
  writeFileSync(join(root, 'app.foo'), 'code');
  git(root, ['init', '-q', '--template=']);
  git(root, ['add', 'app.foo']);
  const row = { file: 'app.foo', name: 'compute', self: 0.3 };
  const scan = {
    level: 'workload',
    notes: [],
    seconds: 1,
    functions: [
      { ...row, line: 1, self: 0.4 },
      { ...row, line: 20, smells: [{ kind: 'nested-loop', line: 23, detail: 'quadratic' }] },
    ],
  };
  integrate(scan, root);
  assert.equal(scan.issues[0].targets[0].line, 1);
  assert.equal(scan.issues[0].kind, 'hot-compute');
  assert.equal(scan.issues[0].locations, undefined);
  assert.equal(scan.issues[1].targets[0].line, 20);
  assert.equal(scan.issues[1].kind, 'nested-loop');
  assert.equal(scan.issues[1].locations[0].line, 23);
});
test('a function whose work is spread below it stays listed after the forty heaviest', () => {
  const root = join(home, 'spread-work');
  mkdirSync(root);
  writeFileSync(join(root, 'app.foo'), 'code');
  git(root, ['init', '-q', '--template=']);
  git(root, ['add', '--', 'app.foo']);
  const leaf = (_, i) => ({ file: 'app.foo', name: 'leaf::' + i, line: i + 1, self: 1 - i / 100 });
  const scan = {
    level: 'workload',
    notes: [],
    seconds: 40,
    functions: [
      ...Array.from({ length: 50 }, leaf),
      { file: 'app.foo', name: 'plain', line: 60, self: 0, total: 30 },
      { file: 'app.foo', name: 'publish', line: 70, self: 0, total: 30, spans: true },
    ],
  };
  integrate(scan, root);
  assert.equal(scan.hot.length, 41);
  assert.equal(scan.hot[0].symbol.name, 'leaf::0');
  assert.equal(scan.hot.at(-1).symbol.name, 'publish');
  assert.equal(scan.hot.at(-1).total, 30);
});
test('custom profile rows distinguish a zero count from an unmeasured one', () => {
  const root = join(home, 'call-counts');
  mkdirSync(root);
  writeFileSync(join(root, 'app.foo'), 'code');
  git(root, ['init', '-q', '--template=']);
  git(root, ['add', '--', 'app.foo']);
  const scan = {
    level: 'workload',
    notes: [],
    seconds: 1,
    functions: [
      { file: 'app.foo', name: 'measured', self: 0.4, calls: 3 },
      { file: 'app.foo', name: 'zero', self: 0.3, calls: 0 },
      { file: 'app.foo', name: 'sampled', self: 0.2 },
      { file: 'app.foo', name: 'unknown', self: 0.1, calls: null },
    ],
  };
  integrate(scan, root);
  assert.deepEqual(
    scan.hot.map((row) => row.calls),
    [3, 0, null, null],
  );
  assert.deepEqual(
    scan.issues.map((issue) => issue.evidence),
    [[{ label: 'calls', value: '3' }], [{ label: 'calls', value: '0' }], [], []],
  );
});
test('a profile of a later C++ overload cannot inherit the first definition’s loops', async () => {
  const root = join(home, 'overload-map');
  mkdirSync(root);
  writeFileSync(
    join(root, 'math.cpp'),
    `int compute(int a[], int b[], int n, int m) {
    int total = 0;
    for (int i = 0; i < n; i++) {
        for (int j = 0; j < m; j++) total += a[i] == b[j];
    }
    return total;
}
double compute(double n) {
    return n + 1;
}
`,
  );
  const profile = JSON.stringify({
    functions: [
      { file: 'math.cpp', name: 'compute', line: 8, self: 0.4, share: 0.4 },
      { file: 'math.cpp', name: 'compute', line: 1, self: 0.3, share: 0.3 },
    ],
  });
  const { scan } = await new Engine(root).execute('scan', {
    argv: ['node', '-e', 'console.log(42)'],
    profileCommand: [
      '@json',
      'node',
      '-e',
      'process.stdin.resume(); console.log(' + JSON.stringify(profile) + ')',
    ],
  });
  assert.deepEqual(
    scan.issues.map((issue) => [issue.targets[0].line, issue.kind]),
    [
      [8, 'hot-compute'],
      [1, 'nested-loop'],
    ],
  );
  assert.equal(scan.issues[0].locations, undefined);
});
test('a configured profiling command attributes a separate timed executable, and --whole bypasses it', async () => {
  const root = join(home, 'configured-profile');
  mkdirSync(root);
  writeFileSync(join(root, 'calc.foo'), 'code');
  const payload = { functions: [{ file: 'calc.foo', name: 'entry', line: 1, self: 0.2, calls: 3 }] };
  const profile = [
    '@json',
    'node',
    '-e',
    'process.stdin.resume(); console.log(' + JSON.stringify(JSON.stringify(payload)) + ')',
  ];
  writeFileSync(
    join(root, 'fast.toml'),
    '[[workload]]\nname="calc"\nrun=["node","-e","console.log(42)"]\nprofile=' +
      JSON.stringify(profile) +
      '\n',
  );
  const e = new Engine(root);
  const scan = await e.execute('scan');
  assert.equal(scan.scan.level, 'profile');
  assert.equal(scan.scan.hot[0].symbol.name, 'entry');
  assert.ok(!scan.scan.command.includes('@json'));
  const whole = await e.execute('scan', { whole: true });
  assert.equal(whole.scan.level, 'workload');
  assert.equal(whole.scan.callReplay, undefined);
});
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
  const r = await e.execute('go', { mode: 'native', runs: 3, whole: true });
  assert.equal(r.scan.level, 'workload');
  assert.equal(r.attempts[0].choice.language, 'rust');
  const verdict = r.attempts[0].result;
  assert.equal(verdict.level, 'workload', verdict.reason);
  assert.equal(verdict.replay, null);
  assert.ok(verdict.checks.includes('build'));
  assert.equal(verdict.timing.samples.base.length, 3);
  assert.match(readFileSync(r.report, 'utf8'), /No per-call replay/);
});
test('a named Cargo workload times functions and leaves the manifest, lock and sources untouched', async (t) => {
  if (spawnSync('cargo', ['--version'], { stdio: 'ignore' }).status !== 0)
    return t.skip('cargo is not installed');
  const root = join(home, 'cargo');
  cpSync(resolve('examples/rust-cargo'), root, {
    recursive: true,
    filter: (path) => !path.endsWith('target'),
  });
  const contents = () =>
    ['Cargo.toml', 'Cargo.lock', 'src/main.rs'].map((file) => readFileSync(join(root, file)));
  const before = contents();
  const { scan } = await new Engine(root).execute('scan', { workload: 'catalog' });
  assert.equal(scan.level, 'profile', scan.notes.join('\n'));
  assert.ok(scan.languages.includes('rust'));
  const [hot] = scan.hot;
  assert.deepEqual([hot.symbol.file, hot.symbol.name], ['src/main.rs', 'unique_count']);
  assert.ok(hot.self > 0 && hot.share > 0);
  assert.equal(scan.callReplay?.adapter, 'rust', scan.notes.join('\n'));
  assert.equal(scan.callReplay.recorded, 1);
  assert.equal(scan.callReplay.target.name, 'unique_count');
  assert.deepEqual(contents(), before);
  assert.ok(!existsSync(join(root, 'target')));
});
test('a program the project builds with rustc gets a function profile, and the project is left as it was', async () => {
  const root = join(home, 'rustc profile');
  cpSync(resolve('examples/rust'), root, { recursive: true });
  const before = readFileSync(join(root, 'main.rs'), 'utf8');
  // run = ["./catalog"], build = ["rustc", "-O", "main.rs", "-o", "catalog"]: neither is `cargo run`
  // nor a path under target/, and the profiler used to answer "no function profiler for catalog".
  const r = await new Engine(root).execute('scan', {});
  assert.equal(r.scan.level, 'profile', JSON.stringify(r.scan.notes));
  const hot = r.scan.hot.find((h) => h.symbol.name === 'unique_count');
  assert.ok(hot && hot.share > 0 && hot.symbol.file === 'main.rs', JSON.stringify(r.scan.hot));
  assert.ok(!r.scan.notes.some((note) => /no function profiler/.test(note)), JSON.stringify(r.scan.notes));
  assert.equal(readFileSync(join(root, 'main.rs'), 'utf8'), before);
  assert.ok(!existsSync(join(root, 'catalog')) && !existsSync(join(root, 'catalog.exe')));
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

test('unattributed whole-command scans do not propose unrelated files outside a bounded project', () => {
  const root = join(home, 'unattributed');
  mkdirSync(root);
  for (let i = 0; i < 42; i++) writeFileSync(join(root, 'module' + i + '.js'), 'for(;;)break;');
  git(root, ['init', '-q', '--template=']);
  git(root, ['add', '--', '.']);
  const bare = () => ({ level: 'workload', notes: [], seconds: 1, profileArgv: ['node', 'module0.js'] });
  const noEvidence = bare();
  integrate(noEvidence, root);
  assert.equal(noEvidence.files, 42);
  assert.deepEqual(noEvidence.hot, []);
  assert.match(noEvidence.notes.join(' '), /--focus/);
  const focused = bare();
  integrate(focused, root, undefined, './module41.js::parse');
  assert.deepEqual(
    focused.hot.map((h) => h.symbol.file),
    ['module41.js'],
  );
  const measured = { ...bare(), functions: [{ file: 'module25.js', line: 1, self: 0.35, name: 'parse' }] };
  integrate(measured, root);
  assert.equal(measured.hot[0].symbol.name, 'parse');
  assert.equal(measured.level, 'profile');
});
