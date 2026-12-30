import assert from 'node:assert/strict';
import test from 'node:test';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { forProject } from '../dist/commands.js';
import { guide } from '../dist/guidance.js';
import { shortAnswer } from '../dist/compact.js';
import { commandLabel, scopeId, subject } from '../dist/meta.js';
import { integrate } from '../dist/languages.js';
import { shortActions } from '../dist/mcp-routes.js';
import { forAgent, problem } from '../dist/problems.js';
import { recipe } from '../dist/recipes.js';
import { render } from '../dist/ui.js';

// What a person or an agent reads after an ordinary step.

const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));
function project(t, files) {
  const box = mkdtempSync(join(tmpdir(), 'fa surface è '));
  const root = join(box, 'progetto');
  for (const [file, text] of Object.entries(files)) {
    mkdirSync(dirname(join(root, file)), { recursive: true });
    writeFileSync(join(root, file), text);
  }
  t.after(() => rmSync(box, { recursive: true, force: true, maxRetries: 5 }));
  return { root, home: join(box, 'home') };
}
const git = (root, ...args) => execFileSync('git', args, { cwd: root, windowsHide: true });
const loop = 'for (const a of b) for (const c of d) use(a, c);\n';
function untimed(t, files, profileArgv = []) {
  const { root } = project(t, files);
  git(root, 'init', '-q', '--template=');
  git(root, 'add', '.');
  const scan = {
    level: 'workload',
    seconds: 1,
    command: profileArgv.join(' '),
    hot: [],
    functions: [],
    issues: [],
    profileArgv,
    notes: [
      'Whole-workload verification compares output, files and checks.',
      'Using whole-workload evidence. The profiler saw no function.',
    ],
  };
  integrate(scan, root);
  return scan;
}

test('without function times, the files offered are the ones that can hold the work', (t) => {
  const scan = untimed(
    t,
    {
      'package.blood': 'name "x"\n',
      'Package.swift': 'let package = 1\n',
      'setup.py': 'setup()\n',
      'vite.config.ts': 'export default {}\n',
      'types.d.ts': 'export type A = 1;\n',
      'check.py': 'for x in y: pass\n',
      'fast.toml': '[checks]\ntest = ["python", "check.py"]\n',
      'main.js': loop + loop + loop,
      'src/plain.js': 'export const a = 1;\n',
      'src/work.js': loop,
    },
    ['node', 'main.js'],
  );
  assert.deepEqual(
    scan.hot.map((row) => row.symbol.file),
    ['src/work.js', 'src/plain.js', 'main.js'],
  );
  // The reason is kept once, in plain words. The standing remark about verification is not a finding.
  assert.deepEqual(scan.notes, ['No function was timed: The profiler saw no function.']);
  // A project with nothing but such files still offers something.
  assert.deepEqual(
    untimed(t, { 'setup.py': 'setup()\n' }).hot.map((row) => row.symbol.file),
    ['setup.py'],
  );
});

test('an untimed scan offers at most three files and never shows the internal name of a whole file', (t) => {
  const names = ['a', 'b', 'c', 'd', 'e'];
  const scan = untimed(t, Object.fromEntries(names.map((name) => ['src/' + name + '.js', loop])));
  const view = guide({ action: 'scan', session: 'abc-1', scan });
  const plans = view.actions.filter((item) => item.command === 'plan');
  assert.deepEqual(
    plans.map((item) => [item.title, item.args.focus]),
    ['a', 'b', 'c'].map((name) => ['Plan a change to src/' + name + '.js', 'src/' + name + '.js']),
  );
  assert.ok(!render(view, true).includes('[workload]'), render(view, true));
  // An agent gets the file, not a row of zeros under a name it cannot find.
  assert.deepEqual(shortAnswer(view).scan.hot[0], { symbol: { file: 'src/a.js' } });
});

test('a next step names the session only when the command would not find it by itself', () => {
  const view = {
    action: 'scan',
    actions: [
      { command: 'context', effect: 'read' },
      { command: 'verify', effect: 'run' },
    ].map((item) => ({
      ...item,
      title: item.command,
      tool: 'fast_' + item.command,
      args: { session: 'new-1' },
      argv: ['fast', item.command, '--session', 'new-1'],
    })),
  };
  const named = (options) =>
    forProject(view, process.cwd(), ...options).actions.map((item) => item.argv.includes('--session'));
  assert.deepEqual(named([false, false, 'new-1']), [false, true]);
  // Another session is the latest, or a program reads the answer: the ID stays.
  assert.deepEqual(named([false, false, 'newer-2']), [true, true]);
  assert.deepEqual(named([true, false, 'new-1']), [true, true]);
});

