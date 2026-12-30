import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { bounded, helpFor, notFor, problem } from '../dist/problems.js';
import { age, render } from '../dist/ui.js';
import { helpData } from '../dist/help.js';
import { ownPaths } from '../dist/workspace.js';
import { wrap } from '../dist/terminal.js';

// What a person reads when the mistake is theirs: the wrong folder, a name that was not measured, a command
// in a folder without Git. Each case used to print the text of an internal failure.

const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));
function folder(t) {
  const box = mkdtempSync(join(tmpdir(), 'fa plain errors '));
  const root = join(box, 'project');
  mkdirSync(root);
  writeFileSync(join(root, 'package.json'), '{"name":"p","type":"module"}');
  writeFileSync(
    join(root, 'work.mjs'),
    [
      'export function busy(n) {',
      '  let total = 0;',
      '  for (let i = 0; i < n; i++) total = (total + Math.imul(i, 31)) % 1000003;',
      '  return total;',
      '}',
      'let sum = 0;',
      'for (let round = 0; round < 40; round++) sum += busy(4_000_000);',
      'console.log(sum);',
      '',
    ].join('\n'),
  );
  t.after(() => rmSync(box, { recursive: true, force: true, maxRetries: 5 }));
  return { box, root, home: join(box, 'home') };
}
function run(args, { cwd, home }) {
  return spawnSync(process.execPath, [cli, ...args], {
    cwd,
    encoding: 'utf8',
    windowsHide: true,
    env: { ...process.env, FAST_ANYTHING_HOME: home },
  });
}
const lines = (result) =>
  result.stderr
    .split('\n')
    .map((line) => line.trim())
    .filter(Boolean);
const internal = /ENOENT|lstat|spawnSync|Git failed in|rev-parse|fatal:|adhoc|Unsupported option/;

test('a project folder that is missing, is a file or is empty is named as such', (t) => {
  const where = folder(t);
  const cases = [
    [join(where.box, 'nowhere'), /^× No project folder at .*nowhere\. Check the path given with --cwd\.$/],
    [join(where.root, 'work.mjs'), /^× --cwd takes the project folder, and .*work\.mjs is a file\./],
    ['', /^× --cwd needs a folder path\.$/],
  ];
  for (const command of ['scan', 'history', 'status', 'noise']) {
    for (const [path, message] of cases) {
      const tail = command === 'scan' || command === 'noise' ? ['--', process.execPath, 'work.mjs'] : [];
      const result = run([command, '--cwd', path, ...tail], { cwd: where.root, home: where.home });
      const label = command + ' --cwd ' + JSON.stringify(path) + '\n' + result.stderr;
      assert.equal(result.status, 1, label);
      assert.match(lines(result)[0], message, label);
      assert.ok(!internal.test(result.stderr), label);
    }
  }
  const asJson = run(['scan', '--json', '--cwd', join(where.box, 'nowhere'), '--', 'node', 'work.mjs'], {
    cwd: where.root,
    home: where.home,
  });
  assert.equal(JSON.parse(asJson.stdout).code, 'invalid_input', asJson.stdout);
});

test('a command that compares commits says the folder has no Git, not what Git printed', (t) => {
  const where = folder(t);
  for (const args of [
    ['guard', '--base', 'main', '--', process.execPath, 'work.mjs'],
    ['pr', '--base', 'main', '--head', 'HEAD'],
  ]) {
    const result = run(args, { cwd: where.root, home: where.home });
    assert.equal(result.status, 1, args[0] + '\n' + result.stderr + result.stdout);
    assert.match(lines(result)[0], /^× This folder is not inside a Git repository\./, result.stderr);
    assert.match(result.stderr, /Run it from a folder that Git tracks/);
    assert.ok(!internal.test(result.stderr), result.stderr);
  }
  assert.equal(
    problem(new Error('This folder is not inside a Git repository. Comparing commits needs one: /x')).code,
    'git_required',
  );
});

