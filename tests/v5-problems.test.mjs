import assert from 'node:assert/strict';
import test from 'node:test';
import { recovery } from '../dist/mcp-routes.js';
import { problem } from '../dist/problems.js';

test('rejected driver paths always lead back to the same session', () => {
  const session = 's1';
  for (const file of ['driver.js', 'input.js', 'locked.js', 'compiler.js', 'session.json']) {
    const error = new Error(
      'Choose application source files outside workloads, tests and checks (' + file + ').',
    );
    assert.equal(problem(error).code, 'invalid_input', file);
    const detail = problem(error, undefined, true);
    assert.equal(detail.code, 'invalid_input', file);
    assert.match(detail.hint, /driver.*tests.*checks/);
    const { actions } = recovery(detail.code, 'verify', { session }, false);
    assert.equal(actions[0].tool, 'fast_status');
    assert.equal(actions[0].effect, 'read');
    assert.deepEqual(actions[0].args, { session, compact: true });
  }
});

const win = process.platform === 'win32';
const variable = 'NoDefaultCurrentDirectoryInExePath';
const failure = new Error(
  'baseline failed. {"error":"expected a successful command with bounded UTF-8 output"}',
);

function withVariable(value, run) {
  const old = process.env[variable];
  if (value === undefined) delete process.env[variable];
  else process.env[variable] = value;
  try {
    return run();
  } finally {
    if (old === undefined) delete process.env[variable];
    else process.env[variable] = old;
  }
}

test(
  'a failed baseline names the Windows setting that hides the current folder from cmd.exe',
  { skip: win ? false : 'Requires Windows' },
  () => {
    const set = withVariable('1', () => problem(failure));
    assert.equal(set.code, 'operation_failed');
    assert.match(set.hint, /NoDefaultCurrentDirectoryInExePath/);
    assert.match(set.hint, /\.\\name\.cmd/);
    const cmd = new Error("baseline failed. 'tool' non è riconosciuto come comando interno o esterno,");
    assert.match(withVariable('1', () => problem(cmd)).hint, /\.\\name\.cmd/);
    // The program ran and said what went wrong: no guess.
    const own = new Error('baseline failed. error: manifest missing: package.blood');
    assert.equal(withVariable('1', () => problem(own)).hint, undefined);
    const empty = withVariable('', () => problem(failure));
    assert.match(empty.hint, /NoDefaultCurrentDirectoryInExePath/);
  },
);

test('without the setting a failed baseline gets no guess about the current folder', () => {
  const plain = withVariable(undefined, () => problem(failure));
  assert.equal(plain.code, 'operation_failed');
  assert.equal(plain.hint, undefined);
});

test(
  'the setting does not replace a more specific hint',
  { skip: win ? false : 'Requires Windows' },
  () => {
    const missing = withVariable('1', () =>
      problem(new Error('baseline failed. python: not found on PATH')),
    );
    assert.equal(missing.code, 'tool_missing');
  },
);

// ---- plain messages for wrong options, and the one pair of commands a folder must not stop

import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { accepts, flagOf, helpFor } from '../dist/problems.js';
import { options } from '../dist/model.js';