test('a compact answer carries each next step once, as a call that is compact too', () => {
  const answer = shortActions({
    summary: 'Measured.',
    next: { argv: ['fast', 'plan'] },
    actions: [
      {
        title: 'Plan',
        command: 'plan',
        effect: 'read',
        tool: 'fast_plan',
        args: { session: 'a' },
        argv: ['fast'],
      },
    ],
  });
  assert.deepEqual(answer, {
    summary: 'Measured.',
    actions: [{ title: 'Plan', effect: 'read', tool: 'fast_plan', args: { session: 'a', compact: true } }],
  });
});

test('compact numbers keep five digits and an exact size stays exact', () => {
  const long = JSON.stringify(
    shortAnswer({ action: 'compare', compare: { ratio: 1.23456789, functions: [] } }),
  );
  assert.ok(long.includes('1.2346') && !long.includes('1.23456'), long);
  const exact = JSON.stringify(shortAnswer({ action: 'size', size: { bytes: 123456789, files: 1 } }));
  assert.ok(exact.includes('123456789'), exact);
});

test('an agent reads tool and field names in a hint, and a person reads commands', () => {
  assert.equal(
    forAgent('Run fast history to list the saved sessions, or pass --min-gain.'),
    'Run fast_status with action "history" to list the saved sessions, or pass minGain.',
  );
  const hint = (agent) => problem(new Error('No session x1 in this project.'), 'status', agent).hint;
  assert.match(hint(false), /fast history/);
  assert.doesNotMatch(hint(true), /\bfast [a-z]|--[a-z]/);
});

test('what a failed program printed is not mistaken for our own message', (t) => {
  const { root, home } = project(t, { 'package.json': '{}' });
  const run = (...args) =>
    spawnSync(process.execPath, [cli, ...args], {
      cwd: root,
      encoding: 'utf8',
      windowsHide: true,
      env: { ...process.env, FAST_ANYTHING_HOME: home, NO_COLOR: '1' },
    });
  const failed = run(
    'scan',
    '--',
    process.execPath,
    '-e',
    'console.error("bad option: --colour\\nsecond");process.exit(9)',
  );
  assert.equal(failed.status, 1);
  assert.match(failed.stderr, /The command failed with exit code 9: bad option: --colour\n {4}second/);
  assert.doesNotMatch(failed.stderr, /scan --help/);
  const early = run('apply', '--session', 'nope-1');
  assert.match(
    early.stderr,
    /No session nope-1 in this project\.\n\s+Run fast history to list the saved sessions\./,
  );
  const size = run('size');
  assert.doesNotMatch(size.stderr, /ENOENT|lstat/);
});

test('sections never leave two empty lines, and a patch keeps its own', () => {
  const text = render({ action: 'history', history: [], message: 'One\n\n\nTwo', actions: [] });
  assert.doesNotMatch(text, /\n\n\n/);
  const diff = render({
    action: 'diff',
    summary: 'Review it.',
    diff: 'diff --git a/x b/x\n+a\n+\n+\n+b\n',
    actions: [],
  });
  assert.match(diff, /v4\.5\.0\n\n {2}Review it\.\n\ndiff --git/);
  assert.match(diff, /\+a\n\+\n\+\n\+b\n/);
});

test('the published tool list repeats nothing a caller can do without, and a wrong value is explained once', async (t) => {
  const { root, home } = project(t, { 'package.json': '{}' });
  const client = new Client({ name: 'surface-test', version: '1' });
  t.after(() => client.close());
  await client.connect(
    new StdioClientTransport({
      command: process.execPath,
      args: [cli, 'mcp', '--cwd', root],
      env: { ...process.env, FAST_ANYTHING_HOME: home },
    }),
  );
  const { tools } = await client.listTools();
  const text = JSON.stringify(tools);
  assert.doesNotMatch(text, /\$schema|9007199254740991/);
  assert.ok(text.length < 27_000, 'the tool list is ' + text.length + ' characters');
  const wrong = await client.callTool({ name: 'fast_scan', arguments: { runs: 'many' } });
  assert.equal(wrong.isError, true);
  assert.equal(wrong.content[0].text.match(/runs/g).length, 1, wrong.content[0].text);
});