test('an option that a command does not take is refused by its command-line name', (t) => {
  assert.equal(notFor('leaks', 'argv'), 'leaks does not take a command after --.');
  assert.equal(notFor('resources', 'gain'), 'resources does not take --gain.');
  // the name is the one typed, not the one in the option schema
  assert.equal(notFor('guard', 'noMemory'), 'guard does not take --no-memory.');
  assert.equal(notFor('guard', 'slowdown'), 'guard does not take --max-slowdown.');
  const where = folder(t);
  for (const [args, message] of [
    [['leaks', '--', process.execPath, 'work.mjs'], /^× leaks does not take a command after --\.$/],
    [
      ['resources', '--gain', '5', '--', process.execPath, 'work.mjs'],
      /^× resources does not take --gain\.$/,
    ],
  ]) {
    const result = run(args, { cwd: where.root, home: where.home });
    assert.equal(result.status, 1, args.join(' ') + '\n' + result.stderr);
    assert.match(lines(result)[0], message, result.stderr);
    assert.match(lines(result)[1], new RegExp('^Run fast ' + args[0] + ' --help'));
    assert.ok(!internal.test(result.stderr), result.stderr);
  }
});

test('a command typed after -- that fails is called the command', (t) => {
  const where = folder(t);
  const result = run(['scan', '--', process.execPath, '-e', 'process.exit(2)'], {
    cwd: where.root,
    home: where.home,
  });
  assert.equal(result.status, 1, result.stderr);
  assert.match(result.stderr, /The command failed with exit code 2/);
  assert.ok(!/adhoc/.test(result.stderr), result.stderr);
});

test('a --focus that was not measured is answered with the names that were', (t) => {
  const where = folder(t);
  const result = run(
    ['go', '--native', '--focus', 'work.mjs::nothing_here', '--', process.execPath, 'work.mjs'],
    { cwd: where.root, home: where.home },
  );
  assert.equal(result.status, 1, result.stderr + result.stdout);
  const first = lines(result)[0];
  assert.match(
    first,
    /^× No measured function matches --focus work\.mjs::nothing_here\. Write it as path::function\./,
    result.stderr,
  );
  // The scan samples the loop on any machine in practice; a scan that caught nothing must still say so.
  assert.match(first, /Measured here: .*work\.mjs::busy|measured no function that can be edited/, first);
  assert.ok(!/Select one measured/.test(result.stderr), result.stderr);
});