const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));
function folder(t) {
  const box = mkdtempSync(join(tmpdir(), 'fa plain '));
  const root = join(box, 'project');
  mkdirSync(root);
  writeFileSync(join(root, 'package.json'), '{"name":"p","type":"module"}');
  writeFileSync(join(root, 'work.mjs'), 'console.log(1)\n');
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

test('the hint points at the help of the command that was typed, never at another command', () => {
  assert.match(problem(new Error('Unknown option --foo.'), 'noise').hint, /fast noise --help/);
  assert.match(problem(new Error('Unknown option --foo.'), 'scale').hint, /fast scale --help/);
  assert.equal(problem(new Error('Unknown option --foo.')).hint, helpFor());
  assert.match(helpFor(), /fast --help/);
  for (const hint of [
    problem(new Error('Unknown option --foo.')).hint,
    helpFor('verify'),
    helpFor('noise'),
  ])
    assert.ok(!/ go --help/.test(hint), hint);
});

test('a wrong value names the option and what it accepts, on one line with no raw schema text', () => {
  for (const [input, flag, words] of [
    [{ budget: 0 }, '--budget', /1 second to 24 hours.*90s, 5m or 1h/],
    [{ noiseRounds: 3 }, '--rounds', /whole number from 8 to 40/],
    [{ runs: 2 }, '--runs', /whole number from 3 to 100/],
    [{ limit: 11 }, '--limit', /whole number from 1 to 10/],
  ]) {
    const error = (() => {
      try {
        options.parse(input);
      } catch (e) {
        return e;
      }
    })();
    const failure = problem(error, 'noise');
    assert.ok(failure.error.startsWith(flag + ' must be '), failure.error);
    assert.match(failure.error, words);
    assert.ok(
      !failure.error.includes('\n') && !failure.error.includes('  '),
      JSON.stringify(failure.error),
    );
    assert.ok(!/Too small|expected number/.test(failure.error), failure.error);
    assert.match(failure.hint, /fast noise --help/);
  }
});

test('the words kept for each option agree with the option schema', () => {
  const field = (key) => {
    const schema = options.shape[key];
    return schema.unwrap?.() ?? schema;
  };
  for (const key of ['budget', 'runs', 'noiseRounds', 'rounds', 'limit', 'steps', 'timeout']) {
    const { minValue, maxValue } = field(key);
    const flag = flagOf(key);
    const text = accepts(flag, key === 'noiseRounds' ? 'noise' : undefined);
    assert.ok(text.includes(String(minValue)), key + ': ' + text);
    // a budget is written as a duration: its top is 24 hours, not 86400 seconds
    assert.ok(text.includes(key === 'budget' ? '24 hours' : String(maxValue)), key + ': ' + text);
  }
  // gain is a fraction below 1 in the schema and a percentage below 100 on the command line
  assert.equal(field('gain').maxValue, 1);
  assert.match(accepts('gain'), /under 100/);
  assert.equal(accepts('rounds', 'noise'), accepts('rounds', 'noise'));
  assert.notEqual(accepts('rounds', 'noise'), accepts('rounds', 'go'));
  assert.equal(accepts('not-an-option'), undefined);
});

test('the command line names the option, the accepted values and its own help', (t) => {
  const where = folder(t);
  const cases = [
    [['noise', '--budget', '0', '--', 'node', 'work.mjs'], /--budget must be a duration/],
    [['noise', '--budget', '-5', '--', 'node', 'work.mjs'], /--budget needs a duration.*--budget=VALUE/],
    [['noise', '--budget', 'abc', '--', 'node', 'work.mjs'], /--budget must be a duration/],
    [['noise', '--budget'], /--budget needs a duration/],
    [['noise', '--rounds', '50', '--', 'node', 'work.mjs'], /--rounds must be a whole number from 8 to 40/],
    [['scan', '--runs', '2', '--', 'node', 'work.mjs'], /--runs must be a whole number from 3 to 100/],
    [['scan', '--runs', 'x', '--', 'node', 'work.mjs'], /--runs must be a whole number from 3 to 100/],
    [['go', '--gain', 'x', '--', 'node', 'work.mjs'], /--gain must be a percentage/],
    [['noise', '--foo'], /Unknown option --foo\./],
    // One of a few words: the words, not the schema's own sentence about them.
    [['report', '--profile', 'wat'], /^\s*× --profile must be folded or speedscope\.$/],
    [
      ['scale', '--sizes', '10,20', '--', 'node', 'work.mjs', '{n}'],
      /^\s*× Give at least 3 different sizes with --sizes/,
    ],
    [
      ['scale', '--sizes', '1,2,99999999999999999999', '--', 'node', 'work.mjs', '{n}'],
      /^\s*× Use positive whole numbers for --sizes/,
    ],
    [
      ['scale', '--sizes', '0,-1,-2', '--', 'node', 'work.mjs', '{n}'],
      /^\s*× Use positive whole numbers for --sizes/,
    ],
    [
      ['scale', '--sizes', '1000,2000,4000', '--quick', '--', 'node', 'work.mjs', '{n}'],
      /^\s*× scale does not take --quick\.$/,
    ],
    [['noise', '--gain', '5', '--', 'node', 'work.mjs'], /^\s*× noise does not take --gain\.$/],
    [['compare', 'a', 'b', 'c'], /^\s*× compare takes at most two session IDs/],
    [
      ['compare', 'ab-1', 'ab-1'],
      /^\s*× BEFORE and AFTER are both ab-1\. Choose two different sessions to compare\.$/,
    ],
    [
      ['compare', 'ab-1,ab-2', 'ab-2'],
      /^\s*× Session ab-2 is on both sides\. Give each session to BEFORE or to AFTER, not both\.$/,
    ],
    // The two sessions of compare are typed without a name, so none is invented for them, and the
    // pattern an ID is checked against is not shown.
    [
      ['compare', 'A_B'],
      /^\s*× BEFORE must be a session ID as history lists it, or several joined with commas\.$/,
    ],
    [
      ['compare', 'ab-1', 'c,,d'],
      /^\s*× AFTER must be a session ID as history lists it, or several joined with commas\.$/,
    ],
    [
      ['report', '--session', 'A_B', '--profile', 'folded'],
      /^\s*× --session must be a session ID as history lists it\.$/,
    ],
    [['scan', '--json=1'], /--json takes no value/],
  ];
  for (const [args, message] of cases) {
    const result = run(args, { cwd: where.root, home: where.home });
    assert.equal(result.status, 1, args.join(' ') + '\n' + result.stderr);
    const lines = result.stderr.split('\n').filter((line) => line.trim());
    assert.equal(lines.length, 2, args.join(' ') + '\n' + result.stderr);
    assert.match(lines[0], message, args.join(' '));
    assert.match(lines[1], new RegExp('fast ' + args[0] + ' --help'), args.join(' '));
    assert.ok(
      !/ambiguous|Did you forget|Too small|expected number|Invalid option|Invalid string|must match pattern|--[a-z-]+(?:\.\d+)?:\s|Unsupported option/.test(
        result.stderr,
      ),
      result.stderr,
    );
    // only go's own help may mention go
    assert.equal(/ go --help/.test(result.stderr), args[0] === 'go', result.stderr);
  }
});

test('a command that exits with a code says which code, in noise as in scan', (t) => {
  const where = folder(t);
  for (const command of [['noise', '--rounds', '8'], ['scan']]) {
    const result = run([...command, '--', process.execPath, '-e', 'process.exit(2)'], {
      cwd: where.root,
      home: where.home,
    });
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, /failed with exit code 2/, command[0] + '\n' + result.stderr);
    assert.ok(!/workload failed\./.test(result.stderr), result.stderr);
  }
});

test('doctor and languages work from a folder that contains the saved data; the other commands say why they cannot', (t) => {
  const where = folder(t);
  // the saved data sits inside the folder the person is in
  const home = join(where.root, '.saved');
  for (const args of [['doctor'], ['languages', '--language', 'js']]) {
    const result = run([...args, '--json'], { cwd: where.root, home });
    assert.equal(result.status, 0, args.join(' ') + '\n' + result.stderr + result.stdout);
    assert.equal(JSON.parse(result.stdout).action, args[0]);
  }
  const text = run(['languages', '--language', 'js'], { cwd: where.root, home });
  assert.equal(text.status, 0, text.stderr);
  for (const args of [['history'], ['scan', '--', process.execPath, '-e', '1']]) {
    const result = run(args, { cwd: where.root, home });
    assert.equal(result.status, 1, args.join(' '));
    assert.match(result.stderr, /keeps its saved data in .*\.saved/);
    assert.match(result.stderr, /inside the folder you are in/);
    assert.match(result.stderr, /FAST_ANYTHING_HOME/);
  }
});