test('a scenario is named by its file, a long command wraps, and a dashboard path stays in one piece', () => {
  const driver =
    '"C:\\Program Files\\nodejs\\node.exe" C:\\fa\\dist\\service\\driver.js shop.json --supervised';
  assert.equal(commandLabel(driver), 'Local service · shop.json');
  assert.equal(commandLabel('node driver.js x'), 'node driver.js x');
  const scan = { level: 'profile', seconds: 1, files: 1, symbols: 0, hot: [], issues: [], notes: [] };
  const words = Array.from({ length: 24 }, (_, i) => '--option-' + i + '=value');
  const shown = render(
    { action: 'scan', scan: { ...scan, command: 'node a.mjs ' + words.join(' ') }, actions: [] },
    true,
  );
  for (const word of words) assert.ok(shown.includes(word), word + '\n' + shown);
  const path = join(tmpdir(), 'folder '.repeat(20), 'studio.html');
  const studio = render({
    action: 'studio',
    studio: { path },
    message: 'Dashboard saved to ' + path,
    actions: [],
  });
  assert.equal(studio.match(/studio\.html/g).length, 1);
  assert.match(studio, /folder folder [^\n]*studio\.html/);
});

test('a built-in edit is described by what it did, not by the question the plan asked', async (t) => {
  const { root } = project(t, {
    'kernel.py':
      'def total(n):\n    total = 0\n    for i in range(n):\n        total += i * i\n    return total\n',
  });
  const attempt = {
    focus: { file: 'kernel.py', name: 'total', line: 1 },
    choice: {
      kind: 'local',
      strategy: 'algorithm',
      language: 'python',
      reason: 'Trace the work in total.',
    },
  };
  assert.equal(await recipe(root, attempt), true);
  assert.equal(attempt.choice.reason, 'Replace the loop with a formula that gives the same total.');
});

test('a trial over stdin cases is named by its file, and its data files are not offered', (t) => {
  const target = { file: 'region.cmd', name: '[stdin]', line: 1 };
  assert.deepEqual([subject(target), scopeId(target)], ['region.cmd', 'region.cmd']);
  const scan = untimed(t, { 'region.cmd': '@echo off\n', 'cases.json': '["a"]\n' }, [
    'cmd.exe',
    'region.cmd',
    'cases.json',
  ]);
  assert.deepEqual(
    scan.hot.map((row) => row.symbol.file),
    ['region.cmd'],
  );
  const failed = problem(new Error('baseline failed. ran out of cases'));
  assert.equal(failed.error, 'The command failed: ran out of cases');
});

test('a compact answer tells one trial in full and the others by their outcome', () => {
  const reading = { base: [1, 1, 1], candidate: [0.5, 0.5, 0.5] };
  const trial = (id) => ({
    id,
    implementation: 'builtin',
    focus: { file: 'a.py', name: 'f', line: 1 },
    choice: { kind: 'local', strategy: 'algorithm', language: 'python', reason: 'x', available: true },
    result: {
      status: 'keep',
      reason: 'fine',
      checks: ['test'],
      timing: {
        goal: 'speed',
        before: 1,
        after: 0.5,
        low: 1.9,
        high: 2.1,
        noise: 0.01,
        minGain: 0.03,
        speedup: 2,
        memoryRatio: 1,
        samples: reading,
        resources: { gpu: null, cpu: { before: 1, after: 0.5, samples: reading } },
        paired: {
          rounds: 3,
          wins: 3,
          chance: 0.04,
          proves: false,
          order: 'drawn',
          orderSeed: '0000000000000001',
        },
        recheck: { method: 'exact-median-bootstrap', low: 1.9, high: 2.1, agrees: true },
      },
      replay: {
        recorded: 4,
        caught: 1,
        targets: [
          {
            source: 'a.py::f',
            runtime: 'a.py::f',
            counts: {
              recorded: 4,
              mutations: [
                { id: 'm1', status: 'caught' },
                { id: 'm2', status: 'survived' },
              ],
            },
          },
        ],
      },
    },
  });
  const trials = [trial('a1'), trial('a2')];
  const answer = shortAnswer({
    action: 'status',
    session: 's-1',
    winner: 'a1',
    attempts: trials,
    actions: [],
  });
  const [first, second] = answer.attempts;
  assert.deepEqual(Object.keys(first.timing.resources), ['cpu']);
  assert.deepEqual(first.timing.recheck, { agrees: true });
  assert.deepEqual(first.timing.paired, { rounds: 3, wins: 3, chance: 0.04, proves: false });
  // An error the replay did not catch is a gap in the evidence, so it stays.
  assert.deepEqual(first.replay.targets[0].counts.mutations, [{ id: 'm2', status: 'survived' }]);
  assert.equal(second.speedup, 2);
  assert.equal(second.replay, undefined);
  assert.ok(JSON.stringify(second).length < JSON.stringify(first).length / 2);
  // After a verification the trial is already there in full.
  const verified = shortAnswer({
    action: 'verify',
    winner: 'a1',
    attempt: trials[0],
    attempts: trials,
    actions: [],
  });
  assert.equal(verified.attempts[0].replay, undefined);
  assert.ok(verified.attempt.result.replay);
});