test('a failure never carries more than a few thousand characters, and keeps its start and its end', (t) => {
  const short = 'the command failed with exit code 2: nothing to read';
  assert.equal(bounded(short), short);
  const long = 'START ' + 'y'.repeat(300000) + ' END';
  const cut = bounded(long);
  assert.ok(cut.length < 4000, String(cut.length));
  assert.ok(cut.startsWith('START ') && cut.endsWith(' END'), cut.slice(0, 20) + cut.slice(-20));
  assert.match(cut, / … \[\d+ characters left out\] … /);
  assert.equal(Number(/\[(\d+) characters/.exec(cut)[1]), long.length - 3600);
  assert.ok(problem(new Error(long)).error.length < 4000);
  // a command that fails after printing one very long line
  const where = folder(t);
  const result = run(
    ['scan', '--json', '--', process.execPath, '-e', 'console.log("y".repeat(300000)); process.exit(4)'],
    { cwd: where.root, home: where.home },
  );
  assert.equal(result.status, 1, result.stderr);
  const failure = JSON.parse(result.stdout);
  assert.match(failure.error.message, /failed with exit code 4/);
  assert.ok(result.stdout.length < 12000, 'answer is ' + result.stdout.length + ' characters');
});

test('a program that is not there gets a hint about its name, and an agent a hint it can follow', () => {
  const missing = problem(new Error('cannot find the program definitely-not-here'));
  assert.equal(missing.code, 'program_missing');
  assert.match(missing.hint, /spelling.*PATH.*full path/);
  const wrong = new Error('resources does not take --gain.');
  assert.equal(problem(wrong, 'resources').hint, helpFor('resources'));
  const forAgent = problem(wrong, undefined, true);
  assert.equal(forAgent.code, 'invalid_input');
  assert.match(forAgent.hint, /input schema/);
  assert.ok(!/--help/.test(forAgent.hint), forAgent.hint);
});

test('the history says how long ago each session was saved', (t) => {
  const now = Date.parse('2026-12-21T12:00:00Z');
  for (const [created, words] of [
    ['2026-12-21T11:59:30Z', 'just now'],
    ['2026-12-21T11:57:00Z', '3 min ago'],
    ['2026-12-21T07:10:00Z', '4 h ago'],
    ['2026-12-20T11:00:00Z', '1 day ago'],
    ['2026-12-01T12:00:00Z', '20 days ago'],
    ['2026-10-02T09:00:00Z', '2026-10-02'],
    // a clock that went back must not print a negative age
    ['2026-12-21T12:05:00Z', 'just now'],
    ['not a date', ''],
  ])
    assert.equal(age(created, now), words, created);
  const where = folder(t);
  const scan = run(['scan', '--', process.execPath, 'work.mjs'], { cwd: where.root, home: where.home });
  assert.equal(scan.status, 0, scan.stderr);
  const text = run(['history'], { cwd: where.root, home: where.home });
  assert.equal(text.status, 0, text.stderr);
  assert.match(text.stdout, /measured {2}· {2}(just now|1 min ago)/);
  const [entry] = JSON.parse(
    run(['history', '--json'], { cwd: where.root, home: where.home }).stdout,
  ).history;
  // only a verified winner judged on time carries a ratio
  assert.equal(entry.speedup, undefined);
  assert.ok(Number.isFinite(Date.parse(entry.created)), entry.created);
});

test('the demo help lists only what demo accepts, and its refusal names its help once', (t) => {
  const flags = Object.keys(helpData('demo').flags);
  assert.ok(!flags.some((flag) => flag.startsWith('cwd')), flags.join(', '));
  assert.ok(flags.includes('details') && flags.includes('json'), flags.join(', '));
  // every other command still offers a project folder
  assert.ok(Object.keys(helpData('scan').flags).some((flag) => flag.startsWith('cwd')));
  const where = folder(t);
  const result = run(['demo', '--cwd', where.root], { cwd: where.root, home: where.home });
  assert.equal(result.status, 1, result.stderr);
  assert.equal(result.stderr.match(/demo --help/g)?.length, 1, result.stderr);
});

test('a failure of the project command names the project files, not the private copy it ran in', (t) => {
  const place = String.raw`C:\Users\D\.fast-anything\v4\40ce6e40e5ba12f8`;
  const root = String.raw`C:\work\my app`;
  const copy = place + String.raw`\mxxgf98i-618dcb71cb\base`;
  assert.equal(
    ownPaths('imported from ' + copy + String.raw`\check.mjs`, root, place),
    'imported from ' + root + String.raw`\check.mjs`,
  );
  // doubled backslashes, as Python and JSON write a path inside quotes
  assert.equal(
    ownPaths(
      "can't open file '" + (copy + String.raw`\nope.py`).replaceAll('\\', '\\\\') + "'",
      root,
      place,
    ),
    "can't open file '" + (root + String.raw`\nope.py`).replaceAll('\\', '\\\\') + "'",
  );
  // a file URL, as Node writes the place of a thrown error
  assert.equal(
    ownPaths('file:///' + copy.replaceAll('\\', '/') + '/build.mjs:8', root, place),
    root.replaceAll('\\', '/') + '/build.mjs:8',
  );
  // a trial copy holds edited files the project does not have: its path stays
  for (const other of ['trial', 'baseline', 'base2', 'base-old'])
    assert.equal(
      ownPaths(copy.replace(/base$/, other) + String.raw`\a.py`, root, place),
      copy.replace(/base$/, other) + String.raw`\a.py`,
      other,
    );
  assert.equal(ownPaths('no path here, base only', root, place), 'no path here, base only');
  assert.equal(ownPaths('', root, place), '');

  const where = folder(t);
  const result = run(['scan', '--', process.execPath, 'not-there.mjs'], {
    cwd: where.root,
    home: where.home,
  });
  assert.equal(result.status, 1, result.stderr);
  assert.match(result.stderr, /not-there\.mjs/);
  // the saved data lives under `home`; no path into it may reach the person
  assert.ok(!result.stderr.includes(where.home), result.stderr);
  assert.ok(!/[\\/]base[\\/]/.test(result.stderr), result.stderr);
});

test('a long path wraps after a folder, not in the middle of a file name', () => {
  const path = String.raw`C:\Users\Example\AppData\Local\Temp\claude\s\000000000001\scratchpad\init-probe\fast.toml`;
  const lines = wrap('Created ' + path, 86);
  assert.deepEqual(lines, [
    'Created',
    String.raw`C:\Users\Example\AppData\Local\Temp\claude\s\000000000001\scratchpad\init-probe` + '\\',
    'fast.toml',
  ]);
  assert.equal(lines.slice(1).join(''), path);
  const posix = wrap(
    '/home/someone/projects/a-very-long-project-name/src/components/checkout/Summary.tsx',
    40,
  );
  assert.ok(
    posix.every((line) => line.length <= 40),
    posix.join('|'),
  );
  assert.equal(
    posix.join(''),
    '/home/someone/projects/a-very-long-project-name/src/components/checkout/Summary.tsx',
  );
  // every break falls after a folder
  assert.ok(
    posix.slice(0, -1).every((line) => line.endsWith('/')),
    posix.join('|'),
  );
  assert.ok(posix.at(-1).endsWith('Summary.tsx'), posix.join('|'));
  // a long word with no separator, or with one only near its start, is still cut by width
  assert.deepEqual(wrap('x'.repeat(25), 10), ['x'.repeat(10), 'x'.repeat(10), 'x'.repeat(5)]);
  assert.deepEqual(wrap('a/' + 'y'.repeat(20), 10), ['a/' + 'y'.repeat(8), 'y'.repeat(10), 'yy']);
  assert.deepEqual(wrap('short words stay as they were', 12), ['short words', 'stay as they', 'were']);
});

test('doctor keeps its labels in a column, and a regression summary stays a sentence', () => {
  const strip = (text) => text.replace(/\u001b\[[0-9;]*m/g, '');
  const message = [
    'REGRESSION  WORKTREE vs d53ed94b1c71 +112.59%. Slowdown exceeds both the limit and control noise.',
    'Command  ·  maximum slowdown 5%  ·  current installed dependencies',
    'a7e43c5ac8a2  regression 325.71 ms → 685.54 ms  +110.47%',
  ].join('\n');
  const guard = strip(render({ schema: 1, action: 'guard', root: '/p', message, outcome: 'ok' }));
  // every word keeps a space before the next: the label column is for doctor only
  assert.match(guard, /REGRESSION WORKTREE vs d53ed94b1c71/);
  assert.match(guard, /a7e43c5ac8a2 regression 325\.71 ms/);
  assert.ok(!/REGRESSIONWORKTREE|a7e43c5ac8a2regression/.test(guard), guard);

  const doctor = strip(
    render({
      schema: 1,
      action: 'doctor',
      root: '/p',
      message: 'Replay    Python · JavaScript\nALONGERLABEL  one\nScope     61 source families',
      outcome: 'ok',
    }),
  );
  const rows = doctor.split('\n').filter((line) => /Replay|ALONGERLABEL|Scope/.test(line));
  assert.equal(rows.length, 3, doctor);
  // the values start in one column, two past the longest label
  assert.deepEqual(
    rows.map((row) => row.search(/Python|one|61/)),
    [16, 16, 16],
    doctor,
  );
});
