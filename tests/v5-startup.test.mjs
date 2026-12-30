import { strict as assert } from 'node:assert';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';
import { pathToFileURL } from 'node:url';
import { checked } from '../dist/lazy.js';
import { artifactNames, checkNames, searchNames } from '../dist/meta.js';
import { artifactFields, checkFields, options, searchFields } from '../dist/model.js';
import { inspectProject } from '../dist/ts/project.js';

function folder(t) {
  const tmp = resolve('target');
  mkdirSync(tmp, { recursive: true });
  const dir = mkdtempSync(join(tmp, 'v5-startup-'));
  t.after(() => {
    assert.equal(dirname(dir), tmp);
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  });
  return dir;
}

test('small commands start without the schema library or a parser they do not need', (t) => {
  const top = folder(t);
  const dir = join(top, 'project');
  mkdirSync(dir);
  writeFileSync(join(dir, 'package.json'), '{"scripts":{"start":"node a.js"}}');
  const hook = join(top, 'hook.mjs');
  writeFileSync(
    hook,
    `import { registerHooks } from 'node:module';
import { writeSync } from 'node:fs';
registerHooks({ load(url, context, next) {
  if (/node_modules/.test(url)) writeSync(2, 'LOADED ' + url + '\\n');
  return next(url, context);
} });`,
  );
  writeFileSync(join(dir, 'a.js'), 'let n = 0;\nfor (let i = 0; i < 1e6; i++) n += i;\nconsole.log(n);\n');
  const env = { ...process.env, FAST_ANYTHING_HOME: join(top, 'home') };
  const fa = (before, args) =>
    spawnSync(process.execPath, [...before, resolve('dist/cli.js'), ...args], {
      cwd: dir,
      encoding: 'utf8',
      env,
    });
  const scan = fa([], ['scan', '--', 'node', 'a.js']);
  assert.equal(scan.status, 0, scan.stderr);
  for (const command of ['--help', 'inspect', 'status', 'history', 'languages']) {
    const run = fa(['--import', pathToFileURL(hook).href], [command]);
    assert.doesNotMatch(run.stderr, /LOADED/, command);
    assert.equal(run.status, 0, command + ': ' + run.stderr);
  }
});

test('the option names known without the schemas are the names in the schemas', () => {
  assert.deepEqual([...searchNames].sort(), Object.keys(searchFields).sort());
  assert.deepEqual([...checkNames].sort(), Object.keys(checkFields).sort());
  assert.deepEqual([...artifactNames].sort(), Object.keys(artifactFields).sort());
});

test('options get the same answer as from their schema', () => {
  const outcome = (read) => {
    try {
      return { value: read() };
    } catch (error) {
      return { name: error.name, message: error.message };
    }
  };
  for (const input of [
    {},
    { session: 'abc123' },
    { session: 'abc123', attempt: 'a1' },
    { session: 'abc123', mode: 'native' },
    { argv: ['node', 'a program.js', ''], quick: true },
    { argv: ['python', 'bench.py'], whole: true, noInfer: false },
    { argv: [, 'missing'] },
    { argv: [42] },
    { argv: 'node' },
    { mode: 'wrong' },
    { quick: 1 },
    { whole: 'true' },
    { noInfer: null },
    [],
    null,
    { session: '../../etc' },
    { attempt: '' },
    { session: 7 },
    { session: undefined },
    { session: null },
    { unknown: true },
    { runs: 2 },
    { runs: 7, session: 'abc123' },
  ])
    assert.deepEqual(
      outcome(() => checked(input)),
      outcome(() => options.parse(input)),
      JSON.stringify(input),
    );
});

test('checking a direct command owns a fresh argv list', () => {
  const argv = ['node', 'before.mjs'];
  const validated = checked({ argv, quick: true });
  argv[1] = 'after.mjs';
  assert.deepEqual(validated.argv, ['node', 'before.mjs']);
});

test('package.json fields of the wrong kind are still refused', (t) => {
  const dir = folder(t);
  const inspect = (value) => {
    writeFileSync(join(dir, 'package.json'), JSON.stringify(value));
    return inspectProject(dir);
  };
  for (const value of [
    null,
    [],
    'text',
    { name: 1 },
    { packageManager: [] },
    { scripts: null },
    { scripts: [] },
    { scripts: { start: 1 } },
    { workspaces: 'packages/*' },
    { workspaces: null },
    { workspaces: [1] },
    { workspaces: { packages: 'a' } },
    { workspaces: {} },
  ])
    assert.throws(
      () => inspect(value),
      /Cannot read .*package\.json.*string-valued scripts/,
      JSON.stringify(value),
    );
  for (const value of [
    {},
    { scripts: {} },
    { name: 'a', extra: 1, workspaces: ['packages/*'] },
    { workspaces: { packages: [], nohoist: ['x'] } },
  ])
    assert.doesNotThrow(() => inspect(value), JSON.stringify(value));
});
